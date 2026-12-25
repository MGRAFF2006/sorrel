//! Explicit, workspace-local format opt-in and fixed-lane directory bindings.
use crate::repo::{self, Head};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const SHARED_VERSION: &str = "sorrel.workspace.shared.v1";
pub const LINK_VERSION: &str = "sorrel.workspace.link.v1";
static LAYOUT: OnceLock<Layout> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub root: PathBuf,
    pub lane: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub common: PathBuf,
    pub id: String,
    pub binding: Binding,
    pub repo_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Link {
    schema_version: String,
    repo_id: String,
    workspace_id: String,
    common_dir: PathBuf,
}
impl Link {
    fn of(layout: &Layout) -> Self {
        Self {
            schema_version: LINK_VERSION.to_owned(),
            repo_id: layout.repo_id.clone(),
            workspace_id: layout.id.clone(),
            common_dir: layout.common.clone(),
        }
    }
}
const UNREGISTERED: &str = "this linked directory is not registered: creating or removing it was interrupted; keep the files you still need and delete it yourself, its lane is not affected";

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn current() -> Option<&'static Layout> {
    LAYOUT.get()
}
pub fn common_dir() -> PathBuf {
    current().map_or_else(repo::sorrel_dir, |layout| layout.common.clone())
}

/// Resolve and validate identity before the command can create even a lock file.
pub fn configure() -> io::Result<()> {
    let local = repo::sorrel_dir();
    let Some(value) = repo::load_manifest_at(&local.join(repo::MANIFEST_FILE))? else {
        if local.join(repo::HEAD_FILE).exists() {
            return Err(invalid("missing workspace manifest beside an existing HEAD; refusing to reinitialize or detach its identity"));
        }
        return Ok(());
    };
    if value["schemaVersion"] == repo::PROTOCOL_VERSION {
        return Ok(());
    }
    let root = fs::canonicalize(std::env::current_dir()?)?;
    let layout = if value["schemaVersion"] == LINK_VERSION {
        let link: Link = serde_json::from_value(value)?;
        let manifest = shared_manifest(&link.common_dir)?;
        let layout = registered_layout(&link.common_dir, &manifest, &link.workspace_id)?;
        if layout.repo_id != link.repo_id || layout.binding.root != root {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "workspace link identity or location disagrees with registration ({}); if you moved this directory, run `sorrel workspace move {} {}` from another directory of the repository",
                    repo::display_path(&layout.binding.root),
                    layout.id,
                    repo::display_path(&root)
                ),
            ));
        }
        layout
    } else {
        let common = root.join(repo::SORREL_DIR);
        let manifest = shared_manifest(&common)?;
        let layout = registered_layout(&common, &manifest, "default")?;
        if layout.binding.root != root {
            return Err(invalid("default workspace moved"));
        }
        layout
    };
    validate_link(&layout)?;
    if current().is_some_and(|old| old != &layout) {
        return Err(invalid("workspace layout changed"));
    }
    let _ = LAYOUT.set(layout);
    Ok(())
}

pub(crate) fn shared_manifest(common: &Path) -> io::Result<Value> {
    canonical_directory(common)?;
    repo::validate_metadata_path(common, Path::new(repo::MANIFEST_FILE))?;
    let manifest = repo::load_manifest_at(&common.join(repo::MANIFEST_FILE))?
        .ok_or_else(|| invalid("missing common workspace manifest"))?;
    if manifest["schemaVersion"] != SHARED_VERSION || manifest["kind"] != "Workspace" {
        return Err(invalid(
            "common directory is not an enabled shared workspace",
        ));
    }
    let repo_id = manifest["repoId"]
        .as_str()
        .filter(|id| repo::valid_component(id))
        .ok_or_else(|| invalid("invalid shared repository identity"))?;
    let _ = repo_id;
    let bindings = bindings(&manifest)?;
    if !bindings.contains_key("default") {
        return Err(invalid("missing default workspace binding"));
    }
    let mut roots: Vec<&Path> = Vec::new();
    let mut lanes = std::collections::BTreeSet::new();
    for (id, binding) in &bindings {
        if !repo::valid_component(id)
            || !repo::valid_component(&binding.lane)
            || !binding.root.is_absolute()
            || !lanes.insert(&binding.lane)
            || roots
                .iter()
                .any(|root| binding.root.starts_with(root) || root.starts_with(&binding.root))
        {
            return Err(invalid(
                "invalid, overlapping, or competing workspace bindings",
            ));
        }
        roots.push(&binding.root);
    }
    if bindings["default"].root.join(repo::SORREL_DIR) != common {
        return Err(invalid("common directory disagrees with default binding"));
    }
    Ok(manifest)
}
fn bindings(manifest: &Value) -> io::Result<BTreeMap<String, Binding>> {
    serde_json::from_value(manifest["workspaces"].clone()).map_err(io::Error::other)
}
/// Every directory of the repository with its id.
pub(crate) fn registered(layout: &Layout) -> io::Result<BTreeMap<String, Binding>> {
    bindings(&shared_manifest(&layout.common)?)
}
pub(crate) fn registered_layout(common: &Path, manifest: &Value, id: &str) -> io::Result<Layout> {
    let binding = bindings(manifest)?
        .remove(id)
        .ok_or_else(|| invalid(UNREGISTERED))?;
    Ok(Layout {
        common: common.to_owned(),
        id: id.to_owned(),
        binding,
        repo_id: manifest["repoId"]
            .as_str()
            .ok_or_else(|| invalid("missing repoId"))?
            .to_owned(),
    })
}
fn canonical_directory(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || fs::canonicalize(path)? != path || !path.is_dir() {
        return Err(invalid(
            "workspace directory is missing, moved, or contains a symlink",
        ));
    }
    Ok(())
}
/// Validate both sides of registration on every publication/recovery. Never recreate a missing root.
pub(crate) fn validate_link(layout: &Layout) -> io::Result<()> {
    canonical_directory(&layout.binding.root)?;
    let local = layout.binding.root.join(repo::SORREL_DIR);
    canonical_directory(&local)?;
    repo::validate_metadata_path(&local, Path::new(repo::MANIFEST_FILE))?;
    let manifest = shared_manifest(&layout.common)?;
    if registered_layout(&layout.common, &manifest, &layout.id)? != *layout {
        return Err(invalid("stale workspace registration"));
    }
    if layout.id != "default" {
        let link: Link = serde_json::from_slice(&fs::read(local.join(repo::MANIFEST_FILE))?)?;
        if link != Link::of(layout) {
            return Err(invalid("invalid or stale workspace link"));
        }
    }
    Ok(())
}

