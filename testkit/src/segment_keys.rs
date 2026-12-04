//! An in-memory per-segment key store: the key home of [`crate::MemoryLog`]
//! and of tests that run the Logkeeper log without a real key home.
//!
//! Keys are held per database, as the key home lays them out
//! (`keys/<domain>/db/<db>/seg/<segment>`, SCALE-v1 S4). [`MemorySegmentKeys`]
//! counts what its listings visit, so a test can assert that listing one
//! database never touches another's keys.

use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;
use std::sync::atomic::{AtomicUsize, Ordering};

use logkeeper_contract::BoxFuture;
use logkeeper_contract::{DbId, DbRef, HeadVersion, PoolId, SegmentId};
use logkeeper_contract::{
    Key32, L_KEY, ListedSegmentKey, SegmentKey, SegmentKeyError, SegmentKeys,
};
use parking_lot::Mutex;

enum Entry {
    Live {
        pool: PoolId,
        key: Key32,
        /// `None` models a key written before envelopes recorded the head
        /// version (a crash leftover the collector cannot decide).
        expected: Option<HeadVersion>,
    },
    Deleted,
}

/// In-memory per-segment key store for tests and [`crate::MemoryLog`].
#[derive(Default)]
pub struct MemorySegmentKeys {
    /// Ordered by `(db, segment)`: one database's keys are one range, as one
    /// key-home prefix.
    entries: Mutex<BTreeMap<(DbId, SegmentId), Entry>>,
    created: Mutex<Vec<(SegmentId, [u8; 32])>>,
    /// `list` calls, and the entries those calls visited.
    lists: AtomicUsize,
    listed_entries: AtomicUsize,
    /// `delete` calls.
    deletes: AtomicUsize,
}

impl MemorySegmentKeys {
    pub fn new() -> Self {
        Self::default()
    }

    fn find(&self, segment: SegmentId) -> Option<(DbId, bool)> {
        self.entries
            .lock()
            .iter()
            .find(|((_, s), _)| *s == segment)
            .map(|((db, _), entry)| (*db, matches!(entry, Entry::Live { .. })))
    }

    /// Whether `segment` currently holds a live key (not deleted and not absent).
    pub fn has_live(&self, segment: SegmentId) -> bool {
        matches!(self.find(segment), Some((_, true)))
    }

    /// `segment`'s live key, read synchronously (the reference world's
    /// fault hooks seal records outside an async call).
    pub(crate) fn live_key(&self, segment: SegmentId) -> Option<Key32> {
        self.entries
            .lock()
            .iter()
            .find_map(|((_, s), entry)| match entry {
                Entry::Live { key, .. } if *s == segment => Some(key.clone()),
                _ => None,
            })
    }

    /// Whether `segment`'s key was deleted (tombstoned).
    pub fn is_deleted(&self, segment: SegmentId) -> bool {
        matches!(self.find(segment), Some((_, false)))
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

    /// Plants a live key for `segment` of `db` as a crashed process would
    /// have left it: created, never installed, never recorded by any live
    /// process. `expected: None` models a key whose envelope records no head
    /// version. Refuses like `create`.
    pub fn plant(
        &self,
        db: &DbRef,
        segment: SegmentId,
        expected: Option<HeadVersion>,
        key: &Key32,
    ) -> Result<(), SegmentKeyError> {
        let mut entries = self.entries.lock();
        match entries.get(&(db.db, segment)) {
            Some(Entry::Live { .. }) => Err(SegmentKeyError::Conflict),
            Some(Entry::Deleted) => Err(SegmentKeyError::Punctured),
            None => {
                entries.insert(
                    (db.db, segment),
                    Entry::Live {
                        pool: db.pool.clone(),
                        key: key.clone(),
                        expected,
                    },
                );
                self.created.lock().push((segment, *key.as_bytes()));
                Ok(())
            }
        }
    }

    /// How many `list` calls this store answered.
    pub fn lists(&self) -> usize {
        self.lists.load(Ordering::SeqCst)
    }

    /// How many stored entries (live or deleted) all `list` calls visited:
    /// a listing of one database visits that database's entries only.
    pub fn listed_entries(&self) -> usize {
        self.listed_entries.load(Ordering::SeqCst)
    }

    /// How many `delete` calls this store answered.
    pub fn deletes(&self) -> usize {
        self.deletes.load(Ordering::SeqCst)
    }

    /// How many entries (live or deleted) this store holds for `db`.
    pub fn entries_of(&self, db: &DbRef) -> usize {
        self.entries
            .lock()
            .keys()
            .filter(|(d, _)| *d == db.db)
            .count()
    }
}

impl SegmentKeys for MemorySegmentKeys {
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
        expected: HeadVersion,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        let result = self.plant(db, segment, Some(expected), key);
        Box::pin(async move { result })
    }

    fn get<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
        let result = {
            let entries = self.entries.lock();
            match entries.get(&(db.db, segment)) {
                Some(Entry::Live {
                    pool: stored, key, ..
                }) if *stored == db.pool => Ok(SegmentKey {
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

    fn delete<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        self.entries.lock().insert((db.db, segment), Entry::Deleted);
        Box::pin(async { Ok(()) })
    }

    fn list<'a>(
        &'a self,
        db: &'a DbRef,
    ) -> BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        let listed = {
            let entries = self.entries.lock();
            // The database's own range only, as a prefix listing.
            let range = entries.range((
                Bound::Included((db.db, SegmentId(0))),
                Bound::Included((db.db, SegmentId(u128::MAX))),
            ));
            let mut visited = 0;
            let mut listed = Vec::new();
            for ((_, segment), entry) in range {
                visited += 1;
                if let Entry::Live { expected, .. } = entry {
                    listed.push(ListedSegmentKey {
                        segment: *segment,
                        expected: *expected,
                    });
                }
            }
            self.listed_entries.fetch_add(visited, Ordering::SeqCst);
            listed
        };
        Box::pin(async move { Ok(listed) })
    }
}
