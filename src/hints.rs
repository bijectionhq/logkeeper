//! Keeper hints, the client's side (SCALE-v1 S1, v1.1 S6): reading the
//! summaries keepers keep at `hint/<cell>/<zone>/b<p>/_members` and choosing
//! members from them. Nothing else lists keepers: there is no central
//! roster, and no node reads the whole cell.
//!
//! A zone's buckets form a binary trie over hash bits (extendible hashing,
//! `logkeeper_proto::HintBucket`). A node targets `NODE_BUCKETS` hash points
//! per zone, `t = h(node, zone, i)` ([`node_target`]), and for each walks
//! to `t`'s leaf from the depth that point last found its leaf at
//! ([`BucketDepths`], the root at first): `Split` descends along `t`'s next
//! bit, a missing bucket ascends one level ([`read_leaf`],
//! `logkeeper_proto::bucket_step`). In steady state that is one GET per
//! target, `NODE_BUCKETS × zones` per refresh, and a leaf holds at most
//! `MAX_BUCKET_MEMBERS` (64) hints, whatever the number of keepers and
//! databases ([`node_hints`]); after the cell grows, a walk costs
//! `O(log(keepers / 64))` reads once.
//!
//! A hint is liveness only: a node chooses a new segment's members from hints
//! by rendezvous hashing ([`KeeperSet::choose`]); a stale hint (or a stale
//! summary) naming a dead, drained or withdrawn keeper costs a failed
//! genesis and a fall-over to the next candidate of that zone, never safety.
//! Keepers still refuse a genesis without three distinct zones, by their own
//! certificates.
//!
//! The record's format is `logkeeper-proto`'s (`KeeperHint`, `HintState`,
//! `BucketSummary`); the keeper's publishing round is `logkeeper-server`'s.

use std::collections::{BTreeMap, HashMap};

use logkeeper_contract::BoxFuture;
use logkeeper_contract::{KeeperId, Member, NodeId};
use logkeeper_law as law;
use parking_lot::Mutex;

use logkeeper_proto::{
    BucketMembers, BucketStep, BucketSummary, HINT_HASH_BITS, HintBucket, KeeperHint, LeafWrite,
    MAX_BUCKET_READS, bucket_step, hint_hash, hint_key, hint_members_key, hint_object_key,
    hint_prefix, leaf_write,
};

use crate::log::{Candidate, KeeperSet, rank_score};
use crate::register::RegisterError;

pub type Objects = Vec<(String, Vec<u8>)>;

/// Where keepers publish hints and nodes read them.
pub trait HintStore: Send + Sync {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>>;

    /// One object's bytes (one GET), `None` if it does not exist.
    fn get<'a>(&'a self, key: String) -> BoxFuture<'a, Result<Option<Vec<u8>>, RegisterError>>;

    /// Every object under `prefix` (a LIST of that prefix and a GET of each
    /// object). Not used to read hints.
    fn get_prefix<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Objects, RegisterError>>;

    /// The names of the immediate "directories" under `prefix` (a LIST with
    /// delimiter `/`): a node lists `hint/<cell>/` for the cell's zones.
    fn children<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Vec<String>, RegisterError>>;

    /// Joins `hint` to its leaf at `now_ms` (walking from the root, splitting
    /// a leaf it would overfill: children first, then the parent's `Split`,
    /// S6) and writes the hint beside it (read, merge, write: no
    /// compare-and-set here, so a concurrent publisher may lose its entry
    /// until its next round). For tools and tests: a keeper's own round is
    /// `logkeeper-server`'s `Advertiser`, which writes by compare-and-set.
    fn publish_at<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
        now_ms: u64,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        Box::pin(async move {
            let hash = hint_hash(hint.keeper);
            for _ in 0..=HINT_HASH_BITS {
                let (bucket, members) = walk(self, cell, &hint.zone, hash, 0).await?;
                match leaf_write(bucket, members.unwrap_or_default().join(hint, now_ms)) {
                    LeafWrite::Leaf(members) => {
                        let summary = BucketSummary::Leaf(members).bytes();
                        self.put(hint_members_key(cell, &hint.zone, bucket), summary).await?;
                        return self.put(hint_key(cell, bucket, hint), hint.bytes()).await;
                    }
                    LeafWrite::Split { depth, children } => {
                        for (child, members) in children {
                            let summary = BucketSummary::Leaf(members).bytes();
                            self.put(hint_members_key(cell, &hint.zone, child), summary).await?;
                        }
                        let parent = BucketSummary::Split { depth }.bytes();
                        self.put(hint_members_key(cell, &hint.zone, bucket), parent).await?;
                    }
                }
            }
            Ok(())
        })
    }

    /// [`HintStore::publish_at`] at the hint's own clock (`now_ms = 0`:
    /// nothing is pruned).
    fn publish<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        self.publish_at(cell, hint, 0)
    }
}