pub fn validate_current_head() -> io::Result<()> {
    if let Some(layout) = current() {
        validate_link(layout)?;
        let local = layout.binding.root.join(repo::SORREL_DIR);
        repo::validate_metadata_path(&local, Path::new(repo::HEAD_FILE))?;
        repo::validate_metadata_path(
            &layout.common,
            &Path::new(repo::HEADS_DIR).join(&layout.binding.lane),
        )?;
        let head = repo::load_head()?.ok_or_else(|| invalid("missing workspace HEAD"))?;
        if head.lane != layout.binding.lane
            || repo::load_lane_head(&head.lane)?.as_deref() != Some(&head.snapshot)
        {
            return Err(invalid("workspace HEAD disagrees with its owned lane"));
        }
    }
    Ok(())
}
pub fn check_head_lane(lane: &str) -> io::Result<()> {
    if let Some(layout) = current() {
        validate_link(layout)?;
        if lane != layout.binding.lane {
            return Err(invalid(
                "workspace is pinned to its owned lane; switching is unavailable",
            ));
        }
    }
    Ok(())
}
pub fn check_lane_writer(lane: &str) -> io::Result<()> {
    if let Some(layout) = current() {
        validate_link(layout)?;
        let manifest = shared_manifest(&layout.common)?;
        if bindings(&manifest)?
            .iter()
            .any(|(id, binding)| binding.lane == lane && id != &layout.id)
        {
            return Err(invalid(
                "lane is owned by another workspace; foreign publication refused",
            ));
        }
    }
    Ok(())
}

/// Apply the same destination protections to every shared restore/publication,
/// including replay on behalf of another registered directory.
pub fn validate_snapshot_secrets(
    layout: &Layout,
    store: &sorrel_core::FileObjectStore,
    snapshot: &sorrel_core::ObjectId,
) -> io::Result<()> {
    let registry = layout.common.join(repo::SECRETS_DIR);
    sorrel_core::validate_workspace_snapshot_secrets(
        store,
        &layout.binding.root,
        snapshot,
        &registry,
    )
    .map_err(io::Error::other)?;
    validate_recorded_secrets(layout, store, snapshot)
}

/// Checks `snapshot` against the registry and its own provider configuration,
/// for a restore that replaces the configuration in the directory.
pub fn validate_recorded_secrets(
    layout: &Layout,
    store: &sorrel_core::FileObjectStore,
    snapshot: &sorrel_core::ObjectId,
) -> io::Result<()> {
    sorrel_core::validate_workspace_snapshot_secrets_at(
        store,
        &layout.binding.root,
        snapshot,
        &layout.common.join(repo::SECRETS_DIR),
    )
    .map_err(io::Error::other)
}

/// No filesystem or manifest changes in preview. Apply backs up original metadata before the format gate changes.
pub fn enable(apply: bool) -> io::Result<Value> {
    if current().is_some() {
        return Err(invalid("workspace sharing is already enabled"));
    }
    let root = fs::canonicalize(std::env::current_dir()?)?;
    let common = root.join(repo::SORREL_DIR);
    canonical_directory(&common)?;
    let mut manifest =
        repo::load_manifest()?.ok_or_else(|| invalid("initialize the workspace first"))?;
    if manifest["kind"] != "Workspace"
        || manifest["repoId"]
            .as_str()
            .is_none_or(|id| !repo::valid_component(id))
    {
        return Err(invalid("invalid standalone repository identity"));
    }
    preflight(&common)?;
    let head: Head = serde_json::from_slice(&fs::read(common.join(repo::HEAD_FILE))?)?;
    if !repo::valid_component(&head.lane) || !repo::valid_digest(&head.snapshot) {
        return Err(invalid("invalid standalone HEAD"));
    }
    let store = sorrel_core::FileObjectStore::open_existing(&common).map_err(io::Error::other)?;
    let snapshot = sorrel_core::parse_object_id_hex(&head.snapshot).map_err(io::Error::other)?;
    sorrel_core::validate_workspace_snapshot_secrets(
        &store,
        &root,
        &snapshot,
        &common.join(repo::SECRETS_DIR),
    )
    .map_err(io::Error::other)?;
    if repo::load_lane_head(&head.lane)?.as_deref() != Some(&head.snapshot) {
        return Err(invalid(
            "HEAD and lane head disagree; explicit repair is required before enabling",
        ));
    }
    let preview = json!({"olderClients": "v0.1.0-alpha.2 and older do not check the workspace version; update every client first", "pinnedLane": head.lane,
        "shared": ["objects", "lane heads", "changes index", "grants", "secret references", "remotes"],
        "local": ["HEAD", "MERGE_STATE", "stat cache", "operations", "checkpoints"],
        "git": "default directory only", "backup": "original mutable metadata, excluding objects, tmp and write.lock",
        "recovery": "an interrupted command is finished or undone by the next one, files included", "format": SHARED_VERSION});
    if !apply {
        return Ok(
            json!({"command":"workspace enable", "mocked":false, "status":"preview", "compatibility":preview}),
        );
    }
    // Backup uses the existing synced-file + directory barrier/atomic-rename primitives.
    let backup = backup_metadata(&common)?;
    manifest["schemaVersion"] = json!(SHARED_VERSION);
    manifest["workspaces"] = json!({"default": Binding { root, lane: head.lane }});
    // Last and only original metadata change: a failed preflight/backup leaves legacy format intact.
    repo::write_json_atomic(&common.join(repo::MANIFEST_FILE), &manifest)?;
    Ok(
        json!({"command":"workspace enable", "mocked":false,"status":"enabled", "backup":backup,"compatibility":preview}),
    )
}

