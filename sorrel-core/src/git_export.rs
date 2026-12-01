//! One-way export from Sorrel snapshots into a Git repository.
//!
//! Walks the snapshot DAG reachable from a tip (parents before children),
//! materializes each snapshot tree as a Git tree, and writes a commit.
//! Snapshots already present in an optional reverse map are reused so repeated
//! exports stay idempotent.
//!
//! Together with incremental [`crate::git_import`] (seeded `known_commits`)
//! this powers the CLI's colocated Git mirror (`sorrel git sync`).

use crate::{
    collect_ancestors, read_blob, read_snapshot, read_tree, ObjectId, ObjectKind, ObjectStore,
    ObjectStoreError, Principal, Snapshot, SnapshotError, Tree, TreeEntry,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
};

/// Result type for Git export operations.
pub type GitExportResult<T> = Result<T, GitExportError>;

/// Errors returned while exporting Sorrel history into Git.
#[derive(Debug, thiserror::Error)]
pub enum GitExportError {
    /// Underlying object store failure.
    #[error(transparent)]
    ObjectStore(#[from] ObjectStoreError),

    /// Snapshot/tree/blob read failure.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),

    /// History walk failure.
    #[error(transparent)]
    History(#[from] crate::HistoryError),

    /// libgit2 / git2 failure.
    #[error(transparent)]
    Git(#[from] git2::Error),

    /// Destination path exists but is not a Git repository and could not be initialized.
    #[error("git destination is not a repository: {path}")]
    NotARepository {
        /// Path that failed to open or init as Git.
        path: String,
    },

    /// Unsupported Sorrel tree entry while building a Git tree.
    #[error("unsupported tree entry at {path}: {detail}")]
    UnsupportedEntry {
        /// Path inside the snapshot tree.
        path: String,
        /// Human-readable reason.
        detail: String,
    },

    /// Export would discard history from the destination branch.
    #[error("Git branch '{branch}' is not a fast-forward from {current} to {exported}; pass --force to overwrite")]
    NonFastForward {
        /// Destination branch name.
        branch: String,
        /// Current destination Git commit.
        current: String,
        /// Exported Git commit.
        exported: String,
    },

    /// The first checkout of a fresh Git working tree would overwrite files
    /// whose contents differ from the exported commit.
    #[error(
        "refusing to check out the exported commit over {} existing path(s) whose contents differ: {}; record, move or remove them first",
        paths.len(),
        paths.join(", ")
    )]
    WorktreeConflict {
        /// Working-tree paths (relative, `/`-separated) that would be overwritten.
        paths: Vec<String>,
    },

    /// The first checkout of a fresh Git working tree would replace staged
    /// index entries.
    #[error(
        "refusing to check out the exported commit: the Git index already has {entries} staged entr(ies); commit them in Git, or keep a copy of any staged content you still need and unstage everything with `git rm -r --cached .`, then export again"
    )]
    StagedIndex {
        /// Number of index entries present before export.
        entries: usize,
    },
}

/// Options controlling a one-way Sorrel → Git export.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitExportOptions {
    /// Filesystem path for the destination Git repository (working tree or bare).
    pub git_path: PathBuf,
    /// Branch name to update (created if missing). Default `main`.
    pub branch: String,
    /// Tip snapshot to export (inclusive ancestors).
    pub tip_snapshot: ObjectId,
    /// Optional snapshot id → existing Git SHA map (skip re-export).
    pub snapshot_to_git: BTreeMap<ObjectId, String>,
    /// When true, create the destination repo with `git init` if missing.
    pub init_if_missing: bool,
}

impl GitExportOptions {
    /// Builds export options for `git_path` targeting `tip_snapshot`.
    #[must_use]
    pub fn new(git_path: impl Into<PathBuf>, tip_snapshot: ObjectId) -> Self {
        Self {
            git_path: git_path.into(),
            branch: "main".to_owned(),
            tip_snapshot,
            snapshot_to_git: BTreeMap::new(),
            init_if_missing: true,
        }
    }
}

/// One exported Sorrel snapshot mapped onto a Git commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportedCommit {
    /// Sorrel snapshot that was exported.
    pub snapshot_id: ObjectId,
    /// Full Git commit SHA (hex).
    pub git_sha: String,
    /// Commit subject line.
    pub message: String,
    /// True when the commit was newly written (false if reused from the map).
    pub created: bool,
}

/// Outcome of [`git_export`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportResult {
    /// Commits in chronological order (oldest first).
    pub commits: Vec<ExportedCommit>,
    /// Git SHA of the tip commit after export.
    pub head_git_sha: String,
    /// Updated snapshot → Git SHA map (includes reused entries).
    pub snapshot_to_git: BTreeMap<ObjectId, String>,
    /// Branch that was updated.
    pub branch: String,
}

/// Exports Sorrel snapshot history into `options.git_path` as Git commits.
///
/// Snapshots are walked in topological order (parents before children). Merge
/// snapshots become Git merge commits when every parent was also exported.
/// Existing destination branches must fast-forward to the exported commit.
pub fn git_export(
    store: &impl ObjectStore,
    options: GitExportOptions,
) -> GitExportResult<ExportResult> {
    git_export_with_force(store, options, false)
}

