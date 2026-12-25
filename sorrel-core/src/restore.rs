//! Undoing a working-tree restore that did not finish.
//!
//! What stood at the affected paths is recorded first. A restore replaces each
//! file in one step, so an interrupted one leaves every path with either its
//! old or its new content. Anything else was written by someone else and is
//! kept.

use crate::snapshot::{
    self, blob_id, file_mode, parse_object_id, read_blob, read_snapshot, read_tree,
    replace_file_with_mode, safe_target_path, EntryMode, EntryType, FileMode, SnapshotError,
    SnapshotResult,
};
use crate::{ObjectId, ObjectStore};
use serde::{Deserialize, Serialize};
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

/// What stood at a path before a restore changed it. Modes are Unix permission
/// bits, 0 elsewhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Original {
    /// Nothing.
    Missing,
    /// A directory.
    Directory {
        /// Permission bits, with those that new entries inherit from.
        mode: u32,
        /// See [`Original::File`].
        access: String,
    },
    /// A regular file.
    File {
        /// Permission bits.
        mode: u32,
        /// Identifies its owner, group and access list. With others, the same
        /// permission bits would let in other people.
        access: String,
        /// Object id of its content as a blob.
        blob: String,
        /// The content is not in the object store but in the `saved` directory,
        /// in a file with that id as its name.
        saved: bool,
    },
}

/// Affected paths, relative to the restored directory, which is the empty path.
pub type Originals = BTreeMap<PathBuf, Original>;

/// Records what stands at every path that restoring `to` over `from` and then
/// writing `extra` files (path → blob) would change.
///
/// `from` is the snapshot whose files the restore replaces, and the one whose
/// contents count as recorded: those can be read from the store again. Other
/// contents are copied to `saved`, an existing private
/// directory, rather than to the object store: they may be secret.
pub fn record_originals(
    store: &impl ObjectStore,
    root: &Path,
    (from, recorded): (&ObjectId, &ObjectId),
    to: &ObjectId,
    extra: &BTreeMap<PathBuf, ObjectId>,
    saved: &Path,
) -> SnapshotResult<Originals> {
    let old = read_entries(store, from)?;
    let recorded = read_entries(store, recorded)?;
    let new = read_entries(store, to)?;
    // Whom the root lets in counts for everything in it.
    let mut originals = Originals::from([(PathBuf::new(), directory(root)?)]);
    for path in old
        .directories
        .iter()
        .map(PathBuf::as_path)
        .chain(directories_for(&new, extra))
    {
        let original = match look(root, path)? {
            Found::Directory => directory(&root.join(path))?,
            Found::Missing | Found::Blocked => Original::Missing,
            // Replaced by a directory, and recorded with the files, or not
            // touched at all.
            Found::File(_) | Found::Other => continue,
        };
        originals.insert(path.to_owned(), original);
    }
    for path in old.files.keys().chain(new.files.keys()).chain(extra.keys()) {
        let target = safe_target_path(root, path)?;
        let original = match look(root, path)? {
            Found::Missing | Found::Blocked => Original::Missing,
            Found::Directory => directory(&target)?,
            Found::Other => return Err(SnapshotError::UnsupportedFileType { path: target }),
            Found::File(content) => {
                let id = blob_id(&content);
                if !extra.contains_key(path)
                    && is_already(new.files.get(path), id, file_mode(&target)?)
                {
                    continue;
                }
                let recorded = recorded.files.get(path).is_some_and(|(old, _)| *old == id);
                if !recorded {
                    save(&saved.join(id.to_hex()), &content)?;
                }
                Original::File {
                    mode: permission_bits(&target)?,
                    access: access(&target)?,
                    blob: id.to_hex(),
                    saved: !recorded,
                }
            }
        };
        originals.insert(path.clone(), original);
    }
    Ok(originals)
}

