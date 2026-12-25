//! Changing the working tree from one snapshot to another so that a failure or
//! a killed process never leaves a mixture of both.
//!
//! `.sorrel/RESTORE_STATE` records what stood at every affected path while files
//! change. The command commits by moving HEAD, or by recording or removing the
//! pending merge; after that the record is stale. If the command does not get
//! that far, it or the next one puts back what was there, unrecorded work
//! included. Files changed by anyone else since are kept.

use crate::{repo, workspace};
use serde::{Deserialize, Serialize};
use sorrel_core::{
    parse_object_id_hex, read_snapshot_files, record_originals, replace_file,
    restore_snapshot_replacing, undo_restore, validate_snapshot_restore, write_blob,
    FileObjectStore, ObjectId, Original, Originals, UndoneRestore,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) const RESTORE_STATE_FILE: &str = "RESTORE_STATE";
/// Unrecorded contents that RESTORE_STATE refers to.
const SAVED_DIR: &str = "restore-saved";
/// Unrecorded contents that could not be put back.
const RECOVERED_DIR: &str = "recovered";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RestoreState {
    version: u32,
    command: String,
    to: String,
    head: Option<repo::Head>,
    /// How many there were.
    operations: usize,
    end: End,
    /// Files written after `to`: path → blob.
    files: BTreeMap<PathBuf, String>,
    originals: Originals,
}

/// What a command publishes once all files are in place.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum End {
    /// A HEAD, with the operation of this id.
    Operation(String),
    /// A pending merge.
    MergeStarted,
    /// That there is no pending merge any more.
    MergeEnded,
}

impl End {
    /// The HEAD `prepared` publishes.
    #[must_use]
    pub fn head(prepared: &repo::PreparedTransition) -> Self {
        Self::Operation(prepared.operation_id.clone())
    }
}

/// File contents by workspace-relative path.
pub type Contents = BTreeMap<PathBuf, Vec<u8>>;

/// An interrupted change that was undone.
#[derive(Debug)]
pub struct Undone {
    pub command: String,
    /// Paths that were changed since and therefore left alone.
    pub kept: Vec<PathBuf>,
    /// Where the unrecorded contents went that stood at such paths before.
    pub recovered: Option<PathBuf>,
    /// Paths that others could use before and only their owner can now.
    pub restricted: Vec<PathBuf>,
}

fn state_path() -> PathBuf {
    repo::sorrel_dir().join(RESTORE_STATE_FILE)
}

fn engine<T, E: std::fmt::Display>(result: Result<T, E>) -> io::Result<T> {
    result.map_err(|error| io::Error::other(error.to_string()))
}