/// Exports history, permitting a non-fast-forward destination update when `force` is true.
///
/// The existing [`git_export`] entry point always protects destination history.
pub fn git_export_with_force(
    store: &impl ObjectStore,
    options: GitExportOptions,
    force: bool,
) -> GitExportResult<ExportResult> {
    let repo = open_or_init_repository(&options.git_path, options.init_if_missing)?;
    let ordered = topological_ancestors(store, options.tip_snapshot)?;

    let mut snapshot_to_git = options.snapshot_to_git.clone();
    let mut commits = Vec::with_capacity(ordered.len());
    let mut tree_cache: BTreeMap<ObjectId, git2::Oid> = BTreeMap::new();

    for snapshot_id in ordered {
        if let Some(existing) = snapshot_to_git.get(&snapshot_id).cloned() {
            if let Ok(oid) = git2::Oid::from_str(&existing) {
                if repo.find_commit(oid).is_ok() {
                    let snapshot = read_snapshot(store, &snapshot_id)?;
                    commits.push(ExportedCommit {
                        snapshot_id,
                        git_sha: existing,
                        message: snapshot_message(&snapshot),
                        created: false,
                    });
                    continue;
                }
            }
            // Mapped SHA is missing in this destination repo — re-export.
            snapshot_to_git.remove(&snapshot_id);
        }

        let snapshot = read_snapshot(store, &snapshot_id)?;
        let tree = read_tree(store, &snapshot.root_tree.id)?;
        let git_tree = export_tree(store, &repo, &tree, &mut tree_cache)?;

        let mut parent_commits = Vec::new();
        for parent in &snapshot.parents {
            if let Some(sha) = snapshot_to_git.get(&parent.id) {
                if let Ok(oid) = git2::Oid::from_str(sha) {
                    if let Ok(commit) = repo.find_commit(oid) {
                        parent_commits.push(commit);
                    }
                }
            }
        }
        let parent_refs: Vec<&git2::Commit<'_>> = parent_commits.iter().collect();

        let message = snapshot_message(&snapshot);
        let signature = signature_from_principal(&snapshot.author, &snapshot.created_at)?;
        let commit_oid = repo.commit(
            None,
            &signature,
            &signature,
            &message,
            &git_tree,
            &parent_refs,
        )?;
        let git_sha = commit_oid.to_string();
        snapshot_to_git.insert(snapshot_id, git_sha.clone());
        commits.push(ExportedCommit {
            snapshot_id,
            git_sha,
            message,
            created: true,
        });
    }

    let head_git_sha = snapshot_to_git
        .get(&options.tip_snapshot)
        .cloned()
        .ok_or_else(|| GitExportError::UnsupportedEntry {
            path: String::new(),
            detail: "tip snapshot missing from export map".to_owned(),
        })?;

    update_branch(&repo, &options.branch, &head_git_sha, force)?;

    Ok(ExportResult {
        commits,
        head_git_sha,
        snapshot_to_git,
        branch: options.branch,
    })
}

/// Returns the branch checked out in the Git repository at exactly `path`
/// (also when that branch has no commits yet), for callers that update "the
/// current branch" by default.
///
/// The repository is opened exactly as [`git_export`] opens its destination:
/// `path` itself (a working tree with `.git`, a linked worktree, or a bare or
/// admin directory), without searching parent directories and without reading
/// `GIT_DIR` or other `GIT_*` environment variables.
///
/// Returns `Ok(None)` when `path` is not a Git repository or its `HEAD` is
/// detached (or names something other than a local branch). Fails when the
/// repository exists but cannot be read, or when the branch name is not valid
/// UTF-8 (Git allows such names on Unix).
pub fn git_head_branch(path: &Path) -> io::Result<Option<String>> {
    // `Repository::open` is `git_repository_open_ext` with `NO_SEARCH` and
    // without `FROM_ENV`, exactly as `open_or_init_repository` opens it.
    let repo = match git2::Repository::open(path) {
        Ok(repo) => repo,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(None),
        Err(error) => return Err(io::Error::other(error.message().to_owned())),
    };
    let head = repo
        .find_reference("HEAD")
        .map_err(|error| io::Error::other(error.message().to_owned()))?;
    let Some(target) = head.symbolic_target_bytes() else {
        return Ok(None);
    };
    let Some(branch) = target.strip_prefix(b"refs/heads/") else {
        return Ok(None);
    };
    match std::str::from_utf8(branch) {
        Ok(branch) => Ok(Some(branch.to_owned())),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the checked-out branch name is not valid UTF-8",
        )),
    }
}

fn open_or_init_repository(
    path: &std::path::Path,
    init_if_missing: bool,
) -> GitExportResult<git2::Repository> {
    match git2::Repository::open(path) {
        Ok(repo) => Ok(repo),
        Err(_) if init_if_missing => {
            std::fs::create_dir_all(path).map_err(|err| git2::Error::from_str(&err.to_string()))?;
            // Prefer a non-bare working tree so `git checkout` is usable.
            Ok(git2::Repository::init(path)?)
        }
        Err(_) => Err(GitExportError::NotARepository {
            path: path.display().to_string(),
        }),
    }
}

fn update_branch(
    repo: &git2::Repository,
    branch: &str,
    tip_sha: &str,
    force: bool,
) -> GitExportResult<()> {
    let oid = git2::Oid::from_str(tip_sha)?;
    let commit = repo.find_commit(oid)?;
    let refname = format!("refs/heads/{branch}");
    // Capture HEAD state before creating the branch: when `init.defaultBranch`
    // matches the exported branch, HEAD resolves fine right after the ref
    // exists and the bootstrap checkout below would be skipped.
    let head_was_unborn = repo.head().is_err();
    // Plan the first checkout of a non-bare repository before moving any ref,
    // so a refused export leaves the destination repository unchanged.
    let bootstrap = match (head_was_unborn, repo.workdir()) {
        (true, Some(workdir)) => {
            let entries = repo.index()?.len();
            if entries > 0 {
                return Err(GitExportError::StagedIndex { entries });
            }
            let mut plan = CheckoutPlan::default();
            plan_bootstrap_checkout(repo, &commit.tree()?, workdir, "", &mut plan)?;
            if !plan.conflicts.is_empty() {
                return Err(GitExportError::WorktreeConflict {
                    paths: plan.conflicts,
                });
            }
            Some((workdir, plan.missing))
        }
        _ => None,
    };
    #[cfg(test)]
    if let Some(hook) = AFTER_BOOTSTRAP_PLAN.take() {
        hook();
    }
    let current = match repo.find_reference(&refname) {
        Ok(reference) => {
            let current = reference.peel_to_commit()?.id();
            if !force && current != oid && !repo.graph_descendant_of(oid, current)? {
                return Err(GitExportError::NonFastForward {
                    branch: branch.to_owned(),
                    current: current.to_string(),
                    exported: tip_sha.to_owned(),
                });
            }
            Some(current)
        }
        Err(error) if error.code() == git2::ErrorCode::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    // Write only the files that do not exist yet, with the exported bytes.
    // Existing paths already hold those bytes; leaving them alone keeps
    // checkout filters (for example autocrlf) and mode changes from rewriting
    // them, and nothing outside the exported tree is touched. The files are
    // written before the branch, HEAD and index change, so a write that fails
    // part-way leaves an unborn repository: a retry finds the files written
    // so far identical and creates the rest.
    if let Some((workdir, missing)) = &bootstrap {
        for file in missing {
            write_missing_file(repo, workdir, file)?;
        }
    }
    match current {
        // Refuse a concurrent Git writer that moved the tip after validation.
        Some(current) => {
            repo.reference_matching(&refname, oid, true, current, "sorrel git export")?;
        }
        None => {
            repo.reference(&refname, oid, false, "sorrel git export")?;
        }
    }
    // Point HEAD at the branch when this is a fresh repo with no HEAD target yet.
    if head_was_unborn {
        repo.set_head(&refname)?;
        if bootstrap.is_some() {
            // Align the index with the checked-out tree; otherwise a fresh
            // colocated repo is left with an empty index and the next `git
            // commit` would silently delete every exported file.
            let mut index = repo.index()?;
            index.read_tree(&commit.tree()?)?;
            index.write()?;
        }
    }
    Ok(())
}

/// A test hook that changes the working tree mid-export.
#[cfg(test)]
type WorktreeHook = Box<dyn FnOnce()>;
/// A test hook that acts on the path of a file whose write fails.
#[cfg(test)]
type FailedWriteHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    /// Runs once after the first checkout is planned, so tests can change the
    /// working tree the way a concurrent writer would.
    static AFTER_BOOTSTRAP_PLAN: std::cell::Cell<Option<WorktreeHook>> =
        const { std::cell::Cell::new(None) };
    /// When set, the next file write stops after half of its bytes, runs the
    /// closure with the file's path (to act as a concurrent process could),
    /// and fails, as a full disk or a file-size limit would.
    static FAIL_NEXT_FILE_WRITE: std::cell::Cell<Option<FailedWriteHook>> =
        const { std::cell::Cell::new(None) };
    /// When set, removing the next incomplete file fails.
    static FAIL_NEXT_FILE_REMOVAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// When set, checking whether the next incomplete file is still at its
    /// path fails, as a lookup in a directory that lost search permission
    /// would.
    static FAIL_NEXT_IDENTITY_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Writes `bytes` to the newly created checkout file at `path`.
fn write_file_contents(handle: &mut fs::File, path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(test)]
    if let Some(during_failure) = FAIL_NEXT_FILE_WRITE.take() {
        io::Write::write_all(handle, &bytes[..bytes.len() / 2])?;
        during_failure(path);
        return Err(io::Error::other("injected write failure"));
    }
    #[cfg(not(test))]
    let _ = path;
    io::Write::write_all(handle, bytes)
}

