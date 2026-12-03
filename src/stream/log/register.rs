//! The head register (SPEC r4 §3.1, L2): `head/<pool>/<hh>/<db>`, one
//! object per database, written only by conditional put: create with
//! `If-None-Match: *`, replace with `If-Match: <etag>`. It is the only
//! mutable state that decides who writes.
//!
//! `hh` is the first byte of `SHA-256(db)` in hex (Q8), so a pool's heads
//! spread over 256 S3 partitions while IAM still confines `head/<pool>/`.
//! Throttling (`SlowDown`, 503) surfaces as [`RegisterError::Busy`], which
//! callers queue and retry; it never decides anything.
//!
//! Assumption `A-obj-cas`: a conditional put on one key is a linearizable
//! compare-and-set, and a GET returns the latest value.

use std::collections::HashMap;

use bytes::Bytes;
use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::DbRef;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

/// The opaque version tag of a stored object (an S3 ETag).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Tag(pub String);

/// The condition of a put.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Condition {
    /// `If-None-Match: *`.
    Absent,
    /// `If-Match: <tag>`.
    Matches(Tag),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisterError {
    /// The condition failed (`412`): another write won.
    Lost,
    /// Throttled (`SlowDown`, `503`): nothing happened; retry later.
    Busy,
    /// The outcome is unknown (a timeout or a dropped connection): the put
    /// may have taken effect. Re-read and compare the seal nonce.
    Ambiguous,
    /// Anything else, definite.
    Failed(String),
}

/// A store of CAS registers.
pub trait RegisterStore: Send + Sync {
    /// The object's bytes and tag, by a strongly consistent read.
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>>;

    /// Writes `bytes` under `key` if `condition` holds; returns the new tag.
    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>>;
}

/// The key of a database's head: `head/<pool>/<hh>/<db:032x>`.
pub fn head_key(db: &DbRef) -> String {
    let digest = Sha256::digest(db.db.0.to_be_bytes());
    format!("head/{}/{:02x}/{:032x}", db.pool, digest[0], db.db.0)
}

/// Faults a [`MemoryRegisters`] injects into its next puts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegisterFaults {
    /// Refuse this many puts with `Busy` (nothing written).
    pub busy: u32,
    /// Apply this many puts but answer `Ambiguous`.
    pub ambiguous: u32,
}

type RegisterState = (HashMap<String, (Bytes, Tag)>, u64, RegisterFaults);

/// In-memory registers: tags are a counter, so every write has a fresh tag.
#[derive(Default)]
pub struct MemoryRegisters {
    state: Mutex<RegisterState>,
}

impl MemoryRegisters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Arms faults for the next puts.
    pub fn fault(&self, faults: RegisterFaults) {
        self.state.lock().2 = faults;
    }

    /// Every key held.
    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.state.lock().0.keys().cloned().collect();
        keys.sort();
        keys
    }
}

impl RegisterStore for MemoryRegisters {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            Ok(self.state.lock().0.get(key).cloned())
        })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            let mut state = self.state.lock();
            let (objects, counter, faults) = &mut *state;
            if faults.busy > 0 {
                faults.busy -= 1;
                return Err(RegisterError::Busy);
            }
            let holds = match (&condition, objects.get(key)) {
                (Condition::Absent, None) => true,
                (Condition::Matches(tag), Some((_, current))) => tag == current,
                _ => false,
            };
            if !holds {
                return Err(RegisterError::Lost);
            }
            *counter += 1;
            let tag = Tag(format!("\"{counter}\""));
            objects.insert(key.to_owned(), (bytes, tag.clone()));
            if faults.ambiguous > 0 {
                faults.ambiguous -= 1;
                return Err(RegisterError::Ambiguous);
            }
            Ok(tag)
        })
    }
}

#[cfg(feature = "s3")]
pub use s3::S3Registers;

#[cfg(feature = "s3")]
mod s3 {
    //! S3 registers. The bucket policy should require a conditional header
    //! on every `PutObject` under `head/` (SPEC r4 §3.1, Q18).

    use aws_sdk_s3::Client;
    use aws_sdk_s3::error::SdkError;
    use aws_sdk_s3::primitives::ByteStream;
    use bytes::Bytes;
    use logkeeper_contract::BoxFuture;

    use super::{Condition, RegisterError, RegisterStore, Tag};

    #[derive(Clone, Debug)]
    pub struct S3Registers {
        client: Client,
        bucket: String,
    }

    impl S3Registers {
        pub fn new(client: Client, bucket: impl Into<String>) -> Self {
            Self {
                client,
                bucket: bucket.into(),
            }
        }

