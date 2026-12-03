//! Per-segment data keys (`IDEAL.md` §0.1), stored create-only at
//! `keys/<domain>/seg/<segment>` wrapped under the pool's key-encryption key
//! (`keys/<domain>/kek/<pool>`).
//!
//! - The pool's KEK is created create-only via KMS and cached per node so
//!   creating or reading a segment key makes **zero KMS calls per segment**.
//! - Each segment key `K_S` is written create-only under `seg/<segment:032x>`,
//!   sealed under the pool KEK with AES-256-GCM and AAD binding `(pool, segment)`.
//! - Readers fetch `K_S` and cache it for at most [`L_KEY`] on the monotonic
//!   lease clock.
//! - Deleting `K_S` evicts the local cache slot and tombstones
//!   `seg/<segment:032x>` in both buckets, so subsequent reads refuse
//!   [`Error::Punctured`] once any live lease lapses (at most [`L_KEY`]).

use std::{collections::HashMap, sync::Arc, time::Duration};

use crate::{BootClock, Error, Key32, KeyHome, Kms, L_KEY, LeaseClock, Result, clock::Leased};

type KekSlot = Arc<tokio::sync::Mutex<Option<Key32>>>;
type SegSlot = Arc<tokio::sync::Mutex<Option<Leased<Key32>>>>;

pub struct SegmentKeys {
    home: Arc<KeyHome>,
    kms: Arc<dyn Kms>,
    clock: Arc<dyn LeaseClock>,
    /// Cached pool KEKs, one per pool: zero KMS calls per segment.
    keks: parking_lot::Mutex<HashMap<String, KekSlot>>,
    /// Leased per-segment data keys, keyed by `(pool, segment)`, cached for at most `L_KEY`.
    slots: parking_lot::Mutex<HashMap<(String, u128), SegSlot>>,
}

fn check_segment_name(name: &str, what: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && name != "."
        && name != "..";
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{what} {name:?} is not one path segment"
        )))
    }
}

fn kek_path(pool: &str) -> Result<String> {
    check_segment_name(pool, "pool")?;
    Ok(format!("kek/{pool}"))
}

fn kek_context(path: &str) -> Vec<u8> {
    [&b"logkeeper/keyhome/pool-kek/v1/"[..], path.as_bytes()].concat()
}

fn seg_path(segment: u128) -> String {
    format!("seg/{segment:032x}")
}

