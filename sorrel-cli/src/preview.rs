//! Looking at working files without storing their contents.

use crate::repo;
use sorrel_core::{
    parse_object_id_hex, preview_workspace_snapshot, read_snapshot, FileObjectStore, ObjectId,
    ObjectStore, ObjectStoreError, ObjectStoreResult, SnapshotOptions,
};
use std::{fs, io, path::Path};

/// What the working files hold at some moment.
#[derive(Debug, PartialEq, Eq)]
pub struct Contents {
    /// The root tree a snapshot of them has.
    pub tree: ObjectId,
    /// HEAD, if it records exactly this.
    pub snapshot: Option<ObjectId>,
    /// False if there is something that no snapshot can include, such as a link.
    /// The tree then does not describe everything.
    pub complete: bool,
}

/// Looks at the working files. Needs no lock and changes nothing.
pub fn contents() -> io::Result<Contents> {
    let store =
        FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)?;
    let head = head()?;
    let baseline = baseline()?;
    let options = SnapshotOptions::new("preview");
    let preview = StatusPreview::new(&store, &repo::sorrel_dir().join("tmp"))?;
    let (current, unrecordable) = preview_workspace_snapshot(
        &preview,
        Path::new("."),
        baseline.as_ref(),
        None,
        options,
        Some(&repo::registry_dir(repo::SECRETS_DIR)),
    )
    .map_err(io::Error::other)?;
    preview.close()?;
    let tree = current.root_tree.id;
    let complete = unrecordable.is_empty();
    let recorded = match &head {
        Some(head) => complete && tree_of(&store, head)? == tree,
        None => false,
    };
    Ok(Contents {
        tree,
        snapshot: head.filter(|_| recorded),
        complete,
    })
}

/// The snapshot whose files count as recorded even if an ignore rule matches
/// them: HEAD, or during a merge what the merge put into the directory.
pub fn baseline() -> io::Result<Option<ObjectId>> {
    match repo::load_merge_state_record()?.and_then(|state| state.working_snapshot) {
        Some(snapshot) => parse_object_id_hex(&snapshot).map(Some).map_err(|error| {
            io::Error::other(format!("invalid tentative merge snapshot id: {error}"))
        }),
        None => head(),
    }
}

fn head() -> io::Result<Option<ObjectId>> {
    repo::load_head()?
        .map(|head| parse_object_id_hex(&head.snapshot).map_err(io::Error::other))
        .transpose()
}

fn tree_of(store: &FileObjectStore, snapshot: &ObjectId) -> io::Result<ObjectId> {
    let snapshot = read_snapshot(store, snapshot).map_err(io::Error::other)?;
    Ok(snapshot.root_tree.id)
}

/// The root tree that HEAD records.
pub fn head_tree() -> io::Result<Option<ObjectId>> {
    let store =
        FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)?;
    head()?.map(|head| tree_of(&store, &head)).transpose()
}

/// Preview objects never enter the durable store or change its object schema.
pub struct StatusPreview<'a> {
    durable: &'a FileObjectStore,
    scratch: FileObjectStore,
    directory: tempfile::TempDir,
}

impl<'a> StatusPreview<'a> {
    /// Uses the existing directory `temporary` for objects that are not in
    /// `durable`.
    pub fn new(durable: &'a FileObjectStore, temporary: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(temporary)?.file_type().is_dir() {
            return Err(io::Error::other(
                "workspace temporary path must be a directory, not a symlink",
            ));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("status-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Holds contents of files that may be private.
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(temporary)?;
        let scratch = FileObjectStore::new(directory.path()).map_err(io::Error::other)?;
        Ok(Self {
            durable,
            scratch,
            directory,
        })
    }

    /// Removes the temporary objects.
    pub fn close(self) -> io::Result<()> {
        self.directory.close()
    }
}

impl ObjectStore for StatusPreview<'_> {
    fn read(&self, id: &ObjectId) -> ObjectStoreResult<Vec<u8>> {
        match self.durable.read(id) {
            Err(ObjectStoreError::NotFound(_)) => self.scratch.read(id),
            result => result,
        }
    }

    fn write(&self, bytes: &[u8]) -> ObjectStoreResult<ObjectId> {
        let id = ObjectId::for_bytes(bytes);
        if self.durable.has(&id)? {
            self.durable.read(&id)?;
            Ok(id)
        } else {
            self.scratch.write(bytes)
        }
    }

    fn has(&self, id: &ObjectId) -> ObjectStoreResult<bool> {
        Ok(self.durable.has(id)? || self.scratch.has(id)?)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn nobody_else_can_read_contents_that_are_not_recorded() {
        let root = tempfile::tempdir().unwrap();
        let durable = FileObjectStore::new(root.path().join("durable")).unwrap();
        let preview = StatusPreview::new(&durable, root.path()).unwrap();
        let mode = fs::metadata(preview.directory.path()).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o700);
    }
}
