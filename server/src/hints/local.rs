use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use logkeeper_contract::{BoxFuture, root_digest};
use logkeeper_proto::{Condition, Objects, RegisterError, Tag, TaggedObject};

pub(crate) struct FileObjects(pub(crate) PathBuf);

impl FileObjects {
    fn read(path: &Path) -> Result<Option<(Bytes, Tag)>, RegisterError> {
        match fs::read(path) {
            Ok(bytes) => {
                let tag = Self::tag(&bytes);
                Ok(Some((Bytes::from(bytes), tag)))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(failed(error)),
        }
    }

    fn tag(bytes: &[u8]) -> Tag {
        use std::fmt::Write as _;
        let mut hex = String::with_capacity(64);
        for byte in root_digest(bytes) {
            write!(&mut hex, "{byte:02x}").expect("write to string");
        }
        Tag(hex)
    }
}

fn failed(error: io::Error) -> RegisterError {
    RegisterError::Failed(error.to_string())
}

impl Objects for FileObjects {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        Box::pin(async move { Self::read(&self.0.join(key)) })
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            fs::create_dir_all(&self.0).map_err(failed)?;
            // Serialize compare-and-rename across loopback keeper processes.
            // Readers see either complete version through the atomic rename.
            let lock = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(self.0.join(".hint-lock"))
                .map_err(failed)?;
            lock.lock().map_err(failed)?;

            let destination = self.0.join(key);
            let current = Self::read(&destination)?
                .map(|(_, tag)| Condition::Matches(tag))
                .unwrap_or(Condition::Absent);
            if current != condition {
                return Err(RegisterError::Lost);
            }
            fs::create_dir_all(destination.parent().expect("a hint key has a parent"))
                .map_err(failed)?;
            let pending = self.0.join(format!(".hint-{}", uuid::Uuid::new_v4()));
            let mut file = fs::File::create_new(&pending).map_err(failed)?;
            let written = file.write_all(&bytes);
            drop(file);
            let published = written.and_then(|()| fs::rename(&pending, destination));
            if published.is_err() {
                let _ = fs::remove_file(pending);
            }
            published.map_err(failed)?;
            Ok(Self::tag(&bytes))
        })
    }
    fn get_if_changed<'a>(
        &'a self,
        key: &'a str,
        known: Option<&'a Tag>,
    ) -> BoxFuture<'a, Result<TaggedObject, RegisterError>> {
        Box::pin(async move {
            Ok(match Self::read(&self.0.join(key))? {
                None => TaggedObject::Missing,
                Some((_, tag)) if known == Some(&tag) => TaggedObject::Unchanged,
                Some((bytes, tag)) => TaggedObject::Changed(bytes, tag),
            })
        })
    }
}
