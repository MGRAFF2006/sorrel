//! Undoing a working-tree restore that did not finish.
//!
//! A restore replaces each file in one step, so an interrupted one leaves every
//! path with either its old or its new content. Anything else was written by
//! someone else and is kept.

use crate::snapshot::{
    read_blob, read_snapshot, read_tree, replace_file, safe_target_path, EntryMode, EntryType,
    SnapshotError, SnapshotResult,
};
use crate::{ObjectId, ObjectStore};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

/// Files and directories recorded in one snapshot.
#[derive(Default)]
struct Entries {
    files: BTreeMap<PathBuf, (ObjectId, EntryMode)>,
    directories: BTreeSet<PathBuf>,
}

fn read_entries(store: &impl ObjectStore, snapshot: &ObjectId) -> SnapshotResult<Entries> {
    let mut entries = Entries::default();
    let mut trees = vec![read_snapshot(store, snapshot)?.root_tree.id];
    while let Some(tree) = trees.pop() {
        for entry in read_tree(store, &tree)?.entries {
            match entry.entry_type {
                EntryType::File => {
                    entries
                        .files
                        .insert(entry.path, (entry.object.id, entry.mode));
                }
                EntryType::Directory => {
                    trees.push(entry.object.id);
                    entries.directories.insert(entry.path);
                }
            }
        }
    }
    Ok(entries)
}

enum Found {
    Missing,
    File(Vec<u8>),
    Directory,
    /// The path is below a regular file.
    Blocked,
    /// A link or special file, or a path below one.
    Other,
}

fn look(root: &Path, relative: &Path) -> SnapshotResult<Found> {
    let mut path = root.to_owned();
    let mut found = Found::Directory;
    for component in relative.components() {
        path.push(component);
        found = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => Found::Directory,
            Ok(metadata) if metadata.is_file() && path == root.join(relative) => {
                Found::File(fs::read(&path).map_err(|source| SnapshotError::io(&path, source))?)
            }
            Ok(metadata) if metadata.is_file() => return Ok(Found::Blocked),
            Ok(_) => return Ok(Found::Other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Found::Missing),
            Err(source) => return Err(SnapshotError::io(&path, source)),
        };
    }
    Ok(found)
}