fn metadata_files(root: &Path, relative: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    repo::validate_metadata_path(root, relative)?;
    for entry in fs::read_dir(root.join(relative))? {
        let path = relative.join(entry?.file_name());
        if relative.as_os_str().is_empty()
            && matches!(
                path.to_str(),
                Some("objects" | "tmp" | "write.lock" | "workspace-backups")
            )
        {
            continue;
        }
        repo::validate_metadata_path(root, &path)?;
        let metadata = fs::symlink_metadata(root.join(&path))?;
        if metadata.is_dir() {
            metadata_files(root, &path, out)?;
        } else if metadata.is_file() {
            out.push(path);
        } else {
            return Err(invalid("unsupported mutable metadata file type"));
        }
    }
    Ok(())
}
fn preflight(common: &Path) -> io::Result<()> {
    if repo::merge_in_progress() {
        return Err(invalid("finish or abort the pending merge before enabling"));
    }
    if common.join("metadata-transaction.json").exists() {
        return Err(invalid("recover pending metadata before enabling"));
    }
    if !common.join(repo::HEADS_DIR).is_dir() {
        return Err(invalid("lane heads must exist before enabling"));
    }
    let mut files = Vec::new();
    metadata_files(common, Path::new(""), &mut files)?;
    let store = sorrel_core::FileObjectStore::open_existing(common).map_err(io::Error::other)?;
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(common.join(repo::HEADS_DIR))? {
        let path = entry?.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(repo::valid_component)
        {
            return Err(invalid("invalid lane ref"));
        }
        let relative = Path::new(repo::HEADS_DIR).join(path.file_name().unwrap());
        let value = repo::parse_ref_payload(&relative, &fs::read(path)?)?;
        let id = value["snapshot"]
            .as_str()
            .ok_or_else(|| invalid("invalid lane snapshot"))?;
        snapshots.push(id.to_owned());
    }
    for (_, operation) in repo::load_operations()? {
        for state in [&operation.before, &operation.after] {
            snapshots.extend(state.head.iter().map(|head| head.snapshot.clone()));
            snapshots.extend(state.lane_heads.values().filter_map(Clone::clone));
        }
    }
    for checkpoint in repo::load_checkpoints()? {
        snapshots.push(checkpoint.head.snapshot);
    }
    let index = match fs::read_to_string(common.join(repo::CHANGES_INDEX_FILE)) {
        Ok(index) => index,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    repo::validate_changes_index(common, index.as_bytes())?;
    let mut changes = Vec::new();
    for line in index.lines() {
        let value: Value = serde_json::from_str(line)?;
        snapshots.push(
            value["snapshot"]
                .as_str()
                .ok_or_else(|| invalid("invalid changes index"))?
                .to_owned(),
        );
        changes.push(
            value["change"]
                .as_str()
                .ok_or_else(|| invalid("invalid changes index"))?
                .to_owned(),
        );
    }
    repo::flush_core_references(
        common,
        &snapshots.iter().map(String::as_str).collect::<Vec<_>>(),
        &changes.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    for id in snapshots {
        let id = sorrel_core::parse_object_id_hex(&id).map_err(io::Error::other)?;
        sorrel_core::validate_snapshot_restore(&store, &id).map_err(io::Error::other)?;
    }
    for lane in repo::list_registry_entries(repo::LANES_DIR)? {
        let id = lane["id"]
            .as_str()
            .filter(|id| repo::valid_component(id))
            .ok_or_else(|| invalid("invalid lane registry"))?;
        if !common.join(repo::HEADS_DIR).join(id).is_file() {
            return Err(invalid("lane registry has no authoritative head"));
        }
    }
    Ok(())
}
fn backup_metadata(common: &Path) -> io::Result<PathBuf> {
    archive_metadata(common, common, "With all clients stopped, restore metadata/ over the original .sorrel. This restores pre-enable refs, not later linked-directory work. Keep immutable objects. Do not restore while linked directories are in use.")
}
/// Copies the mutable metadata in `source` below `common`, with digests.
fn archive_metadata(common: &Path, source: &Path, note: &str) -> io::Result<PathBuf> {
    repo::validate_metadata_path(common, Path::new("workspace-backups"))?;
    let parent = common.join("workspace-backups");
    fs::create_dir_all(&parent)?;
    let id = repo::generate_repo_id();
    let staging = parent.join(format!("{id}.incomplete"));
    fs::create_dir(&staging)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staging, fs::Permissions::from_mode(0o700))?;
    }
    let mut files = Vec::new();
    metadata_files(source, Path::new(""), &mut files)?;
    let mut hashes = BTreeMap::new();
    for path in files {
        let bytes = fs::read(source.join(&path))?;
        let destination = staging.join("metadata").join(&path);
        if destination.try_exists()? {
            return Err(io::Error::other(format!(
                "{} differs from another name only in case, and the filesystem of {} cannot keep both; rename one of them first",
                repo::display_path(&source.join(&path)),
                repo::display_path(common)
            )));
        }
        repo::write_bytes_atomic(&destination, &bytes)?;
        hashes.insert(path, sorrel_core::ObjectId::for_bytes(&bytes).to_hex());
    }
    repo::write_json_atomic(
        &staging.join("backup.json"),
        &json!({"version":1, "files":hashes,
        "restore": note}),
    )?;
    sorrel_core::durability::flush_root_ancestors(&staging)?;
    let backup = parent.join(id);
    fs::rename(&staging, &backup)?;
    sorrel_core::durability::flush_directory_chain(&parent, common)?;
    Ok(backup)
}

