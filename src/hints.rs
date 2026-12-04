//! Keeper hints, the client's side (SCALE-v1 S1): reading the hints keepers
//! publish at `hint/<cell>/<zone>/<bucket>/<keeper>` and choosing members
//! from them. Nothing else lists keepers: there is no central roster, and no
//! node reads the whole cell. A node reads `NODE_BUCKETS` buckets per zone,
//! chosen by rendezvous rank of `h(node, zone, bucket)`, one GET of each
//! bucket's `_members` summary (a LIST of that bucket's prefix only if the
//! summary is missing), and an empty bucket's next-ranked bucket, up to
//! `NODE_BUCKETS + 2` per zone ([`node_hints`]). Its cost per refresh is at
//! most `(NODE_BUCKETS + 2) × zones` GETs and one zone listing, whatever the
//! number of keepers and databases.
//!
//! A hint is liveness only: a node chooses a new segment's members from hints
//! by rendezvous hashing ([`KeeperSet::choose`]); a stale hint (or a stale
//! summary) naming a dead, drained or withdrawn keeper costs a failed
//! genesis and a fall-over to the next candidate of that zone, never safety.
//! Keepers still refuse a genesis without three distinct zones, by their own
//! certificates.
//!
//! The record's format is `logkeeper-proto`'s (`KeeperHint`, `HintState`,
//! `BucketMembers`); the keeper's publishing round is `logkeeper-server`'s.

use std::collections::BTreeMap;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::{Member, NodeId};
use logkeeper_law as law;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use logkeeper_proto::{
    BucketMembers, HINT_BUCKETS, KeeperHint, MEMBERS_OBJECT, hint_bucket_prefix, hint_key_in,
    hint_members_key, hint_members_key_of, hint_prefix,
};

use crate::log::{Candidate, KeeperSet};
use crate::register::RegisterError;

pub type Objects = Vec<(String, Vec<u8>)>;

/// Where keepers publish hints and nodes read them.
pub trait HintStore: Send + Sync {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>>;

    /// One object's bytes (one GET), `None` if it does not exist.
    fn get<'a>(&'a self, key: String) -> BoxFuture<'a, Result<Option<Vec<u8>>, RegisterError>>;

    /// Every object under `prefix` (a LIST of that prefix and a GET of each
    /// object). A node calls it on one bucket's prefix only, when the
    /// bucket's summary is missing.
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

    /// Publishes `hint` under `buckets` buckets per zone and joins it to its
    /// bucket's summary (read, merge, write: no compare-and-set here, so a
    /// concurrent publisher may lose its entry until its next round). For
    /// tools and tests: a keeper's own round is `logkeeper-server`'s
    /// `Advertiser`, which writes the summary by compare-and-set.
    fn publish_in<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
        buckets: u32,
        now_ms: u64,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        Box::pin(async move {
            self.put(hint_key_in(cell, hint, buckets), hint.bytes()).await?;
            let key = hint_members_key_of(cell, hint, buckets);
            let members = self
                .get(key.clone())
                .await?
                .and_then(|bytes| BucketMembers::decode(&bytes))
                .unwrap_or_default()
                .join(hint, now_ms);
            self.put(key, members.bytes()).await
        })
    }

    /// [`HintStore::publish_in`] under the default [`HINT_BUCKETS`], at the
    /// hint's own clock (`now_ms = 0`: nothing is pruned).
    fn publish<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        self.publish_in(cell, hint, HINT_BUCKETS, 0)
    }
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

    fn publish_in<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
        buckets: u32,
        now_ms: u64,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        // Atomic under the lock: concurrent test publishers never lose an entry.
        Box::pin(async move {
            let mut hints = self.hints.lock();
            hints.insert(hint_key_in(cell, hint, buckets), hint.bytes());
            let key = hint_members_key_of(cell, hint, buckets);
            let members = hints
                .get(&key)
                .and_then(|bytes| BucketMembers::decode(bytes))
                .unwrap_or_default()
                .join(hint, now_ms);
            hints.insert(key, members.bytes());
            Ok(())
        })
    }
}

