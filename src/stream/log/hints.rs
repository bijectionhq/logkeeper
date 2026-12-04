//! Keeper hints: each keeper advertises itself at
//! `keeper/<cell>/<zone>/<ring>/<keeper>`, and nothing else lists keepers.
//! There is no central roster.
//!
//! A hint is liveness only: a node chooses a new segment's members from hints
//! by rendezvous hashing ([`KeeperSet::choose`]); a stale hint naming a dead
//! keeper costs a failed genesis and a fall-over to the next candidate of that
//! zone, never safety. Keepers still refuse a genesis without three distinct
//! zones, by their own certificates.

use std::collections::BTreeMap;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::{KeeperId, LOG_FORMAT, Member};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use super::KeeperSet;
use super::register::RegisterError;
use super::store::SegmentStore;

/// Whether a keeper takes new segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintState {
    Serving,
    /// Takes no new segment; its writers self-seal elsewhere, paced.
    Draining,
}

/// One keeper's self-advertised record (`logkeeper/keeper-hint/v5\0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperHint {
    pub keeper: KeeperId,
    /// The zone its certificate names.
    pub zone: String,
    /// `host:port` of its segment wire.
    pub address: String,
    /// Genesis formats it reads.
    pub formats: Vec<u16>,
    pub state: HintState,
    /// The writer's wall clock, ms since the Unix epoch, past which a reader
    /// ignores the hint.
    pub expires_at_ms: u64,
    /// Live segments it can still take (`Full` at zero).
    pub free: u64,
}

/// Format tag (bumped for IDEAL §0: epoch report fields removed). Older `v4`
/// hints are refused.
const TAG: &[u8] = b"logkeeper/keeper-hint/v5\0";

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(&s.as_bytes()[..s.len().min(usize::from(u16::MAX))]);
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.take(16)?.try_into().ok()?))
    }
    fn str(&mut self) -> Option<String> {
        let len = usize::from(self.u16()?);
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

impl KeeperHint {
    pub fn of(
        keeper: KeeperId,
        zone: impl Into<String>,
        address: impl Into<String>,
        state: HintState,
        expires_at_ms: u64,
        free: u64,
    ) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            address: address.into(),
            formats: vec![LOG_FORMAT],
            state,
            expires_at_ms,
            free,
        }
    }

    /// Canonical bytes: tag, keeper u128, zone, address, formats (u16 count,
    /// u16 each), state u8, expiry u64, free u64.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        put_str(&mut out, &self.zone);
        put_str(&mut out, &self.address);
        out.extend_from_slice(&u16::try_from(self.formats.len()).unwrap_or(0).to_be_bytes());
        for format in &self.formats {
            out.extend_from_slice(&format.to_be_bytes());
        }
        out.push(match self.state {
            HintState::Serving => 0,
            HintState::Draining => 1,
        });
        out.extend_from_slice(&self.expires_at_ms.to_be_bytes());
        out.extend_from_slice(&self.free.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = In(bytes.strip_prefix(TAG)?);
        let keeper = KeeperId(input.u128()?);
        let zone = input.str()?;
        let address = input.str()?;
        let formats = (0..input.u16()?)
            .map(|_| input.u16())
            .collect::<Option<Vec<_>>>()?;
        let state = match input.take(1)?[0] {
            0 => HintState::Serving,
            1 => HintState::Draining,
            _ => return None,
        };
        let expires_at_ms = input.u64()?;
        let free = input.u64()?;
        input.0.is_empty().then_some(Self {
            keeper,
            zone,
            address,
            formats,
            state,
            expires_at_ms,
            free,
        })
    }

    pub fn live(&self, now_ms: u64) -> bool {
        self.expires_at_ms > now_ms
    }

    pub fn eligible(&self, now_ms: u64) -> bool {
        self.live(now_ms)
            && self.state == HintState::Serving
            && self.free > 0
            && self.formats.contains(&LOG_FORMAT)
    }
}

fn ring(keeper: KeeperId) -> String {
    format!("{:02x}", Sha256::digest(keeper.0.to_be_bytes())[0])
}

pub fn hint_prefix(cell: &str) -> String {
    format!("keeper/{cell}/")
}