/// A directory of its own in `.sorrel/`, private because contents of private
/// files pass through it.
fn own_directory(name: &str) -> io::Result<PathBuf> {
    let path = repo::sorrel_dir().join(name);
    fs::create_dir_all(&path)?;
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err(io::Error::other(format!(
            "`{}` must be a directory, not a symlink",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(path)
}

/// Holds each new file until it is complete.
const SCRATCH_DIR: &str = "restore-tmp";

fn scratch() -> io::Result<PathBuf> {
    own_directory(SCRATCH_DIR)
}

/// Whether an earlier command stopped while it changed the working tree.
#[must_use]
pub fn is_pending() -> bool {
    // If it cannot be told, `recover` says why.
    is_pending_at(Path::new(".")).unwrap_or(true)
}

/// Like [`is_pending`], for the workspace rooted at `root`.
pub fn is_pending_at(root: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(root.join(state_path())) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn clear() -> io::Result<()> {
    match fs::remove_file(state_path()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => remove_copies(),
    }
}

/// Removes contents that no record refers to any more, or not yet.
fn remove_copies() -> io::Result<()> {
    for name in [SAVED_DIR, SCRATCH_DIR] {
        // Removes a symlink itself, not what it leads to.
        match fs::remove_dir_all(repo::sorrel_dir().join(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// Undoes an unfinished change. Call with the workspace lock held and pending
/// metadata recovered, before reading HEAD or the working tree.
pub fn recover() -> io::Result<Option<Undone>> {
    // Only certainty allows removing the copies.
    if !is_pending_at(Path::new("."))? {
        // Not worth failing a command for.
        let _ = remove_copies();
        return Ok(None);
    }
    let explain = |error: io::Error| {
        io::Error::new(
            error.kind(),
            format!(
                "an earlier command stopped while changing the working tree and could not be undone: {error}; fix the cause and run any command again, or delete `{}` to keep the files as they are (first copy what you need from `{}`, which holds the unrecorded contents from before and is then removed)",
                state_path().display(),
                repo::sorrel_dir().join(SAVED_DIR).display()
            ),
        )
    };
    let state: RestoreState = fs::read(state_path())
        .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
        .map_err(explain)?;
    if state.version != VERSION {
        return Err(explain(io::Error::other("unsupported record version")));
    }
    let head = repo::load_head()?;
    let operations = repo::load_operations().map_err(explain)?;
    // Starting or aborting a merge is no operation. If there were any since, an
    // older Sorrel may have begun or ended the merge instead.
    let undisturbed = head == state.head && operations.len() == state.operations;
    let merging = repo::merge_in_progress_at(Path::new(".")).map_err(explain)?;
    let ended = match &state.end {
        End::Operation(id) => operations.iter().any(|(done, _)| done == id),
        End::MergeStarted => merging && undisturbed,
        End::MergeEnded => !merging && undisturbed,
    };
    if ended {
        clear().map_err(explain)?;
        return Ok(None);
    }
    // An older Sorrel, which does not know the record, went on from there. What
    // the files hold now is recorded, but not what they held before.
    let merge_ended = matches!(state.end, End::MergeEnded) && !merging && !undisturbed;
    if head != state.head || merge_ended {
        let paths: Vec<_> = state.originals.keys().cloned().collect();
        if let Some(saved) = keep_saved(&state.originals, &paths).map_err(explain)? {
            eprintln!(
                "note: an interrupted `sorrel {}` had replaced files that were not recorded; their contents are in {}",
                state.command,
                repo::display_path(&saved)
            );
        }
        clear().map_err(explain)?;
        return Ok(None);
    }
    let UndoneRestore { kept, restricted } = undo(&state).map_err(explain)?;
    let recovered = keep_saved(&state.originals, &kept).map_err(explain)?;
    clear().map_err(explain)?;
    Ok(Some(Undone {
        command: state.command,
        kept,
        recovered,
        restricted,
    }))
}

/// Copies saved contents of paths that were not put back to a directory of
/// their own, which is returned.
fn keep_saved(originals: &Originals, kept: &[PathBuf]) -> io::Result<Option<PathBuf>> {
    let mut directory = None;
    for path in kept {
        let Some(Original::File {
            blob, saved: true, ..
        }) = originals.get(path)
        else {
            continue;
        };
        let directory = match &directory {
            Some(directory) => directory,
            None => {
                let parent = own_directory(RECOVERED_DIR)?;
                // Colons are not allowed in names everywhere.
                let prefix = format!("{}-", repo::now_rfc3339().replace(':', ""));
                let created = tempfile::Builder::new()
                    .prefix(&prefix)
                    .tempdir_in(parent)?;
                directory.insert(created.keep())
            }
        };
        let target = directory.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut saved = fs::File::open(repo::sorrel_dir().join(SAVED_DIR).join(blob))?;
        // Not a copy that is opened again: Windows flushes only what is open for
        // writing.
        let mut copy = fs::File::create_new(&target)?;
        #[cfg(unix)]
        copy.set_permissions(saved.metadata()?.permissions())?;
        io::copy(&mut saved, &mut copy)?;
        copy.sync_all()?;
    }
    if let Some(directory) = &directory {
        sorrel_core::durability::flush_root_ancestors(directory)?;
    }
    Ok(directory)
}

fn undo(state: &RestoreState) -> io::Result<UndoneRestore> {
    let store = engine(FileObjectStore::open_existing(repo::object_store_root()))?;
    let files = state
        .files
        .iter()
        .map(|(path, id)| Ok((path.clone(), engine(parse_object_id_hex(id))?)))
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    engine(undo_restore(
        &store,
        Path::new("."),
        &state.originals,
        &engine(parse_object_id_hex(&state.to))?,
        &files,
        &repo::sorrel_dir().join(SAVED_DIR),
        &scratch()?,
    ))
}

/// Restores `to` over `from` and publishes `prepared`, or changes nothing.
pub fn switch(
    store: &FileObjectStore,
    command: &str,
    from: &ObjectId,
    to: &ObjectId,
    prepared: repo::PreparedTransition,
) -> io::Result<()> {
    let end = End::head(&prepared);
    let files = BTreeMap::new();
    transition(store, command, (from, to), &files, end, || {
        repo::publish_prepared(prepared)
    })
}

/// Everything [`transition`] checks before it changes anything.
fn plan(
    store: &FileObjectStore,
    (from, to): (&ObjectId, &ObjectId),
    files: &Contents,
    keeps_rules: bool,
) -> io::Result<Restore> {
    // Returning to HEAD, whose own rules the caller checked, replaces those in
    // the directory.
    if keeps_rules {
        if let Some(layout) = workspace::current() {
            workspace::validate_snapshot_secrets(layout, store, to)?;
        }
    }
    let plan = Restore::plan(store, from, to)?;
    let known = engine(validate_snapshot_restore(store, from))?;
    for path in files.keys().filter(|path| !known.contains(*path)) {
        if fs::symlink_metadata(path).is_ok() {
            return Err(would_overwrite(path));
        }
    }
    for (path, content) in files {
        refuse_read_only(path, content)?;
    }
    Ok(plan)
}

/// Fails if restoring `to` over `from` and writing `files` would be refused.
pub fn check(
    store: &FileObjectStore,
    from: &ObjectId,
    to: &ObjectId,
    files: &Contents,
) -> io::Result<()> {
    plan(store, (from, to), files, true)?;
    repo::load_operations().map(|_| ())
}

/// Restores `to` over `from`, writes `files` and calls `commit`, which must
/// publish what `end` says. If any of it fails, the working tree is put back.
pub fn transition(
    store: &FileObjectStore,
    command: &str,
    (from, to): (&ObjectId, &ObjectId),
    files: &Contents,
    end: End,
    commit: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let keeps_rules = !matches!(end, End::MergeEnded);
    let plan = plan(store, (from, to), files, keeps_rules)?;
    let mut blobs = BTreeMap::new();
    for (path, content) in files {
        blobs.insert(path.clone(), engine(write_blob(store, content))?.id);
    }
    remove_copies()?;
    let head = repo::load_head()?;
    // `from` can be a picture of the working files that nothing refers to.
    let recorded = match &head {
        Some(head) => engine(parse_object_id_hex(&head.snapshot))?,
        None => *from,
    };
    let originals = engine(record_originals(
        store,
        Path::new("."),
        (from, &recorded),
        to,
        &blobs,
        &own_directory(SAVED_DIR)?,
    ))?;
    let state = RestoreState {
        version: VERSION,
        command: command.to_owned(),
        to: to.to_hex(),
        head,
        operations: repo::load_operations()?.len(),
        end,
        files: blobs
            .into_iter()
            .map(|(path, id)| (path, id.to_hex()))
            .collect(),
        originals,
    };
    repo::write_json_atomic(&state_path(), &serde_json::to_value(&state)?)?;
    let applied = (|| {
        plan.run(store)?;
        let scratch = scratch()?;
        for (path, content) in files {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(Path::new(".").join(parent))?;
            }
            engine(replace_file(path, content, None, &scratch))?;
        }
        commit()
    })();
    match applied {
        Ok(()) => {
            // Stale from here on; the next command drops it if this fails.
            let _ = clear();
            Ok(())
        }
        // The next command first finishes a started publication.
        Err(error) if repo::metadata_transaction_pending() => Err(error),
        Err(error) => Err(match recover() {
            Ok(Some(undone)) => match undone.describe_rest() {
                rest if rest.is_empty() => error,
                rest => io::Error::new(error.kind(), format!("{error}{rest}")),
            },
            Ok(None) => error,
            Err(second) => io::Error::new(error.kind(), format!("{error}; {second}")),
        }),
    }
}

impl Undone {
    /// What is not as before. Empty, or begins with a semicolon.
    fn describe_rest(&self) -> String {
        let list = |paths: &[PathBuf]| {
            let paths: Vec<_> = paths.iter().map(|path| repo::display_path(path)).collect();
            paths.join(", ")
        };
        let mut text = String::new();
        if !self.kept.is_empty() {
            text.push_str(&format!(
                "; these paths no longer had the content it wrote and were left as they are: {}",
                list(&self.kept)
            ));
        }
        if let Some(directory) = &self.recovered {
            text.push_str(&format!(
                "; the unrecorded contents they had before are in {}",
                repo::display_path(directory)
            ));
        }
        if !self.restricted.is_empty() {
            text.push_str(&format!(
                "; these are back for their owner only, because they or their directory had been created again and would let in others than before; check who should have access: {}",
                list(&self.restricted)
            ));
        }
        text
    }
}

impl std::fmt::Display for Undone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "undid the working-tree changes of an interrupted `sorrel {}`",
            self.command
        )?;
        f.write_str(&self.describe_rest())
    }
}

/// Whether the filesystem of the workspace can hold all these paths.
pub(crate) fn check_names(paths: &BTreeSet<PathBuf>) -> io::Result<()> {
    if ignores_case()? {
        if let Some((first, second)) = same_ignoring_case(paths) {
            return Err(io::Error::other(format!(
                "this filesystem cannot hold both {} and {}",
                repo::display_path(first),
                repo::display_path(second)
            )));
        }
    }
    Ok(())
}

fn would_overwrite(path: &Path) -> io::Error {
    io::Error::other(format!(
        "restore would overwrite an untracked or ignored path: {}",
        repo::display_path(path)
    ))
}

/// Replacing the file would work, but someone meant to keep its content. Removing
/// a recorded read-only file is allowed.
fn refuse_read_only(path: &Path, content: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_file()
                && metadata.permissions().readonly()
                && fs::read(path)? != content =>
        {
            Err(io::Error::other(format!(
                "restore target is read-only: {}",
                repo::display_path(path)
            )))
        }
        _ => Ok(()),
    }
}

/// A checked restore. Making the plan changes nothing.
struct Restore {
    target: ObjectId,
    /// Directories it needs.
    needed: BTreeSet<PathBuf>,
    removed: BTreeSet<PathBuf>,
    /// Directories it does not have. Those with other files in them stay.
    unneeded: BTreeSet<PathBuf>,
    replaced_directories: Vec<PathBuf>,
}

impl Restore {
    /// Plans to restore `target`, which the caller checked for secrets, over
    /// `current`, deleting paths only the latter has. Refuses to touch anything
    /// else.
    fn plan(store: &FileObjectStore, current: &ObjectId, target: &ObjectId) -> io::Result<Self> {
        // Validate the complete object graph before removing any existing file.
        let current_paths = engine(validate_snapshot_restore(store, current))?;
        let target_paths = engine(validate_snapshot_restore(store, target))?;
        check_names(&target_paths)?;
        let current_files = engine(read_snapshot_files(store, current))?;
        let target_files = engine(read_snapshot_files(store, target))?;
        let removed: BTreeSet<_> = current_files
            .keys()
            .filter(|path| !target_files.contains_key(*path))
            .cloned()
            .collect();
        let mut replaced_directories = Vec::new();
        for path in current_files.keys().chain(target_paths.iter()) {
            for ancestor in path.ancestors().filter(|path| !path.as_os_str().is_empty()) {
                match fs::symlink_metadata(ancestor) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        return Err(io::Error::other(format!(
                            "refusing to restore through symlink {}",
                            repo::display_path(ancestor)
                        )));
                    }
                    Ok(metadata)
                        if !metadata.is_dir()
                            && ancestor != path
                            && !removed.contains(ancestor) =>
                    {
                        return Err(io::Error::other(format!(
                            "restore path is blocked by {}",
                            repo::display_path(ancestor)
                        )));
                    }
                    Ok(metadata)
                        if ancestor == path
                            && target_paths.contains(path)
                            && !target_files.contains_key(path)
                            && !metadata.is_dir()
                            && !removed.contains(path) =>
                    {
                        return Err(io::Error::other(format!(
                            "restore directory is blocked by an untracked or ignored path: {}",
                            repo::display_path(path)
                        )));
                    }
                    Ok(metadata)
                        if ancestor == path
                            && current_files.contains_key(path)
                            && !metadata.is_file() =>
                    {
                        return Err(io::Error::other(format!(
                            "tracked file is blocked by {}",
                            repo::display_path(path)
                        )));
                    }
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        for (path, content) in &target_files {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_dir() => {
                    validate_directory_replacement(path, &removed, &current_paths)?;
                    replaced_directories.push(path.clone());
                }
                Ok(metadata) if !metadata.is_file() || !current_files.contains_key(path) => {
                    return Err(would_overwrite(path));
                }
                Ok(metadata) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if metadata.nlink() > 1 {
                            return Err(io::Error::other(format!(
                                "restore would modify a hard-linked file: {}",
                                repo::display_path(path)
                            )));
                        }
                    }
                    #[cfg(not(unix))]
                    let _ = metadata;
                    refuse_read_only(path, content)?;
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => return Err(error),
            }
        }

        let unneeded = current_paths
            .iter()
            .filter(|path| !current_files.contains_key(*path) && !target_paths.contains(*path))
            .cloned()
            .collect();
        Ok(Self {
            target: *target,
            unneeded,
            needed: target_paths
                .into_iter()
                .filter(|path| !target_files.contains_key(path))
                .collect(),
            removed,
            replaced_directories,
        })
    }

    /// Never modifies `.sorrel/` except for its temporary files.
    fn run(&self, store: &FileObjectStore) -> io::Result<()> {
        for path in &self.removed {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => return Err(error),
            }
            remove_empty_parent_dirs(path, &self.needed)?;
        }
        // What is in a directory comes after it.
        for path in self.unneeded.iter().rev() {
            if !is_real_directory(path) {
                continue;
            }
            match fs::remove_dir(path) {
                Err(error)
                    if !matches!(
                        error.kind(),
                        io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
                    ) =>
                {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("cannot remove {}: {error}", repo::display_path(path)),
                    ));
                }
                _ => {}
            }
        }
        for path in &self.replaced_directories {
            remove_empty_directory_tree(path)?;
        }
        engine(restore_snapshot_replacing(
            store,
            &self.target,
            Path::new("."),
            &scratch()?,
        ))
    }
}

