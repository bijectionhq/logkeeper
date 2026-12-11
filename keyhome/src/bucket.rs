use std::collections::BTreeMap;

use bytes::Bytes;
use futures::future::BoxFuture;

use logkeeper_proto::{Bucket, Condition, Objects, RegisterError, Tag, Versioning};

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

impl Objects for MemoryKeyBucket {
    fn get<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        let found = self
            .state
            .lock()
            .0
            .get(path)
            .map(|(bytes, tag)| (bytes.clone(), Tag(tag.to_string())));
        Box::pin(async move { Ok(found) })
    }

    fn put_if<'a>(
        &'a self,
        path: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        let written = {
            let mut state = self.state.lock();
            let current = state.0.get(path).map(|(_, tag)| Tag(tag.to_string()));
            let holds = match &condition {
                Condition::Absent => current.is_none(),
                Condition::Matches(tag) => current.as_ref() == Some(tag),
            };
            if holds {
                state.1 += 1;
                let tag = state.1;
                state.0.insert(path.to_owned(), (bytes, tag));
                Ok(Tag(tag.to_string()))
            } else {
                Err(RegisterError::Lost)
            }
        };
        Box::pin(async move { written })
    }
}

impl Bucket for MemoryKeyBucket {
    fn name(&self) -> &str {
        &self.name
    }

    fn versioning(&self) -> BoxFuture<'_, Result<Versioning, RegisterError>> {
        Box::pin(async move { Ok(self.versioning) })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), RegisterError>> {
        self.state.lock().0.remove(path);
        Box::pin(async { Ok(()) })
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<String>, RegisterError>> {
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
    /// Every call refuses [`RegisterError::Busy`].
    pub(crate) down: std::sync::atomic::AtomicBool,
    /// Every write refuses [`RegisterError::Busy`] without taking effect.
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
impl Objects for FlakyBucket {
    fn get<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        if self.is_down() {
            return Box::pin(async { Err(RegisterError::Busy) });
        }
        self.inner.get(path)
    }

    fn put_if<'a>(
        &'a self,
        path: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        self.puts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.is_down() || self.refuse_puts.load(std::sync::atomic::Ordering::SeqCst) {
            return Box::pin(async { Err(RegisterError::Busy) });
        }
        self.inner.put_if(path, bytes, condition)
    }
}

#[cfg(test)]
impl Bucket for FlakyBucket {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn versioning(&self) -> BoxFuture<'_, Result<Versioning, RegisterError>> {
        self.inner.versioning()
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), RegisterError>> {
        if self.is_down() {
            return Box::pin(async { Err(RegisterError::Busy) });
        }
        self.inner.delete(path)
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<String>, RegisterError>> {
        if self.is_down() {
            return Box::pin(async { Err(RegisterError::Busy) });
        }
        self.inner.list(prefix)
    }
}
