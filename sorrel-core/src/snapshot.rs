use crate::{
    stat_cache::{ChangeFingerprint, StatCache, StatCacheEntry},
    ObjectId, ObjectIdParseError, ObjectStore, ObjectStoreError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

const PROTOCOL_VERSION: &str = "sorrel.protocol.v0";
pub(crate) const BLOB_PREFIX: &[u8] = b"sorrel.blob.v0\n";

/// Result type used by snapshot object operations.
pub type SnapshotResult<T> = Result<T, SnapshotError>;

/// Errors returned while serializing, materializing, or reading snapshot objects.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The underlying object store failed.
    #[error(transparent)]
    ObjectStore(#[from] ObjectStoreError),

    /// A filesystem operation failed.
    #[error("snapshot I/O error at {}: {source}", path.display())]
    Io {
        /// Path involved in the failing operation.
        path: PathBuf,
        /// Original I/O error.
        #[source]
        source: io::Error,
    },

    /// A stored JSON object could not be serialized or deserialized.
    #[error(transparent)]
    Json(#[from] serde_json::Error),

    /// A stored object had an unexpected protocol schema version.
    #[error("unsupported schema version {actual:?}; expected {expected:?}")]
    UnsupportedSchemaVersion {
        /// Expected protocol schema version.
        expected: &'static str,
        /// Actual protocol schema version.
        actual: String,
    },

    /// A stored object had an unexpected object kind.
    #[error("invalid object kind {actual:?}; expected {expected:?}")]
    InvalidObjectKind {
        /// Expected object kind.
        expected: &'static str,
        /// Actual object kind.
        actual: String,
    },

    /// Blob bytes did not contain the Sorrel blob envelope.
    #[error("object {0} is not a Sorrel blob")]
    InvalidBlob(ObjectId),

    /// A protocol object reference had an invalid object ID.
    #[error("invalid object id {value:?}: {source}")]
    InvalidObjectId {
        /// Textual object ID value.
        value: String,
        /// Parse error.
        #[source]
        source: ObjectIdParseError,
    },

    /// A path could not be represented safely in a snapshot.
    #[error("invalid snapshot path {}", path.display())]
    InvalidPath {
        /// Invalid path.
        path: PathBuf,
    },

    /// The working tree has visible paths that a snapshot cannot represent.
    #[error(
        "{}; rename or remove them, or list them in `.sorrelignore`",
        UnrecordablePath::describe(paths)
    )]
    Unrecordable {
        /// Every such path.
        paths: Vec<UnrecordablePath>,
    },

    /// A secret-provider file is already present in the tracked snapshot.
    #[error("protected secret file {} is already tracked; back up the workspace, rotate exposed credentials, and create a clean workspace before snapshotting", path.display())]
    TrackedSecret { path: PathBuf },

    /// Ignore rules or secret-provider configuration could not be loaded safely.
    #[error("invalid workspace configuration at {}: {message}", path.display())]
    WorkspaceConfiguration { path: PathBuf, message: String },

    /// Materialization encountered a filesystem object this first model does not support.
    #[error("unsupported filesystem object at {}", path.display())]
    UnsupportedFileType {
        /// Unsupported path.
        path: PathBuf,
    },
}

impl SnapshotError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// A working-tree path that a snapshot cannot represent.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct UnrecordablePath {
    /// Workspace-relative path.
    pub path: PathBuf,
    /// Why it cannot be recorded.
    pub reason: UnrecordableReason,
}

/// Why a working-tree path cannot be recorded.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum UnrecordableReason {
    /// The name is not valid Unicode.
    InvalidName,
    /// The path is a symbolic link.
    SymbolicLink,
    /// The path is neither a regular file nor a directory.
    SpecialFile,
}

impl UnrecordablePath {
    fn describe(paths: &[Self]) -> String {
        let list: Vec<_> = paths.iter().map(ToString::to_string).collect();
        format!("cannot record {}", list.join(", "))
    }
}

/// The path is escaped, so it stays on one line and readable in a terminal.
impl std::fmt::Display for UnrecordablePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self.reason {
            UnrecordableReason::InvalidName => "the name is not valid Unicode",
            UnrecordableReason::SymbolicLink => "symbolic link",
            UnrecordableReason::SpecialFile => "not a regular file or directory",
        };
        write!(f, "{:?} ({reason})", self.path)
    }
}

/// Object kinds used by this first snapshot model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjectKind {
    /// Raw file content wrapped as a Sorrel blob object.
    Blob,
    /// Directory tree object.
    Tree,
    /// Workspace snapshot object.
    Snapshot,
    /// Snapshot-to-snapshot change object.
    Change,
    /// Isolated human or agent workstream object.
    Lane,
    /// Ordered stack of changes.
    Stack,
    /// First-class path-level merge conflict object.
    Conflict,
    /// First-class merge outcome object.
    MergeResult,
}

impl ObjectKind {
    fn as_protocol_kind(self) -> &'static str {
        match self {
            Self::Blob => "Blob",
            Self::Tree => "Tree",
            Self::Snapshot => "Snapshot",
            Self::Change => "Change",
            Self::Lane => "Lane",
            Self::Stack => "Stack",
            Self::Conflict => "Conflict",
            Self::MergeResult => "MergeResult",
        }
    }
}

/// Reference to an object in the Sorrel object store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ObjectRef {
    /// Expected object kind.
    pub kind: ObjectKind,
    /// Content-addressed object identifier.
    pub id: ObjectId,
}

impl ObjectRef {
    /// Builds an object reference.
    #[must_use]
    pub const fn new(kind: ObjectKind, id: ObjectId) -> Self {
        Self { kind, id }
    }
}

/// Materialized blob content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Blob {
    /// Content-addressed ID of the stored blob object.
    pub id: ObjectId,
    /// Raw file bytes contained by this blob.
    pub content: Vec<u8>,
    /// BLAKE3 hash of the raw file bytes.
    pub content_hash: ObjectId,
}

impl Blob {
    /// Returns the raw content size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.content.len() as u64
    }
}

/// Tree entry type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryType {
    /// File entry pointing at a [`Blob`].
    File,
    /// Directory entry pointing at another [`Tree`].
    Directory,
}

impl EntryType {
    fn as_protocol_type(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }

    fn from_protocol_type(value: &str) -> SnapshotResult<Self> {
        match value {
            "file" => Ok(Self::File),
            "directory" => Ok(Self::Directory),
            other => Err(SnapshotError::InvalidObjectKind {
                expected: "file or directory",
                actual: other.to_owned(),
            }),
        }
    }
}

/// Tree entry mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryMode {
    /// Normal file mode.
    Normal,
    /// Executable file mode.
    Executable,
    /// Directory mode.
    Directory,
}

impl EntryMode {
    fn as_protocol_mode(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Executable => "executable",
            Self::Directory => "directory",
        }
    }

    fn from_protocol_mode(value: &str) -> SnapshotResult<Self> {
        match value {
            "normal" => Ok(Self::Normal),
            "executable" => Ok(Self::Executable),
            "directory" => Ok(Self::Directory),
            other => Err(SnapshotError::InvalidObjectKind {
                expected: "normal, executable, or directory",
                actual: other.to_owned(),
            }),
        }
    }
}

/// Entry in a Sorrel tree object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TreeEntry {
    /// Basename for this entry.
    pub name: String,
    /// Slash-separated path relative to the snapshot root.
    pub path: PathBuf,
    /// Entry type.
    pub entry_type: EntryType,
    /// Referenced object.
    pub object: ObjectRef,
    /// Entry mode.
    pub mode: EntryMode,
    /// File size in bytes for file entries.
    pub size: Option<u64>,
    /// BLAKE3 hash of raw file bytes for file entries.
    pub content_hash: Option<ObjectId>,
}

/// Directory tree object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tree {
    /// Content-addressed ID of the stored tree object.
    pub id: ObjectId,
    /// Deterministically sorted tree entries.
    pub entries: Vec<TreeEntry>,
}

/// Principal that created a snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Principal {
    /// Protocol principal type, for example `user`, `agent`, or `system`.
    pub principal_type: String,
    /// Principal identifier.
    pub id: String,
    /// Optional display name.
    pub display_name: Option<String>,
}

