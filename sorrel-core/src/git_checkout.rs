//! Keeps a Git checkout's index in step with the branch an export moves.
//!
//! A branch that is checked out has a second record of its tip: the index of
//! that checkout. Moving only the ref makes Git present the exported change,
//! reversed, as staged work. Export therefore follows Git's own order for
//! `git commit`: take `index.lock`, write the new index into it, move the ref,
//! then rename the lock over the index. Holding the lock also keeps `git add`,
//! `git commit` and `git switch` out of the checkout until the ref has moved.
//!
//! Everything here works on the [`git2::Repository`] the export writes
//! through, so no check can look at a different repository than the one that
//! changes: the environment (`GIT_DIR`, ...) and parent directories are never
//! consulted.

use crate::git_export::{GitExportError, GitExportResult};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// `flags` bit of an index entry marked assume-unchanged.
const ASSUME_UNCHANGED: u16 = 0x8000;
/// `flags_extended` bit of an index entry marked skip-worktree.
const SKIP_WORKTREE: u16 = 1 << 14;
/// `flags_extended` bit of a `git add -N` entry, which stages no content.
const INTENT_TO_ADD: u16 = 1 << 13;

fn io_error(context: impl Into<String>) -> impl FnOnce(io::Error) -> GitExportError {
    let context = context.into();
    move |source| GitExportError::Io { context, source }
}

/// Follows symbolic refs from `name` to the ref that holds the commit, which
/// need not exist yet.
pub(crate) fn resolve_ref_name(repo: &git2::Repository, name: &str) -> GitExportResult<String> {
    let mut name = name.to_owned();
    for _ in 0..8 {
        match repo.find_reference(&name) {
            Ok(reference) => match reference.symbolic_target()? {
                Some(target) => name = target.to_owned(),
                None => return Ok(name),
            },
            Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(name),
            Err(error) => return Err(error.into()),
        }
    }
    Err(git2::Error::from_str(&format!("too many levels of symbolic refs at {name}")).into())
}

/// Refuses while another worktree has `refname` checked out, or any worktree
/// has an operation in progress that will write `refname` when it ends. These
/// are the conditions under which Git itself refuses to move a branch
/// (`git fetch`, `git branch --force`); that worktree's index cannot be
/// updated from here. The caller checks again right before the move, because
/// only the destination's own checkout is locked. A switch in the instant
/// after that check goes unnoticed, as it does for those Git commands.
pub(crate) fn refuse_branch_in_use(repo: &git2::Repository, refname: &str) -> GitExportResult<()> {
    let canonical =
        |path: &Path| fs::canonicalize(path).map_err(io_error(path.display().to_string()));
    let own = canonical(repo.path())?;
    let common = canonical(repo.commondir())?;
    let mut git_dirs = vec![common.clone()];
    match fs::read_dir(common.join("worktrees")) {
        Ok(entries) => {
            for entry in entries {
                git_dirs.push(entry.map_err(io_error("could not list worktrees"))?.path());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("could not list worktrees")(error)),
    }
    git_dirs.sort();
    // The HEAD of a bare repository names a default branch, not a checkout.
    let bare = git2::Repository::open(&common)?.is_bare();
    let in_use = |git_dir: &Path, how: &str| {
        // A linked worktree records the path of its `.git` file.
        let checkout = fs::read_to_string(git_dir.join("gitdir"))
            .map_or_else(|_| git_dir.to_owned(), |path| PathBuf::from(path.trim()));
        GitExportError::BranchInUse {
            branch: refname.trim_start_matches("refs/heads/").to_owned(),
            how: how.to_owned(),
            checkout: checkout.parent().unwrap_or(&checkout).to_owned(),
        }
    };
    for git_dir in &git_dirs {
        let is_own = canonical(git_dir)? == own;
        let read = |name: &str| -> GitExportResult<String> {
            match fs::read(git_dir.join(name)) {
                Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    Ok(String::new())
                }
                Err(error) => Err(io_error(git_dir.join(name).display().to_string())(error)),
            }
        };
        let is_checkout = !(bare && *git_dir == common);
        // The old form of a symbolic HEAD. libgit2 reads it as detached, so an
        // export would not update the index even of its own checkout.
        if let (true, Ok(target)) = (is_checkout, fs::read_link(git_dir.join("HEAD"))) {
            if resolve_ref_name(repo, &target.to_string_lossy())? == refname {
                return Err(in_use(git_dir, "checked out through a symbolic link"));
            }
        }
        if !is_own && is_checkout {
            if let Some(target) = read("HEAD")?.strip_prefix("ref:") {
                if resolve_ref_name(repo, target.trim())? == refname {
                    return Err(in_use(git_dir, "checked out"));
                }
            }
        }
        for head_name in ["rebase-merge/head-name", "rebase-apply/head-name"] {
            if read(head_name)?.trim() == refname {
                return Err(in_use(git_dir, "being rebased"));
            }
        }
        if read("rebase-merge/update-refs")?
            .lines()
            .any(|line| line == refname)
        {
            return Err(in_use(git_dir, "being updated by a rebase"));
        }
        let bisected = read("BISECT_START")?;
        if format!("refs/heads/{}", bisected.trim()) == refname {
            return Err(in_use(git_dir, "being bisected"));
        }
    }
    Ok(())
}

