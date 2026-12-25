//! File selection for local workspaces, shared by the CLI and Rust SDK.
//! Low-level directory materialization remains available for importing arbitrary trees.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use serde::Serialize;
use serde_json::Value;

use crate::{
    read_snapshot, read_tree, snapshot::write_tree_from_dir, write_snapshot, write_tree, EntryMode,
    EntryType, ObjectId, ObjectKind, ObjectRef, ObjectStore, Snapshot, SnapshotError,
    SnapshotOptions, SnapshotResult, StatCache, Tree, TreeEntry,
};

/// Snapshots a workspace with its nested `.gitignore` and `.sorrelignore` rules.
///
/// Regular files in `baseline` remain tracked even when newly ignored. Secret-provider
/// paths are always protected; a tracked secret causes an error before any objects
/// are written. `.env.example` and `.env.<name>.example` are regular files unless
/// configured as a provider.
pub fn materialize_workspace_snapshot(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    baseline: Option<&ObjectId>,
    stat_cache: Option<&mut StatCache>,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    materialize_workspace_snapshot_with_registry(store, root, baseline, stat_cache, options, None)
}

/// Uses the supplied shared SecretRef registry in addition to local provider configuration.
pub fn materialize_workspace_snapshot_with_registry(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    baseline: Option<&ObjectId>,
    stat_cache: Option<&mut StatCache>,
    options: SnapshotOptions,
    secret_registry: Option<&Path>,
) -> SnapshotResult<Snapshot> {
    let (snapshot, unrecordable) =
        preview_workspace_snapshot(store, root, baseline, stat_cache, options, secret_registry)?;
    refuse_unrecordable(unrecordable)?;
    Ok(snapshot)
}

fn refuse_unrecordable(paths: Vec<crate::UnrecordablePath>) -> SnapshotResult<()> {
    if paths.is_empty() {
        Ok(())
    } else {
        Err(SnapshotError::Unrecordable { paths })
    }
}

/// Like [`materialize_workspace_snapshot_with_registry`], for showing the state
/// of a workspace: paths a snapshot cannot represent are left out and returned
/// instead of failing. Do not record the result as the workspace's content.
pub fn preview_workspace_snapshot(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    baseline: Option<&ObjectId>,
    stat_cache: Option<&mut StatCache>,
    options: SnapshotOptions,
    secret_registry: Option<&Path>,
) -> SnapshotResult<(Snapshot, Vec<crate::UnrecordablePath>)> {
    let root = root.as_ref();
    let mut selection =
        WorkspaceSelection::load_with_registry(store, root, baseline, secret_registry)?;
    selection.validate_tracked_paths()?;
    let excluded = [".sorrel", ".git"].map(std::ffi::OsString::from).into();
    let mut paths_seen = BTreeSet::new();
    let mut stat_cache = stat_cache;
    let tree = write_tree_from_dir(
        store,
        root,
        Path::new(""),
        &excluded,
        stat_cache.as_deref_mut(),
        Some(&mut paths_seen),
        Some(&mut selection),
    )?;
    if let Some(cache) = stat_cache {
        cache.retain(&paths_seen);
    }
    let snapshot = write_snapshot(store, tree.id, options)?;
    Ok((snapshot, selection.unrecordable))
}

/// Records literal files or directory subtrees over `baseline`, preserving every
/// unselected entry. Empty `paths` retains full-workspace semantics. Selectors
/// are normalized and validated before writing objects; ignored, protected,
/// metadata, unknown, and symlink paths are rejected. Select the replaced path
/// itself for a file/directory transition, rather than only a descendant.
/// Working files are never changed. Cache entries describe observed file bytes,
/// not the resulting snapshot; unvisited entries are dropped conservatively.
pub fn materialize_workspace_snapshot_paths(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    baseline: &ObjectId,
    paths: &[PathBuf],
    stat_cache: Option<&mut StatCache>,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    materialize_workspace_snapshot_paths_with_registry(
        store, root, baseline, paths, stat_cache, options, None,
    )
}

/// Uses the supplied shared SecretRef registry in addition to local provider configuration.
pub fn materialize_workspace_snapshot_paths_with_registry(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    baseline: &ObjectId,
    paths: &[PathBuf],
    stat_cache: Option<&mut StatCache>,
    options: SnapshotOptions,
    secret_registry: Option<&Path>,
) -> SnapshotResult<Snapshot> {
    if paths.is_empty() {
        return materialize_workspace_snapshot_with_registry(
            store,
            root,
            Some(baseline),
            stat_cache,
            options,
            secret_registry,
        );
    }
    let root = root.as_ref();
    let mut selection =
        WorkspaceSelection::load_with_registry(store, root, Some(baseline), secret_registry)?;
    for name in PROVIDER_CONFIGS {
        // Unless selected too, it stays recorded with the secrets it names.
        let is_selected = |path: &PathBuf| {
            normalize_selector(path).is_ok_and(|path| Path::new(name).starts_with(path))
        };
        if !paths.iter().any(is_selected) {
            selection.add_recorded_provider_config(store, baseline, name)?;
        }
    }
    selection.validate_tracked_paths()?;
    let mut selectors = BTreeSet::new();
    for path in paths {
        let explanation = explain_path(&mut selection, path)?;
        let relative = normalize_selector(path)?;
        let tracked = selection
            .tracked
            .iter()
            .any(|path| path.starts_with(&relative))
            || selection.tracked_directories.contains(&relative);
        if path.as_os_str().is_empty()
            || !explanation.included
            || explanation.ignored
            || (explanation.exists != Some(true) && !tracked)
        {
            return Err(config_error(path, "selector must name a visible file/directory or tracked deletion; ignored, protected, metadata and unsupported paths cannot be selected"));
        }
        selectors.insert(relative);
    }
    // Selecting a descendant must not silently replace an unselected tracked file.
    for path in &selectors {
        for ancestor in path.ancestors().skip(1) {
            if selection.tracked.contains(ancestor)
                && !selectors
                    .iter()
                    .any(|selected| ancestor.starts_with(selected))
            {
                return Err(config_error(
                    path,
                    "file/directory replacement requires selecting the replaced path",
                ));
            }
        }
    }
    selection.selectors = Some(selectors);
    let excluded = [".sorrel", ".git"].map(std::ffi::OsString::from).into();
    let mut paths_seen = BTreeSet::new();
    let mut stat_cache = stat_cache;
    let current = write_tree_from_dir(
        store,
        root,
        Path::new(""),
        &excluded,
        stat_cache.as_deref_mut(),
        Some(&mut paths_seen),
        Some(&mut selection),
    )?;
    refuse_unrecordable(std::mem::take(&mut selection.unrecordable))?;
    let base = read_snapshot(store, baseline)?;
    let tree = overlay_selected_tree(
        store,
        read_tree(store, &base.root_tree.id)?.entries,
        current.entries,
        selection.selectors.as_ref().unwrap(),
    )?;
    let snapshot = write_snapshot(store, tree.id, options)?;
    if let Some(cache) = stat_cache {
        cache.retain(&paths_seen);
    }
    Ok(snapshot)
}

