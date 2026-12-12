//! Keeper hints, the keeper's side (SPEC §2.3, Liveness Hints):
//! each keeper keeps its leaf of its zone's bucket trie current,
//! `hint/<cell>/<zone>/b<p>/_members`, by compare-and-set, in the cell's
//! registers bucket or, for a loopback keeper, in the cell's local register
//! directory, and writes its own hint at `hint/<cell>/_keepers/<keeper>`. A
//! keeper that would put more than `MAX_BUCKET_MEMBERS` (64) members in its
//! leaf splits it: it writes both children first, then compare-and-sets the
//! parent to `Split`. Summaries are always written, including empty leaves.
//! Best effort: a lost race or a failed write leaves a summary
//! stale, and the next writer of the leaf repairs it. The pool directory
//! authenticates forwarding endpoints against the signed advertisement.
//!
//! The shared trie operations live in `logkeeper-proto`.

use logkeeper_contract::Zone;
use logkeeper_contract::{CellId, IdentitySigner, IdentityVerifier, KeeperId};
use logkeeper_keeper::SegmentStore;
use logkeeper_proto::{
    HintBucket, HintState, KeeperHint, KeeperPresence, Objects, RegisterError, hint_hash,
    index_hint,
};

use std::sync::Arc;

use tokio::sync::watch;

mod local;
pub(crate) use local::FileObjects;

/// A keeper's advertising round.
#[derive(Debug)]
pub struct Advertiser {
    pub cell: CellId,
    pub keeper: KeeperId,
    pub zone: Zone,
    /// Every address its segment wire is reachable at, canonical
    /// (`logkeeper_proto::canonical_addresses`): IPv4 and IPv6 of a
    /// dual-stack keeper.
    pub addresses: Vec<String>,
    pub ttl_ms: u64,
    pub drift_ms: u64,
    pub capacity: usize,
    /// The depth of this keeper's leaf as its last round found it,
    /// where its next walk starts. Start at 0, the root.
    pub depth: u32,
}

impl Advertiser {
    /// Publishes this keeper's stable advertisement at `now_ms` and refreshes
    /// the placement leaf, splitting
    /// a leaf it would overfill. A leaf that cannot be written is left for
    /// the next publisher.
    pub(crate) async fn round(
        &mut self,
        hints: &dyn Objects,
        store: &SegmentStore,
        now_ms: u64,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        published: &watch::Sender<Option<Arc<KeeperPresence>>>,
    ) -> Result<(), RegisterError> {
        let presence = KeeperPresence::publish(
            hints,
            &self.cell,
            self.hint(store, now_ms),
            uuid::Uuid::new_v4().as_u128(),
            store.advance_generation(),
            now_ms,
            self.drift_ms,
            signer,
            verifier,
        )
        .await?;
        let presence = Arc::new(presence);
        published.send_replace(Some(presence.clone()));
        index_hint(
            hints,
            self.cell.as_str(),
            presence.hint(),
            now_ms,
            &mut self.depth,
        )
        .await
    }