pub fn list() -> io::Result<Value> {
    let layout = current().ok_or_else(|| {
        invalid("sharing is disabled; run workspace enable for compatibility preview")
    })?;
    let manifest = shared_manifest(&layout.common)?;
    let mut workspaces = serde_json::Map::new();
    for (id, binding) in bindings(&manifest)? {
        let missing = !binding.root.is_dir();
        let mut entry = serde_json::to_value(binding)?;
        entry["missing"] = missing.into();
        workspaces.insert(id, entry);
    }
    Ok(
        json!({"command":"workspace list","mocked":false,"repoId":layout.repo_id,"currentWorkspace":layout.id,"workspaces":workspaces}),
    )
}

/// The canonical path of a directory to create or move to.
pub(crate) fn new_root(destination: &Path) -> io::Result<PathBuf> {
    let name = destination
        .file_name()
        .filter(|name| *name != "." && *name != "..")
        .ok_or_else(|| invalid("destination must be a new directory"))?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let root = fs::canonicalize(parent)?.join(name);
    // The registration is JSON.
    if root.to_str().is_none() {
        return Err(invalid("destination must be valid UTF-8"));
    }
    Ok(root)
}
fn overlaps(workspaces: &BTreeMap<String, Binding>, root: &Path) -> bool {
    workspaces
        .values()
        .any(|binding| root.starts_with(&binding.root) || binding.root.starts_with(root))
}

/// The outer repository would record the files, secrets included, as its own.
pub(crate) fn refuse_nested(root: &Path) -> io::Result<()> {
    match repo::workspace_above(root)? {
        None => Ok(()),
        Some(outer) => Err(io::Error::other(format!(
            "destination is inside another Sorrel workspace, {}, which would record it as ordinary files",
            repo::display_path(&outer)
        ))),
    }
}

