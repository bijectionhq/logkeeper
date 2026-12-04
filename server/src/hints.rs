//! Keeper hints, the keeper's side (SPEC r4 §2, SCALE-v1 S1): each keeper
//! advertises itself at `hint/<cell>/<zone>/<bucket>/<keeper>`, in the cell's
//! registers bucket or, for a loopback keeper, in the cell's local register
//! directory, and keeps its bucket's summary `.../<bucket>/_members` current
//! by compare-and-set (best effort: a lost race or a failed write leaves the
//! summary stale, and the next writer of the bucket repairs it). A hint is
//! liveness only.
//!
//! The record's format is `logkeeper-proto`'s (`KeeperHint`, `BucketMembers`);
//! reading hints and placing segments from them is the client's
//! (`logkeeper`'s hint store).

use std::io;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::KeeperId;
use logkeeper_keeper::SegmentStore;
use logkeeper_proto::{BucketMembers, HintState, KeeperHint, hint_key_in, hint_members_key_of};

/// Compare-and-set attempts on a bucket summary per round before giving up
/// (best effort: the summary is liveness only).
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

/// Rewrites the summary at `key` through `change`, by compare-and-set,
/// at most [`MEMBERS_ATTEMPTS`] times. Whether it was written.
pub async fn update_members(
    hints: &dyn HintPublisher,
    key: String,
    change: impl Fn(BucketMembers) -> BucketMembers,
) -> io::Result<bool> {
    for _ in 0..MEMBERS_ATTEMPTS {
        let (members, tag) = match hints.get(key.clone()).await? {
            // An undecodable summary is replaced, not merged.
            Some((bytes, tag)) => (BucketMembers::decode(&bytes).unwrap_or_default(), Some(tag)),
            None => (BucketMembers::default(), None),
        };
        if hints.put_if(key.clone(), change(members).bytes(), tag).await? {
            return Ok(true);
        }
    }
    Ok(false)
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
    /// `B`, the cell's hint buckets per zone (`logkeeper_proto::HINT_BUCKETS`
    /// unless the cell was created with another).
    pub buckets: u32,
}

impl Advertiser {
    /// Publishes this keeper's current hint at `now_ms`, then joins (or
    /// renews) it in its bucket's summary, best effort: a summary that
    /// cannot be written is left for the next writer, and the hint itself
    /// stays readable by a bucket listing.
    pub async fn round(
        &self,
        hints: &dyn HintPublisher,
        store: &SegmentStore,
        now_ms: u64,
    ) -> io::Result<()> {
        let hint = self.hint(store, now_ms);
        hints
            .put(hint_key_in(&self.cell, &hint, self.buckets), hint.bytes())
            .await?;
        let _ = update_members(
            hints,
            hint_members_key_of(&self.cell, &hint, self.buckets),
            |members| members.join(&hint, now_ms),
        )
        .await;
        Ok(())
    }

    /// Leaves the cell at `now_ms`: publishes a `Draining` hint that expires
    /// now, and drops this keeper from its bucket's summary (best effort).
    pub async fn leave(&self, hints: &dyn HintPublisher, now_ms: u64) -> io::Result<()> {
        let hint = KeeperHint::of(
            self.keeper,
            self.zone.clone(),
            self.address.clone(),
            HintState::Draining,
            now_ms,
            0,
        );
        hints
            .put(hint_key_in(&self.cell, &hint, self.buckets), hint.bytes())
            .await?;
        let _ = update_members(
            hints,
            hint_members_key_of(&self.cell, &hint, self.buckets),
            |members| members.leave(self.keeper, now_ms),
        )
        .await;
        Ok(())
    }

    pub fn hint(&self, store: &SegmentStore, now_ms: u64) -> KeeperHint {
        KeeperHint::of(
            self.keeper,
            self.zone.clone(),
            self.address.clone(),
            self.state,
            now_ms.saturating_add(self.ttl_ms),
            self.capacity.saturating_sub(store.live()) as u64,
        )
        .with_load(store.live() as u64, self.capacity as u64)
    }
}

