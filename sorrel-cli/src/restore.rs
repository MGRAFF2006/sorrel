//! Changing the working tree from one snapshot to another so that a failure or
//! a killed process never leaves a mixture of both.
//!
//! `.sorrel/RESTORE_STATE` names both snapshots while files change. The command
//! commits by moving HEAD (or by recording the pending merge); after that the
//! record is stale. If the command does not get that far, it or the next one
//! puts the old files back. Files that match neither snapshot are kept.

use crate::{repo, workspace};
use serde::{Deserialize, Serialize};
use sorrel_core::{
    parse_object_id_hex, read_snapshot_files, replace_file, restore_snapshot_replacing,
    undo_restore, validate_snapshot_restore, write_blob, FileObjectStore, ObjectId,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

const RESTORE_STATE_FILE: &str = "RESTORE_STATE";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RestoreState {
    version: u32,
    command: String,
    from: String,
    to: String,
    head_before: Option<repo::Head>,
    /// `None` when the command ends in a pending merge instead of a new HEAD.
    head_after: Option<repo::Head>,
    /// Files written after `to`: path → blob.
    files: BTreeMap<String, String>,
}

/// File contents by workspace-relative path.
pub type Contents = BTreeMap<PathBuf, Vec<u8>>;

/// An interrupted change that was undone.
#[derive(Debug)]
pub struct Undone {
    pub command: String,
    /// Paths that were changed since and therefore left alone.
    pub kept: Vec<PathBuf>,
}

fn state_path() -> PathBuf {
    repo::sorrel_dir().join(RESTORE_STATE_FILE)
}

fn engine<T, E: std::fmt::Display>(result: Result<T, E>) -> io::Result<T> {
    result.map_err(|error| io::Error::other(error.to_string()))
}

fn scratch() -> io::Result<PathBuf> {
    let path = repo::sorrel_dir().join("tmp");
    fs::create_dir_all(&path)?;
    if fs::symlink_metadata(&path)?.is_dir() {
        Ok(path)
    } else {
        Err(io::Error::other(format!(
            "`{}` must be a directory, not a symlink",
            path.display()
        )))
    }
}

/// Whether an earlier command stopped while it changed the working tree.
#[must_use]
pub fn is_pending() -> bool {
    fs::symlink_metadata(state_path()).is_ok()
}

fn clear() -> io::Result<()> {
    match fs::remove_file(state_path()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Undoes an unfinished change. Call with the workspace lock held and pending
/// metadata recovered, before reading HEAD or the working tree.
pub fn recover() -> io::Result<Option<Undone>> {
    if !is_pending() {
        return Ok(None);
    }
    let explain = |error: io::Error| {
        io::Error::new(
            error.kind(),
            format!(
                "an earlier command stopped while changing the working tree and could not be undone: {error}; fix the cause and run any command again, or delete `{}` to keep the files as they are",
                state_path().display()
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
    let committed = match &state.head_after {
        Some(after) => state.head_before.as_ref() != Some(after) && head.as_ref() == Some(after),
        None => repo::merge_in_progress(),
    };
    // Any other HEAD was published by a command that does not know the record.
    if committed || head != state.head_before {
        clear().map_err(explain)?;
        return Ok(None);
    }
    let kept = undo(&state).map_err(explain)?;
    clear().map_err(explain)?;
    Ok(Some(Undone {
        command: state.command,
        kept,
    }))
}

fn undo(state: &RestoreState) -> io::Result<Vec<PathBuf>> {
    let store = engine(FileObjectStore::open_existing(repo::object_store_root()))?;
    let files = state
        .files
        .iter()
        .map(|(path, id)| Ok((PathBuf::from(path), engine(parse_object_id_hex(id))?)))
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    engine(undo_restore(
        &store,
        Path::new("."),
        &engine(parse_object_id_hex(&state.from))?,
        &engine(parse_object_id_hex(&state.to))?,
        &files,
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
    let after = prepared.head().cloned();
    let files = BTreeMap::new();
    transition(store, command, (from, to), &files, after, || {
        repo::publish_prepared(prepared)
    })
}

/// Restores `to` over `from`, writes `files` and calls `commit`, which must
/// publish `head_after`, or record a pending merge if that is `None`. If any of
/// it fails, the working tree is put back.
pub fn transition(
    store: &FileObjectStore,
    command: &str,
    (from, to): (&ObjectId, &ObjectId),
    files: &Contents,
    head_after: Option<repo::Head>,
    commit: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if let Some(layout) = workspace::current() {
        workspace::validate_snapshot_secrets(layout, store, to)?;
    }
    let plan = Restore::plan(store, from, to, false)?;
    let known = engine(validate_snapshot_restore(store, from))?;
    for path in files.keys().filter(|path| !known.contains(*path)) {
        if fs::symlink_metadata(path).is_ok() {
            return Err(would_overwrite(path));
        }
    }
    let apply = || {
        plan.run(store)?;
        let scratch = scratch()?;
        for (path, content) in files {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(Path::new(".").join(parent))?;
            }
            engine(replace_file(path, content, None, &scratch))?;
        }
        commit()
    };
    if from == to && files.is_empty() {
        return apply();
    }

    let mut blobs = BTreeMap::new();
    for (path, content) in files {
        let name = path
            .to_str()
            .ok_or_else(|| io::Error::other("a recorded path is not valid UTF-8"))?;
        blobs.insert(
            name.to_owned(),
            engine(write_blob(store, content))?.id.to_hex(),
        );
    }
    let state = RestoreState {
        version: VERSION,
        command: command.to_owned(),
        from: from.to_hex(),
        to: to.to_hex(),
        head_before: repo::load_head()?,
        head_after,
        files: blobs,
    };
    repo::write_json_atomic(&state_path(), &serde_json::to_value(&state)?)?;
    match apply() {
        Ok(()) => {
            // Stale from here on; the next command drops it if this fails.
            let _ = clear();
            Ok(())
        }
        // The next command first finishes a started publication.
        Err(error) if repo::metadata_transaction_pending() => Err(error),
        Err(error) => Err(match recover() {
            Ok(Some(undone)) if !undone.kept.is_empty() => {
                io::Error::new(error.kind(), format!("{error}; {}", undone.describe_kept()))
            }
            Ok(_) => error,
            Err(second) => io::Error::new(error.kind(), format!("{error}; {second}")),
        }),
    }
}

impl Undone {
    fn describe_kept(&self) -> String {
        let paths: Vec<_> = self
            .kept
            .iter()
            .map(|path| repo::display_path(path))
            .collect();
        format!(
            "these paths no longer had the content it wrote and were left as they are: {}",
            paths.join(", ")
        )
    }
}

impl std::fmt::Display for Undone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "undid the working-tree changes of an interrupted `sorrel {}`",
            self.command
        )?;
        if !self.kept.is_empty() {
            write!(f, "; {}", self.describe_kept())?;
        }
        Ok(())
    }
}

fn would_overwrite(path: &Path) -> io::Error {
    io::Error::other(format!(
        "restore would overwrite an untracked or ignored path: {}",
        repo::display_path(path)
    ))
}

/// A checked restore. Making the plan changes nothing.
pub struct Restore {
    target: ObjectId,
    removed: BTreeSet<PathBuf>,
    replaced_directories: Vec<PathBuf>,
}

impl Restore {
    /// Plans to restore `target`, which the caller checked for secrets, over `current`, deleting paths only the latter
    /// has. Refuses to touch anything else, except that `again` accepts files
    /// an earlier, interrupted run of the same restore already wrote.
    pub fn plan(
        store: &FileObjectStore,
        current: &ObjectId,
        target: &ObjectId,
        again: bool,
    ) -> io::Result<Self> {
        // Validate the complete object graph before removing any existing file.
        let current_paths = engine(validate_snapshot_restore(store, current))?;
        let target_paths = engine(validate_snapshot_restore(store, target))?;
        let current_files = engine(read_snapshot_files(store, current))?;
        let target_files = engine(read_snapshot_files(store, target))?;
        let already_written = |path: &Path| {
            again
                && target_files
                    .get(path)
                    .is_some_and(|content| fs::read(path).is_ok_and(|found| found == *content))
        };
        let already_directory =
            |path: &Path| again && target_paths.contains(path) && !target_files.contains_key(path);
        let removed: BTreeSet<_> = current_files
            .keys()
            .filter(|path| !target_files.contains_key(*path))
            .filter(|path| !(path.is_dir() && already_directory(path)))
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
                            && !removed.contains(ancestor)
                            && !already_written(ancestor) =>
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
                            && !metadata.is_file()
                            && !already_directory(path) =>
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
        for path in target_files.keys() {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_dir() => {
                    validate_directory_replacement(path, &removed, &current_paths)?;
                    replaced_directories.push(path.clone());
                }
                Ok(metadata)
                    if !metadata.is_file()
                        || !(current_files.contains_key(path) || already_written(path)) =>
                {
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
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => return Err(error),
            }
        }

        Ok(Self {
            target: *target,
            removed,
            replaced_directories,
        })
    }

    /// Never modifies `.sorrel/` except for its temporary files.
    pub fn run(&self, store: &FileObjectStore) -> io::Result<()> {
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
            remove_empty_parent_dirs(path)?;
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

/// Removes empty parent directories of `path` up to (but not including) `.`.
fn remove_empty_parent_dirs(path: &Path) -> io::Result<()> {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() || dir == Path::new(".") {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => current = dir.parent(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            // Directory not empty or not removable — stop walking up.
            Err(_) => break,
        }
    }
    Ok(())
}
