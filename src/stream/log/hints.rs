//! Keeper hints, the client's side: listing the hints keepers publish at
//! `keeper/<cell>/<zone>/<ring>/<keeper>` and choosing members from them.
//! Nothing else lists keepers: there is no central roster.
//!
//! A hint is liveness only: a node chooses a new segment's members from hints
//! by rendezvous hashing ([`KeeperSet::choose`]); a stale hint naming a dead
//! keeper costs a failed genesis and a fall-over to the next candidate of that
//! zone, never safety. Keepers still refuse a genesis without three distinct
//! zones, by their own certificates.
//!
//! The record's format is `logkeeper_proto::hint`'s, re-exported here; the
//! keeper's publishing round is `logkeeper-server`'s.

use std::collections::BTreeMap;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::Member;
use parking_lot::Mutex;

pub use logkeeper_proto::hint::{HintState, KeeperHint, hint_key, hint_prefix};

use super::KeeperSet;
use super::register::RegisterError;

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