/// Whether a file with this content and mode, if it has one, needs no change to
/// become `new`.
fn is_already(new: Option<&(ObjectId, EntryMode)>, id: ObjectId, mode: Option<EntryMode>) -> bool {
    new.is_some_and(|(new, recorded)| *new == id && mode.is_none_or(|mode| mode == *recorded))
}

fn directory(path: &Path) -> SnapshotResult<Original> {
    let metadata = fs::symlink_metadata(path).map_err(|source| SnapshotError::io(path, source))?;
    #[cfg(unix)]
    let mode = std::os::unix::fs::MetadataExt::mode(&metadata) & 0o7777;
    #[cfg(not(unix))]
    let mode = {
        let _ = metadata;
        0
    };
    Ok(Original::Directory {
        mode,
        access: access(path)?,
    })
}

fn access(path: &Path) -> SnapshotResult<String> {
    snapshot::access(path).map_err(|source| SnapshotError::io(path, source))
}

/// Whether something new at `path` would be for the same people as `access`.
fn new_has_access(path: &Path, access: &str) -> SnapshotResult<bool> {
    let new = snapshot::new_access(path).map_err(|source| SnapshotError::io(path, source))?;
    Ok(new.as_deref() == Some(access))
}

/// Directories that exist once `new` and `extra` are written.
fn directories_for<'a>(
    new: &'a Entries,
    extra: &'a BTreeMap<PathBuf, ObjectId>,
) -> impl Iterator<Item = &'a Path> {
    new.directories.iter().map(PathBuf::as_path).chain(
        extra
            .keys()
            .flat_map(|path| path.ancestors().skip(1))
            .filter(|path| !path.as_os_str().is_empty()),
    )
}

#[cfg(unix)]
fn permission_bits(path: &Path) -> SnapshotResult<u32> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::symlink_metadata(path).map_err(|source| SnapshotError::io(path, source))?;
    Ok(metadata.permissions().mode() & 0o777)
}

/// Whether a file at `path` has other hard links.
fn has_other_names(path: &Path) -> SnapshotResult<bool> {
    #[cfg(unix)]
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            return Ok(std::os::unix::fs::MetadataExt::nlink(&metadata) > 1)
        }
        Ok(_) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) => {}
        Err(source) => return Err(SnapshotError::io(path, source)),
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(false)
}

#[cfg(not(unix))]
fn permission_bits(_path: &Path) -> SnapshotResult<u32> {
    Ok(0)
}

fn save(path: &Path, content: &[u8]) -> SnapshotResult<()> {
    use io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut file| file.write_all(content))
        .map_err(|source| SnapshotError::io(path, source))
}

/// Creates a directory nobody else can enter until it has its final mode.
fn create_private_dir(path: &Path) -> SnapshotResult<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    #[cfg(not(unix))]
    let builder = &mut builder;
    builder
        .create(path)
        .map_err(|source| SnapshotError::io(path, source))
}

/// What [`undo_restore`] could not put back completely.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UndoneRestore {
    /// Paths that have other content by now and were left alone.
    pub kept: Vec<PathBuf>,
    /// Paths that are now only for their owner. They or a directory above them
    /// had been created again, and the recorded permission bits would let in
    /// others than before.
    pub restricted: Vec<PathBuf>,
}

