//! `sorrel slice materialize`: the recorded files of a slice in a directory of
//! their own, for a reader that needs no more than these.

use crate::{repo, workspace, CommandOutput};
use clap::Args;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sorrel_core::{
    copy_snapshot_files, parse_object_id_hex, read_snapshot_files, restore_snapshot_to_directory,
    validate_copied_paths_secrets, FileObjectStore, InMemoryObjectStore, SnapshotError,
    SnapshotOptions,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

const MANIFEST_VERSION: &str = "sorrel.slices.manifest.v0";
/// Says in the new directory what it is.
const REPORT_FILE: &str = "sorrel-slice.json";
/// How many omissions are listed for people.
const SHOWN: usize = 20;

#[derive(Debug, Args)]
pub struct SliceMaterializeArgs {
    /// Manifest written by `sorrel-slices`.
    manifest: PathBuf,

    /// Directory to create, outside of any workspace.
    destination: PathBuf,

    /// Snapshot to take the files from. Defaults to the last recorded one.
    #[arg(long)]
    snapshot: Option<String>,

    /// The `--project-root` the manifest was made for, relative to the workspace.
    #[arg(long, default_value = ".")]
    project_root: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: String,
    entrypoints: Vec<String>,
    included_files: Vec<String>,
    /// SHA-256 of each included file. Older manifests do not have it.
    file_digests: Option<BTreeMap<String, String>>,
    excluded_files: Vec<Value>,
    unresolved_imports: Vec<Value>,
}

pub fn materialize(args: &SliceMaterializeArgs) -> io::Result<CommandOutput> {
    let Some(head) = repo::load_head()? else {
        return Err(io::Error::other(
            "workspace is not initialized; run `sorrel init`",
        ));
    };
    let shown_manifest = repo::display_path(&args.manifest);
    let manifest: Manifest = serde_json::from_slice(&fs::read(&args.manifest)?)
        .map_err(|error| invalid(format!("{shown_manifest} is no slice manifest: {error}")))?;
    if manifest.schema_version != MANIFEST_VERSION {
        return Err(invalid(format!(
            "{shown_manifest} has version {:?}; this Sorrel reads {MANIFEST_VERSION}",
            manifest.schema_version
        )));
    }
    let root = plain(&args.project_root)?;
    let paths = manifest
        .included_files
        .iter()
        .map(|file| Ok((root.join(plain(Path::new(file))?), file.as_str())))
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let keep: BTreeSet<_> = paths.keys().cloned().collect();
    if keep.contains(Path::new(REPORT_FILE)) {
        return Err(invalid(format!(
            "the slice has a file named {REPORT_FILE}, which is needed for the report"
        )));
    }

    let snapshot = args.snapshot.as_deref().unwrap_or(&head.snapshot);
    let source = parse_object_id_hex(snapshot).map_err(io::Error::other)?;
    let store =
        FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)?;
    // It may have been recorded before it was protected.
    validate_copied_paths_secrets(
        &store,
        ".",
        &source,
        &keep,
        &repo::registry_dir(repo::SECRETS_DIR),
    )
    .map_err(io::Error::other)?;
    let selected = InMemoryObjectStore::new();
    let options = SnapshotOptions::new("slice");
    let slice = copy_snapshot_files(&store, &source, &keep, &selected, options).map_err(
        |error| match error {
            SnapshotError::InvalidPath { path } => invalid(format!(
                "snapshot {snapshot} has no file {}; record it or make the manifest again",
                repo::display_path(&path)
            )),
            error => io::Error::other(error),
        },
    )?;
    if let Some(digests) = &manifest.file_digests {
        // Another version could import other files.
        let files = read_snapshot_files(&selected, &slice.id).map_err(io::Error::other)?;
        let other = files.iter().find(|(path, content)| {
            digests.get(paths[*path]).map(String::as_str)
                != Some(format!("{:x}", Sha256::digest(content)).as_str())
        });
        if let Some((path, _)) = other {
            return Err(invalid(format!(
                "{shown_manifest} was made for another version of {} than the snapshot has; record the changes or make the manifest again",
                repo::display_path(path)
            )));
        }
    }

    let destination = workspace::new_root(&args.destination)?;
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists already", repo::display_path(&destination)),
        ));
    }
    workspace::refuse_nested(&destination)?;
    let report = json!({
        "schemaVersion": "sorrel.slices.materialized.v0",
        "kind": "MaterializedSlice",
        "snapshot": snapshot,
        "projectRoot": manifest_path(&root),
        "entrypoints": manifest.entrypoints,
        "files": manifest.included_files,
        "checkedDigests": manifest.file_digests.is_some(),
        "excludedFiles": manifest.excluded_files,
        "unresolvedImports": manifest.unresolved_imports,
    });
    // Nobody else writes to a directory with this name, so that all of it can be
    // removed again. The destination appears when it is complete.
    let mut name = std::ffi::OsString::from(".");
    name.push(destination.file_name().unwrap_or_default());
    name.push(format!(".sorrel-{}", std::process::id()));
    let partial = destination.with_file_name(name);
    fs::create_dir(&partial)?;
    let write = || {
        restore_snapshot_to_directory(&selected, &slice.id, &partial).map_err(io::Error::other)?;
        // Names that differ only in case are one file in some places.
        if files_in(&partial)? != keep || fs::symlink_metadata(partial.join(REPORT_FILE)).is_ok() {
            return Err(io::Error::other(
                "the filesystem of the destination cannot keep the names of all files apart",
            ));
        }
        repo::write_json_atomic(&partial.join(REPORT_FILE), &report)?;
        // Fails if somebody has put files there in the meantime.
        fs::rename(&partial, &destination)
    };
    let written = write();
    if let Err(error) = written {
        let _ = fs::remove_dir_all(&partial);
        return Err(error);
    }

    let mut lines = vec![format!(
        "Wrote {} file(s) of snapshot {} to {}",
        keep.len(),
        snapshot.get(..12).unwrap_or(snapshot),
        repo::display_path(&destination)
    )];
    let text = |value: &Value, field: &str| value[field].as_str().unwrap_or("?").to_owned();
    let missing = manifest.unresolved_imports.iter().map(|import| {
        format!(
            "  not included: {:?} imported by {} ({})",
            text(import, "specifier"),
            text(import, "from"),
            text(import, "reason")
        )
    });
    let excluded = manifest.excluded_files.iter().map(|file| {
        format!(
            "  left out: {} ({})",
            text(file, "path"),
            text(file, "reason")
        )
    });
    let omitted: Vec<_> = missing.chain(excluded).collect();
    lines.extend(omitted.iter().take(SHOWN).cloned());
    if omitted.len() > SHOWN {
        lines.push(format!(
            "  and {} more, see {REPORT_FILE}",
            omitted.len() - SHOWN
        ));
    }
    Ok(CommandOutput {
        human: lines.join("\n"),
        json: json!({
            "command": "slice materialize",
            "mocked": false,
            "status": "created",
            "destination": destination,
            "slice": report,
        }),
    })
}

/// The files in a directory, relative to it.
fn files_in(root: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let mut files = BTreeSet::new();
    let mut open = vec![PathBuf::new()];
    while let Some(directory) = open.pop() {
        for entry in fs::read_dir(root.join(&directory))? {
            let entry = entry?;
            let path = directory.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                open.push(path);
            } else {
                files.insert(path);
            }
        }
    }
    Ok(files)
}

/// A relative path without `.` that stays where it begins.
fn plain(path: &Path) -> io::Result<PathBuf> {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => plain.push(name),
            Component::CurDir => {}
            _ => {
                return Err(invalid(format!(
                    "{} is not a path inside the workspace",
                    repo::display_path(path)
                )))
            }
        }
    }
    Ok(plain)
}

fn manifest_path(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
