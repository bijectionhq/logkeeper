//! Keeper hints, the keeper's side (SPEC r4 §2, SCALE-v1 S1, v1.1 S6–S8):
//! each keeper keeps its leaf of its zone's bucket trie current,
//! `hint/<cell>/<zone>/b<p>/_members`, by compare-and-set, in the cell's
//! registers bucket or, for a loopback keeper, in the cell's local register
//! directory, and writes its own hint beside it at `.../b<p>/<keeper>`. A
//! keeper that would put more than `MAX_BUCKET_MEMBERS` (64) members in its
//! leaf splits it: it writes both children first, then compare-and-sets the
//! parent to `Split` (S6). Summaries are always written, an empty leaf too
//! (S8). Best effort: a lost race or a failed write leaves a summary
//! stale, and the next writer of the leaf repairs it. A hint is liveness
//! only.
//!
//! The record's format and the trie's names are `logkeeper-proto`'s
//! (`KeeperHint`, `BucketSummary`, `HintBucket`, `bucket_step`,
//! `leaf_write`); reading hints and placing segments from them is the
//! client's (`logkeeper`'s hint store).

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use logkeeper_contract::BoxFuture;
use logkeeper_contract::KeeperId;
use logkeeper_keeper::SegmentStore;
use logkeeper_proto::{
    BucketMembers, BucketStep, BucketSummary, HINT_HASH_BITS, HintBucket, HintState, KeeperHint,
    LeafWrite, MAX_BUCKET_READS, bucket_step, hint_hash, hint_key, hint_members_key, leaf_write,
};

/// Compare-and-set attempts on a leaf per round before giving up (best
/// effort: the summary is liveness only). Splits do not count: a round
/// splits at most `HINT_HASH_BITS` times.
const MEMBERS_ATTEMPTS: usize = 3;

/// Where a keeper publishes its hint and its bucket's summary.
pub trait HintPublisher: Send + Sync {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, io::Result<()>>;

    /// The object's bytes and its version tag (an S3 ETag), or `None` if
    /// it does not exist.
    fn get<'a>(&'a self, key: String) -> BoxFuture<'a, io::Result<Option<(Vec<u8>, String)>>>;

    /// Writes `bytes` under `key` iff its tag is still `expected` (`None`:
    /// iff it does not exist). `Ok(false)`: another write won.
    fn put_if<'a>(
        &'a self,
        key: String,
        bytes: Vec<u8>,
        expected: Option<String>,
    ) -> BoxFuture<'a, io::Result<bool>>;
}

/// The leaf of `hash` in `zone`, walking from depth `start` ([`bucket_step`]):
/// its bucket, its members, and its version tag (`None`: the object does
/// not exist, and the write creates it). A walk that ends empty (no root
/// yet, or a split's child not readable) names the bucket it stopped at,
/// read as an empty leaf.
pub async fn find_leaf(
    hints: &dyn HintPublisher,
    cell: &str,
    zone: &str,
    hash: u64,
    start: u32,
) -> io::Result<(HintBucket, BucketMembers, Option<String>)> {
    let mut bucket = HintBucket::of(hash, start);
    let mut descending = false;
    for _ in 0..MAX_BUCKET_READS {
        let (summary, tag) = match hints.get(hint_members_key(cell, zone, bucket)).await? {
            Some((bytes, tag)) => (BucketSummary::decode(&bytes), Some(tag)),
            None => (None, None),
        };
        match bucket_step(hash, bucket, descending, summary.as_ref()) {
            BucketStep::Found => {
                let members = match summary {
                    Some(BucketSummary::Leaf(members)) => members,
                    _ => BucketMembers::default(),
                };
                return Ok((bucket, members, tag));
            }
            BucketStep::Read {
                bucket: next,
                descending: down,
            } => {
                bucket = next;
                descending = down;
            }
            // An undecodable summary is replaced, not merged.
            BucketStep::Empty => return Ok((bucket, BucketMembers::default(), tag)),
        }
    }
    Ok((bucket, BucketMembers::default(), None))
}