/// Whether the directory at `root` was linked to this repository.
fn links_to(layout: &Layout, root: &Path) -> bool {
    fs::read(root.join(repo::SORREL_DIR).join(repo::MANIFEST_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Link>(&bytes).ok())
        .is_some_and(|link| link.repo_id == layout.repo_id && link.common_dir == layout.common)
}

/// Finds the linked directory a user means, which must not be the current one.
fn select_linked(layout: &Layout, manifest: &Value, selector: &str) -> io::Result<Layout> {
    let workspaces = bindings(manifest)?;
    let path = new_root(Path::new(selector)).ok();
    let lane = match repo::resolve_lane(selector) {
        Ok(lane) => Some(lane),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        // Such as a name of several lanes, which could mean one of theirs.
        Err(error) => return Err(error),
    };
    let found: Vec<_> = workspaces
        .iter()
        .filter(|(id, binding)| {
            *id == selector
                || path.as_deref() == Some(&binding.root)
                || lane.as_deref() == Some(&binding.lane)
        })
        .collect();
    let id = match found[..] {
        [(id, _)] => id,
        [] if path.is_some_and(|path| links_to(layout, &path)) => {
            return Err(invalid(UNREGISTERED))
        }
        [] => return Err(invalid(
            "no directory is registered under that id, lane or path; see `sorrel workspace list`",
        )),
        _ => {
            let found: Vec<_> = found
                .iter()
                .map(|(id, binding)| format!("{id} at {}", repo::display_path(&binding.root)))
                .collect();
            return Err(io::Error::other(format!(
                "`{selector}` fits several directories: {}; use the id",
                found.join(", ")
            )));
        }
    };
    if id == "default" {
        return Err(invalid(
            "the default directory holds the common metadata and cannot be moved or removed",
        ));
    }
    if *id == layout.id {
        return Err(invalid(
            "run this from another directory of the repository, such as the default one",
        ));
    }
    registered_layout(&layout.common, manifest, id)
}
fn write_bindings(
    common: &Path,
    manifest: &mut Value,
    workspaces: &BTreeMap<String, Binding>,
) -> io::Result<()> {
    manifest["workspaces"] = serde_json::to_value(workspaces)?;
    repo::write_json_atomic(&common.join(repo::MANIFEST_FILE), manifest)
}

/// Refuses while the directory has work that only exists there.
fn check_recorded(target: &Layout, store: &sorrel_core::FileObjectStore) -> io::Result<()> {
    let root = &target.binding.root;
    let local = root.join(repo::SORREL_DIR);
    if repo::merge_in_progress_at(root)? || crate::restore::is_pending_at(root)? {
        return Err(io::Error::other(format!(
            "an operation is unfinished in {}; run `sorrel status` there",
            repo::display_path(root)
        )));
    }
    let head: Head = serde_json::from_slice(&fs::read(local.join(repo::HEAD_FILE))?)?;
    if repo::load_lane_head(&target.binding.lane)?.as_deref() != Some(&head.snapshot) {
        return Err(invalid("workspace HEAD disagrees with its owned lane"));
    }
    let head = sorrel_core::parse_object_id_hex(&head.snapshot).map_err(io::Error::other)?;
    // The comparison below would not notice content the store has lost.
    sorrel_core::validate_snapshot_restore(store, &head).map_err(io::Error::other)?;
    let preview = crate::preview::StatusPreview::new(store, &target.common.join("tmp"))?;
    let (current, unrecordable) = sorrel_core::preview_workspace_snapshot(
        &preview,
        root,
        Some(&head),
        None,
        sorrel_core::SnapshotOptions::new(target.repo_id.clone()),
        Some(&target.common.join(repo::SECRETS_DIR)),
    )
    .map_err(io::Error::other)?;
    let changed =
        sorrel_core::snapshot_diff(&preview, &head, &current.id).map_err(io::Error::other)?;
    preview.close()?;
    if !changed.is_empty() || !unrecordable.is_empty() {
        return Err(io::Error::other(format!(
            "{} has unrecorded changes; record or discard them there first (see `sorrel status`)",
            repo::display_path(root)
        )));
    }
    Ok(())
}

/// Frees a lane and deletes its directory. Recorded work stays on the lane.
/// Ignored files are only deleted on request; otherwise they stay where they are.
pub fn remove(selector: &str, delete_ignored: bool) -> io::Result<Value> {
    let layout = current().ok_or_else(|| invalid("sharing is disabled"))?;
    validate_link(layout)?;
    let mut manifest = shared_manifest(&layout.common)?;
    let target = select_linked(layout, &manifest, selector)?;
    let root = &target.binding.root;
    let missing =
        matches!(fs::symlink_metadata(root), Err(error) if error.kind() == io::ErrorKind::NotFound);
    let store =
        sorrel_core::FileObjectStore::open_existing(&layout.common).map_err(io::Error::other)?;
    let mut archive = None;
    let mut started = None;
    if !missing {
        let directory = fs::symlink_metadata(root)?;
        validate_link(&target)?;
        started = Some((stamp_now(&root.join(repo::SORREL_DIR))?, directory));
        check_recorded(&target, &store)?;
        if delete_ignored && root.join(".git").try_exists()? {
            return Err(invalid(
                "the directory contains a Git repository; remove `.git` yourself or leave out --delete-ignored",
            ));
        }
        // Even recorded files there belong to more than this workspace.
        if let Some(mount) = mount_below(root)? {
            return Err(io::Error::other(format!(
                "another filesystem or directory is mounted at {}; unmount it first",
                repo::display_path(&mount)
            )));
        }
        archive = Some(archive_metadata(
            &layout.common,
            &root.join(repo::SORREL_DIR),
            "Operation log and checkpoints of a removed linked directory, for reference. The recorded work is on its lane.",
        )?);
    }
    let mut workspaces = bindings(&manifest)?;
    workspaces.remove(&target.id);
    // From here on the directory belongs to nobody, and nothing recorded is only
    // there. An interruption leaves plain files.
    write_bindings(&layout.common, &mut manifest, &workspaces)?;
    let mut left: Vec<PathBuf> = Vec::new();
    if let Some((started, directory)) = started {
        if delete_ignored {
            remove_older(root, &directory, started)
        } else {
            remove_recorded_files(&target, &store)
        }
        .and_then(|()| finish_removal(&target))
        .map(|paths| left = paths)
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "the lane is free, but {} could not be deleted completely: {error}; delete what is left yourself",
                    repo::display_path(root)
                ),
            )
        })?;
    }
    let left: Vec<_> = left.iter().map(|name| name.to_string_lossy()).collect();
    Ok(
        json!({"command":"workspace remove","mocked":false,"status":"removed",
        "workspaceId":target.id,"lane":target.binding.lane,"path":root,"wasMissing":missing,
        "leftInPlace":left,"metadataArchive":archive}),
    )
}

/// When a file last changed. On Unix that includes being moved or copied here.
#[cfg(unix)]
type Stamp = (i64, i64);
#[cfg(not(unix))]
type Stamp = std::time::SystemTime;

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)]
fn stamp(metadata: &fs::Metadata) -> io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    Ok((metadata.ctime(), metadata.ctime_nsec()))
}
#[cfg(not(unix))]
fn stamp(metadata: &fs::Metadata) -> io::Result<Stamp> {
    let modified = metadata.modified()?;
    Ok(metadata
        .created()
        .map_or(modified, |created| created.max(modified)))
}

/// The present by the clock and precision of the filesystem that holds `local`.
fn stamp_now(local: &Path) -> io::Result<Stamp> {
    // Files written just before must get an older stamp.
    std::thread::sleep(std::time::Duration::from_millis(20));
    stamp(
        &tempfile::NamedTempFile::new_in(local)?
            .as_file()
            .metadata()?,
    )
}