/// Validate recorded paths against local configuration and a shared SecretRef registry
/// before restoring a new checkout. Reads configuration and tree metadata, never working file contents.
pub fn validate_workspace_snapshot_secrets(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    snapshot: &ObjectId,
    secret_registry: &Path,
) -> SnapshotResult<()> {
    WorkspaceSelection::load_with_registry(
        store,
        root.as_ref(),
        Some(snapshot),
        Some(secret_registry),
    )?
    .validate_tracked_paths()
}

/// Like [`validate_workspace_snapshot_secrets`], for `paths` of a snapshot that
/// are copied elsewhere. What the snapshot itself names as protected counts too.
pub fn validate_copied_paths_secrets(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    snapshot: &ObjectId,
    paths: &BTreeSet<PathBuf>,
    secret_registry: &Path,
) -> SnapshotResult<()> {
    copied_paths_selection(store, root, snapshot, paths, secret_registry).map(drop)
}

fn copied_paths_selection(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    snapshot: &ObjectId,
    paths: &BTreeSet<PathBuf>,
    secret_registry: &Path,
) -> SnapshotResult<WorkspaceSelection> {
    let mut selection =
        WorkspaceSelection::load_with_registry(store, root.as_ref(), None, Some(secret_registry))?;
    for name in PROVIDER_CONFIGS {
        selection.add_recorded_provider_config(store, snapshot, name)?;
    }
    selection.tracked.clone_from(paths);
    selection.validate_tracked_paths()?;
    Ok(selection)
}

/// Like [`validate_workspace_snapshot_secrets`], for undoing a merge, which
/// removes files of the tentative `snapshot`. The merge may have changed the
/// provider configuration, so what `recorded`, the snapshot to return to, names
/// as protected counts as well. `conflicted` holds the content with conflict
/// markers the merge wrote. While a configuration is still exactly that, it says
/// nothing by itself, and what `incoming` names counts instead. Any other must
/// be readable, since it could hide a protected file. Only files that exist can
/// be lost; the others do not matter.
pub fn validate_workspace_snapshot_secrets_during_merge(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    snapshot: &ObjectId,
    secret_registry: &Path,
    recorded: &ObjectId,
    incoming: &ObjectId,
    conflicted: &BTreeMap<PathBuf, Vec<u8>>,
) -> SnapshotResult<()> {
    let root = root.as_ref();
    let root = fs::canonicalize(root).map_err(|error| config_io(root, error))?;
    let mut selection = WorkspaceSelection::empty(&root);
    for name in PROVIDER_CONFIGS {
        if let Some(bytes) = read_optional(&root.join(name))? {
            // Not even a successful parse means anything with markers in it.
            if conflicted.get(Path::new(name)) == Some(&bytes) {
                selection.add_recorded_provider_config(store, incoming, name)?;
            } else {
                selection.add_provider_config(Path::new(name), &bytes)?;
            }
        }
        selection.add_recorded_provider_config(store, recorded, name)?;
    }
    selection.load_provider_registry(secret_registry)?;
    let tree = read_snapshot(store, snapshot)?.root_tree.id;
    collect_tracked(
        store,
        &tree,
        &mut selection.tracked,
        &mut selection.tracked_directories,
        &mut selection.executable,
    )?;
    selection
        .tracked
        .retain(|path| fs::symlink_metadata(root.join(path)).is_ok());
    selection.validate_tracked_paths()
}

/// Check a prospective checkout's recorded configuration and shared provider paths
/// in destination coordinates, without creating the directory or copying file values.
/// `destination` must be an absolute normalized path with an existing canonical parent.
pub fn validate_workspace_snapshot_secrets_at(
    store: &impl ObjectStore,
    destination: &Path,
    snapshot: &ObjectId,
    secret_registry: &Path,
) -> SnapshotResult<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| config_error(destination, "missing destination parent"))?;
    if !destination.is_absolute()
        || normalize(destination) != destination
        || fs::canonicalize(parent).map_err(|e| config_io(parent, e))? != parent
    {
        return Err(config_error(
            destination,
            "destination must have a canonical parent",
        ));
    }
    let mut selection = WorkspaceSelection::empty(destination);
    selection.load_provider_registry(secret_registry)?;
    let snapshot = read_snapshot(store, snapshot)?;
    collect_tracked(
        store,
        &snapshot.root_tree.id,
        &mut selection.tracked,
        &mut selection.tracked_directories,
        &mut selection.executable,
    )?;
    for entry in read_tree(store, &snapshot.root_tree.id)?.entries {
        if matches!(
            entry.path.to_str(),
            Some(name) if PROVIDER_CONFIGS.contains(&name)
        ) {
            if entry.entry_type != EntryType::File {
                return Err(config_error(
                    &entry.path,
                    "provider configuration must be a regular file",
                ));
            }
            let blob = crate::read_blob(store, &entry.object.id)?;
            selection.add_provider_config(&entry.path, &blob.content)?;
        }
    }
    selection.validate_tracked_paths()
}