/// Removes the incomplete checkout file at `path`.
fn remove_incomplete_file(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_NEXT_FILE_REMOVAL.take() {
        return Err(io::Error::other("injected removal failure"));
    }
    fs::remove_file(path)
}

/// Working-tree paths for the first checkout of an exported commit.
#[derive(Default)]
struct CheckoutPlan {
    /// Existing paths whose contents differ from the commit.
    conflicts: Vec<String>,
    /// Files in the commit that do not exist in the working tree yet.
    missing: Vec<MissingFile>,
}

/// An exported file to create during the first checkout.
struct MissingFile {
    /// `/`-separated path relative to the working tree. Every component was
    /// checked with [`check_worktree_name`], so none contains a separator.
    path: String,
    blob: git2::Oid,
    executable: bool,
}

/// Creates `file` under `workdir` with its exact blob bytes. Each parent
/// directory is created one component at a time and must be a real
/// directory, not a symlink, so the file cannot land outside the working
/// tree even if a parent changed after planning (Git checks leading paths the
/// same way). `create_new` refuses anything that appeared at the file's path
/// instead of overwriting it. If writing the bytes fails, the incomplete file
/// is removed so a retry can create it again; if it cannot be removed, the
/// error names it.
fn write_missing_file(
    repo: &git2::Repository,
    workdir: &Path,
    file: &MissingFile,
) -> GitExportResult<()> {
    let io_error = |error: io::Error| -> GitExportError {
        git2::Error::from_str(&format!("{}: {error}", file.path)).into()
    };
    let mut path = workdir.to_path_buf();
    let mut components = file.path.split('/').peekable();
    while let Some(name) = components.next() {
        path.push(name);
        if components.peek().is_some() {
            ensure_real_directory(&path).map_err(io_error)?;
        }
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Like Git, request 0777/0666 and let the umask narrow it.
        options.mode(if file.executable { 0o777 } else { 0o666 });
    }
    let blob = repo.find_blob(file.blob)?;
    let mut handle = options.open(&path).map_err(io_error)?;
    if let Err(error) = write_file_contents(&mut handle, &path, blob.content()) {
        // This call created the file, so remove the incomplete copy; a retry
        // would otherwise refuse it as a differing existing file. A file that
        // replaced it meanwhile is not ours and stays.
        let created = handle.metadata();
        drop(handle);
        let cleanup = created.and_then(|created| {
            if still_at_path(&created, &path)? {
                remove_incomplete_file(&path)
            } else {
                Ok(())
            }
        });
        return Err(match cleanup {
            Ok(()) => io_error(error),
            Err(cleanup_error) => git2::Error::from_str(&format!(
                "{path_name}: {error}; the incomplete file could not be removed ({cleanup_error}); move it aside before exporting again",
                path_name = file.path
            ))
            .into(),
        });
    }
    Ok(())
}

/// Whether `path` still refers to the file described by `created`: false
/// when another file replaced it or nothing is there any more. A lookup that
/// fails for another reason is an error, so the caller reports that the
/// incomplete file may remain. Only Unix exposes a file identity to compare;
/// elsewhere the path is assumed unchanged.
fn still_at_path(created: &fs::Metadata, path: &Path) -> io::Result<bool> {
    #[cfg(test)]
    if FAIL_NEXT_IDENTITY_CHECK.take() {
        return Err(io::Error::other("injected identity check failure"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match fs::symlink_metadata(path) {
            Ok(now) => Ok(now.dev() == created.dev() && now.ino() == created.ino()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (created, path);
        Ok(true)
    }
}

/// Creates `dir` if needed and requires it to be a directory, not a symlink.
fn ensure_real_directory(dir: &Path) -> io::Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if fs::symlink_metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} is not a directory (or is a symlink)",
            dir.display()
        )))
    }
}