impl Principal {
    /// Builds a principal.
    #[must_use]
    pub fn new(
        principal_type: impl Into<String>,
        id: impl Into<String>,
        display_name: Option<String>,
    ) -> Self {
        Self {
            principal_type: principal_type.into(),
            id: id.into(),
            display_name,
        }
    }

    /// Builds a system principal for deterministic local materialization.
    #[must_use]
    pub fn system() -> Self {
        Self::new("system", "system", Some("Sorrel".to_owned()))
    }
}

/// Options used when creating a snapshot object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotOptions {
    /// Repository identifier.
    pub repo: String,
    /// Parent snapshots.
    pub parents: Vec<ObjectRef>,
    /// Optional snapshot message.
    pub message: Option<String>,
    /// Protocol timestamp string.
    pub created_at: String,
    /// Snapshot author.
    pub author: Principal,
}

impl SnapshotOptions {
    /// Builds deterministic default options for a repository.
    ///
    /// Callers that need a real wall-clock timestamp should set
    /// [`SnapshotOptions::created_at`] explicitly before writing the snapshot.
    #[must_use]
    pub fn new(repo: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            parents: Vec::new(),
            message: None,
            created_at: "1970-01-01T00:00:00Z".to_owned(),
            author: Principal::system(),
        }
    }
}

/// Snapshot object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    /// Content-addressed ID of the stored snapshot object.
    pub id: ObjectId,
    /// Repository identifier.
    pub repo: String,
    /// Root tree reference.
    pub root_tree: ObjectRef,
    /// Parent snapshot references.
    pub parents: Vec<ObjectRef>,
    /// Optional snapshot message.
    pub message: Option<String>,
    /// Protocol timestamp string.
    pub created_at: String,
    /// Snapshot author.
    pub author: Principal,
}

/// Stores raw bytes as a Sorrel blob object.
pub fn write_blob(store: &impl ObjectStore, content: &[u8]) -> SnapshotResult<Blob> {
    let bytes = blob_bytes(content);
    let id = store.write(&bytes)?;

    Ok(Blob {
        id,
        content: content.to_vec(),
        content_hash: ObjectId::for_bytes(content),
    })
}

/// Reads a Sorrel blob object.
pub fn read_blob(store: &impl ObjectStore, id: &ObjectId) -> SnapshotResult<Blob> {
    let bytes = store.read(id)?;
    let content = bytes
        .strip_prefix(BLOB_PREFIX)
        .ok_or(SnapshotError::InvalidBlob(*id))?
        .to_vec();

    Ok(Blob {
        id: *id,
        content_hash: ObjectId::for_bytes(&content),
        content,
    })
}

/// Stores a tree object with deterministic entry ordering.
pub fn write_tree(store: &impl ObjectStore, entries: Vec<TreeEntry>) -> SnapshotResult<Tree> {
    let mut entries = entries;
    sort_entries(&mut entries);

    let stored = StoredTree::from_entries(&entries);
    let bytes = serde_json::to_vec(&stored)?;
    let id = store.write(&bytes)?;

    Ok(Tree { id, entries })
}

/// Reads a tree object.
pub fn read_tree(store: &impl ObjectStore, id: &ObjectId) -> SnapshotResult<Tree> {
    let bytes = store.read(id)?;
    let stored: StoredTree = serde_json::from_slice(&bytes)?;
    stored.ensure_kind("Tree")?;

    Ok(Tree {
        id: *id,
        entries: stored.into_entries()?,
    })
}

/// Materializes a filesystem directory as a tree object.
pub fn write_tree_from_directory(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
) -> SnapshotResult<Tree> {
    write_tree_from_directory_with_stat_cache(store, root, None)
}

/// Materializes a filesystem directory as a tree object, optionally using a
/// [`StatCache`] to skip re-hashing unchanged files.
pub fn write_tree_from_directory_with_stat_cache(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    stat_cache: Option<&mut StatCache>,
) -> SnapshotResult<Tree> {
    write_tree_from_directory_excluding_with_stat_cache(
        store,
        root,
        std::iter::empty::<&str>(),
        stat_cache,
    )
}

/// Materializes a filesystem directory as a tree object, skipping the given
/// top-level entry names (e.g. `.sorrel`) at the working-tree root.
///
/// Exclusions apply only at the root directory; nested files/directories with
/// the same name are still included. This lets a Sorrel workspace snapshot its
/// own working tree without recursing into the on-disk object store.
pub fn write_tree_from_directory_excluding<I, S>(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    excluded_root_names: I,
) -> SnapshotResult<Tree>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    write_tree_from_directory_excluding_with_stat_cache(store, root, excluded_root_names, None)
}

/// Materializes a filesystem directory as a tree object, skipping the given
/// top-level entry names and optionally using a [`StatCache`] to skip
/// re-hashing unchanged files.
///
/// Exclusions apply only at the root directory; nested files/directories with
/// the same name are still included. See
/// [`write_tree_from_directory_excluding`].
pub fn write_tree_from_directory_excluding_with_stat_cache<I, S>(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    excluded_root_names: I,
    stat_cache: Option<&mut StatCache>,
) -> SnapshotResult<Tree>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let excluded = excluded_root_names
        .into_iter()
        .map(|name| name.as_ref().to_os_string())
        .collect::<BTreeSet<_>>();
    match stat_cache {
        Some(cache) => {
            let mut paths_seen = BTreeSet::new();
            let tree = write_tree_from_dir(
                store,
                root.as_ref(),
                Path::new(""),
                &excluded,
                Some(cache),
                Some(&mut paths_seen),
                None,
            )?;
            cache.retain(&paths_seen);
            Ok(tree)
        }
        None => write_tree_from_dir(
            store,
            root.as_ref(),
            Path::new(""),
            &excluded,
            None,
            None,
            None,
        ),
    }
}

/// Stores a snapshot object for an existing root tree.
pub fn write_snapshot(
    store: &impl ObjectStore,
    root_tree_id: ObjectId,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    let root_tree = ObjectRef::new(ObjectKind::Tree, root_tree_id);
    let stored = StoredSnapshot::from_options(&options, root_tree);
    let bytes = serde_json::to_vec(&stored)?;
    let id = store.write(&bytes)?;

    Ok(Snapshot {
        id,
        repo: options.repo,
        root_tree,
        parents: options.parents,
        message: options.message,
        created_at: options.created_at,
        author: options.author,
    })
}

/// Reads a snapshot object.
pub fn read_snapshot(store: &impl ObjectStore, id: &ObjectId) -> SnapshotResult<Snapshot> {
    let bytes = store.read(id)?;
    let stored: StoredSnapshot = serde_json::from_slice(&bytes)?;
    stored.ensure_kind("Snapshot")?;
    stored.into_snapshot(*id)
}

/// Materializes a filesystem directory as a snapshot.
pub fn materialize_snapshot(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    materialize_snapshot_with_stat_cache(store, root, None, options)
}

/// Materializes a filesystem directory as a snapshot, optionally using a
/// [`StatCache`] to skip re-hashing unchanged files.
pub fn materialize_snapshot_with_stat_cache(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    stat_cache: Option<&mut StatCache>,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    let root_tree = write_tree_from_directory_with_stat_cache(store, root, stat_cache)?;
    write_snapshot(store, root_tree.id, options)
}

/// Materializes a filesystem directory as a snapshot, skipping the given
/// top-level entry names (e.g. `.sorrel`) at the working-tree root.
///
/// This is the persistence-friendly entry point used by the CLI: it avoids
/// copying the working tree to a scratch directory just to exclude the object
/// store. Exclusions apply only at the root (see
/// [`write_tree_from_directory_excluding`]).
pub fn materialize_snapshot_excluding<I, S>(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    excluded_root_names: I,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    materialize_snapshot_excluding_with_stat_cache(store, root, excluded_root_names, None, options)
}

/// Materializes a filesystem directory as a snapshot, skipping the given
/// top-level entry names and optionally using a [`StatCache`] to skip
/// re-hashing unchanged files.
///
/// This is the persistence-friendly entry point used by the CLI: it avoids
/// copying the working tree to a scratch directory just to exclude the object
/// store. Exclusions apply only at the root (see
/// [`write_tree_from_directory_excluding`]).
pub fn materialize_snapshot_excluding_with_stat_cache<I, S>(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    excluded_root_names: I,
    stat_cache: Option<&mut StatCache>,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let root_tree = write_tree_from_directory_excluding_with_stat_cache(
        store,
        root,
        excluded_root_names,
        stat_cache,
    )?;
    write_snapshot(store, root_tree.id, options)
}