/// The locked index of one checkout. Dropping it releases the lock and leaves
/// the index alone, unless it was [published](Self::publish) or
/// [kept](Self::keep_for_recovery).
pub(crate) struct LockedIndex {
    index: PathBuf,
    lock: PathBuf,
    journal: ExportJournal,
    pending: Pending,
    released: bool,
}

/// What an unfinished export has in `index.lock`, and which branch move that
/// belongs to: `sorrel-export` in the checkout's Git directory, absent when no
/// export is unfinished.
///
/// If the process is killed, the next export or sync finds the record, sees
/// from the branch whether the move happened, and either puts the finished
/// index in place or discards it. An OS lock on `sorrel-export.lock`, which
/// ends with the process, tells a running export from an interrupted one.
struct ExportJournal {
    path: PathBuf,
    lock: fs::File,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Pending {
    /// Unique text `index.lock` holds until the finished index replaces it.
    placeholder: String,
    /// Set once the finished index is known.
    finished: Option<PendingMove>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct PendingMove {
    refname: String,
    /// Commit the branch moves to.
    target: String,
    /// Content id of the finished index.
    index: String,
}

impl ExportJournal {
    const NAME: &'static str = "sorrel-export";

    fn open(git_dir: &Path) -> GitExportResult<Self> {
        let path = git_dir.join(Self::NAME);
        let lock_path = path.with_extension("lock");
        let describe = || format!("could not lock {}", lock_path.display());
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(io_error(describe()))?;
        match lock.try_lock() {
            Ok(()) => Ok(Self { path, lock }),
            Err(fs::TryLockError::WouldBlock) => Err(io_error(describe())(io::Error::other(
                "another Sorrel export is using this checkout",
            ))),
            Err(fs::TryLockError::Error(error)) => Err(io_error(describe())(error)),
        }
    }

    /// Replaces the record in one step, so an interruption leaves the old one.
    fn write(&self, pending: &Pending) -> GitExportResult<()> {
        let scratch = self.path.with_extension("tmp");
        let result = (|| {
            let mut file = fs::File::create(&scratch)?;
            file.write_all(&serde_json::to_vec(pending)?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&scratch, &self.path)
        })();
        result.map_err(io_error(self.path.display().to_string()))
    }

    fn read(&self) -> GitExportResult<Option<Pending>> {
        optional(fs::read(&self.path))
            .and_then(|bytes| Ok(bytes.map(|b| serde_json::from_slice(&b)).transpose()?))
            .map_err(io_error(self.path.display().to_string()))
    }

    fn clear(&self) -> GitExportResult<()> {
        optional(fs::remove_file(&self.path))
            .map(|_| ())
            .map_err(io_error(self.path.display().to_string()))
    }
}

impl Drop for ExportJournal {
    fn drop(&mut self) {
        // Closing the file is not enough while a child process that another
        // thread is starting still has a copy of the handle.
        let _ = self.lock.unlock();
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn content_id(path: &Path) -> io::Result<String> {
    Ok(crate::ObjectId::for_bytes(&fs::read(path)?).to_hex())
}

/// Finishes or discards an export that was killed while it moved a branch
/// checked out in `repo`. Does nothing for a bare repository.
pub(crate) fn recover_export(repo: &git2::Repository) -> GitExportResult<()> {
    if repo.workdir().is_none() || !repo.path().join(ExportJournal::NAME).exists() {
        return Ok(());
    }
    recover_locked(repo, &ExportJournal::open(repo.path())?)
}

/// Any failure keeps the record, so recovery can be tried again.
fn recover_locked(repo: &git2::Repository, journal: &ExportJournal) -> GitExportResult<()> {
    let Some(pending) = journal.read()? else {
        return Ok(());
    };
    let index = repo.path().join("index");
    let lock = repo.path().join("index.lock");
    let context = || format!("could not recover {}", index.display());
    // A different or missing `index.lock` means the user already dealt with
    // the interruption; the index is theirs.
    let held = optional(content_id(&lock)).map_err(io_error(context()))?;
    let placeholder = crate::ObjectId::for_bytes(pending.placeholder.as_bytes()).to_hex();
    if let Some(held) = held {
        match pending.finished {
            Some(finished) if finished.index == held => {
                let tip = match repo.find_reference(&finished.refname) {
                    Ok(branch) => branch.target().map(|id| id.to_string()),
                    Err(error) if error.code() == git2::ErrorCode::NotFound => None,
                    Err(error) => return Err(error.into()),
                };
                if tip == Some(finished.target)
                    && resolve_ref_name(repo, "HEAD")? == finished.refname
                {
                    fs::rename(&lock, &index)
                } else {
                    fs::remove_file(&lock)
                }
            }
            _ if placeholder == held => fs::remove_file(&lock),
            _ => Ok(()),
        }
        .map_err(io_error(context()))?;
    }
    journal.clear()
}

impl LockedIndex {
    /// Takes `index.lock` the way Git does, refusing when it already exists.
    pub(crate) fn acquire(repo: &git2::Repository) -> GitExportResult<Self> {
        let journal = ExportJournal::open(repo.path())?;
        recover_locked(repo, &journal)?;
        let index = repo.path().join("index");
        let lock = repo.path().join("index.lock");
        let pending = Pending {
            placeholder: format!("sorrel export {}", unique_suffix()),
            finished: None,
        };
        journal.write(&pending)?;
        if let Err(error) = create_with_content(&lock, pending.placeholder.as_bytes()) {
            journal.clear()?;
            return Err(if error.kind() == io::ErrorKind::AlreadyExists {
                GitExportError::IndexLocked { lock }
            } else {
                io_error(format!("could not lock {}", index.display()))(error)
            });
        }
        Ok(Self {
            index,
            lock,
            journal,
            pending,
            released: false,
        })
    }

    /// Number of entries currently in the index.
    pub(crate) fn len(&self) -> GitExportResult<usize> {
        Ok(git2::Index::open(&self.index)?.len())
    }

    /// Writes the index that belongs to `new` into the lock file, starting
    /// from an index that belongs to `old`.
    ///
    /// Only paths that differ between the two trees change, so everything else
    /// staged stays staged. Staged content at a changed path is accepted only
    /// if it already equals one of the two sides; otherwise there is no result
    /// that keeps it, and the export is refused.
    pub(crate) fn stage(
        &mut self,
        repo: &git2::Repository,
        refname: &str,
        target: git2::Oid,
        old: Option<&git2::Tree<'_>>,
    ) -> GitExportResult<()> {
        let new = &repo.find_commit(target)?.tree()?;
        let unsupported = |detail: &str| GitExportError::UnsupportedIndex {
            index: self.index.clone(),
            detail: detail.to_owned(),
        };
        match repo.config()?.get_bool("core.sparseCheckout") {
            Ok(true) => return Err(unsupported("the checkout is sparse")),
            Ok(false) => {}
            Err(error) if error.code() == git2::ErrorCode::NotFound => {}
            Err(error) => return Err(error.into()),
        }

        // A directory of our own next to the index: no name in it can belong
        // to anyone else, and the finished file can be renamed into place.
        let scratch_dir = ScratchDir::create(&self.index)?;
        let scratch = scratch_dir.0.join("index");
        let mut written = None;
        match fs::copy(&self.index, &scratch) {
            Ok(_) => written = fs::metadata(&self.index).and_then(|m| m.modified()).ok(),
            // No index yet: start from an empty one.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(self.index.display().to_string())(error)),
        }
        let mut index = git2::Index::open(&scratch)?;

        let mut entries: BTreeMap<Vec<u8>, git2::IndexEntry> = BTreeMap::new();
        for entry in index.iter() {
            if (entry.flags >> 12) & 3 != 0 {
                return Err(unsupported("it has unmerged paths"));
            }
            entries.insert(entry.path.clone(), entry);
        }

        type Side = Option<(git2::Oid, u32)>;
        let mut changes: BTreeMap<Vec<u8>, (Side, Side)> = BTreeMap::new();
        let mut options = git2::DiffOptions::new();
        options.ignore_submodules(false);
        let diff = repo.diff_tree_to_tree(old, Some(new), Some(&mut options))?;
        for delta in diff.deltas() {
            for (file, is_new) in [(delta.old_file(), false), (delta.new_file(), true)] {
                let Some(path) = file.path_bytes().filter(|_| file.exists()) else {
                    continue;
                };
                let side = Some((file.id(), u32::from(file.mode())));
                let change = changes.entry(path.to_vec()).or_default();
                if is_new {
                    change.1 = side;
                } else {
                    change.0 = side;
                }
            }
        }

        let removed: BTreeSet<&[u8]> = changes
            .iter()
            .filter(|(_, (_, new))| new.is_none())
            .map(|(path, _)| path.as_slice())
            .collect();
        let mut conflicts = BTreeSet::new();
        for (path, (old, new)) in &changes {
            let staged = entries
                .get(path)
                .filter(|entry| entry.flags_extended & INTENT_TO_ADD == 0)
                .map(|entry| (entry.id, entry.mode));
            if staged != *old && staged != *new {
                conflicts.insert(path.clone());
            }
            if new.is_none() {
                continue;
            }
            // A staged file where the export needs a directory, or the reverse.
            let kept = |other: &[u8]| entries.contains_key(other) && !removed.contains(other);
            for (at, _) in path.iter().enumerate().filter(|(_, byte)| **byte == b'/') {
                if kept(&path[..at]) {
                    conflicts.insert(path[..at].to_vec());
                }
            }
            let below = [path.as_slice(), b"/"].concat();
            for (other, _) in entries.range(below.clone()..) {
                if !other.starts_with(&below) {
                    break;
                }
                if kept(other) {
                    conflicts.insert(other.clone());
                }
            }
        }
        if !conflicts.is_empty() {
            return Err(GitExportError::StagedConflict {
                index: self.index.clone(),
                paths: conflicts
                    .iter()
                    .map(|path| String::from_utf8_lossy(path).into_owned())
                    .collect(),
            });
        }

        let workdir = repo.workdir();
        for path in &removed {
            if entries.contains_key(*path) {
                index.remove(&bytes_to_path(path)?, 0)?;
            }
        }
        for (path, (_, new)) in &changes {
            let Some((id, mode)) = *new else { continue };
            let previous = entries.get(path);
            let mut entry = git2::IndexEntry {
                ctime: git2::IndexTime::new(0, 0),
                mtime: git2::IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                file_size: 0,
                id,
                flags: previous.map_or(0, |entry| entry.flags & ASSUME_UNCHANGED),
                flags_extended: previous.map_or(0, |entry| entry.flags_extended & SKIP_WORKTREE),
                path: path.clone(),
            };
            refresh_stat(&mut entry, workdir)?;
            index.add(&entry)?;
        }
        // Git trusts an entry's recorded file times unless they are as new as
        // the index file, because the file may have changed again within the
        // same clock tick. The rewritten index is newer, so entries that
        // relied on that rule must be checked now.
        if let Some(written) = written {
            for (path, mut entry) in entries {
                if changes.contains_key(&path) || !is_racy(&entry, written) {
                    continue;
                }
                refresh_stat(&mut entry, workdir)?;
                index.add(&entry)?;
            }
        }
        index.write()?;
        let write_error = || format!("could not write {}", self.lock.display());
        let index = content_id(&scratch).map_err(io_error(write_error()))?;
        self.pending.finished = Some(PendingMove {
            refname: refname.to_owned(),
            target: target.to_string(),
            index,
        });
        // Recorded first: until the rename, `index.lock` still holds the
        // placeholder, which recovery also recognizes.
        self.journal.write(&self.pending)?;
        fs::rename(&scratch, &self.lock).map_err(io_error(write_error()))
    }

    /// Makes the staged index current and releases the lock. On failure the
    /// lock is still held.
    pub(crate) fn publish(&mut self) -> GitExportResult<()> {
        fs::rename(&self.lock, &self.index).map_err(io_error(format!(
            "could not update {}",
            self.index.display()
        )))?;
        // The export is complete. A record that cannot be removed now does no
        // harm: without `index.lock`, the next export discards it.
        self.released = true;
        let _ = self.journal.clear();
        Ok(())
    }

    /// Leaves the finished index and its record for the next export or sync.
    pub(crate) fn keep_for_recovery(&mut self) {
        self.released = true;
    }
}

impl Drop for LockedIndex {
    fn drop(&mut self) {
        // The record stays if the lock cannot be removed.
        if !self.released && optional(fs::remove_file(&self.lock)).is_ok() {
            let _ = self.journal.clear();
        }
    }
}

/// Creates `path` with `content` in one step where the filesystem has hard
/// links, so an interruption never leaves an empty file. Fails if it exists.
fn create_with_content(path: &Path, content: &[u8]) -> io::Result<()> {
    let scratch = path.with_file_name(format!("sorrel-lock-{}", unique_suffix()));
    fs::write(&scratch, content)?;
    let linked = fs::hard_link(&scratch, path);
    // A leftover scratch file is harmless; `path` decides the outcome.
    let _ = fs::remove_file(&scratch);
    match linked {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(error),
        Err(_) => fs::File::create_new(path)?.write_all(content),
    }
}

fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("{}-{nanos}", std::process::id())
}

/// A uniquely named directory beside the index, removed when dropped.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create(index: &Path) -> GitExportResult<Self> {
        let path = index.with_file_name(format!("sorrel-index-{}", unique_suffix()));
        // `create_dir` refuses an existing name.
        fs::create_dir(&path).map_err(io_error(path.display().to_string()))?;
        Ok(Self(path))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Whether the file behind `entry` may have changed in the same clock tick as
/// the index `written` at that time.
fn is_racy(entry: &git2::IndexEntry, written: std::time::SystemTime) -> bool {
    let Ok(written) = written.duration_since(std::time::UNIX_EPOCH) else {
        return true;
    };
    let seconds = i64::from(entry.mtime.seconds());
    let written_seconds = i64::try_from(written.as_secs()).unwrap_or(i64::MAX);
    (seconds, entry.mtime.nanoseconds()) >= (written_seconds, written.subsec_nanos())
}

/// Records the working-tree file's identity when its bytes are exactly the
/// entry's content, so Git reports it as unchanged without rereading it.
/// Otherwise clears it, which makes Git compare the contents.
fn refresh_stat(entry: &mut git2::IndexEntry, workdir: Option<&Path>) -> GitExportResult<()> {
    entry.ctime = git2::IndexTime::new(0, 0);
    entry.mtime = git2::IndexTime::new(0, 0);
    (entry.dev, entry.ino, entry.uid, entry.gid, entry.file_size) = (0, 0, 0, 0, 0);
    #[cfg(unix)]
    if let Some(workdir) = workdir {
        use std::os::unix::fs::MetadataExt;
        let path = workdir.join(bytes_to_path(&entry.path)?);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return Ok(());
        };
        let same = metadata.is_file()
            && git2::Oid::hash_file(git2::ObjectType::Blob, &path).is_ok_and(|id| id == entry.id);
        if same {
            // The index format stores the low 32 bits of each value.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                entry.ctime =
                    git2::IndexTime::new(metadata.ctime() as i32, metadata.ctime_nsec() as u32);
                entry.mtime =
                    git2::IndexTime::new(metadata.mtime() as i32, metadata.mtime_nsec() as u32);
                entry.dev = metadata.dev() as u32;
                entry.ino = metadata.ino() as u32;
                entry.uid = metadata.uid();
                entry.gid = metadata.gid();
                entry.file_size = metadata.size() as u32;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = workdir;
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)]
fn bytes_to_path(bytes: &[u8]) -> GitExportResult<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: &[u8]) -> GitExportResult<PathBuf> {
    std::str::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|error| git2::Error::from_str(&error.to_string()).into())
}
