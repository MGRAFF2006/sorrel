//! On-disk repository layout helpers for the Sorrel prototype.
//!
//! A Sorrel workspace lives in a `.sorrel/` directory next to the working
//! tree:
//!
//! ```text
//! .sorrel/
//!   objects/        content-addressed object store (FileObjectStore root)
//!   slices/         persisted slice manifests (existing feature)
//!   lanes/          lane registry (one JSON object per lane id)
//!   heads/          per-lane head snapshot pointers (one file per lane id)
//!   manifest.json   repo identity + creation metadata + default lane
//!   HEAD            current lane + head snapshot pointer (atomically written)
//!   remotes.json    configured sync remotes (name -> url + repoId)
//!   changes.index   JSON-lines snapshot → change id map (append-only)
//!   git-map.json    Git SHA → snapshot/change map (from `sorrel git import`)
//!   MERGE_STATE     in-progress conflicted merge (MergeResult id)
//!   RESTORE_STATE   working-tree change in progress (see `restore`)
//! ```
//!
//! `manifest.json` schema:
//!
//! ```json
//! {
//!   "schemaVersion": "sorrel.protocol.v0",
//!   "kind": "Workspace",
//!   "repoId": "repo_<hex>",
//!   "createdAt": "2026-06-26T12:00:00Z",
//!   "defaultLane": { "id": "lane_main", "name": "main" }
//! }
//! ```
//!
//! `HEAD` schema:
//!
//! ```json
//! { "lane": "lane_main", "snapshot": "<64-hex object id>" }
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Name of the workspace metadata directory.
pub const SORREL_DIR: &str = ".sorrel";
/// Slices subdirectory (existing slice feature).
pub const SLICES_DIR: &str = "slices";
/// Lanes subdirectory (persisted lane registry).
pub const LANES_DIR: &str = "lanes";
/// Stacks subdirectory (persisted stack registry).
pub const STACKS_DIR: &str = "stacks";
/// Per-lane head pointers subdirectory (one file per lane id).
pub const HEADS_DIR: &str = "heads";
/// Grants subdirectory (persisted grant PolicyChange documents).
pub const GRANTS_DIR: &str = "grants";
/// Secrets subdirectory (persisted SecretRef declarations).
pub const SECRETS_DIR: &str = "secrets";
/// Workspace manifest filename.
pub const MANIFEST_FILE: &str = "manifest.json";
/// HEAD pointer filename.
pub const HEAD_FILE: &str = "HEAD";
/// Remotes configuration filename.
pub const REMOTES_FILE: &str = "remotes.json";
/// Stat-cache filename (size+mtime -> blob id, to skip re-hashing unchanged files).
pub const STAT_CACHE_FILE: &str = "stat-cache.json";
/// Snapshot → change id index (JSON lines).
pub const CHANGES_INDEX_FILE: &str = "changes.index";
/// Git SHA → Sorrel snapshot id map written by `sorrel git import`.
pub const GIT_MAP_FILE: &str = "git-map.json";
/// In-progress conflicted merge state (stores MergeResult object id).
pub const MERGE_STATE_FILE: &str = "MERGE_STATE";
/// Default remote name when none is specified on push/pull.
pub const DEFAULT_REMOTE_NAME: &str = "origin";

/// Default lane identifier and display name for a freshly initialized repo.
pub const DEFAULT_LANE_ID: &str = "lane_main";
/// Default lane display name.
pub const DEFAULT_LANE_NAME: &str = "main";

/// Protocol schema version stamped into persisted objects.
pub const PROTOCOL_VERSION: &str = "sorrel.protocol.v0";

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const TRANSACTION_FILE: &str = "metadata-transaction.json";

/// Exclusive command-level guard for workspace reads and mutations.
///
/// The operating system releases this advisory lock when the process exits.
pub struct WorkspaceLock {
    _file: fs::File,
}

impl WorkspaceLock {
    /// Acquire the workspace guard and finish any interrupted metadata commit.
    pub fn acquire(root: &Path) -> io::Result<Self> {
        let (guard, shared) = Self::take(root)?;
        if shared {
            recover_shared_metadata_transaction(root)?;
            crate::workspace::validate_current_head()?;
        } else {
            recover_metadata_transaction(root)?;
        }
        Ok(guard)
    }

    /// Acquire the workspace guard for looking only. None if a metadata commit
    /// was interrupted, which this does not finish.
    pub fn acquire_to_look(root: &Path) -> io::Result<Option<Self>> {
        let (guard, shared) = Self::take(root)?;
        if metadata_transaction_pending() {
            return Ok(None);
        }
        if shared {
            crate::workspace::validate_current_head()?;
        }
        Ok(Some(guard))
    }

    /// The guard, and whether the workspace is shared.
    fn take(root: &Path) -> io::Result<(Self, bool)> {
        if root.exists() {
            validate_metadata_path(root, Path::new("write.lock"))?;
        }
        let _ = load_manifest_at(&root.join(MANIFEST_FILE))?;
        fs::create_dir_all(root)?;
        let path = root.join("write.lock");
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock
                || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!(
                        "workspace is busy ({}); retry after the current command finishes",
                        path.display()
                    ),
                )
            } else {
                error
            }
        })?;
        let guard = Self { _file: file };
        // Configuration precedes locking. Opt-in or a changed binding in that
        // interval must never leave this command using standalone publication.
        let shared = load_manifest_at(&root.join(MANIFEST_FILE))?
            .is_some_and(|v| v["schemaVersion"] == crate::workspace::SHARED_VERSION);
        if shared != crate::workspace::current().is_some() {
            return Err(invalid_record(
                "workspace format changed before lock acquisition; retry the command",
            ));
        }
        if let Some(layout) = crate::workspace::current() {
            crate::workspace::validate_link(layout)?;
            if fs::canonicalize(root)? != layout.common {
                return Err(invalid_record(
                    "configured common directory disagrees with acquired lock",
                ));
            }
        }
        sorrel_core::durability::flush_root_ancestors(root)?;
        Ok((guard, shared))
    }
}

/// A metadata rename/unlink succeeded, but its directory barrier failed.
/// The visible state may already be committed; retain pending journal data.
#[derive(Debug)]
pub struct MetadataDurabilityUncertain {
    path: PathBuf,
    source: io::Error,
}

impl std::fmt::Display for MetadataDurabilityUncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "metadata publication at {} may already have changed; durability is uncertain: {}",
            self.path.display(),
            self.source
        )
    }
}
impl std::error::Error for MetadataDurabilityUncertain {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}
fn publication_uncertain(path: &Path, source: io::Error) -> io::Error {
    io::Error::new(
        source.kind(),
        MetadataDurabilityUncertain {
            path: path.to_owned(),
            source,
        },
    )
}
fn is_publication_uncertain(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<MetadataDurabilityUncertain>())
}
fn metadata_root(path: &Path) -> &Path {
    path.ancestors()
        .skip(1)
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == SORREL_DIR))
        .unwrap_or_else(|| path.parent().unwrap_or_else(|| Path::new(".")))
}

#[cfg(test)]
fn stage_bytes(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    stage_bytes_with_flush(
        metadata_root(path),
        path,
        bytes,
        &sorrel_core::durability::flush_directory_chain,
    )
}

fn stage_bytes_with_flush(
    root: &Path,
    path: &Path,
    bytes: &[u8],
    flush: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    loop {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(".sorrel-{}-{sequence}.tmp", std::process::id()));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary);
        let mut file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        if let Err(error) = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| flush(parent, root))
        {
            drop(file);
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        return Ok(temporary);
    }
}

pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_bytes_atomic_with_flush(
        metadata_root(path),
        path,
        bytes,
        &sorrel_core::durability::flush_directory_chain,
    )
}

fn write_bytes_atomic_with_flush(
    root: &Path,
    path: &Path,
    bytes: &[u8],
    flush: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let temporary = stage_bytes_with_flush(root, path, bytes, flush)?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    flush(path.parent().unwrap_or_else(|| Path::new(".")), root)
        .map_err(|source| publication_uncertain(path, source))
}

fn metadata_transaction(root: &Path, updates: &[(PathBuf, Vec<u8>)]) -> io::Result<()> {
    metadata_transaction_with_flush(
        root,
        updates,
        &sorrel_core::durability::flush_directory_chain,
    )
}

fn metadata_transaction_with_flush(
    root: &Path,
    updates: &[(PathBuf, Vec<u8>)],
    flush: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let journal = root.join(TRANSACTION_FILE);
    if journal.try_exists()? {
        return Err(io::Error::other(
            "pending metadata transaction; acquire the workspace lock to recover it",
        ));
    }
    let mut staged = Vec::new();
    let preparation = (|| {
        for (target, bytes) in updates {
            let relative = target
                .strip_prefix(root)
                .map_err(|_| invalid_record("metadata target outside root"))?;
            validate_metadata_path(root, relative)?;
            // Refuse known invalid targets before any visible metadata changes.
            if target.exists() && !target.is_file() {
                return Err(io::Error::other(format!(
                    "metadata target is not a file: {}",
                    target.display()
                )));
            }
            let temporary = stage_bytes_with_flush(root, target, bytes, flush)?;
            staged.push((
                target.strip_prefix(root).unwrap().to_path_buf(),
                temporary.strip_prefix(root).unwrap().to_path_buf(),
                sorrel_core::ObjectId::for_bytes(bytes).to_hex(),
            ));
        }
        let mut bytes = serde_json::to_vec_pretty(&staged)?;
        bytes.push(b'\n');
        write_bytes_atomic_with_flush(root, &journal, &bytes, flush)
    })();
    if let Err(error) = preparation {
        if !is_publication_uncertain(&error) {
            for (_, temporary, _) in &staged {
                let _ = fs::remove_file(root.join(temporary));
            }
        }
        return Err(error);
    }
    recover_metadata_transaction_with_flush(root, flush)
}

fn recover_metadata_transaction(root: &Path) -> io::Result<()> {
    recover_metadata_transaction_with_flush(root, &sorrel_core::durability::flush_directory_chain)
}

fn recover_metadata_transaction_with_flush(
    root: &Path,
    flush: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let journal = root.join(TRANSACTION_FILE);
    validate_metadata_path(root, Path::new(TRANSACTION_FILE))?;
    let bytes = match fs::read(&journal) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let entries: Vec<(PathBuf, PathBuf, String)> = serde_json::from_slice(&bytes)?;
    recover_entries(root, root, &journal, entries, flush)
}

