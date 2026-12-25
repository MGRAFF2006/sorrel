//! One-way export from Sorrel snapshots into a Git repository.
//!
//! Walks the snapshot DAG reachable from a tip (parents before children),
//! materializes each snapshot tree as a Git tree, and writes a commit.
//! Snapshots already present in an optional reverse map are reused so repeated
//! exports stay idempotent.
//!
//! Together with incremental [`crate::git_import`] (seeded `known_commits`)
//! this powers the CLI's colocated Git mirror (`sorrel git sync`).

use crate::git_checkout::{recover_export, refuse_branch_in_use, resolve_ref_name, LockedIndex};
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

    /// Staged content sits at paths the export changes in a checked-out branch.
    #[error(
        "the Git index {} has staged content the export would replace: {}; commit or unstage it in Git first",
        index.display(),
        paths.join(", ")
    )]
    StagedConflict {
        /// Index file of the checkout.
        index: PathBuf,
        /// Paths relative to the working tree.
        paths: Vec<String>,
    },

    /// The checked-out branch's index is in a form export cannot rewrite.
    #[error("cannot update the Git index {}: {detail}; export to a branch that is not checked out, or change that first", index.display())]
    UnsupportedIndex {
        /// Index file of the checkout.
        index: PathBuf,
        /// What makes it unsupported.
        detail: String,
    },

    /// Another process holds the index lock of the destination checkout.
    #[error("{} exists: another Git command is using this checkout, or one was interrupted; wait for it, or remove the file if no Git command is running, then try again", lock.display())]
    IndexLocked {
        /// Path of the existing lock file.
        lock: PathBuf,
    },

    /// Another worktree, or an operation in progress, depends on the branch.
    #[error("Git branch '{branch}' is {how} in {}; finish that or switch it to another branch first (`git worktree prune` forgets deleted worktrees)", checkout.display())]
    BranchInUse {
        /// Destination branch name.
        branch: String,
        /// How the branch is used, for example `checked out`.
        how: String,
        /// The checkout that uses it.
        checkout: PathBuf,
    },

    /// The checkout that has the branch checked out is in the middle of an
    /// operation such as a merge.
    #[error("a Git operation ({operation}) is in progress in {}; finish or abort it first", checkout.display())]
    OperationInProgress {
        /// The operation Git reports.
        operation: String,
        /// The checkout.
        checkout: PathBuf,
    },

    /// No branch was named and the destination has none checked out.
    #[error("cannot tell which branch to use: {detail}; pass --branch")]
    NoCurrentBranch {
        /// Why there is no default.
        detail: String,
    },

    /// The path is a Git directory whose checkout is somewhere else, or it
    /// holds damaged Git metadata.
    #[error("cannot export to {}: {detail}", path.display())]
    UnusableDestination {
        /// Destination path.
        path: PathBuf,
        /// What is wrong with it.
        detail: String,
    },

    /// Filesystem failure.
    #[error("{context}: {source}")]
    Io {
        /// What failed.
        context: String,
        /// Underlying error.
        #[source]
        source: io::Error,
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
    /// Git SHA → snapshot id of commits exported or imported before, possibly
    /// several for a snapshot. Those that exist at the destination and fit its
    /// history are reused instead of written again.
    pub known_commits: BTreeMap<String, ObjectId>,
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
            known_commits: BTreeMap::new(),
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
    /// Git SHA → snapshot id for every known commit, including
    /// [`GitExportOptions::known_commits`]. A snapshot has several commits when
    /// repositories hold different ones for it.
    pub git_to_snapshot: BTreeMap<String, ObjectId>,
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
    git_export_recorded(store, options, force, |_| Ok(()))
}