    pub fn hint(&self, store: &SegmentStore, now_ms: u64) -> KeeperHint {
        let state = if store.draining() {
            HintState::Draining
        } else {
            HintState::Active
        };
        KeeperHint::of(
            self.keeper,
            self.zone.clone(),
            self.addresses.clone(),
            state,
            now_ms.saturating_add(self.ttl_ms),
            self.capacity.saturating_sub(store.live()) as u64,
        )
        .with_load(store.live() as u64, self.capacity as u64)
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use logkeeper_contract::PoolId;
    use logkeeper_keeper::{KeeperIdentity, StoreSettings};
    use logkeeper_proto::{
        BucketMembers, BucketSummary, Condition, MAX_BUCKET_MEMBERS, hint_object_key, hint_members_key,
        hint_prefix,
    };
    use logkeeper_testkit::{MemoryHints, TestIdentities};

    use super::*;

    fn advertiser(keeper: u128) -> Advertiser {
        Advertiser {
            cell: CellId::new("c1").unwrap(),
            keeper: KeeperId(keeper),
            zone: Zone::new("a").unwrap(),
            addresses: vec!["127.0.0.1:7000".into()],
            ttl_ms: 10_000,
            drift_ms: 0,
            capacity: 100,
            depth: 0,
        }
    }

    async fn round(
        advertiser: &mut Advertiser,
        objects: &dyn Objects,
        store: &SegmentStore,
        now_ms: u64,
    ) {
        let identities = TestIdentities::new();
        let signer = identities.issue_node(
            advertiser.keeper,
            advertiser.cell.clone(),
            PoolId::new(PoolId::KEEPERS).unwrap(),
        );
        let (published, _) = watch::channel(None);
        advertiser
            .round(objects, store, now_ms, &signer, &identities, &published)
            .await
            .unwrap();
    }

    async fn summary(hints: &MemoryHints, bucket: HintBucket) -> Option<BucketSummary> {
        let key = hint_members_key("c1", &Zone::new("a").unwrap(), bucket);
        Objects::get(hints, &key)
            .await
            .unwrap()
            .and_then(|(bytes, _)| BucketSummary::decode(&bytes))
    }

    async fn leaf(hints: &MemoryHints, bucket: HintBucket) -> Vec<(u128, u64)> {
        match summary(hints, bucket).await {
            Some(BucketSummary::Leaf(members)) => members
                .hints
                .iter()
                .map(|h| (h.keeper.0, h.expires_at_ms))
                .collect(),
            other => panic!("{bucket:?} is not a leaf: {other:?}"),
        }
    }

    fn store(dir: &std::path::Path, k: u128) -> SegmentStore {
        SegmentStore::open(
            &dir.join(k.to_string()),
            StoreSettings::new(
                KeeperIdentity::unsigned(KeeperId(k), Zone::new("a").unwrap(), None),
                1_000,
            ),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_keeper_advertises_its_free_capacity_until_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let store = SegmentStore::open(
            dir.path(),
            StoreSettings::new(
                KeeperIdentity::unsigned(KeeperId(7), Zone::new("a").unwrap(), None),
                1_000,
            ),
        )
        .unwrap();
        let hints = MemoryHints::new();
        let mut adv = advertiser(7);
        round(&mut adv, &hints, &store, 1_000).await;
        // A first keeper creates the root leaf and writes its hint beside it.
        let Some(BucketSummary::Leaf(members)) = summary(&hints, HintBucket::ROOT).await else {
            panic!("a root leaf");
        };
        assert_eq!(members.hints.len(), 1);
        let hint = &members.hints[0];
        assert_eq!(hint.keeper, KeeperId(7));
        assert_eq!(hint.expires_at_ms, 11_000);
        assert_eq!(hint.free, 100);
        assert_eq!((hint.load, hint.capacity), (0, 100));
        let key = hint_object_key("c1", hint.keeper);
        let (own, _) = Objects::get(&hints, &key).await.unwrap().unwrap();
        assert_eq!(
            KeeperPresence::placement_hint(&adv.cell, &own).as_ref(),
            Some(hint)
        );
        assert!(
            hints
                .keys()
                .iter()
                .all(|key| key.starts_with(&hint_prefix("c1")))
        );
    }

    /// The leaf is rewritten by compare-and-set. A renewal drops entries past their TTL.
    #[tokio::test]
    async fn the_leaf_tracks_join_renew_and_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let hints = MemoryHints::new();
        let (one, two) = (store(dir.path(), 7), store(dir.path(), 8));
        let root = HintBucket::ROOT;
        round(&mut advertiser(7), &hints, &one, 1_000).await;
        round(&mut advertiser(8), &hints, &two, 2_000).await;
        assert_eq!(leaf(&hints, root).await, vec![(7, 11_000), (8, 12_000)]);
        // Renew replaces the entry.
        round(&mut advertiser(7), &hints, &one, 3_000).await;
        assert_eq!(leaf(&hints, root).await, vec![(7, 13_000), (8, 12_000)]);
        // The next writer past keeper 8's TTL drops it.
        round(&mut advertiser(7), &hints, &one, 12_500).await;
        assert_eq!(leaf(&hints, root).await, vec![(7, 22_500)]);
    }

    #[tokio::test]
    async fn a_summary_cas_race_merges_instead_of_overwriting() {
        use logkeeper_contract::BoxFuture;
        use logkeeper_proto::Tag;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Race {
            hints: MemoryHints,
            rival: KeeperHint,
            raced: AtomicBool,
        }

        impl Objects for Race {
            fn get<'a>(
                &'a self,
                key: &'a str,
            ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
                Objects::get(&self.hints, key)
            }

            fn put_if<'a>(
                &'a self,
                key: &'a str,
                bytes: Bytes,
                condition: Condition,
            ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
                Box::pin(async move {
                    if key.ends_with("/_members") && !self.raced.swap(true, Ordering::Relaxed) {
                        self.hints.join("c1", &self.rival, 0).await?;
                    }
                    self.hints.put_if(key, bytes, condition).await
                })
            }
        }