fn transaction_root<'a>(local: &'a Path, common: &'a Path, path: &Path) -> &'a Path {
    if path == Path::new(CHANGES_INDEX_FILE) || path.parent() == Some(Path::new(HEADS_DIR)) {
        common
    } else {
        local
    }
}
fn recover_entries(
    root: &Path,
    common: &Path,
    journal: &Path,
    entries: Vec<(PathBuf, PathBuf, String)>,
    flush: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut destinations = std::collections::BTreeSet::new();
    let mut temporaries = std::collections::BTreeSet::new();
    for (target, temporary, digest) in &entries {
        let operation_target = target.parent() == Some(Path::new(OPERATIONS_DIR))
            && target
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.is_ascii()
                        && name.len() == 90
                        && name[..20].bytes().all(|c| c.is_ascii_digit())
                        && name.as_bytes()[20] == b'-'
                        && valid_digest(&name[21..85])
                        && name.ends_with(".json")
                });
        let valid_target = target == Path::new(HEAD_FILE)
            || target == Path::new(CHANGES_INDEX_FILE)
            || operation_target
            || (target.parent() == Some(Path::new(HEADS_DIR))
                && target
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(valid_component));
        if !valid_target
            || !destinations.insert(target.clone())
            || !temporaries.insert(temporary.clone())
            || !valid_digest(digest)
            || temporary.parent() != target.parent()
            || !temporary.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with(".sorrel-")
                    && name.to_string_lossy().ends_with(".tmp")
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid metadata transaction path",
            ));
        }
        let destination_root = transaction_root(root, common, target);
        validate_metadata_path(destination_root, target)?;
        validate_metadata_path(destination_root, temporary)?;
    }
    // A journal rename may have succeeded before its barrier failed.
    flush(common, common).map_err(|source| publication_uncertain(journal, source))?;
    let mut snapshots = std::collections::BTreeSet::new();
    let mut changes = std::collections::BTreeSet::new();
    let mut payloads = BTreeMap::new();
    let mut journal_operation = None;
    for (target, temporary, digest) in &entries {
        let destination_root = transaction_root(root, common, target);
        let logical_target = target.clone();
        let target = destination_root.join(target);
        let temporary = destination_root.join(temporary);
        let data = fs::read(if temporary.is_file() {
            &temporary
        } else {
            &target
        })?;
        if sorrel_core::ObjectId::for_bytes(&data).to_hex() != *digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "metadata transaction is missing staged data",
            ));
        }
        if target.parent() == Some(root.join(OPERATIONS_DIR).as_path()) {
            let operation: Operation = serde_json::from_slice(&data)?;
            validate_operation(&operation)?;
            if target.file_name().and_then(|name| name.to_str())
                != Some(operation_filename(&operation, digest).as_str())
            {
                return Err(invalid_record("invalid journal operation filename"));
            }
            // Existing immutable records may only be replayed byte-for-byte.
            if temporary.is_file() && target.exists() && fs::read(&target)? != data {
                return Err(invalid_record("refusing to overwrite operation history"));
            }
            let history = load_operations_at(root)?;
            let already_published = history.last().is_some_and(|(id, _)| id == digest);
            let prior = if already_published {
                &history[..history.len() - 1]
            } else {
                &history[..]
            };
            if operation.sequence != prior.len() as u64 + 1
                || operation.previous != prior.last().map(|(id, _)| id.clone())
            {
                return Err(invalid_record(
                    "journal operation does not extend local history",
                ));
            }
            for state in [&operation.before, &operation.after] {
                snapshots.extend(state.head.iter().map(|head| head.snapshot.clone()));
                snapshots.extend(state.lane_heads.values().filter_map(Clone::clone));
            }
            if journal_operation.replace(operation).is_some() {
                return Err(invalid_record(
                    "multiple operations in one metadata transaction",
                ));
            }
        }
        if target.file_name().is_some_and(|name| name == HEAD_FILE)
            || target.parent() == Some(common.join(HEADS_DIR).as_path())
        {
            if let Ok(value) = serde_json::from_slice::<Value>(&data) {
                if let Some(snapshot) = value.get("snapshot").and_then(Value::as_str) {
                    snapshots.insert(snapshot.to_owned());
                }
            }
        }
        if target
            .file_name()
            .is_some_and(|name| name == CHANGES_INDEX_FILE)
        {
            if load_manifest_at(&common.join(MANIFEST_FILE))?
                .is_some_and(|v| v["schemaVersion"] == crate::workspace::SHARED_VERSION)
            {
                validate_changes_index(common, &data)?;
            }
            for line in String::from_utf8_lossy(&data).lines() {
                if let Ok(value) = serde_json::from_str::<Value>(line) {
                    if let Some(snapshot) = value.get("snapshot").and_then(Value::as_str) {
                        snapshots.insert(snapshot.to_owned());
                    }
                    if let Some(change) = value.get("change").and_then(Value::as_str) {
                        changes.insert(change.to_owned());
                    }
                }
            }
        }
        payloads.insert(logical_target, data);
    }
    if let Some(operation) = &journal_operation {
        validate_journal_operation_refs(root, common, operation, &payloads)?;
    }
    if !snapshots.is_empty() || !changes.is_empty() {
        let snapshots: Vec<_> = snapshots.iter().map(String::as_str).collect();
        let changes: Vec<_> = changes.iter().map(String::as_str).collect();
        flush_core_references(common, &snapshots, &changes)?;
    }
    for (target, temporary, _) in entries {
        let destination_root = transaction_root(root, common, &target);
        let target = destination_root.join(target);
        let temporary = destination_root.join(temporary);
        let data_path = if temporary.is_file() {
            &temporary
        } else {
            &target
        };
        #[cfg(unix)]
        let file = fs::File::open(data_path)?;
        #[cfg(not(unix))]
        let file = fs::OpenOptions::new().write(true).open(data_path)?;
        file.sync_all()?;
        if temporary.is_file() {
            fs::rename(&temporary, &target)?;
        }
        flush(target.parent().unwrap(), destination_root)
            .map_err(|source| publication_uncertain(&target, source))?;
    }
    fs::remove_file(journal)?;
    flush(common, common).map_err(|source| publication_uncertain(journal, source))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum TargetScope {
    Common,
    Workspace,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedEntry {
    scope: TargetScope,
    path: PathBuf,
    temporary: PathBuf,
    digest: String,
    before_digest: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedJournal {
    version: u32,
    repo_id: String,
    workspace_id: String,
    binding: crate::workspace::Binding,
    link_digest: Option<String>,
    entries: Vec<SharedEntry>,
}
pub(crate) fn validate_changes_index(common: &Path, bytes: &[u8]) -> io::Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        snapshot: String,
        change: String,
    }
    let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    let store = sorrel_core::FileObjectStore::open_existing(common).map_err(io::Error::other)?;
    for line in text.lines() {
        let entry: Entry = serde_json::from_str(line)?;
        if !valid_digest(&entry.snapshot) || !valid_digest(&entry.change) {
            return Err(invalid_record("invalid journal changes index"));
        }
        let id = sorrel_core::parse_object_id_hex(&entry.change).map_err(io::Error::other)?;
        let change = sorrel_core::read_change(&store, &id).map_err(io::Error::other)?;
        if change.resulting_snapshot.id.to_hex() != entry.snapshot {
            return Err(invalid_record(
                "changes index snapshot disagrees with change",
            ));
        }
    }
    Ok(())
}
fn target_scope(path: &Path) -> TargetScope {
    if path == Path::new(CHANGES_INDEX_FILE) || path.parent() == Some(Path::new(HEADS_DIR)) {
        TargetScope::Common
    } else {
        TargetScope::Workspace
    }
}
fn shared_metadata_transaction(updates: &[(PathBuf, Vec<u8>)]) -> io::Result<()> {
    let layout = crate::workspace::current()
        .ok_or_else(|| invalid_record("shared layout is not configured"))?;
    crate::workspace::validate_link(layout)?;
    let local = layout.binding.root.join(SORREL_DIR);
    let common = &layout.common;
    let journal_path = common.join(TRANSACTION_FILE);
    if journal_path.try_exists()? {
        return Err(invalid_record("pending shared metadata transaction"));
    }
    let mut journal = SharedJournal {
        version: 1,
        repo_id: layout.repo_id.clone(),
        workspace_id: layout.id.clone(),
        binding: layout.binding.clone(),
        link_digest: if layout.id == "default" {
            None
        } else {
            Some(sorrel_core::ObjectId::for_bytes(&fs::read(local.join(MANIFEST_FILE))?).to_hex())
        },
        entries: Vec::new(),
    };
    let preparation = (|| {
        for (target, bytes) in updates {
            let absolute = std::env::current_dir()?.join(target);
            let relative = if let Ok(path) = absolute.strip_prefix(&local) {
                path.to_owned()
            } else {
                absolute
                    .strip_prefix(common)
                    .map_err(|_| invalid_record("metadata target outside registered roots"))?
                    .to_owned()
            };
            let destination_root = transaction_root(&local, common, &relative);
            if destination_root.join(&relative) != absolute {
                return Err(invalid_record("metadata target in wrong root"));
            }
            validate_metadata_path(destination_root, &relative)?;
            let before_digest = match fs::read(&absolute) {
                Ok(bytes) => Some(sorrel_core::ObjectId::for_bytes(&bytes).to_hex()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            let temporary = stage_bytes_with_flush(
                destination_root,
                &absolute,
                bytes,
                &sorrel_core::durability::flush_directory_chain,
            )?;
            journal.entries.push(SharedEntry {
                scope: target_scope(&relative),
                path: relative,
                temporary: temporary.strip_prefix(destination_root).unwrap().to_owned(),
                digest: sorrel_core::ObjectId::for_bytes(bytes).to_hex(),
                before_digest,
            });
        }
        write_json_atomic(&journal_path, &serde_json::to_value(&journal)?)
    })();
    if let Err(error) = preparation {
        if !is_publication_uncertain(&error) {
            for entry in &journal.entries {
                let root = transaction_root(&local, common, &entry.path);
                let _ = fs::remove_file(root.join(&entry.temporary));
            }
        }
        return Err(error);
    }
    recover_shared_metadata_transaction(common)
}
fn recover_shared_metadata_transaction(common: &Path) -> io::Result<()> {
    let path = common.join(TRANSACTION_FILE);
    validate_metadata_path(common, Path::new(TRANSACTION_FILE))?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let journal: SharedJournal = serde_json::from_slice(&bytes)?;
    if journal.version != 1 || journal.entries.is_empty() {
        return Err(invalid_record(
            "invalid shared metadata journal version or entries",
        ));
    }
    let manifest = crate::workspace::shared_manifest(common)?;
    let layout = crate::workspace::registered_layout(common, &manifest, &journal.workspace_id)?;
    if journal.repo_id != layout.repo_id || journal.binding != layout.binding {
        return Err(invalid_record(
            "journal workspace identity disagrees with registration",
        ));
    }
    if !layout.binding.root.try_exists()? {
        return Err(io::Error::other(format!(
            "a command that was recording work in {} was interrupted, and the directory is gone; if you moved it, move it back and run `sorrel status` there first",
            display_path(&layout.binding.root)
        )));
    }
    crate::workspace::validate_link(&layout)?;
    let local = layout.binding.root.join(SORREL_DIR);
    let digest = if layout.id == "default" {
        None
    } else {
        Some(sorrel_core::ObjectId::for_bytes(&fs::read(local.join(MANIFEST_FILE))?).to_hex())
    };
    if journal.link_digest != digest {
        return Err(invalid_record("journal workspace link changed"));
    }
    let mut entries = Vec::new();
    let mut operation_count = 0;
    for entry in journal.entries {
        if entry.scope != target_scope(&entry.path) {
            return Err(invalid_record("journal target has wrong root scope"));
        }
        let destination_root = transaction_root(&local, common, &entry.path);
        validate_metadata_path(destination_root, &entry.path)?;
        let current_digest = match fs::read(destination_root.join(&entry.path)) {
            Ok(bytes) => Some(sorrel_core::ObjectId::for_bytes(&bytes).to_hex()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if entry
            .before_digest
            .as_ref()
            .is_some_and(|digest| !valid_digest(digest))
            || (current_digest != entry.before_digest
                && current_digest.as_deref() != Some(&entry.digest))
        {
            return Err(invalid_record(
                "current metadata disagrees with journal recovery state",
            ));
        }
        if entry.path.parent() == Some(Path::new(HEADS_DIR)) {
            let lane = entry
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| invalid_record("invalid journal lane"))?;
            let bindings: BTreeMap<String, crate::workspace::Binding> =
                serde_json::from_value(manifest["workspaces"].clone())?;
            if bindings
                .iter()
                .any(|(id, binding)| binding.lane == lane && id != &layout.id)
            {
                return Err(invalid_record("journal attempts foreign lane publication"));
            }
        }
        if entry.path.parent() == Some(Path::new(OPERATIONS_DIR)) {
            operation_count += 1;
        }
        entries.push((entry.path, entry.temporary, entry.digest));
    }
    if operation_count != 1 {
        return Err(invalid_record(
            "shared journal requires exactly one local operation",
        ));
    }
    // Validate pinned HEAD in both operation states, including already-published refs.
    for (target, temporary, digest) in &entries {
        if target.parent() == Some(Path::new(OPERATIONS_DIR)) {
            validate_metadata_path(&local, target)?;
            validate_metadata_path(&local, temporary)?;
            let staged = local.join(temporary);
            let bytes = fs::read(if staged.is_file() {
                staged
            } else {
                local.join(target)
            })?;
            if sorrel_core::ObjectId::for_bytes(&bytes).to_hex() != *digest {
                return Err(invalid_record("invalid journal operation digest"));
            }
            let operation: Operation = serde_json::from_slice(&bytes)?;
            for state in [&operation.before, &operation.after] {
                validate_bound_head(&layout, state)?;
            }
            let store =
                sorrel_core::FileObjectStore::open_existing(common).map_err(io::Error::other)?;
            let snapshot =
                sorrel_core::parse_object_id_hex(&operation.after.head.as_ref().unwrap().snapshot)
                    .map_err(io::Error::other)?;
            crate::workspace::validate_snapshot_secrets(&layout, &store, &snapshot)?;
        }
    }
    recover_entries(
        &local,
        common,
        &path,
        entries,
        &sorrel_core::durability::flush_directory_chain,
    )
}

fn validate_bound_head(layout: &crate::workspace::Layout, state: &LocalState) -> io::Result<()> {
    if state
        .head
        .as_ref()
        .is_none_or(|head| head.lane != layout.binding.lane)
    {
        return Err(invalid_record("journal HEAD violates fixed lane binding"));
    }
    let head = state.head.as_ref().unwrap();
    let snapshot = match state.lane_heads.get(&layout.binding.lane) {
        Some(snapshot) => snapshot.clone(),
        None => {
            let lane_path = Path::new(HEADS_DIR).join(&layout.binding.lane);
            validate_metadata_path(&layout.common, &lane_path)?;
            let value = parse_ref_payload(&lane_path, &fs::read(layout.common.join(&lane_path))?)?;
            value["snapshot"].as_str().map(str::to_owned)
        }
    };
    if snapshot.as_deref() != Some(&head.snapshot) {
        return Err(invalid_record(
            "journal HEAD disagrees with authoritative lane state",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LanePointer {
    snapshot: String,
}

pub(crate) fn parse_ref_payload(path: &Path, bytes: &[u8]) -> io::Result<Value> {
    if path == Path::new(HEAD_FILE) {
        let head: Head = serde_json::from_slice(bytes)?;
        if !valid_component(&head.lane) || !valid_digest(&head.snapshot) {
            return Err(invalid_record("invalid journal HEAD"));
        }
        Ok(serde_json::to_value(head)?)
    } else {
        let pointer: LanePointer = serde_json::from_slice(bytes)?;
        if !valid_digest(&pointer.snapshot) {
            return Err(invalid_record("invalid journal lane pointer"));
        }
        Ok(json!({"snapshot": pointer.snapshot}))
    }
}

fn validate_journal_operation_refs(
    root: &Path,
    common: &Path,
    operation: &Operation,
    payloads: &BTreeMap<PathBuf, Vec<u8>>,
) -> io::Result<()> {
    let mut expected = BTreeMap::new();
    expected.insert(
        PathBuf::from(HEAD_FILE),
        (
            operation
                .before
                .head
                .as_ref()
                .map(serde_json::to_value)
                .transpose()?,
            operation
                .after
                .head
                .as_ref()
                .map(serde_json::to_value)
                .transpose()?,
        ),
    );
    for (lane, before) in &operation.before.lane_heads {
        expected.insert(
            Path::new(HEADS_DIR).join(lane),
            (
                before.as_ref().map(|id| json!({"snapshot": id})),
                operation.after.lane_heads[lane]
                    .as_ref()
                    .map(|id| json!({"snapshot": id})),
            ),
        );
    }
    for path in payloads.keys() {
        if (path == Path::new(HEAD_FILE) || path.parent() == Some(Path::new(HEADS_DIR)))
            && !expected.contains_key(path)
        {
            return Err(invalid_record(
                "journal publishes a ref not recorded by its operation",
            ));
        }
    }
    for (path, (before, after)) in expected {
        let destination_root = transaction_root(root, common, &path);
        validate_metadata_path(destination_root, &path)?;
        if before != after && !payloads.contains_key(&path) {
            return Err(invalid_record("journal is missing an operation ref update"));
        }
        if let Some(bytes) = payloads.get(&path) {
            if Some(parse_ref_payload(&path, bytes)?) != after {
                return Err(invalid_record(
                    "journal ref disagrees with operation after-state",
                ));
            }
        }
        // A replay can observe either side of each already started publication,
        // but must never overwrite a ref changed independently since the crash.
        let current = match fs::read(destination_root.join(&path)) {
            Ok(bytes) => Some(parse_ref_payload(&path, &bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if current != before && current != after {
            return Err(invalid_record(
                "current ref disagrees with operation recovery state",
            ));
        }
    }
    Ok(())
}

/// Absolute-ish path to the `.sorrel` directory rooted at the current dir.
#[must_use]
pub fn sorrel_dir() -> PathBuf {
    PathBuf::from(SORREL_DIR)
}

/// Root passed to `FileObjectStore`, which creates `objects/` and `tmp/`
/// subdirectories beneath it. We use `.sorrel` itself so the store lives at
/// `.sorrel/objects` and `.sorrel/tmp`.
#[must_use]
pub fn object_store_root() -> PathBuf {
    crate::workspace::common_dir()
}

/// Path to the manifest file.
#[must_use]
pub fn manifest_path() -> PathBuf {
    sorrel_dir().join(MANIFEST_FILE)
}

/// Path to the HEAD pointer file.
#[must_use]
pub fn head_path() -> PathBuf {
    sorrel_dir().join(HEAD_FILE)
}

/// Path to the per-lane heads directory (`.sorrel/heads/`).
#[must_use]
pub fn heads_dir() -> PathBuf {
    crate::workspace::common_dir().join(HEADS_DIR)
}

/// Path to the per-lane head file for `lane_id`, which must be a lane id.
pub fn lane_head_path(lane_id: &str) -> io::Result<PathBuf> {
    Ok(heads_dir().join(require_lane_id(lane_id)?))
}

/// Path to the remotes configuration file.
#[must_use]
pub fn remotes_path() -> PathBuf {
    crate::workspace::common_dir().join(REMOTES_FILE)
}

/// Path to the workspace stat-cache file (`.sorrel/stat-cache.json`).
#[must_use]
pub fn stat_cache_path() -> PathBuf {
    sorrel_dir().join(STAT_CACHE_FILE)
}

/// Path to the snapshot → change index (`.sorrel/changes.index`).
#[must_use]
pub fn changes_index_path() -> PathBuf {
    crate::workspace::common_dir().join(CHANGES_INDEX_FILE)
}

/// Path to the Git import mapping file (`.sorrel/git-map.json`).
#[must_use]
pub fn git_map_path() -> PathBuf {
    sorrel_dir().join(GIT_MAP_FILE)
}

/// What the Git bridge reads from `.sorrel/git-map.json`. An entry of `commits`
/// counts more than one of `gitToSnapshot`.
#[derive(serde::Deserialize)]
pub struct GitMap {
    #[serde(default, rename = "gitToSnapshot")]
    pub git_to_snapshot: Value,
    #[serde(default)]
    pub commits: Value,
}

impl GitMap {
    pub fn read(path: &Path) -> io::Result<Self> {
        // Serde skips legacy `previous` archives iteratively instead of building
        // their recursive Value trees. Keep normal limits on the fields we use.
        serde_json::from_reader(io::BufReader::new(fs::File::open(path)?))
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }
}

/// Path to the in-progress merge state file (`.sorrel/MERGE_STATE`).
#[must_use]
pub fn merge_state_path() -> PathBuf {
    sorrel_dir().join(MERGE_STATE_FILE)
}

/// Returns true when a conflicted merge is in progress. Any entry at the
/// MERGE_STATE path counts, so a damaged one cannot be bypassed.
#[must_use]
pub fn merge_in_progress() -> bool {
    // An unreadable workspace fails elsewhere; until then assume the worst.
    merge_in_progress_at(Path::new(".")).unwrap_or(true)
}

/// Like [`merge_in_progress`], for the workspace rooted at `root`, if any.
pub fn merge_in_progress_at(root: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(root.join(merge_state_path())) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// On-disk record for an in-progress conflicted merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeState {
    /// MergeResult object id (64-hex).
    pub merge_result: String,
    /// Lane id being merged into the active lane.
    pub lane: String,
    /// Merge-base snapshot id.
    pub base_snapshot: String,
    /// Active-lane (ours) snapshot id when the merge started.
    pub ours_snapshot: String,
    /// Incoming (theirs) snapshot id when the merge started.
    pub theirs_snapshot: String,
    /// Tentative merged snapshot used to preserve incoming tracked paths;
    /// `None` for records written by CLIs that did not record it.
    pub working_snapshot: Option<String>,
    /// Commit message used when finalizing the merge.
    pub message: String,
}

/// Loads the full merge-state record from `.sorrel/MERGE_STATE`, if any.
pub fn load_merge_state_record() -> io::Result<Option<MergeState>> {
    let path = merge_state_path();
    if !is_file_at(&path)? {
        return Ok(None);
    }
    let bytes = fs::read(&path)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    let merge_result = value
        .get("mergeResult")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if merge_result.is_empty() {
        return Ok(None);
    }
    Ok(Some(MergeState {
        merge_result,
        lane: value
            .get("lane")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        base_snapshot: value
            .get("baseSnapshot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        ours_snapshot: value
            .get("oursSnapshot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        theirs_snapshot: value
            .get("theirsSnapshot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        working_snapshot: match value.get("workingSnapshot") {
            // Records written before the tentative snapshot was recorded.
            None | Some(Value::Null) => None,
            Some(Value::String(id)) => Some(id.clone()),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "workingSnapshot is not a snapshot id",
                ))
            }
        },
        message: value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    }))
}

/// Loads the MergeResult object id stored in `.sorrel/MERGE_STATE`, if any.
pub fn load_merge_state() -> io::Result<Option<String>> {
    Ok(load_merge_state_record()?.map(|state| state.merge_result))
}

/// Persists merge context for an in-progress conflicted merge.
pub fn write_merge_state_record(state: &MergeState) -> io::Result<()> {
    write_json_atomic(
        &merge_state_path(),
        &json!({
            "mergeResult": state.merge_result,
            "lane": state.lane,
            "baseSnapshot": state.base_snapshot,
            "oursSnapshot": state.ours_snapshot,
            "theirsSnapshot": state.theirs_snapshot,
            "workingSnapshot": state.working_snapshot,
            "message": state.message,
        }),
    )
}

/// Persists the MergeResult id for an in-progress conflicted merge.
///
/// Prefer [`write_merge_state_record`] so `--continue` has frozen parents.
pub fn write_merge_state(merge_result_id: &str) -> io::Result<()> {
    write_merge_state_record(&MergeState {
        merge_result: merge_result_id.to_owned(),
        lane: String::new(),
        base_snapshot: String::new(),
        ours_snapshot: String::new(),
        theirs_snapshot: String::new(),
        working_snapshot: None,
        message: String::new(),
    })
}

/// Removes `.sorrel/MERGE_STATE` if present.
pub fn clear_merge_state() -> io::Result<()> {
    match fs::remove_file(merge_state_path()) {
        Ok(()) => sorrel_core::durability::flush_directory_chain(&sorrel_dir(), &sorrel_dir())
            .map_err(|source| publication_uncertain(&merge_state_path(), source)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// One line of `.sorrel/changes.index`: resulting snapshot id → change id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesIndexEntry {
    /// Resulting snapshot content id (64-hex).
    pub snapshot: String,
    /// Change object content id (64-hex).
    pub change: String,
}

/// Loads `.sorrel/changes.index` as a snapshot-id → change-id map.
///
/// Missing or unreadable index files yield an empty map so `log` never fails
/// on repos created before the index existed. Corrupt lines are skipped.
#[must_use]
pub fn load_changes_index() -> BTreeMap<String, String> {
    let path = changes_index_path();
    let Ok(bytes) = fs::read(&path) else {
        return BTreeMap::new();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(snapshot) = value.get("snapshot").and_then(Value::as_str) else {
            continue;
        };
        let Some(change) = value.get("change").and_then(Value::as_str) else {
            continue;
        };
        if snapshot.len() == 64
            && change.len() == 64
            && snapshot.chars().all(|c| c.is_ascii_hexdigit())
            && change.chars().all(|c| c.is_ascii_hexdigit())
        {
            map.insert(snapshot.to_owned(), change.to_owned());
        }
    }
    map
}

/// Appends a snapshot → change mapping to `.sorrel/changes.index` atomically.
///
/// Reads the existing file (if any), appends one JSON line, and replaces the
/// file via temp + rename so concurrent readers never see a partial write.
/// The caller must hold [`WorkspaceLock`] to serialize read-modify-write.
pub fn append_changes_index(entry: &ChangesIndexEntry) -> io::Result<()> {
    flush_core_references(
        &crate::workspace::common_dir(),
        &[&entry.snapshot],
        &[&entry.change],
    )?;
    write_bytes_atomic(&changes_index_path(), &changes_index_bytes(entry)?)
}

fn changes_index_bytes(entry: &ChangesIndexEntry) -> io::Result<Vec<u8>> {
    let path = changes_index_path();
    let mut body = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    if !body.is_empty() && !body.ends_with(b"\n") {
        body.push(b'\n');
    }
    let line = json!({
        "snapshot": entry.snapshot,
        "change": entry.change,
    });
    body.extend_from_slice(line.to_string().as_bytes());
    body.push(b'\n');

    Ok(body)
}

/// Loads the workspace stat cache, or an empty cache when none exists yet.
///
/// A corrupt or schema-incompatible cache file is treated as empty rather than
/// failing the command: the stat cache is a pure optimization, so a bad cache
/// simply forces a full re-hash on this run and is rewritten on save.
#[must_use]
pub fn load_stat_cache() -> sorrel_core::StatCache {
    match fs::read(stat_cache_path()) {
        Ok(bytes) => sorrel_core::StatCache::load(&bytes).unwrap_or_default(),
        Err(_) => sorrel_core::StatCache::new(),
    }
}

/// Saves the workspace stat cache atomically (temp file + rename).
pub fn save_stat_cache(cache: &sorrel_core::StatCache) -> io::Result<()> {
    let bytes = cache
        .to_bytes()
        .map_err(|error| io::Error::other(error.to_string()))?;
    write_bytes_atomic(&stat_cache_path(), &bytes)
}

/// Returns the nearest ancestor workspace root when the current directory is
/// not a workspace itself but lies inside another one. Commands resolve
/// `.sorrel` relative to the current directory, so running there would act as
/// if no workspace existed (and `init` would nest one the outer workspace then
/// records as ordinary files).
///
/// A directory counts as a workspace only when `.sorrel/manifest.json` is a
/// file, the same test as [`is_initialized`]; an empty `.sorrel` directory or a
/// regular `.sorrel` file does not exempt it. A lookup that fails for any
/// reason other than absence (for example a permission error) is reported
/// with its path instead of being treated as "no workspace".
///
/// The current directory is checked by relative path first, the way commands
/// open it, so a workspace root stays usable even when an ancestor cannot be
/// searched or its path cannot be resolved. Only then is the absolute path
/// resolved for the ancestor walk. If the current directory cannot be
/// determined or resolved (an unsearchable ancestor, some network shares),
/// the lookup fails closed with that error: walking an unresolved path could
/// follow a symlink's lexical parents, miss the real enclosing workspace, and
/// allow a nested `init`.
pub fn enclosing_workspace_root() -> io::Result<Option<PathBuf>> {
    if has_workspace_manifest(Path::new(""))? {
        return Ok(None);
    }
    let cwd = std::env::current_dir().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cannot determine the current directory to look for an enclosing Sorrel workspace: {error}"),
        )
    })?;
    let cwd = fs::canonicalize(&cwd).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "cannot resolve the current directory {} to look for an enclosing Sorrel workspace: {error}",
                display_path(&cwd)
            ),
        )
    })?;
    workspace_above(&cwd)
}

/// Returns the nearest workspace root above `path`, which must be resolved.
pub(crate) fn workspace_above(path: &Path) -> io::Result<Option<PathBuf>> {
    for dir in path.ancestors().skip(1) {
        if has_workspace_manifest(dir)? {
            return Ok(Some(dir.to_path_buf()));
        }
    }
    Ok(None)
}

fn has_workspace_manifest(dir: &Path) -> io::Result<bool> {
    let path = dir.join(SORREL_DIR).join(MANIFEST_FILE);
    is_file_at(&path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "cannot check for a Sorrel workspace at {}: {error}",
                display_path(&path)
            ),
        )
    })
}

/// Like [`Path::is_file`], but a failed lookup is an error and no answer.
fn is_file_at(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Formats a path for messages users may paste into a shell. Windows
/// canonical paths carry the extended-length prefix (`\\?\C:\...`), which
/// PowerShell cannot `Set-Location` to; plain drive paths drop it. The result
/// is escaped like `sorrel status` paths ([`quote_path_for_terminal`]) so a
/// directory name cannot add lines or terminal controls to a message. Windows
/// separators alone do not trigger quoting there.
#[must_use]
pub fn display_path(path: &Path) -> String {
    let mut text = path.display().to_string();
    if cfg!(windows) {
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
            {
                text = rest.to_owned();
            }
        }
        if !text.chars().any(|c| c != '\\' && needs_terminal_quoting(c)) {
            return text;
        }
    }
    quote_path_for_terminal(&text)
}

/// Whether a terminal could act on `c` or reorder the text around it: control
/// characters, line separators and bidirectional formatting characters.
#[must_use]
pub fn is_unsafe_display_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

fn needs_terminal_quoting(c: char) -> bool {
    is_unsafe_display_char(c) || matches!(c, '"' | '\\')
}

/// Render a path as exactly one unambiguous terminal row. Paths with line
/// breaks, other control characters (including ESC), Unicode line separators,
/// bidirectional formatting characters, `"` or `\` are wrapped in double quotes with C-style escapes, similar to
/// Git's path quoting; other paths, including non-ASCII ones, print verbatim.
/// JSON output keeps the original path.
#[must_use]
pub fn quote_path_for_terminal(path: &str) -> String {
    if !path.chars().any(needs_terminal_quoting) {
        return path.to_string();
    }
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if needs_terminal_quoting(c) => {
                quoted.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// Returns true when a workspace manifest already exists.
#[must_use]
pub fn is_initialized() -> bool {
    manifest_path().is_file()
}

/// Persisted HEAD pointer (current lane + head snapshot id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    /// Active lane id.
    pub lane: String,
    /// Current head snapshot content id (hex), or empty for an unborn head.
    pub snapshot: String,
}

/// Generates a stable, dependency-light repository id of the form `repo_<hex>`.
///
/// Entropy is derived from the wall clock (nanoseconds) and the process id,
/// hashed via the engine's content-id primitive (BLAKE3) so the CLI needs no
/// direct hashing dependency.
#[must_use]
pub fn generate_repo_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let pid = std::process::id();
    let seed = format!("{nanos}:{pid}");
    let hex = sorrel_core::ObjectId::for_bytes(seed.as_bytes()).to_hex();
    format!("repo_{}", &hex[..16])
}

/// Returns the current time as an RFC3339 / ISO-8601 UTC string.
///
/// Dependency-light formatting of seconds since the Unix epoch into
/// `YYYY-MM-DDTHH:MM:SSZ` using a civil-time conversion (no chrono).
#[must_use]
pub fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    format_unix_seconds_utc(secs)
}