/// Rewrites the leaf of `hash` in `zone` through `change`, by
/// compare-and-set, starting the walk at `depth` and leaving there the
/// depth of the leaf written. A leaf `change` would overfill is split
/// ([`leaf_write`]): both children are written, then the parent is
/// compare-and-set to `Split`, and the walk goes on into the child. The
/// leaf written, or `None` after [`MEMBERS_ATTEMPTS`] lost races.
///
/// Best effort under races: a splitter that loses the parent's
/// compare-and-set may already have overwritten the winner's children
/// with its own view; an entry lost that way returns on its keeper's next
/// renew.
pub async fn update_leaf(
    hints: &dyn HintPublisher,
    cell: &str,
    zone: &str,
    hash: u64,
    depth: &AtomicU32,
    change: impl Fn(BucketMembers) -> BucketMembers,
) -> io::Result<Option<HintBucket>> {
    let (mut lost, mut splits) = (0, 0);
    while lost < MEMBERS_ATTEMPTS && splits <= HINT_HASH_BITS {
        let (bucket, members, tag) =
            find_leaf(hints, cell, zone, hash, depth.load(Ordering::Relaxed)).await?;
        match leaf_write(bucket, change(members)) {
            LeafWrite::Leaf(members) => {
                let bytes = BucketSummary::Leaf(members).bytes();
                if hints.put_if(hint_members_key(cell, zone, bucket), bytes, tag).await? {
                    depth.store(bucket.depth(), Ordering::Relaxed);
                    return Ok(Some(bucket));
                }
                lost += 1;
            }
            LeafWrite::Split {
                depth: split,
                children,
            } => {
                // Children first: a reader that sees `Split` finds both.
                for (child, members) in children {
                    hints
                        .put(
                            hint_members_key(cell, zone, child),
                            BucketSummary::Leaf(members).bytes(),
                        )
                        .await?;
                }
                let parent = BucketSummary::Split { depth: split }.bytes();
                if hints.put_if(hint_members_key(cell, zone, bucket), parent, tag).await? {
                    splits += 1;
                    depth.store(split + 1, Ordering::Relaxed);
                } else {
                    lost += 1;
                }
            }
        }
    }
    Ok(None)
}

/// A keeper's advertising round.
#[derive(Clone, Debug)]
pub struct Advertiser {
    pub cell: String,
    pub keeper: KeeperId,
    pub zone: String,
    pub address: String,
    pub state: HintState,
    pub ttl_ms: u64,
    pub capacity: usize,
    /// The depth of this keeper's leaf as its last round found it (S6),
    /// where its next walk starts; shared by clones. Start at 0, the root.
    pub depth: Arc<AtomicU32>,
}

impl Advertiser {
    fn bucket(&self) -> HintBucket {
        HintBucket::of(hint_hash(self.keeper), self.depth.load(Ordering::Relaxed))
    }

    /// Publishes this keeper's current hint at `now_ms`: joins (or renews)
    /// it in its leaf, splitting a leaf it would overfill, then writes the
    /// hint itself in that leaf's directory (after a split, in the child:
    /// the parent's copy expires). Best effort: a leaf that cannot be
    /// written is left for the next writer.
    pub async fn round(
        &self,
        hints: &dyn HintPublisher,
        store: &SegmentStore,
        now_ms: u64,
    ) -> io::Result<()> {
        let hint = self.hint(store, now_ms);
        let written = update_leaf(
            hints,
            &self.cell,
            &self.zone,
            hint_hash(self.keeper),
            &self.depth,
            |members| members.join(&hint, now_ms),
        )
        .await?;
        let bucket = written.unwrap_or_else(|| self.bucket());
        hints.put(hint_key(&self.cell, bucket, &hint), hint.bytes()).await
    }

    /// Leaves the cell at `now_ms`: drops this keeper from its leaf (best
    /// effort; a last member leaving writes an empty leaf), and publishes a
    /// `Draining` hint that expires now.
    pub async fn leave(&self, hints: &dyn HintPublisher, now_ms: u64) -> io::Result<()> {
        let hint = KeeperHint::of(
            self.keeper,
            self.zone.clone(),
            self.address.clone(),
            HintState::Draining,
            now_ms,
            0,
        );
        let written = update_leaf(
            hints,
            &self.cell,
            &self.zone,
            hint_hash(self.keeper),
            &self.depth,
            |members| members.leave(self.keeper, now_ms),
        )
        .await
        .ok()
        .flatten();
        let bucket = written.unwrap_or_else(|| self.bucket());
        hints.put(hint_key(&self.cell, bucket, &hint), hint.bytes()).await
    }