/// Paths that secret providers name in a directory, relative to it and in lower
/// case. The configuration is read from `files`, and paths are resolved as if
/// that directory were at the canonical path `at`. Names that are protected
/// everywhere, such as `.env`, are left out.
pub fn secret_provider_paths(
    files: &Path,
    at: &Path,
    secret_registry: &Path,
) -> SnapshotResult<BTreeSet<PathBuf>> {
    let mut selection = WorkspaceSelection::empty(at);
    selection.files = Some(files.to_owned());
    selection.load_provider_registry(secret_registry)?;
    for name in PROVIDER_CONFIGS {
        if let Some(bytes) = read_optional(&files.join(name))? {
            selection.add_provider_config(Path::new(name), &bytes)?;
        }
    }
    let mut paths = selection.protected;
    paths.retain(|path| !is_protected_environment_path(path));
    Ok(paths)
}

/// Records files or directories as `current` has them over `base`, and nothing
/// else. `observed` holds `current` and is only read apart from trees, so it can
/// be a preview; what the result needs is copied from there to `store`.
pub fn record_selected_paths(
    store: &impl ObjectStore,
    observed: &impl ObjectStore,
    base: &ObjectId,
    current: &ObjectId,
    selectors: &BTreeSet<PathBuf>,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    let entries = |snapshot| -> SnapshotResult<Vec<TreeEntry>> {
        let root = read_snapshot(observed, snapshot)?.root_tree.id;
        Ok(read_tree(observed, &root)?.entries)
    };
    let selected = select_entries(observed, entries(current)?, selectors)?;
    let tree = overlay_selected_tree(observed, entries(base)?, selected, selectors)?;
    copy_tree(observed, store, &tree.id)?;
    write_snapshot(store, tree.id, options)
}

/// Records what a directory with a copy of only the `files` of `base` holds now,
/// over `base`. The configuration of the workspace at `root` says what is ignored
/// or protected, since the copy need not have it. `excluded` are names at the top
/// of the directory that do not belong to the copy. Use a preview as `store`, and
/// [`copy_snapshot`] once the result is good: this writes contents before all is
/// checked.
#[allow(clippy::too_many_arguments)]
pub fn record_copied_files(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    base: &ObjectId,
    files: &BTreeSet<PathBuf>,
    directory: &Path,
    excluded: &[&str],
    secret_registry: &Path,
    options: SnapshotOptions,
) -> SnapshotResult<Snapshot> {
    let mut recorded = BTreeSet::new();
    let mut recorded_directories = BTreeSet::new();
    let tree = read_snapshot(store, base)?.root_tree.id;
    let mut executable = BTreeSet::new();
    collect_tracked(
        store,
        &tree,
        &mut recorded,
        &mut recorded_directories,
        &mut executable,
    )?;
    if let Some(path) = files.difference(&recorded).next() {
        return Err(SnapshotError::InvalidPath { path: path.clone() });
    }
    let mut selection = copied_paths_selection(store, &root, base, files, secret_registry)?;
    // Both the workspace and the copy may name secrets that are in the copy.
    let canonical = fs::canonicalize(directory).map_err(|error| config_io(directory, error))?;
    let root = fs::canonicalize(&root).map_err(|error| config_io(root.as_ref(), error))?;
    let lowercase = PathBuf::from(canonical.to_string_lossy().to_ascii_lowercase());
    let from_workspace = selection
        .protected_elsewhere
        .iter()
        .filter_map(|path| path.strip_prefix(&lowercase).ok().map(Path::to_owned));
    let mut in_copy: BTreeSet<_> = from_workspace.collect();
    for name in PROVIDER_CONFIGS {
        // A link could lead to a secret, which an error would quote.
        let path = directory.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(config_error(&path, "must be a regular file"));
        }
    }
    // What the copy names may be meant for either place.
    for at in [&canonical, &root] {
        in_copy.extend(secret_provider_paths(directory, at, secret_registry)?);
    }
    selection.protected.extend(in_copy);
    selection.validate_tracked_paths()?;
    selection.executable = executable;
    let excluded = [".sorrel", ".git"]
        .iter()
        .chain(excluded)
        .map(std::ffi::OsString::from)
        .collect();
    let tree = write_tree_from_dir(
        store,
        directory,
        Path::new(""),
        &excluded,
        None,
        None,
        Some(&mut selection),
    )?;
    refuse_unrecordable(std::mem::take(&mut selection.unrecordable))?;
    let mut found = BTreeSet::new();
    let mut found_directories = BTreeSet::new();
    collect_tracked(
        store,
        &tree.id,
        &mut found,
        &mut found_directories,
        &mut BTreeSet::new(),
    )?;
    let new_directories = found_directories.difference(&recorded_directories);
    // A directory is gone if the copy had all that is in it.
    let had: BTreeSet<_> = files.iter().flat_map(|path| path.ancestors()).collect();
    let is_gone = |directory: &Path| {
        !directory.as_os_str().is_empty()
            && !found_directories.contains(directory)
            && recorded
                .iter()
                .chain(&recorded_directories)
                .all(|path| !path.starts_with(directory) || had.contains(path.as_path()))
    };
    for path in found.difference(files).chain(new_directories.clone()) {
        // Whoever made it could not know what it replaces.
        let replaces = (recorded_directories.contains(path) && !is_gone(path))
            || path
                .ancestors()
                .any(|path| recorded.contains(path) && !files.contains(path));
        if replaces {
            return Err(config_error(
                path,
                "is new in the copy, but the snapshot it was made from has something else there; give it another name",
            ));
        }
    }
    let selectors = files
        .union(&found)
        .chain(new_directories)
        .cloned()
        .chain(
            had.iter()
                .filter(|path| is_gone(path))
                .map(|path| path.to_path_buf()),
        )
        .collect();
    let current = write_snapshot(store, tree.id, options.clone())?.id;
    let result = record_selected_paths(store, store, base, &current, &selectors, options)?;
    // Configuration from the copy can name files that the copy does not have.
    validate_workspace_snapshot_secrets_at(store, &root, &result.id, secret_registry)?;
    Ok(result)
}

fn select_entries(
    store: &impl ObjectStore,
    entries: Vec<TreeEntry>,
    selectors: &BTreeSet<PathBuf>,
) -> SnapshotResult<Vec<TreeEntry>> {
    let mut selected = Vec::new();
    for mut entry in entries {
        if selectors.iter().any(|path| entry.path.starts_with(path)) {
            selected.push(entry);
        } else if entry.entry_type == EntryType::Directory
            && selectors.iter().any(|path| path.starts_with(&entry.path))
        {
            let children = read_tree(store, &entry.object.id)?.entries;
            let children = select_entries(store, children, selectors)?;
            if !children.is_empty() {
                entry.object.id = write_tree(store, children)?.id;
                selected.push(entry);
            }
        }
    }
    Ok(selected)
}