        let hint = |k| {
            KeeperHint::of(
                KeeperId(k),
                Zone::new("a").unwrap(),
                ["h:1"],
                HintState::Active,
                9_000,
                1,
            )
        };
        let store = Race {
            hints: MemoryHints::new(),
            rival: hint(1),
            raced: AtomicBool::new(false),
        };
        index_hint(&store, "c1", &hint(2), 0, &mut 0).await.unwrap();
        let Some(BucketSummary::Leaf(members)) = summary(&store.hints, HintBucket::ROOT).await
        else {
            panic!("a root leaf");
        };
        assert_eq!(members.hints, vec![hint(1), hint(2)]);
    }

    #[tokio::test]
    async fn a_split_keeps_a_child_already_split_by_another_publisher() {
        let hints = MemoryHints::new();
        let hint = |k| {
            KeeperHint::of(
                KeeperId(k),
                Zone::new("a").unwrap(),
                ["h:1"],
                HintState::Active,
                9_000,
                1,
            )
        };
        for k in 1..=MAX_BUCKET_MEMBERS as u128 {
            hints.join("c1", &hint(k), 0).await.unwrap();
        }
        let newcomer = hint(MAX_BUCKET_MEMBERS as u128 + 1);
        let hash = hint_hash(newcomer.keeper);
        let child = HintBucket::of(hash, 1);
        for descendant in [child.child(false).unwrap(), child.child(true).unwrap()] {
            hints
                .put_if(
                    &hint_members_key("c1", &Zone::new("a").unwrap(), descendant),
                    Bytes::from(
                        BucketSummary::Leaf(BucketMembers::default())
                            .bytes()
                            .unwrap(),
                    ),
                    Condition::Absent,
                )
                .await
                .unwrap();
        }
        hints
            .put_if(
                &hint_members_key("c1", &Zone::new("a").unwrap(), child),
                Bytes::from(BucketSummary::Split { depth: 1 }.bytes().unwrap()),
                Condition::Absent,
            )
            .await
            .unwrap();

        hints.join("c1", &newcomer, 0).await.unwrap();
        assert_eq!(
            summary(&hints, child).await,
            Some(BucketSummary::Split { depth: 1 })
        );
        let descendant = HintBucket::of(hash, 2);
        assert!(
            leaf(&hints, descendant)
                .await
                .contains(&(newcomer.keeper.0, newcomer.expires_at_ms))
        );
    }

    /// The keeper that would put a 65th member in a leaf writes both
    /// children, then splits the parent; every member is in exactly one
    /// child, no leaf holds more than 64, and a keeper's next renew writes
    /// its hint in its child.
    #[tokio::test]
    async fn an_overfull_leaf_splits_children_first() {
        let dir = tempfile::tempdir().unwrap();
        let hints = MemoryHints::new();
        let keepers: Vec<u128> = (1..=MAX_BUCKET_MEMBERS as u128 + 1).collect();
        let mut advertisers: Vec<Advertiser> = keepers.iter().map(|k| advertiser(*k)).collect();
        let stores: Vec<SegmentStore> = keepers.iter().map(|k| store(dir.path(), *k)).collect();
        for (adv, store) in advertisers.iter_mut().zip(&stores) {
            round(adv, &hints, store, 1_000).await;
        }
        assert_eq!(
            summary(&hints, HintBucket::ROOT).await,
            Some(BucketSummary::Split { depth: 0 })
        );
        let (zero, one) = (
            HintBucket::ROOT.child(false).unwrap(),
            HintBucket::ROOT.child(true).unwrap(),
        );
        let (low, high) = (leaf(&hints, zero).await, leaf(&hints, one).await);
        assert!(low.len() <= MAX_BUCKET_MEMBERS && high.len() <= MAX_BUCKET_MEMBERS);
        let mut all: Vec<u128> = low.iter().chain(&high).map(|(k, _)| *k).collect();
        all.sort_unstable();
        assert_eq!(all, keepers);
        assert!(low.iter().all(|(k, _)| zero.holds(hint_hash(KeeperId(*k)))));
        assert!(high.iter().all(|(k, _)| one.holds(hint_hash(KeeperId(*k)))));
        let first = &mut advertisers[0];
        let key = hint_object_key("c1", first.keeper);
        assert_eq!(first.depth, 0);
        round(first, &hints, &stores[0], 2_000).await;
        assert_eq!(first.depth, 1);
        let hint = first.hint(&stores[0], 2_000);
        let (stored, _) = Objects::get(&hints, &key).await.unwrap().unwrap();
        assert_eq!(
            KeeperPresence::placement_hint(&first.cell, &stored),
            Some(hint)
        );
    }

    /// A draining keeper's round advertises `Draining`, which no node
    /// places on.
    #[tokio::test]
    async fn a_draining_keeper_advertises_draining() {
        let dir = tempfile::tempdir().unwrap();
        let hints = MemoryHints::new();
        let keeper = store(dir.path(), 7);
        keeper.set_draining(true);
        round(&mut advertiser(7), &hints, &keeper, 1_000).await;
        let Some(BucketSummary::Leaf(members)) = summary(&hints, HintBucket::ROOT).await else {
            panic!("a root leaf");
        };
        assert_eq!(members.hints[0].state, HintState::Draining);
        assert!(!members.hints[0].eligible(1_000));
    }

    #[tokio::test]
    async fn a_local_keeper_replaces_only_its_exact_hint() {
        let directory = tempfile::tempdir().unwrap();
        let mut advertiser = advertiser(7);
        let objects = FileObjects(directory.path().join("directory"));
        let keeper = store(directory.path(), 7);
        let path = objects
            .0
            .join(hint_object_key(advertiser.cell.as_str(), advertiser.keeper));
        for now in [0, 50] {
            let hint = advertiser.hint(&keeper, now);
            round(&mut advertiser, &objects, &keeper, now).await;
            assert_eq!(
                KeeperPresence::placement_hint(&advertiser.cell, &std::fs::read(&path).unwrap()),
                Some(hint.clone())
            );
            let summary = objects.0.join(hint_members_key(
                advertiser.cell.as_str(),
                &advertiser.zone,
                HintBucket::ROOT,
            ));
            assert_eq!(
                BucketSummary::decode(&std::fs::read(summary).unwrap()),
                Some(BucketSummary::Leaf(BucketMembers { hints: vec![hint] }))
            );
        }
    }
}