        /// Registers using the ambient AWS configuration.
        pub async fn from_env(bucket: impl Into<String>) -> Self {
            let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
            Self::new(Client::new(&config), bucket)
        }
    }

    fn classify<E: std::error::Error + Send + Sync + 'static>(
        error: SdkError<E, aws_sdk_s3::config::http::HttpResponse>,
    ) -> RegisterError {
        let status = error.raw_response().map(|r| r.status().as_u16());
        match (&error, status) {
            (_, Some(412)) => RegisterError::Lost,
            // 409 ConditionalRequestConflict: a concurrent conditional write
            // is in flight; nothing happened here.
            (_, Some(409)) | (_, Some(503)) | (_, Some(429)) => RegisterError::Busy,
            (SdkError::TimeoutError(_), _)
            | (SdkError::DispatchFailure(_), _)
            | (SdkError::ResponseError(_), _) => RegisterError::Ambiguous,
            (_, Some(code)) if code >= 500 => RegisterError::Ambiguous,
            _ => RegisterError::Failed(error.to_string()),
        }
    }

    impl RegisterStore for S3Registers {
        fn get<'a>(
            &'a self,
            key: &'a str,
        ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
            Box::pin(async move {
                match self
                    .client
                    .get_object()
                    .bucket(&self.bucket)
                    .key(key)
                    .send()
                    .await
                {
                    Ok(output) => {
                        let tag = Tag(output.e_tag().unwrap_or_default().to_owned());
                        let body = output
                            .body
                            .collect()
                            .await
                            .map_err(|e| RegisterError::Failed(e.to_string()))?;
                        Ok(Some((body.into_bytes(), tag)))
                    }
                    Err(SdkError::ServiceError(service)) if service.err().is_no_such_key() => {
                        Ok(None)
                    }
                    Err(error)
                        if error.raw_response().map(|r| r.status().as_u16()) == Some(404) =>
                    {
                        Ok(None)
                    }
                    Err(error) => Err(match classify(error) {
                        // A read changes nothing: an unknown outcome is a retry.
                        RegisterError::Ambiguous => RegisterError::Busy,
                        other => other,
                    }),
                }
            })
        }

        fn put<'a>(
            &'a self,
            key: &'a str,
            bytes: Bytes,
            condition: Condition,
        ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
            Box::pin(async move {
                let request = self
                    .client
                    .put_object()
                    .bucket(&self.bucket)
                    .key(key)
                    .body(ByteStream::from(bytes));
                let request = match condition {
                    Condition::Absent => request.if_none_match("*"),
                    Condition::Matches(tag) => request.if_match(tag.0),
                };
                match request.send().await {
                    Ok(output) => Ok(Tag(output.e_tag().unwrap_or_default().to_owned())),
                    Err(error) => Err(classify(error)),
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::next::log::{CellId, DbId, PoolId};

    #[test]
    fn head_keys_shard_under_the_pool() {
        let db = |n| DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p1").unwrap(),
            db: DbId(n),
        };
        let key = head_key(&db(5));
        assert!(key.starts_with("head/p1/"));
        assert_eq!(key.split('/').nth(2).map(str::len), Some(2));
        assert!(key.ends_with(&format!("{:032x}", 5u128)));
        let shards: std::collections::BTreeSet<_> = (0..64)
            .map(|n| head_key(&db(n)).split('/').nth(2).unwrap().to_owned())
            .collect();
        assert!(shards.len() > 16, "heads spread over shards");
    }

    #[tokio::test]
    async fn memory_registers_compare_and_set() {
        let store = MemoryRegisters::new();
        let tag = store
            .put("k", Bytes::from_static(b"a"), Condition::Absent)
            .await
            .unwrap();
        assert_eq!(
            store
                .put("k", Bytes::from_static(b"b"), Condition::Absent)
                .await,
            Err(RegisterError::Lost)
        );
        let next = store
            .put(
                "k",
                Bytes::from_static(b"b"),
                Condition::Matches(tag.clone()),
            )
            .await
            .unwrap();
        assert_ne!(next, tag);
        assert_eq!(
            store
                .put("k", Bytes::from_static(b"c"), Condition::Matches(tag))
                .await,
            Err(RegisterError::Lost)
        );
        store.fault(RegisterFaults {
            busy: 1,
            ambiguous: 0,
        });
        assert_eq!(
            store
                .put(
                    "k",
                    Bytes::from_static(b"c"),
                    Condition::Matches(next.clone())
                )
                .await,
            Err(RegisterError::Busy)
        );
        assert_eq!(
            store.get("k").await.unwrap().map(|(b, _)| b),
            Some(Bytes::from_static(b"b"))
        );
    }
}