/// Compares `tree` with the working tree under `dir`. A file with other
/// bytes, or a directory, symlink or other entry where the tree has a file
/// (or a non-directory where it has a directory), is a conflict. Absent files
/// are recorded as missing; byte-identical files need no change. Entry names
/// that are unsafe as working-tree file names, and entries other than
/// regular files and directories, refuse the export before the working tree
/// is read.
fn plan_bootstrap_checkout(
    repo: &git2::Repository,
    tree: &git2::Tree<'_>,
    dir: &Path,
    prefix: &str,
    plan: &mut CheckoutPlan,
) -> GitExportResult<()> {
    for entry in tree.iter() {
        let name = entry.name().map_err(|_| GitExportError::UnsupportedEntry {
            path: prefix.to_owned(),
            detail: "non-UTF-8 entry name".to_owned(),
        })?;
        let display = format!("{prefix}{name}");
        let unsupported = |detail: String| GitExportError::UnsupportedEntry {
            path: display.clone(),
            detail,
        };
        check_worktree_name(name, cfg!(windows)).map_err(unsupported)?;
        let is_tree = match (entry.kind(), entry.filemode()) {
            (Some(git2::ObjectType::Tree), _) => true,
            (Some(git2::ObjectType::Blob), 0o100644 | 0o100755) => false,
            (_, mode) => {
                return Err(unsupported(format!(
                    "cannot check out Git entry mode {mode:o}"
                )))
            }
        };
        let path = dir.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(git2::Error::from_str(&format!("{display}: {error}")).into()),
        };
        match (is_tree, metadata) {
            (true, metadata) if metadata.as_ref().is_none_or(fs::Metadata::is_dir) => {
                let subtree = repo.find_tree(entry.id())?;
                plan_bootstrap_checkout(repo, &subtree, &path, &format!("{display}/"), plan)?;
            }
            (false, None) => plan.missing.push(MissingFile {
                path: display,
                blob: entry.id(),
                executable: entry.filemode() == 0o100755,
            }),
            (false, Some(metadata))
                if metadata.is_file()
                    && git2::Oid::hash_file(git2::ObjectType::Blob, &path)? == entry.id() => {}
            _ => plan.conflicts.push(display),
        }
    }
    Ok(())
}

/// Rejects a Git tree entry name that is not a safe single file name inside
/// the working tree, following the rules Git and libgit2 apply on checkout:
/// no empty, `.` or `..` names, no separators or NUL, and no alias of `.git`
/// on any platform (case-insensitive, NTFS short names, alternate streams,
/// trailing dots or spaces, and HFS+ ignored characters). With
/// `windows_rules`, backslashes, characters Windows reserves, trailing dots
/// or spaces, and device names such as `CON` or `aux.txt` are rejected too.
fn check_worktree_name(name: &str, windows_rules: bool) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(format!("invalid file name {name:?}"));
    }
    if name.contains(['/', '\0']) {
        return Err(format!("file name {name:?} contains a separator or NUL"));
    }
    // HFS+ ignores these code points when comparing names.
    let folded: String = name
        .chars()
        .filter(|c| {
            !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')
        })
        .collect::<String>()
        .to_lowercase();
    let stream_base = folded.split(':').next().unwrap_or_default();
    let trimmed = stream_base.trim_end_matches(['.', ' ']);
    if trimmed == ".git" || trimmed == "git~1" {
        return Err(format!(
            "file name {name:?} would refer to the .git directory"
        ));
    }
    if windows_rules {
        if name.contains(|c: char| c < ' ' || "<>:\"\\|?*".contains(c)) {
            return Err(format!(
                "file name {name:?} contains a character Windows reserves"
            ));
        }
        if name.ends_with(['.', ' ']) {
            return Err(format!("file name {name:?} ends with a dot or space"));
        }
        let stem = folded.split('.').next().unwrap_or_default().trim_end();
        let device = matches!(stem, "con" | "prn" | "aux" | "nul")
            || ((stem.starts_with("com") || stem.starts_with("lpt"))
                && stem.len() == 4
                && matches!(stem.as_bytes()[3], b'1'..=b'9'));
        if device {
            return Err(format!(
                "file name {name:?} is a reserved Windows device name"
            ));
        }
    }
    Ok(())
}

/// Returns ancestors of `tip` (including `tip`) in topological order: parents first.
fn topological_ancestors(
    store: &impl ObjectStore,
    tip: ObjectId,
) -> GitExportResult<Vec<ObjectId>> {
    let ancestors = collect_ancestors(store, tip)?;
    let mut indegree: BTreeMap<ObjectId, usize> = BTreeMap::new();
    let mut children: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();

    for id in &ancestors {
        indegree.entry(*id).or_insert(0);
        let snapshot = read_snapshot(store, id)?;
        for parent in &snapshot.parents {
            if ancestors.contains(&parent.id) {
                *indegree.entry(*id).or_insert(0) += 1;
                children.entry(parent.id).or_default().push(*id);
            }
        }
    }

    let mut queue: VecDeque<ObjectId> = indegree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(id, _)| *id)
        .collect();
    // Stable order among roots.
    let mut roots: Vec<ObjectId> = queue.drain(..).collect();
    roots.sort();
    queue.extend(roots);

    let mut ordered = Vec::with_capacity(ancestors.len());
    let mut seen = BTreeSet::new();
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id) {
            continue;
        }
        ordered.push(id);
        if let Some(kids) = children.get(&id) {
            let mut next = kids.clone();
            next.sort();
            for child in next {
                if let Some(deg) = indegree.get_mut(&child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        queue.push_back(child);
                    }
                }
            }
        }
    }

    if ordered.len() != ancestors.len() {
        // Cycle or incomplete graph — fall back to sorted ids (still deterministic).
        let mut fallback: Vec<_> = ancestors.into_iter().collect();
        fallback.sort();
        return Ok(fallback);
    }
    Ok(ordered)
}

fn snapshot_message(snapshot: &Snapshot) -> String {
    snapshot
        .message
        .as_deref()
        .filter(|m| !m.is_empty())
        .unwrap_or("(no message)")
        .to_owned()
}

fn signature_from_principal(
    author: &Principal,
    created_at: &str,
) -> GitExportResult<git2::Signature<'static>> {
    let (name, email) = parse_identity(author);
    let time = rfc3339_to_git_time(created_at);
    Ok(git2::Signature::new(&name, &email, &time)?)
}

fn parse_identity(author: &Principal) -> (String, String) {
    // Prefer "Name <email>" embedded in id (matches git_import).
    if let Some((name, email)) = split_angle_email(&author.id) {
        return (name, email);
    }
    if let Some(display) = author.display_name.as_deref() {
        if let Some((name, email)) = split_angle_email(display) {
            return (name, email);
        }
        return (display.to_owned(), format!("{display}@sorrel.local"));
    }
    (
        author.id.clone(),
        format!("{}@sorrel.local", author.id.replace(' ', "_")),
    )
}

fn split_angle_email(value: &str) -> Option<(String, String)> {
    let start = value.find('<')?;
    let end = value.find('>')?;
    if end <= start + 1 {
        return None;
    }
    let name = value[..start].trim();
    let email = value[start + 1..end].trim();
    if name.is_empty() || email.is_empty() {
        return None;
    }
    Some((name.to_owned(), email.to_owned()))
}