/// Puts the working tree at `root` back to snapshot `from` after a restore of
/// `to`, followed by writing `extra` files (path → blob), stopped anywhere.
///
/// Only paths with content that the restore wrote or removed are changed. The
/// returned paths differ from both sides and were left alone. Can be repeated
/// if it is itself interrupted. `scratch` is as for
/// [`crate::restore_snapshot_replacing`].
pub fn undo_restore(
    store: &impl ObjectStore,
    root: &Path,
    from: &ObjectId,
    to: &ObjectId,
    extra: &BTreeMap<PathBuf, ObjectId>,
    scratch: &Path,
) -> SnapshotResult<Vec<PathBuf>> {
    let old = read_entries(store, from)?;
    let new = read_entries(store, to)?;
    let mut kept = BTreeSet::new();
    let written = |path: &Path, content: &[u8]| -> SnapshotResult<bool> {
        let ids = new.files.get(path).map(|(id, _)| id);
        for id in ids.into_iter().chain(extra.get(path)) {
            if read_blob(store, id)?.content == content {
                return Ok(true);
            }
        }
        Ok(false)
    };

    for path in new.files.keys().chain(extra.keys()) {
        let target = safe_target_path(root, path)?;
        if old.files.contains_key(path) {
            continue;
        }
        match look(root, path)? {
            Found::Missing | Found::Blocked => {}
            Found::File(content) if written(path, &content)? => {
                fs::remove_file(&target).map_err(|source| SnapshotError::io(&target, source))?;
            }
            // The old snapshot may have a directory here.
            Found::Directory if old.directories.contains(path) => {}
            _ => {
                kept.insert(path.clone());
            }
        }
    }
    // Deepest first. A directory that still holds something stays.
    let mut added: BTreeSet<&Path> = new.directories.iter().map(PathBuf::as_path).collect();
    added.extend(extra.keys().flat_map(|path| path.ancestors().skip(1)));
    for path in added.into_iter().rev() {
        if path.as_os_str().is_empty() || old.directories.contains(path) {
            continue;
        }
        if matches!(look(root, path)?, Found::Directory) {
            let _ = fs::remove_dir(root.join(path));
        }
    }

    for path in &old.directories {
        match look(root, path)? {
            Found::Directory => {}
            Found::Missing => {
                let target = safe_target_path(root, path)?;
                fs::create_dir(&target).map_err(|source| SnapshotError::io(&target, source))?;
            }
            Found::File(_) | Found::Blocked | Found::Other => {
                kept.insert(path.clone());
            }
        }
    }
    for (path, (id, mode)) in &old.files {
        let content = read_blob(store, id)?.content;
        let restore = match look(root, path)? {
            // A restore never leaves a path missing that both sides have.
            Found::Missing => !new.files.contains_key(path),
            Found::File(current) => current == content || written(path, &current)?,
            Found::Directory | Found::Blocked | Found::Other => false,
        };
        if restore {
            replace_file(
                &safe_target_path(root, path)?,
                &content,
                Some(*mode),
                scratch,
            )?;
        } else {
            kept.insert(path.clone());
        }
    }
    Ok(kept.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        materialize_snapshot, restore_snapshot_replacing, write_blob, InMemoryObjectStore,
        SnapshotOptions,
    };
    use tempfile::TempDir;

    fn put(root: &Path, files: &[(&str, &str)]) {
        for (path, content) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
    }

    fn snapshot(store: &InMemoryObjectStore, root: &Path) -> ObjectId {
        materialize_snapshot(store, root, SnapshotOptions::new("repo"))
            .unwrap()
            .id
    }

    fn listing(root: &Path) -> BTreeMap<PathBuf, Option<String>> {
        let mut found = BTreeMap::new();
        let mut pending = vec![root.to_owned()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                let content = path.is_file().then(|| fs::read_to_string(&path).unwrap());
                if content.is_none() {
                    pending.push(path.clone());
                }
                found.insert(path.strip_prefix(root).unwrap().to_owned(), content);
            }
        }
        found
    }

    const OLD: &[(&str, &str)] = &[
        ("same", "same"),
        ("changed", "old"),
        ("removed/file", "old"),
        ("was-file", "old"),
        ("was-dir/file", "old"),
    ];
    const NEW: &[(&str, &str)] = &[
        ("same", "same"),
        ("changed", "new"),
        ("added/deep/file", "new"),
        ("was-file/inner", "new"),
        ("was-dir", "new"),
    ];

    /// Every subset of the finished steps is undone completely.
    #[test]
    fn undoes_a_restore_stopped_after_any_step() {
        let store = InMemoryObjectStore::new();
        let (old, new) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        put(old.path(), OLD);
        fs::create_dir(old.path().join("empty")).unwrap();
        put(new.path(), NEW);
        let (from, to) = (snapshot(&store, old.path()), snapshot(&store, new.path()));
        let extra = BTreeMap::from([(
            PathBuf::from("conflict/file"),
            write_blob(&store, b"<<<<<<< ours\n").unwrap().id,
        )]);

        for steps in 0..64_u32 {
            let done = |step: u32| steps & (1 << step) != 0;
            let tree = TempDir::new().unwrap();
            let scratch = TempDir::new().unwrap();
            let root = tree.path();
            put(root, OLD);
            fs::create_dir(root.join("empty")).unwrap();
            if done(0) {
                put(root, &[("changed", "new")]);
            }
            if done(1) {
                fs::remove_dir_all(root.join("removed")).unwrap();
            }
            if done(2) {
                put(root, &[("added/deep/file", "new")]);
            }
            if done(3) {
                fs::remove_file(root.join("was-file")).unwrap();
                put(root, &[("was-file/inner", "new")]);
            }
            if done(4) {
                fs::remove_dir_all(root.join("was-dir")).unwrap();
                put(root, &[("was-dir", "new")]);
            }
            if done(5) {
                put(root, &[("conflict/file", "<<<<<<< ours\n")]);
                fs::remove_dir(root.join("empty")).unwrap();
            }

            let kept = undo_restore(&store, root, &from, &to, &extra, scratch.path()).unwrap();
            assert_eq!(kept, Vec::<PathBuf>::new(), "{steps:b}");
            assert_eq!(listing(root), listing(old.path()), "{steps:b}");
        }
    }

    #[test]
    fn keeps_what_the_restore_did_not_write() {
        let store = InMemoryObjectStore::new();
        let (old, new) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        put(old.path(), OLD);
        put(new.path(), NEW);
        let (from, to) = (snapshot(&store, old.path()), snapshot(&store, new.path()));
        let scratch = TempDir::new().unwrap();
        let root = old.path();
        restore_snapshot_replacing(&store, &to, new.path(), scratch.path()).unwrap();

        put(root, &[("changed", "ne"), ("untracked", "mine")]);
        put(
            root,
            &[("added/deep/file", "mine"), ("added/other", "mine")],
        );
        fs::remove_file(root.join("same")).unwrap();
        fs::remove_file(root.join("removed/file")).unwrap();
        let kept =
            undo_restore(&store, root, &from, &to, &BTreeMap::new(), scratch.path()).unwrap();

        let kept: Vec<_> = kept.iter().map(|path| path.to_str().unwrap()).collect();
        assert_eq!(kept, ["added/deep/file", "changed", "same"]);
        let after = listing(root);
        for (path, content) in [
            ("changed", "ne"),
            ("untracked", "mine"),
            ("added/deep/file", "mine"),
            ("added/other", "mine"),
            ("removed/file", "old"),
        ] {
            assert_eq!(after[Path::new(path)].as_deref(), Some(content));
        }
        assert!(!after.contains_key(Path::new("same")));
    }

    #[cfg(unix)]
    #[test]
    fn restores_modes_and_does_not_follow_links() {
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let (old, new) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        put(old.path(), &[("run", "tool"), ("dir/file", "old")]);
        put(new.path(), &[("run", "tool"), ("dir/file", "new")]);
        fs::set_permissions(old.path().join("run"), fs::Permissions::from_mode(0o755)).unwrap();
        let (from, to) = (snapshot(&store, old.path()), snapshot(&store, new.path()));
        let outside = TempDir::new().unwrap();
        put(outside.path(), &[("file", "new")]);
        fs::set_permissions(old.path().join("run"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_dir_all(old.path().join("dir")).unwrap();
        std::os::unix::fs::symlink(outside.path(), old.path().join("dir")).unwrap();

        let scratch = TempDir::new().unwrap();
        let kept = undo_restore(
            &store,
            old.path(),
            &from,
            &to,
            &BTreeMap::new(),
            scratch.path(),
        )
        .unwrap();
        assert_eq!(kept, [PathBuf::from("dir"), PathBuf::from("dir/file")]);
        assert_eq!(fs::read(outside.path().join("file")).unwrap(), b"new");
        let mode = fs::metadata(old.path().join("run")).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o755);
    }
}
