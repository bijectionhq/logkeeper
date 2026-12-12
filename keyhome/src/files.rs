//! A key home on the local filesystem, for standalone and development deployments only.
//!
//! - [`FileKeyBucket`] stores objects as files. All handles and processes lock one
//!   file in the bucket root across conditional replacement and deletion.
//!   Content hashes are tags. The reserved suffix [`LEAF_SUFFIX`] lets an object
//!   coexist with objects below its path.
//! - [`FileKms`] wraps keys under one AES-256-GCM key read from a local file, which it creates, mode 0600, on first
//!   use.
//!
//! Neither offers what the key home is for: a deleted key survives in backups and filesystem snapshots, and the
//! wrapping key sits beside the keys it wraps. A production key home uses two object-store buckets and a KMS.

use std::{
    fs::{File, OpenOptions},
    io::Write as _,
    path::{Component, Path, PathBuf},
};

use bytes::Bytes;
use futures::future::BoxFuture;
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};

use logkeeper_proto::{Bucket, Condition, Objects, RegisterError, Tag, Versioning};

use crate::{Error, Key32, Kms, MemoryKms, Result};

fn io_error(what: &str, error: std::io::Error) -> Error {
    Error::Unavailable(format!("{what}: {error}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random_suffix() -> Result<String> {
    let mut bytes = [0; 8];
    SystemRandom::new().fill(&mut bytes).map_err(|_| Error::Unavailable("no system randomness".into()))?;
    Ok(hex(&bytes))
}

/// Writes `bytes` to a fresh temporary file beside `path`, synced, and returns its path.
fn staged(path: &Path, bytes: &[u8], private: bool) -> Result<PathBuf> {
    let directory = path.parent().ok_or_else(|| Error::Invalid(format!("{} has no directory", path.display())))?;
    std::fs::create_dir_all(directory).map_err(|error| io_error("creating a key directory", error))?;
    let name = path.file_name().ok_or_else(|| Error::Invalid(format!("{} has no file name", path.display())))?;
    let temporary = directory.join(format!(".{}.{}.tmp", name.to_string_lossy(), random_suffix()?));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        if private {
            options.mode(0o600);
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut file = options.open(&temporary).map_err(|error| io_error("staging a key object", error))?;
    file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|error| io_error("staging a key object", error))?;
    Ok(temporary)
}

/// The suffix of every object's file name; no path component may end in it, so no directory is mistaken for an object.
pub const LEAF_SUFFIX: &str = ".obj";
const LOCK_FILE: &str = ".keyhome-lock";

/// Passive: one key-home bucket as a directory of files. Development only; see the module documentation.
pub struct FileKeyBucket {
    name: String,
    root: PathBuf,
}

impl FileKeyBucket {
    /// The bucket `name`, whose objects live under `root`.
    pub fn new(name: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            root: root.into(),
        }
    }

    /// The file of the object `path` under the bucket's root: its last component suffixed with [`LEAF_SUFFIX`]. Refuses
    /// paths outside the root and paths using a reserved filename or suffix.
    fn file(&self, path: &str) -> Result<PathBuf> {
        let relative = Path::new(path);
        let inside = !path.is_empty()
            && relative.components().all(|component| match component {
                Component::Normal(name) => {
                    name != LOCK_FILE && !name.to_string_lossy().ends_with(LEAF_SUFFIX)
                }
                _ => false,
            });
        let name = relative
            .file_name()
            .filter(|_| inside)
            .ok_or_else(|| Error::Invalid(format!("key path {path:?}")))?;
        Ok(self
            .root
            .join(relative)
            .with_file_name(format!("{}{LEAF_SUFFIX}", name.to_string_lossy())))
    }

    fn read(file: &Path) -> Result<Option<(Bytes, Tag)>> {
        match std::fs::read(file) {
            Ok(bytes) => {
                let tag = Tag(hex(digest(&SHA256, &bytes).as_ref()));
                Ok(Some((Bytes::from(bytes), tag)))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error("reading a key object", error)),
        }
    }

    fn lock_writes(&self) -> Result<File> {
        std::fs::create_dir_all(&self.root)
            .map_err(|error| io_error("opening the key bucket", error))?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join(LOCK_FILE))
            .map_err(|error| io_error("opening the key bucket lock", error))?;
        lock.lock()
            .map_err(|error| io_error("locking the key bucket", error))?;
        Ok(lock)
    }

    fn write(&self, path: &str, bytes: &[u8], condition: &Condition) -> Result<Tag> {
        let file = self.file(path)?;
        let _write = self.lock_writes()?;
        let current = Self::read(&file)?.map(|(_, tag)| tag);
        let holds = match condition {
            Condition::Absent => current.is_none(),
            Condition::Matches(tag) => current.as_ref() == Some(tag),
        };
        if !holds {
            return Err(Error::Conflict);
        }
        let temporary = staged(&file, bytes, true)?;
        std::fs::rename(&temporary, &file).map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            io_error("replacing a key object", error)
        })?;
        Ok(Tag(hex(digest(&SHA256, bytes).as_ref())))
    }
}

