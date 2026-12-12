//! The client side of keeper hints (SPEC §2.3): reading the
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
//! `logkeeper_proto::walk_leaf`). In steady state that is one GET per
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
//! No listing (S8): keepers always write their summaries, an empty leaf
//! too, and a missing summary reads as empty (or "ascend" during a walk).
//! A node's zones come from its configuration.
//!
//! The record's format is `logkeeper-proto`'s (`KeeperHint`, `HintState`,
//! `BucketSummary`); the keeper's publishing round is `logkeeper-server`'s.

use std::collections::HashMap;

use logkeeper_contract::{CellId, KeeperId, Member, NodeId, Zone};
use logkeeper_law as law;
use logkeeper_proto::{
    BucketMembers, HintBucket, KeeperHint, KeeperPresence, hint_hash, hint_object_key, walk_leaf,
};
use parking_lot::Mutex;

use crate::log::{Candidate, KeeperSet, rank_score};
use crate::register::{Objects, RegisterError};

/// Default hash points per zone for each node's hint refresh.
pub const NODE_BUCKETS: usize = 3;

/// Read the shared trie over the client port, which requires no object tag.
async fn walk(
    store: &dyn Objects,
    cell: &str,
    zone: &Zone,
    hash: u64,
    start: u32,
) -> Result<(HintBucket, BucketMembers), RegisterError> {
    let (bucket, members, _) = walk_leaf(
        |key| Box::pin(async move { store.get(&key).await }),
        cell,
        zone,
        hash,
        start,
    )
    .await?;
    Ok((bucket, members))
}

/// `t = h(node, zone, i)`: `node`'s `i`-th hash point in `zone` (S6), a
/// rendezvous score over the node, the zone and `i`.
fn node_target(node: NodeId, zone: &Zone, i: usize) -> u64 {
    let i = u32::try_from(i).unwrap_or(u32::MAX);
    rank_score(&[
        &node.0.to_be_bytes(),
        zone.as_str().as_bytes(),
        &i.to_be_bytes(),
    ])
}

/// S6: per zone, the depth at which each of a node's hash points last found
/// its leaf: where its next walk starts (the root at first). A zone's
/// leaves can sit at different depths, so the cache keeps one depth per
/// hash point, which makes a steady-state refresh one GET per target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketDepths(HashMap<Zone, Vec<u32>>);

impl BucketDepths {
    /// The cached depths of `zone`'s first `targets` hash points.
    fn zone(&mut self, zone: &Zone, targets: usize) -> &mut Vec<u32> {
        let depths = self.0.entry(zone.to_owned()).or_default();
        depths.resize(targets, 0);
        depths
    }
}