fn rfc3339_to_git_time(value: &str) -> git2::Time {
    // Expect `YYYY-MM-DDTHH:MM:SSZ` as produced by git_import / CLI.
    let secs = parse_rfc3339_secs(value).unwrap_or(0);
    git2::Time::new(secs, 0)
}

fn parse_rfc3339_secs(value: &str) -> Option<i64> {
    let value = value.trim().trim_end_matches('Z');
    let (date, time) = value.split_once('T')?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    let mut t = time.split(':');
    let hour: u32 = t.next()?.parse().ok()?;
    let minute: u32 = t.next()?.parse().ok()?;
    let second: u32 = t.next()?.parse().ok()?;
    let days = days_from_civil(year, month, day)?;
    Some(days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn export_tree<'repo>(
    store: &impl ObjectStore,
    repo: &'repo git2::Repository,
    tree: &Tree,
    cache: &mut BTreeMap<ObjectId, git2::Oid>,
) -> GitExportResult<git2::Tree<'repo>> {
    if let Some(oid) = cache.get(&tree.id) {
        return Ok(repo.find_tree(*oid)?);
    }

    let mut builder = repo.treebuilder(None)?;
    for entry in &tree.entries {
        insert_tree_entry(store, repo, &mut builder, entry, cache)?;
    }
    let oid = builder.write()?;
    cache.insert(tree.id, oid);
    Ok(repo.find_tree(oid)?)
}