/// Whether there is a directory at `path` that no symlink leads to.
fn is_real_directory(path: &Path) -> bool {
    path.ancestors()
        .filter(|path| !path.as_os_str().is_empty())
        .all(|path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()))
}

fn validate_directory_replacement(
    path: &Path,
    removed: &BTreeSet<PathBuf>,
    current_paths: &BTreeSet<PathBuf>,
) -> io::Result<()> {
    // Empty untracked directories carry local state too.
    if !current_paths.contains(path) {
        return Err(io::Error::other(format!(
            "restore would overwrite an untracked or ignored path: {}",
            repo::display_path(path)
        )));
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        if entry.file_type()?.is_dir() {
            validate_directory_replacement(&child, removed, current_paths)?;
        } else if !entry.file_type()?.is_file() || !removed.contains(&child) {
            return Err(io::Error::other(format!(
                "restore would overwrite an untracked or ignored path: {}",
                repo::display_path(&child)
            )));
        }
    }
    Ok(())
}

fn remove_empty_directory_tree(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        remove_empty_directory_tree(&entry?.path())?;
    }
    fs::remove_dir(path)
}

/// Removes empty parent directories of `path` up to `.` or one that is `needed`,
/// which keeps its permissions that way.
fn remove_empty_parent_dirs(path: &Path, needed: &BTreeSet<PathBuf>) -> io::Result<()> {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() || dir == Path::new(".") || needed.contains(dir) {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => current = dir.parent(),
            // Not empty or not removable: stop walking up.
            Err(_) => break,
        }
    }
    Ok(())
}

/// Whether the workspace is on a filesystem that ignores case in file names.
fn ignores_case() -> io::Result<bool> {
    let other_case = repo::SORREL_DIR.to_uppercase();
    match fs::symlink_metadata(other_case) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Two paths that name the same file where case is ignored.
fn same_ignoring_case(paths: &BTreeSet<PathBuf>) -> Option<(&Path, &Path)> {
    let mut seen = BTreeMap::new();
    paths.iter().find_map(|path| {
        seen.insert(path.to_string_lossy().to_lowercase(), path.as_path())
            .map(|first| (first, path.as_path()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_paths_that_differ_only_in_case() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        let found = paths(&["a/Readme.md", "a/b", "a/readme.md"]);
        assert_eq!(
            same_ignoring_case(&found),
            Some((Path::new("a/Readme.md"), Path::new("a/readme.md")))
        );
        assert_eq!(same_ignoring_case(&paths(&["A/x", "a.x", "a"])), None);
    }
}