/// Whether both describe the same file or directory, as far as can be told.
#[cfg(unix)]
fn same(one: &fs::Metadata, other: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (one.dev(), one.ino()) == (other.dev(), other.ino())
}
#[cfg(not(unix))]
fn same(one: &fs::Metadata, other: &fs::Metadata) -> bool {
    one.created().ok() == other.created().ok()
}

/// Whether `now` describes the file that `then` did, unchanged.
fn unchanged(then: &fs::Metadata, now: &fs::Metadata) -> io::Result<bool> {
    if !same(then, now) {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Deleting another name of the file changes its stamp.
        if (then.is_dir() || then.nlink() == 1) && stamp(then)? != stamp(now)? {
            return Ok(false);
        }
    }
    Ok(then.modified()? == now.modified()? && then.len() == now.len())
}

/// Something mounted at or below `root`, which is not part of the workspace.
#[cfg(target_os = "linux")]
fn mount_below(root: &Path) -> io::Result<Option<PathBuf>> {
    // Also names directories of the same filesystem, unlike device numbers.
    Ok(mounts(&fs::read("/proc/self/mountinfo")?).find(|mount| mount.starts_with(root)))
}
#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)]
fn mount_below(_: &Path) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

/// The mount points in a `mountinfo` file, see proc(5).
#[cfg(target_os = "linux")]
fn mounts(info: &[u8]) -> impl Iterator<Item = PathBuf> + '_ {
    use std::os::unix::ffi::OsStringExt;
    info.split(|&byte| byte == b'\n').filter_map(|line| {
        let mut escaped = line.split(|&byte| byte == b' ').nth(4)?;
        let mut path = Vec::new();
        while let [first, rest @ ..] = escaped {
            // Spaces and the like are written as `\040`.
            let code = (*first == b'\\')
                .then(|| std::str::from_utf8(rest.get(..3)?).ok())
                .flatten()
                .and_then(|digits| u8::from_str_radix(digits, 8).ok());
            path.push(code.unwrap_or(*first));
            escaped = &rest[if code.is_some() { 3 } else { 0 }..];
        }
        Some(std::ffi::OsString::from_vec(path).into())
    })
}

/// Whether the directory is on the filesystem of `root`.
#[cfg(unix)]
fn on_same_filesystem(root: &fs::Metadata, directory: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    root.dev() == directory.dev()
}
#[cfg(not(unix))]
fn on_same_filesystem(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    true
}