/// S6: the live members of `target`'s leaf in `zone` at `now_ms`, walking
/// from depth `start`, and the leaf's bucket (whose depth is where the next
/// walk for `target` starts). A missing bucket reads as empty, or as "ascend"
/// while the walk ascends; a leaf summary is one GET.
async fn read_leaf(
    store: &dyn Objects,
    cell: &str,
    zone: &Zone,
    target: u64,
    start: u32,
    now_ms: u64,
) -> Result<(HintBucket, Vec<KeeperHint>), RegisterError> {
    let (bucket, members) = walk(store, cell, zone, target, start).await?;
    let live = members
        .live(now_ms)
        .filter(|hint| &hint.zone == zone)
        .cloned()
        .collect();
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

/// S6, S8: the live hints `node` reads in `cell`: per zone of `zones` (the
/// cell's zones, from configuration: nothing is listed), the leaves of its
/// `node_buckets` hash points ([`node_target`], [`read_leaf`]), each walked
/// from its cached depth in `depths` and the depth found left there. Two
/// points in one leaf read it twice but count it once. GETs only: in steady
/// state exactly `node_buckets` per zone.
pub async fn node_hints(
    store: &dyn Objects,
    cell: &str,
    zones: &[Zone],
    node: NodeId,
    node_buckets: usize,
    depths: &mut BucketDepths,
    now_ms: u64,
) -> Result<Vec<RankedHint>, RegisterError> {
    let mut out = Vec::new();
    for zone in zones {
        let cached = depths.zone(zone, node_buckets);
        let mut leaves: Vec<HintBucket> = Vec::new();
        for (i, depth) in cached.iter_mut().enumerate() {
            let target = node_target(node, zone, i);
            let (leaf, members) = read_leaf(store, cell, zone, target, *depth, now_ms).await?;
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
async fn resolve_member(
    store: &dyn Objects,
    cell: &CellId,
    zone: &Zone,
    keeper: KeeperId,
    start: u32,
    now_ms: u64,
) -> Result<(Option<KeeperHint>, u32), RegisterError> {
    let hash = hint_hash(keeper);
    let usable =
        |hint: &KeeperHint| hint.keeper == keeper && &hint.zone == zone && hint.live(now_ms);
    let direct = store
        .get(&hint_object_key(cell.as_str(), keeper))
        .await?
        .and_then(|(bytes, _)| KeeperPresence::placement_hint(cell, &bytes))
        .filter(|hint| usable(hint));
    let (depth, walk_on) = law::member_lookup(start, direct.is_some());
    if !walk_on {
        return Ok((direct, depth));
    }
    let (leaf, members) = walk(store, cell.as_str(), zone, hash, depth).await?;
    let found = members.hints.into_iter().find(usable);
    Ok((found, leaf.depth()))
}

/// S6: finds the address of a segment member this node's own leaves do not
/// hold (a segment another node placed), for failover reads, fences and
/// repair: per zone, [`resolve_member`] from the zone's cached depth, the
/// zone the keeper was last found in first. A found hint is cached until it
/// expires, so a member costs at most `MEMBER_LOOKUP_READS` GETs per zone
/// once, one GET in steady state, then none until its hint's TTL.
pub struct MemberLookup {
    store: std::sync::Arc<dyn Objects>,
    cell: CellId,
    zones: Vec<Zone>,
    depths: Mutex<HashMap<Zone, u32>>,
    found: Mutex<HashMap<KeeperId, KeeperHint>>,
}

impl MemberLookup {
    pub fn new(store: std::sync::Arc<dyn Objects>, cell: CellId, mut zones: Vec<Zone>) -> Self {
        zones.sort_unstable();
        zones.dedup();
        Self {
            store,
            cell,
            zones,
            depths: Mutex::default(),
            found: Mutex::default(),
        }
    }

    #[cfg(feature = "stream")]
    pub(crate) fn cached(&self, keeper: KeeperId, now_ms: u64) -> Option<KeeperHint> {
        self.found
            .lock()
            .get(&keeper)
            .filter(|hint| hint.live(now_ms))
            .cloned()
    }

    fn keep_hint(&self, hint: KeeperHint) -> KeeperHint {
        let mut found = self.found.lock();
        if let Some(known) = found.get(&hint.keeper)
            && known.expires_at_ms > hint.expires_at_ms
        {
            return known.clone();
        }
        found.insert(hint.keeper, hint.clone());
        hint
    }

    #[cfg(feature = "stream")]
    pub(crate) fn learn(&self, hints: impl IntoIterator<Item = KeeperHint>) {
        for hint in hints {
            self.keep_hint(hint);
        }
    }

    #[cfg(feature = "stream")]
    pub(crate) async fn refresh(
        &self,
        node: NodeId,
        buckets: usize,
        depths: &mut BucketDepths,
        now_ms: u64,
    ) -> Result<Vec<RankedHint>, RegisterError> {
        node_hints(
            self.store.as_ref(),
            self.cell.as_str(),
            &self.zones,
            node,
            buckets,
            depths,
            now_ms,
        )
        .await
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
        let mut zones = self.zones.clone();
        if let Some(zone) = last_zone {
            zones.retain(|z| *z != zone);
            zones.insert(0, zone);
        }
        for zone in zones {
            let start = self.depths.lock().get(&zone).copied().unwrap_or(0);
            let (hint, depth) = resolve_member(
                self.store.as_ref(),
                &self.cell,
                &zone,
                keeper,
                start,
                now_ms,
            )
            .await?;
            self.depths.lock().insert(zone, depth);
            if let Some(hint) = hint {
                return Ok(Some(self.keep_hint(hint)));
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use logkeeper_contract::BoxFuture;
    use logkeeper_proto::{BucketSummary, HintState, MAX_BUCKET_MEMBERS, MEMBERS_OBJECT};
    use logkeeper_testkit::MemoryHints;

    use super::*;

    /// Counts GETs for the hint traversal.
    #[derive(Default)]
    struct Counting {
        inner: MemoryHints,
        gets: AtomicUsize,
    }

    impl Objects for Counting {
        fn get<'a>(
            &'a self,
            key: &'a str,
        ) -> BoxFuture<'a, Result<Option<(bytes::Bytes, logkeeper_proto::Tag)>, RegisterError>>
        {
            self.gets.fetch_add(1, Ordering::Relaxed);
            self.inner.get(key)
        }
        fn put_if<'a>(
            &'a self,
            key: &'a str,
            bytes: bytes::Bytes,
            condition: logkeeper_proto::Condition,
        ) -> BoxFuture<'a, Result<logkeeper_proto::Tag, RegisterError>> {
            self.inner.put_if(key, bytes, condition)
        }
    }

    impl Counting {
        /// GETs since the last reset, as a one-tuple for `.0`.
        fn reset(&self) -> (usize,) {
            (self.gets.swap(0, Ordering::Relaxed),)
        }
    }

    fn zones(n: u128) -> Vec<Zone> {
        (0..n)
            .map(|z| Zone::new(format!("z{z}")).unwrap())
            .collect()
    }

    /// Keeper `k`'s IPv6 endpoint (member networking is IPv6 only).
    fn address(k: u128) -> String {
        let ip = std::net::Ipv6Addr::from((0xfd00_u128 << 112) | (k & ((1 << 112) - 1)));
        std::net::SocketAddrV6::new(ip, 5448, 0, 0).to_string()
    }

    fn hint(k: u128, zones: u128) -> KeeperHint {
        KeeperHint::of(
            KeeperId(k),
            Zone::new(format!("z{}", k % zones)).unwrap(),
            [address(k)],
            HintState::Active,
            10_000,
            100,
        )
    }

    async fn cell(keepers: u128, zones: u128) -> Counting {
        let store = Counting::default();
        for k in 1..=keepers {
            store.inner.join("c", &hint(k, zones), 0).await.unwrap();
        }
        store.reset();
        store
    }

    /// Every summary of `zone` that is a leaf, with its member count.
    async fn leaves(store: &Counting, zone: &Zone) -> Vec<(String, usize)> {
        let prefix = format!("hint/c/{zone}/");
        let mut leaves = Vec::new();
        for key in store.inner.keys() {
            if key.starts_with(&prefix)
                && key.ends_with(MEMBERS_OBJECT)
                && let Some((bytes, _)) = Objects::get(&store.inner, &key).await.unwrap()
                && let Some(BucketSummary::Leaf(members)) = BucketSummary::decode(&bytes)
            {
                leaves.push((key, members.hints.len()));
            }
        }
        leaves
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
                let leaves = leaves(&store, &Zone::new(zone).unwrap()).await;
                assert!(!leaves.is_empty());
                assert!(
                    leaves.iter().all(|(_, n)| *n <= MAX_BUCKET_MEMBERS),
                    "{keepers}: {leaves:?}"
                );
            }
            let mut depths = BucketDepths::default();
            let read = node_hints(&store, "c", &zones(3), NodeId(5), 3, &mut depths, 1)
                .await
                .unwrap();
            let (first,) = store.reset();
            assert!(first >= 3 * 3);
            let again = node_hints(&store, "c", &zones(3), NodeId(5), 3, &mut depths, 1)
                .await
                .unwrap();
            let (gets,) = store.reset();
            assert_eq!(gets, 3 * 3, "{keepers} keepers: one GET per target");
            assert_eq!(again, read);
            let mut per_zone: HashMap<Zone, BTreeSet<u32>> = HashMap::new();
            for ranked in &read {
                assert!(ranked.rank < 3);
                per_zone
                    .entry(ranked.hint.zone.clone())
                    .or_default()
                    .insert(ranked.rank);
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
        let target = node_target(NodeId(5), &Zone::new("z0").unwrap(), 0);
        let (leaf, members) = read_leaf(&store, "c", &Zone::new("z0").unwrap(), target, 0, 1)
            .await
            .unwrap();
        assert!(leaf.depth() > 0, "1,000 keepers per zone split the root");
        assert!(!members.is_empty());
        store.reset();
        let (deep, again) = read_leaf(
            &store,
            "c",
            &Zone::new("z0").unwrap(),
            target,
            leaf.depth() + 3,
            1,
        )
        .await
        .unwrap();
        assert_eq!((deep, &again), (leaf, &members));
        assert_eq!(store.reset().0, 4, "three ascents and the leaf");
        let (root, none) = read_leaf(&store, "c", &Zone::new("nowhere").unwrap(), target, 0, 1)
            .await
            .unwrap();
        assert_eq!((root, none.len()), (HintBucket::ROOT, 0));
        assert_eq!(store.reset().0, 1);
        // Past every member's TTL the leaf reads as empty.
        assert!(
            read_leaf(&store, "c", &Zone::new("z0").unwrap(), target, 0, 10_000)
                .await
                .unwrap()
                .1
                .is_empty()
        );
    }

    /// S6: a split that happens between two refreshes is followed: the
    /// cached depth finds `Split` and descends one level.
    #[tokio::test]
    async fn a_split_between_refreshes_is_followed() {
        let store = cell(60, 1).await;
        let mut depths = BucketDepths::default();
        let before = node_hints(&store, "c", &zones(1), NodeId(5), 1, &mut depths, 1)
            .await
            .unwrap();
        assert_eq!(before.len(), 60);
        assert_eq!(depths.zone(&Zone::new("z0").unwrap(), 1)[0], 0);
        for k in 61..=80 {
            store.inner.join("c", &hint(k, 1), 0).await.unwrap();
        }
        store.reset();
        let after = node_hints(&store, "c", &zones(1), NodeId(5), 1, &mut depths, 1)
            .await
            .unwrap();
        assert!(!after.is_empty() && after.len() <= MAX_BUCKET_MEMBERS);
        assert!(depths.zone(&Zone::new("z0").unwrap(), 1)[0] >= 1);
        assert!(store.reset().0 >= 2, "the root's Split, then the child");
    }

    /// S6 member lookup: a keeper outside the node's leaves is found in a
    /// bounded number of GETs, one GET once the zone's depth is cached, and
    /// none while its hint is live.
    #[tokio::test]
    async fn a_member_outside_the_nodes_leaves_is_found_in_bounded_gets() {
        let store = std::sync::Arc::new(cell(3_000, 3).await);
        let lookup = MemberLookup::new(store.clone(), CellId::new("c").unwrap(), zones(3));
        let first = lookup.hint(KeeperId(1_234), 1).await.unwrap().unwrap();
        assert_eq!(first.addresses, vec![address(1_234)]);
        let cold = store.reset().0;
        assert!(cold <= 3 * law::MEMBER_LOOKUP_READS as usize, "{cold} GETs");
        assert_eq!(lookup.hint(KeeperId(1_234), 1).await.unwrap(), Some(first));
        assert_eq!(store.reset().0, 0, "cached until the hint's TTL");
        // Steady state: from the depth of its leaf, where its last renew
        // wrote its hint object, one GET.
        let cell = CellId::new("c").unwrap();
        let identities = logkeeper_testkit::TestIdentities::new();
        let keeper = KeeperId(1_234);
        let signer = identities.issue_node(
            keeper,
            cell.clone(),
            logkeeper_contract::PoolId::new(logkeeper_contract::PoolId::KEEPERS).unwrap(),
        );
        KeeperPresence::publish(
            store.as_ref(),
            &cell,
            hint(1_234, 3),
            1,
            1,
            0,
            0,
            &signer,
            &identities,
        )
        .await
        .unwrap();
        let (_, depth) = resolve_member(
            store.as_ref(),
            &cell,
            &Zone::new("z1").unwrap(),
            KeeperId(1_234),
            0,
            1,
        )
        .await
        .unwrap();
        store.reset();
        let (found, again) = resolve_member(
            store.as_ref(),
            &cell,
            &Zone::new("z1").unwrap(),
            KeeperId(1_234),
            depth,
            1,
        )
        .await
        .unwrap();
        assert!(found.is_some());
        assert_eq!(again, depth);
        assert_eq!(store.reset().0, 1, "one GET of the hint object");
        // Past its TTL nothing is found, and the lookup stays bounded.
        assert_eq!(lookup.hint(KeeperId(1_234), 20_000).await.unwrap(), None);
        assert!(store.reset().0 <= 3 * law::MEMBER_LOOKUP_READS as usize);
    }

    #[test]
    fn node_targets_differ_by_node_zone_and_index() {
        let t = |n: u128, z: &str, i: usize| node_target(NodeId(n), &Zone::new(z).unwrap(), i);
        assert_ne!(t(1, "z0", 0), t(1, "z0", 1));
        assert_ne!(t(1, "z0", 0), t(1, "z1", 0));
        assert_ne!(t(1, "z0", 0), t(2, "z0", 0));
        assert_eq!(t(1, "z0", 0), t(1, "z0", 0));
    }
}