/// S6: the walk toward `target` in `zone` from depth `start`
/// ([`bucket_step`]): one GET per bucket read, at most
/// `MAX_BUCKET_READS`. The bucket it ended at and, if that is a leaf, its
/// members (all of them, past TTL too). A walk that ends empty (no root,
/// or a split's child not readable yet) has no members.
async fn walk<S: HintStore + ?Sized>(
    store: &S,
    cell: &str,
    zone: &str,
    target: u64,
    start: u32,
) -> Result<(HintBucket, Option<BucketMembers>), RegisterError> {
    let mut bucket = HintBucket::of(target, start);
    let mut descending = false;
    for _ in 0..MAX_BUCKET_READS {
        let summary = store
            .get(hint_members_key(cell, zone, bucket))
            .await?
            .and_then(|bytes| BucketSummary::decode(&bytes));
        match bucket_step(target, bucket, descending, summary.as_ref()) {
            BucketStep::Found => {
                return Ok(match summary {
                    Some(BucketSummary::Leaf(members)) => (bucket, Some(members)),
                    _ => (bucket, None),
                });
            }
            BucketStep::Read {
                bucket: next,
                descending: down,
            } => {
                bucket = next;
                descending = down;
            }
            BucketStep::Empty => return Ok((bucket, None)),
        }
    }
    Ok((bucket, None))
}

/// In-memory hints, for tests.
#[derive(Default)]
pub struct MemoryHints {
    hints: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryHints {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn delete(&self, key: &str) {
        self.hints.lock().remove(key);
    }
}

/// [`HintStore::publish_at`] on one map, under its lock.
fn publish_map(hints: &mut BTreeMap<String, Vec<u8>>, cell: &str, hint: &KeeperHint, now_ms: u64) {
    let hash = hint_hash(hint.keeper);
    let zone = hint.zone.as_str();
    for _ in 0..=HINT_HASH_BITS {
        let (mut bucket, mut descending, mut found) = (HintBucket::ROOT, false, None);
        for _ in 0..MAX_BUCKET_READS {
            let summary = hints
                .get(&hint_members_key(cell, zone, bucket))
                .and_then(|bytes| BucketSummary::decode(bytes));
            match bucket_step(hash, bucket, descending, summary.as_ref()) {
                BucketStep::Found => {
                    if let Some(BucketSummary::Leaf(members)) = summary {
                        found = Some(members);
                    }
                    break;
                }
                BucketStep::Read {
                    bucket: next,
                    descending: down,
                } => {
                    bucket = next;
                    descending = down;
                }
                BucketStep::Empty => break,
            }
        }
        match leaf_write(bucket, found.unwrap_or_default().join(hint, now_ms)) {
            LeafWrite::Leaf(members) => {
                hints.insert(
                    hint_members_key(cell, zone, bucket),
                    BucketSummary::Leaf(members).bytes(),
                );
                hints.insert(hint_key(cell, bucket, hint), hint.bytes());
                return;
            }
            LeafWrite::Split { depth, children } => {
                for (child, members) in children {
                    hints.insert(
                        hint_members_key(cell, zone, child),
                        BucketSummary::Leaf(members).bytes(),
                    );
                }
                hints.insert(
                    hint_members_key(cell, zone, bucket),
                    BucketSummary::Split { depth }.bytes(),
                );
            }
        }
    }
}

impl HintStore for MemoryHints {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>> {
        Box::pin(async move {
            self.hints.lock().insert(key, bytes);
            Ok(())
        })
    }

