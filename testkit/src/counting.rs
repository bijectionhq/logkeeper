//! Counting decorators for cost tests (SCALE-v1 S5): each wraps one of the
//! client's ports and counts the requests that pass through it by kind,
//! changing nothing else. `tests/scale.rs` runs one workload over cells of
//! different sizes and compares the counts per operation.
//!
//! - [`CountingPort`]: keeper requests by `SegRequest` kind;
//! - [`CountingHints`]: hint-store GETs, prefix reads, zone listings, puts;
//! - [`CountingRegisters`]: head-register GETs and conditional puts;
//! - [`CountingSegmentKeys`]: key-home creates, gets, deletes, listings.

use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use logkeeper::{
    Condition, HintStore, KeeperPort, Objects, PortError, RegisterError, RegisterStore, Tag,
};
use logkeeper_contract::BoxFuture;
use logkeeper_contract::{
    DbRef, HeadVersion, Key32, KeeperId, KeyDigest, ListedSegmentKey, NodeId, SegmentId,
    SegmentKey, SegmentKeyError, SegmentKeys,
};
use logkeeper_proto::{KeeperHint, SegReply, SegRequest};
use parking_lot::Mutex;

/// Counts by kind; [`Counts::take`] returns them and starts again.
#[derive(Default)]
pub struct Counts(Mutex<BTreeMap<&'static str, usize>>);

impl Counts {
    pub fn add(&self, kind: &'static str) {
        *self.0.lock().entry(kind).or_default() += 1;
    }

    /// The counts so far, by kind (absent: zero).
    pub fn snapshot(&self) -> BTreeMap<&'static str, usize> {
        self.0.lock().clone()
    }

    /// The counts so far, reset to zero.
    pub fn take(&self) -> BTreeMap<&'static str, usize> {
        std::mem::take(&mut *self.0.lock())
    }

    pub fn get(&self, kind: &str) -> usize {
        self.0.lock().get(kind).copied().unwrap_or(0)
    }
}

/// The kind of a keeper request, as [`CountingPort`] counts it.
pub fn request_kind(request: &SegRequest) -> &'static str {
    match request {
        SegRequest::Genesis { .. } => "genesis",
        SegRequest::Append { .. } => "append",
        SegRequest::Beacon { .. } => "beacon",
        SegRequest::Fence { .. } => "fence",
        SegRequest::Repair { .. } => "repair",
        SegRequest::Query { .. } => "query",
        SegRequest::Read { .. } => "read",
        SegRequest::Describe { .. } => "describe",
        SegRequest::Trim { .. } => "trim",
        SegRequest::Drop { .. } => "drop",
        SegRequest::Witness { .. } => "witness",
    }
}

/// A [`KeeperPort`] counting every call by request kind, and the distinct
/// keepers called.
pub struct CountingPort {
    inner: Arc<dyn KeeperPort>,
    pub counts: Counts,
    keepers: Mutex<BTreeMap<KeeperId, usize>>,
}

impl CountingPort {
    pub fn new(inner: Arc<dyn KeeperPort>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            counts: Counts::default(),
            keepers: Mutex::default(),
        })
    }

    /// The distinct keepers called since the last call, reset.
    pub fn take_keepers(&self) -> usize {
        std::mem::take(&mut *self.keepers.lock()).len()
    }
}

impl KeeperPort for CountingPort {
    fn key(&self) -> KeyDigest {
        self.inner.key()
    }

    fn node(&self) -> NodeId {
        self.inner.node()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: SegRequest,
    ) -> BoxFuture<'_, Result<SegReply, PortError>> {
        self.counts.add(request_kind(&request));
        *self.keepers.lock().entry(keeper).or_default() += 1;
        self.inner.call(keeper, request)
    }
}

/// A [`HintStore`] counting `get`, `get_prefix`, `children` and `put`.
pub struct CountingHints {
    inner: Arc<dyn HintStore>,
    pub counts: Counts,
}

impl CountingHints {
    pub fn new(inner: Arc<dyn HintStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            counts: Counts::default(),
        })
    }
}

impl HintStore for CountingHints {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>> {
        self.counts.add("put");
        self.inner.put(key, bytes)
    }

    fn get<'a>(&'a self, key: String) -> BoxFuture<'a, Result<Option<Vec<u8>>, RegisterError>> {
        self.counts.add("get");
        self.inner.get(key)
    }

    fn get_prefix<'a>(&'a self, prefix: String) -> BoxFuture<'a, Result<Objects, RegisterError>> {
        self.counts.add("get_prefix");
        self.inner.get_prefix(prefix)
    }

    fn children<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Vec<String>, RegisterError>> {
        self.counts.add("children");
        self.inner.children(prefix)
    }

    fn publish_in<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
        buckets: u32,
        now_ms: u64,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        self.counts.add("publish");
        self.inner.publish_in(cell, hint, buckets, now_ms)
    }
}

/// A [`RegisterStore`] counting `get` and `put`.
pub struct CountingRegisters {
    inner: Arc<dyn RegisterStore>,
    pub counts: Counts,
}

impl CountingRegisters {
    pub fn new(inner: Arc<dyn RegisterStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            counts: Counts::default(),
        })
    }
}

impl RegisterStore for CountingRegisters {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        self.counts.add("get");
        self.inner.get(key)
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        self.counts.add("put");
        self.inner.put(key, bytes, condition)
    }
}

/// A [`SegmentKeys`] counting `create`, `get`, `delete` and `list`.
pub struct CountingSegmentKeys {
    inner: Arc<dyn SegmentKeys>,
    pub counts: Counts,
}

impl CountingSegmentKeys {
    pub fn new(inner: Arc<dyn SegmentKeys>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            counts: Counts::default(),
        })
    }
}

impl SegmentKeys for CountingSegmentKeys {
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
        expected: HeadVersion,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        self.counts.add("create");
        self.inner.create(db, segment, expected, key)
    }

    fn get<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
        self.counts.add("get");
        self.inner.get(db, segment)
    }

    fn delete<'a>(
        &'a self,
        db: &'a DbRef,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        self.counts.add("delete");
        self.inner.delete(db, segment)
    }

    fn list<'a>(
        &'a self,
        db: &'a DbRef,
    ) -> BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>> {
        self.counts.add("list");
        self.inner.list(db)
    }
}