pub fn hint_key(cell: &str, hint: &KeeperHint) -> String {
    format!(
        "keeper/{cell}/{}/{}/{:032x}",
        hint.zone,
        ring(hint.keeper),
        hint.keeper.0
    )
}

pub type Objects = Vec<(String, Vec<u8>)>;

/// Where keepers publish hints and nodes list them.
pub trait HintStore: Send + Sync {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>>;

    fn get_prefix<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Objects, RegisterError>>;

    fn list<'a>(&'a self, cell: &'a str) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>>;

    fn publish<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        self.put(hint_key(cell, hint), hint.bytes())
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

    fn list<'a>(&'a self, cell: &'a str) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>> {
        Box::pin(async move {
            Ok(self
                .get_prefix(hint_prefix(cell))
                .await?
                .into_iter()
                .filter_map(|(_, bytes)| KeeperHint::decode(&bytes))
                .collect())
        })
    }
}

/// The keepers a node may place new segments on: the eligible hints.
pub fn keeper_set(hints: &[KeeperHint], now_ms: u64) -> KeeperSet {
    KeeperSet::new(
        hints
            .iter()
            .filter(|hint| hint.eligible(now_ms))
            .map(|hint| Member {
                keeper: hint.keeper,
                zone: hint.zone.clone(),
            })
            .collect(),
    )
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
        hints: &dyn HintStore,
        store: &SegmentStore,
        now_ms: u64,
    ) -> Result<(), RegisterError> {
        hints.publish(&self.cell, &self.hint(store, now_ms)).await
    }

    pub(crate) fn hint(&self, store: &SegmentStore, now_ms: u64) -> KeeperHint {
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
#[cfg_attr(not(feature = "stream"), allow(dead_code))]
pub(crate) fn publish_local(root: &std::path::Path, cell: &str, hint: &KeeperHint) -> std::io::Result<()> {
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

#[cfg(feature = "s3")]
pub use s3::S3Hints;

#[cfg(feature = "s3")]
mod s3 {
    use aws_sdk_s3::Client;
    use aws_sdk_s3::primitives::ByteStream;
    use logkeeper_contract::BoxFuture;

    use super::{HintStore, KeeperHint, Objects, hint_prefix};
    use crate::stream::log::register::RegisterError;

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

        async fn get(&self, key: &str) -> Result<Vec<u8>, RegisterError> {
            let output = self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(key)
                .send()
                .await
                .map_err(failed)?;
            Ok(output
                .body
                .collect()
                .await
                .map_err(failed)?
                .into_bytes()
                .to_vec())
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
                    let bytes = self.get(&key).await?;
                    out.push((key, bytes));
                }
                Ok(out)
            })
        }

        fn list<'a>(
            &'a self,
            cell: &'a str,
        ) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>> {
            Box::pin(async move {
                let objects = self.get_prefix(hint_prefix(cell)).await?;
                Ok(objects
                    .into_iter()
                    .filter_map(|(_, bytes)| KeeperHint::decode(&bytes))
                    .collect())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::log::store::StoreSettings;

    #[tokio::test]
    async fn hints_round_trip_refuse_old_v4_and_advertise() {
        let hint = KeeperHint::of(KeeperId(7), "a", "127.0.0.1:7000", HintState::Serving, 5_000, 100);
        let bytes = hint.bytes();
        assert_eq!(KeeperHint::decode(&bytes), Some(hint.clone()));
        assert!(hint.eligible(4_999));
        assert!(!hint.eligible(5_000));
        // Old v4 tag is refused.
        let mut old = b"logkeeper/keeper-hint/v4\0".to_vec();
        old.extend_from_slice(&bytes[TAG.len()..]);
        assert_eq!(KeeperHint::decode(&old), None);

        let dir = tempfile::tempdir().unwrap();
        let store = SegmentStore::open(dir.path(), StoreSettings::new(KeeperId(7), "a", 1_000)).unwrap();
        let hints = MemoryHints::new();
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
        let listed = hints.list("c1").await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].keeper, KeeperId(7));
        assert_eq!(listed[0].expires_at_ms, 11_000);
        assert_eq!(listed[0].free, 100);
    }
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