/// Copies a snapshot whose parents `to` has.
pub fn copy_snapshot(
    from: &impl ObjectStore,
    to: &impl ObjectStore,
    snapshot: &ObjectId,
) -> SnapshotResult<()> {
    copy_tree(from, to, &read_snapshot(from, snapshot)?.root_tree.id)?;
    to.write(&from.read(snapshot)?)?;
    Ok(())
}

/// Copies a tree and what it holds, contents before what refers to them. An
/// interrupted download can leave a tree in `to` without its contents.
fn copy_tree(
    from: &impl ObjectStore,
    to: &impl ObjectStore,
    tree: &ObjectId,
) -> SnapshotResult<()> {
    for entry in read_tree(from, tree)?.entries {
        if entry.entry_type == EntryType::Directory {
            copy_tree(from, to, &entry.object.id)?;
        } else if !to.has(&entry.object.id)? {
            to.write(&from.read(&entry.object.id)?)?;
        }
    }
    if !to.has(tree)? {
        to.write(&from.read(tree)?)?;
    }
    Ok(())
}

fn overlay_selected_tree(
    store: &impl ObjectStore,
    base: Vec<TreeEntry>,
    current: Vec<TreeEntry>,
    selectors: &BTreeSet<PathBuf>,
) -> SnapshotResult<Tree> {
    let mut current: BTreeMap<_, _> = current.into_iter().map(|e| (e.path.clone(), e)).collect();
    let mut entries = Vec::new();
    for mut entry in base {
        let observed = current.remove(&entry.path);
        if selectors.iter().any(|path| entry.path.starts_with(path)) {
            entries.extend(observed);
        } else if entry.entry_type == EntryType::Directory
            && selectors.iter().any(|path| path.starts_with(&entry.path))
        {
            let children = observed
                .map(|entry| read_tree(store, &entry.object.id))
                .transpose()?
                .map(|tree| tree.entries)
                .unwrap_or_default();
            let tree = overlay_selected_tree(
                store,
                read_tree(store, &entry.object.id)?.entries,
                children,
                selectors,
            )?;
            entry.object = ObjectRef::new(ObjectKind::Tree, tree.id);
            entries.push(entry);
        } else {
            entries.push(entry);
        }
    }
    entries.extend(current.into_values());
    write_tree(store, entries)
}

/// Selection eligibility for a workspace-relative path, without reading its contents.
/// `included` describes the current selection rules; a missing path can be eligible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePathExplanation {
    pub path: PathBuf,
    pub included: bool,
    pub tracked: bool,
    pub ignored: bool,
    pub protected: bool,
    pub metadata: bool,
    pub exists: Option<bool>,
    pub is_directory: Option<bool>,
    pub supported_type: Option<bool>,
}

/// Explains selection using the same rules as workspace snapshotting.
/// Only configuration, filesystem metadata, and baseline snapshot/tree objects are read.
/// Symlink ancestors are rejected instead of following them outside the workspace.
pub fn explain_workspace_path(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    baseline: Option<&ObjectId>,
    path: impl AsRef<Path>,
) -> SnapshotResult<WorkspacePathExplanation> {
    explain_workspace_path_with_registry(store, root, baseline, path, None)
}

/// Uses the supplied shared SecretRef registry in addition to local provider configuration.
pub fn explain_workspace_path_with_registry(
    store: &impl ObjectStore,
    root: impl AsRef<Path>,
    baseline: Option<&ObjectId>,
    path: impl AsRef<Path>,
    secret_registry: Option<&Path>,
) -> SnapshotResult<WorkspacePathExplanation> {
    let mut selection =
        WorkspaceSelection::load_with_registry(store, root.as_ref(), baseline, secret_registry)?;
    explain_path(&mut selection, path.as_ref())
}

fn normalize_selector(path: &Path) -> SnapshotResult<PathBuf> {
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => relative.push(name),
            Component::CurDir => {}
            _ => {
                return Err(config_error(
                    path,
                    "path must be workspace-relative without parent components",
                ))
            }
        }
    }
    Ok(relative)
}

fn explain_path(
    selection: &mut WorkspaceSelection,
    path: &Path,
) -> SnapshotResult<WorkspacePathExplanation> {
    let relative = normalize_selector(path)?;
    let metadata = relative.components().next().is_some_and(|component| {
        component.as_os_str() == ".sorrel" || component.as_os_str() == ".git"
    });
    if metadata {
        // Root metadata names are excluded before type inspection in snapshotting.
        // Their descendants may be unreachable through a Git worktree pointer file
        // or lead outside the workspace through a metadata symlink.
        return Ok(WorkspacePathExplanation {
            tracked: selection
                .tracked
                .iter()
                .any(|path| path.starts_with(&relative)),
            protected: selection.is_protected(&relative),
            path: relative,
            included: false,
            ignored: false,
            metadata: true,
            exists: None,
            is_directory: None,
            supported_type: None,
        });
    }
    let mut protected = selection.is_protected(&relative);
    let mut parent = PathBuf::new();
    for component in relative.parent().unwrap_or(Path::new("")).components() {
        parent.push(component.as_os_str());
        let absolute = selection.root.join(&parent);
        match fs::symlink_metadata(&absolute) {
            Ok(info) if !info.is_dir() => {
                return Err(SnapshotError::UnsupportedFileType { path: absolute })
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(config_io(&absolute, error)),
        }
        protected |= selection.is_protected(&parent);
        selection.allows(&parent, true)?;
    }
    let absolute = selection.root.join(&relative);
    let info = match fs::symlink_metadata(&absolute) {
        Ok(info) => Some(info),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(config_io(&absolute, error)),
    };
    let is_directory = info.as_ref().is_some_and(|info| info.is_dir());
    let supported_type = info
        .as_ref()
        .is_none_or(|info| info.is_dir() || info.is_file())
        && relative.to_str().is_some();
    // Missing tracked directories still need directory-only ignore rules. Keep
    // is_directory below as an observation of the current filesystem.
    let rule_is_directory =
        is_directory || (info.is_none() && selection.tracked_directories.contains(&relative));
    let tracked = selection.tracked.contains(&relative)
        || selection.tracked_directories.contains(&relative)
        || (is_directory
            && selection
                .tracked
                .iter()
                .any(|path| path.starts_with(&relative)));
    let ignored = !metadata && selection.is_ignored(&relative, rule_is_directory)?;
    let included = !metadata
        && !protected
        && supported_type
        && selection.allows(&relative, rule_is_directory)?;
    Ok(WorkspacePathExplanation {
        path: if relative.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            relative
        },
        included,
        tracked,
        ignored,
        protected,
        metadata,
        exists: Some(info.is_some()),
        is_directory: Some(is_directory),
        supported_type: Some(supported_type),
    })
}