/// Converts seconds-since-epoch into an `YYYY-MM-DDTHH:MM:SSZ` UTC string.
#[must_use]
pub fn format_unix_seconds_utc(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's days-from-civil inverse: convert day count to (y, m, d).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// Writes `value` as pretty JSON to `path` atomically (temp file + rename).
pub fn write_json_atomic(path: &Path, value: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    write_bytes_atomic(path, &bytes)
}

/// Loads the workspace manifest, if present, rejecting unsupported versions.
///
/// Optional fields in the supported namespace are preserved. No migration or
/// rewrite is performed when the version is missing, malformed, or unknown.
pub fn load_manifest() -> io::Result<Option<Value>> {
    load_manifest_at(&crate::workspace::common_dir().join(MANIFEST_FILE))
}

pub(crate) fn load_manifest_at(path: &Path) -> io::Result<Option<Value>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let value: Value = serde_json::from_slice(&bytes)?;
    if value
        .get("schemaVersion")
        .and_then(Value::as_str)
        .is_none_or(|version| {
            !matches!(
                version,
                PROTOCOL_VERSION
                    | crate::workspace::SHARED_VERSION
                    | crate::workspace::LINK_VERSION
            )
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported workspace schema version; expected {PROTOCOL_VERSION}"),
        ));
    }
    Ok(Some(value))
}