/// Reads all files in a snapshot into memory, keyed by relative path.
pub fn read_snapshot_files(
    store: &impl ObjectStore,
    snapshot_id: &ObjectId,
) -> SnapshotResult<BTreeMap<PathBuf, Vec<u8>>> {
    let snapshot = read_snapshot(store, snapshot_id)?;
    let mut files = BTreeMap::new();
    collect_tree_files(store, &snapshot.root_tree.id, &mut files)?;
    Ok(files)
}

/// Writes a snapshot to `target` that has only these files of `source`, all of
/// which `source` must have.
pub fn copy_snapshot_files(
    store: &impl ObjectStore,
    source: &ObjectId,
    paths: &BTreeSet<PathBuf>,
    target: &impl ObjectStore,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    fn copy(
        store: &impl ObjectStore,
        tree: &ObjectId,
        target: &impl ObjectStore,
        missing: &mut BTreeSet<PathBuf>,
    ) -> SnapshotResult<Tree> {
        let mut entries = Vec::new();
        for mut entry in read_tree(store, tree)?.entries {
            match entry.entry_type {
                EntryType::Directory
                    if missing.iter().any(|path| path.starts_with(&entry.path)) =>
                {
                    let copied = copy(store, &entry.object.id, target, missing)?;
                    if copied.entries.is_empty() {
                        continue;
                    }
                    entry.object.id = copied.id;
                }
                EntryType::File if missing.remove(&entry.path) => {
                    write_blob(target, &read_blob(store, &entry.object.id)?.content)?;
                }
                _ => continue,
            }
            entries.push(entry);
        }
        write_tree(target, entries)
    }
    let mut missing = paths.clone();
    let root = read_snapshot(store, source)?.root_tree.id;
    let tree = copy(store, &root, target, &mut missing)?;
    if let Some(path) = missing.pop_first() {
        return Err(SnapshotError::InvalidPath { path });
    }
    write_snapshot(target, tree.id, options)
}

/// Writes a snapshot that differs from `source` only in the contents of these
/// files, which `source` must have. They keep their modes.
pub fn replace_snapshot_files(
    store: &impl ObjectStore,
    source: &ObjectId,
    files: &BTreeMap<PathBuf, Vec<u8>>,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    fn rewrite(
        store: &impl ObjectStore,
        tree: &ObjectId,
        files: &BTreeMap<PathBuf, Vec<u8>>,
        replaced: &mut usize,
    ) -> SnapshotResult<Tree> {
        let mut entries = read_tree(store, tree)?.entries;
        for entry in &mut entries {
            match entry.entry_type {
                EntryType::Directory if files.keys().any(|path| path.starts_with(&entry.path)) => {
                    entry.object.id = rewrite(store, &entry.object.id, files, replaced)?.id;
                }
                EntryType::File => {
                    if let Some(content) = files.get(&entry.path) {
                        let blob = write_blob(store, content)?;
                        entry.object.id = blob.id;
                        entry.size = entry.size.map(|_| content.len() as u64);
                        entry.content_hash = entry.content_hash.map(|_| blob.content_hash);
                        *replaced += 1;
                    }
                }
                EntryType::Directory => {}
            }
        }
        write_tree(store, entries)
    }
    let mut replaced = 0;
    let tree = rewrite(
        store,
        &read_snapshot(store, source)?.root_tree.id,
        files,
        &mut replaced,
    )?;
    if replaced != files.len() {
        return Err(SnapshotError::InvalidPath {
            path: files.keys().next().cloned().unwrap_or_default(),
        });
    }
    write_snapshot(store, tree.id, options)
}

/// Restores a snapshot into a target directory.
///
/// Existing files are overwritten when their paths are present in the snapshot.
/// Files that are not present in the snapshot are left untouched.
/// Top-level `.sorrel` and `.git` paths are rejected before any files are written.
/// Existing symlinks and incompatible filesystem entries are also rejected.
pub fn restore_snapshot_to_directory(
    store: &impl ObjectStore,
    snapshot_id: &ObjectId,
    target: impl AsRef<Path>,
) -> SnapshotResult<()> {
    restore_snapshot(store, snapshot_id, target.as_ref(), None)
}

/// Like [`restore_snapshot_to_directory`], but replaces each file in one step,
/// so a restore that stops early leaves no partial file. New contents are first
/// written to `scratch`, an existing directory that should be on the same
/// filesystem as `target`. Files on another one are written in place, as are all
/// files outside Linux and those whose owner, group or extended attributes, such
/// as an access list, a replacement would lose.
pub fn restore_snapshot_replacing(
    store: &impl ObjectStore,
    snapshot_id: &ObjectId,
    target: impl AsRef<Path>,
    scratch: &Path,
) -> SnapshotResult<()> {
    restore_snapshot(store, snapshot_id, target.as_ref(), Some(scratch))
}

fn restore_snapshot(
    store: &impl ObjectStore,
    snapshot_id: &ObjectId,
    target: &Path,
    scratch: Option<&Path>,
) -> SnapshotResult<()> {
    let snapshot = read_snapshot(store, snapshot_id)?;
    validate_snapshot_restore(store, snapshot_id)?;
    validate_restore_destination(store, &snapshot.root_tree.id, target)?;
    fs::create_dir_all(target).map_err(|source| SnapshotError::io(target, source))?;
    restore_tree(store, &snapshot.root_tree.id, target, scratch)
}

/// Checks every restore path and blob without changing the filesystem.
/// Call before deleting old workspace files to prepare a snapshot transition.
pub fn validate_snapshot_restore(
    store: &impl ObjectStore,
    snapshot_id: &ObjectId,
) -> SnapshotResult<BTreeSet<PathBuf>> {
    let snapshot = read_snapshot(store, snapshot_id)?;
    if snapshot.root_tree.kind != ObjectKind::Tree
        || snapshot
            .parents
            .iter()
            .any(|parent| parent.kind != ObjectKind::Snapshot)
    {
        return Err(SnapshotError::InvalidPath {
            path: PathBuf::new(),
        });
    }
    let mut paths = BTreeSet::new();
    validate_restore_tree(
        store,
        &snapshot.root_tree.id,
        Path::new(""),
        Path::new(""),
        &mut paths,
    )?;
    Ok(paths)
}

fn write_file_blob(
    store: &impl ObjectStore,
    cache: &mut StatCache,
    protocol_path: &str,
    child_path: &Path,
    metadata: &fs::Metadata,
) -> SnapshotResult<Blob> {
    let fingerprint = ChangeFingerprint::from_metadata(metadata);
    let content = fs::read(child_path).map_err(|source| SnapshotError::io(child_path, source))?;
    let blob = write_blob(store, &content)?;
    let after = fs::metadata(child_path).map_err(|source| SnapshotError::io(child_path, source))?;
    let (mtime_secs, mtime_nanos) = file_mtime(metadata, child_path)?;
    // A writer or replacement during the read must not seed a reusable entry.
    let verified = fingerprint.filter(|fingerprint| {
        Some(fingerprint) == ChangeFingerprint::from_metadata(&after).as_ref()
            && metadata.len() == after.len()
            && file_mtime(&after, child_path).ok() == Some((mtime_secs, mtime_nanos))
            && content.len() as u64 == metadata.len()
    });
    cache.insert_verified(
        protocol_path.to_owned(),
        StatCacheEntry {
            size: metadata.len(),
            mtime_secs,
            mtime_nanos,
            object_id: blob.id,
        },
        verified,
    );
    Ok(blob)
}

fn file_mtime(metadata: &fs::Metadata, path: &Path) -> SnapshotResult<(u64, u32)> {
    let modified = metadata
        .modified()
        .map_err(|source| SnapshotError::io(path, source))?;
    let duration = modified.duration_since(UNIX_EPOCH).map_err(|_| {
        SnapshotError::io(
            path,
            io::Error::new(io::ErrorKind::InvalidData, "mtime before UNIX epoch"),
        )
    })?;
    Ok((duration.as_secs(), duration.subsec_nanos()))
}

/// The id [`write_blob`] would give this content.
pub(crate) fn blob_id(content: &[u8]) -> ObjectId {
    ObjectId::for_bytes(&blob_bytes(content))
}