    fn get<'a>(&'a self, key: String) -> BoxFuture<'a, Result<Option<Vec<u8>>, RegisterError>> {
        Box::pin(async move { Ok(self.hints.lock().get(&key).cloned()) })
    }

    fn get_prefix<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Objects, RegisterError>> {
        Box::pin(async move {
            Ok(self
                .hints
                .lock()
                .range(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
                .map(|(key, bytes)| (key.clone(), bytes.clone()))
                .collect())
        })
    }

    fn children<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Vec<String>, RegisterError>> {
        Box::pin(async move {
            let mut names: Vec<String> = Vec::new();
            for key in self
                .hints
                .lock()
                .range(prefix.clone()..)
                .map(|(key, _)| key)
                .take_while(|key| key.starts_with(&prefix))
            {
                if let Some((name, _)) = key[prefix.len()..].split_once('/') {
                    if names.last().map(String::as_str) != Some(name) {
                        names.push(name.to_owned());
                    }
                }
            }
            Ok(names)
        })
    }

    fn publish_at<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
        now_ms: u64,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        // Atomic under the lock: concurrent test publishers never lose an entry.
        Box::pin(async move {
            publish_map(&mut self.hints.lock(), cell, hint, now_ms);
            Ok(())
        })
    }
}

/// `t = h(node, zone, i)`: `node`'s `i`-th hash point in `zone` (S6), a
/// rendezvous score over the node, the zone and `i`.
pub fn node_target(node: NodeId, zone: &str, i: usize) -> u64 {
    let i = u32::try_from(i).unwrap_or(u32::MAX);
    rank_score(&[&node.0.to_be_bytes(), zone.as_bytes(), &i.to_be_bytes()])
}

/// S6: per zone, the depth at which each of a node's hash points last found
/// its leaf: where its next walk starts (the root at first). A zone's
/// leaves can sit at different depths, so the cache keeps one depth per
/// hash point, which makes a steady-state refresh one GET per target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketDepths(HashMap<String, Vec<u32>>);

impl BucketDepths {
    /// The cached depths of `zone`'s first `targets` hash points.
    fn zone(&mut self, zone: &str, targets: usize) -> &mut Vec<u32> {
        let depths = self.0.entry(zone.to_owned()).or_default();
        depths.resize(targets, 0);
        depths
    }
}