/// Files at the workspace root that name secret providers.
pub const PROVIDER_CONFIGS: [&str; 2] = ["sorrel.secrets.yml", "secretspec.toml"];

pub(crate) struct WorkspaceSelection {
    root: PathBuf,
    /// Where the files of `root` are, if they were moved.
    files: Option<PathBuf>,
    selectors: Option<BTreeSet<PathBuf>>,
    tracked: BTreeSet<PathBuf>,
    tracked_directories: BTreeSet<PathBuf>,
    /// Files that the snapshot this is based on has as executable.
    executable: BTreeSet<PathBuf>,
    protected: BTreeSet<PathBuf>,
    /// Absolute paths of secrets outside of `root`, in lower case.
    protected_elsewhere: BTreeSet<PathBuf>,
    rules: BTreeMap<PathBuf, Gitignore>,
    ignored_directories: BTreeSet<PathBuf>,
    /// Visible paths the walk skipped because a snapshot cannot hold them.
    pub(crate) unrecordable: Vec<crate::UnrecordablePath>,
}

impl WorkspaceSelection {
    pub(crate) fn load(
        store: &impl ObjectStore,
        root: &Path,
        baseline: Option<&ObjectId>,
    ) -> SnapshotResult<Self> {
        Self::load_with_registry(store, root, baseline, None)
    }

    pub(crate) fn load_with_registry(
        store: &impl ObjectStore,
        root: &Path,
        baseline: Option<&ObjectId>,
        secret_registry: Option<&Path>,
    ) -> SnapshotResult<Self> {
        let root = fs::canonicalize(root).map_err(|error| config_io(root, error))?;
        let mut selection = Self {
            root,
            files: None,
            selectors: None,
            tracked: BTreeSet::new(),
            tracked_directories: BTreeSet::new(),
            executable: BTreeSet::new(),
            protected: BTreeSet::new(),
            protected_elsewhere: BTreeSet::new(),
            rules: BTreeMap::new(),
            ignored_directories: BTreeSet::new(),
            unrecordable: Vec::new(),
        };
        selection.load_providers(secret_registry)?;
        if let Some(id) = baseline {
            let snapshot = read_snapshot(store, id)?;
            collect_tracked(
                store,
                &snapshot.root_tree.id,
                &mut selection.tracked,
                &mut selection.tracked_directories,
                &mut selection.executable,
            )?;
        }
        Ok(selection)
    }

    /// The mode of a file where the filesystem does not say it.
    pub(crate) fn recorded_mode(&self, path: &Path) -> Option<EntryMode> {
        self.executable
            .contains(path)
            .then_some(EntryMode::Executable)
    }

    fn validate_tracked_paths(&self) -> SnapshotResult<()> {
        for path in &self.tracked {
            if self.is_protected(path) {
                return Err(SnapshotError::TrackedSecret { path: path.clone() });
            }
        }
        Ok(())
    }

    pub(crate) fn is_protected(&self, path: &Path) -> bool {
        // Match conservatively on case-sensitive hosts too, so a workspace
        // cannot expose credentials when moved to a case-insensitive filesystem.
        let lowercase = path.to_string_lossy().to_ascii_lowercase();
        let path = Path::new(&lowercase);
        is_protected_environment_path(path)
            || self
                .protected
                .iter()
                .any(|protected| path.starts_with(protected))
    }

    pub(crate) fn allows(&mut self, path: &Path, is_dir: bool) -> SnapshotResult<bool> {
        if self.selectors.as_ref().is_some_and(|selectors| {
            !selectors.iter().any(|selected| {
                path.starts_with(selected) || (is_dir && selected.starts_with(path))
            })
        }) || self.is_protected(path)
        {
            return Ok(false);
        }
        if self.tracked.contains(path) {
            return Ok(true);
        }
        let tracked_directory =
            is_dir && self.tracked.iter().any(|tracked| tracked.starts_with(path));
        let ignored = self.is_ignored(path, is_dir)?;
        if ignored && is_dir {
            self.ignored_directories.insert(path.to_owned());
        }
        Ok(!ignored || tracked_directory)
    }

    fn is_ignored(&mut self, path: &Path, is_dir: bool) -> SnapshotResult<bool> {
        if self
            .ignored_directories
            .iter()
            .any(|directory| path.starts_with(directory))
        {
            return Ok(true);
        }
        let mut ignored = false;
        let directories: Vec<_> = path.parent().unwrap_or(Path::new("")).ancestors().collect();
        for directory in directories.into_iter().rev() {
            if !self.rules.contains_key(directory) {
                let root = self.root.join(directory);
                let mut builder = GitignoreBuilder::new(&root);
                for name in [".gitignore", ".sorrelignore"] {
                    let file = root.join(name);
                    if read_optional(&file)?.is_some() {
                        if let Some(error) = builder.add(&file) {
                            return Err(config_error(&file, error));
                        }
                    }
                }
                let rules = builder
                    .build()
                    .map_err(|error| config_error(&root, error))?;
                self.rules.insert(directory.to_owned(), rules);
            }
            let matched =
                self.rules[directory].matched_path_or_any_parents(self.root.join(path), is_dir);
            if !matched.is_none() {
                ignored = matched.is_ignore();
            }
        }
        Ok(ignored)
    }

