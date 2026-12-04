//! Keeper hints, the keeper's side (SPEC r4 §2): each keeper advertises
//! itself at `keeper/<cell>/<zone>/<ring>/<keeper>`, in the cell's registers
//! bucket or, for a loopback keeper, in the cell's local register directory.
//! A hint is liveness only.
//!
//! The record's format is `logkeeper_proto::hint`'s; listing hints and
//! placing segments from them is the client's (`logkeeper`'s hint store).

use std::io;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::KeeperId;
use logkeeper_keeper::SegmentStore;
pub use logkeeper_proto::hint::{HintState, KeeperHint, hint_key};

/// Where a keeper publishes its hint.
pub trait HintPublisher: Send + Sync {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, io::Result<()>>;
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
}

impl Advertiser {
    /// Publishes this keeper's current hint at `now_ms`.
    pub async fn round(
        &self,
        hints: &dyn HintPublisher,
        store: &SegmentStore,
        now_ms: u64,
    ) -> io::Result<()> {
        let hint = self.hint(store, now_ms);
        hints.put(hint_key(&self.cell, &hint), hint.bytes()).await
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
    }
}

/// Publish a discovery hint in the same file layout the development registers read.
pub fn publish_local(root: &std::path::Path, cell: &str, hint: &KeeperHint) -> std::io::Result<()> {
    use std::{fs, io::{Error, ErrorKind, Write}, path::Path};

    let key = hint_key(cell, hint);
    if ![cell, hint.zone.as_str()].into_iter().all(|component| {
        !component.is_empty() && component != "." && component != ".."
            && component.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    }) {
        return Err(Error::new(ErrorKind::InvalidInput, "a file hint uses one cell and zone component"));
    }
    let destination = root.join(Path::new(&key));
    fs::create_dir_all(destination.parent().expect("a hint key has a parent"))?;
    let pending = root.join(format!(".hint-{}", uuid::Uuid::new_v4()));
    let mut file = fs::File::create_new(&pending)?;
    let written = file.write_all(&hint.bytes());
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
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use logkeeper_keeper::StoreSettings;
    use logkeeper_proto::hint::hint_prefix;
    use parking_lot::Mutex;

    use super::*;

    #[derive(Default)]
    struct MemoryPublisher(Mutex<BTreeMap<String, Vec<u8>>>);

    impl HintPublisher for MemoryPublisher {
        fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, io::Result<()>> {
            Box::pin(async move {
                self.0.lock().insert(key, bytes);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn a_keeper_advertises_its_free_capacity_until_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let store = SegmentStore::open(dir.path(), StoreSettings::new(KeeperId(7), "a", 1_000)).unwrap();
        let hints = MemoryPublisher::default();
        let adv = Advertiser {
            cell: "c1".into(),
            keeper: KeeperId(7),
            zone: "a".into(),
            address: "127.0.0.1:7000".into(),
            state: HintState::Serving,
            ttl_ms: 10_000,
            capacity: 100,
        };
        adv.round(&hints, &store, 1_000).await.unwrap();
        let published = hints.0.lock();
        let listed: Vec<KeeperHint> = published
            .iter()
            .filter(|(key, _)| key.starts_with(&hint_prefix("c1")))
            .filter_map(|(_, bytes)| KeeperHint::decode(bytes))
            .collect();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].keeper, KeeperId(7));
        assert_eq!(listed[0].expires_at_ms, 11_000);
        assert_eq!(listed[0].free, 100);
    }

    #[test]
    fn a_local_keeper_replaces_only_its_exact_hint() {
        let directory = tempfile::tempdir().unwrap();
        let mut hint = KeeperHint::of(KeeperId(7), "zone-a", "127.0.0.1:5448", HintState::Serving, 100, 4);
        publish_local(directory.path(), "cell-a", &hint).unwrap();
        let path = directory.path().join(hint_key("cell-a", &hint));
        assert_eq!(KeeperHint::decode(&std::fs::read(&path).unwrap()), Some(hint.clone()));
        hint.expires_at_ms = 200;
        publish_local(directory.path(), "cell-a", &hint).unwrap();
        assert_eq!(KeeperHint::decode(&std::fs::read(path).unwrap()), Some(hint.clone()));
        assert!(publish_local(directory.path(), "../another", &hint).is_err());
    }
}