/// Puts back what `originals` recorded at `root`, after a restore of `to` and
/// writing `extra` stopped anywhere.
///
/// Only paths with content that the restore wrote or removed are changed. Can be
/// repeated if it is itself interrupted. `scratch` is as for
/// [`crate::restore_snapshot_replacing`].
pub fn undo_restore(
    store: &impl ObjectStore,
    root: &Path,
    originals: &Originals,
    to: &ObjectId,
    extra: &BTreeMap<PathBuf, ObjectId>,
    saved: &Path,
    scratch: &Path,
) -> SnapshotResult<UndoneRestore> {
    let new = read_entries(store, to)?;
    let created: BTreeSet<&Path> = directories_for(&new, extra).collect();
    let written = |path: &Path, content: &[u8]| {
        let id = blob_id(content);
        new.files.get(path).is_some_and(|(new, _)| *new == id) || extra.get(path) == Some(&id)
    };
    let mut kept = BTreeSet::new();

    for (path, original) in originals {
        if matches!(original, Original::File { .. }) || path.as_os_str().is_empty() {
            continue;
        }
        let target = safe_target_path(root, path)?;
        match look(root, path)? {
            Found::Missing | Found::Blocked => {}
            Found::Directory if *original != Original::Missing || created.contains(&**path) => {}
            Found::File(content) if written(path, &content) => {
                fs::remove_file(&target).map_err(|source| SnapshotError::io(&target, source))?;
            }
            Found::File(_) | Found::Directory | Found::Other => {
                kept.insert(path.clone());
            }
        }
    }
    // Deepest first. A directory that still holds something stays.
    for path in created.iter().rev() {
        let added = originals
            .get(*path)
            .is_some_and(|original| !matches!(original, Original::Directory { .. }));
        if added && matches!(look(root, path)?, Found::Directory) {
            let _ = fs::remove_dir(root.join(path));
        }
    }

    // Only these get their mode back. A restore never changes that of a directory
    // it finds, so another mode is someone's wish or that of a new directory.
    let mut recreated = Vec::new();
    let mut restricted = Vec::new();
    // Those that let in others than before, who could read what is put there.
    let mut opened: Vec<&Path> = Vec::new();
    for (path, original) in originals {
        if let Original::Directory {
            mode,
            access: recorded,
        } = original
        {
            match look(root, path)? {
                Found::Directory => {
                    let target = root.join(path);
                    let is_root = path.as_os_str().is_empty();
                    if !is_root && permission_bits(&target)? == 0o700 && mode & 0o077 != 0 {
                        // Perhaps by an attempt to undo that stopped.
                        restricted.push(path.clone());
                    }
                    if permission_bits(&target)? & !mode & 0o077 != 0
                        || access(&target)? != *recorded
                    {
                        opened.push(path);
                    }
                }
                Found::Missing => {
                    let target = safe_target_path(root, path)?;
                    let same_access = !opened.iter().any(|above| path.starts_with(above))
                        && new_has_access(&target, recorded)?;
                    create_private_dir(&target)?;
                    if !same_access {
                        restricted.push(path.clone());
                    }
                    let mask = if same_access { 0o7777 } else { 0o700 };
                    recreated.push((path, mode & mask));
                }
                Found::File(_) | Found::Blocked | Found::Other => {
                    kept.insert(path.clone());
                }
            }
        }
    }
    for (path, original) in originals {
        let Original::File {
            mode,
            access: recorded,
            blob,
            saved: is_saved,
        } = original
        else {
            continue;
        };
        let id: ObjectId = parse_object_id(blob)?;
        let found = look(root, path)?;
        let target = safe_target_path(root, path)?;
        let restore = match &found {
            // A restore never leaves a path missing that it writes over.
            Found::Missing => !new.files.contains_key(path),
            Found::File(current) => blob_id(current) == id || written(path, current),
            Found::Directory | Found::Blocked | Found::Other => false,
        };
        if !restore {
            kept.insert(path.clone());
            continue;
        }
        let (now, in_place) = match &found {
            Found::File(current) => (Some(permission_bits(&target)?), blob_id(current) == id),
            _ => (None, false),
        };
        let linked = has_other_names(&target)?;
        // Whether the permission bits let in the same people as before.
        let same_people = !opened.iter().any(|directory| path.starts_with(directory))
            && if now.is_some() && !linked {
                access(&target)? == *recorded
            } else {
                new_has_access(&target, recorded)?
            };
        let mut bits = *mode;
        if let Some(now) = now {
            // A restore keeps who may read and write a file and decides about
            // execution. Other differences are someone's wish, or those of
            // another file with the same content.
            bits &= now | if same_people { 0o111 } else { 0o100 };
            if in_place && bits == now {
                if bits & 0o077 == 0 && mode & 0o077 != 0 {
                    // Perhaps by an attempt to undo that stopped.
                    restricted.push(path.clone());
                }
                continue;
            }
        }
        // Whoever reads the original content already may go on.
        let private = !same_people && (linked || !in_place);
        if private {
            bits &= 0o700;
        }
        let content = if *is_saved {
            let copy = saved.join(id.to_hex());
            let content = fs::read(&copy).map_err(|source| SnapshotError::io(&copy, source))?;
            if blob_id(&content) != id {
                return Err(SnapshotError::InvalidBlob(id));
            }
            content
        } else {
            read_blob(store, &id)?.content
        };
        if linked {
            // Its other names, perhaps a backup made since, keep the content.
            fs::remove_file(&target).map_err(|source| SnapshotError::io(&target, source))?;
        }
        replace_file_with_mode(&target, &content, FileMode::Exact(bits), scratch)?;
        if private {
            restricted.push(path.clone());
        }
    }
    // Last, because the mode may forbid creating what belongs inside.
    #[cfg(unix)]
    for (path, mode) in recreated.into_iter().rev() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode))
            .map_err(|source| SnapshotError::io(root.join(path), source))?;
    }
    Ok(UndoneRestore {
        kept: kept.into_iter().collect(),
        restricted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{materialize_snapshot, write_blob, InMemoryObjectStore, SnapshotOptions};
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

    /// A snapshot taken only to compare with keeps nothing for the user.
    #[test]
    fn contents_that_are_not_recorded_are_saved_even_if_they_are_stored() {
        let store = InMemoryObjectStore::new();
        let tree = TempDir::new().unwrap();
        let saved = TempDir::new().unwrap();
        put(tree.path(), &[("file", "recorded")]);
        let recorded = snapshot(&store, tree.path());
        put(tree.path(), &[("file", "new")]);
        let to = snapshot(&store, tree.path());
        put(tree.path(), &[("file", "dirty")]);
        let from = snapshot(&store, tree.path());
        let extra = BTreeMap::new();
        for (baseline, copies) in [(&recorded, 1), (&from, 0)] {
            let _ = fs::remove_dir_all(saved.path());
            fs::create_dir(saved.path()).unwrap();
            let from = (&from, baseline);
            record_originals(&store, tree.path(), from, &to, &extra, saved.path()).unwrap();
            assert_eq!(fs::read_dir(saved.path()).unwrap().count(), copies);
        }
    }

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
            let saved = TempDir::new().unwrap();
            let done = |step: u32| steps & (1 << step) != 0;
            let tree = TempDir::new().unwrap();
            let scratch = TempDir::new().unwrap();
            let root = tree.path();
            put(root, OLD);
            fs::create_dir(root.join("empty")).unwrap();
            // Unrecorded work in files that are replaced or removed.
            put(root, &[("changed", "dirty"), ("removed/file", "dirty")]);
            let before = listing(root);
            let originals =
                record_originals(&store, root, (&from, &from), &to, &extra, saved.path()).unwrap();
            assert_eq!(fs::read_dir(saved.path()).unwrap().count(), 1);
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

            let kept = undo_restore(
                &store,
                root,
                &originals,
                &to,
                &extra,
                saved.path(),
                scratch.path(),
            )
            .unwrap()
            .kept;
            assert_eq!(kept, Vec::<PathBuf>::new(), "{steps:b}");
            assert_eq!(listing(root), before, "{steps:b}");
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
        let extra = BTreeMap::new();
        let saved = scratch.path();
        let originals = record_originals(&store, root, (&from, &from), &to, &extra, saved).unwrap();
        assert!(!originals.contains_key(Path::new("same")));

        put(root, &[("changed", "ne"), ("untracked", "mine")]);
        put(
            root,
            &[("added/deep/file", "mine"), ("added/other", "mine")],
        );
        fs::remove_file(root.join("same")).unwrap();
        fs::remove_file(root.join("removed/file")).unwrap();
        let kept = undo_restore(&store, root, &originals, &to, &extra, saved, scratch.path())
            .unwrap()
            .kept;

        let kept: Vec<_> = kept.iter().map(|path| path.to_str().unwrap()).collect();
        // `same` was not the restore's to change, so its removal is not reported.
        assert_eq!(kept, ["added/deep/file", "changed"]);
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

    /// The same permission bits would let in others than before.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_file_in_place_of_one_with_an_access_list_is_for_its_owner_only() {
        use rustix::fs::{lsetxattr, XattrFlags};
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let (tree, saved) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = tree.path();
        put(root, &[("again", "new"), ("other", "new")]);
        let to = snapshot(&store, root);
        put(
            root,
            &[
                ("plain", "old"),
                ("team", "old"),
                ("again", "old"),
                ("other", "old"),
            ],
        );
        for path in ["plain", "team", "again", "other"] {
            fs::set_permissions(root.join(path), fs::Permissions::from_mode(0o640)).unwrap();
        }
        let from = snapshot(&store, root);
        // user::rw-, user:12345:r--, group::---, mask::r--, other::---
        let entries: [(u16, u16, u32); 5] = [
            (1, 6, u32::MAX),
            (2, 4, 12345),
            (4, 0, u32::MAX),
            (16, 4, u32::MAX),
            (32, 0, u32::MAX),
        ];
        let mut list = 2u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in entries {
            list.extend(tag.to_le_bytes());
            list.extend(permissions.to_le_bytes());
            list.extend(id.to_le_bytes());
        }
        let name = "system.posix_acl_access";
        // Not every filesystem has them.
        for path in ["team", "again", "other"] {
            if lsetxattr(root.join(path), name, &list, XattrFlags::empty()).is_err() {
                return;
            }
        }
        let extra = BTreeMap::new();
        let from = (&from, &from);
        let originals = record_originals(&store, root, from, &to, &extra, saved.path()).unwrap();
        for path in ["plain", "team", "again", "other"] {
            fs::remove_file(root.join(path)).unwrap();
        }
        // The new files have no access list, or one for somebody else.
        put(root, &[("again", "new"), ("other", "new")]);
        let named = list.windows(4).position(|id| id == 12345u32.to_le_bytes());
        list[named.unwrap()] ^= 1;
        lsetxattr(root.join("other"), name, &list, XattrFlags::empty()).unwrap();
        let (saved, scratch) = (saved.path(), saved.path());
        let undone = undo_restore(&store, root, &originals, &to, &extra, saved, scratch).unwrap();
        assert_eq!(
            undone.restricted,
            ["again", "other", "team"].map(PathBuf::from)
        );
        for path in ["again", "other"] {
            assert_eq!(fs::read(root.join(path)).unwrap(), b"old");
            assert_eq!(permission_bits(&root.join(path)).unwrap(), 0o600);
        }
        assert_eq!(permission_bits(&root.join("plain")).unwrap(), 0o640);
        assert_eq!(permission_bits(&root.join("team")).unwrap(), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_backup_stays_as_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let (tree, saved) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = tree.path();
        let set = |mode| {
            fs::set_permissions(root.join("script"), fs::Permissions::from_mode(mode)).unwrap();
        };
        put(root, &[("file", "new"), ("script", "same")]);
        let to = snapshot(&store, root);
        put(root, &[("file", "old")]);
        set(0o755);
        let from = snapshot(&store, root);
        let extra = BTreeMap::new();
        let from = (&from, &from);
        let originals = record_originals(&store, root, from, &to, &extra, saved.path()).unwrap();
        put(root, &[("file", "new")]);
        set(0o644);
        let backup = |path| saved.path().join(path);
        for path in ["file", "script"] {
            fs::hard_link(root.join(path), backup(path)).unwrap();
        }
        let (saved, scratch) = (saved.path(), saved.path());
        undo_restore(&store, root, &originals, &to, &extra, saved, scratch).unwrap();
        assert_eq!(fs::read(root.join("file")).unwrap(), b"old");
        assert_eq!(fs::read(backup("file")).unwrap(), b"new");
        assert_eq!(permission_bits(&root.join("script")).unwrap(), 0o755);
        assert_eq!(permission_bits(&backup("script")).unwrap(), 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn a_root_opened_since_does_not_expose_what_is_put_back() {
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let (tree, saved) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = tree.path();
        let to = snapshot(&store, root);
        put(root, &[("file", "old"), ("inner/file", "old")]);
        let set =
            |path, mode| fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode));
        set("file", 0o644).unwrap();
        set("inner", 0o777).unwrap();
        set("", 0o700).unwrap();
        let from = snapshot(&store, root);
        let extra = BTreeMap::new();
        let from = (&from, &from);
        let originals = record_originals(&store, root, from, &to, &extra, saved.path()).unwrap();
        fs::remove_file(root.join("file")).unwrap();
        fs::remove_dir_all(root.join("inner")).unwrap();
        set("", 0o755).unwrap();
        let (saved, scratch) = (saved.path(), saved.path());
        let undone = undo_restore(&store, root, &originals, &to, &extra, saved, scratch).unwrap();
        assert_eq!(
            undone.restricted,
            ["inner", "file", "inner/file"].map(PathBuf::from)
        );
        assert_eq!(permission_bits(&root.join("inner")).unwrap(), 0o700);
        assert_eq!(permission_bits(&root.join("file")).unwrap(), 0o600);
        assert_eq!(permission_bits(root).unwrap(), 0o755);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_would_belong_to_another_group_is_for_its_owner_only() {
        use std::os::unix::fs::{chown, PermissionsExt};
        let own = rustix::process::getegid();
        let groups = rustix::process::getgroups().unwrap();
        // Only a member may hand over a directory.
        let Some(other) = groups.into_iter().find(|group| *group != own) else {
            return;
        };
        let store = InMemoryObjectStore::new();
        let (tree, saved) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = tree.path();
        put(root, &[("tool", "same")]);
        let to = snapshot(&store, root);
        put(root, &[("team", "old")]);
        let set =
            |path, mode| fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode));
        set("team", 0o640).unwrap();
        set("tool", 0o710).unwrap();
        let from = snapshot(&store, root);
        let extra = BTreeMap::new();
        let from = (&from, &from);
        let originals = record_originals(&store, root, from, &to, &extra, saved.path()).unwrap();
        fs::remove_file(root.join("team")).unwrap();
        set("tool", 0o600).unwrap();
        chown(root.join("tool"), None, Some(other.as_raw())).unwrap();
        chown(root, None, Some(other.as_raw())).unwrap();
        fs::set_permissions(root, fs::Permissions::from_mode(0o2770)).unwrap();
        let (saved, scratch) = (saved.path(), saved.path());
        let undone = undo_restore(&store, root, &originals, &to, &extra, saved, scratch).unwrap();
        assert_eq!(undone.restricted, [PathBuf::from("team")]);
        assert_eq!(permission_bits(&root.join("team")).unwrap(), 0o600);
        assert_eq!(permission_bits(&root.join("tool")).unwrap(), 0o700);
        // As after an attempt that stopped before it could say so.
        let again = undo_restore(&store, root, &originals, &to, &extra, saved, scratch).unwrap();
        assert!(again.restricted.contains(&PathBuf::from("team")));
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_opened_since_does_not_expose_what_is_put_back() {
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let (tree, saved) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = tree.path();
        let to = snapshot(&store, root);
        put(root, &[("closed/deep/file", "old"), ("open/file", "old")]);
        let set =
            |path, mode| fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode));
        for (path, mode) in [
            ("closed", 0o700),
            ("closed/deep", 0o755),
            ("closed/deep/file", 0o644),
            ("open", 0o755),
            ("open/file", 0o644),
        ] {
            set(path, mode).unwrap();
        }
        let from = snapshot(&store, root);
        let extra = BTreeMap::new();
        let from = (&from, &from);
        let originals = record_originals(&store, root, from, &to, &extra, saved.path()).unwrap();
        for path in ["closed", "open"] {
            fs::remove_dir_all(root.join(path)).unwrap();
            fs::create_dir(root.join(path)).unwrap();
            set(path, 0o755).unwrap();
        }
        let (saved, scratch) = (saved.path(), saved.path());
        let undone = undo_restore(&store, root, &originals, &to, &extra, saved, scratch).unwrap();
        assert_eq!(
            undone.restricted,
            ["closed/deep", "closed/deep/file"].map(PathBuf::from)
        );
        let bits = |path| permission_bits(&root.join(path)).unwrap();
        assert_eq!(bits("closed/deep/file"), 0o600);
        assert_eq!(bits("open/file"), 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn permissions_changed_since_open_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let (tree, saved) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = tree.path();
        put(root, &[("private", "new")]);
        let to = snapshot(&store, root);
        put(root, &[("dir/file", "old"), ("secret", "old")]);
        put(root, &[("private", "old")]);
        let set =
            |path, mode| fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode));
        set("dir", 0o755).unwrap();
        set("secret", 0o644).unwrap();
        set("private", 0o600).unwrap();
        let from = snapshot(&store, root);
        let extra = BTreeMap::new();
        let from = (&from, &from);
        let originals = record_originals(&store, root, from, &to, &extra, saved.path()).unwrap();
        fs::remove_dir_all(root.join("dir")).unwrap();
        put(root, &[("dir/private", "new")]);
        set("dir", 0o700).unwrap();
        set("secret", 0o600).unwrap();
        put(root, &[("private", "new")]);
        set("private", 0o644).unwrap();
        let (saved, scratch) = (saved.path(), saved.path());
        undo_restore(&store, root, &originals, &to, &extra, saved, scratch).unwrap();
        assert!(root.join("dir/file").exists() && root.join("dir/private").exists());
        assert_eq!(permission_bits(&root.join("dir")).unwrap(), 0o700);
        assert_eq!(permission_bits(&root.join("secret")).unwrap(), 0o600);
        assert_eq!(fs::read(root.join("private")).unwrap(), b"old");
        assert_eq!(permission_bits(&root.join("private")).unwrap(), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn restores_exact_modes_and_does_not_follow_links() {
        use std::os::unix::fs::PermissionsExt;
        let store = InMemoryObjectStore::new();
        let (old, new) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = old.path();
        put(
            root,
            &[("run", "tool"), ("dir/file", "old"), ("private/key", "old")],
        );
        put(new.path(), &[("run", "tool"), ("dir/file", "new")]);
        let set = |path: &str, mode| {
            fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).unwrap();
        };
        let mode = |path: &str| fs::metadata(root.join(path)).unwrap().permissions().mode() & 0o777;
        set("run", 0o711);
        set("private/key", 0o400);
        set("private", 0o500);
        let (from, to) = (snapshot(&store, root), snapshot(&store, new.path()));
        let (extra, scratch) = (BTreeMap::new(), TempDir::new().unwrap());
        let saved = scratch.path();
        let originals = record_originals(&store, root, (&from, &from), &to, &extra, saved).unwrap();

        let outside = TempDir::new().unwrap();
        put(outside.path(), &[("file", "new")]);
        set("run", 0o600);
        set("private", 0o700);
        fs::remove_dir_all(root.join("private")).unwrap();
        fs::remove_dir_all(root.join("dir")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("dir")).unwrap();
        let kept = undo_restore(&store, root, &originals, &to, &extra, saved, scratch.path())
            .unwrap()
            .kept;

        assert_eq!(kept, [PathBuf::from("dir"), PathBuf::from("dir/file")]);
        assert_eq!(fs::read(outside.path().join("file")).unwrap(), b"new");
        let modes = ["run", "private", "private/key"].map(mode);
        assert_eq!(modes, [0o711, 0o500, 0o400]);
        set("private", 0o700);
    }
}