    fn load_providers(&mut self, secret_registry: Option<&Path>) -> SnapshotResult<()> {
        let yaml = self.root.join("sorrel.secrets.yml");
        if let Some(bytes) = read_optional(&yaml)? {
            self.add_provider_config(Path::new("sorrel.secrets.yml"), &bytes)?;
        }
        let registry = secret_registry
            .map(Path::to_owned)
            .unwrap_or_else(|| self.root.join(".sorrel/secrets"));
        self.load_provider_registry(&registry)?;
        let toml_path = self.root.join("secretspec.toml");
        if let Some(bytes) = read_optional(&toml_path)? {
            self.add_provider_config(Path::new("secretspec.toml"), &bytes)?;
        }
        Ok(())
    }

    fn load_provider_registry(&mut self, registry: &Path) -> SnapshotResult<()> {
        match fs::read_dir(registry) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry.map_err(|error| config_io(registry, error))?.path();
                    if path
                        .extension()
                        .is_some_and(|extension| extension == "json")
                    {
                        // A link that leads nowhere may have named a secret.
                        let bytes = read_optional(&path)?
                            .ok_or_else(|| config_io(&path, io::ErrorKind::NotFound.into()))?;
                        let config: Value = serde_json::from_slice(&bytes)
                            .map_err(|error| config_error(&path, error))?;
                        self.json_providers(&config)?;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(config_io(registry, error)),
        }
        Ok(())
    }

    pub(crate) fn empty(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            files: None,
            selectors: None,
            tracked: BTreeSet::new(),
            tracked_directories: BTreeSet::new(),
            executable: BTreeSet::new(),
            protected: BTreeSet::new(),
            protected_elsewhere: BTreeSet::new(),
            rules: BTreeMap::new(),
            ignored_directories: BTreeSet::new(),
            unrecordable: Vec::new(),
        }
    }

    pub(crate) fn add_provider_config(&mut self, path: &Path, bytes: &[u8]) -> SnapshotResult<()> {
        let config = parse_provider_config(&self.root.join(path), bytes)?;
        self.protect_providers(path, &config)
    }

    /// Adds the configuration `name` that `snapshot` records, if any.
    fn add_recorded_provider_config(
        &mut self,
        store: &impl ObjectStore,
        snapshot: &ObjectId,
        name: &str,
    ) -> SnapshotResult<()> {
        let tree = read_tree(store, &read_snapshot(store, snapshot)?.root_tree.id)?;
        let entry = tree
            .entries
            .iter()
            .find(|entry| entry.entry_type == EntryType::File && entry.path == Path::new(name));
        match entry {
            Some(entry) => {
                let blob = crate::read_blob(store, &entry.object.id)?;
                self.add_provider_config(Path::new(name), &blob.content)
            }
            None => Ok(()),
        }
    }

    fn protect_providers(&mut self, path: &Path, config: &Value) -> SnapshotResult<()> {
        let file = self.root.join(path);
        self.json_providers(config)?;
        if let Some(imports) = config.pointer("/localDev/import/envFiles") {
            let imports = imports
                .as_array()
                .ok_or_else(|| config_error(&file, "localDev.import.envFiles must be an array"))?;
            for import in imports {
                let path = import
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|path| !path.trim().is_empty())
                    .ok_or_else(|| {
                        config_error(&file, "localDev import requires a non-empty file path")
                    })?;
                self.protect_path(self.root.join(path))?;
            }
        }
        Ok(())
    }

    fn json_providers(&mut self, value: &Value) -> SnapshotResult<()> {
        match value {
            Value::String(provider) => self.protect_provider(provider)?,
            Value::Array(values) => {
                for value in values {
                    self.json_providers(value)?;
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    self.json_providers(value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn protect_provider(&mut self, provider: &str) -> SnapshotResult<()> {
        let Some((scheme, _)) = provider.split_once(':') else {
            return Ok(());
        };
        if !scheme.eq_ignore_ascii_case("dotenv") {
            return Ok(());
        }
        let uri = url::Url::parse(provider).map_err(|error| config_error(&self.root, error))?;
        let decode = |value: &str| {
            percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .map(|value| value.into_owned())
                .map_err(|error| config_error(&self.root, error))
        };
        let host = uri.host_str().map(decode).transpose()?;
        let path = decode(uri.path())?;
        // Match SecretSpec's host-plus-path interpretation for dotenv URIs.
        let path = if !path.is_empty() && path != "/" {
            format!("{}{path}", host.unwrap_or_default())
        } else {
            host.unwrap_or_else(|| ".env".to_owned())
        };
        let path = if let Some(rest) = path.strip_prefix("~/") {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(rest))
                .ok_or_else(|| {
                    config_error(&self.root, "cannot resolve dotenv home path without HOME")
                })?
        } else {
            self.root.join(path)
        };
        self.protect_path(path)
    }

    /// Where `path` leads, whether or not anything is there.
    fn follow_links(&self, path: &Path) -> PathBuf {
        let parts = |path: &Path| -> Vec<PathBuf> {
            let parts = path.components().rev();
            parts.map(|part| PathBuf::from(part.as_os_str())).collect()
        };
        let mut pending = parts(path);
        let mut result = PathBuf::new();
        let mut links = 0;
        while let Some(part) = pending.pop() {
            if part == Path::new("..") {
                result.pop();
                continue;
            }
            // An absolute part replaces what is there.
            result.push(part);
            let actual = match (&self.files, result.strip_prefix(&self.root)) {
                (Some(files), Ok(relative)) => files.join(relative),
                _ => result.clone(),
            };
            if let Ok(target) = fs::read_link(actual) {
                links += 1;
                if links > 40 {
                    break;
                }
                result.pop();
                pending.extend(parts(&target));
            }
        }
        result
    }

    fn protect_path(&mut self, path: PathBuf) -> SnapshotResult<()> {
        let mut paths = vec![normalize(&path)];
        // Providers follow symlinks. Protect both the configured spelling and
        // its actual file, including platform-normalized absolute prefixes.
        match fs::canonicalize(&path) {
            Ok(actual) => paths.push(actual),
            // Links may lead to a place that is gone or not there yet.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                paths.push(self.follow_links(&path));
            }
            Err(error) => return Err(config_io(&path, error)),
        }
        let lowercase_root = PathBuf::from(self.root.to_string_lossy().to_ascii_lowercase());
        for path in paths {
            let lowercase_path = PathBuf::from(path.to_string_lossy().to_ascii_lowercase());
            if let Ok(relative) = lowercase_path.strip_prefix(&lowercase_root) {
                if relative.as_os_str().is_empty() {
                    return Err(config_error(&path, "secret provider must name a file"));
                }
                self.protected.insert(relative.to_owned());
            } else {
                self.protected_elsewhere.insert(lowercase_path);
            }
        }
        Ok(())
    }
}

pub(crate) fn is_protected_environment_path(path: &Path) -> bool {
    path.components().any(|component| {
        component.as_os_str().to_str().is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            let is_example = |rest: &str| {
                rest == "example"
                    || rest
                        .strip_suffix(".example")
                        .is_some_and(|name| !name.is_empty())
            };
            name == ".env"
                || name
                    .strip_prefix(".env.")
                    .is_some_and(|rest| !is_example(rest))
        })
    })
}