/// Deletes everything below `root` that is older than `started`. A directory
/// that is newer was moved here, or something was added to it; it stays whole.
/// So does another filesystem. `expected` describes the directory checked before.
fn remove_older(root: &Path, expected: &fs::Metadata, started: Stamp) -> io::Result<()> {
    let found = fs::symlink_metadata(root)?;
    if !same(expected, &found) {
        return Err(invalid("another directory took its place meanwhile"));
    }
    let mut directories = vec![(root.to_owned(), found)];
    let mut files = Vec::new();
    let mut next = 0;
    // Look first: deleting one name of a file changes the stamp of the others.
    while let Some((directory, seen)) = directories.get(next).cloned() {
        next += 1;
        // Another directory may have taken its place while others were read.
        if !unchanged(&seen, &fs::symlink_metadata(&directory)?)? {
            continue;
        }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            // The metadata goes last, because it tells whose directory this is.
            if stamp(&metadata)? >= started || entry.path() == root.join(repo::SORREL_DIR) {
                continue;
            }
            if metadata.is_dir() {
                if on_same_filesystem(expected, &metadata) {
                    directories.push((entry.path(), metadata));
                }
            } else {
                files.push((entry.path(), metadata));
            }
        }
    }
    for (path, metadata) in files {
        match fs::symlink_metadata(&path) {
            Ok(now) if unchanged(&metadata, &now)? => fs::remove_file(path)?,
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    for (directory, _) in directories.iter().skip(1).rev() {
        // Something newer in it keeps it.
        if fs::read_dir(directory).is_ok_and(|mut entries| entries.next().is_none()) {
            fs::remove_dir(directory)?;
        }
    }
    Ok(())
}

/// Deletes the metadata and, if nothing else is left, `root`. Returns the
/// top-level names that remain.
fn finish_removal(target: &Layout) -> io::Result<Vec<PathBuf>> {
    let root = &target.binding.root;
    if !is_directory_of(target, root) {
        return Err(invalid("another directory took its place meanwhile"));
    }
    fs::remove_dir_all(root.join(repo::SORREL_DIR))?;
    let mut left = fs::read_dir(root)?
        .map(|entry| Ok(PathBuf::from(entry?.file_name())))
        .collect::<io::Result<Vec<_>>>()?;
    left.sort();
    if left.is_empty() {
        fs::remove_dir(root)?;
    }
    Ok(left)
}

/// Deletes the files that are recorded, and no others.
fn remove_recorded_files(target: &Layout, store: &sorrel_core::FileObjectStore) -> io::Result<()> {
    let root = &target.binding.root;
    let head = repo::load_lane_head(&target.binding.lane)?
        .ok_or_else(|| invalid("lane has no recorded head"))?;
    let head = sorrel_core::parse_object_id_hex(&head).map_err(io::Error::other)?;
    // As if a restore of the recorded files were undone where nothing stood
    // before. That keeps everything else.
    let originals = sorrel_core::validate_snapshot_restore(store, &head)
        .map_err(io::Error::other)?
        .into_iter()
        .map(|path| (path, sorrel_core::Original::Missing))
        .collect();
    let scratch = target.common.join("tmp");
    sorrel_core::undo_restore(
        store,
        root,
        &originals,
        &head,
        &BTreeMap::new(),
        &scratch,
        &scratch,
    )
    .map_err(io::Error::other)?;
    Ok(())
}

/// Whether the directory at `root` belongs to `target`, wherever it is.
fn is_directory_of(target: &Layout, root: &Path) -> bool {
    fs::read(root.join(repo::SORREL_DIR).join(repo::MANIFEST_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Link>(&bytes).ok())
        .is_some_and(|link| link == Link::of(target))
}

/// Moves a linked directory, or registers the place it was already moved to.
pub fn move_to(selector: &str, destination: &Path) -> io::Result<Value> {
    let layout = current().ok_or_else(|| invalid("sharing is disabled"))?;
    validate_link(layout)?;
    let mut manifest = shared_manifest(&layout.common)?;
    let target = select_linked(layout, &manifest, selector)?;
    let old = &target.binding.root;
    let root = new_root(destination)?;
    let mut workspaces = bindings(&manifest)?;
    workspaces.remove(&target.id);
    if overlaps(&workspaces, &root) {
        return Err(invalid("destination overlaps a registered workspace"));
    }
    refuse_nested(&root)?;
    let exists = |path: &Path| fs::symlink_metadata(path).is_ok();
    let moved_by_hand = !exists(old) && exists(&root);
    if moved_by_hand {
        if !is_directory_of(&target, &root) {
            return Err(invalid(
                "the directory at the destination is not that workspace",
            ));
        }
        canonical_directory(&root)?;
        canonical_directory(&root.join(repo::SORREL_DIR))?;
        repo::validate_metadata_path(&root.join(repo::SORREL_DIR), Path::new(repo::MANIFEST_FILE))?;
        // Where these led before the move is unknown.
        if let Some(name) = sorrel_core::PROVIDER_CONFIGS
            .iter()
            .find(|name| root.join(name).is_symlink())
        {
            return Err(io::Error::other(format!(
                "{name} is a link, so it is not clear which secrets it protected; move the directory back and use this command, or replace the link with the file",
            )));
        }
    } else {
        validate_link(&target)?;
        if exists(&root) || root.starts_with(old) {
            return Err(invalid(
                "destination exists or is inside the directory to move",
            ));
        }
    }
    let head = repo::load_lane_head(&target.binding.lane)?
        .ok_or_else(|| invalid("lane has no recorded head"))?;
    sorrel_core::validate_workspace_snapshot_secrets_at(
        &sorrel_core::FileObjectStore::open_existing(&layout.common).map_err(io::Error::other)?,
        &root,
        &sorrel_core::parse_object_id_hex(&head).map_err(io::Error::other)?,
        &layout.common.join(repo::SECRETS_DIR),
    )
    .map_err(io::Error::other)?;

    let registry = layout.common.join(repo::SECRETS_DIR);
    let from = if moved_by_hand { &root } else { old };
    if crate::restore::is_pending_at(from)? {
        // The files, provider configuration included, are not the final ones.
        return Err(io::Error::other(format!(
            "a command was interrupted while it changed files there; {}run `sorrel status` in {} before you move it",
            if moved_by_hand { "move the directory back and " } else { "" },
            repo::display_path(old)
        )));
    }
    let protected =
        sorrel_core::secret_provider_paths(from, old, &registry).map_err(io::Error::other)?;
    if !moved_by_hand {
        fs::rename(old, &root).map_err(|error| {
            if error.kind() == io::ErrorKind::CrossesDevices {
                io::Error::new(
                    error.kind(),
                    "the destination is on another filesystem; move the directory with your own tools, then run this command again",
                )
            } else {
                error
            }
        })?;
    }
    // Looked up at the new place, because links and paths may lead elsewhere now.
    let checked = sorrel_core::secret_provider_paths(&root, &root, &registry)
        .map_err(io::Error::other)
        .and_then(|now| {
            let exposed = protected
                .iter()
                .find(|path| !now.iter().any(|protected| path.starts_with(protected)));
            exposed.map_or(Ok(()), |path| {
                Err(io::Error::other(format!(
                    "{} is protected as a secret by a provider path that would no longer lead to it at the new place; name it relative to the directory first",
                    repo::display_path(path)
                )))
            })
        });
    if let Err(error) = checked {
        if !moved_by_hand {
            fs::rename(&root, old)?;
        }
        return Err(error);
    }
    // If this fails, the same command registers the moved directory.
    let binding = Binding {
        root: root.clone(),
        lane: target.binding.lane.clone(),
    };
    workspaces.insert(target.id.clone(), binding);
    write_bindings(&layout.common, &mut manifest, &workspaces)?;
    Ok(
        json!({"command":"workspace move","mocked":false,"status":"moved",
        "workspaceId":target.id,"lane":target.binding.lane,"from":old,"path":root,
        "alreadyMoved":moved_by_hand}),
    )
}
pub fn add(lane: &str, destination: &Path) -> io::Result<Value> {
    let layout = current().ok_or_else(|| {
        invalid("sharing is disabled; run workspace enable then workspace enable --apply")
    })?;
    validate_link(layout)?;
    let mut manifest = shared_manifest(&layout.common)?;
    let mut workspaces = bindings(&manifest)?;
    if !repo::valid_component(lane) || !repo::lane_exists(lane) {
        return Err(invalid("lane does not exist"));
    }
    if workspaces.values().any(|binding| binding.lane == lane) {
        return Err(invalid("lane is already owned by a workspace"));
    }
    let root = new_root(destination)?;
    if fs::symlink_metadata(&root).is_ok() || overlaps(&workspaces, &root) {
        return Err(invalid(
            "destination exists or overlaps a registered workspace",
        ));
    }
    refuse_nested(&root)?;
    let snapshot =
        repo::load_lane_head(lane)?.ok_or_else(|| invalid("lane has no recorded head"))?;
    let id = sorrel_core::parse_object_id_hex(&snapshot).map_err(io::Error::other)?;
    let store =
        sorrel_core::FileObjectStore::open_existing(&layout.common).map_err(io::Error::other)?;
    sorrel_core::validate_snapshot_restore(&store, &id).map_err(io::Error::other)?;
    sorrel_core::validate_workspace_snapshot_secrets(
        &store,
        &layout.binding.root,
        &id,
        &repo::registry_dir(repo::SECRETS_DIR),
    )
    .map_err(io::Error::other)?;
    sorrel_core::validate_workspace_snapshot_secrets_at(
        &store,
        &root,
        &id,
        &repo::registry_dir(repo::SECRETS_DIR),
    )
    .map_err(io::Error::other)?;
    repo::flush_core_references(&layout.common, &[&snapshot], &[])?;
    let workspace_id = repo::generate_repo_id().replace("repo_", "workspace_");
    // Registration is last. Interrupted creation leaves an explicitly unregistered directory.
    fs::create_dir(&root)?;
    let local = root.join(repo::SORREL_DIR);
    fs::create_dir(&local)?;
    fs::create_dir(local.join("tmp"))?;
    let link = Link {
        schema_version: LINK_VERSION.to_owned(),
        repo_id: layout.repo_id.clone(),
        workspace_id: workspace_id.clone(),
        common_dir: layout.common.clone(),
    };
    repo::write_json_atomic(
        &local.join(repo::MANIFEST_FILE),
        &serde_json::to_value(link)?,
    )?;
    sorrel_core::restore_snapshot_to_directory(&store, &id, &root).map_err(io::Error::other)?;
    repo::write_json_atomic(
        &local.join(repo::HEAD_FILE),
        &serde_json::to_value(Head {
            lane: lane.to_owned(),
            snapshot,
        })?,
    )?;
    sorrel_core::durability::flush_root_ancestors(&local)?;
    workspaces.insert(
        workspace_id.clone(),
        Binding {
            root: root.clone(),
            lane: lane.to_owned(),
        },
    );
    write_bindings(&layout.common, &mut manifest, &workspaces)?;
    Ok(
        json!({"command":"workspace add","mocked":false,"status":"created","workspaceId":workspace_id,"lane":lane,"path":root}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn mount_points_are_read_with_their_escapes() {
        let info =
            b"36 35 98:0 /mnt1 /w/my\\040data rw - ext3 /dev/root rw\n\n37 35 98:0 / /x\\1 rw\n";
        let found: Vec<_> = mounts(info).collect();
        assert_eq!(found, [Path::new("/w/my data"), Path::new("/x\\1")]);
        assert!(mount_below(Path::new("/")).unwrap().is_some());
    }

    #[test]
    fn removal_keeps_what_appears_after_it_started() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("build/deep")).unwrap();
        fs::write(root.join("build/deep/old"), "old").unwrap();
        fs::write(root.join("edited"), "old").unwrap();
        #[cfg(unix)]
        fs::hard_link(root.join("build/deep/old"), root.join("same")).unwrap();
        // Older files that are moved in later, on their own or in a directory.
        let moved = temp.path().join("moved");
        fs::create_dir(&moved).unwrap();
        fs::write(moved.join("file"), "old").unwrap();
        let started = stamp_now(temp.path()).unwrap();
        fs::write(root.join("edited"), "new").unwrap();
        #[cfg(unix)]
        fs::rename(&moved, root.join("build/moved")).unwrap();
        #[cfg(not(unix))]
        fs::write(root.join("build/new"), "new").unwrap();
        let directory = fs::symlink_metadata(&root).unwrap();
        remove_older(&root, &directory, started).unwrap();
        #[cfg(unix)]
        assert!(root.join("build/moved/file").exists() && !root.join("same").exists());
        assert!(root.join("edited").exists());

        fs::remove_dir_all(root.join("build")).unwrap();
        let started = stamp_now(temp.path()).unwrap();
        remove_older(&root, &directory, started).unwrap();
        assert!(fs::read_dir(&root).unwrap().next().is_none());

        // Another directory in its place keeps its files.
        #[cfg(unix)]
        {
            let other = temp.path().join("other");
            fs::create_dir(&other).unwrap();
            fs::write(other.join("file"), "old").unwrap();
            let started = stamp_now(temp.path()).unwrap();
            remove_older(&other, &directory, started).unwrap_err();
            assert!(other.join("file").exists());
        }

        // Another repository in its place keeps its metadata.
        let target = Layout {
            common: temp.path().to_owned(),
            binding: Binding {
                root: root.clone(),
                lane: "lane_main".to_owned(),
            },
            id: "workspace_1".to_owned(),
            repo_id: "repo_1".to_owned(),
        };
        fs::create_dir(root.join(repo::SORREL_DIR)).unwrap();
        fs::write(root.join(".sorrel/manifest.json"), "{}").unwrap();
        finish_removal(&target).unwrap_err();
        assert!(root.join(".sorrel/manifest.json").exists());
    }
}
