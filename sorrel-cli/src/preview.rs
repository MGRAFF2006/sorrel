//! Looking at working files without storing their contents.

use sorrel_core::{FileObjectStore, ObjectId, ObjectStore, ObjectStoreError, ObjectStoreResult};
use std::{fs, io, path::Path};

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