fn blob_bytes(content: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(BLOB_PREFIX.len() + content.len());
    bytes.extend_from_slice(BLOB_PREFIX);
    bytes.extend_from_slice(content);
    bytes
}

pub(crate) fn write_tree_from_dir(
    store: &impl ObjectStore,
    root: &Path,
    relative_dir: &Path,
    excluded_root_names: &BTreeSet<std::ffi::OsString>,
    mut stat_cache: Option<&mut StatCache>,
    mut paths_seen: Option<&mut BTreeSet<String>>,
    mut selection: Option<&mut crate::workspace::WorkspaceSelection>,
) -> SnapshotResult<Tree> {
    let directory = root.join(relative_dir);
    let is_root = relative_dir.as_os_str().is_empty();
    let mut children = fs::read_dir(&directory)
        .map_err(|source| SnapshotError::io(&directory, source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| SnapshotError::io(&directory, source))?;

    children.sort_by_key(|entry| entry.file_name());

    let mut entries = Vec::with_capacity(children.len());
    for child in children {
        let child_path = child.path();
        // Skip excluded names only at the working-tree root.
        if is_root && excluded_root_names.contains(&child.file_name()) {
            continue;
        }
        let relative_path = relative_dir.join(child.file_name());
        let file_type = child
            .file_type()
            .map_err(|source| SnapshotError::io(&child_path, source))?;

        if let Some(selection) = selection.as_deref_mut() {
            if !selection.allows(&relative_path, file_type.is_dir())? {
                continue;
            }
            let reason = if child.file_name().to_str().is_none() {
                Some(UnrecordableReason::InvalidName)
            } else if file_type.is_symlink() {
                Some(UnrecordableReason::SymbolicLink)
            } else if !file_type.is_dir() && !file_type.is_file() {
                Some(UnrecordableReason::SpecialFile)
            } else {
                None
            };
            if let Some(reason) = reason {
                selection.unrecordable.push(UnrecordablePath {
                    path: relative_path,
                    reason,
                });
                continue;
            }
        }
        let name = file_name_to_string(&child.file_name(), &child_path)?;
        validate_relative_path(&relative_path)?;

        if file_type.is_dir() {
            let child_tree = write_tree_from_dir(
                store,
                root,
                &relative_path,
                excluded_root_names,
                stat_cache.as_deref_mut(),
                paths_seen.as_deref_mut(),
                selection.as_deref_mut(),
            )?;
            entries.push(TreeEntry {
                name,
                path: relative_path,
                entry_type: EntryType::Directory,
                object: ObjectRef::new(ObjectKind::Tree, child_tree.id),
                mode: EntryMode::Directory,
                size: None,
                content_hash: None,
            });
        } else if file_type.is_file() {
            let protocol_path = path_to_protocol_string(&relative_path);
            if let Some(seen) = paths_seen.as_deref_mut() {
                seen.insert(protocol_path.clone());
            }

            let metadata = fs::metadata(&child_path)
                .map_err(|source| SnapshotError::io(&child_path, source))?;
            let (mtime_secs, mtime_nanos) = file_mtime(&metadata, &child_path)?;
            let file_size = metadata.len();

            let blob = if let Some(cache) = stat_cache.as_deref_mut() {
                if let Some(entry) = cache.get(&protocol_path) {
                    if entry.size == file_size
                        && entry.mtime_secs == mtime_secs
                        && entry.mtime_nanos == mtime_nanos
                        && cache.matches_fingerprint(&protocol_path, &metadata)
                        && store.has(&entry.object_id)?
                    {
                        read_blob(store, &entry.object_id)?
                    } else {
                        write_file_blob(store, cache, &protocol_path, &child_path, &metadata)?
                    }
                } else {
                    write_file_blob(store, cache, &protocol_path, &child_path, &metadata)?
                }
            } else {
                let content = fs::read(&child_path)
                    .map_err(|source| SnapshotError::io(&child_path, source))?;
                write_blob(store, &content)?
            };

            let recorded = selection
                .as_deref()
                .and_then(|selection| selection.recorded_mode(&relative_path));
            let mode = file_mode(&child_path)?
                .or(recorded)
                .unwrap_or(EntryMode::Normal);
            entries.push(TreeEntry {
                name,
                path: relative_path,
                entry_type: EntryType::File,
                object: ObjectRef::new(ObjectKind::Blob, blob.id),
                mode,
                size: Some(blob.size()),
                content_hash: Some(blob.content_hash),
            });
        } else {
            return Err(SnapshotError::UnsupportedFileType { path: child_path });
        }
    }

    write_tree(store, entries)
}

fn collect_tree_files(
    store: &impl ObjectStore,
    tree_id: &ObjectId,
    files: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> SnapshotResult<()> {
    let tree = read_tree(store, tree_id)?;
    for entry in tree.entries {
        match entry.entry_type {
            EntryType::File => {
                let blob = read_blob(store, &entry.object.id)?;
                files.insert(entry.path, blob.content);
            }
            EntryType::Directory => collect_tree_files(store, &entry.object.id, files)?,
        }
    }

    Ok(())
}

fn validate_restore_tree(
    store: &impl ObjectStore,
    tree_id: &ObjectId,
    target: &Path,
    parent: &Path,
    seen: &mut BTreeSet<PathBuf>,
) -> SnapshotResult<()> {
    for entry in read_tree(store, tree_id)?.entries {
        safe_target_path(target, &entry.path)?;
        if entry.path.parent() != Some(parent)
            || entry.path.file_name().and_then(OsStr::to_str) != Some(entry.name.as_str())
            || !seen.insert(entry.path.clone())
        {
            return Err(SnapshotError::InvalidPath { path: entry.path });
        }
        match entry.entry_type {
            EntryType::Directory
                if entry.mode == EntryMode::Directory && entry.object.kind == ObjectKind::Tree =>
            {
                validate_restore_tree(store, &entry.object.id, target, &entry.path, seen)?;
            }
            EntryType::File
                if entry.mode != EntryMode::Directory && entry.object.kind == ObjectKind::Blob =>
            {
                read_blob(store, &entry.object.id)?;
            }
            _ => return Err(SnapshotError::InvalidPath { path: entry.path }),
        }
    }
    Ok(())
}

fn validate_restore_destination(
    store: &impl ObjectStore,
    tree_id: &ObjectId,
    target: &Path,
) -> SnapshotResult<()> {
    for entry in read_tree(store, tree_id)?.entries {
        let output = safe_target_path(target, &entry.path)?;
        for path in output.ancestors() {
            match fs::symlink_metadata(path) {
                Ok(metadata) => {
                    let file = path == output && entry.entry_type == EntryType::File;
                    #[cfg(unix)]
                    if file {
                        use std::os::unix::fs::MetadataExt;
                        if metadata.nlink() > 1 {
                            return Err(SnapshotError::UnsupportedFileType {
                                path: path.to_owned(),
                            });
                        }
                    }
                    if metadata.file_type().is_symlink()
                        || (file && !metadata.is_file())
                        || (!file && !metadata.is_dir())
                    {
                        return Err(SnapshotError::UnsupportedFileType {
                            path: path.to_owned(),
                        });
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(SnapshotError::io(path, error)),
            }
            if path == target {
                break;
            }
        }
        if entry.entry_type == EntryType::Directory {
            validate_restore_destination(store, &entry.object.id, target)?;
        }
    }
    Ok(())
}

fn restore_tree(
    store: &impl ObjectStore,
    tree_id: &ObjectId,
    target: &Path,
    scratch: Option<&Path>,
) -> SnapshotResult<()> {
    let tree = read_tree(store, tree_id)?;
    for entry in tree.entries {
        let output_path = safe_target_path(target, &entry.path)?;
        match entry.entry_type {
            EntryType::File => {
                if let Some(parent) = output_path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|source| SnapshotError::io(parent, source))?;
                }

                let blob = read_blob(store, &entry.object.id)?;
                match scratch {
                    Some(scratch) => {
                        replace_file(&output_path, &blob.content, Some(entry.mode), scratch)?;
                    }
                    None => write_restored_file(
                        &output_path,
                        &blob.content,
                        FileMode::Recorded(entry.mode),
                    )?,
                }
            }
            EntryType::Directory => {
                fs::create_dir_all(&output_path)
                    .map_err(|source| SnapshotError::io(&output_path, source))?;
                restore_tree(store, &entry.object.id, target, scratch)?;
            }
        }
    }

    Ok(())
}

fn sort_entries(entries: &mut [TreeEntry]) {
    entries.sort_by(|left, right| {
        path_to_protocol_string(&left.path).cmp(&path_to_protocol_string(&right.path))
    });
}

fn file_name_to_string(name: &OsStr, path: &Path) -> SnapshotResult<String> {
    let name = name
        .to_str()
        .ok_or_else(|| SnapshotError::InvalidPath {
            path: path.to_path_buf(),
        })?
        .to_owned();

    if name.is_empty() || name == "." || name == ".." {
        return Err(SnapshotError::InvalidPath {
            path: path.to_path_buf(),
        });
    }

    Ok(name)
}

fn validate_relative_path(path: &Path) -> SnapshotResult<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }

    let valid = path.components().all(|component| {
        matches!(component, Component::Normal(name) if !name.is_empty() && name != "." && name != "..")
    });

    if valid {
        Ok(())
    } else {
        Err(SnapshotError::InvalidPath {
            path: path.to_path_buf(),
        })
    }
}