/// A rendezvous score: the first eight bytes of SHA-256 over the
/// length-prefixed `parts`.
pub(crate) fn rank_score(parts: &[&[u8]]) -> u64 {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(u32::try_from(part.len()).unwrap_or(u32::MAX).to_be_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(head)
}

/// The first `take` of `node`'s buckets in `zone`, by rendezvous rank of
/// `h(node, zone, bucket)` over `buckets` buckets ([`law::rendezvous_best`]).
pub fn bucket_rank(node: NodeId, zone: &str, buckets: u32, take: usize) -> Vec<u32> {
    let node = node.0.to_be_bytes();
    let scores: Vec<u64> = (0..buckets.max(1))
        .map(|bucket| rank_score(&[&node, zone.as_bytes(), &bucket.to_be_bytes()]))
        .collect();
    let mut taken = vec![false; scores.len()];
    let mut ranked = Vec::with_capacity(take);
    while ranked.len() < take {
        let Some(best) = law::rendezvous_best(&scores, &taken) else {
            break;
        };
        taken[best] = true;
        ranked.push(u32::try_from(best).unwrap_or(0));
    }
    ranked
}

/// One bucket's live members at `now_ms`: one GET of its `_members`
/// summary, or, if the summary is missing or unreadable, a LIST of that
/// bucket's prefix.
pub async fn read_bucket(
    store: &dyn HintStore,
    cell: &str,
    zone: &str,
    bucket: u32,
    now_ms: u64,
) -> Result<Vec<KeeperHint>, RegisterError> {
    if let Some(members) = store
        .get(hint_members_key(cell, zone, bucket))
        .await?
        .and_then(|bytes| BucketMembers::decode(&bytes))
    {
        return Ok(members
            .live(now_ms)
            .filter(|hint| hint.zone == zone)
            .cloned()
            .collect());
    }
    Ok(store
        .get_prefix(hint_bucket_prefix(cell, zone, bucket))
        .await?
        .into_iter()
        .filter(|(key, _)| !key.ends_with(MEMBERS_OBJECT))
        .filter_map(|(_, bytes)| KeeperHint::decode(&bytes))
        .filter(|hint| hint.zone == zone && hint.live(now_ms))
        .collect())
}

/// A live hint a node read, with the rank of the bucket it came from among
/// that zone's non-empty buckets the node read (0 first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedHint {
    pub hint: KeeperHint,
    pub rank: u32,
}