/// Builds the workspace manifest value for a new repo.
#[must_use]
pub fn build_manifest(repo_id: &str, created_at: &str) -> Value {
    json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "Workspace",
        "repoId": repo_id,
        "createdAt": created_at,
        "defaultLane": {
            "id": DEFAULT_LANE_ID,
            "name": DEFAULT_LANE_NAME
        }
    })
}

/// Writes the workspace manifest atomically.
pub fn write_manifest(value: &Value) -> io::Result<()> {
    write_json_atomic(&manifest_path(), value)
}

/// Loads the HEAD pointer, if present.
pub fn load_head() -> io::Result<Option<Head>> {
    load_head_raw()
}

/// Writes the HEAD pointer atomically and mirrors the snapshot into the active
/// lane's per-lane head file under `.sorrel/heads/`.
pub fn write_head(head: &Head) -> io::Result<()> {
    write_head_action(head, "head publish")
}

/// Publish a head and its change-index entry as one recoverable metadata commit.
/// The caller must hold [`WorkspaceLock`] throughout reading and updating state.
pub fn write_head_and_change(head: &Head, entry: &ChangesIndexEntry) -> io::Result<()> {
    write_head_and_change_action(head, entry, "change publish")
}

fn flush_snapshot_closure(root: &Path, snapshot: &str) -> io::Result<()> {
    flush_core_references(root, &[snapshot], &[])
}