fn collect_tracked(
    store: &impl ObjectStore,
    tree: &ObjectId,
    paths: &mut BTreeSet<PathBuf>,
    directories: &mut BTreeSet<PathBuf>,
    executable: &mut BTreeSet<PathBuf>,
) -> SnapshotResult<()> {
    for entry in read_tree(store, tree)?.entries {
        match entry.entry_type {
            EntryType::File => {
                if entry.mode == EntryMode::Executable {
                    executable.insert(entry.path.clone());
                }
                paths.insert(entry.path);
            }
            EntryType::Directory => {
                directories.insert(entry.path);
                collect_tracked(store, &entry.object.id, paths, directories, executable)?;
            }
        }
    }
    Ok(())
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            component => result.push(component.as_os_str()),
        }
    }
    result
}

fn parse_provider_config(file: &Path, bytes: &[u8]) -> SnapshotResult<Value> {
    if file.file_name() == Some("secretspec.toml".as_ref()) {
        let text = std::str::from_utf8(bytes).map_err(|error| config_error(file, error))?;
        toml::from_str(text).map_err(|error| {
            // Its text would quote the line, which may hold a secret.
            let start = error.span().map_or(0, |span| span.start);
            let before = text.get(..start).unwrap_or_default();
            let line = before.matches('\n').count() + 1;
            config_error(file, format!("line {line}: {}", error.message()))
        })
    } else {
        serde_yaml_ng::from_slice(bytes).map_err(|error| config_error(file, error))
    }
}

fn read_optional(path: &Path) -> SnapshotResult<Option<Vec<u8>>> {
    // Opening a FIFO would wait for a writer.
    if fs::metadata(path).is_ok_and(|metadata| !metadata.is_file() && !metadata.is_dir()) {
        return Err(config_error(path, "must be a regular file"));
    }
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        // Nor is there anything in what is a file.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(config_io(path, error)),
    }
}

fn config_io(path: &Path, source: io::Error) -> SnapshotError {
    SnapshotError::Io {
        path: path.to_owned(),
        source,
    }
}