/// S6: the live members of `target`'s leaf in `zone` at `now_ms`, walking
/// from depth `start`, and the leaf's bucket (whose depth is where the next
/// walk for `target` starts). A missing bucket reads as empty, or as "ascend"
/// while the walk ascends; a leaf summary is one GET.
pub async fn read_leaf(
    store: &dyn HintStore,
    cell: &str,
    zone: &str,
    target: u64,
    start: u32,
    now_ms: u64,
) -> Result<(HintBucket, Vec<KeeperHint>), RegisterError> {
    let (bucket, members) = walk(store, cell, zone, target, start).await?;
    let live = members
        .map(|members| {
            members
                .live(now_ms)
                .filter(|hint| hint.zone == zone)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Ok((bucket, live))
}

/// A live hint a node read, with the rank of the leaf it came from among
/// that zone's non-empty leaves the node read (0 first: its first hash
/// point's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedHint {
    pub hint: KeeperHint,
    pub rank: u32,
}

/// S6: the live hints `node` reads in `cell`: per zone (one delimiter LIST
/// of `hint/<cell>/`), the leaves of its `node_buckets` hash points
/// ([`node_target`], [`read_leaf`]), each walked from its cached depth in
/// `depths` and the depth found left there. Two points in one leaf read it
/// twice but count it once. In steady state, `node_buckets` GETs per zone.
pub async fn node_hints(
    store: &dyn HintStore,
    cell: &str,
    node: NodeId,
    node_buckets: usize,
    depths: &mut BucketDepths,
    now_ms: u64,
) -> Result<Vec<RankedHint>, RegisterError> {
    let zones = store.children(hint_prefix(cell)).await?;
    let mut out = Vec::new();
    for zone in zones {
        let cached = depths.zone(&zone, node_buckets);
        let mut leaves: Vec<HintBucket> = Vec::new();
        for (i, depth) in cached.iter_mut().enumerate() {
            let target = node_target(node, &zone, i);
            let (leaf, members) = read_leaf(store, cell, &zone, target, *depth, now_ms).await?;
            *depth = leaf.depth();
            if members.is_empty() || leaves.contains(&leaf) {
                continue;
            }
            let rank = u32::try_from(leaves.len()).unwrap_or(u32::MAX);
            leaves.push(leaf);
            out.extend(members.into_iter().map(|hint| RankedHint { hint, rank }));
        }
    }
    Ok(out)
}

/// S6 member lookup in one zone: `keeper`'s live hint, found by one GET of
/// its hint object in its bucket at depth `start` (the steady state), or
/// else by the walk to `h(keeper)`'s leaf from `start`, whose summary holds
/// it ([`law::member_lookup`]); and the depth to start from next time. At
/// most [`law::MEMBER_LOOKUP_READS`] GETs, no listing.
pub async fn resolve_member(
    store: &dyn HintStore,
    cell: &str,
    zone: &str,
    keeper: KeeperId,
    start: u32,
    now_ms: u64,
) -> Result<(Option<KeeperHint>, u32), RegisterError> {
    let hash = hint_hash(keeper);
    let usable = |hint: &KeeperHint| hint.keeper == keeper && hint.zone == zone && hint.live(now_ms);
    let direct = store
        .get(hint_object_key(cell, zone, HintBucket::of(hash, start), keeper))
        .await?
        .and_then(|bytes| KeeperHint::decode(&bytes))
        .filter(|hint| usable(hint));
    let (depth, walk_on) = law::member_lookup(start, direct.is_some());
    if !walk_on {
        return Ok((direct, depth));
    }
    let (leaf, members) = walk(store, cell, zone, hash, depth).await?;
    let found = members.and_then(|members| members.hints.into_iter().find(|hint| usable(hint)));
    Ok((found, leaf.depth()))
}

/// S6: finds the address of a segment member this node's own leaves do not
/// hold (a segment another node placed), for failover reads, fences and
/// repair: per zone, [`resolve_member`] from the zone's cached depth, the
/// zone the keeper was last found in first. A found hint is cached until it
/// expires, so a member costs at most `MEMBER_LOOKUP_READS` GETs per zone
/// once, one GET in steady state, then none until its hint's TTL.
pub struct MemberLookup {
    store: std::sync::Arc<dyn HintStore>,
    cell: String,
    zones: Mutex<Vec<String>>,
    depths: Mutex<HashMap<String, u32>>,
    found: Mutex<HashMap<KeeperId, KeeperHint>>,
}

impl MemberLookup {
    pub fn new(store: std::sync::Arc<dyn HintStore>, cell: impl Into<String>) -> Self {
        Self {
            store,
            cell: cell.into(),
            zones: Mutex::default(),
            depths: Mutex::default(),
            found: Mutex::default(),
        }
    }

    /// The cell's zones, where a lookup searches.
    pub fn set_zones(&self, zones: Vec<String>) {
        *self.zones.lock() = zones;
    }

    /// `keeper`'s live hint at `now_ms`, from the cache or the hint store;
    /// `None` if no zone's trie holds it live.
    pub async fn hint(
        &self,
        keeper: KeeperId,
        now_ms: u64,
    ) -> Result<Option<KeeperHint>, RegisterError> {
        let last_zone = match self.found.lock().get(&keeper) {
            Some(hint) if hint.live(now_ms) => return Ok(Some(hint.clone())),
            Some(hint) => Some(hint.zone.clone()),
            None => None,
        };
        let mut zones = self.zones.lock().clone();
        if let Some(zone) = last_zone {
            zones.retain(|z| *z != zone);
            zones.insert(0, zone);
        }
        for zone in zones {
            let start = self.depths.lock().get(&zone).copied().unwrap_or(0);
            let (hint, depth) =
                resolve_member(self.store.as_ref(), &self.cell, &zone, keeper, start, now_ms).await?;
            self.depths.lock().insert(zone, depth);
            if let Some(hint) = hint {
                self.found.lock().insert(keeper, hint.clone());
                return Ok(Some(hint));
            }
        }
        Ok(None)
    }
}

/// S2: the keepers a node may place new segments on: the eligible hints it
/// read, with their load, capacity and bucket rank.
pub fn keeper_set_ranked(hints: &[RankedHint], now_ms: u64) -> KeeperSet {
    KeeperSet::ranked(
        hints
            .iter()
            .filter(|ranked| ranked.hint.eligible(now_ms))
            .map(|ranked| Candidate {
                member: Member {
                    keeper: ranked.hint.keeper,
                    zone: ranked.hint.zone.clone(),
                },
                load: ranked.hint.load,
                capacity: ranked.hint.capacity,
                rank: ranked.rank,
                state: ranked.hint.state,
            })
            .collect(),
    )
}

/// The keepers a node may place new segments on: the eligible hints, with
/// their load and capacity, all in one bucket.
pub fn keeper_set(hints: &[KeeperHint], now_ms: u64) -> KeeperSet {
    KeeperSet::ranked(
        hints
            .iter()
            .filter(|hint| hint.eligible(now_ms))
            .map(|hint| Candidate {
                member: Member {
                    keeper: hint.keeper,
                    zone: hint.zone.clone(),
                },
                load: hint.load,
                capacity: hint.capacity,
                rank: 0,
                state: hint.state,
            })
            .collect(),
    )
}

#[cfg(feature = "s3")]
pub use s3::S3Hints;

#[cfg(feature = "s3")]
mod s3 {
    use aws_sdk_s3::Client;
    use aws_sdk_s3::primitives::ByteStream;
    use logkeeper_contract::BoxFuture;

    use super::{HintStore, Objects};
    use crate::register::RegisterError;

    #[derive(Clone, Debug)]
    pub struct S3Hints {
        client: Client,
        bucket: String,
    }

    impl S3Hints {
        pub fn new(client: Client, bucket: impl Into<String>) -> Self {
            Self {
                client,
                bucket: bucket.into(),
            }
        }

        pub async fn from_env(bucket: impl Into<String>) -> Self {
            let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
            Self::new(Client::new(&config), bucket)
        }
    }

    fn failed(error: impl std::fmt::Display) -> RegisterError {
        let text = error.to_string();
        if text.contains("SlowDown") || text.contains("503") {
            RegisterError::Busy
        } else {
            RegisterError::Failed(text)
        }
    }

    impl S3Hints {
        async fn keys(&self, prefix: &str) -> Result<Vec<String>, RegisterError> {
            let mut keys = Vec::new();
            let mut pages = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(prefix)
                .into_paginator()
                .send();
            while let Some(page) = pages.next().await {
                let page = page.map_err(failed)?;
                keys.extend(
                    page.contents()
                        .iter()
                        .filter_map(|o| o.key().map(str::to_owned)),
                );
            }
            Ok(keys)
        }

        async fn object(&self, key: &str) -> Result<Option<Vec<u8>>, RegisterError> {
            let output = match self.client.get_object().bucket(&self.bucket).key(key).send().await {
                Ok(output) => output,
                Err(error) if error.raw_response().map(|r| r.status().as_u16()) == Some(404) => {
                    return Ok(None);
                }
                Err(error) => return Err(failed(error)),
            };
            Ok(Some(
                output
                    .body
                    .collect()
                    .await
                    .map_err(failed)?
                    .into_bytes()
                    .to_vec(),
            ))
        }
    }

    impl HintStore for S3Hints {
        fn put<'a>(
            &'a self,
            key: String,
            bytes: Vec<u8>,
        ) -> BoxFuture<'a, Result<(), RegisterError>> {
            Box::pin(async move {
                self.client
                    .put_object()
                    .bucket(&self.bucket)
                    .key(key)
                    .body(ByteStream::from(bytes))
                    .send()
                    .await
                    .map(|_| ())
                    .map_err(failed)
            })
        }

        fn get_prefix<'a>(
            &'a self,
            prefix: String,
        ) -> BoxFuture<'a, Result<Objects, RegisterError>> {
            Box::pin(async move {
                let mut keys = self.keys(&prefix).await?;
                keys.sort();
                let mut out = Vec::with_capacity(keys.len());
                for key in keys {
                    // An object deleted between LIST and GET is skipped.
                    if let Some(bytes) = self.object(&key).await? {
                        out.push((key, bytes));
                    }
                }
                Ok(out)
            })
        }

        fn get<'a>(
            &'a self,
            key: String,
        ) -> BoxFuture<'a, Result<Option<Vec<u8>>, RegisterError>> {
            Box::pin(async move { self.object(&key).await })
        }

        fn children<'a>(
            &'a self,
            prefix: String,
        ) -> BoxFuture<'a, Result<Vec<String>, RegisterError>> {
            Box::pin(async move {
                let mut names = Vec::new();
                let mut pages = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(&prefix)
                    .delimiter("/")
                    .into_paginator()
                    .send();
                while let Some(page) = pages.next().await {
                    let page = page.map_err(failed)?;
                    names.extend(page.common_prefixes().iter().filter_map(|common| {
                        common
                            .prefix()
                            .and_then(|p| p.strip_prefix(prefix.as_str()))
                            .map(|p| p.trim_end_matches('/').to_owned())
                    }));
                }
                Ok(names)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use logkeeper_proto::{HintState, MAX_BUCKET_MEMBERS};

    use super::*;

    /// Counts requests: GETs, prefix reads and zone listings.
    #[derive(Default)]
    struct Counting {
        inner: MemoryHints,
        gets: AtomicUsize,
        prefixes: AtomicUsize,
        listings: AtomicUsize,
    }

    impl HintStore for Counting {
        fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>> {
            self.inner.put(key, bytes)
        }
        fn get<'a>(&'a self, key: String) -> BoxFuture<'a, Result<Option<Vec<u8>>, RegisterError>> {
            self.gets.fetch_add(1, Ordering::Relaxed);
            self.inner.get(key)
        }
        fn get_prefix<'a>(&'a self, prefix: String) -> BoxFuture<'a, Result<Objects, RegisterError>> {
            self.prefixes.fetch_add(1, Ordering::Relaxed);
            self.inner.get_prefix(prefix)
        }
        fn children<'a>(&'a self, prefix: String) -> BoxFuture<'a, Result<Vec<String>, RegisterError>> {
            self.listings.fetch_add(1, Ordering::Relaxed);
            self.inner.children(prefix)
        }
        fn publish_at<'a>(
            &'a self,
            cell: &'a str,
            hint: &'a KeeperHint,
            now_ms: u64,
        ) -> BoxFuture<'a, Result<(), RegisterError>> {
            self.inner.publish_at(cell, hint, now_ms)
        }
    }

    impl Counting {
        fn reset(&self) -> (usize, usize, usize) {
            (
                self.gets.swap(0, Ordering::Relaxed),
                self.prefixes.swap(0, Ordering::Relaxed),
                self.listings.swap(0, Ordering::Relaxed),
            )
        }
    }

    fn hint(k: u128, zones: u128) -> KeeperHint {
        KeeperHint::of(
            KeeperId(k),
            format!("z{}", k % zones),
            format!("h:{k}"),
            HintState::Active,
            10_000,
            100,
        )
    }

    async fn cell(keepers: u128, zones: u128) -> Counting {
        let store = Counting::default();
        for k in 1..=keepers {
            store.publish_at("c", &hint(k, zones), 0).await.unwrap();
        }
        store.reset();
        store
    }

    /// Every summary of `zone` that is a leaf, with its member count.
    fn leaves(store: &Counting, zone: &str) -> Vec<(String, usize)> {
        let prefix = format!("hint/c/{zone}/");
        store
            .inner
            .hints
            .lock()
            .iter()
            .filter(|(key, _)| key.starts_with(&prefix) && key.ends_with(MEMBERS_OBJECT))
            .filter_map(|(key, bytes)| match BucketSummary::decode(bytes)? {
                BucketSummary::Leaf(members) => Some((key.clone(), members.hints.len())),
                BucketSummary::Split { .. } => None,
            })
            .collect()
    }

    /// S6: whatever the number of keepers, no leaf holds more than 64; a
    /// first refresh walks down once, and every later refresh is exactly
    /// one GET per hash point per zone.
    #[tokio::test]
    async fn a_steady_refresh_is_one_get_per_target_and_leaves_stay_small() {
        let mut steady = Vec::new();
        for keepers in [30u128, 600, 3_000] {
            let store = cell(keepers, 3).await;
            for zone in ["z0", "z1", "z2"] {
                let leaves = leaves(&store, zone);
                assert!(!leaves.is_empty());
                assert!(leaves.iter().all(|(_, n)| *n <= MAX_BUCKET_MEMBERS), "{keepers}: {leaves:?}");
            }
            let mut depths = BucketDepths::default();
            let read = node_hints(&store, "c", NodeId(5), 3, &mut depths, 1).await.unwrap();
            let (first, prefixes, listings) = store.reset();
            assert_eq!((prefixes, listings), (0, 1));
            assert!(first >= 3 * 3);
            let again = node_hints(&store, "c", NodeId(5), 3, &mut depths, 1).await.unwrap();
            let (gets, _, _) = store.reset();
            assert_eq!(gets, 3 * 3, "{keepers} keepers: one GET per target");
            assert_eq!(again, read);
            let mut per_zone: HashMap<String, BTreeSet<u32>> = HashMap::new();
            for ranked in &read {
                assert!(ranked.rank < 3);
                per_zone.entry(ranked.hint.zone.clone()).or_default().insert(ranked.rank);
            }
            assert!(read.len() <= 3 * 3 * MAX_BUCKET_MEMBERS);
            steady.push(gets);
        }
        assert!(steady.windows(2).all(|w| w[0] == w[1]));
    }

    /// S6: a walk from too deep a cached depth ascends; one from the root
    /// descends; a missing root reads as an empty zone.
    #[tokio::test]
    async fn a_walk_ascends_on_missing_and_descends_on_split() {
        let store = cell(3_000, 3).await;
        let target = node_target(NodeId(5), "z0", 0);
        let (leaf, members) = read_leaf(&store, "c", "z0", target, 0, 1).await.unwrap();
        assert!(leaf.depth() > 0, "1,000 keepers per zone split the root");
        assert!(!members.is_empty());
        store.reset();
        let (deep, again) = read_leaf(&store, "c", "z0", target, leaf.depth() + 3, 1).await.unwrap();
        assert_eq!((deep, &again), (leaf, &members));
        assert_eq!(store.reset().0, 4, "three ascents and the leaf");
        let (root, none) = read_leaf(&store, "c", "nowhere", target, 0, 1).await.unwrap();
        assert_eq!((root, none.len()), (HintBucket::ROOT, 0));
        assert_eq!(store.reset().0, 1);
        // Past every member's TTL the leaf reads as empty.
        assert!(read_leaf(&store, "c", "z0", target, 0, 10_000).await.unwrap().1.is_empty());
    }

    /// S6: a split that happens between two refreshes is followed: the
    /// cached depth finds `Split` and descends one level.
    #[tokio::test]
    async fn a_split_between_refreshes_is_followed() {
        let store = cell(60, 1).await;
        let mut depths = BucketDepths::default();
        let before = node_hints(&store, "c", NodeId(5), 1, &mut depths, 1).await.unwrap();
        assert_eq!(before.len(), 60);
        assert_eq!(depths.zone("z0", 1)[0], 0);
        for k in 61..=80 {
            store.publish_at("c", &hint(k, 1), 0).await.unwrap();
        }
        store.reset();
        let after = node_hints(&store, "c", NodeId(5), 1, &mut depths, 1).await.unwrap();
        assert!(!after.is_empty() && after.len() <= MAX_BUCKET_MEMBERS);
        assert!(depths.zone("z0", 1)[0] >= 1);
        assert!(store.reset().0 >= 2, "the root's Split, then the child");
    }

    /// S6 member lookup: a keeper outside the node's leaves is found in a
    /// bounded number of GETs, one GET once the zone's depth is cached, and
    /// none while its hint is live.
    #[tokio::test]
    async fn a_member_outside_the_nodes_leaves_is_found_in_bounded_gets() {
        let store = std::sync::Arc::new(cell(3_000, 3).await);
        let lookup = MemberLookup::new(store.clone(), "c");
        lookup.set_zones(vec!["z0".into(), "z1".into(), "z2".into()]);
        let first = lookup.hint(KeeperId(1_234), 1).await.unwrap().unwrap();
        assert_eq!(first.address, "h:1234");
        let cold = store.reset().0;
        assert!(cold <= 3 * law::MEMBER_LOOKUP_READS as usize, "{cold} GETs");
        assert_eq!(store.reset().1, 0, "no listing");
        assert_eq!(lookup.hint(KeeperId(1_234), 1).await.unwrap(), Some(first));
        assert_eq!(store.reset().0, 0, "cached until the hint's TTL");
        // Steady state: from the depth of its leaf, where its last renew
        // wrote its hint object, one GET.
        store.publish_at("c", &hint(1_234, 3), 0).await.unwrap();
        let (_, depth) = resolve_member(store.as_ref(), "c", "z1", KeeperId(1_234), 0, 1).await.unwrap();
        store.reset();
        let (found, again) = resolve_member(store.as_ref(), "c", "z1", KeeperId(1_234), depth, 1).await.unwrap();
        assert!(found.is_some());
        assert_eq!(again, depth);
        assert_eq!(store.reset().0, 1, "one GET of the hint object");
        // Past its TTL nothing is found, and the lookup stays bounded.
        assert_eq!(lookup.hint(KeeperId(1_234), 20_000).await.unwrap(), None);
        assert!(store.reset().0 <= 3 * law::MEMBER_LOOKUP_READS as usize);
    }

    #[test]
    fn node_targets_differ_by_node_zone_and_index() {
        let t = |n: u128, z: &str, i: usize| node_target(NodeId(n), z, i);
        assert_ne!(t(1, "z0", 0), t(1, "z0", 1));
        assert_ne!(t(1, "z0", 0), t(1, "z1", 0));
        assert_ne!(t(1, "z0", 0), t(2, "z0", 0));
        assert_eq!(t(1, "z0", 0), t(1, "z0", 0));
    }
}