pub(crate) fn flush_core_references(
    root: &Path,
    snapshots: &[&str],
    changes: &[&str],
) -> io::Result<()> {
    let store = sorrel_core::FileObjectStore::open_existing(root).map_err(io::Error::other)?;
    let mut roots = snapshots
        .iter()
        .map(|id| sorrel_core::parse_object_id_hex(id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let mut change_queue = changes
        .iter()
        .map(|id| sorrel_core::parse_object_id_hex(id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let mut ids = std::collections::BTreeSet::new();
    while let Some(id) = change_queue.pop() {
        if !ids.insert(id) {
            continue;
        }
        let change = sorrel_core::read_change(&store, &id).map_err(io::Error::other)?;
        roots.extend([change.base_snapshot.id, change.resulting_snapshot.id]);
        change_queue.extend(change.parent_changes.iter().map(|parent| parent.id));
    }
    ids.extend(sorrel_core::collect_closure(&store, &roots).map_err(io::Error::other)?);
    for id in ids {
        store.flush_existing(&id).map_err(io::Error::other)?;
    }
    Ok(())
}

/// Publish a local HEAD transition with its actual command attribution.
pub fn write_head_action(head: &Head, action: &str) -> io::Result<()> {
    publish_prepared(prepare_head_transition(head, None, action, None)?)
}

/// Publish a recorded change and HEAD with command attribution.
pub fn write_head_and_change_action(
    head: &Head,
    entry: &ChangesIndexEntry,
    action: &str,
) -> io::Result<()> {
    publish_prepared(prepare_head_transition(head, Some(entry), action, None)?)
}

/// State of the active pointer and the lane pointers touched by an operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalState {
    pub head: Option<Head>,
    pub lane_heads: BTreeMap<String, Option<String>>,
}

/// Immutable local ref publication. Its id is the digest of the stored bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Operation {
    pub version: u32,
    pub sequence: u64,
    pub previous: Option<String>,
    pub created_at: String,
    pub action: String,
    pub related_operation: Option<String>,
    pub before: LocalState,
    pub after: LocalState,
}

pub const OPERATIONS_DIR: &str = "operations";
pub const CHECKPOINTS_DIR: &str = "checkpoints";

fn invalid_record(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn valid_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.')
}

pub(crate) fn valid_digest(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

// Check every existing component before staging or replaying a journal. Metadata
// registries must never redirect publication through symlinks outside .sorrel.
pub(crate) fn validate_metadata_path(root: &Path, relative: &Path) -> io::Result<()> {
    if relative
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(invalid_record("invalid metadata path"));
    }
    if fs::symlink_metadata(root)?.file_type().is_symlink() {
        return Err(invalid_record("metadata root is a symlink"));
    }
    let mut path = root.to_owned();
    for component in relative.components() {
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(invalid_record("metadata path contains a symlink"));
            }
            Ok(metadata) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if metadata.is_file() && metadata.nlink() > 1 {
                        return Err(invalid_record("metadata file has hard links"));
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn validate_state(state: &LocalState) -> io::Result<()> {
    if let Some(head) = &state.head {
        if !valid_component(&head.lane) || !valid_digest(&head.snapshot) {
            return Err(invalid_record("invalid operation HEAD"));
        }
    }
    for (lane, snapshot) in &state.lane_heads {
        if !valid_component(lane) || snapshot.as_ref().is_some_and(|id| !valid_digest(id)) {
            return Err(invalid_record("invalid operation lane pointer"));
        }
    }
    Ok(())
}

fn validate_operation(operation: &Operation) -> io::Result<()> {
    if operation.version != 1
        || operation.sequence == 0
        || operation.created_at.len() != 20
        || operation
            .previous
            .as_ref()
            .is_some_and(|id| !valid_digest(id))
        || operation
            .related_operation
            .as_ref()
            .is_some_and(|id| !valid_digest(id))
        || !matches!(
            operation.action.as_str(),
            "init"
                | "change create"
                | "lane create"
                | "lane switch"
                | "merge"
                | "merge continue"
                | "git import"
                | "git sync"
                | "pull"
                | "checkpoint restore"
                | "undo"
                | "head publish"
                | "change publish"
                | "lane head publish"
                | "heads migration"
        )
        || operation
            .before
            .lane_heads
            .keys()
            .ne(operation.after.lane_heads.keys())
    {
        return Err(invalid_record("invalid operation record"));
    }
    validate_state(&operation.before)?;
    validate_state(&operation.after)
}

fn operation_filename(operation: &Operation, id: &str) -> String {
    format!("{:020}-{id}.json", operation.sequence)
}

/// Read validated operation records, oldest first. Old repositories yield none.
pub fn load_operations() -> io::Result<Vec<(String, Operation)>> {
    load_operations_at(&sorrel_dir())
}

// ponytail: scan local history under the workspace lock; add an index only if
// measured history size makes publication slow.
pub(crate) fn load_operations_at(root: &Path) -> io::Result<Vec<(String, Operation)>> {
    let dir = Path::new(OPERATIONS_DIR);
    validate_metadata_path(root, dir)?;
    let entries = match fs::read_dir(root.join(dir)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        // Unpublished staging files can remain after a pre-journal crash.
        if name.to_string_lossy().starts_with(".sorrel-")
            && name.to_string_lossy().ends_with(".tmp")
        {
            continue;
        }
        paths.push(dir.join(name));
    }
    paths.sort();
    let mut operations: Vec<(String, Operation)> = Vec::new();
    for path in paths {
        validate_metadata_path(root, &path)?;
        let bytes = fs::read(root.join(&path))?;
        let operation: Operation = serde_json::from_slice(&bytes)?;
        validate_operation(&operation)?;
        let id = sorrel_core::ObjectId::for_bytes(&bytes).to_hex();
        if path.file_name().and_then(|s| s.to_str())
            != Some(operation_filename(&operation, &id).as_str())
            || operation.sequence != operations.len() as u64 + 1
            || operation.previous != operations.last().map(|(id, _)| id.clone())
        {
            return Err(invalid_record("operation history is corrupt or incomplete"));
        }
        operations.push((id, operation));
    }
    Ok(operations)
}

fn read_state(lanes: impl Iterator<Item = String>) -> io::Result<LocalState> {
    validate_metadata_path(&sorrel_dir(), Path::new(HEAD_FILE))?;
    let head = match fs::read(head_path()) {
        Ok(bytes) => Some(serde_json::from_value(parse_ref_payload(
            Path::new(HEAD_FILE),
            &bytes,
        )?)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let mut state = LocalState {
        head,
        lane_heads: BTreeMap::new(),
    };
    for lane in lanes {
        if !valid_component(&lane) {
            return Err(invalid_record("invalid lane identifier"));
        }
        let path = Path::new(HEADS_DIR).join(&lane);
        validate_metadata_path(&crate::workspace::common_dir(), &path)?;
        let snapshot = match fs::read(crate::workspace::common_dir().join(&path)) {
            Ok(bytes) => {
                let value = parse_ref_payload(&path, &bytes)?;
                Some(
                    value
                        .get("snapshot")
                        .and_then(Value::as_str)
                        .ok_or_else(|| invalid_record("invalid lane pointer"))?
                        .to_owned(),
                )
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        state.lane_heads.insert(lane, snapshot);
    }
    validate_state(&state)?;
    Ok(state)
}

/// Prepared publication validated before touching the working tree.
pub struct PreparedTransition {
    head: Option<Head>,
    before: LocalState,
    updates: Vec<(PathBuf, Vec<u8>)>,
    previous: Option<String>,
    pub operation_id: String,
}

impl PreparedTransition {
    /// The HEAD this publishes.
    #[must_use]
    pub fn head(&self) -> Option<&Head> {
        self.head.as_ref()
    }
}

/// Differs after any command that changed files or moved HEAD. Needs no lock.
#[must_use]
pub fn state_mark() -> (Option<Vec<u8>>, Option<Vec<u8>>, usize) {
    let operations = fs::read_dir(registry_dir(OPERATIONS_DIR));
    (
        fs::read(head_path()).ok(),
        fs::metadata(merge_state_path())
            .ok()
            .filter(fs::Metadata::is_file)
            .and_then(|_| fs::read(merge_state_path()).ok()),
        operations.map_or(0, Iterator::count),
    )
}

/// Whether a metadata publication was started and has to be finished.
#[must_use]
pub fn metadata_transaction_pending() -> bool {
    crate::workspace::common_dir()
        .join(TRANSACTION_FILE)
        .try_exists()
        // The next command finds out.
        .unwrap_or(true)
}

fn prepare_transition(
    before: LocalState,
    after: LocalState,
    entry: Option<&ChangesIndexEntry>,
    action: &str,
    related_operation: Option<String>,
) -> io::Result<PreparedTransition> {
    crate::workspace::validate_current_head()?;
    if let Some(layout) = crate::workspace::current() {
        validate_bound_head(layout, &before)?;
        validate_bound_head(layout, &after)?;
        let store = sorrel_core::FileObjectStore::open_existing(&layout.common)
            .map_err(io::Error::other)?;
        let snapshot = sorrel_core::parse_object_id_hex(&after.head.as_ref().unwrap().snapshot)
            .map_err(io::Error::other)?;
        crate::workspace::validate_snapshot_secrets(layout, &store, &snapshot)?;
    }
    if let Some(head) = &after.head {
        crate::workspace::check_head_lane(&head.lane)?;
    }
    for (lane, snapshot) in &after.lane_heads {
        if before.lane_heads.get(lane) != Some(snapshot) {
            crate::workspace::check_lane_writer(lane)?;
        }
    }
    let operations = load_operations()?;
    let previous = operations.last().map(|(id, _)| id.clone());
    let operation = Operation {
        version: 1,
        sequence: operations.len() as u64 + 1,
        previous: previous.clone(),
        created_at: now_rfc3339(),
        action: action.to_owned(),
        related_operation,
        before: before.clone(),
        after: after.clone(),
    };
    validate_operation(&operation)?;
    let snapshots: Vec<_> = [&before, &after]
        .into_iter()
        .flat_map(|state| {
            state
                .head
                .iter()
                .map(|head| head.snapshot.as_str())
                .chain(state.lane_heads.values().filter_map(|id| id.as_deref()))
        })
        .collect();
    let changes: Vec<_> = entry
        .map(|entry| entry.change.as_str())
        .into_iter()
        .collect();
    flush_core_references(&crate::workspace::common_dir(), &snapshots, &changes)?;
    let bytes = serde_json::to_vec(&operation)?;
    let operation_id = sorrel_core::ObjectId::for_bytes(&bytes).to_hex();
    let operation_path =
        registry_dir(OPERATIONS_DIR).join(operation_filename(&operation, &operation_id));
    let mut updates = vec![(operation_path, bytes)];
    if let Some(entry) = entry {
        updates.push((changes_index_path(), changes_index_bytes(entry)?));
    }
    for (lane, snapshot) in &after.lane_heads {
        if snapshot != &before.lane_heads[lane] {
            let snapshot = snapshot
                .as_ref()
                .ok_or_else(|| invalid_record("lane removal is unsupported"))?;
            updates.push((
                lane_head_path(lane)?,
                serde_json::to_vec(&json!({"snapshot": snapshot}))?,
            ));
        }
    }
    if after.head != before.head {
        let head = after
            .head
            .as_ref()
            .ok_or_else(|| invalid_record("HEAD removal is unsupported"))?;
        updates.push((head_path(), serde_json::to_vec(head)?));
    }
    for (path, _) in &updates {
        let root = metadata_root(path);
        validate_metadata_path(root, path.strip_prefix(root).unwrap())?;
        if path.exists()
            && (!path.is_file() || path.parent() == Some(registry_dir(OPERATIONS_DIR).as_path()))
        {
            return Err(invalid_record(
                "metadata publication destination already exists or is not a file",
            ));
        }
    }
    Ok(PreparedTransition {
        head: after.head,
        before,
        updates,
        previous,
        operation_id,
    })
}

/// Prepare an expected-state HEAD transition while holding WorkspaceLock.
pub fn prepare_head_transition(
    head: &Head,
    entry: Option<&ChangesIndexEntry>,
    action: &str,
    related: Option<String>,
) -> io::Result<PreparedTransition> {
    let old_head = read_state(std::iter::empty())?.head;
    ensure_heads_migrated()?;
    let mut lanes = std::collections::BTreeSet::from([head.lane.clone()]);
    if let Some(old) = old_head {
        lanes.insert(old.lane);
    }
    let before = read_state(lanes.into_iter())?;
    let mut after = before.clone();
    after.head = Some(head.clone());
    after
        .lane_heads
        .insert(head.lane.clone(), Some(head.snapshot.clone()));
    prepare_transition(before, after, entry, action, related)
}

/// Commit only if the expected refs and history tip still match. Call after restore.
pub fn publish_prepared(prepared: PreparedTransition) -> io::Result<()> {
    if read_state(prepared.before.lane_heads.keys().cloned())? != prepared.before
        || load_operations()?.last().map(|(id, _)| id.clone()) != prepared.previous
    {
        return Err(io::Error::other(
            "local state changed before ref publication",
        ));
    }
    if crate::workspace::current().is_some() {
        shared_metadata_transaction(&prepared.updates)
    } else {
        metadata_transaction(&sorrel_dir(), &prepared.updates)
    }
}

/// Prepare the inverse of the latest local active HEAD transition. Other lane
/// publications and all immutable history remain intact.
pub fn prepare_undo() -> io::Result<(Head, PreparedTransition)> {
    let operations = load_operations()?;
    let (id, operation) = operations
        .iter()
        .rev()
        .find(|(_, op)| op.before.head != op.after.head)
        .ok_or_else(|| io::Error::other("no local HEAD transition to undo"))?;
    let target = operation
        .before
        .head
        .clone()
        .ok_or_else(|| io::Error::other("initialization cannot be undone"))?;
    if !is_lane_id_syntax(&target.lane) {
        return Err(io::Error::other(format!(
            "the previous HEAD names `{}`, which is not a lane id; use `sorrel lane switch` instead",
            target.lane
        )));
    }
    let before = read_state(operation.after.lane_heads.keys().cloned())?;
    if before != operation.after {
        return Err(io::Error::other(
            "latest HEAD transition no longer matches local state",
        ));
    }
    // Refuse to reactivate a lane whose pointer moved since switching away.
    if before
        .lane_heads
        .get(&target.lane)
        .and_then(|id| id.as_deref())
        != Some(target.snapshot.as_str())
        && target.lane != before.head.as_ref().unwrap().lane
    {
        return Err(io::Error::other(
            "previous active lane has advanced; refusing undo",
        ));
    }
    let prepared = prepare_transition(
        before,
        operation.before.clone(),
        None,
        "undo",
        Some(id.clone()),
    )?;
    Ok((target, prepared))
}

/// A named reference to an existing recorded snapshot, never a workspace backup.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Checkpoint {
    pub version: u32,
    pub name: String,
    pub head: Head,
    pub created_at: String,
}

fn validate_checkpoint(checkpoint: &Checkpoint) -> io::Result<()> {
    if checkpoint.version != 1
        || !valid_component(&checkpoint.name)
        || checkpoint.name.len() > 80
        || checkpoint.created_at.len() != 20
    {
        return Err(invalid_record(
            "invalid checkpoint; use a name of 1–80 ASCII letters, digits, '.', '_' or '-'",
        ));
    }
    validate_state(&LocalState {
        head: Some(checkpoint.head.clone()),
        lane_heads: BTreeMap::new(),
    })
}

pub fn load_checkpoints() -> io::Result<Vec<Checkpoint>> {
    load_checkpoints_at(&sorrel_dir())
}

pub(crate) fn load_checkpoints_at(root: &Path) -> io::Result<Vec<Checkpoint>> {
    validate_metadata_path(root, Path::new(CHECKPOINTS_DIR))?;
    let entries = match fs::read_dir(root.join(CHECKPOINTS_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        if name.to_string_lossy().starts_with(".sorrel-")
            && name.to_string_lossy().ends_with(".tmp")
        {
            continue;
        }
        paths.push(Path::new(CHECKPOINTS_DIR).join(name));
    }
    paths.sort();
    let mut checkpoints = Vec::new();
    for path in paths {
        validate_metadata_path(root, &path)?;
        let checkpoint: Checkpoint = serde_json::from_slice(&fs::read(root.join(&path))?)?;
        validate_checkpoint(&checkpoint)?;
        if path.file_name().and_then(|s| s.to_str())
            != Some(format!("{}.json", checkpoint.name).as_str())
        {
            return Err(invalid_record(
                "checkpoint name does not match its filename",
            ));
        }
        checkpoints.push(checkpoint);
    }
    Ok(checkpoints)
}

pub fn create_checkpoint(name: &str, head: &Head) -> io::Result<Checkpoint> {
    let checkpoint = Checkpoint {
        version: 1,
        name: name.to_owned(),
        head: head.clone(),
        created_at: now_rfc3339(),
    };
    validate_checkpoint(&checkpoint)?;
    let _ = load_checkpoints()?;
    let path = registry_dir(CHECKPOINTS_DIR).join(format!("{name}.json"));
    validate_metadata_path(&sorrel_dir(), path.strip_prefix(sorrel_dir()).unwrap())?;
    if path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "checkpoint name already exists",
        ));
    }
    if read_state(std::iter::once(head.lane.clone()))?.head != Some(head.clone()) {
        return Err(io::Error::other("HEAD changed before checkpoint creation"));
    }
    flush_snapshot_closure(&crate::workspace::common_dir(), &head.snapshot)?;
    write_json_atomic(&path, &serde_json::to_value(&checkpoint)?)?;
    Ok(checkpoint)
}

/// Loads the per-lane head snapshot id for `lane_id`, if present.
///
/// Lazily migrates `.sorrel/heads/` from `HEAD` when the heads directory is
/// missing on an already-initialized workspace.
pub fn load_lane_head(lane_id: &str) -> io::Result<Option<String>> {
    ensure_heads_migrated()?;
    read_lane_head(lane_id)
}

/// Like [`load_lane_head`], for showing it: does not create missing lane heads,
/// which so old a workspace knows for the active lane only.
pub fn shown_lane_head(lane_id: &str) -> io::Result<Option<String>> {
    if heads_dir().is_dir() || crate::workspace::current().is_some() {
        return read_lane_head(lane_id);
    }
    let head = load_head_raw()?.filter(|head| head.lane == lane_id);
    Ok(head.map(|head| head.snapshot))
}

/// Like [`load_lane_head`], but never creates missing lane heads.
pub(crate) fn read_lane_head(lane_id: &str) -> io::Result<Option<String>> {
    let path = lane_head_path(lane_id)?;
    if crate::workspace::current().is_some() {
        let relative = Path::new(HEADS_DIR).join(lane_id);
        validate_metadata_path(&crate::workspace::common_dir(), &relative)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let value = parse_ref_payload(&relative, &bytes)?;
        return Ok(value["snapshot"].as_str().map(str::to_owned));
    }
    if !is_file_at(&path)? {
        return Ok(None);
    }
    let bytes = fs::read(&path)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    let snapshot = value
        .get("snapshot")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if snapshot.is_empty() {
        Ok(None)
    } else {
        Ok(Some(snapshot))
    }
}

/// Writes the per-lane head snapshot pointer atomically.
pub fn write_lane_head(lane_id: &str, snapshot: &str) -> io::Result<()> {
    write_lane_head_action(lane_id, snapshot, "lane head publish")
}

/// Publish a lane pointer and an immutable operation in the same journal.
pub fn write_lane_head_action(lane_id: &str, snapshot: &str, action: &str) -> io::Result<()> {
    write_lane_head_and_change_action(lane_id, snapshot, None, action)
}

/// Like [`write_lane_head_action`], with the change that led to the snapshot.
pub fn write_lane_head_and_change_action(
    lane_id: &str,
    snapshot: &str,
    change: Option<&ChangesIndexEntry>,
    action: &str,
) -> io::Result<()> {
    crate::workspace::check_lane_writer(lane_id)?;
    let before = read_state(std::iter::once(lane_id.to_owned()))?;
    let mut after = before.clone();
    after
        .lane_heads
        .insert(lane_id.to_owned(), Some(snapshot.to_owned()));
    publish_prepared(prepare_transition(before, after, change, action, None)?)
}

/// Ensures `.sorrel/heads/` exists, creating it from `HEAD` when missing.
///
/// Older workspaces only persisted the global `HEAD` pointer. When the heads
/// directory is absent but `HEAD` exists, this creates the directory and seeds
/// the active lane's head file from `HEAD`. Idempotent when heads already exist.
pub fn ensure_heads_migrated() -> io::Result<()> {
    let dir = heads_dir();
    if dir.is_dir() {
        return Ok(());
    }
    if crate::workspace::current().is_some() {
        return Err(invalid_record(
            "missing shared lane-head registry; refusing implicit repair",
        ));
    }
    let Some(head) = load_head_raw()? else {
        return Ok(());
    };
    fs::create_dir_all(&dir)?;
    write_lane_head_action(&head.lane, &head.snapshot, "heads migration")
}

/// Loads HEAD without triggering per-lane head migration (avoids recursion).
fn load_head_raw() -> io::Result<Option<Head>> {
    load_head_at(&sorrel_dir())
}

pub(crate) fn load_head_at(root: &Path) -> io::Result<Option<Head>> {
    let path = root.join(HEAD_FILE);
    // An unfinished change is dropped if HEAD is another, so only certainty
    // counts as none.
    if !is_file_at(&path)? {
        return Ok(None);
    }
    let bytes = fs::read(&path)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    let lane = value
        .get("lane")
        .cloned()
        .unwrap_or_else(|| DEFAULT_LANE_ID.into());
    let Some(lane) = lane.as_str().filter(|lane| is_lane_id_syntax(lane)) else {
        return Err(invalid_record(&format!(
            "`{}` names lane {lane}, which is not a lane id; set its \"lane\" to {DEFAULT_LANE_ID:?} or to an id from `{}`",
            path.display(),
            registry_dir(LANES_DIR).display()
        )));
    };
    let lane = lane.to_owned();
    let snapshot = value
        .get("snapshot")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(Some(Head { lane, snapshot }))
}

/// Whether `selector` has the syntax of a lane id the CLI writes: the default
/// lane's `lane_main`, or a lane object id as 64 lowercase hex characters.
pub(crate) fn is_lane_id_syntax(selector: &str) -> bool {
    selector == DEFAULT_LANE_ID || valid_digest(selector)
}

/// Lane ids name files, so anything else must not reach a path: mapping it to a
/// valid filename could select another lane's record.
fn require_lane_id(lane_id: &str) -> io::Result<&str> {
    if is_lane_id_syntax(lane_id) {
        Ok(lane_id)
    } else {
        Err(invalid_record(&format!("{lane_id:?} is not a lane id")))
    }
}

/// A lane registry record lookup. `Absent` means the record path had no
/// directory entry when it was first probed, and is the only outcome that lets
/// an id-shaped selector fall back to name lookup.
#[derive(Debug)]
enum LaneRecord {
    Absent,
    Present(Value),
}

/// Reads a lane registry record, refusing anything that is not a regular file
/// (a directory or FIFO would otherwise fail obscurely or block forever).
fn read_lane_record(path: &Path) -> io::Result<LaneRecord> {
    lane_record_from_probe(path, fs::symlink_metadata(path))
}

/// Finishes reading a lane record given the result of its initial
/// `symlink_metadata` probe. Only a `NotFound` probe yields
/// [`LaneRecord::Absent`]. Once the entry has been seen, every later failure
/// is an error, and a `NotFound` from following, opening, or reading it (the
/// record vanished mid-read, or a symbolic link dangles) is reported with a
/// different kind so no caller can mistake it for a missing record.
fn lane_record_from_probe(path: &Path, probe: io::Result<fs::Metadata>) -> io::Result<LaneRecord> {
    let entry = match probe {
        Ok(entry) => entry,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(LaneRecord::Absent),
        Err(error) => return Err(error),
    };
    let present_but_unreadable = |error: io::Error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::other(format!("record disappeared while being read: {error}"))
        } else {
            error
        }
    };
    let target = if entry.file_type().is_symlink() {
        fs::metadata(path).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("dangling or unreadable symbolic link: {error}"),
            )
        })?
    } else {
        entry
    };
    if !target.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    let bytes = fs::read(path).map_err(present_but_unreadable)?;
    serde_json::from_slice(&bytes)
        .map(LaneRecord::Present)
        .map_err(io::Error::from)
}