/// Publish a discovery hint, and its bucket's summary, in the same file layout
/// the development registers read (`buckets` per zone). The summary is
/// read, merged and replaced by rename: one loopback cell, best effort.
pub fn publish_local(
    root: &std::path::Path,
    cell: &str,
    hint: &KeeperHint,
    buckets: u32,
    now_ms: u64,
) -> std::io::Result<()> {
    let key = hint_key_in(cell, hint, buckets);
    write_local(root, cell, hint, &key, &hint.bytes())?;
    let summary = hint_members_key_of(cell, hint, buckets);
    let members = std::fs::read(root.join(&summary))
        .ok()
        .and_then(|bytes| BucketMembers::decode(&bytes))
        .unwrap_or_default()
        .join(hint, now_ms);
    write_local(root, cell, hint, &summary, &members.bytes())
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
    use logkeeper_proto::{HINT_BUCKETS, hint_bucket, hint_key, hint_members_key, hint_prefix};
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
            state: HintState::Serving,
            ttl_ms: 10_000,
            capacity: 100,
            buckets: HINT_BUCKETS,
        }
    }

    #[tokio::test]
    async fn a_keeper_advertises_its_free_capacity_until_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let store = SegmentStore::open(dir.path(), StoreSettings::new(KeeperId(7), "a", 1_000)).unwrap();
        let hints = MemoryPublisher::default();
        let adv = advertiser(7);
        adv.round(&hints, &store, 1_000).await.unwrap();
        let published = hints.0.lock();
        let bucket = hint_bucket(KeeperId(7), HINT_BUCKETS);
        let listed: Vec<KeeperHint> = published
            .iter()
            .filter(|(key, _)| key.starts_with(&hint_prefix("c1")))
            .filter_map(|(_, (bytes, _))| KeeperHint::decode(bytes))
            .collect();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].keeper, KeeperId(7));
        assert_eq!(listed[0].expires_at_ms, 11_000);
        assert_eq!(listed[0].free, 100);
        assert_eq!((listed[0].load, listed[0].capacity), (0, 100));
        assert!(published.contains_key(&hint_key("c1", &listed[0])));
        // The bucket's summary names it too.
        let (summary, _) = published.get(&hint_members_key("c1", "a", bucket)).unwrap();
        let members = BucketMembers::decode(summary).unwrap();
        assert_eq!(members.hints, listed);
    }

    /// S1: the summary is rewritten by compare-and-set on join, renew and
    /// leave; members past their TTL are dropped by the next writer.
    #[tokio::test]
    async fn the_bucket_summary_tracks_join_renew_leave_and_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let hints = MemoryPublisher::default();
        // Two keepers of zone `a` in one bucket.
        let first = 7u128;
        let bucket = hint_bucket(KeeperId(first), HINT_BUCKETS);
        let second = (first + 1..10_000)
            .find(|k| hint_bucket(KeeperId(*k), HINT_BUCKETS) == bucket)
            .unwrap();
        let store = |k: u128| {
            SegmentStore::open(
                &dir.path().join(k.to_string()),
                StoreSettings::new(KeeperId(k), "a", 1_000),
            )
            .unwrap()
        };
        let (one, two) = (store(first), store(second));
        let key = hint_members_key("c1", "a", bucket);
        let members = |hints: &MemoryPublisher| {
            let objects = hints.0.lock();
            BucketMembers::decode(&objects.get(&key).unwrap().0)
                .unwrap()
                .hints
                .iter()
                .map(|h| (h.keeper.0, h.expires_at_ms))
                .collect::<Vec<_>>()
        };
        advertiser(first).round(&hints, &one, 1_000).await.unwrap();
        advertiser(second).round(&hints, &two, 2_000).await.unwrap();
        assert_eq!(members(&hints), vec![(first, 11_000), (second, 12_000)]);
        // Renew replaces the entry.
        advertiser(first).round(&hints, &one, 3_000).await.unwrap();
        assert_eq!(members(&hints), vec![(first, 13_000), (second, 12_000)]);
        // Leave drops it.
        advertiser(first).leave(&hints, 4_000).await.unwrap();
        assert_eq!(members(&hints), vec![(second, 12_000)]);
        // The next writer past `second`'s TTL drops it.
        advertiser(first).round(&hints, &one, 12_500).await.unwrap();
        assert_eq!(members(&hints), vec![(first, 22_500)]);
    }

    /// A lost compare-and-set is retried on the fresh summary; a summary
    /// that cannot be written leaves the hint itself published.
    #[tokio::test]
    async fn a_summary_cas_race_merges_instead_of_overwriting() {
        let hints = MemoryPublisher::default();
        let hint = |k: u128| KeeperHint::of(KeeperId(k), "a", "h:1", HintState::Serving, 9_000, 1);
        let key = "hint/c1/a/0/_members".to_owned();
        assert!(update_members(&hints, key.clone(), |m| m.join(&hint(1), 0)).await.unwrap());
        assert!(update_members(&hints, key.clone(), |m| m.join(&hint(2), 0)).await.unwrap());
        // A stale tag loses.
        assert!(!hints.put_if(key.clone(), Vec::new(), Some("0".into())).await.unwrap());
        let objects = hints.0.lock();
        let members = BucketMembers::decode(&objects.get(&key).unwrap().0).unwrap();
        assert_eq!(members.hints, vec![hint(1), hint(2)]);
    }

    #[test]
    fn a_local_keeper_replaces_only_its_exact_hint() {
        let directory = tempfile::tempdir().unwrap();
        let mut hint = KeeperHint::of(KeeperId(7), "zone-a", "127.0.0.1:5448", HintState::Serving, 100, 4);
        publish_local(directory.path(), "cell-a", &hint, HINT_BUCKETS, 0).unwrap();
        let path = directory.path().join(hint_key("cell-a", &hint));
        assert_eq!(KeeperHint::decode(&std::fs::read(&path).unwrap()), Some(hint.clone()));
        hint.expires_at_ms = 200;
        publish_local(directory.path(), "cell-a", &hint, HINT_BUCKETS, 50).unwrap();
        assert_eq!(KeeperHint::decode(&std::fs::read(path).unwrap()), Some(hint.clone()));
        let summary = directory
            .path()
            .join(hint_members_key_of("cell-a", &hint, HINT_BUCKETS));
        assert_eq!(
            BucketMembers::decode(&std::fs::read(summary).unwrap()).unwrap().hints,
            vec![hint.clone()]
        );
        assert!(publish_local(directory.path(), "../another", &hint, HINT_BUCKETS, 50).is_err());
    }
}