fn config_error(path: &Path, message: impl std::fmt::Display) -> SnapshotError {
    SnapshotError::WorkspaceConfiguration {
        path: path.to_owned(),
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{materialize_snapshot, InMemoryObjectStore, SnapshotOptions};

    /// Two clean text merges can record a configuration that does not parse.
    /// Deleting it on the other side leaves it in place without markers.
    #[test]
    fn an_incoming_configuration_that_cannot_be_read_stops_an_abort() {
        let store = InMemoryObjectStore::new();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let snapshot = || {
            materialize_snapshot(&store, root, SnapshotOptions::new("repo"))
                .unwrap()
                .id
        };
        let recorded = snapshot();
        let broken = b"[project]\nname = \"a\"\nname = \"b\"\n".to_vec();
        fs::write(root.join("secretspec.toml"), &broken).unwrap();
        let incoming = snapshot();
        let conflicted = BTreeMap::from([(PathBuf::from("secretspec.toml"), broken)]);
        let check = || {
            validate_workspace_snapshot_secrets_during_merge(
                &store,
                root,
                &incoming,
                &root.join("no-registry"),
                &recorded,
                &incoming,
                &conflicted,
            )
        };
        assert!(matches!(
            check(),
            Err(SnapshotError::WorkspaceConfiguration { .. })
        ));
        fs::remove_file(root.join("secretspec.toml")).unwrap();
        check().unwrap();
    }

    /// YAML reads some conflicted files as one long text.
    #[test]
    fn conflict_markers_that_parse_do_not_hide_an_incoming_provider() {
        let store = InMemoryObjectStore::new();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let snapshot = || {
            materialize_snapshot(&store, root, SnapshotOptions::new("repo"))
                .unwrap()
                .id
        };
        fs::write(root.join("local-secrets"), "placeholder\n").unwrap();
        let recorded = snapshot();
        let config = root.join("sorrel.secrets.yml");
        let declared = "secretRefs:\n  - id: a\n    provider: dotenv:local-secrets\n";
        fs::write(&config, declared).unwrap();
        let incoming = snapshot();
        let markers = b"<<<<<<< ours\n{\"a\":1}\n=======\n{\"b\":2}\n>>>>>>> theirs\n";
        parse_provider_config(&config, markers).unwrap();
        fs::write(&config, markers).unwrap();
        let conflicted = BTreeMap::from([(PathBuf::from("sorrel.secrets.yml"), markers.to_vec())]);
        let result = validate_workspace_snapshot_secrets_during_merge(
            &store,
            root,
            &recorded,
            &root.join("no-registry"),
            &recorded,
            &incoming,
            &conflicted,
        );
        assert!(
            matches!(result, Err(SnapshotError::TrackedSecret { .. })),
            "{result:?}"
        );
    }
}

#[cfg(test)]
mod mode_tests {
    use super::*;
    use crate::{
        snapshot::NO_EXECUTABLE_BITS, snapshot_diff, write_blob, InMemoryObjectStore, ObjectKind,
        ObjectRef,
    };

    /// Ends with the test, which may share its thread with others.
    struct NoExecutableBits;

    impl Drop for NoExecutableBits {
        fn drop(&mut self) {
            NO_EXECUTABLE_BITS.set(false);
        }
    }

    /// A base with an executable `run.sh`, and a directory where nothing says so,
    /// like on Windows.
    fn without_executable_bits() -> (
        InMemoryObjectStore,
        ObjectId,
        tempfile::TempDir,
        NoExecutableBits,
    ) {
        NO_EXECUTABLE_BITS.set(true);
        let store = InMemoryObjectStore::new();
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("bin")).unwrap();
        let mut entries = Vec::new();
        for (name, mode) in [
            ("run.sh", EntryMode::Executable),
            ("notes.txt", EntryMode::Normal),
        ] {
            let path = Path::new("bin").join(name);
            fs::write(directory.path().join(&path), name).unwrap();
            let blob = write_blob(&store, name.as_bytes()).unwrap();
            entries.push(TreeEntry {
                name: name.to_owned(),
                path,
                entry_type: EntryType::File,
                object: ObjectRef::new(ObjectKind::Blob, blob.id),
                mode,
                size: Some(blob.size()),
                content_hash: Some(blob.content_hash),
            });
        }
        let bin = write_tree(&store, entries).unwrap();
        let root = write_tree(
            &store,
            vec![TreeEntry {
                name: "bin".to_owned(),
                path: PathBuf::from("bin"),
                entry_type: EntryType::Directory,
                object: ObjectRef::new(ObjectKind::Tree, bin.id),
                mode: EntryMode::Directory,
                size: None,
                content_hash: None,
            }],
        )
        .unwrap();
        let base = write_snapshot(&store, root.id, SnapshotOptions::new("repo")).unwrap();
        (store, base.id, directory, NoExecutableBits)
    }

    fn modes(store: &impl ObjectStore, snapshot: &ObjectId) -> BTreeMap<String, EntryMode> {
        let root = read_snapshot(store, snapshot).unwrap().root_tree.id;
        let bin = read_tree(store, &root).unwrap().entries.remove(0);
        let files = read_tree(store, &bin.object.id).unwrap().entries;
        files
            .into_iter()
            .map(|file| (file.name, file.mode))
            .collect()
    }

    fn expected(names: &[&str]) -> BTreeMap<String, EntryMode> {
        let mode = |name: &str| match name {
            "run.sh" => EntryMode::Executable,
            _ => EntryMode::Normal,
        };
        names
            .iter()
            .map(|name| ((*name).to_owned(), mode(name)))
            .collect()
    }

    #[test]
    fn recording_keeps_modes_where_the_filesystem_has_none() {
        let (store, base, directory, _bits) = without_executable_bits();
        let record = |paths: &[PathBuf]| {
            materialize_workspace_snapshot_paths(
                &store,
                directory.path(),
                &base,
                paths,
                None,
                SnapshotOptions::new("repo"),
            )
            .unwrap()
            .id
        };
        assert!(snapshot_diff(&store, &base, &record(&[]))
            .unwrap()
            .is_empty());

        // Without a baseline nothing says that `run.sh` is executable.
        let normal = materialize_workspace_snapshot(
            &store,
            directory.path(),
            None,
            None,
            SnapshotOptions::new("repo"),
        );
        let normal = normal.unwrap().id;
        assert!(!snapshot_diff(&store, &base, &normal).unwrap().is_empty());
        assert!(crate::differ_only_in_modes(&store, &base, &normal).unwrap());

        fs::write(directory.path().join("bin/run.sh"), "changed").unwrap();
        fs::write(directory.path().join("bin/new.sh"), "new").unwrap();
        assert!(!crate::differ_only_in_modes(&store, &base, &record(&[])).unwrap());
        let everything = record(&[]);
        let all = expected(&["new.sh", "notes.txt", "run.sh"]);
        assert_eq!(modes(&store, &everything), all);
        assert_eq!(modes(&store, &record(&["bin".into()])), all);
        let recorded = expected(&["notes.txt", "run.sh"]);
        assert_eq!(modes(&store, &record(&["bin/run.sh".into()])), recorded);
        // Hunks are selected from such a snapshot of everything.
        let selected = record_selected_paths(
            &store,
            &store,
            &base,
            &everything,
            &BTreeSet::from(["bin/run.sh".into()]),
            SnapshotOptions::new("repo"),
        )
        .unwrap();
        assert_eq!(modes(&store, &selected.id), recorded);
    }

    #[test]
    fn a_copy_of_some_files_keeps_modes_where_the_filesystem_has_none() {
        let (store, base, workspace, _bits) = without_executable_bits();
        let copy = tempfile::tempdir().unwrap();
        fs::create_dir(copy.path().join("bin")).unwrap();
        fs::write(copy.path().join("bin/run.sh"), "changed").unwrap();
        fs::write(copy.path().join("bin/new.sh"), "new").unwrap();
        let recorded = record_copied_files(
            &store,
            workspace.path(),
            &base,
            &BTreeSet::from(["bin/run.sh".into()]),
            copy.path(),
            &[],
            &workspace.path().join("no-registry"),
            SnapshotOptions::new("repo"),
        )
        .unwrap();
        assert_eq!(
            modes(&store, &recorded.id),
            expected(&["new.sh", "notes.txt", "run.sh"])
        );
    }

    #[test]
    fn copying_completes_a_tree_without_its_contents() {
        let (store, base, _directory, _bits) = without_executable_bits();
        let to = InMemoryObjectStore::new();
        let root = read_snapshot(&store, &base).unwrap().root_tree.id;
        to.write(&store.read(&root).unwrap()).unwrap();
        copy_snapshot(&store, &to, &base).unwrap();
        assert_eq!(crate::read_snapshot_files(&to, &base).unwrap().len(), 2);
    }

    #[test]
    fn restoring_does_not_take_a_missing_mode_for_a_change() {
        let (store, base, directory, _bits) = without_executable_bits();
        let saved = tempfile::tempdir().unwrap();
        let originals = crate::restore::record_originals(
            &store,
            directory.path(),
            (&base, &base),
            &base,
            &BTreeMap::new(),
            saved.path(),
        )
        .unwrap();
        assert!(!originals.contains_key(Path::new("bin/run.sh")));
    }
}