/// Resolves a user-supplied lane selector to a lane id.
///
/// A selector is a lane id only when it has the syntax the CLI writes ids in:
/// exactly `lane_main`, or exactly 64 lowercase hex characters. Such a
/// selector resolves through its own record `<id>.json`, so other lanes'
/// records never affect id-based commands. That record must be a regular file
/// holding JSON whose `id` equals the selector; otherwise resolution fails
/// naming the record. Only a record path with no directory entry when first
/// probed lets an id-shaped selector be tried as a lane name; a record that is
/// seen and then fails to read (even because it vanished) fails resolution.
///
/// Every other selector is a lane name and never becomes a filename: it must
/// be the name of exactly one registered lane. Name resolution reads every
/// lane record. It fails, naming the lanes directory, when the directory
/// cannot be listed completely, because a partial listing could hide a second
/// lane with the same name. It fails, naming the record, when one cannot be
/// read, or when a record with that name has no id, an id without lane id
/// syntax, or an id other than its filename stem. Skipping or trusting such a record could
/// resolve the name to the wrong lane.
pub fn resolve_lane(selector: &str) -> io::Result<String> {
    let dir = registry_dir(LANES_DIR);
    if is_lane_id_syntax(selector) {
        let file = dir.join(format!("{selector}.json"));
        let damaged = |problem: String| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "cannot resolve lane `{selector}`: lane record {} {problem}; restore its `\"id\": \"{selector}\"` field or remove the record",
                    file.display()
                ),
            )
        };
        match read_lane_record(&file) {
            Ok(LaneRecord::Present(entry)) => {
                return match entry.get("id").and_then(Value::as_str) {
                    Some(id) if id == selector => Ok(selector.to_owned()),
                    Some(id) if !id.is_empty() => {
                        Err(damaged(format!("stores a different lane id `{id}`")))
                    }
                    _ => Err(damaged("has no lane id".to_owned())),
                };
            }
            Ok(LaneRecord::Absent) => {}
            Err(error) => return Err(damaged(format!("is unreadable ({error})"))),
        }
    }
    // Uniqueness is only meaningful over the complete registry, so every
    // listing error fails the lookup instead of shrinking the candidate set.
    let listing_error = |error: io::Error| {
        io::Error::new(
            error.kind(),
            format!(
                "cannot resolve lane name `{selector}`: cannot list lane records in {} ({error}); pass the lane id instead",
                dir.display()
            ),
        )
    };
    let mut files: Vec<PathBuf> = Vec::new();
    match fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(listing_error)?.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json") {
                    files.push(path);
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(listing_error(error)),
    }
    files.sort();
    let mut named = Vec::new();
    for file in files {
        let record_error = |kind: io::ErrorKind, problem: String| {
            io::Error::new(
                kind,
                format!(
                    "cannot resolve lane name `{selector}`: lane record {} {problem}; pass the lane id instead",
                    file.display()
                ),
            )
        };
        let entry = match read_lane_record(&file) {
            Ok(LaneRecord::Present(entry)) => entry,
            Ok(LaneRecord::Absent) => {
                return Err(record_error(
                    io::ErrorKind::Other,
                    "disappeared while the lane registry was being read".to_owned(),
                ))
            }
            Err(error) => {
                return Err(record_error(
                    error.kind(),
                    format!("is unreadable ({error})"),
                ))
            }
        };
        if entry.get("name").and_then(Value::as_str) != Some(selector) {
            continue;
        }
        let stem = file.file_stem().and_then(|stem| stem.to_str());
        match entry.get("id").and_then(Value::as_str) {
            Some(id) if !is_lane_id_syntax(id) && !id.is_empty() => {
                return Err(record_error(
                    io::ErrorKind::InvalidData,
                    format!(
                        "stores lane id `{id}`, which is not a valid lane id (`{DEFAULT_LANE_ID}` or 64 lowercase hex characters)"
                    ),
                ));
            }
            Some(id) if !id.is_empty() && Some(id) == stem => named.push(id.to_owned()),
            Some(id) if !id.is_empty() => {
                return Err(record_error(
                    io::ErrorKind::InvalidData,
                    format!("stores lane id `{id}`, which does not match its filename"),
                ));
            }
            _ => {
                return Err(record_error(
                    io::ErrorKind::InvalidData,
                    "has no lane id".to_owned(),
                ))
            }
        }
    }
    match named.as_slice() {
        [lane_id] => Ok(lane_id.clone()),
        [] => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "lane `{selector}` does not exist; run `sorrel lane list` to see lane names and ids"
            ),
        )),
        ids => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "lane name `{selector}` is ambiguous; use one of these lane ids: {}",
                ids.join(", ")
            ),
        )),
    }
}

/// The registered name of a lane for human-facing text, falling back to its id
/// unless its registry record is a readable regular file (so a FIFO cannot
/// block) holding JSON whose `id` equals `lane_id` and whose `name` is
/// non-empty.
#[must_use]
pub fn lane_display_name(lane_id: &str) -> String {
    lane_field(lane_id, "name")
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| lane_id.to_owned())
}

/// Renders a `SnapshotDiff` into grouped added/modified/deleted path lists.
#[must_use]
pub fn diff_json(diff: &sorrel_core::SnapshotDiff) -> (Value, usize) {
    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    for change in &diff.changes {
        let path = change.path.to_string_lossy().into_owned();
        match change.kind {
            sorrel_core::PathChangeKind::Added => added.push(path),
            sorrel_core::PathChangeKind::Modified => modified.push(path),
            sorrel_core::PathChangeKind::Deleted => deleted.push(path),
        }
    }
    let total = added.len() + modified.len() + deleted.len();
    (
        json!({ "added": added, "modified": modified, "deleted": deleted }),
        total,
    )
}

/// Whether the lane was made to build on another one. `lane_main` never does.
pub fn is_stacked(lane_id: &str) -> io::Result<bool> {
    if lane_id == DEFAULT_LANE_ID {
        return Ok(false);
    }
    let unknown = |reason: String| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the record of lane `{lane_id}` does not tell on which lane it builds ({reason}); see `sorrel doctor`, or name a lane with `sorrel lane submit --target-lane`"
            ),
        )
    };
    if !is_lane_id_syntax(lane_id) {
        return Err(unknown("invalid lane id".to_owned()));
    }
    let path = registry_dir(LANES_DIR).join(format!("{lane_id}.json"));
    match read_lane_record(&path).map_err(|error| unknown(error.to_string()))? {
        LaneRecord::Present(entry) if entry["id"] == lane_id => Ok(!entry["parent"].is_null()),
        LaneRecord::Present(_) => Err(unknown("it belongs to another lane".to_owned())),
        LaneRecord::Absent => Err(unknown("it is missing".to_owned())),
    }
}

fn lane_field(lane_id: &str, field: &str) -> Option<String> {
    if !is_lane_id_syntax(lane_id) {
        return None;
    }
    let path = registry_dir(LANES_DIR).join(format!("{lane_id}.json"));
    let Ok(LaneRecord::Present(entry)) = read_lane_record(&path) else {
        return None;
    };
    Some(entry)
        .filter(|entry| entry.get("id").and_then(Value::as_str) == Some(lane_id))
        .and_then(|entry| entry.get(field).and_then(Value::as_str).map(str::to_owned))
}

/// Returns true when a lane registry entry exists for `lane_id`.
#[must_use]
pub fn lane_exists(lane_id: &str) -> bool {
    is_lane_id_syntax(lane_id)
        && registry_dir(LANES_DIR)
            .join(format!("{lane_id}.json"))
            .is_file()
}