fn seg_aad(pool: &str, segment: u128) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + 2 + pool.len() + 16);
    out.extend_from_slice(b"logkeeper/keyhome/seg/v1\0");
    out.extend_from_slice(&u16::try_from(pool.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(pool.as_bytes());
    out.extend_from_slice(&segment.to_be_bytes());
    out
}

impl SegmentKeys {
    pub fn new(home: Arc<KeyHome>, kms: Arc<dyn Kms>) -> Self {
        Self::with_clock(home, kms, Arc::new(BootClock))
    }

    pub fn with_clock(home: Arc<KeyHome>, kms: Arc<dyn Kms>, clock: Arc<dyn LeaseClock>) -> Self {
        Self {
            home,
            kms,
            clock,
            keks: parking_lot::Mutex::default(),
            slots: parking_lot::Mutex::default(),
        }
    }

    fn kek_slot(&self, pool: &str) -> KekSlot {
        Arc::clone(self.keks.lock().entry(pool.to_owned()).or_default())
    }

    fn seg_slot(&self, pool: &str, segment: u128) -> SegSlot {
        Arc::clone(
            self.slots
                .lock()
                .entry((pool.to_owned(), segment))
                .or_default(),
        )
    }

    /// The pool's key-encryption key, created create-only if absent and cached
    /// per node so there is no KMS call per segment.
    async fn pool_kek(&self, pool: &str) -> Result<Key32> {
        let path = kek_path(pool)?;
        let slot = self.kek_slot(pool);
        let mut held = slot.lock().await;
        if let Some(kek) = held.as_ref() {
            return Ok(kek.clone());
        }
        let context = kek_context(&path);
        let stored = match self.home.read(&path).await? {
            Some(stored) => stored,
            None => {
                let fresh = Key32::random()?;
                let wrapped = self.kms.wrap(&context, &fresh).await?;
                match self.home.write(&path, None, &wrapped).await {
                    Ok(()) => {
                        *held = Some(fresh.clone());
                        return Ok(fresh);
                    }
                    Err(Error::Conflict) => self
                        .home
                        .read(&path)
                        .await?
                        .ok_or_else(|| Error::Busy(format!("pool KEK {path} vanished as it was created")))?,
                    Err(error) => return Err(error),
                }
            }
        };
        let kek = self.kms.unwrap(&context, &stored.payload).await?;
        *held = Some(kek.clone());
        Ok(kek)
    }

    /// Writes `key` create-only at `keys/<domain>/seg/<segment>`, wrapped under
    /// the cached pool KEK. Refuses [`Error::Conflict`] if already created or
    /// [`Error::Punctured`] if already deleted.
    pub async fn create_segment_key(&self, pool: &str, segment: u128, key: &Key32) -> Result<()> {
        let kek = self.pool_kek(pool).await?;
        let aad = seg_aad(pool, segment);
        let wrapped = crate::seal(&kek, &aad, key.as_bytes())?;
        let started = self.clock.now();
        self.home.write(&seg_path(segment), None, &wrapped).await?;
        let slot = self.seg_slot(pool, segment);
        let mut held = slot.lock().await;
        *held = Some(Leased {
            value: key.clone(),
            until: started + L_KEY,
        });
        Ok(())
    }

    /// Reads `K_S` for `segment` in `pool`, cached for at most [`L_KEY`].
    pub async fn segment_key(&self, pool: &str, segment: u128) -> Result<Key32> {
        Ok(self.leased_segment_key(pool, segment).await?.0)
    }

    /// [`Self::segment_key`] with the time left on its lease (at most [`L_KEY`]).
    pub async fn leased_segment_key(&self, pool: &str, segment: u128) -> Result<(Key32, Duration)> {
        check_segment_name(pool, "pool")?;
        let slot = self.seg_slot(pool, segment);
        let mut held = slot.lock().await;
        if let Some(leased) = held.as_ref() {
            let now = self.clock.now();
            if let Some(key) = leased.live(self.clock.as_ref()) {
                return Ok((key, leased.until.saturating_sub(now)));
            }
        }
        let started = self.clock.now();
        let path = seg_path(segment);
        let Some(stored) = self.home.read(&path).await? else {
            return Err(Error::Invalid(format!("segment key {path} does not exist")));
        };
        let kek = self.pool_kek(pool).await?;
        let bytes = crate::open(&kek, &seg_aad(pool, segment), &stored.payload)?;
        let array: [u8; 32] = bytes
            .try_into()
            .map_err(|_| Error::Corrupt("a segment key is 32 bytes".into()))?;
        let key = Key32::new(array);
        let until = started + L_KEY;
        *held = Some(Leased {
            value: key.clone(),
            until,
        });
        Ok((key, until.saturating_sub(self.clock.now())))
    }

    /// Overwrites `keys/<domain>/seg/<segment>` with a tombstone in both buckets
    /// and evicts any local cached lease. Idempotent.
    pub async fn delete_segment_key(&self, segment: u128) -> Result<()> {
        let matching: Vec<SegSlot> = {
            let mut slots = self.slots.lock();
            let keys: Vec<(String, u128)> = slots
                .keys()
                .filter(|(_, s)| *s == segment)
                .cloned()
                .collect();
            keys.into_iter().filter_map(|k| slots.remove(&k)).collect()
        };
        for slot in matching {
            *slot.lock().await = None;
        }
        self.home.tombstone(&seg_path(segment)).await?;
        Ok(())
    }
}

#[cfg(feature = "logkeeper")]
mod logkeeper_keys {
    use futures::future::BoxFuture;
    use logkeeper_contract::next::PoolId;
    use logkeeper_contract::next::log::SegmentId;
    use logkeeper_contract::segment_keys::{
        Key32 as ContractKey32, SegmentKey, SegmentKeyError, SegmentKeys as ContractSegmentKeys,
    };

    use super::SegmentKeys;
    use crate::{Error, Key32};

    fn map_error(error: Error) -> SegmentKeyError {
        match error {
            Error::Punctured => SegmentKeyError::Punctured,
            Error::Conflict => SegmentKeyError::Conflict,
            Error::Unavailable(message) => SegmentKeyError::Unavailable(message),
            Error::Versioned(bucket) => SegmentKeyError::Unavailable(format!(
                "the key-home bucket {bucket} keeps object versions"
            )),
            Error::Busy(message) => SegmentKeyError::Busy(message),
            Error::Corrupt(message) | Error::Unsupported(message) => {
                SegmentKeyError::Corrupt(message)
            }
            Error::Invalid(message) if message.contains("does not exist") => {
                SegmentKeyError::NotFound
            }
            Error::Invalid(message) => SegmentKeyError::Invalid(message),
            Error::Destroyed => SegmentKeyError::Punctured,
        }
    }

    impl ContractSegmentKeys for SegmentKeys {
        fn create<'a>(
            &'a self,
            pool: &'a PoolId,
            segment: SegmentId,
            key: &'a ContractKey32,
        ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
            Box::pin(async move {
                let k = Key32::new(*key.as_bytes());
                self.create_segment_key(pool.as_str(), segment.0, &k)
                    .await
                    .map_err(map_error)
            })
        }

        fn get<'a>(
            &'a self,
            pool: &'a PoolId,
            segment: SegmentId,
        ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
            Box::pin(async move {
                let (key, valid_for) = self
                    .leased_segment_key(pool.as_str(), segment.0)
                    .await
                    .map_err(map_error)?;
                Ok(SegmentKey {
                    key: ContractKey32::new(*key.as_bytes()),
                    valid_for,
                })
            })
        }

        fn delete<'a>(&'a self, segment: SegmentId) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
            Box::pin(async move { self.delete_segment_key(segment.0).await.map_err(map_error) })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::future::BoxFuture;

    use super::*;
    use crate::{MemoryKeyBucket, MemoryKms};

    struct CountingKms {
        inner: MemoryKms,
        wraps: AtomicUsize,
        unwraps: AtomicUsize,
    }

    impl Kms for CountingKms {
        fn wrap<'a>(&'a self, context: &'a [u8], key: &'a Key32) -> BoxFuture<'a, Result<Vec<u8>>> {
            self.wraps.fetch_add(1, Ordering::SeqCst);
            self.inner.wrap(context, key)
        }
        fn unwrap<'a>(
            &'a self,
            context: &'a [u8],
            wrapped: &'a [u8],
        ) -> BoxFuture<'a, Result<Key32>> {
            self.unwraps.fetch_add(1, Ordering::SeqCst);
            self.inner.unwrap(context, wrapped)
        }
    }

    struct Manual(parking_lot::Mutex<Duration>);

    impl LeaseClock for Manual {
        fn now(&self) -> Duration {
            *self.0.lock()
        }
    }

    #[tokio::test]
    async fn per_segment_keys_use_zero_kms_calls_per_segment_and_expire_within_l_key() {
        let (a, b) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = Arc::new(KeyHome::open("dom", a.clone(), b.clone()).await.unwrap());
        let kms = Arc::new(CountingKms {
            inner: MemoryKms::new(Key32::new([9; 32])),
            wraps: AtomicUsize::new(0),
            unwraps: AtomicUsize::new(0),
        });
        let clock = Arc::new(Manual(parking_lot::Mutex::new(Duration::ZERO)));
        let writer = SegmentKeys::with_clock(Arc::clone(&home), kms.clone(), clock.clone());
        let reader = SegmentKeys::with_clock(Arc::clone(&home), kms.clone(), clock.clone());

        // Create 10 segments: only ONE KMS wrap for the pool KEK, zero per segment.
        let mut keys = Vec::new();
        for seg in 1u128..=10 {
            let k = Key32::random().unwrap();
            writer.create_segment_key("p1", seg, &k).await.unwrap();
            keys.push((seg, k));
        }
        assert_eq!(kms.wraps.load(Ordering::SeqCst), 1, "one wrap for the pool KEK");
        assert_eq!(kms.unwraps.load(Ordering::SeqCst), 0);
        // Create-only: re-creating an existing segment refuses Conflict.
        assert_eq!(
            writer
                .create_segment_key("p1", 1, &Key32::random().unwrap())
                .await,
            Err(Error::Conflict)
        );
        // Check exact path format keys/<domain>/seg/<segment>.
        assert!(a.paths().contains(&format!("keys/dom/seg/{:032x}", 1u128)));
        assert!(b.paths().contains(&format!("keys/dom/seg/{:032x}", 1u128)));

        // Reader reads all 10 segments: only ONE KMS unwrap for the pool KEK!
        for (seg, expected) in &keys {
            assert_eq!(reader.segment_key("p1", *seg).await.unwrap(), *expected);
        }
        assert_eq!(
            kms.unwraps.load(Ordering::SeqCst),
            1,
            "one KMS unwrap per node per pool, zero per segment"
        );

        // Delete segment 1: writer sees Punctured immediately; reader sees it once L_KEY lapses.
        writer.delete_segment_key(1).await.unwrap();
        writer.delete_segment_key(1).await.unwrap();
        assert_eq!(writer.segment_key("p1", 1).await, Err(Error::Punctured));
        assert_eq!(
            writer
                .create_segment_key("p1", 1, &Key32::random().unwrap())
                .await,
            Err(Error::Punctured),
            "a deleted segment key is never re-created"
        );
        *clock.0.lock() = L_KEY - Duration::from_nanos(1);
        let (served, rem) = reader.leased_segment_key("p1", 1).await.unwrap();
        assert_eq!(served, keys[0].1);
        assert_eq!(rem, Duration::from_nanos(1));
        *clock.0.lock() = L_KEY;
        assert_eq!(
            reader.segment_key("p1", 1).await,
            Err(Error::Punctured),
            "after L_KEY, deleted segment key refuses Punctured everywhere"
        );
        // Other segments remain readable.
        assert_eq!(reader.segment_key("p1", 2).await.unwrap(), keys[1].1);
        // Wrong pool cannot unwrap another pool's segment key.
        assert!(reader.segment_key("p2", 2).await.is_err());
    }
}
