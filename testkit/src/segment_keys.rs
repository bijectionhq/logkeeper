//! An in-memory per-segment key store: the key home of [`crate::MemoryLog`]
//! and of tests that run the Logkeeper log without a real key home.

use std::collections::HashMap;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::PoolId;
use logkeeper_contract::SegmentId;
use logkeeper_contract::{
    Key32, L_KEY, SegmentKey, SegmentKeyError, SegmentKeys,
};
use parking_lot::Mutex;

enum Entry {
    Live { pool: PoolId, key: Key32 },
    Deleted,
}

/// In-memory per-segment key store for tests and [`crate::MemoryLog`].
#[derive(Default)]
pub struct MemorySegmentKeys {
    entries: Mutex<HashMap<SegmentId, Entry>>,
    created: Mutex<Vec<(SegmentId, [u8; 32])>>,
}

impl MemorySegmentKeys {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `segment` currently holds a live key (not deleted and not absent).
    pub fn has_live(&self, segment: SegmentId) -> bool {
        matches!(self.entries.lock().get(&segment), Some(Entry::Live { .. }))
    }

    /// `segment`'s live key, read synchronously (the reference world's
    /// fault hooks seal records outside an async call).
    pub(crate) fn live_key(&self, segment: SegmentId) -> Option<Key32> {
        match self.entries.lock().get(&segment) {
            Some(Entry::Live { key, .. }) => Some(key.clone()),
            _ => None,
        }
    }

    /// Whether `segment`'s key was deleted (tombstoned).
    pub fn is_deleted(&self, segment: SegmentId) -> bool {
        matches!(self.entries.lock().get(&segment), Some(Entry::Deleted))
    }

    /// Every K_S ever created here, deleted ones included, in creation order.
    pub fn created(&self) -> Vec<(SegmentId, Key32)> {
        self.created
            .lock()
            .iter()
            .map(|(segment, key)| (*segment, Key32::new(*key)))
            .collect()
    }

    /// The K_S-uniqueness invariant: no two K_S ever created here wrap the
    /// same data key, so an orphan K_S decrypts nothing of another segment.
    /// Returns the first pair of segments that share a key.
    pub fn shared_data_key(&self) -> Option<(SegmentId, SegmentId)> {
        let created = self.created.lock();
        let mut seen = HashMap::new();
        for (segment, key) in created.iter() {
            if let Some(first) = seen.insert(*key, *segment) {
                return Some((first, *segment));
            }
        }
        None
    }
}

impl SegmentKeys for MemorySegmentKeys {
    fn create<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        let result = {
            let mut entries = self.entries.lock();
            match entries.get(&segment) {
                Some(Entry::Live { .. }) => Err(SegmentKeyError::Conflict),
                Some(Entry::Deleted) => Err(SegmentKeyError::Punctured),
                None => {
                    entries.insert(
                        segment,
                        Entry::Live {
                            pool: pool.clone(),
                            key: key.clone(),
                        },
                    );
                    self.created.lock().push((segment, *key.as_bytes()));
                    Ok(())
                }
            }
        };
        Box::pin(async move { result })
    }

    fn get<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
        let result = {
            let entries = self.entries.lock();
            match entries.get(&segment) {
                Some(Entry::Live {
                    pool: stored,
                    key,
                }) if stored == pool => Ok(SegmentKey {
                    key: key.clone(),
                    valid_for: L_KEY,
                }),
                Some(Entry::Live { .. }) => {
                    Err(SegmentKeyError::Corrupt("segment key belongs to another pool".into()))
                }
                Some(Entry::Deleted) => Err(SegmentKeyError::Punctured),
                None => Err(SegmentKeyError::NotFound),
            }
        };
        Box::pin(async move { result })
    }

    fn delete<'a>(&'a self, segment: SegmentId) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        self.entries.lock().insert(segment, Entry::Deleted);
        Box::pin(async { Ok(()) })
    }
}