/// Persisted remote endpoint configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    /// Sync transport base URL (e.g. `http://host:port`).
    pub url: String,
    /// Repository id on the remote hub.
    pub repo_id: String,
}

/// In-memory remotes registry matching `.sorrel/remotes.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemotesConfig {
    /// Named remotes keyed by remote name (e.g. `origin`).
    pub remotes: BTreeMap<String, Remote>,
}

impl RemotesConfig {
    /// Returns the named remote or the default `origin` remote.
    pub fn resolve(&self, name: Option<&str>) -> io::Result<(String, Remote)> {
        let resolved = name.unwrap_or(DEFAULT_REMOTE_NAME).to_owned();
        match self.remotes.get(&resolved) {
            Some(remote) => Ok((resolved, remote.clone())),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("remote `{resolved}` is not configured; run `sorrel remote add`"),
            )),
        }
    }
}

/// Loads `.sorrel/remotes.json`, returning an empty config when missing.
pub fn load_remotes() -> io::Result<RemotesConfig> {
    let path = remotes_path();
    if !is_file_at(&path)? {
        return Ok(RemotesConfig::default());
    }
    let bytes = fs::read(&path)?;
    let value: Value = serde_json::from_slice(&bytes)?;
    let mut remotes = BTreeMap::new();
    if let Some(map) = value.get("remotes").and_then(Value::as_object) {
        for (name, entry) in map {
            let url = entry
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "remote missing url"))?
                .to_owned();
            let repo_id = entry
                .get("repoId")
                .and_then(Value::as_str)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "remote missing repoId"))?
                .to_owned();
            remotes.insert(name.clone(), Remote { url, repo_id });
        }
    }
    Ok(RemotesConfig { remotes })
}

/// Writes `.sorrel/remotes.json` atomically.
pub fn save_remotes(config: &RemotesConfig) -> io::Result<()> {
    let mut remotes = serde_json::Map::new();
    for (name, remote) in &config.remotes {
        remotes.insert(
            name.clone(),
            json!({
                "url": remote.url,
                "repoId": remote.repo_id,
            }),
        );
    }
    write_json_atomic(&remotes_path(), &json!({ "remotes": remotes }))
}

/// Adds or replaces a named remote and persists the registry.
pub fn add_remote(name: &str, url: &str, repo_id: &str) -> io::Result<()> {
    let mut config = load_remotes()?;
    config.remotes.insert(
        name.to_owned(),
        Remote {
            url: url.to_owned(),
            repo_id: repo_id.to_owned(),
        },
    );
    save_remotes(&config)
}

/// Path to a named registry subdirectory under `.sorrel/`.
#[must_use]
pub fn registry_dir(name: &str) -> PathBuf {
    if matches!(name, OPERATIONS_DIR | CHECKPOINTS_DIR) {
        sorrel_dir().join(name)
    } else {
        crate::workspace::common_dir().join(name)
    }
}

/// Writes a JSON registry entry atomically at `.sorrel/<dir>/<id>.json`.
/// Refuses an id that cannot be a filename as it is.
pub fn write_registry_entry(dir: &str, id: &str, value: &Value) -> io::Result<()> {
    if dir == LANES_DIR {
        require_lane_id(id)?;
    } else if !valid_component(id) {
        return Err(invalid_record(&format!(
            "{id:?} cannot name a record in `{}`; use only ASCII letters, digits, `.`, `_` and `-`",
            registry_dir(dir).display()
        )));
    }
    let path = registry_dir(dir).join(format!("{id}.json"));
    write_json_atomic(&path, value)
}