    /// This keeper's hint at `now_ms`: `Draining` (S7) if the store is
    /// draining, else the configured state.
    pub fn hint(&self, store: &SegmentStore, now_ms: u64) -> KeeperHint {
        let state = if store.draining() {
            HintState::Draining
        } else {
            self.state
        };
        KeeperHint::of(
            self.keeper,
            self.zone.clone(),
            self.address.clone(),
            state,
            now_ms.saturating_add(self.ttl_ms),
            self.capacity.saturating_sub(store.live()) as u64,
        )
        .with_load(store.live() as u64, self.capacity as u64)
    }
}

/// Publish a discovery hint in the same file layout the development
/// registers read: joins it to its leaf (splitting an overfull leaf, children
/// first), then writes the hint beside it. Summaries are read, merged and
/// replaced by rename, walking from the root each time: one loopback cell,
/// best effort.
pub fn publish_local(
    root: &std::path::Path,
    cell: &str,
    hint: &KeeperHint,
    now_ms: u64,
) -> std::io::Result<()> {
    let hash = hint_hash(hint.keeper);
    let summary = |bucket: HintBucket| {
        std::fs::read(root.join(hint_members_key(cell, &hint.zone, bucket)))
            .ok()
            .and_then(|bytes| BucketSummary::decode(&bytes))
    };
    for _ in 0..=HINT_HASH_BITS {
        let (mut bucket, mut descending, mut members) = (HintBucket::ROOT, false, None);
        for _ in 0..MAX_BUCKET_READS {
            let read = summary(bucket);
            match bucket_step(hash, bucket, descending, read.as_ref()) {
                BucketStep::Found => {
                    if let Some(BucketSummary::Leaf(found)) = read {
                        members = Some(found);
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
        match leaf_write(bucket, members.unwrap_or_default().join(hint, now_ms)) {
            LeafWrite::Leaf(members) => {
                let key = hint_members_key(cell, &hint.zone, bucket);
                write_local(root, cell, hint, &key, &BucketSummary::Leaf(members).bytes())?;
                return write_local(root, cell, hint, &hint_key(cell, bucket, hint), &hint.bytes());
            }
            LeafWrite::Split { depth, children } => {
                for (child, members) in children {
                    let key = hint_members_key(cell, &hint.zone, child);
                    write_local(root, cell, hint, &key, &BucketSummary::Leaf(members).bytes())?;
                }
                let key = hint_members_key(cell, &hint.zone, bucket);
                write_local(root, cell, hint, &key, &BucketSummary::Split { depth }.bytes())?;
            }
        }
    }
    Ok(())
}

fn write_local(
    root: &std::path::Path,
    cell: &str,
    hint: &KeeperHint,
    key: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::{fs, io::{Error, ErrorKind, Write}, path::Path};

    if ![cell, hint.zone.as_str()].into_iter().all(|component| {
        !component.is_empty() && component != "." && component != ".."
            && component.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    }) {
        return Err(Error::new(ErrorKind::InvalidInput, "a file hint uses one cell and zone component"));
    }
    let destination = root.join(Path::new(key));
    fs::create_dir_all(destination.parent().expect("a hint key has a parent"))?;
    let pending = root.join(format!(".hint-{}", uuid::Uuid::new_v4()));
    let mut file = fs::File::create_new(&pending)?;
    let written = file.write_all(bytes);
    drop(file);
    let publication = written.and_then(|()| fs::rename(&pending, destination));
    if publication.is_err() { let _ = fs::remove_file(pending); }
    publication
}

/// Hints in the cell's registers bucket.
#[derive(Clone, Debug)]
pub struct S3Hints {
    client: aws_sdk_s3::Client,
    bucket: String,
}

impl S3Hints {
    pub fn new(client: aws_sdk_s3::Client, bucket: impl Into<String>) -> Self {
        Self {
            client,
            bucket: bucket.into(),
        }
    }

    pub async fn from_env(bucket: impl Into<String>) -> Self {
        let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        Self::new(aws_sdk_s3::Client::new(&config), bucket)
    }
}

impl HintPublisher for S3Hints {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            self.client
                .put_object()
                .bucket(&self.bucket)
                .key(key)
                .body(aws_sdk_s3::primitives::ByteStream::from(bytes))
                .send()
                .await
                .map(|_| ())
                .map_err(|error| io::Error::other(error.to_string()))
        })
    }

    fn get<'a>(&'a self, key: String) -> BoxFuture<'a, io::Result<Option<(Vec<u8>, String)>>> {
        Box::pin(async move {
            match self.client.get_object().bucket(&self.bucket).key(key).send().await {
                Ok(output) => {
                    let tag = output.e_tag().unwrap_or_default().to_owned();
                    let bytes = output
                        .body
                        .collect()
                        .await
                        .map_err(|error| io::Error::other(error.to_string()))?
                        .into_bytes()
                        .to_vec();
                    Ok(Some((bytes, tag)))
                }
                Err(error) if error.raw_response().map(|r| r.status().as_u16()) == Some(404) => {
                    Ok(None)
                }
                Err(error) => Err(io::Error::other(error.to_string())),
            }
        })
    }

    fn put_if<'a>(
        &'a self,
        key: String,
        bytes: Vec<u8>,
        expected: Option<String>,
    ) -> BoxFuture<'a, io::Result<bool>> {
        Box::pin(async move {
            let request = self
                .client
                .put_object()
                .bucket(&self.bucket)
                .key(key)
                .body(aws_sdk_s3::primitives::ByteStream::from(bytes));
            let request = match expected {
                None => request.if_none_match("*"),
                Some(tag) => request.if_match(tag),
            };
            match request.send().await {
                Ok(_) => Ok(true),
                // 412: the condition failed; 409: a concurrent conditional
                // write is in flight. Either way another writer won.
                Err(error)
                    if matches!(
                        error.raw_response().map(|r| r.status().as_u16()),
                        Some(412 | 409)
                    ) =>
                {
                    Ok(false)
                }
                Err(error) => Err(io::Error::other(error.to_string())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use logkeeper_keeper::StoreSettings;
    use logkeeper_proto::{MAX_BUCKET_MEMBERS, hint_prefix};
    use parking_lot::Mutex;

    use super::*;

    /// Objects with a version counter as their tag.
    #[derive(Default)]
    struct MemoryPublisher(Mutex<BTreeMap<String, (Vec<u8>, u64)>>);

    impl HintPublisher for MemoryPublisher {
        fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, io::Result<()>> {
            Box::pin(async move {
                let mut objects = self.0.lock();
                let version = objects.get(&key).map_or(0, |(_, v)| v + 1);
                objects.insert(key, (bytes, version));
                Ok(())
            })
        }

        fn get<'a>(&'a self, key: String) -> BoxFuture<'a, io::Result<Option<(Vec<u8>, String)>>> {
            Box::pin(async move {
                Ok(self.0.lock().get(&key).map(|(bytes, v)| (bytes.clone(), v.to_string())))
            })
        }

        fn put_if<'a>(
            &'a self,
            key: String,
            bytes: Vec<u8>,
            expected: Option<String>,
        ) -> BoxFuture<'a, io::Result<bool>> {
            Box::pin(async move {
                let mut objects = self.0.lock();
                let current = objects.get(&key).map(|(_, v)| v.to_string());
                if current != expected {
                    return Ok(false);
                }
                let version = objects.get(&key).map_or(0, |(_, v)| v + 1);
                objects.insert(key, (bytes, version));
                Ok(true)
            })
        }
    }

    fn advertiser(keeper: u128) -> Advertiser {
        Advertiser {
            cell: "c1".into(),
            keeper: KeeperId(keeper),
            zone: "a".into(),
            address: "127.0.0.1:7000".into(),
            state: HintState::Active,
            ttl_ms: 10_000,
            capacity: 100,
            depth: Arc::default(),
        }
    }

    fn summary(hints: &MemoryPublisher, bucket: HintBucket) -> Option<BucketSummary> {
        let objects = hints.0.lock();
        objects
            .get(&hint_members_key("c1", "a", bucket))
            .and_then(|(bytes, _)| BucketSummary::decode(bytes))
    }

    fn leaf(hints: &MemoryPublisher, bucket: HintBucket) -> Vec<(u128, u64)> {
        match summary(hints, bucket) {
            Some(BucketSummary::Leaf(members)) => members
                .hints
                .iter()
                .map(|h| (h.keeper.0, h.expires_at_ms))
                .collect(),
            other => panic!("{bucket:?} is not a leaf: {other:?}"),
        }
    }

    fn store(dir: &std::path::Path, k: u128) -> SegmentStore {
        SegmentStore::open(&dir.join(k.to_string()), StoreSettings::new(KeeperId(k), "a", 1_000)).unwrap()
    }

    #[tokio::test]
    async fn a_keeper_advertises_its_free_capacity_until_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let store = SegmentStore::open(dir.path(), StoreSettings::new(KeeperId(7), "a", 1_000)).unwrap();
        let hints = MemoryPublisher::default();
        let adv = advertiser(7);
        adv.round(&hints, &store, 1_000).await.unwrap();
        // A first keeper creates the root leaf and writes its hint beside it.
        let Some(BucketSummary::Leaf(members)) = summary(&hints, HintBucket::ROOT) else {
            panic!("a root leaf");
        };
        assert_eq!(members.hints.len(), 1);
        let hint = &members.hints[0];
        assert_eq!(hint.keeper, KeeperId(7));
        assert_eq!(hint.expires_at_ms, 11_000);
        assert_eq!(hint.free, 100);
        assert_eq!((hint.load, hint.capacity), (0, 100));
        let published = hints.0.lock();
        let (own, _) = published.get(&hint_key("c1", HintBucket::ROOT, hint)).unwrap();
        assert_eq!(KeeperHint::decode(own).as_ref(), Some(hint));
        assert!(published.keys().all(|key| key.starts_with(&hint_prefix("c1"))));
    }

    /// S1, S8: the leaf is rewritten by compare-and-set on join, renew and
    /// leave; members past their TTL are dropped by the next writer; the
    /// last member leaving writes an empty leaf, not nothing.
    #[tokio::test]
    async fn the_leaf_tracks_join_renew_leave_and_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let hints = MemoryPublisher::default();
        let (one, two) = (store(dir.path(), 7), store(dir.path(), 8));
        let root = HintBucket::ROOT;
        advertiser(7).round(&hints, &one, 1_000).await.unwrap();
        advertiser(8).round(&hints, &two, 2_000).await.unwrap();
        assert_eq!(leaf(&hints, root), vec![(7, 11_000), (8, 12_000)]);
        // Renew replaces the entry.
        advertiser(7).round(&hints, &one, 3_000).await.unwrap();
        assert_eq!(leaf(&hints, root), vec![(7, 13_000), (8, 12_000)]);
        // Leave drops it.
        advertiser(7).leave(&hints, 4_000).await.unwrap();
        assert_eq!(leaf(&hints, root), vec![(8, 12_000)]);
        // The next writer past keeper 8's TTL drops it.
        advertiser(7).round(&hints, &one, 12_500).await.unwrap();
        assert_eq!(leaf(&hints, root), vec![(7, 22_500)]);
        advertiser(7).leave(&hints, 13_000).await.unwrap();
        assert_eq!(leaf(&hints, root), Vec::new(), "an empty leaf is written");
    }

    /// A lost compare-and-set is retried on the fresh summary.
    #[tokio::test]
    async fn a_summary_cas_race_merges_instead_of_overwriting() {
        let hints = MemoryPublisher::default();
        let hint = |k: u128| KeeperHint::of(KeeperId(k), "a", "h:1", HintState::Active, 9_000, 1);
        let depth = AtomicU32::new(0);
        for k in [1u128, 2] {
            let written = update_leaf(&hints, "c1", "a", hint_hash(KeeperId(k)), &depth, |m| {
                m.join(&hint(k), 0)
            })
            .await
            .unwrap();
            assert_eq!(written, Some(HintBucket::ROOT));
        }
        // A stale tag loses.
        let key = hint_members_key("c1", "a", HintBucket::ROOT);
        assert!(!hints.put_if(key, Vec::new(), Some("0".into())).await.unwrap());
        let Some(BucketSummary::Leaf(members)) = summary(&hints, HintBucket::ROOT) else {
            panic!("a root leaf");
        };
        assert_eq!(members.hints, vec![hint(1), hint(2)]);
    }

    /// S6: the keeper that would put a 65th member in a leaf writes both
    /// children, then splits the parent; every member is in exactly one
    /// child, no leaf holds more than 64, and a keeper's next renew writes
    /// its hint in its child.
    #[tokio::test]
    async fn an_overfull_leaf_splits_children_first() {
        let dir = tempfile::tempdir().unwrap();
        let hints = MemoryPublisher::default();
        let keepers: Vec<u128> = (1..=MAX_BUCKET_MEMBERS as u128 + 1).collect();
        let advertisers: Vec<Advertiser> = keepers.iter().map(|k| advertiser(*k)).collect();
        let stores: Vec<SegmentStore> = keepers.iter().map(|k| store(dir.path(), *k)).collect();
        for (adv, store) in advertisers.iter().zip(&stores) {
            adv.round(&hints, store, 1_000).await.unwrap();
        }
        assert_eq!(summary(&hints, HintBucket::ROOT), Some(BucketSummary::Split { depth: 0 }));
        let (zero, one) = (HintBucket::ROOT.child(false).unwrap(), HintBucket::ROOT.child(true).unwrap());
        let (low, high) = (leaf(&hints, zero), leaf(&hints, one));
        assert!(low.len() <= MAX_BUCKET_MEMBERS && high.len() <= MAX_BUCKET_MEMBERS);
        let mut all: Vec<u128> = low.iter().chain(&high).map(|(k, _)| *k).collect();
        all.sort_unstable();
        assert_eq!(all, keepers);
        assert!(low.iter().all(|(k, _)| zero.holds(hint_hash(KeeperId(*k)))));
        assert!(high.iter().all(|(k, _)| one.holds(hint_hash(KeeperId(*k)))));
        // Keeper 1 joined before the split: its renew moves its hint and
        // its cached depth into its child.
        let first = &advertisers[0];
        assert_eq!(first.depth.load(Ordering::Relaxed), 0);
        first.round(&hints, &stores[0], 2_000).await.unwrap();
        assert_eq!(first.depth.load(Ordering::Relaxed), 1);
        let child = HintBucket::of(hint_hash(KeeperId(1)), 1);
        let hint = first.hint(&stores[0], 2_000);
        assert!(hints.0.lock().contains_key(&hint_key("c1", child, &hint)));
    }

    /// S7: a draining keeper's round advertises `Draining`, which no node
    /// places on.
    #[tokio::test]
    async fn a_draining_keeper_advertises_draining() {
        let dir = tempfile::tempdir().unwrap();
        let hints = MemoryPublisher::default();
        let keeper = store(dir.path(), 7);
        keeper.set_draining(true);
        advertiser(7).round(&hints, &keeper, 1_000).await.unwrap();
        let Some(BucketSummary::Leaf(members)) = summary(&hints, HintBucket::ROOT) else {
            panic!("a root leaf");
        };
        assert_eq!(members.hints[0].state, HintState::Draining);
        assert!(!members.hints[0].eligible(1_000));
    }

    #[test]
    fn a_local_keeper_replaces_only_its_exact_hint() {
        let directory = tempfile::tempdir().unwrap();
        let mut hint = KeeperHint::of(KeeperId(7), "zone-a", "127.0.0.1:5448", HintState::Active, 100, 4);
        publish_local(directory.path(), "cell-a", &hint, 0).unwrap();
        let path = directory.path().join(hint_key("cell-a", HintBucket::ROOT, &hint));
        assert_eq!(KeeperHint::decode(&std::fs::read(&path).unwrap()), Some(hint.clone()));
        hint.expires_at_ms = 200;
        publish_local(directory.path(), "cell-a", &hint, 50).unwrap();
        assert_eq!(KeeperHint::decode(&std::fs::read(path).unwrap()), Some(hint.clone()));
        let summary = directory
            .path()
            .join(hint_members_key("cell-a", "zone-a", HintBucket::ROOT));
        assert_eq!(
            BucketSummary::decode(&std::fs::read(summary).unwrap()),
            Some(BucketSummary::Leaf(BucketMembers { hints: vec![hint.clone()] }))
        );
        assert!(publish_local(directory.path(), "../another", &hint, 50).is_err());
    }
}