fn insert_tree_entry(
    store: &impl ObjectStore,
    repo: &git2::Repository,
    builder: &mut git2::TreeBuilder<'_>,
    entry: &TreeEntry,
    cache: &mut BTreeMap<ObjectId, git2::Oid>,
) -> GitExportResult<()> {
    let path_display = entry.path.to_string_lossy().replace('\\', "/");
    match entry.object.kind {
        ObjectKind::Blob => {
            let blob = read_blob(store, &entry.object.id)?;
            let oid = repo.blob(&blob.content)?;
            let filemode = match entry.mode {
                crate::EntryMode::Executable => 0o100755,
                _ => 0o100644,
            };
            builder.insert(&entry.name, oid, filemode)?;
        }
        ObjectKind::Tree => {
            let child = read_tree(store, &entry.object.id)?;
            let child_tree = export_tree(store, repo, &child, cache)?;
            builder.insert(&entry.name, child_tree.id(), 0o040000)?;
        }
        other => {
            return Err(GitExportError::UnsupportedEntry {
                path: path_display,
                detail: format!("object kind {other:?}"),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        git_import, write_blob, write_snapshot, write_tree, EntryMode, EntryType, GitImportOptions,
        InMemoryObjectStore, SnapshotOptions, TreeEntry,
    };
    use std::process::Command;
    use tempfile::TempDir;

    fn git(cwd: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Exporter")
            .env("GIT_AUTHOR_EMAIL", "exporter@example.com")
            .env("GIT_COMMITTER_NAME", "Exporter")
            .env("GIT_COMMITTER_EMAIL", "exporter@example.com")
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn make_sorrel_history(store: &InMemoryObjectStore) -> ObjectId {
        let blob1 = write_blob(store, b"one\n").unwrap();
        let tree1 = write_tree(
            store,
            vec![TreeEntry {
                name: "a.txt".into(),
                path: "a.txt".into(),
                entry_type: EntryType::File,
                object: crate::ObjectRef::new(ObjectKind::Blob, blob1.id),
                mode: EntryMode::Normal,
                size: Some(blob1.size()),
                content_hash: Some(blob1.content_hash),
            }],
        )
        .unwrap();
        let mut opts = SnapshotOptions::new("repo_export");
        opts.message = Some("first".into());
        opts.created_at = "2024-01-01T00:00:00Z".into();
        let snap1 = write_snapshot(store, tree1.id, opts).unwrap();

        let blob2 = write_blob(store, b"two\n").unwrap();
        let tree2 = write_tree(
            store,
            vec![TreeEntry {
                name: "a.txt".into(),
                path: "a.txt".into(),
                entry_type: EntryType::File,
                object: crate::ObjectRef::new(ObjectKind::Blob, blob2.id),
                mode: EntryMode::Normal,
                size: Some(blob2.size()),
                content_hash: Some(blob2.content_hash),
            }],
        )
        .unwrap();
        let mut opts = SnapshotOptions::new("repo_export");
        opts.parents = vec![crate::ObjectRef::new(ObjectKind::Snapshot, snap1.id)];
        opts.message = Some("second".into());
        opts.created_at = "2024-01-02T00:00:00Z".into();
        write_snapshot(store, tree2.id, opts).unwrap().id
    }

    fn snapshot_of_files(store: &InMemoryObjectStore, files: &[(&str, &[u8])]) -> ObjectId {
        let source = TempDir::new().unwrap();
        for (path, bytes) in files {
            let path = source.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let tree = crate::write_tree_from_directory(store, source.path()).unwrap();
        let mut opts = SnapshotOptions::new("repo_export");
        opts.created_at = "2024-01-01T00:00:00Z".into();
        write_snapshot(store, tree.id, opts).unwrap().id
    }

    #[test]
    fn first_checkout_refuses_to_overwrite_differing_files() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(
            &store,
            &[("a.txt", b"recorded\n"), ("dir/b.txt", b"recorded b\n")],
        );
        let dest = TempDir::new().unwrap();
        git2::Repository::init(dest.path()).unwrap();
        std::fs::write(dest.path().join("a.txt"), b"unrecorded work\n").unwrap();
        std::fs::create_dir(dest.path().join("dir")).unwrap();
        std::fs::write(dest.path().join("dir/b.txt"), b"local b\n").unwrap();

        let error = git_export(&store, GitExportOptions::new(dest.path(), tip)).unwrap_err();
        match error {
            GitExportError::WorktreeConflict { paths } => {
                assert_eq!(paths, ["a.txt", "dir/b.txt"]);
            }
            other => panic!("expected a worktree conflict, got {other:?}"),
        }
        assert_eq!(
            std::fs::read(dest.path().join("a.txt")).unwrap(),
            b"unrecorded work\n"
        );
        assert_eq!(
            std::fs::read(dest.path().join("dir/b.txt")).unwrap(),
            b"local b\n"
        );
        let repo = git2::Repository::open(dest.path()).unwrap();
        assert!(
            repo.find_reference("refs/heads/main").is_err(),
            "a refused export must not create the branch"
        );
        assert!(repo.head().is_err(), "HEAD stays unborn");
    }

    #[test]
    fn first_checkout_keeps_identical_and_unrelated_files() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"same\n"), ("dir/b.txt", b"b\n")]);
        let dest = TempDir::new().unwrap();
        git2::Repository::init(dest.path()).unwrap();
        std::fs::write(dest.path().join("a.txt"), b"same\n").unwrap();
        std::fs::write(dest.path().join("notes.txt"), b"mine\n").unwrap();

        git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("export");

        assert_eq!(std::fs::read(dest.path().join("a.txt")).unwrap(), b"same\n");
        assert_eq!(
            std::fs::read(dest.path().join("dir/b.txt")).unwrap(),
            b"b\n"
        );
        assert_eq!(
            std::fs::read(dest.path().join("notes.txt")).unwrap(),
            b"mine\n"
        );
        let repo = git2::Repository::open(dest.path()).unwrap();
        assert_eq!(repo.head().unwrap().shorthand().unwrap(), "main");
    }

    #[test]
    fn first_checkout_refuses_to_replace_staged_index_entries() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"recorded\n")]);
        let dest = TempDir::new().unwrap();
        let repo = git2::Repository::init(dest.path()).unwrap();
        std::fs::write(dest.path().join("staged.txt"), b"staged\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("staged.txt")).unwrap();
        index.write().unwrap();
        std::fs::write(dest.path().join("staged.txt"), b"edited after staging\n").unwrap();

        let error = git_export(&store, GitExportOptions::new(dest.path(), tip)).unwrap_err();
        assert!(
            matches!(error, GitExportError::StagedIndex { entries: 1 }),
            "{error:?}"
        );
        assert_eq!(
            std::fs::read(dest.path().join("staged.txt")).unwrap(),
            b"edited after staging\n"
        );
        assert!(!dest.path().join("a.txt").exists());
        assert!(repo.find_reference("refs/heads/main").is_err());
        assert_eq!(repo.index().unwrap().len(), 1, "staged entry is kept");
    }

    #[test]
    fn first_checkout_leaves_identical_files_unfiltered() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"one\ntwo\n"), ("new.txt", b"new\n")]);
        let dest = TempDir::new().unwrap();
        git2::Repository::init(dest.path()).unwrap();
        // An untracked attributes file asks Git to write CRLF on checkout.
        std::fs::write(dest.path().join(".gitattributes"), b"* text eol=crlf\n").unwrap();
        std::fs::write(dest.path().join("a.txt"), b"one\ntwo\n").unwrap();

        git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("export");

        assert_eq!(
            std::fs::read(dest.path().join("a.txt")).unwrap(),
            b"one\ntwo\n",
            "an existing identical file is not rewritten"
        );
        assert!(
            dest.path().join("new.txt").is_file(),
            "missing files are created"
        );
    }

    #[test]
    fn first_checkout_creates_missing_files_with_literal_names() {
        // Each name is exported alone, so it is the only file to create.
        let mut names = vec!["[x]", "with space", "-dash", "nested/ä.txt"];
        // Windows cannot create these names.
        if !cfg!(windows) {
            names.extend(["a\\b", "star*"]);
        }
        for name in names {
            let store = InMemoryObjectStore::new();
            let tip = snapshot_of_files(&store, &[(name, b"content\n")]);
            let dest = TempDir::new().unwrap();
            git2::Repository::init(dest.path()).unwrap();

            git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("export");

            assert_eq!(
                std::fs::read(dest.path().join(name)).unwrap(),
                b"content\n",
                "{name} must be written"
            );
            let repo = git2::Repository::open(dest.path()).unwrap();
            let statuses = repo.statuses(None).unwrap();
            let dirty: Vec<_> = statuses
                .iter()
                .filter_map(|s| s.path().ok().map(str::to_owned))
                .collect();
            assert!(dirty.is_empty(), "{name}: working tree differs: {dirty:?}");
        }
    }

    /// Writes a tree object without libgit2's tree-builder name checks, as a
    /// crafted or foreign Git commit can contain.
    fn raw_tree(repo: &git2::Repository, entries: &[(&str, &str, git2::Oid)]) -> git2::Oid {
        let mut bytes = Vec::new();
        for (mode, name, oid) in entries {
            bytes.extend_from_slice(format!("{mode} {name}\0").as_bytes());
            bytes.extend_from_slice(oid.as_bytes());
        }
        repo.odb()
            .unwrap()
            .write(git2::ObjectType::Tree, &bytes)
            .unwrap()
    }

    fn files_named(root: &Path, name: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_name() == name {
                found.push(path.clone());
            }
            if entry.file_type().unwrap().is_dir() {
                found.extend(files_named(&path, name));
            }
        }
        found
    }

    #[test]
    fn first_checkout_refuses_entry_names_unsafe_for_the_worktree() {
        for name in ["..", ".git", ".GIT", ".git.", "git~1", "a/b"] {
            let outer = TempDir::new().unwrap();
            let dest = outer.path().join("dest");
            let repo = git2::Repository::init(&dest).unwrap();
            // A mapped commit whose tree holds `<name>/escaped.txt`.
            let blob = repo.blob(b"escaped\n").unwrap();
            let inner = raw_tree(&repo, &[("100644", "escaped.txt", blob)]);
            let root = raw_tree(&repo, &[("40000", name, inner)]);
            let signature = git2::Signature::now("Crafted", "crafted@example.com").unwrap();
            let commit = repo
                .commit(
                    None,
                    &signature,
                    &signature,
                    "crafted",
                    &repo.find_tree(root).unwrap(),
                    &[],
                )
                .unwrap();
            let store = InMemoryObjectStore::new();
            let tip = snapshot_of_files(&store, &[("unused.txt", b"unused\n")]);
            let mut options = GitExportOptions::new(&dest, tip);
            options.snapshot_to_git.insert(tip, commit.to_string());

            let error = git_export(&store, options).unwrap_err();

            assert!(
                files_named(outer.path(), "escaped.txt").is_empty(),
                "{name}: nothing may be written"
            );
            assert!(
                matches!(error, GitExportError::UnsupportedEntry { .. }),
                "{name}: {error:?}"
            );
            assert!(repo.head().is_err(), "{name}: HEAD stays unborn");
        }
    }

    #[test]
    fn worktree_entry_names_follow_git_checkout_rules() {
        for name in [
            "",
            ".",
            "..",
            "a/b",
            "a\0b",
            ".git",
            ".Git",
            ".git ",
            "git~1",
            ".git::$INDEX_ALLOCATION",
        ] {
            assert!(check_worktree_name(name, false).is_err(), "{name:?}");
        }
        for name in [
            "a\\b",
            "a:b",
            "con",
            "aux.txt",
            "COM1",
            "trailing.",
            "trailing ",
            "star*",
        ] {
            assert!(check_worktree_name(name, false).is_ok(), "{name:?}");
            assert!(
                check_worktree_name(name, true).is_err(),
                "{name:?} on Windows"
            );
        }
        for name in ["a.txt", ".gitignore", "git", "console", "com10", "nested ä"] {
            assert!(check_worktree_name(name, true).is_ok(), "{name:?}");
        }
    }

    #[test]
    fn first_checkout_failed_write_leaves_the_destination_retryable() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"aaaa\n"), ("b.txt", b"bbbb\n")]);
        let dest = TempDir::new().unwrap();
        let repo = git2::Repository::init(dest.path()).unwrap();
        // Writing `a.txt`, the first missing file, fails after half its bytes.
        FAIL_NEXT_FILE_WRITE.set(Some(Box::new(|_| {})));

        git_export(&store, GitExportOptions::new(dest.path(), tip)).unwrap_err();

        assert!(repo.head().is_err(), "HEAD stays unborn");
        assert_eq!(repo.index().unwrap().len(), 0);

        // Once the cause is fixed, a retry completes the checkout.
        git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("retry");

        assert_eq!(std::fs::read(dest.path().join("a.txt")).unwrap(), b"aaaa\n");
        assert_eq!(std::fs::read(dest.path().join("b.txt")).unwrap(), b"bbbb\n");
        let repo = git2::Repository::open(dest.path()).unwrap();
        assert_eq!(repo.index().unwrap().len(), 2);
        assert!(repo.statuses(None).unwrap().is_empty());
    }

    #[test]
    fn first_checkout_names_an_incomplete_file_it_cannot_remove() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"aaaa\n")]);
        let dest = TempDir::new().unwrap();
        let repo = git2::Repository::init(dest.path()).unwrap();
        FAIL_NEXT_FILE_WRITE.set(Some(Box::new(|_| {})));
        FAIL_NEXT_FILE_REMOVAL.set(true);

        let message = git_export(&store, GitExportOptions::new(dest.path(), tip))
            .unwrap_err()
            .to_string();

        assert!(message.contains("injected write failure"), "{message}");
        assert!(
            message.contains("a.txt") && message.contains("move it aside"),
            "the error names the leftover file: {message}"
        );
        assert!(repo.head().is_err(), "HEAD stays unborn");

        // Moving the incomplete file aside, as the error says, makes the
        // retry succeed.
        std::fs::rename(dest.path().join("a.txt"), dest.path().join("a.txt.partial")).unwrap();
        git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("retry");
        assert_eq!(std::fs::read(dest.path().join("a.txt")).unwrap(), b"aaaa\n");
    }

    #[test]
    fn first_checkout_names_an_incomplete_file_it_cannot_identify() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"aaaa\n")]);
        let dest = TempDir::new().unwrap();
        git2::Repository::init(dest.path()).unwrap();
        FAIL_NEXT_FILE_WRITE.set(Some(Box::new(|_| {})));
        FAIL_NEXT_IDENTITY_CHECK.set(true);

        let message = git_export(&store, GitExportOptions::new(dest.path(), tip))
            .unwrap_err()
            .to_string();

        assert!(message.contains("injected write failure"), "{message}");
        assert!(
            message.contains("a.txt") && message.contains("move it aside"),
            "the error names the file that may remain: {message}"
        );
        assert!(
            dest.path().join("a.txt").exists(),
            "an unverified file is kept"
        );
    }

    #[cfg(unix)]
    #[test]
    fn first_checkout_keeps_a_file_that_replaced_its_failed_write() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"aaaa\n")]);
        let dest = TempDir::new().unwrap();
        git2::Repository::init(dest.path()).unwrap();
        // While the export writes `a.txt`, an editor saves over it atomically.
        FAIL_NEXT_FILE_WRITE.set(Some(Box::new(|path: &Path| {
            let saved = path.with_extension("save");
            std::fs::write(&saved, b"user\n").unwrap();
            std::fs::rename(saved, path).unwrap();
        })));

        git_export(&store, GitExportOptions::new(dest.path(), tip)).unwrap_err();

        assert_eq!(std::fs::read(dest.path().join("a.txt")).unwrap(), b"user\n");
    }

    #[test]
    fn first_checkout_refused_late_leaves_the_destination_retryable() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("a.txt", b"a\n"), ("b.txt", b"b\n")]);
        let dest = TempDir::new().unwrap();
        let repo = git2::Repository::init(dest.path()).unwrap();
        // `b.txt` appears after planning, while `a.txt` is still missing.
        let late = dest.path().join("b.txt");
        AFTER_BOOTSTRAP_PLAN.set(Some(Box::new(move || {
            std::fs::write(late, b"local\n").unwrap();
        })));

        git_export(&store, GitExportOptions::new(dest.path(), tip)).unwrap_err();

        assert_eq!(
            std::fs::read(dest.path().join("b.txt")).unwrap(),
            b"local\n"
        );
        assert!(
            repo.find_reference("refs/heads/main").is_err(),
            "a refused checkout must not publish the branch"
        );
        assert!(repo.head().is_err(), "HEAD stays unborn");
        assert_eq!(repo.index().unwrap().len(), 0);

        // After the local file is moved away, a retry completes the checkout.
        std::fs::remove_file(dest.path().join("b.txt")).unwrap();
        git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("retry");

        assert_eq!(std::fs::read(dest.path().join("a.txt")).unwrap(), b"a\n");
        assert_eq!(std::fs::read(dest.path().join("b.txt")).unwrap(), b"b\n");
        let repo = git2::Repository::open(dest.path()).unwrap();
        assert_eq!(repo.head().unwrap().shorthand().unwrap(), "main");
        assert_eq!(repo.index().unwrap().len(), 2);
        assert!(repo.statuses(None).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn first_checkout_does_not_follow_a_parent_symlinked_after_planning() {
        let store = InMemoryObjectStore::new();
        let tip = snapshot_of_files(&store, &[("dir/f.txt", b"f\n")]);
        let outer = TempDir::new().unwrap();
        let elsewhere = outer.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let dest = outer.path().join("dest");
        let repo = git2::Repository::init(&dest).unwrap();
        let link = dest.join("dir");
        AFTER_BOOTSTRAP_PLAN.set(Some(Box::new(move || {
            std::os::unix::fs::symlink(&elsewhere, link).unwrap();
        })));

        git_export(&store, GitExportOptions::new(&dest, tip)).unwrap_err();

        assert!(
            files_named(outer.path(), "f.txt").is_empty(),
            "nothing is written through the symlink"
        );
        assert!(repo.head().is_err(), "HEAD stays unborn");
    }

    #[cfg(unix)]
    #[test]
    fn first_checkout_creates_executable_files() {
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let source = TempDir::new().unwrap();
        let script = source.path().join("run.sh");
        std::fs::write(&script, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tree = crate::write_tree_from_directory(&store, source.path()).unwrap();
        let tip = write_snapshot(&store, tree.id, SnapshotOptions::new("repo_export"))
            .unwrap()
            .id;
        let dest = TempDir::new().unwrap();
        git2::Repository::init(dest.path()).unwrap();

        git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("export");

        let mode = std::fs::metadata(dest.path().join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o100, 0, "owner execute bit is set: {mode:o}");
    }

    #[test]
    fn exports_linear_history_to_git() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let dest = TempDir::new().unwrap();

        let result = git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("export");
        assert_eq!(result.commits.len(), 2);
        assert!(result.commits.iter().all(|c| c.created));
        assert_eq!(result.commits[0].message, "first");
        assert_eq!(result.commits[1].message, "second");
        assert_eq!(result.branch, "main");

        // The fresh checkout must populate the index too, or the next `git
        // commit` in a colocated repo would delete the exported files.
        let ls = Command::new("git")
            .args(["ls-files"])
            .current_dir(dest.path())
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&ls.stdout).contains("a.txt"));

        git(dest.path(), &["checkout", "main"]);
        let content = std::fs::read_to_string(dest.path().join("a.txt")).unwrap();
        assert_eq!(content, "two\n");

        let log = Command::new("git")
            .args(["log", "--oneline", "--reverse"])
            .current_dir(dest.path())
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&log.stdout);
        assert!(log.contains("first"));
        assert!(log.contains("second"));
    }

    #[test]
    fn reexport_reuses_existing_map() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let dest = TempDir::new().unwrap();

        let first = git_export(&store, GitExportOptions::new(dest.path(), tip)).expect("export");
        let mut options = GitExportOptions::new(dest.path(), tip);
        options.snapshot_to_git = first.snapshot_to_git.clone();
        let second = git_export(&store, options).expect("re-export");
        assert!(second.commits.iter().all(|c| !c.created));
        assert_eq!(second.head_git_sha, first.head_git_sha);
    }

    #[test]
    fn export_guard_preserves_git_only_commits_unless_forced() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let dest = TempDir::new().unwrap();
        let first = git_export(&store, GitExportOptions::new(dest.path(), tip)).unwrap();
        git(
            dest.path(),
            &["commit", "--allow-empty", "-m", "Git-only work"],
        );
        let repo = git2::Repository::open(dest.path()).unwrap();
        let git_only_tip = repo.refname_to_id("refs/heads/main").unwrap();
        let mut options = GitExportOptions::new(dest.path(), tip);
        options.snapshot_to_git = first.snapshot_to_git;
        assert!(matches!(
            git_export(&store, options.clone()),
            Err(GitExportError::NonFastForward { .. })
        ));
        assert_eq!(repo.refname_to_id("refs/heads/main").unwrap(), git_only_tip);
        let forced = git_export_with_force(&store, options, true).unwrap();
        assert_eq!(
            repo.refname_to_id("refs/heads/main").unwrap().to_string(),
            forced.head_git_sha
        );
        assert_ne!(forced.head_git_sha, git_only_tip.to_string());
    }

    #[test]
    fn round_trip_import_then_export() {
        let git_src = TempDir::new().unwrap();
        let root = git_src.path();
        git(root, &["init"]);
        git(root, &["config", "user.email", "rt@example.com"]);
        git(root, &["config", "user.name", "RoundTrip"]);
        std::fs::write(root.join("x.txt"), b"hello\n").unwrap();
        git(root, &["add", "x.txt"]);
        git(root, &["commit", "-m", "imported"]);

        let store = InMemoryObjectStore::new();
        let imported =
            git_import(&store, GitImportOptions::new(root, "repo_roundtrip")).expect("import");

        let dest = TempDir::new().unwrap();
        let exported = git_export(
            &store,
            GitExportOptions::new(dest.path(), imported.head_snapshot),
        )
        .expect("export");
        // empty base + imported commit
        assert!(!exported.commits.is_empty());
        git(dest.path(), &["checkout", "main"]);
        assert_eq!(
            std::fs::read_to_string(dest.path().join("x.txt")).unwrap(),
            "hello\n"
        );
    }

    #[test]
    fn export_to_fresh_repo_ignores_foreign_shas() {
        let git_src = TempDir::new().unwrap();
        let root = git_src.path();
        git(root, &["init"]);
        git(root, &["config", "user.email", "rt@example.com"]);
        git(root, &["config", "user.name", "RoundTrip"]);
        std::fs::write(root.join("x.txt"), b"hello\n").unwrap();
        git(root, &["add", "x.txt"]);
        git(root, &["commit", "-m", "imported"]);

        let store = InMemoryObjectStore::new();
        let imported =
            git_import(&store, GitImportOptions::new(root, "repo_foreign_map")).expect("import");

        let dest = TempDir::new().unwrap();
        let mut options = GitExportOptions::new(dest.path(), imported.head_snapshot);
        options.snapshot_to_git = imported
            .git_to_snapshot
            .iter()
            .map(|(sha, id)| (*id, sha.clone()))
            .collect();
        let exported = git_export(&store, options).expect("export");
        assert!(exported.commits.iter().any(|c| c.created));
        git(dest.path(), &["checkout", "main"]);
        assert_eq!(
            std::fs::read_to_string(dest.path().join("x.txt")).unwrap(),
            "hello\n"
        );
    }

    #[test]
    fn head_branch_reads_exactly_the_given_repository() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        assert_eq!(git_head_branch(&root.join("missing")).unwrap(), None);

        git(root, &["init", "--quiet", "--initial-branch", "trunk"]);
        // Unborn branch.
        assert_eq!(git_head_branch(root).unwrap().as_deref(), Some("trunk"));
        // A plain directory inside the checkout is not a repository itself.
        let nested = root.join("nested");
        fs::create_dir(&nested).unwrap();
        assert_eq!(git_head_branch(&nested).unwrap(), None);

        fs::write(root.join("a.txt"), b"one\n").unwrap();
        git(root, &["add", "a.txt"]);
        git(root, &["commit", "--quiet", "-m", "first"]);
        git(root, &["checkout", "--quiet", "--detach"]);
        assert_eq!(git_head_branch(root).unwrap(), None);
    }
}