/// Lists all JSON registry entries under `.sorrel/<dir>/`, sorted by filename
/// for deterministic output. Missing directories yield an empty list.
pub fn list_registry_entries(dir: &str) -> io::Result<Vec<Value>> {
    let path = registry_dir(dir);
    if !path.is_dir() {
        return Ok(Vec::new());
    }
    let mut names: Vec<PathBuf> = fs::read_dir(&path)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    names.sort();
    let mut entries = Vec::with_capacity(names.len());
    for file in names {
        // Opening a FIFO would wait for a writer.
        if !fs::metadata(&file)?.is_file() {
            return Err(invalid_record(&format!(
                "{} must be a regular file",
                file.display()
            )));
        }
        let bytes = fs::read(&file)?;
        entries.push(serde_json::from_slice(&bytes)?);
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_reader_rejects_unknown_versions_and_preserves_optional_fields() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(MANIFEST_FILE);
        assert_eq!(load_manifest_at(&path).unwrap(), None);
        let mut manifest = build_manifest("repo_test", "timestamp");
        manifest["extension"] = json!({"enabled": true});
        write_json_atomic(&path, &manifest).unwrap();
        assert_eq!(load_manifest_at(&path).unwrap(), Some(manifest.clone()));
        for version in [json!("sorrel.protocol.v1"), json!(null), json!(42)] {
            manifest["schemaVersion"] = version;
            write_json_atomic(&path, &manifest).unwrap();
            assert!(
                matches!(load_manifest_at(&path), Err(error) if error.kind() == io::ErrorKind::InvalidData)
            );
        }
    }

    #[test]
    fn unsupported_manifest_blocks_lock_creation_and_transaction_recovery() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(MANIFEST_FILE);
        let mut manifest = build_manifest("repo_test", "timestamp");
        manifest["schemaVersion"] = json!("sorrel.protocol.v1");
        write_json_atomic(&path, &manifest).unwrap();
        let manifest_bytes = fs::read(&path).unwrap();
        let head = root.path().join(HEAD_FILE);
        fs::write(&head, b"old head").unwrap();
        let staged = stage_bytes(&head, b"new head").unwrap();
        let journal = root.path().join(TRANSACTION_FILE);
        write_json_atomic(
            &journal,
            &json!([[
                HEAD_FILE,
                staged.strip_prefix(root.path()).unwrap(),
                sorrel_core::ObjectId::for_bytes(b"new head").to_hex(),
            ]]),
        )
        .unwrap();
        let journal_bytes = fs::read(&journal).unwrap();
        assert!(
            matches!(WorkspaceLock::acquire(root.path()), Err(error) if error.kind() == io::ErrorKind::InvalidData)
        );
        assert_eq!(fs::read(&head).unwrap(), b"old head");
        assert_eq!(fs::read(&path).unwrap(), manifest_bytes);
        assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
        assert_eq!(fs::read(staged).unwrap(), b"new head");
        assert!(!root.path().join("write.lock").exists());
    }

    #[test]
    fn workspace_lock_rejects_another_writer_and_releases_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let first = WorkspaceLock::acquire(root.path()).unwrap();
        assert!(
            matches!(WorkspaceLock::acquire(root.path()), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
        drop(first);
        assert!(WorkspaceLock::acquire(root.path()).is_ok());
    }

    #[test]
    fn transaction_preparation_failure_keeps_existing_metadata() {
        let root = tempfile::tempdir().unwrap();
        let head = root.path().join(HEAD_FILE);
        let index = root.path().join(CHANGES_INDEX_FILE);
        fs::write(&head, b"old head").unwrap();
        fs::create_dir(&index).unwrap();
        assert!(metadata_transaction(
            root.path(),
            &[
                (head.clone(), b"new head".to_vec()),
                (index, b"new index".to_vec()),
            ]
        )
        .is_err());
        assert_eq!(fs::read(head).unwrap(), b"old head");
        assert!(!root.path().join(TRANSACTION_FILE).exists());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[test]
    fn acquiring_lock_finishes_an_interrupted_index_and_head_commit() {
        let root = tempfile::tempdir().unwrap();
        let index = root.path().join(CHANGES_INDEX_FILE);
        let head = root.path().join(HEAD_FILE);
        fs::write(&head, b"old head").unwrap();
        let staged_index = stage_bytes(&index, b"new index").unwrap();
        let staged_head = stage_bytes(&head, b"new head").unwrap();
        let entries = vec![
            (
                PathBuf::from(CHANGES_INDEX_FILE),
                staged_index
                    .strip_prefix(root.path())
                    .unwrap()
                    .to_path_buf(),
                sorrel_core::ObjectId::for_bytes(b"new index").to_hex(),
            ),
            (
                PathBuf::from(HEAD_FILE),
                staged_head.strip_prefix(root.path()).unwrap().to_path_buf(),
                sorrel_core::ObjectId::for_bytes(b"new head").to_hex(),
            ),
        ];
        write_json_atomic(
            &root.path().join(TRANSACTION_FILE),
            &serde_json::to_value(entries).unwrap(),
        )
        .unwrap();
        fs::rename(staged_index, &index).unwrap();
        let _guard = WorkspaceLock::acquire(root.path()).unwrap();
        assert_eq!(fs::read(index).unwrap(), b"new index");
        assert_eq!(fs::read(head).unwrap(), b"new head");
        assert!(!root.path().join(TRANSACTION_FILE).exists());
    }

    #[test]
    fn recovery_rejects_journal_paths_outside_workspace_metadata() {
        let root = tempfile::tempdir().unwrap();
        write_json_atomic(
            &root.path().join(TRANSACTION_FILE),
            &json!([["../outside", ".sorrel-test.tmp", "digest"]]),
        )
        .unwrap();
        assert!(
            matches!(WorkspaceLock::acquire(root.path()), Err(error) if error.kind() == io::ErrorKind::InvalidData)
        );
    }

    #[test]
    fn recovery_rejects_lost_staging_when_target_has_not_been_committed() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(HEAD_FILE), b"old head").unwrap();
        write_json_atomic(
            &root.path().join(TRANSACTION_FILE),
            &json!([[
                HEAD_FILE,
                ".sorrel-missing.tmp",
                sorrel_core::ObjectId::for_bytes(b"new head").to_hex()
            ]]),
        )
        .unwrap();
        assert!(
            matches!(WorkspaceLock::acquire(root.path()), Err(error) if error.kind() == io::ErrorKind::InvalidData)
        );
        assert!(root.path().join(TRANSACTION_FILE).is_file());
        assert_eq!(fs::read(root.path().join(HEAD_FILE)).unwrap(), b"old head");
    }

    #[test]
    fn concurrent_atomic_writes_publish_complete_json_and_clean_temporaries() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("record.json");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    write_json_atomic(
                        &path,
                        &json!({ "index": index, "content": "x".repeat(100_000) }),
                    )
                    .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(value["index"].as_u64().unwrap() < 8);
        assert_eq!(value["content"].as_str().unwrap().len(), 100_000);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn pending_head_recovery_validates_and_flushes_real_snapshot_closure_without_tmp() {
        use sorrel_core::{ObjectStore, SnapshotOptions};
        let outer = tempfile::tempdir().unwrap();
        let workspace = outer.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join("hello.txt"), b"hello").unwrap();
        let root = outer.path().join(SORREL_DIR);
        let store = sorrel_core::FileObjectStore::new(&root).unwrap();
        let snapshot = sorrel_core::materialize_snapshot(
            &store,
            &workspace,
            SnapshotOptions::new("repo_fixture"),
        )
        .unwrap();
        let tree = sorrel_core::read_tree(&store, &snapshot.root_tree.id).unwrap();
        let blob = tree.entries[0].object.id;
        let original = store.read(&blob).unwrap();
        let hex = blob.to_hex();
        let path = root.join("objects").join(&hex[..2]).join(&hex[2..]);
        fs::remove_dir(root.join("tmp")).unwrap();
        let head = root.join(HEAD_FILE);
        fs::write(&head, b"old").unwrap();
        let next =
            serde_json::to_vec(&json!({"lane": "lane_main", "snapshot": snapshot.id.to_hex()}))
                .unwrap();
        let error = metadata_transaction_with_flush(
            &root,
            &[(head.clone(), next.clone())],
            &fail_nth_barrier(3),
        )
        .unwrap_err();
        assert!(is_publication_uncertain(&error));
        fs::write(&path, b"corrupt terminal bytes").unwrap();
        assert!(recover_metadata_transaction(&root).is_err());
        assert_eq!(fs::read(&head).unwrap(), b"old");
        assert!(root.join(TRANSACTION_FILE).is_file());
        fs::write(path, original).unwrap();
        recover_metadata_transaction(&root).unwrap();
        assert_eq!(fs::read(head).unwrap(), next);
        assert!(!root.join(TRANSACTION_FILE).exists());
        assert!(!root.join("tmp").exists());
    }

    fn fail_nth_barrier(n: usize) -> impl Fn(&Path, &Path) -> io::Result<()> {
        let remaining = std::cell::Cell::new(n);
        move |path, root| {
            remaining.set(remaining.get().saturating_sub(1));
            if remaining.get() == 0 {
                return Err(io::Error::other("injected directory barrier failure"));
            }
            sorrel_core::durability::flush_directory_chain(path, root)
        }
    }

    #[test]
    fn atomic_metadata_barrier_failure_distinguishes_staging_from_publication() {
        let root = tempfile::tempdir().unwrap();
        let head = root.path().join(HEAD_FILE);
        fs::write(&head, b"old").unwrap();
        let before =
            write_bytes_atomic_with_flush(root.path(), &head, b"new", &fail_nth_barrier(1))
                .unwrap_err();
        assert!(!is_publication_uncertain(&before));
        assert_eq!(fs::read(&head).unwrap(), b"old");
        let after = write_bytes_atomic_with_flush(root.path(), &head, b"new", &fail_nth_barrier(2))
            .unwrap_err();
        assert!(is_publication_uncertain(&after));
        assert_eq!(fs::read(&head).unwrap(), b"new");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn journal_publication_failure_keeps_staging_and_retry_finishes() {
        let root = tempfile::tempdir().unwrap();
        let head = root.path().join(HEAD_FILE);
        fs::write(&head, b"old").unwrap();
        let error = metadata_transaction_with_flush(
            root.path(),
            &[(head.clone(), b"new".to_vec())],
            &fail_nth_barrier(3),
        )
        .unwrap_err();
        assert!(is_publication_uncertain(&error));
        assert_eq!(fs::read(&head).unwrap(), b"old");
        assert!(root.path().join(TRANSACTION_FILE).is_file());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
        recover_metadata_transaction(root.path()).unwrap();
        assert_eq!(fs::read(&head).unwrap(), b"new");
        assert!(!root.path().join(TRANSACTION_FILE).exists());
    }

    #[test]
    fn recovery_retries_barriers_for_already_published_targets_before_journal_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let head = root.path().join(HEAD_FILE);
        fs::write(&head, b"old").unwrap();
        // Three preparation barriers, one journal retry barrier, then target rename.
        let error = metadata_transaction_with_flush(
            root.path(),
            &[(head.clone(), b"new".to_vec())],
            &fail_nth_barrier(5),
        )
        .unwrap_err();
        assert!(is_publication_uncertain(&error));
        assert_eq!(fs::read(&head).unwrap(), b"new");
        assert!(root.path().join(TRANSACTION_FILE).is_file());
        let calls = std::cell::Cell::new(0);
        recover_metadata_transaction_with_flush(root.path(), &|path, root| {
            calls.set(calls.get() + 1);
            sorrel_core::durability::flush_directory_chain(path, root)
        })
        .unwrap();
        assert_eq!(calls.get(), 3); // journal confirmation, target, journal deletion
        assert!(!root.path().join(TRANSACTION_FILE).exists());
        assert_eq!(fs::read(&head).unwrap(), b"new");
    }

    #[test]
    fn failed_journal_cleanup_reports_uncertainty_and_reappeared_journal_is_replayable() {
        let root = tempfile::tempdir().unwrap();
        let head = root.path().join(HEAD_FILE);
        fs::write(&head, b"old").unwrap();
        let calls = std::cell::Cell::new(0);
        let saved_journal = std::cell::RefCell::new(Vec::new());
        let error = metadata_transaction_with_flush(
            root.path(),
            &[(head.clone(), b"new".to_vec())],
            &|path, root| {
                calls.set(calls.get() + 1);
                if calls.get() == 5 {
                    *saved_journal.borrow_mut() = fs::read(root.join(TRANSACTION_FILE))?;
                }
                if calls.get() == 6 {
                    return Err(io::Error::other("injected journal cleanup barrier failure"));
                }
                sorrel_core::durability::flush_directory_chain(path, root)
            },
        )
        .unwrap_err();
        assert!(is_publication_uncertain(&error));
        assert_eq!(fs::read(&head).unwrap(), b"new");
        assert!(!root.path().join(TRANSACTION_FILE).exists());
        assert!(!saved_journal.borrow().is_empty());
        // Model an unlink that was visible but did not survive a restart.
        fs::write(root.path().join(TRANSACTION_FILE), &*saved_journal.borrow()).unwrap();
        recover_metadata_transaction(root.path()).unwrap();
        assert_eq!(fs::read(&head).unwrap(), b"new");
        assert!(!root.path().join(TRANSACTION_FILE).exists());
    }

    #[test]
    fn index_only_recovery_checks_parent_changes_and_their_linked_snapshot_blobs() {
        use sorrel_core::{ChangeOptions, ObjectStore, Principal, SnapshotOptions};
        let outer = tempfile::tempdir().unwrap();
        let workspace = outer.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let root = outer.path().join(SORREL_DIR);
        let store = sorrel_core::FileObjectStore::new(&root).unwrap();
        let mut snapshots = Vec::new();
        for content in ["first", "second", "third"] {
            fs::write(workspace.join("hello.txt"), content).unwrap();
            snapshots.push(
                sorrel_core::materialize_snapshot(
                    &store,
                    &workspace,
                    SnapshotOptions::new("repo_fixture"),
                )
                .unwrap(),
            );
        }
        let first = sorrel_core::create_change(
            &store,
            snapshots[0].id,
            snapshots[1].id,
            ChangeOptions::new(Principal::system(), "first change"),
        )
        .unwrap();
        let mut options = ChangeOptions::new(Principal::system(), "second change");
        options.parent_changes.push(first.id);
        let second =
            sorrel_core::create_change(&store, snapshots[1].id, snapshots[2].id, options).unwrap();
        let index = root.join(CHANGES_INDEX_FILE);
        fs::write(&index, b"old index\n").unwrap();
        let next = format!(
            "{}\n",
            json!({"snapshot": snapshots[2].id.to_hex(), "change": second.id.to_hex()})
        );
        let error = metadata_transaction_with_flush(
            &root,
            &[(index.clone(), next.as_bytes().to_vec())],
            &fail_nth_barrier(3),
        )
        .unwrap_err();
        assert!(is_publication_uncertain(&error));
        let tree = sorrel_core::read_tree(&store, &snapshots[0].root_tree.id).unwrap();
        let blob = tree.entries[0].object.id;
        let original = store.read(&blob).unwrap();
        let hex = blob.to_hex();
        let blob_path = root.join("objects").join(&hex[..2]).join(&hex[2..]);
        fs::write(&blob_path, b"corrupt parent-change base blob").unwrap();
        assert!(recover_metadata_transaction(&root).is_err());
        assert_eq!(fs::read(&index).unwrap(), b"old index\n");
        assert!(root.join(TRANSACTION_FILE).is_file());
        fs::write(blob_path, original).unwrap();
        recover_metadata_transaction(&root).unwrap();
        assert_eq!(fs::read(index).unwrap(), next.as_bytes());
        assert!(!root.join(TRANSACTION_FILE).exists());
    }

    #[test]
    fn operation_and_refs_recover_after_journal_and_operation_barrier_failures() {
        for barrier in [5, 7] {
            let outer = tempfile::tempdir().unwrap();
            let root = outer.path().join(SORREL_DIR);
            let store = sorrel_core::FileObjectStore::new(&root).unwrap();
            let tree = sorrel_core::write_tree(&store, Vec::new()).unwrap();
            let snapshot = sorrel_core::write_snapshot(
                &store,
                tree.id,
                sorrel_core::SnapshotOptions::new("repo_fixture"),
            )
            .unwrap()
            .id
            .to_hex();
            let after = LocalState {
                head: Some(Head {
                    lane: "lane_main".to_owned(),
                    snapshot: snapshot.clone(),
                }),
                lane_heads: BTreeMap::from([("lane_main".to_owned(), Some(snapshot.clone()))]),
            };
            let operation = Operation {
                version: 1,
                sequence: 1,
                previous: None,
                created_at: now_rfc3339(),
                action: "init".to_owned(),
                related_operation: None,
                before: LocalState {
                    head: None,
                    lane_heads: BTreeMap::from([("lane_main".to_owned(), None)]),
                },
                after: after.clone(),
            };
            let bytes = serde_json::to_vec(&operation).unwrap();
            let id = sorrel_core::ObjectId::for_bytes(&bytes).to_hex();
            let path = root
                .join(OPERATIONS_DIR)
                .join(operation_filename(&operation, &id));
            let updates = vec![
                (path.clone(), bytes.clone()),
                (
                    root.join(HEADS_DIR).join("lane_main"),
                    serde_json::to_vec(&json!({"snapshot": snapshot})).unwrap(),
                ),
                (
                    root.join(HEAD_FILE),
                    serde_json::to_vec(&after.head).unwrap(),
                ),
            ];
            let error =
                metadata_transaction_with_flush(&root, &updates, &fail_nth_barrier(barrier))
                    .unwrap_err();
            assert!(is_publication_uncertain(&error));
            assert!(!root.join(HEAD_FILE).exists());
            assert!(root.join(TRANSACTION_FILE).exists());
            assert_eq!(path.exists(), barrier == 7);
            let original = sorrel_core::ObjectStore::read(&store, &tree.id).unwrap();
            let hex = tree.id.to_hex();
            let tree_path = root.join("objects").join(&hex[..2]).join(&hex[2..]);
            fs::write(&tree_path, b"corrupt operation snapshot tree").unwrap();
            assert!(WorkspaceLock::acquire(&root).is_err());
            assert!(!root.join(HEAD_FILE).exists());
            assert!(root.join(TRANSACTION_FILE).exists());
            fs::write(tree_path, original).unwrap();
            let _lock = WorkspaceLock::acquire(&root).unwrap();
            assert_eq!(fs::read(path).unwrap(), bytes);
            assert_eq!(fs::read(root.join(HEAD_FILE)).unwrap(), updates[2].1);
            assert_eq!(load_operations_at(&root).unwrap().len(), 1);
            assert!(!root.join(TRANSACTION_FILE).exists());
        }
    }

    #[test]
    fn recovery_rejects_corrupt_operation_and_duplicate_staging_before_ref_writes() {
        let root = tempfile::tempdir().unwrap();
        let head = root.path().join(HEAD_FILE);
        fs::write(&head, b"old head").unwrap();
        let bad = b"{}";
        let id = sorrel_core::ObjectId::for_bytes(bad).to_hex();
        let op_path = root
            .path()
            .join(OPERATIONS_DIR)
            .join(format!("{:020}-{id}.json", 1));
        let staged = stage_bytes(&op_path, bad).unwrap();
        let staged_head = stage_bytes(&head, b"new head").unwrap();
        write_json_atomic(
            &root.path().join(TRANSACTION_FILE),
            &json!([
                [
                    op_path.strip_prefix(root.path()).unwrap(),
                    staged.strip_prefix(root.path()).unwrap(),
                    id
                ],
                [
                    HEAD_FILE,
                    staged_head.strip_prefix(root.path()).unwrap(),
                    sorrel_core::ObjectId::for_bytes(b"new head").to_hex()
                ]
            ]),
        )
        .unwrap();
        assert!(WorkspaceLock::acquire(root.path()).is_err());
        assert_eq!(fs::read(&head).unwrap(), b"old head");
        assert!(!op_path.exists());
        assert!(staged.exists());
        write_json_atomic(
            &root.path().join(TRANSACTION_FILE),
            &json!([
                [
                    HEAD_FILE,
                    staged_head.strip_prefix(root.path()).unwrap(),
                    sorrel_core::ObjectId::for_bytes(b"new head").to_hex()
                ],
                [
                    CHANGES_INDEX_FILE,
                    staged_head.strip_prefix(root.path()).unwrap(),
                    sorrel_core::ObjectId::for_bytes(b"new head").to_hex()
                ]
            ]),
        )
        .unwrap();
        assert!(WorkspaceLock::acquire(root.path()).is_err());
        assert_eq!(fs::read(&head).unwrap(), b"old head");
    }

    #[test]
    fn repo_id_has_prefix_and_is_nonempty() {
        let id = generate_repo_id();
        assert!(id.starts_with("repo_"));
        assert!(id.len() > "repo_".len());
    }

    #[test]
    fn unix_epoch_formats_to_known_date() {
        assert_eq!(format_unix_seconds_utc(0), "1970-01-01T00:00:00Z");
        // 2026-06-26T00:00:00Z == 1782432000 seconds.
        assert_eq!(
            format_unix_seconds_utc(1_782_432_000),
            "2026-06-26T00:00:00Z"
        );
        // A non-midnight check: 2000-01-01T12:34:56Z == 946730096 seconds.
        assert_eq!(format_unix_seconds_utc(946_730_096), "2000-01-01T12:34:56Z");
    }

    #[test]
    fn now_rfc3339_is_well_formed() {
        let stamp = now_rfc3339();
        assert_eq!(stamp.len(), 20);
        assert!(stamp.ends_with('Z'));
        assert_eq!(&stamp[4..5], "-");
    }

    #[test]
    fn lane_record_seen_then_missing_is_an_error_not_absent() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("lane_main.json");
        assert!(matches!(read_lane_record(&path), Ok(LaneRecord::Absent)));

        // Simulate the race: the probe saw a regular file, then the record
        // vanished before it was opened. That must not look like a miss.
        fs::write(&path, br#"{"id":"lane_main","name":"main"}"#).unwrap();
        let probe = fs::symlink_metadata(&path);
        fs::remove_file(&path).unwrap();
        let error = lane_record_from_probe(&path, probe).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);

        // A dangling symbolic link is a present, damaged record.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.path().join("gone"), &path).unwrap();
            let error = read_lane_record(&path).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }
}