pub(crate) fn safe_target_path(target: &Path, relative_path: &Path) -> SnapshotResult<PathBuf> {
    validate_relative_path(relative_path)?;
    let reserved = relative_path.components().next().is_some_and(|component| {
        let Component::Normal(name) = component else {
            return true;
        };
        // Windows ignores trailing dots/spaces and uses case-insensitive names.
        let name = name.to_string_lossy();
        let name = name.trim_end_matches(['.', ' ']);
        name.eq_ignore_ascii_case(".sorrel") || name.eq_ignore_ascii_case(".git")
    });
    if relative_path.as_os_str().is_empty() || reserved {
        return Err(SnapshotError::InvalidPath {
            path: relative_path.to_path_buf(),
        });
    }
    Ok(target.join(relative_path))
}

fn path_to_protocol_string(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn parse_protocol_path(path: &str) -> SnapshotResult<PathBuf> {
    let path = PathBuf::from(path);
    validate_relative_path(&path)?;
    Ok(path)
}

pub(crate) fn parse_object_id(value: &str) -> SnapshotResult<ObjectId> {
    value
        .parse()
        .map_err(|source| SnapshotError::InvalidObjectId {
            value: value.to_owned(),
            source,
        })
}

#[cfg(test)]
thread_local! {
    /// Makes this thread see files as on a system without executable bits.
    pub(crate) static NO_EXECUTABLE_BITS: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Whether the file is executable, or `None` where files have no such bit, as on
/// Windows. What is recorded then has to come from an earlier snapshot.
pub(crate) fn file_mode(path: &Path) -> SnapshotResult<Option<EntryMode>> {
    #[cfg(test)]
    if NO_EXECUTABLE_BITS.get() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let metadata = fs::metadata(path).map_err(|source| SnapshotError::io(path, source))?;
        Ok(Some(if metadata.permissions().mode() & 0o111 != 0 {
            EntryMode::Executable
        } else {
            EntryMode::Normal
        }))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(None)
    }
}

/// Which permissions a written file gets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileMode {
    /// Those it has, or those a new file gets.
    Keep,
    /// Its read and write permissions, with the execution a snapshot records.
    Recorded(EntryMode),
    /// Exactly these Unix permission bits.
    Exact(u32),
}

/// Writes restored content in place and applies `mode`.
///
/// Snapshots record executability, not read/write access. Existing files keep
/// their read/write permissions (so private files stay private throughout the
/// write) and new files keep the permissions the process umask gives them.
fn write_restored_file(path: &Path, content: &[u8], mode: FileMode) -> SnapshotResult<()> {
    use std::io::Write;

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if matches!(mode, FileMode::Exact(_)) {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|source| SnapshotError::io(path, source))?;
    if matches!(mode, FileMode::Exact(_)) {
        // An existing file may be open to more people than the content is for.
        set_file_mode(&file, path, mode)?;
    }
    file.write_all(content)
        .map_err(|source| SnapshotError::io(path, source))?;
    set_file_mode(&file, path, mode)
}

/// Gives `path` this content in one step, through a temporary file in
/// `scratch`. If that file would have another owner, group or access list than
/// one written in place, it is written in place instead, which is not one step.
/// Except on Linux that is always so.
/// A file that already has the content is not written. An existing file keeps
/// its read and write permissions; `mode` decides about execution, `None` keeps
/// that too.
pub fn replace_file(
    path: &Path,
    content: &[u8],
    mode: Option<EntryMode>,
    scratch: &Path,
) -> SnapshotResult<()> {
    let mode = mode.map_or(FileMode::Keep, FileMode::Recorded);
    replace_file_with_mode(path, content, mode, scratch)
}

pub(crate) fn replace_file_with_mode(
    path: &Path,
    content: &[u8],
    mode: FileMode,
    scratch: &Path,
) -> SnapshotResult<()> {
    let existing = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Some(metadata),
        Ok(_) => {
            return Err(SnapshotError::UnsupportedFileType {
                path: path.to_owned(),
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(SnapshotError::io(path, error)),
    };
    if let Some(metadata) = &existing {
        if metadata.len() == content.len() as u64
            && fs::read(path).map_err(|source| SnapshotError::io(path, source))? == content
        {
            let keeps = match mode {
                FileMode::Keep => true,
                FileMode::Recorded(mode) => file_mode(path)?.is_none_or(|current| current == mode),
                FileMode::Exact(_) => false,
            };
            if keeps {
                return Ok(());
            }
            let file = fs::File::open(path).map_err(|source| SnapshotError::io(path, source))?;
            return set_file_mode(&file, path, mode);
        }
    }

    if !cfg!(target_os = "linux") {
        // A replacement would lose an access list, which is only compared there.
        return write_restored_file(path, content, mode);
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let (temporary, file) = loop {
        let temporary = scratch.join(format!(
            "restore-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => return Err(SnapshotError::io(&temporary, source)),
        }
    };
    let written = (|| {
        use std::io::Write;
        let mut file = file;
        // Before the content, so a private file is never readable by others.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let FileMode::Exact(bits) = mode {
                file.set_permissions(fs::Permissions::from_mode(bits))?;
            } else if let Some(metadata) = &existing {
                file.set_permissions(metadata.permissions())?;
            }
        }
        file.write_all(content)?;
        Ok(file)
    })()
    .map_err(|source| SnapshotError::io(&temporary, source))
    .and_then(|file| set_file_mode(&file, &temporary, mode));
    let replaced = written.and_then(|()| {
        if !same_access(&temporary, path, existing.as_ref())
            .map_err(|source| SnapshotError::io(path, source))?
        {
            return Ok(false);
        }
        match fs::rename(&temporary, path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => Ok(false),
            Err(source) => Err(SnapshotError::io(path, source)),
        }
    });
    if !matches!(replaced, Ok(true)) {
        let _ = fs::remove_file(&temporary);
    }
    if replaced? {
        Ok(())
    } else {
        write_restored_file(path, content, mode)
    }
}

/// Whether `temporary` moved to `path` would belong to the same owner and group
/// and have the same access list as `existing`, or as a file created there.
#[cfg(unix)]
fn same_access(temporary: &Path, path: &Path, existing: Option<&fs::Metadata>) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let new = fs::symlink_metadata(temporary)?;
    let attributes = extended_attributes(temporary)?;
    if let Some(old) = existing {
        return Ok((old.uid(), old.gid()) == (new.uid(), new.gid())
            && extended_attributes(path)? == attributes);
    }
    let has = |attributes: &BTreeMap<Vec<u8>, Vec<u8>>, name: &str| {
        attributes.contains_key(name.as_bytes())
    };
    Ok(group_from(path)? == new.gid()
        && !has(&attributes, "system.posix_acl_access")
        // Such a list also decides about the permissions instead of the umask.
        && !has(
            &extended_attributes(parent_of(temporary))?,
            "system.posix_acl_default",
        )
        && !has(
            &extended_attributes(parent_of(path))?,
            "system.posix_acl_default",
        ))
}

/// Names whom the permissions of the file or directory at `path` are for: its
/// owner, group and access lists.
#[cfg(unix)]
pub(crate) fn access(path: &Path) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path)?;
    let mut access = format!("{}:{}", metadata.uid(), metadata.gid());
    let lists: Vec<_> = extended_attributes(path)?
        .into_iter()
        .filter(|(name, _)| name.starts_with(b"system.posix_acl_"))
        .collect();
    if !lists.is_empty() {
        let id = ObjectId::for_bytes(format!("{lists:?}").as_bytes());
        access.push_str(&format!(" {}", id.to_hex()));
    }
    Ok(access)
}