fn register_error(error: Error) -> RegisterError {
    match error {
        Error::Conflict => RegisterError::Lost,
        error => RegisterError::Failed(error.to_string()),
    }
}

impl Objects for FileKeyBucket {
    fn get<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<(Bytes, Tag)>, RegisterError>> {
        let found = self.file(path).and_then(|file| Self::read(&file));
        Box::pin(async move { found.map_err(register_error) })
    }

    fn put_if<'a>(
        &'a self,
        path: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, std::result::Result<Tag, RegisterError>> {
        let written = self.write(path, &bytes, &condition);
        Box::pin(async move { written.map_err(register_error) })
    }
}

impl Bucket for FileKeyBucket {
    fn name(&self) -> &str {
        &self.name
    }

    fn versioning(&self) -> BoxFuture<'_, std::result::Result<Versioning, RegisterError>> {
        Box::pin(async move { Ok(Versioning::Unversioned) })
    }

    fn delete<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, std::result::Result<(), RegisterError>> {
        let deleted = self.file(path).and_then(|file| {
            let _write = self.lock_writes()?;
            match std::fs::remove_file(&file) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io_error("deleting a key object", error)),
            }
        });
        Box::pin(async move { deleted.map_err(register_error) })
    }

    fn list<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Vec<String>, RegisterError>> {
        let listed = (|| {
            let directory = prefix
                .strip_suffix('/')
                .ok_or_else(|| Error::Invalid(format!("key prefix {prefix:?}")))?;
            self.file(directory)?;
            let mut found = Vec::new();
            let mut pending = vec![directory.to_owned()];
            while let Some(directory) = pending.pop() {
                let entries = match std::fs::read_dir(self.root.join(&directory)) {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(io_error("listing key objects", error)),
                };
                for entry in entries {
                    let entry = entry.map_err(|error| io_error("listing key objects", error))?;
                    let kind = entry
                        .file_type()
                        .map_err(|error| io_error("listing key objects", error))?;
                    let name = entry.file_name().into_string().map_err(|_| {
                        Error::Corrupt("key object has a non-UTF-8 filename".into())
                    })?;
                    if kind.is_dir() {
                        pending.push(format!("{directory}/{name}"));
                    } else if kind.is_file()
                        && let Some(object) = name.strip_suffix(LEAF_SUFFIX)
                    {
                        found.push(format!("{directory}/{object}"));
                    }
                }
            }
            Ok(found)
        })();
        Box::pin(async move { listed.map_err(register_error) })
    }
}

/// Passive: a KMS whose one key is a local file. Development only; see the module documentation.
pub struct FileKms(MemoryKms);

impl FileKms {
    /// The KMS keyed by the file at `path`, created with a fresh random key, mode 0600, where it does not exist.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let key = match Self::read(path)? {
            Some(key) => key,
            None => {
                let fresh = Key32::random()?;
                let temporary = staged(path, fresh.as_bytes(), true)?;
                // A link is create-only: of two processes creating the key at once, one keeps its key and the other
                // reads it.
                let linked = std::fs::hard_link(&temporary, path);
                let _ = std::fs::remove_file(&temporary);
                match linked {
                    Ok(()) => fresh,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Self::read(path)?
                        .ok_or_else(|| Error::Unavailable(format!("the KMS key file {} vanished", path.display())))?,
                    Err(error) => return Err(io_error("creating the KMS key file", error)),
                }
            }
        };
        Ok(Self(MemoryKms::new(key)))
    }

    fn read(path: &Path) -> Result<Option<Key32>> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let bytes: [u8; 32] = bytes.try_into()
                    .map_err(|_| Error::Corrupt(format!("the KMS key file {} is not 32 bytes", path.display())))?;
                Ok(Some(Key32::new(bytes)))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error("reading the KMS key file", error)),
        }
    }
}