/// Exports history, calling `record` with the finished result immediately
/// before the destination branch moves.
///
/// Persist the snapshot ↔ commit map in `record`. Every commit it names already
/// exists in the destination, so the map stays true if the export stops there,
/// and a branch that did move is always recognized by a later sync. An error
/// from `record` leaves the branch, HEAD and index unchanged.
pub fn git_export_recorded(
    store: &impl ObjectStore,
    options: GitExportOptions,
    force: bool,
    record: impl FnOnce(&ExportResult) -> io::Result<()>,
) -> GitExportResult<ExportResult> {
    branch_ref_name(&options.branch)?;
    let repo =
        open_or_init_repository(&options.git_path, &options.branch, options.init_if_missing)?;
    let ordered = topological_ancestors(store, options.tip_snapshot)?;

    let known = KnownCommits::find(&repo, &options)?;
    let mut exported: BTreeMap<ObjectId, git2::Oid> = BTreeMap::new();
    let mut snapshot_to_git = options.snapshot_to_git;
    let mut git_to_snapshot = options.known_commits;
    let mut commits = Vec::with_capacity(ordered.len());
    let mut tree_cache: BTreeMap<ObjectId, git2::Oid> = BTreeMap::new();

    for snapshot_id in ordered {
        let snapshot = read_snapshot(store, &snapshot_id)?;
        if let Some(existing) = known.reusable(&repo, &snapshot, &exported)? {
            exported.insert(snapshot_id, existing);
            snapshot_to_git.insert(snapshot_id, existing.to_string());
            git_to_snapshot.insert(existing.to_string(), snapshot_id);
            commits.push(ExportedCommit {
                snapshot_id,
                git_sha: existing.to_string(),
                message: snapshot_message(&snapshot),
                created: false,
            });
            continue;
        }

        let tree = read_tree(store, &snapshot.root_tree.id)?;
        let git_tree = export_tree(store, &repo, &tree, &mut tree_cache)?;

        let mut parent_commits = Vec::new();
        for parent in &snapshot.parents {
            if let Some(oid) = exported.get(&parent.id) {
                parent_commits.push(repo.find_commit(*oid)?);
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
        exported.insert(snapshot_id, commit_oid);
        snapshot_to_git.insert(snapshot_id, git_sha.clone());
        git_to_snapshot.insert(git_sha.clone(), snapshot_id);
        commits.push(ExportedCommit {
            snapshot_id,
            git_sha,
            message,
            created: true,
        });
    }

    let head_git_sha = exported
        .get(&options.tip_snapshot)
        .map(ToString::to_string)
        .ok_or_else(|| GitExportError::UnsupportedEntry {
            path: String::new(),
            detail: "tip snapshot missing from export map".to_owned(),
        })?;

    let result = ExportResult {
        commits,
        head_git_sha,
        snapshot_to_git,
        git_to_snapshot,
        branch: options.branch,
    };
    update_branch(&repo, &result, force, || {
        record(&result).map_err(|source| GitExportError::Io {
            context: "could not record the export".to_owned(),
            source,
        })
    })?;
    Ok(result)
}

/// Opens the repository at exactly `path`, or `None` when there is none. A
/// plain directory inside another checkout is not a repository.
fn open_repository(path: &Path) -> GitExportResult<Option<git2::Repository>> {
    let unusable = |detail: &str| GitExportError::UnusableDestination {
        path: path.to_owned(),
        detail: detail.to_owned(),
    };
    let repo = match git2::Repository::open(path) {
        Ok(repo) => repo,
        Err(error) if error.code() == git2::ErrorCode::NotFound => {
            // libgit2 would make the parent of a new `.git` a checkout.
            let names_git_dir = path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(".git"));
            // Initializing over damaged metadata would replace its HEAD.
            let git_dir_parts = [
                path.join("HEAD").is_file(),
                path.join("objects").is_dir(),
                path.join("refs").is_dir(),
            ];
            let damaged = std::fs::symlink_metadata(path.join(".git")).is_ok()
                || git_dir_parts.into_iter().filter(|part| *part).count() >= 2;
            return if names_git_dir {
                Err(unusable(
                    "it is not a usable Git directory; to create a repository, name the directory that should contain it",
                ))
            } else if damaged {
                Err(unusable("its Git metadata is incomplete or unreadable"))
            } else {
                Ok(None)
            };
        }
        Err(error) => return Err(error.into()),
    };
    // A Git directory can serve a checkout elsewhere: through `core.worktree`,
    // or because `git init --separate-git-dir` created it, where libgit2
    // assumes the directory around it. Its index describes that checkout.
    if let Some(workdir) = repo.workdir() {
        let named = std::fs::canonicalize(path).ok();
        let is_named = |place: &Path| named.is_some() && std::fs::canonicalize(place).ok() == named;
        if !is_named(workdir) && !is_named(&workdir.join(".git")) {
            return Err(unusable(
                "this Git directory belongs to a checkout elsewhere; export to that checkout",
            ));
        }
    }
    Ok(Some(repo))
}

/// Commits at the destination that already stand for a snapshot. There can be
/// several, since repositories may hold different commits for the same one.
struct KnownCommits {
    candidates: BTreeMap<ObjectId, Vec<git2::Oid>>,
    tip: Option<git2::Oid>,
}

impl KnownCommits {
    fn find(repo: &git2::Repository, options: &GitExportOptions) -> GitExportResult<Self> {
        let mut candidates: BTreeMap<ObjectId, Vec<git2::Oid>> = BTreeMap::new();
        let mapped = options.snapshot_to_git.iter().map(|(id, sha)| (sha, id));
        for (sha, snapshot_id) in mapped.chain(&options.known_commits) {
            if let Ok(oid) = git2::Oid::from_str(sha) {
                if repo.find_commit(oid).is_ok() {
                    candidates.entry(*snapshot_id).or_default().push(oid);
                }
            }
        }
        let tip = repo
            .find_reference(&branch_ref_name(&options.branch)?)
            .and_then(|reference| reference.peel_to_commit())
            .ok()
            .map(|commit| commit.id());
        Ok(Self { candidates, tip })
    }

    /// The commit to use for `snapshot`, whose parents are in `exported`. One
    /// that continues other commits than those is only right if the branch
    /// already contains it.
    fn reusable(
        &self,
        repo: &git2::Repository,
        snapshot: &Snapshot,
        exported: &BTreeMap<ObjectId, git2::Oid>,
    ) -> GitExportResult<Option<git2::Oid>> {
        let Some(candidates) = self.candidates.get(&snapshot.id) else {
            return Ok(None);
        };
        let mut fitting = Vec::new();
        for oid in candidates {
            let parents: Vec<_> = repo.find_commit(*oid)?.parent_ids().collect();
            let fits = snapshot
                .parents
                .iter()
                .filter_map(|parent| exported.get(&parent.id))
                .all(|parent| parents.contains(parent));
            if fits {
                fitting.push(*oid);
            }
        }
        if let [only] = fitting[..] {
            return Ok(Some(only));
        }
        let choices = if fitting.is_empty() {
            candidates
        } else {
            &fitting
        };
        if let Some(tip) = self.tip {
            for oid in choices {
                if *oid == tip || repo.graph_descendant_of(tip, *oid)? {
                    return Ok(Some(*oid));
                }
            }
        }
        Ok(fitting.first().copied())
    }
}

/// Completes or discards an export that was killed while it moved the branch
/// checked out at `path`. Export does this itself; sync calls it before it
/// compares the two sides.
pub fn git_recover_export(path: &Path) -> GitExportResult<()> {
    match open_repository(path)? {
        Some(repo) => recover_export(&repo),
        None => Ok(()),
    }
}

/// The ref name for `branch`. libgit2 accepts other spellings of a ref, such
/// as repeated slashes, which would not compare equal to the name in `HEAD`.
fn branch_ref_name(branch: &str) -> GitExportResult<String> {
    let refname = format!("refs/heads/{branch}");
    match git2::Reference::normalize_name(&refname, git2::ReferenceFormat::NORMAL) {
        Ok(normal) if normal == refname => Ok(refname),
        _ => {
            Err(git2::Error::from_str(&format!("'{branch}' is not a valid Git branch name")).into())
        }
    }
}

/// The full ref name that `branch` stands for, following symbolic branches.
fn resolve_branch(repo: &git2::Repository, branch: &str) -> GitExportResult<String> {
    let refname = branch_ref_name(branch)?;
    // On a case-insensitive filesystem, `Main` opens the file of `main`.
    if repo.config()?.get_bool("core.ignorecase").unwrap_or(false) {
        let mut other_case = None;
        for name in repo.references()?.names() {
            let name = name?;
            if name == refname {
                other_case = None;
                break;
            }
            if name.eq_ignore_ascii_case(&refname) {
                other_case = Some(name.to_owned());
            }
        }
        if let Some(name) = other_case {
            return Err(git2::Error::from_str(&format!(
                "Git branch '{branch}' differs only in case from '{}'",
                name.trim_start_matches("refs/heads/")
            ))
            .into());
        }
    }
    let refname = resolve_ref_name(repo, &refname)?;
    if refname.starts_with("refs/heads/") {
        Ok(refname)
    } else {
        Err(git2::Error::from_str(&format!(
            "Git branch '{branch}' is a symbolic ref to {refname}, which is not a branch"
        ))
        .into())
    }
}

/// The branch checked out in the Git repository at `path` (for a bare
/// repository, the one its HEAD names), or `main` when there is no repository
/// yet. A detached HEAD is an error.
pub fn git_current_branch(path: &Path) -> GitExportResult<String> {
    let Some(repo) = open_repository(path)? else {
        return Ok("main".to_owned());
    };
    let refname = resolve_ref_name(&repo, "HEAD")?;
    match refname.strip_prefix("refs/heads/") {
        Some(branch) => Ok(branch.to_owned()),
        None => Err(GitExportError::NoCurrentBranch {
            detail: if refname == "HEAD" {
                format!("HEAD is detached in {}", path.display())
            } else {
                format!("HEAD in {} is {refname}", path.display())
            },
        }),
    }
}

/// The commit `branch` points at in the Git repository at exactly `path`, or
/// `None` when the repository or branch does not exist.
pub fn git_branch_tip(path: &Path, branch: &str) -> GitExportResult<Option<String>> {
    let Some(repo) = open_repository(path)? else {
        return Ok(None);
    };
    let refname = resolve_branch(&repo, branch)?;
    Ok(branch_commit(&repo, &refname)?.map(|id| id.to_string()))
}

/// The working tree of the Git repository at exactly `path`, or `None` when
/// there is no repository or it is bare.
pub fn git_checkout_root(path: &Path) -> GitExportResult<Option<PathBuf>> {
    Ok(open_repository(path)?.and_then(|repo| repo.workdir().map(Path::to_owned)))
}

fn branch_commit(repo: &git2::Repository, refname: &str) -> GitExportResult<Option<git2::Oid>> {
    match repo.find_reference(refname) {
        Ok(reference) => Ok(Some(reference.peel_to_commit()?.id())),
        Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn head_is_unborn(repo: &git2::Repository) -> GitExportResult<bool> {
    match repo.head() {
        Ok(_) => Ok(false),
        Err(error) if error.code() == git2::ErrorCode::UnbornBranch => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn open_or_init_repository(
    path: &Path,
    branch: &str,
    init_if_missing: bool,
) -> GitExportResult<git2::Repository> {
    match open_repository(path)? {
        Some(repo) => Ok(repo),
        None if init_if_missing => {
            std::fs::create_dir_all(path).map_err(|err| git2::Error::from_str(&err.to_string()))?;
            // Prefer a non-bare working tree so `git checkout` is usable.
            // HEAD names the exported branch from the start, so a refused first
            // export is retried on the same one.
            let mut options = git2::RepositoryInitOptions::new();
            options.initial_head(&branch_ref_name(branch)?);
            Ok(git2::Repository::init_opts(path, &options)?)
        }
        None => Err(GitExportError::NotARepository {
            path: path.display().to_string(),
        }),
    }
}

/// Moves the exported branch, and the index of the checkout that has it
/// checked out, to the exported commit. `record` runs once everything that can
/// be refused has been checked, right before the branch moves.
fn update_branch(
    repo: &git2::Repository,
    export: &ExportResult,
    force: bool,
    record: impl FnOnce() -> GitExportResult<()>,
) -> GitExportResult<()> {
    let branch = &export.branch;
    let oid = git2::Oid::from_str(&export.head_git_sha)?;
    let commit = repo.find_commit(oid)?;
    // First, because an interrupted export may have moved the branch already.
    recover_export(repo)?;
    let refname = resolve_branch(repo, branch)?;
    if branch_commit(repo, &refname)? == Some(oid) && !head_is_unborn(repo)? {
        return record();
    }

    // From here on no Git command can stage, commit or switch branches in this
    // checkout, so HEAD and the index read below stay valid until the end.
    let locked = match repo.workdir() {
        Some(workdir) => Some((LockedIndex::acquire(repo)?, workdir)),
        None => None,
    };
    // Both what HEAD names and, through symbolic branches, where that leads.
    let head_target = || -> GitExportResult<(Option<String>, String)> {
        let head = repo.find_reference("HEAD")?;
        let named = head.symbolic_target()?.map(str::to_owned);
        Ok((named, resolve_ref_name(repo, "HEAD")?))
    };
    let previous = head_target()?;
    let previous_head = &previous.0;
    refuse_branch_in_use(repo, &refname)?;
    let current = branch_commit(repo, &refname)?;
    // The first commit on the branch HEAD names, or in the whole repository.
    // Otherwise an unborn HEAD is a `git switch --orphan`, which stays.
    let first_commit = head_is_unborn(repo)?
        && current.is_none()
        && (resolve_ref_name(repo, "HEAD")? == refname || repo.references()?.next().is_none());
    if let Some(current) = current {
        if !force && current != oid && !repo.graph_descendant_of(oid, current)? {
            return Err(GitExportError::NonFastForward {
                branch: branch.clone(),
                current: current.to_string(),
                exported: export.head_git_sha.clone(),
            });
        }
    }

    if let Some((_, workdir)) = &locked {
        if first_commit || resolve_ref_name(repo, "HEAD")? == refname {
            refuse_operation_in_progress(repo, workdir)?;
        }
    }

    let mut index = match locked {
        // The first checkout of a non-bare repository. It is planned before
        // anything is written, so a refused export leaves it unchanged. The
        // missing files are then written with the exported bytes; existing
        // paths already hold those bytes, and leaving them alone keeps
        // checkout filters (for example autocrlf) and mode changes from
        // rewriting them. A write that fails part-way leaves an unborn
        // repository: a retry finds the files written so far identical and
        // creates the rest.
        Some((mut index, workdir)) if first_commit => {
            let entries = index.len()?;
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
            #[cfg(test)]
            if let Some(hook) = AFTER_BOOTSTRAP_PLAN.take() {
                hook();
            }
            for file in &plan.missing {
                write_missing_file(repo, workdir, file)?;
            }
            // Align the index with the checked-out tree; otherwise a fresh
            // colocated repo is left with an empty index and the next `git
            // commit` would silently delete every exported file.
            index.stage(repo, &refname, oid, None)?;
            Some((index, true))
        }
        Some((mut index, _)) if resolve_ref_name(repo, "HEAD")? == refname => {
            let old = match current {
                Some(current) => Some(repo.find_commit(current)?.tree()?),
                None => None,
            };
            index.stage(repo, &refname, oid, old.as_ref())?;
            Some((index, true))
        }
        // This checkout is on another branch, so its index does not change.
        // The lock stays until the end so it cannot switch to this one.
        Some((index, _)) => Some((index, false)),
        None => None,
    };

    record()?;
    // `git switch` waits for the index lock; `git symbolic-ref` does not.
    if index.is_some() && head_target()? != previous {
        return Err(git2::Error::from_str(
            "the checkout switched branches during the export; run it again",
        )
        .into());
    }
    let restore_head = first_commit && previous_head.as_deref() != Some(refname.as_str());
    if restore_head {
        // Naming an unborn branch changes nothing until the branch exists.
        repo.set_head(&refname)?;
    }
    let mut moved = false;
    let published = (|| {
        refuse_branch_in_use(repo, &refname)?;
        move_branch(repo, &refname, current, oid)?;
        moved = true;
        #[cfg(test)]
        if let Some(hook) = AFTER_BRANCH_MOVE.take() {
            hook();
        }
        match &mut index {
            Some((index, true)) => index.publish(),
            _ => Ok(()),
        }
    })();
    let Err(error) = published else { return Ok(()) };

    // Put the branch and HEAD back while the index is still locked, so the
    // export can simply be run again.
    let undone = (|| {
        if moved {
            match current {
                Some(current) => move_branch(repo, &refname, Some(oid), current)?,
                None => {
                    let mut reference = repo.find_reference(&refname)?;
                    if reference.target() == Some(oid) {
                        reference.delete()?;
                    }
                }
            }
        }
        if let (true, Some(previous)) = (restore_head, previous_head) {
            repo.set_head(previous)?;
        }
        GitExportResult::Ok(())
    })();
    let Err(undo_error) = undone else {
        return Err(error);
    };
    if let Some((index, true)) = &mut index {
        index.keep_for_recovery();
    }
    Err(GitExportError::Io {
        context: format!(
            "{error}. Git branch '{branch}' may already be at {oid}, and restoring it failed; run the export again to finish"
        ),
        source: io::Error::other(undo_error.to_string()),
    })
}

/// Refuses while a Git operation in this checkout would go on from the commit
/// and index it has now.
fn refuse_operation_in_progress(repo: &git2::Repository, workdir: &Path) -> GitExportResult<()> {
    let operation = match repo.state() {
        // Dropping the current pick with `git reset` clears the state libgit2
        // knows, but not the picks that are still to come.
        git2::RepositoryState::Clean if repo.path().join("sequencer").exists() => {
            "cherry-pick or revert sequence".to_owned()
        }
        git2::RepositoryState::Clean => return Ok(()),
        state => format!("{state:?}").to_lowercase(),
    };
    Err(GitExportError::OperationInProgress {
        operation,
        checkout: workdir.to_owned(),
    })
}

/// Moves `refname` from `current` to `target`, refusing when a concurrent Git
/// writer changed it since `current` was read.
fn move_branch(
    repo: &git2::Repository,
    refname: &str,
    current: Option<git2::Oid>,
    target: git2::Oid,
) -> GitExportResult<()> {
    match current {
        Some(current) => {
            repo.reference_matching(refname, target, true, current, "sorrel git export")?;
        }
        None => {
            repo.reference(refname, target, false, "sorrel git export")?;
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
    /// Runs once after the branch moved, before the index is replaced.
    static AFTER_BRANCH_MOVE: std::cell::Cell<Option<WorktreeHook>> =
        const { std::cell::Cell::new(None) };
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
            options.known_commits.insert(commit.to_string(), tip);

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
    fn a_failed_index_update_moves_the_branch_back() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let older = crate::read_snapshot(&store, &tip).unwrap().parents[0].id;
        for first in [true, false] {
            let dest = TempDir::new().unwrap();
            let repo = git2::Repository::init(dest.path()).unwrap();
            let mut options = GitExportOptions::new(dest.path(), tip);
            if !first {
                let export = git_export(&store, GitExportOptions::new(dest.path(), older)).unwrap();
                options.known_commits = export.git_to_snapshot;
            }
            let before = repo.refname_to_id("refs/heads/main").ok();
            let index = dest.path().join(".git/index");
            let saved = std::fs::read(&index).ok();

            // A directory at the index path makes the final rename fail.
            git_export_recorded(&store, options.clone(), false, |_| {
                let _ = std::fs::remove_file(&index);
                std::fs::create_dir(&index)
            })
            .unwrap_err();

            assert_eq!(repo.refname_to_id("refs/heads/main").ok(), before);
            assert!(!dest.path().join(".git/index.lock").exists());
            std::fs::remove_dir(&index).unwrap();
            if let Some(saved) = saved {
                std::fs::write(&index, saved).unwrap();
            }
            git_export(&store, options).expect("retry");
            if !first {
                std::fs::write(dest.path().join("a.txt"), b"two\n").unwrap();
            }
            let repo = git2::Repository::open(dest.path()).unwrap();
            assert!(repo.statuses(None).unwrap().is_empty(), "first: {first}");
        }
    }

    #[test]
    fn a_branch_moved_during_the_export_is_not_overwritten() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let older = crate::read_snapshot(&store, &tip).unwrap().parents[0].id;
        let dest = TempDir::new().unwrap();
        let export = git_export(&store, GitExportOptions::new(dest.path(), older)).unwrap();
        let mut options = GitExportOptions::new(dest.path(), tip);
        options.known_commits = export.git_to_snapshot;
        let index = dest.path().join(".git/index");
        let staged = std::fs::read(&index).unwrap();

        git_export_recorded(&store, options, false, |_| {
            // Git's own index writers are locked out; a bare ref update is not.
            let add = Command::new("git")
                .args(["add", "."])
                .current_dir(dest.path())
                .output()?;
            assert!(!add.status.success(), "the index is locked");
            let tree = Command::new("git")
                .args([
                    "commit-tree",
                    "-p",
                    "HEAD",
                    "-m",
                    "concurrent",
                    "HEAD^{tree}",
                ])
                .current_dir(dest.path())
                .env("GIT_AUTHOR_NAME", "Other")
                .env("GIT_AUTHOR_EMAIL", "other@example.com")
                .env("GIT_COMMITTER_NAME", "Other")
                .env("GIT_COMMITTER_EMAIL", "other@example.com")
                .output()?;
            let commit = String::from_utf8(tree.stdout).unwrap();
            git(
                dest.path(),
                &["update-ref", "refs/heads/main", commit.trim()],
            );
            Ok(())
        })
        .unwrap_err();

        let repo = git2::Repository::open(dest.path()).unwrap();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.message().unwrap().trim(), "concurrent");
        assert_eq!(std::fs::read(&index).unwrap(), staged);
    }

    /// `(store, destination at the older commit, options for the newer one)`.
    fn exported_once() -> (InMemoryObjectStore, TempDir, GitExportOptions) {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let older = crate::read_snapshot(&store, &tip).unwrap().parents[0].id;
        let dest = TempDir::new().unwrap();
        let export = git_export(&store, GitExportOptions::new(dest.path(), older)).unwrap();
        let mut options = GitExportOptions::new(dest.path(), tip);
        options.known_commits = export.git_to_snapshot;
        (store, dest, options)
    }

    fn git_out(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    /// Leaves `dest` as a process killed around the branch move would, with a
    /// staged file that is not in the working tree.
    fn interrupt_export(
        store: &InMemoryObjectStore,
        dest: &Path,
        options: &GitExportOptions,
        moved: bool,
    ) {
        let git_dir = dest.join(".git");
        let before = git_out(dest, &["rev-parse", "main"]);
        std::fs::write(dest.join("staged.txt"), "staged only\n").unwrap();
        git(dest, &["add", "staged.txt"]);
        std::fs::remove_file(dest.join("staged.txt")).unwrap();
        let old_index = std::fs::read(git_dir.join("index")).unwrap();
        let mut left_behind = Vec::new();
        git_export_recorded(store, options.clone(), false, |_| {
            for name in ["index.lock", "sorrel-export"] {
                left_behind.push((name, std::fs::read(git_dir.join(name))?));
            }
            Ok(())
        })
        .unwrap();
        if !moved {
            git(dest, &["update-ref", "refs/heads/main", before.trim()]);
        }
        std::fs::write(git_dir.join("index"), old_index).unwrap();
        for (name, bytes) in left_behind {
            std::fs::write(git_dir.join(name), bytes).unwrap();
        }
    }

    #[test]
    fn a_killed_export_is_finished_without_losing_staged_work() {
        for (moved, sync_first) in [(true, true), (true, false), (false, true), (false, false)] {
            let (store, dest, options) = exported_once();
            interrupt_export(&store, dest.path(), &options, moved);
            if sync_first {
                git_recover_export(dest.path()).unwrap();
            }
            git_export(&store, options).unwrap();

            let case = format!("moved: {moved}, sync first: {sync_first}");
            for name in ["index.lock", "sorrel-export"] {
                assert!(!dest.path().join(".git").join(name).exists(), "{case}");
            }
            assert_eq!(
                git_out(dest.path(), &["diff", "--cached", "--name-only"]),
                "staged.txt\n",
                "{case}"
            );
            assert_eq!(
                git_out(dest.path(), &["show", ":staged.txt"]),
                "staged only\n"
            );
            assert_eq!(git_out(dest.path(), &["show", ":a.txt"]), "two\n", "{case}");
        }
    }

    #[test]
    fn recovery_that_fails_can_be_tried_again() {
        let (store, dest, options) = exported_once();
        interrupt_export(&store, dest.path(), &options, true);
        let lock = dest.path().join(".git/index.lock");
        let finished = std::fs::read(&lock).unwrap();
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        git_export(&store, options.clone()).unwrap_err();
        git_recover_export(dest.path()).unwrap_err();

        std::fs::remove_dir(&lock).unwrap();
        std::fs::write(&lock, finished).unwrap();
        git_export(&store, options).unwrap();
        assert_eq!(git_out(dest.path(), &["show", ":a.txt"]), "two\n");
    }

    #[test]
    fn a_failed_rollback_is_finished_by_the_next_export() {
        let (store, dest, options) = exported_once();
        let git_dir = dest.path().join(".git");
        let (index, saved) = (git_dir.join("index"), git_dir.join("saved"));
        let ref_lock = git_dir.join("refs/heads/main.lock");
        {
            let (index, saved, ref_lock) = (index.clone(), saved.clone(), ref_lock.clone());
            AFTER_BRANCH_MOVE.set(Some(Box::new(move || {
                std::fs::rename(&index, saved).unwrap();
                std::fs::create_dir(index).unwrap();
                std::fs::write(ref_lock, "").unwrap();
            })));
        }
        let error = git_export(&store, options.clone()).unwrap_err();
        assert!(
            error.to_string().contains("run the export again"),
            "{error}"
        );

        std::fs::remove_file(ref_lock).unwrap();
        std::fs::remove_dir(&index).unwrap();
        std::fs::rename(saved, &index).unwrap();
        git_export(&store, options).unwrap();
        assert_eq!(git_out(dest.path(), &["diff", "--cached"]), "");
        assert_eq!(git_out(dest.path(), &["show", ":a.txt"]), "two\n");
    }

    #[test]
    fn a_checkout_that_changes_branch_meanwhile_stops_the_export() {
        let (store, dest, options) = exported_once();
        git(dest.path(), &["branch", "other"]);
        for (from, to) in [("main", "other"), ("other", "main")] {
            let set_head = |branch: &str| {
                let target = format!("refs/heads/{branch}");
                git(dest.path(), &["symbolic-ref", "HEAD", &target]);
            };
            set_head(from);
            let before = git_out(dest.path(), &["rev-parse", "main"]);
            let error = git_export_recorded(&store, options.clone(), false, |_| {
                set_head(to);
                Ok(())
            })
            .unwrap_err();
            assert!(error.to_string().contains("switched branches"), "{error}");
            assert_eq!(git_out(dest.path(), &["rev-parse", "main"]), before);
            assert_eq!(git_out(dest.path(), &["diff", "--cached"]), "");
        }
        // Also when only a symbolic branch between HEAD and the branch moves.
        let point_alias = |branch: &str| {
            let target = format!("refs/heads/{branch}");
            git(dest.path(), &["symbolic-ref", "refs/heads/alias", &target]);
        };
        point_alias("main");
        git(dest.path(), &["symbolic-ref", "HEAD", "refs/heads/alias"]);
        let before = git_out(dest.path(), &["rev-parse", "main"]);
        let error = git_export_recorded(&store, options.clone(), false, |_| {
            point_alias("other");
            Ok(())
        })
        .unwrap_err();
        assert!(error.to_string().contains("switched branches"), "{error}");
        assert_eq!(git_out(dest.path(), &["rev-parse", "main"]), before);
        assert_eq!(git_out(dest.path(), &["diff", "--cached"]), "");
        point_alias("main");
        git_export(&store, options).unwrap();
        assert_eq!(git_out(dest.path(), &["diff", "--cached"]), "");

        // Also when the export would name the first branch.
        let empty = TempDir::new().unwrap();
        git(empty.path(), &["init", "--quiet", "-b", "main"]);
        let tip = make_sorrel_history(&store);
        let error = git_export_recorded(
            &store,
            GitExportOptions::new(empty.path(), tip),
            false,
            |_| {
                git(empty.path(), &["symbolic-ref", "HEAD", "refs/heads/other"]);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("switched branches"), "{error}");
        let head = git_out(empty.path(), &["symbolic-ref", "HEAD"]);
        assert_eq!(head.trim(), "refs/heads/other");
    }

    #[test]
    fn a_leftover_record_after_the_index_moved_does_not_undo_the_export() {
        let (store, dest, options) = exported_once();
        let record = dest.path().join(".git/sorrel-export");
        {
            let record = record.clone();
            AFTER_BRANCH_MOVE.set(Some(Box::new(move || {
                std::fs::remove_file(&record).unwrap();
                std::fs::create_dir(record).unwrap();
            })));
        }
        let export = git_export(&store, options).unwrap();

        assert!(record.is_dir(), "the record could not be removed");
        assert_eq!(
            git_out(dest.path(), &["rev-parse", "main"]).trim(),
            export.head_git_sha
        );
        assert_eq!(git_out(dest.path(), &["diff", "--cached"]), "");
        assert!(!dest.path().join(".git/index.lock").exists());
    }

    #[test]
    fn a_git_directory_configured_for_another_checkout_is_refused() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let parent = TempDir::new().unwrap();
        let other = parent.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let repo = parent.path().join("repo");
        git(parent.path(), &["init", "--quiet", "repo"]);

        for elsewhere in [other.to_str().unwrap(), "../../other"] {
            git(&repo, &["config", "core.worktree", elsewhere]);
            for path in [repo.join(".git"), repo.clone()] {
                assert!(matches!(
                    git_export(&store, GitExportOptions::new(path, tip)),
                    Err(GitExportError::UnusableDestination { .. })
                ));
            }
        }
        assert_eq!(files_named(parent.path(), "a.txt"), Vec::<PathBuf>::new());

        git(&repo, &["config", "core.worktree", ".."]);
        git_export(&store, GitExportOptions::new(repo.join(".git"), tip)).unwrap();
        assert!(repo.join("a.txt").exists());
    }

    #[test]
    fn other_spellings_of_a_branch_are_refused() {
        let (store, dest, mut options) = exported_once();
        let before = git_out(dest.path(), &["rev-parse", "main"]);
        git(dest.path(), &["config", "core.ignorecase", "true"]);
        for branch in ["/main", "//main", "main/", "Main", ""] {
            options.branch = branch.to_owned();
            git_export(&store, options.clone()).unwrap_err();
            git_branch_tip(dest.path(), branch).unwrap_err();
            assert_eq!(git_out(dest.path(), &["rev-parse", "main"]), before);
        }
    }

    #[test]
    fn recovery_leaves_a_lock_it_did_not_write() {
        let (store, dest, options) = exported_once();
        let git_dir = dest.path().join(".git");
        std::fs::write(
            git_dir.join("sorrel-export"),
            r#"{"placeholder":"ours","finished":null}"#,
        )
        .unwrap();
        std::fs::write(git_dir.join("index.lock"), "another process").unwrap();
        assert!(matches!(
            git_export(&store, options),
            Err(GitExportError::IndexLocked { .. })
        ));
        assert_eq!(
            std::fs::read(git_dir.join("index.lock")).unwrap(),
            b"another process"
        );
    }

    #[test]
    fn a_lock_from_an_export_killed_early_is_removed() {
        let (store, dest, options) = exported_once();
        let git_dir = dest.path().join(".git");
        std::fs::write(
            git_dir.join("sorrel-export"),
            r#"{"placeholder":"ours","finished":null}"#,
        )
        .unwrap();
        std::fs::write(git_dir.join("index.lock"), "ours").unwrap();
        git_export(&store, options).unwrap();
        assert_eq!(git_out(dest.path(), &["show", ":a.txt"]), "two\n");
    }

    #[test]
    fn a_worktree_that_switches_to_the_branch_meanwhile_undoes_the_export() {
        let (store, dest, options) = exported_once();
        let linked_dir = TempDir::new().unwrap();
        let linked = linked_dir.path().join("linked");
        git(dest.path(), &["switch", "--quiet", "-c", "other"]);
        git(
            dest.path(),
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        let before = git_out(dest.path(), &["rev-parse", "main"]);

        let error = git_export_recorded(&store, options, false, |_| {
            git(&linked, &["switch", "--quiet", "main"]);
            Ok(())
        })
        .unwrap_err();

        assert!(
            matches!(error, GitExportError::BranchInUse { .. }),
            "{error:?}"
        );
        assert_eq!(git_out(dest.path(), &["rev-parse", "main"]), before);
        assert_eq!(git_out(&linked, &["status", "--porcelain"]), "");
    }

    #[test]
    fn an_orphan_checkout_is_not_switched_to_the_exported_branch() {
        let (store, dest, mut options) = exported_once();
        git(dest.path(), &["switch", "--quiet", "--orphan", "wip"]);
        let lock = dest.path().join(".git/refs/heads/main.lock");
        std::fs::write(&lock, "").unwrap();
        git_export(&store, options.clone()).unwrap_err();
        std::fs::remove_file(&lock).unwrap();
        git_export(&store, options.clone()).unwrap();
        options.branch = "another".to_owned();
        git_export(&store, options).unwrap();
        assert_eq!(
            git_out(dest.path(), &["symbolic-ref", "HEAD"]),
            "refs/heads/wip\n"
        );
        assert_eq!(git_out(dest.path(), &["status", "--porcelain"]), "");
        assert_eq!(git_out(dest.path(), &["show", "main:a.txt"]), "two\n");
    }

    #[test]
    fn a_failed_first_export_restores_head_and_retries_on_the_same_branch() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let dest = TempDir::new().unwrap();
        git(dest.path(), &["init", "--quiet", "--initial-branch=trunk"]);
        let heads = dest.path().join(".git/refs/heads/main.lock");
        std::fs::write(&heads, "").unwrap();
        git_export(&store, GitExportOptions::new(dest.path(), tip)).unwrap_err();
        assert_eq!(git_current_branch(dest.path()).unwrap(), "trunk");

        // A refused export into a new directory keeps the branch it chose.
        let fresh = TempDir::new().unwrap();
        std::fs::write(fresh.path().join("a.txt"), "mine\n").unwrap();
        git_export(&store, GitExportOptions::new(fresh.path(), tip)).unwrap_err();
        assert_eq!(git_current_branch(fresh.path()).unwrap(), "main");
    }

    #[test]
    fn misleading_destinations_are_refused_unchanged() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let unusable = |path: &Path| {
            matches!(
                git_export(&store, GitExportOptions::new(path, tip)),
                Err(GitExportError::UnusableDestination { .. })
            )
        };

        // The Git directory of a checkout somewhere else.
        let parent = TempDir::new().unwrap();
        let git_dir = parent.path().join("repo");
        let checkout = TempDir::new().unwrap();
        let separate = format!("--separate-git-dir={}", git_dir.display());
        git(checkout.path(), &["init", "--quiet", &separate]);
        assert!(unusable(&git_dir));
        assert_eq!(files_named(parent.path(), "a.txt"), Vec::<PathBuf>::new());
        git_export(&store, GitExportOptions::new(checkout.path(), tip)).unwrap();
        assert!(checkout.path().join("a.txt").exists());

        // A `.git` directory that does not exist yet.
        let empty = TempDir::new().unwrap();
        assert!(unusable(&empty.path().join(".git")));
        assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0);

        // Damaged metadata is not initialized again.
        for part in ["HEAD", "objects", "refs"] {
            let damaged = TempDir::new().unwrap();
            git(damaged.path(), &["init", "--quiet", "--bare"]);
            let part = damaged.path().join(part);
            std::fs::remove_file(&part)
                .or_else(|_| std::fs::remove_dir_all(&part))
                .unwrap();
            assert!(unusable(damaged.path()));
            assert!(!part.exists());
        }
        let damaged = TempDir::new().unwrap();
        git(damaged.path(), &["init", "--quiet"]);
        std::fs::remove_file(damaged.path().join(".git/HEAD")).unwrap();
        assert!(unusable(damaged.path()));
        assert!(!damaged.path().join(".git/HEAD").exists());

        // A branch that is really a tag.
        let (store, dest, mut options) = exported_once();
        git(dest.path(), &["tag", "testing"]);
        git(
            dest.path(),
            &["symbolic-ref", "refs/heads/another", "refs/tags/testing"],
        );
        let before = git_out(dest.path(), &["rev-parse", "testing"]);
        options.branch = "another".to_owned();
        git_export(&store, options).unwrap_err();
        assert_eq!(git_out(dest.path(), &["rev-parse", "testing"]), before);
    }

    #[cfg(unix)]
    #[test]
    fn a_branch_checked_out_through_a_linked_head_is_refused() {
        let (store, dest, options) = exported_once();
        let before = git_out(dest.path(), &["rev-parse", "main"]);
        let head = dest.path().join(".git/HEAD");
        std::fs::remove_file(&head).unwrap();
        std::os::unix::fs::symlink("refs/heads/main", &head).unwrap();
        assert!(matches!(
            git_export(&store, options),
            Err(GitExportError::BranchInUse { .. })
        ));
        assert_eq!(git_out(dest.path(), &["rev-parse", "main"]), before);
    }

    #[test]
    fn a_first_export_waits_for_a_patch_being_applied() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let dest = TempDir::new().unwrap();
        git(dest.path(), &["init", "--quiet", "-b", "main"]);
        // What a failed `git am` leaves in an empty repository.
        let applying = dest.path().join(".git/rebase-apply");
        std::fs::create_dir(&applying).unwrap();
        std::fs::write(applying.join("applying"), "").unwrap();
        let options = GitExportOptions::new(dest.path(), tip);
        assert!(matches!(
            git_export(&store, options.clone()),
            Err(GitExportError::OperationInProgress { .. })
        ));
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 1);
        std::fs::remove_dir_all(applying).unwrap();
        git_export(&store, options).unwrap();
    }

    #[test]
    fn unusual_indexes_are_refused_or_kept() {
        let store = InMemoryObjectStore::new();
        let tip = make_sorrel_history(&store);
        let older = crate::read_snapshot(&store, &tip).unwrap().parents[0].id;
        let dest = TempDir::new().unwrap();
        let export = git_export(&store, GitExportOptions::new(dest.path(), older)).unwrap();
        let mut options = GitExportOptions::new(dest.path(), tip);
        options.known_commits = export.git_to_snapshot;

        git(dest.path(), &["config", "core.sparseCheckout", "true"]);
        assert!(matches!(
            git_export(&store, options.clone()),
            Err(GitExportError::UnsupportedIndex { .. })
        ));
        git(dest.path(), &["config", "core.sparseCheckout", "false"]);
        std::fs::write(dest.path().join(".git/MERGE_HEAD"), &export.head_git_sha).unwrap();
        assert!(matches!(
            git_export(&store, options.clone()),
            Err(GitExportError::OperationInProgress { .. })
        ));
        std::fs::remove_file(dest.path().join(".git/MERGE_HEAD")).unwrap();
        // What `git reset --merge` leaves of a cherry-pick of several commits.
        std::fs::create_dir(dest.path().join(".git/sequencer")).unwrap();
        let error = git_export(&store, options.clone()).unwrap_err();
        assert!(error.to_string().contains("sequence"), "{error}");
        std::fs::remove_dir(dest.path().join(".git/sequencer")).unwrap();

        git(dest.path(), &["update-index", "--skip-worktree", "a.txt"]);
        git_export(&store, options).unwrap();
        let flags = Command::new("git")
            .args(["ls-files", "-v"])
            .current_dir(dest.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&flags.stdout), "S a.txt\n");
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
        options.known_commits = first.git_to_snapshot.clone();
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
        options.known_commits = first.git_to_snapshot;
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
        options.known_commits = imported.git_to_snapshot;
        let exported = git_export(&store, options).expect("export");
        assert!(exported.commits.iter().any(|c| c.created));
        git(dest.path(), &["checkout", "main"]);
        assert_eq!(
            std::fs::read_to_string(dest.path().join("x.txt")).unwrap(),
            "hello\n"
        );
    }
}
