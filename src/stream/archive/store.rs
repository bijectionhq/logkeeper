//! The object-store port (`docs/endgame/IMPLEMENTATION.md` §4.4).
//!
//! Every archive object is created once with `If-None-Match: *` (EA6) and
//! never overwritten (P2, L2). This module and `s3.rs` are the only P2
//! writer modules of the archive (R3). The hint register (`register.rs`) is
//! built on create-only puts too, so no archive object needs a
//! provider-version put.
//!
//! Deletes are the collector's alone (`collector.rs`, R5): trimmed records
//! slices and dominated hint versions after `H_arch`, and every object of a
//! log whose `End{dispose: true}` grant is older than `H_arch`.
//!
//! A store never decides anything: absent, slow or squatted objects cost
//! time; byte comparison or certificate verification decides what counts.
//! The one store fact the collector reads is an object's creation time,
//! which only ever delays a delete (a re-created object is younger).

use std::collections::BTreeMap;
use std::io;
use std::time::SystemTime;

use bytes::Bytes;
use journal_contract::BoxFuture;
use parking_lot::Mutex;

/// The outcome of a create-only `PUT`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Put {
    /// The object did not exist and now holds exactly the bytes sent.
    Created,
    /// An object already exists under the key (`412`). Its bytes are
    /// unknown until read back.
    Exists,
}

/// An object store holding one region's archive bucket.
pub trait ObjectStore: Send + Sync {
    /// Creates `key` only if absent (`If-None-Match: *`).
    fn put_create_only(&self, key: &str, bytes: Bytes) -> BoxFuture<'_, io::Result<Put>>;
    /// The object's bytes, or `None` if it does not exist.
    fn get(&self, key: &str) -> BoxFuture<'_, io::Result<Option<Bytes>>>;
    /// Every key under `prefix`, in ascending byte order.
    fn list(&self, prefix: &str) -> BoxFuture<'_, io::Result<Vec<String>>>;
    /// Every key under `prefix` strictly greater than `after`, ascending.
    /// Stores with server-side `start-after` override this.
    fn list_after<'a>(
        &'a self,
        prefix: &'a str,
        after: &'a str,
    ) -> BoxFuture<'a, io::Result<Vec<String>>> {
        Box::pin(async move {
            let mut keys = self.list(prefix).await?;
            keys.retain(|key| key.as_str() > after);
            Ok(keys)
        })
    }
    /// When the object under `key` was created, by the store's clock, or
    /// `None` if it does not exist.
    fn created(&self, key: &str) -> BoxFuture<'_, io::Result<Option<SystemTime>>>;
    /// Deletes `key`. Absent keys are not an error. Called only by the
    /// collector.
    fn delete(&self, key: &str) -> BoxFuture<'_, io::Result<()>>;
}

/// An in-memory store with the same create-only semantics. For simulation,
/// tests and single-process deployments.
#[derive(Debug, Default)]
pub struct MemoryStore {
    objects: Mutex<BTreeMap<String, (Bytes, SystemTime)>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of objects held.
    pub fn len(&self) -> usize {
        self.objects.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.lock().is_empty()
    }
}

impl ObjectStore for MemoryStore {
    fn put_create_only(&self, key: &str, bytes: Bytes) -> BoxFuture<'_, io::Result<Put>> {
        let key = key.to_owned();
        Box::pin(async move {
            let mut objects = self.objects.lock();
            if objects.contains_key(&key) {
                return Ok(Put::Exists);
            }
            objects.insert(key, (bytes, SystemTime::now()));
            Ok(Put::Created)
        })
    }

    fn get(&self, key: &str) -> BoxFuture<'_, io::Result<Option<Bytes>>> {
        let key = key.to_owned();
        Box::pin(async move { Ok(self.objects.lock().get(&key).map(|(bytes, _)| bytes.clone())) })
    }

    fn created(&self, key: &str) -> BoxFuture<'_, io::Result<Option<SystemTime>>> {
        let key = key.to_owned();
        Box::pin(async move { Ok(self.objects.lock().get(&key).map(|(_, at)| *at)) })
    }

    fn list(&self, prefix: &str) -> BoxFuture<'_, io::Result<Vec<String>>> {
        let prefix = prefix.to_owned();
        Box::pin(async move {
            Ok(self
                .objects
                .lock()
                .range(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
                .map(|(key, _)| key.clone())
                .collect())
        })
    }

    fn list_after<'a>(
        &'a self,
        prefix: &'a str,
        after: &'a str,
    ) -> BoxFuture<'a, io::Result<Vec<String>>> {
        Box::pin(async move {
            let start = if after > prefix { after } else { prefix };
            Ok(self
                .objects
                .lock()
                .range::<str, _>((std::ops::Bound::Excluded(start), std::ops::Bound::Unbounded))
                .take_while(|(key, _)| key.starts_with(prefix))
                .map(|(key, _)| key.clone())
                .collect())
        })
    }

    fn delete(&self, key: &str) -> BoxFuture<'_, io::Result<()>> {
        let key = key.to_owned();
        Box::pin(async move {
            self.objects.lock().remove(&key);
            Ok(())
        })
    }
}