/// The [`access`] of what is created at `path`, unless it gets a list there.
#[cfg(unix)]
pub(crate) fn new_access(path: &Path) -> io::Result<Option<String>> {
    if extended_attributes(parent_of(path))?.contains_key(&b"system.posix_acl_default"[..]) {
        return Ok(None);
    }
    let owner = rustix::process::geteuid().as_raw();
    Ok(Some(format!("{owner}:{}", group_from(path)?)))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn access(_: &Path) -> io::Result<String> {
    Ok(String::new())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn new_access(_: &Path) -> io::Result<Option<String>> {
    Ok(Some(String::new()))
}

/// The group of what is created at `path`.
#[cfg(unix)]
fn group_from(path: &Path) -> io::Result<u32> {
    use std::os::unix::fs::MetadataExt;
    let directory = fs::metadata(parent_of(path))?;
    // On Linux only a set-group-id directory hands on its group.
    if !cfg!(target_os = "linux") || directory.mode() & 0o2000 != 0 {
        Ok(directory.gid())
    } else {
        Ok(rustix::process::getegid().as_raw())
    }
}

#[cfg(unix)]
fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn same_access(_: &Path, _: &Path, _: Option<&fs::Metadata>) -> io::Result<bool> {
    Ok(true)
}

/// Includes POSIX access lists on Linux.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn extended_attributes(path: &Path) -> io::Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    use rustix::{fs::lgetxattr, fs::llistxattr, io::Errno};
    // The sizes the Linux kernel allows.
    let mut buffer = vec![0; 64 * 1024];
    let length = match llistxattr(path, &mut buffer) {
        Ok(length) => length,
        Err(Errno::NOTSUP) => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    let names = buffer[..length].to_vec();
    let mut found = BTreeMap::new();
    for name in names
        .split(|&byte| byte == 0)
        .filter(|name| !name.is_empty())
    {
        let length = lgetxattr(path, name, &mut buffer)?;
        found.insert(name.to_vec(), buffer[..length].to_vec());
    }
    Ok(found)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
#[allow(clippy::unnecessary_wraps)]
fn extended_attributes(_: &Path) -> io::Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    Ok(BTreeMap::new())
}

/// Sets the permissions of an open file unless it already has them.
#[cfg(unix)]
fn set_file_mode(file: &fs::File, path: &Path, mode: FileMode) -> SnapshotResult<()> {
    use std::os::unix::fs::PermissionsExt;

    let current = file
        .metadata()
        .map_err(|source| SnapshotError::io(path, source))?
        .permissions()
        .mode()
        & 0o7777;
    let read_write = current & 0o666;
    // Dropping the remaining bits also clears set-id and sticky bits.
    let wanted = match mode {
        FileMode::Keep => current & 0o777,
        FileMode::Exact(bits) => bits & 0o777,
        // Executable snapshots grant execute to each class that can read the file.
        FileMode::Recorded(EntryMode::Executable) => read_write | ((read_write & 0o444) >> 2),
        FileMode::Recorded(_) => read_write,
    };
    if wanted == current {
        return Ok(());
    }
    file.set_permissions(fs::Permissions::from_mode(wanted))
        .map_err(|source| SnapshotError::io(path, source))
}

#[cfg(not(unix))]
fn set_file_mode(_file: &fs::File, _path: &Path, _mode: FileMode) -> SnapshotResult<()> {
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct StoredObjectRef {
    kind: String,
    id: String,
}

impl From<ObjectRef> for StoredObjectRef {
    fn from(value: ObjectRef) -> Self {
        Self {
            kind: value.kind.as_protocol_kind().to_owned(),
            id: value.id.to_string(),
        }
    }
}

impl StoredObjectRef {
    fn into_ref(self) -> SnapshotResult<ObjectRef> {
        let kind = match self.kind.as_str() {
            "Blob" => ObjectKind::Blob,
            "Tree" => ObjectKind::Tree,
            "Snapshot" => ObjectKind::Snapshot,
            "Change" => ObjectKind::Change,
            "Lane" => ObjectKind::Lane,
            "Stack" => ObjectKind::Stack,
            "Conflict" => ObjectKind::Conflict,
            "MergeResult" => ObjectKind::MergeResult,
            other => {
                return Err(SnapshotError::InvalidObjectKind {
                    expected: "Blob, Tree, Snapshot, Change, Lane, Stack, Conflict, or MergeResult",
                    actual: other.to_owned(),
                });
            }
        };

        Ok(ObjectRef::new(kind, parse_object_id(&self.id)?))
    }
}

#[derive(Serialize, Deserialize)]
struct StoredHash {
    algorithm: String,
    value: String,
}

impl From<ObjectId> for StoredHash {
    fn from(value: ObjectId) -> Self {
        Self {
            algorithm: "blake3".to_owned(),
            value: value.to_string(),
        }
    }
}

impl StoredHash {
    fn into_object_id(self) -> SnapshotResult<ObjectId> {
        if self.algorithm != "blake3" {
            return Err(SnapshotError::InvalidObjectKind {
                expected: "blake3",
                actual: self.algorithm,
            });
        }

        parse_object_id(&self.value)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTree {
    schema_version: String,
    kind: String,
    entries: Vec<StoredTreeEntry>,
}

impl StoredTree {
    fn from_entries(entries: &[TreeEntry]) -> Self {
        Self {
            schema_version: PROTOCOL_VERSION.to_owned(),
            kind: "Tree".to_owned(),
            entries: entries.iter().map(StoredTreeEntry::from_entry).collect(),
        }
    }

    fn ensure_kind(&self, expected: &'static str) -> SnapshotResult<()> {
        if self.schema_version != PROTOCOL_VERSION {
            return Err(SnapshotError::UnsupportedSchemaVersion {
                expected: PROTOCOL_VERSION,
                actual: self.schema_version.clone(),
            });
        }

        if self.kind != expected {
            return Err(SnapshotError::InvalidObjectKind {
                expected,
                actual: self.kind.clone(),
            });
        }

        Ok(())
    }

    fn into_entries(self) -> SnapshotResult<Vec<TreeEntry>> {
        self.entries
            .into_iter()
            .map(StoredTreeEntry::into_entry)
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTreeEntry {
    name: String,
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
    object: StoredObjectRef,
    mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_hash: Option<StoredHash>,
}

impl StoredTreeEntry {
    fn from_entry(entry: &TreeEntry) -> Self {
        Self {
            name: entry.name.clone(),
            path: path_to_protocol_string(&entry.path),
            entry_type: entry.entry_type.as_protocol_type().to_owned(),
            object: entry.object.into(),
            mode: entry.mode.as_protocol_mode().to_owned(),
            size: entry.size,
            content_hash: entry.content_hash.map(StoredHash::from),
        }
    }

    fn into_entry(self) -> SnapshotResult<TreeEntry> {
        let path = parse_protocol_path(&self.path)?;
        Ok(TreeEntry {
            name: self.name,
            path,
            entry_type: EntryType::from_protocol_type(&self.entry_type)?,
            object: self.object.into_ref()?,
            mode: EntryMode::from_protocol_mode(&self.mode)?,
            size: self.size,
            content_hash: self
                .content_hash
                .map(StoredHash::into_object_id)
                .transpose()?,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSnapshot {
    schema_version: String,
    kind: String,
    repo: String,
    root_tree: StoredObjectRef,
    parents: Vec<StoredObjectRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    created_at: String,
    author: StoredPrincipal,
}

impl StoredSnapshot {
    fn from_options(options: &SnapshotOptions, root_tree: ObjectRef) -> Self {
        Self {
            schema_version: PROTOCOL_VERSION.to_owned(),
            kind: "Snapshot".to_owned(),
            repo: options.repo.clone(),
            root_tree: root_tree.into(),
            parents: options
                .parents
                .iter()
                .copied()
                .map(StoredObjectRef::from)
                .collect(),
            message: options.message.clone(),
            created_at: options.created_at.clone(),
            author: StoredPrincipal::from_principal(&options.author),
        }
    }

    fn ensure_kind(&self, expected: &'static str) -> SnapshotResult<()> {
        if self.schema_version != PROTOCOL_VERSION {
            return Err(SnapshotError::UnsupportedSchemaVersion {
                expected: PROTOCOL_VERSION,
                actual: self.schema_version.clone(),
            });
        }

        if self.kind != expected {
            return Err(SnapshotError::InvalidObjectKind {
                expected,
                actual: self.kind.clone(),
            });
        }

        Ok(())
    }

    fn into_snapshot(self, id: ObjectId) -> SnapshotResult<Snapshot> {
        Ok(Snapshot {
            id,
            repo: self.repo,
            root_tree: self.root_tree.into_ref()?,
            parents: self
                .parents
                .into_iter()
                .map(StoredObjectRef::into_ref)
                .collect::<SnapshotResult<Vec<_>>>()?,
            message: self.message,
            created_at: self.created_at,
            author: self.author.into_principal(),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct StoredPrincipal {
    #[serde(rename = "type")]
    principal_type: String,
    id: String,
    #[serde(rename = "displayName", skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
}

impl StoredPrincipal {
    fn from_principal(principal: &Principal) -> Self {
        Self {
            principal_type: principal.principal_type.clone(),
            id: principal.id.clone(),
            display_name: principal.display_name.clone(),
        }
    }

    fn into_principal(self) -> Principal {
        Principal {
            principal_type: self.principal_type,
            id: self.id,
            display_name: self.display_name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InMemoryObjectStore;

    #[cfg(target_os = "linux")]
    #[test]
    fn replacing_a_file_keeps_its_extended_attributes() {
        use rustix::fs::{lgetxattr, lsetxattr, XattrFlags};
        let dir = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir_in(dir.path()).unwrap();
        let path = dir.path().join("file");
        fs::write(&path, "old").unwrap();
        // Not every filesystem has them.
        if lsetxattr(&path, "user.tag", b"kept", XattrFlags::empty()).is_err() {
            return;
        }
        replace_file(&path, b"new", None, scratch.path()).unwrap();
        let mut value = [0; 8];
        let length = lgetxattr(&path, "user.tag", &mut value).unwrap();
        assert_eq!(&value[..length], b"kept");
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
    }

    #[test]
    fn stores_and_reads_blob() {
        let store = InMemoryObjectStore::new();

        let blob = write_blob(&store, b"hello snapshot").unwrap();
        let read = read_blob(&store, &blob.id).unwrap();

        assert_eq!(read, blob);
        assert_eq!(read.content, b"hello snapshot");
        assert_eq!(read.content_hash, ObjectId::for_bytes(b"hello snapshot"));
    }

    #[test]
    fn creates_tree_from_files() {
        let temp_dir = tempfile::tempdir().unwrap();
        write_file(temp_dir.path().join("README.md"), b"# Sorrel\n");
        fs::create_dir(temp_dir.path().join("src")).unwrap();
        write_file(temp_dir.path().join("src/lib.rs"), b"pub fn core() {}\n");
        let store = InMemoryObjectStore::new();

        let tree = write_tree_from_directory(&store, temp_dir.path()).unwrap();
        let root_tree = read_tree(&store, &tree.id).unwrap();

        assert_eq!(root_tree.entries.len(), 2);
        assert_eq!(root_tree.entries[0].path, PathBuf::from("README.md"));
        assert_eq!(root_tree.entries[0].entry_type, EntryType::File);
        assert_eq!(root_tree.entries[1].path, PathBuf::from("src"));
        assert_eq!(root_tree.entries[1].entry_type, EntryType::Directory);

        let src_tree = read_tree(&store, &root_tree.entries[1].object.id).unwrap();
        assert_eq!(src_tree.entries.len(), 1);
        assert_eq!(src_tree.entries[0].path, PathBuf::from("src/lib.rs"));
    }

    #[test]
    fn excludes_root_names_but_keeps_nested_same_names() {
        let temp_dir = tempfile::tempdir().unwrap();
        write_file(temp_dir.path().join("README.md"), b"# Sorrel\n");
        // Root-level `.sorrel` (the object store) must be excluded.
        fs::create_dir(temp_dir.path().join(".sorrel")).unwrap();
        write_file(
            temp_dir.path().join(".sorrel/objects"),
            b"do-not-snapshot\n",
        );
        // A nested directory that happens to share the excluded name must be kept.
        fs::create_dir_all(temp_dir.path().join("src/.sorrel")).unwrap();
        write_file(temp_dir.path().join("src/.sorrel/keep.txt"), b"keep\n");
        let store = InMemoryObjectStore::new();

        let snapshot = materialize_snapshot_excluding(
            &store,
            temp_dir.path(),
            [".sorrel"],
            SnapshotOptions::new("repo_sorrel"),
        )
        .unwrap();

        let files = read_snapshot_files(&store, &snapshot.id).unwrap();
        assert!(files.contains_key(&PathBuf::from("README.md")));
        assert!(files.contains_key(&PathBuf::from("src/.sorrel/keep.txt")));
        assert!(
            !files.keys().any(|path| path.starts_with(".sorrel")),
            "root .sorrel must not be snapshotted: {files:?}"
        );
    }

    #[test]
    fn creates_snapshot() {
        let temp_dir = tempfile::tempdir().unwrap();
        write_file(temp_dir.path().join("README.md"), b"# Sorrel\n");
        let store = InMemoryObjectStore::new();

        let snapshot =
            materialize_snapshot(&store, temp_dir.path(), SnapshotOptions::new("repo_sorrel"))
                .unwrap();
        let read = read_snapshot(&store, &snapshot.id).unwrap();

        assert_eq!(read.repo, "repo_sorrel");
        assert_eq!(read.root_tree.kind, ObjectKind::Tree);
        assert_eq!(read.root_tree, snapshot.root_tree);
    }

    #[test]
    fn reads_snapshot_back_into_memory_and_directory() {
        let temp_dir = tempfile::tempdir().unwrap();
        write_file(temp_dir.path().join("README.md"), b"# Sorrel\n");
        fs::create_dir(temp_dir.path().join("src")).unwrap();
        write_file(temp_dir.path().join("src/lib.rs"), b"pub fn core() {}\n");
        let store = InMemoryObjectStore::new();
        let snapshot =
            materialize_snapshot(&store, temp_dir.path(), SnapshotOptions::new("repo_sorrel"))
                .unwrap();

        let files = read_snapshot_files(&store, &snapshot.id).unwrap();
        assert_eq!(files[&PathBuf::from("README.md")], b"# Sorrel\n");
        assert_eq!(files[&PathBuf::from("src/lib.rs")], b"pub fn core() {}\n");

        let restore_dir = tempfile::tempdir().unwrap();
        restore_snapshot_to_directory(&store, &snapshot.id, restore_dir.path()).unwrap();
        assert_eq!(
            fs::read(restore_dir.path().join("README.md")).unwrap(),
            b"# Sorrel\n"
        );
        assert_eq!(
            fs::read(restore_dir.path().join("src/lib.rs")).unwrap(),
            b"pub fn core() {}\n"
        );
    }

    #[test]
    fn restore_rejects_metadata_paths_before_writing_any_files() {
        for path in [
            ".sorrel/HEAD",
            ".git/config",
            ".git/hooks/pre-commit",
            ".GiT/config",
            ".SORREL/HEAD",
            ".git./config",
            ".sorrel /HEAD",
            "",
        ] {
            let store = InMemoryObjectStore::new();
            let blob = write_blob(&store, b"replacement").unwrap();
            let entry = |path: &str| TreeEntry {
                name: path.to_owned(),
                path: PathBuf::from(path),
                entry_type: EntryType::File,
                object: ObjectRef::new(ObjectKind::Blob, blob.id),
                mode: EntryMode::Normal,
                size: None,
                content_hash: None,
            };
            let tree = write_tree(&store, vec![entry("0-safe.txt"), entry(path)]).unwrap();
            let snapshot =
                write_snapshot(&store, tree.id, SnapshotOptions::new("repo_test")).unwrap();
            let target = tempfile::tempdir().unwrap();
            fs::create_dir_all(target.path().join(".sorrel")).unwrap();
            fs::create_dir_all(target.path().join(".git")).unwrap();
            write_file(target.path().join(".sorrel/HEAD"), b"original-head");
            write_file(target.path().join(".git/config"), b"original-config");
            assert!(
                restore_snapshot_to_directory(&store, &snapshot.id, target.path()).is_err(),
                "{path}"
            );
            assert!(!target.path().join("0-safe.txt").exists(), "{path}");
            assert_eq!(
                fs::read(target.path().join(".sorrel/HEAD")).unwrap(),
                b"original-head"
            );
            assert_eq!(
                fs::read(target.path().join(".git/config")).unwrap(),
                b"original-config"
            );
        }
    }

    #[test]
    fn restore_keeps_nested_metadata_named_directories() {
        let source = tempfile::tempdir().unwrap();
        fs::create_dir_all(source.path().join("src/.sorrel")).unwrap();
        write_file(
            source.path().join("src/.sorrel/example"),
            b"ordinary-content",
        );
        let store = InMemoryObjectStore::new();
        let snapshot =
            materialize_snapshot(&store, source.path(), SnapshotOptions::new("repo_test")).unwrap();
        let target = tempfile::tempdir().unwrap();
        restore_snapshot_to_directory(&store, &snapshot.id, target.path()).unwrap();
        assert_eq!(
            fs::read(target.path().join("src/.sorrel/example")).unwrap(),
            b"ordinary-content"
        );
    }

    #[test]
    fn restore_checks_all_blobs_before_overwriting_files() {
        let store = InMemoryObjectStore::new();
        let valid = write_blob(&store, b"replacement").unwrap();
        let entry = |name: &str, id| TreeEntry {
            name: name.to_owned(),
            path: PathBuf::from(name),
            entry_type: EntryType::File,
            object: ObjectRef::new(ObjectKind::Blob, id),
            mode: EntryMode::Normal,
            size: None,
            content_hash: None,
        };
        let tree = write_tree(
            &store,
            vec![
                entry("a.txt", valid.id),
                entry("z.txt", ObjectId::for_bytes(b"missing")),
            ],
        )
        .unwrap();
        let snapshot = write_snapshot(&store, tree.id, SnapshotOptions::new("repo_test")).unwrap();
        let target = tempfile::tempdir().unwrap();
        write_file(target.path().join("a.txt"), b"original");
        assert!(restore_snapshot_to_directory(&store, &snapshot.id, target.path()).is_err());
        assert_eq!(fs::read(target.path().join("a.txt")).unwrap(), b"original");
    }

    #[cfg(unix)]
    #[test]
    fn restoration_preserves_read_write_permissions_and_adjusts_only_execute_bits() {
        use std::os::unix::fs::PermissionsExt;
        // (mode recorded in the snapshot, existing destination mode, expected mode)
        for (snapshot_mode, existing_mode, expected) in [
            (0o644, 0o600, 0o600),
            (0o755, 0o600, 0o700),
            (0o755, 0o640, 0o750),
            (0o644, 0o750, 0o640),
            (0o755, 0o620, 0o720),
            (0o644, 0o2750, 0o640),
            // The sticky bit survives a plain write, so this proves Sorrel clears it.
            (0o755, 0o1600, 0o700),
        ] {
            let source = tempfile::tempdir().unwrap();
            write_file(source.path().join("file"), b"new");
            fs::set_permissions(
                source.path().join("file"),
                fs::Permissions::from_mode(snapshot_mode),
            )
            .unwrap();
            let store = InMemoryObjectStore::new();
            let snapshot =
                materialize_snapshot(&store, source.path(), SnapshotOptions::new("repo_test"))
                    .unwrap();
            let target = tempfile::tempdir().unwrap();
            write_file(target.path().join("file"), b"old");
            fs::set_permissions(
                target.path().join("file"),
                fs::Permissions::from_mode(existing_mode),
            )
            .unwrap();

            restore_snapshot_to_directory(&store, &snapshot.id, target.path()).unwrap();

            assert_eq!(fs::read(target.path().join("file")).unwrap(), b"new");
            assert_eq!(
                fs::metadata(target.path().join("file"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777,
                expected,
                "snapshot {snapshot_mode:o} over existing {existing_mode:o}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn restoration_of_new_files_respects_umask() {
        use std::os::unix::fs::PermissionsExt;
        // The umask is process-wide, so each case runs this test in a child process.
        const CHILD: &str = "SORREL_RESTORE_UMASK_CHILD";
        let Some(mask) = std::env::var_os(CHILD) else {
            for mask in ["022", "077"] {
                let output = std::process::Command::new("sh")
                    .args([
                        "-c",
                        "umask \"$2\"; exec \"$1\" --exact snapshot::tests::restoration_of_new_files_respects_umask --test-threads=1",
                        "sorrel-umask-test",
                    ])
                    .arg(std::env::current_exe().unwrap())
                    .arg(mask)
                    .env(CHILD, mask)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "umask {mask}: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        };
        let source = tempfile::tempdir().unwrap();
        for (name, mode) in [("normal", 0o644), ("executable", 0o755)] {
            write_file(source.path().join(name), b"new");
            fs::set_permissions(source.path().join(name), fs::Permissions::from_mode(mode))
                .unwrap();
        }
        let store = InMemoryObjectStore::new();
        let snapshot =
            materialize_snapshot(&store, source.path(), SnapshotOptions::new("repo_test")).unwrap();
        let target = tempfile::tempdir().unwrap();

        restore_snapshot_to_directory(&store, &snapshot.id, target.path()).unwrap();

        let expected = if mask == "022" {
            [("normal", 0o644), ("executable", 0o755)]
        } else {
            [("normal", 0o600), ("executable", 0o700)]
        };
        for (name, mode) in expected {
            assert_eq!(
                fs::metadata(target.path().join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                mode,
                "{name} under umask {mask:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn restore_rejects_symlink_leaves_and_ancestors_before_writing() {
        let source = tempfile::tempdir().unwrap();
        write_file(source.path().join("a.txt"), b"replacement");
        fs::create_dir(source.path().join("data")).unwrap();
        write_file(source.path().join("data/z.txt"), b"replacement");
        let store = InMemoryObjectStore::new();
        let snapshot =
            materialize_snapshot(&store, source.path(), SnapshotOptions::new("repo_test")).unwrap();
        for leaf in [false, true] {
            let target = tempfile::tempdir().unwrap();
            let external = tempfile::tempdir().unwrap();
            write_file(external.path().join("z.txt"), b"valuable");
            if leaf {
                std::os::unix::fs::symlink(
                    external.path().join("z.txt"),
                    target.path().join("a.txt"),
                )
                .unwrap();
            } else {
                write_file(target.path().join("a.txt"), b"original");
                std::os::unix::fs::symlink(external.path(), target.path().join("data")).unwrap();
            }
            assert!(restore_snapshot_to_directory(&store, &snapshot.id, target.path()).is_err());
            assert_eq!(
                fs::read(external.path().join("z.txt")).unwrap(),
                b"valuable"
            );
            if !leaf {
                assert_eq!(fs::read(target.path().join("a.txt")).unwrap(), b"original");
            }
        }
    }

    #[test]
    fn snapshot_ids_are_deterministic_for_identical_content() {
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        fs::create_dir(first_dir.path().join("src")).unwrap();
        write_file(first_dir.path().join("src/lib.rs"), b"pub fn core() {}\n");
        write_file(first_dir.path().join("README.md"), b"# Sorrel\n");

        write_file(second_dir.path().join("README.md"), b"# Sorrel\n");
        fs::create_dir(second_dir.path().join("src")).unwrap();
        write_file(second_dir.path().join("src/lib.rs"), b"pub fn core() {}\n");

        let store = InMemoryObjectStore::new();
        let first = materialize_snapshot(
            &store,
            first_dir.path(),
            SnapshotOptions::new("repo_sorrel"),
        )
        .unwrap();
        let second = materialize_snapshot(
            &store,
            second_dir.path(),
            SnapshotOptions::new("repo_sorrel"),
        )
        .unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(first.root_tree.id, second.root_tree.id);
    }

    fn write_file(path: impl AsRef<Path>, content: &[u8]) {
        fs::write(path, content).unwrap();
    }
}