/// S1: the live hints `node` reads in `cell`: per zone (one delimiter LIST
/// of `hint/<cell>/`), its `node_buckets` highest-ranked non-empty buckets
/// ([`bucket_rank`]), reading an empty bucket's next-ranked one instead, up
/// to `node_buckets + 2` bucket reads ([`read_bucket`]) per zone.
pub async fn node_hints(
    store: &dyn HintStore,
    cell: &str,
    node: NodeId,
    node_buckets: usize,
    buckets: u32,
    now_ms: u64,
) -> Result<Vec<RankedHint>, RegisterError> {
    let zones = store.children(hint_prefix(cell)).await?;
    let mut out = Vec::new();
    for zone in zones {
        let mut filled: u32 = 0;
        for bucket in bucket_rank(node, &zone, buckets, node_buckets + 2) {
            if usize::try_from(filled).unwrap_or(usize::MAX) >= node_buckets {
                break;
            }
            let members = read_bucket(store, cell, &zone, bucket, now_ms).await?;
            if members.is_empty() {
                continue;
            }
            out.extend(members.into_iter().map(|hint| RankedHint { hint, rank: filled }));
            filled += 1;
        }
    }
    Ok(out)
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

    use logkeeper_contract::KeeperId;
    use logkeeper_proto::{HintState, hint_bucket};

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
        fn publish_in<'a>(
            &'a self,
            cell: &'a str,
            hint: &'a KeeperHint,
            buckets: u32,
            now_ms: u64,
        ) -> BoxFuture<'a, Result<(), RegisterError>> {
            self.inner.publish_in(cell, hint, buckets, now_ms)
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
            HintState::Serving,
            10_000,
            100,
        )
    }

    async fn cell(keepers: u128, zones: u128, buckets: u32) -> Counting {
        let store = Counting::default();
        for k in 1..=keepers {
            store.publish_in("c", &hint(k, zones), buckets, 0).await.unwrap();
        }
        store.reset();
        store
    }

    /// S1: a refresh is one zone listing and at most `(b + 2) × zones`
    /// summary GETs, whatever the number of keepers, and it names members
    /// of at most `b` buckets per zone.
    #[tokio::test]
    async fn a_node_reads_a_bounded_number_of_buckets_per_zone() {
        for keepers in [30u128, 600, 3_000] {
            let store = cell(keepers, 3, HINT_BUCKETS).await;
            let read = node_hints(&store, "c", NodeId(5), 3, HINT_BUCKETS, 1).await.unwrap();
            let (gets, prefixes, listings) = store.reset();
            assert_eq!(listings, 1);
            assert_eq!(prefixes, 0, "every bucket has a summary");
            assert!(gets <= (3 + 2) * 3, "{keepers} keepers: {gets} GETs");
            let mut per_zone: HashMap<String, BTreeSet<u32>> = HashMap::new();
            for ranked in &read {
                assert!(ranked.rank < 3);
                per_zone
                    .entry(ranked.hint.zone.clone())
                    .or_default()
                    .insert(hint_bucket(ranked.hint.keeper, HINT_BUCKETS));
            }
            assert!(per_zone.values().all(|buckets| buckets.len() <= 3));
            if keepers >= 3_000 {
                // Every bucket is occupied: exactly `b` per zone, `b` GETs each.
                assert_eq!(gets, 3 * 3);
                assert!(per_zone.values().all(|buckets| buckets.len() == 3));
            }
            // The node's buckets follow its rendezvous rank, so the same node
            // reads the same buckets again.
            let again = node_hints(&store, "c", NodeId(5), 3, HINT_BUCKETS, 1).await.unwrap();
            assert_eq!(again, read);
        }
    }

    /// S1: a missing summary costs a LIST of that bucket's prefix only, and
    /// the bucket's hints are still read; an expired member is not.
    #[tokio::test]
    async fn a_missing_summary_falls_back_to_one_bucket_listing() {
        let store = cell(3_000, 3, HINT_BUCKETS).await;
        let bucket = bucket_rank(NodeId(5), "z0", HINT_BUCKETS, 1)[0];
        let before = read_bucket(&store, "c", "z0", bucket, 1).await.unwrap();
        assert!(!before.is_empty());
        store.inner.delete(&hint_members_key("c", "z0", bucket));
        store.reset();
        let after = read_bucket(&store, "c", "z0", bucket, 1).await.unwrap();
        assert_eq!(store.reset(), (1, 1, 0));
        assert_eq!(after, before);
        assert!(read_bucket(&store, "c", "z0", bucket, 10_000).await.unwrap().is_empty());
    }

    /// S1: in a sparse cell an empty bucket is replaced by the next-ranked
    /// one, up to `b + 2` reads per zone; a one-bucket cell reads it once.
    #[tokio::test]
    async fn empty_buckets_cost_at_most_two_extra_reads_per_zone() {
        let store = cell(9, 3, HINT_BUCKETS).await;
        let _ = node_hints(&store, "c", NodeId(5), 3, HINT_BUCKETS, 1).await.unwrap();
        let (gets, prefixes, _) = store.reset();
        assert!(gets <= 5 * 3);
        // An empty bucket has no summary: its fallback is a bucket listing.
        assert!(gets + prefixes <= 2 * 5 * 3);

        let small = cell(9, 3, 1).await;
        let read = node_hints(&small, "c", NodeId(5), 3, 1, 1).await.unwrap();
        assert_eq!(read.len(), 9, "one bucket per zone holds every keeper");
        assert_eq!(small.reset(), (3, 0, 1));
    }

    #[test]
    fn bucket_rank_is_a_prefix_of_a_permutation() {
        let all = bucket_rank(NodeId(1), "z0", 8, 8);
        assert_eq!(all.iter().copied().collect::<BTreeSet<_>>().len(), 8);
        assert_eq!(bucket_rank(NodeId(1), "z0", 8, 3), all[..3].to_vec());
        assert_eq!(bucket_rank(NodeId(1), "z0", 2, 5).len(), 2);
        assert_ne!(bucket_rank(NodeId(1), "z0", 64, 3), bucket_rank(NodeId(2), "z0", 64, 3));
    }
}
