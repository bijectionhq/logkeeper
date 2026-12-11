use std::collections::BTreeMap;

use bytes::Bytes;
use futures::future::BoxFuture;

use crate::{Error, Result};

/// An object's entity tag, which a conditional write names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag(pub String);

/// What a conditional write requires of the object it replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Precondition {
    Absent,
    Matches(Tag),
}

/// Whether a bucket keeps the versions an overwrite leaves behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Versioning {
    Unversioned,
    Versioned,
    /// Neither the client nor the deployment can guarantee it is unversioned.
    Unknown,
}

/// One of the key home's two buckets.
pub trait KeyBucket: Send + Sync {
    /// The bucket's name, which two key-home buckets never share.
    fn name(&self) -> &str;

    fn versioning(&self) -> BoxFuture<'_, Result<Versioning>>;

    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>>>;

    /// Writes `bytes` at `path`, refusing [`Error::Conflict`] where `condition` does not hold.
    fn put<'a>(
        &'a self,
        path: &'a str,
        bytes: Bytes,
        condition: Option<Precondition>,
    ) -> BoxFuture<'a, Result<Tag>>;

    /// Deletes the object at `path`, unconditionally; a missing object is deleted already.
    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>>;

    /// The paths of the objects under `prefix` (a path ending in `/`), in any order. It reads that prefix only, never
    /// the rest of the bucket: a per-database listing costs what that database holds (SCALE-v1 S4).
    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<String>>>;
}

/// An in-memory bucket, for tests and single-process tools.
pub struct MemoryKeyBucket {
    name: String,
    versioning: Versioning,
    state: parking_lot::Mutex<(BTreeMap<String, (Bytes, u64)>, u64)>,
}

impl MemoryKeyBucket {
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_versioning(name, Versioning::Unversioned)
    }

    pub fn with_versioning(name: impl Into<String>, versioning: Versioning) -> Self {
        Self {
            name: name.into(),
            versioning,
            state: parking_lot::Mutex::default(),
        }
    }

    /// Every path the bucket holds.
    pub fn paths(&self) -> Vec<String> {
        self.state.lock().0.keys().cloned().collect()
    }
}

impl KeyBucket for MemoryKeyBucket {
    fn name(&self) -> &str {
        &self.name
    }

    fn versioning(&self) -> BoxFuture<'_, Result<Versioning>> {
        Box::pin(async move { Ok(self.versioning) })
    }

    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>>> {
        let found = self
            .state
            .lock()
            .0
            .get(path)
            .map(|(bytes, tag)| (bytes.clone(), Tag(tag.to_string())));
        Box::pin(async move { Ok(found) })
    }

    fn put<'a>(
        &'a self,
        path: &'a str,
        bytes: Bytes,
        condition: Option<Precondition>,
    ) -> BoxFuture<'a, Result<Tag>> {
        let written = {
            let mut state = self.state.lock();
            let current = state.0.get(path).map(|(_, tag)| Tag(tag.to_string()));
            let holds = match &condition {
                None => true,
                Some(Precondition::Absent) => current.is_none(),
                Some(Precondition::Matches(tag)) => current.as_ref() == Some(tag),
            };
            if holds {
                state.1 += 1;
                let tag = state.1;
                state.0.insert(path.to_owned(), (bytes, tag));
                Ok(Tag(tag.to_string()))
            } else {
                Err(Error::Conflict)
            }
        };
        Box::pin(async move { written })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        self.state.lock().0.remove(path);
        Box::pin(async { Ok(()) })
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        // A range over the ordered map: only the prefix's own entries are visited.
        let found = self
            .state
            .lock()
            .0
            .range::<str, _>((
                std::ops::Bound::Included(prefix),
                std::ops::Bound::Unbounded,
            ))
            .take_while(|(path, _)| path.starts_with(prefix))
            .map(|(path, _)| path.clone())
            .collect();
        Box::pin(async move { Ok(found) })
    }
}

/// A bucket over [`MemoryKeyBucket`] that can be taken out of reach, wholly or for writes only, and counts the writes
/// asked of it, for the tests of the key home's two-bucket guarantee.
#[cfg(test)]
pub(crate) struct FlakyBucket {
    pub(crate) inner: MemoryKeyBucket,
    /// Every call refuses [`Error::Unavailable`].
    pub(crate) down: std::sync::atomic::AtomicBool,
    /// Every write refuses [`Error::Unavailable`] without taking effect.
    pub(crate) refuse_puts: std::sync::atomic::AtomicBool,
    /// The writes asked of it, refused ones included.
    pub(crate) puts: std::sync::atomic::AtomicU64,
}

#[cfg(test)]
impl FlakyBucket {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            inner: MemoryKeyBucket::new(name),
            down: Default::default(),
            refuse_puts: Default::default(),
            puts: Default::default(),
        }
    }

    pub(crate) fn set_down(&self, down: bool) {
        self.down.store(down, std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn set_refuse_puts(&self, refuse: bool) {
        self.refuse_puts
            .store(refuse, std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn puts(&self) -> u64 {
        self.puts.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn is_down(&self) -> bool {
        self.down.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
impl KeyBucket for FlakyBucket {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn versioning(&self) -> BoxFuture<'_, Result<Versioning>> {
        self.inner.versioning()
    }

    fn get<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>>> {
        if self.is_down() {
            return Box::pin(async { Err(Error::Unavailable("the bucket is down".into())) });
        }
        self.inner.get(path)
    }

    fn put<'a>(
        &'a self,
        path: &'a str,
        bytes: Bytes,
        condition: Option<Precondition>,
    ) -> BoxFuture<'a, Result<Tag>> {
        self.puts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.is_down() || self.refuse_puts.load(std::sync::atomic::Ordering::SeqCst) {
            return Box::pin(async {
                Err(Error::Unavailable("the bucket refused the write".into()))
            });
        }
        self.inner.put(path, bytes, condition)
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<()>> {
        if self.is_down() {
            return Box::pin(async { Err(Error::Unavailable("the bucket is down".into())) });
        }
        self.inner.delete(path)
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        if self.is_down() {
            return Box::pin(async { Err(Error::Unavailable("the bucket is down".into())) });
        }
        self.inner.list(prefix)
    }
}