impl Kms for FileKms {
    fn wrap<'a>(&'a self, context: &'a [u8], key: &'a Key32) -> BoxFuture<'a, Result<Vec<u8>>> { self.0.wrap(context, key) }

    fn unwrap<'a>(&'a self, context: &'a [u8], wrapped: &'a [u8]) -> BoxFuture<'a, Result<Key32>> { self.0.unwrap(context, wrapped) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> PathBuf {
        let directory = std::env::temp_dir().join(format!("keyhome-files-{}", random_suffix().unwrap()));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[tokio::test]
    async fn a_file_bucket_writes_create_only_and_by_compare_and_swap_on_its_content_tag() {
        let root = directory();
        let bucket = FileKeyBucket::new("primary", &root);
        let first = bucket
            .put_if("keys/d/a", Bytes::from_static(b"one"), Condition::Absent)
            .await
            .unwrap();
        assert_eq!(
            bucket
                .put_if("keys/d/a", Bytes::from_static(b"two"), Condition::Absent)
                .await,
            Err(RegisterError::Lost)
        );
        assert_eq!(
            bucket.get("keys/d/a").await.unwrap(),
            Some((Bytes::from_static(b"one"), first.clone()))
        );

        let another = FileKeyBucket::new("primary", root.join("."));
        let second = another
            .put_if(
                "keys/d/a",
                Bytes::from_static(b"two"),
                Condition::Matches(first.clone()),
            )
            .await
            .unwrap();
        assert_eq!(
            bucket
                .put_if(
                    "keys/d/a",
                    Bytes::from_static(b"three"),
                    Condition::Matches(first)
                )
                .await,
            Err(RegisterError::Lost),
            "a stale tag loses"
        );
        assert_eq!(
            another.get("keys/d/a").await.unwrap(),
            Some((Bytes::from_static(b"two"), second)),
            "another handle on the same directory reads what was written"
        );
        assert_eq!(bucket.get("keys/d/absent").await.unwrap(), None);
        assert!(matches!(
            bucket.get("../outside").await,
            Err(RegisterError::Failed(_))
        ));
        assert!(matches!(
            bucket
                .put_if("/etc/x", Bytes::new(), Condition::Absent)
                .await,
            Err(RegisterError::Failed(_))
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn an_object_and_objects_beneath_its_path_coexist_as_they_do_in_an_object_store() {
        let root = directory();
        let bucket = FileKeyBucket::new("primary", &root);
        bucket
            .put_if(
                "keys/d/lineage/ab",
                Bytes::from_static(b"secret"),
                Condition::Absent,
            )
            .await
            .unwrap();
        bucket
            .put_if(
                "keys/d/lineage/ab/destroyed",
                Bytes::from_static(b"marker"),
                Condition::Absent,
            )
            .await
            .unwrap();
        bucket
            .put_if(
                "keys/d/lineage/ab/custody/g",
                Bytes::from_static(b"group"),
                Condition::Absent,
            )
            .await
            .unwrap();
        assert_eq!(
            bucket
                .get("keys/d/lineage/ab")
                .await
                .unwrap()
                .map(|(bytes, _)| bytes),
            Some(Bytes::from_static(b"secret"))
        );
        assert_eq!(
            bucket
                .get("keys/d/lineage/ab/destroyed")
                .await
                .unwrap()
                .map(|(bytes, _)| bytes),
            Some(Bytes::from_static(b"marker"))
        );
        bucket.delete("keys/d/lineage/ab").await.unwrap();
        assert_eq!(bucket.get("keys/d/lineage/ab").await.unwrap(), None);
        let mut keys = bucket.list("keys/d/lineage/").await.unwrap();
        keys.sort();
        assert_eq!(
            keys,
            ["keys/d/lineage/ab/custody/g", "keys/d/lineage/ab/destroyed"]
        );
        assert!(
            bucket
                .get("keys/d/lineage/ab/custody/g")
                .await
                .unwrap()
                .is_some(),
            "deleting a leaf keeps what is beneath its path"
        );
        assert!(
            matches!(
                bucket.get("keys/d/a.obj/b").await,
                Err(RegisterError::Failed(_))
            ),
            "no component takes the reserved suffix"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_file_kms_creates_its_key_once_private_and_opens_what_it_wrapped_after_reopening() {
        let root = directory();
        let path = root.join("kms.key");
        let key = Key32::new([3; 32]);
        let wrapped = FileKms::open(&path).unwrap().wrap(b"context", &key).await.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let reopened = FileKms::open(&path).unwrap();
        assert_eq!(reopened.unwrap(b"context", &wrapped).await.unwrap(), key);
        assert!(matches!(reopened.unwrap(b"other", &wrapped).await, Err(Error::Corrupt(_))));
        std::fs::remove_dir_all(root).unwrap();
    }
}
