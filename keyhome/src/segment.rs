//! Per-segment data keys (`IDEAL.md` §0.1), stored create-only at
//! `keys/<domain>/db/<db>/seg/<segment>` (SCALE-v1 S4) wrapped under the pool's
//! key-encryption key (`keys/<domain>/kek/<pool>`).
//!
//! - The pool's KEK is created create-only via KMS and cached per node so
//!   creating or reading a segment key makes **zero KMS calls per segment**.
//! - Each segment key `K_S` is written create-only under
//!   `db/<db:032x>/seg/<segment:032x>`, sealed under the pool KEK with
//!   AES-256-GCM. Its envelope records `expected`, the head version the
//!   creating genesis attempt's CAS expects (KS-ORPHAN-v1), and the AAD binds
//!   `(pool, db, segment, expected)`.
//! - Readers fetch `K_S` and cache it for at most [`L_KEY`] on the monotonic
//!   lease clock.
//! - Deleting `K_S` evicts the local cache slot and tombstones its object in
//!   both buckets, so subsequent reads refuse [`Error::Punctured`] once any live
//!   lease lapses (at most [`L_KEY`]).
//! - [`SegmentKeys::list_segment_keys`] lists one database's prefix only, so
//!   orphan collection costs what that database holds, never the cell.
//! - A segment key is sealed only under a KEK the secondary bucket holds: a
//!   KEK found already stored is followed into the secondary, once per node,
//!   before the first segment key this node seals under it.

use std::{collections::HashMap, sync::Arc, time::Duration};

use crate::{BootClock, Error, Key32, KeyHome, Kms, L_KEY, LeaseClock, Result, clock::Leased};

type KekSlot = Arc<tokio::sync::Mutex<Option<Kek>>>;

/// A pool KEK as this node holds it, and whether this node has seen the secondary bucket hold it.
struct Kek {
    key: Key32,
    settled: bool,
}

/// What a pool KEK is fetched for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KekUse {
    /// Opening a stored segment key: the KEK as any bucket serves it.
    Open,
    /// Sealing a new segment key: a key the secondary holds is useless there without its KEK, so the KEK must be in
    /// the secondary before the key is written.
    Seal,
}
type SegSlot = Arc<tokio::sync::Mutex<Option<Leased<Key32>>>>;

/// The leading byte of a segment-key payload that records its `expected` head version.
const SEG_PAYLOAD_V2: u8 = 2;
/// AES-256-GCM over a 32-byte key: nonce, key and tag.
const SEALED_KEY_LEN: usize = 12 + 32 + 16;
/// A v2 payload: its version byte, `expected` (big-endian), and the sealed key.
const SEG_PAYLOAD_V2_LEN: usize = 1 + 8 + SEALED_KEY_LEN;

pub struct SegmentKeys {
    home: Arc<KeyHome>,
    kms: Arc<dyn Kms>,
    clock: Arc<dyn LeaseClock>,
    /// Cached pool KEKs, one per pool: zero KMS calls per segment.
    keks: parking_lot::Mutex<HashMap<String, KekSlot>>,
    /// Leased per-segment data keys, keyed by `(pool, db, segment)`, cached for at most `L_KEY`.
    slots: parking_lot::Mutex<HashMap<(String, u128, u128), SegSlot>>,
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

/// The home-relative prefix of every data key of `db`: `db/<db>/seg/`.
fn seg_prefix(db: u128) -> String {
    format!("db/{db:032x}/seg/")
}

/// The home-relative path of `segment`'s data key in `db`: `db/<db>/seg/<segment>`.
fn seg_path(db: u128, segment: u128) -> String {
    format!("{}{segment:032x}", seg_prefix(db))
}

/// The AAD of a payload without a recorded `expected` (written before the field existed).
fn seg_aad_v1(pool: &str, segment: u128) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + 2 + pool.len() + 16);
    out.extend_from_slice(b"logkeeper/keyhome/seg/v1\0");
    out.extend_from_slice(&u16::try_from(pool.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(pool.as_bytes());
    out.extend_from_slice(&segment.to_be_bytes());
    out
}

/// The AAD of a v2 payload: it binds the pool, the database, the segment and `expected`.
fn seg_aad_v2(pool: &str, db: u128, segment: u128, expected: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + 2 + pool.len() + 16 + 16 + 8);
    out.extend_from_slice(b"logkeeper/keyhome/seg/v2\0");
    out.extend_from_slice(&u16::try_from(pool.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(pool.as_bytes());
    out.extend_from_slice(&db.to_be_bytes());
    out.extend_from_slice(&segment.to_be_bytes());
    out.extend_from_slice(&expected.to_be_bytes());
    out
}

/// Opens a stored segment-key payload: the key, and the `expected` head version it records (`None` for a payload
/// written before the field existed, which binds only `(pool, segment)`).
fn open_payload(kek: &Key32, pool: &str, db: u128, segment: u128, payload: &[u8]) -> Result<(Key32, Option<u64>)> {
    let (bytes, expected) = if payload.len() == SEG_PAYLOAD_V2_LEN && payload[0] == SEG_PAYLOAD_V2 {
        let expected = u64::from_be_bytes(payload[1..9].try_into().expect("eight bytes"));
        (crate::open(kek, &seg_aad_v2(pool, db, segment, expected), &payload[9..])?, Some(expected))
    } else {
        (crate::open(kek, &seg_aad_v1(pool, segment), payload)?, None)
    };
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| Error::Corrupt("a segment key is 32 bytes".into()))?;
    Ok((Key32::new(array), expected))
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

    fn seg_slot(&self, pool: &str, db: u128, segment: u128) -> SegSlot {
        Arc::clone(
            self.slots
                .lock()
                .entry((pool.to_owned(), db, segment))
                .or_default(),
        )
    }

    /// The pool's key-encryption key, created create-only if absent and cached
    /// per node so there is no KMS call per segment. For [`KekUse::Seal`] it
    /// is first brought into the secondary bucket, once per node: a KEK an
    /// earlier creator wrote to the primary alone, its follow failing, is
    /// followed before any segment key is sealed under it.
    async fn pool_kek(&self, pool: &str, use_: KekUse) -> Result<Key32> {
        let path = kek_path(pool)?;
        let slot = self.kek_slot(pool);
        let mut held = slot.lock().await;
        if let Some(kek) = held.as_ref() {
            if kek.settled || use_ == KekUse::Open {
                return Ok(kek.key.clone());
            }
        }
        let settle = use_ == KekUse::Seal;
        let context = kek_context(&path);
        let stored = match self.fetch_kek(&path, settle).await? {
            Some(stored) => stored,
            None => {
                let fresh = Key32::random()?;
                let wrapped = self.kms.wrap(&context, &fresh).await?;
                match self.home.write(&path, None, &wrapped).await {
                    Ok(()) => {
                        *held = Some(Kek { key: fresh.clone(), settled: true });
                        return Ok(fresh);
                    }
                    Err(Error::Conflict) => self
                        .fetch_kek(&path, settle)
                        .await?
                        .ok_or_else(|| Error::Busy(format!("pool KEK {path} vanished as it was created")))?,
                    Err(error) => return Err(error),
                }
            }
        };
        // A KEK this node already unwrapped is not unwrapped again: a KEK is create-only, so the stored one is it.
        let kek = match held.take() {
            Some(kek) => kek.key,
            None => self.kms.unwrap(&context, &stored.payload).await?,
        };
        *held = Some(Kek { key: kek.clone(), settled: settle });
        Ok(kek)
    }

    /// The stored KEK at `path`: brought into the secondary first where `settle`, else as any bucket serves it.
    async fn fetch_kek(&self, path: &str, settle: bool) -> Result<Option<crate::home::Stored>> {
        if settle { self.home.settle(path).await } else { self.home.read(path).await }
    }

    /// Writes `key` create-only at `keys/<domain>/db/<db>/seg/<segment>`,
    /// wrapped under the cached KEK of `pool`, recording `expected`: the head
    /// version the creating genesis attempt's CAS expects (KS-ORPHAN-v1).
    /// Refuses [`Error::Conflict`] if already created or [`Error::Punctured`]
    /// if already deleted.
    pub async fn create_segment_key(
        &self,
        pool: &str,
        db: u128,
        segment: u128,
        expected: u64,
        key: &Key32,
    ) -> Result<()> {
        let kek = self.pool_kek(pool, KekUse::Seal).await?;
        let aad = seg_aad_v2(pool, db, segment, expected);
        let sealed = crate::seal(&kek, &aad, key.as_bytes())?;
        let mut payload = Vec::with_capacity(SEG_PAYLOAD_V2_LEN);
        payload.push(SEG_PAYLOAD_V2);
        payload.extend_from_slice(&expected.to_be_bytes());
        payload.extend_from_slice(&sealed);
        let started = self.clock.now();
        self.home.write(&seg_path(db, segment), None, &payload).await?;
        let slot = self.seg_slot(pool, db, segment);
        let mut held = slot.lock().await;
        *held = Some(Leased {
            value: key.clone(),
            until: started + L_KEY,
        });
        Ok(())
    }

    /// Reads `K_S` for `segment` of `db` in `pool`, cached for at most [`L_KEY`].
    pub async fn segment_key(&self, pool: &str, db: u128, segment: u128) -> Result<Key32> {
        Ok(self.leased_segment_key(pool, db, segment).await?.0)
    }

    /// [`Self::segment_key`] with the time left on its lease (at most [`L_KEY`]).
    pub async fn leased_segment_key(
        &self,
        pool: &str,
        db: u128,
        segment: u128,
    ) -> Result<(Key32, Duration)> {
        check_segment_name(pool, "pool")?;
        let slot = self.seg_slot(pool, db, segment);
        let mut held = slot.lock().await;
        if let Some(leased) = held.as_ref() {
            let now = self.clock.now();
            if let Some(key) = leased.live(self.clock.as_ref()) {
                return Ok((key, leased.until.saturating_sub(now)));
            }
        }
        let started = self.clock.now();
        let path = seg_path(db, segment);
        let Some(stored) = self.home.read(&path).await? else {
            return Err(Error::Invalid(format!("segment key {path} does not exist")));
        };
        let kek = self.pool_kek(pool, KekUse::Open).await?;
        let (key, _) = open_payload(&kek, pool, db, segment, &stored.payload)?;
        let until = started + L_KEY;
        *held = Some(Leased {
            value: key.clone(),
            until,
        });
        Ok((key, until.saturating_sub(self.clock.now())))
    }

    /// Overwrites `keys/<domain>/db/<db>/seg/<segment>` with a tombstone in
    /// both buckets and evicts any local cached lease. Idempotent.
    pub async fn delete_segment_key(&self, db: u128, segment: u128) -> Result<()> {
        let matching: Vec<SegSlot> = {
            let mut slots = self.slots.lock();
            let keys: Vec<(String, u128, u128)> = slots
                .keys()
                .filter(|(_, d, s)| *d == db && *s == segment)
                .cloned()
                .collect();
            keys.into_iter().filter_map(|k| slots.remove(&k)).collect()
        };
        for slot in matching {
            *slot.lock().await = None;
        }
        self.home.tombstone(&seg_path(db, segment)).await?;
        Ok(())
    }

    /// The live data keys of `db` in `pool` with the `expected` head version
    /// each records (`None` where its envelope records none), found by
    /// listing `keys/<domain>/db/<db>/seg/` only. Tombstoned keys are left
    /// out; each listed key is authenticated under the cached pool KEK, so a
    /// recorded `expected` is the one its creator bound.
    pub async fn list_segment_keys(&self, pool: &str, db: u128) -> Result<Vec<(u128, Option<u64>)>> {
        check_segment_name(pool, "pool")?;
        let prefix = seg_prefix(db);
        let mut out = Vec::new();
        for relative in self.home.list(&prefix).await? {
            let Some(name) = relative.strip_prefix(&prefix) else { continue };
            // Only `<segment:032x>` objects are segment keys.
            if name.len() != 32 || !name.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
                continue;
            }
            let Ok(segment) = u128::from_str_radix(name, 16) else { continue };
            let stored = match self.home.read(&relative).await {
                Ok(Some(stored)) => stored,
                // Deleted (tombstoned) or gone since the listing: not live.
                Ok(None) | Err(Error::Punctured) => continue,
                Err(error) => return Err(error),
            };
            let kek = self.pool_kek(pool, KekUse::Open).await?;
            let (_, expected) = open_payload(&kek, pool, db, segment, &stored.payload)?;
            out.push((segment, expected));
        }
        Ok(out)
    }
}

#[cfg(feature = "logkeeper")]
mod logkeeper_keys {
    use futures::future::BoxFuture;
    use logkeeper_contract::{
        DbRef, HeadVersion, Key32 as ContractKey32, ListedSegmentKey, SegmentId, SegmentKey,
        SegmentKeyError, SegmentKeys as ContractSegmentKeys,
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
            db: &'a DbRef,
            segment: SegmentId,
            expected: HeadVersion,
            key: &'a ContractKey32,
        ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
            Box::pin(async move {
                let k = Key32::new(*key.as_bytes());
                self.create_segment_key(db.pool.as_str(), db.db.0, segment.0, expected.0, &k)
                    .await
                    .map_err(map_error)
            })
        }

        fn get<'a>(
            &'a self,
            db: &'a DbRef,
            segment: SegmentId,
        ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
            Box::pin(async move {
                let (key, valid_for) = self
                    .leased_segment_key(db.pool.as_str(), db.db.0, segment.0)
                    .await
                    .map_err(map_error)?;
                Ok(SegmentKey {
                    key: ContractKey32::new(*key.as_bytes()),
                    valid_for,
                })
            })
        }

        fn delete<'a>(
            &'a self,
            db: &'a DbRef,
            segment: SegmentId,
        ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
            Box::pin(async move {
                self.delete_segment_key(db.db.0, segment.0)
                    .await
                    .map_err(map_error)
            })
        }

        fn list<'a>(
            &'a self,
            db: &'a DbRef,
        ) -> BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>> {
            Box::pin(async move {
                let listed = self
                    .list_segment_keys(db.pool.as_str(), db.db.0)
                    .await
                    .map_err(map_error)?;
                Ok(listed
                    .into_iter()
                    .map(|(segment, expected)| ListedSegmentKey {
                        segment: SegmentId(segment),
                        expected: expected.map(HeadVersion),
                    })
                    .collect())
            })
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
            writer.create_segment_key("p1", 7, seg, 3, &k).await.unwrap();
            keys.push((seg, k));
        }
        assert_eq!(kms.wraps.load(Ordering::SeqCst), 1, "one wrap for the pool KEK");
        assert_eq!(kms.unwraps.load(Ordering::SeqCst), 0);
        // Create-only: re-creating an existing segment refuses Conflict.
        assert_eq!(
            writer
                .create_segment_key("p1", 7, 1, 3, &Key32::random().unwrap())
                .await,
            Err(Error::Conflict)
        );
        // Check exact path format keys/<domain>/db/<db>/seg/<segment>.
        assert!(a.paths().contains(&format!("keys/dom/db/{:032x}/seg/{:032x}", 7u128, 1u128)));
        assert!(b.paths().contains(&format!("keys/dom/db/{:032x}/seg/{:032x}", 7u128, 1u128)));

        // Reader reads all 10 segments: only ONE KMS unwrap for the pool KEK!
        for (seg, expected) in &keys {
            assert_eq!(reader.segment_key("p1", 7, *seg).await.unwrap(), *expected);
        }
        assert_eq!(
            kms.unwraps.load(Ordering::SeqCst),
            1,
            "one KMS unwrap per node per pool, zero per segment"
        );

        // Delete segment 1: writer sees Punctured immediately; reader sees it once L_KEY lapses.
        writer.delete_segment_key(7, 1).await.unwrap();
        writer.delete_segment_key(7, 1).await.unwrap();
        assert_eq!(writer.segment_key("p1", 7, 1).await, Err(Error::Punctured));
        assert_eq!(
            writer
                .create_segment_key("p1", 7, 1, 3, &Key32::random().unwrap())
                .await,
            Err(Error::Punctured),
            "a deleted segment key is never re-created"
        );
        *clock.0.lock() = L_KEY - Duration::from_nanos(1);
        let (served, rem) = reader.leased_segment_key("p1", 7, 1).await.unwrap();
        assert_eq!(served, keys[0].1);
        assert_eq!(rem, Duration::from_nanos(1));
        *clock.0.lock() = L_KEY;
        assert_eq!(
            reader.segment_key("p1", 7, 1).await,
            Err(Error::Punctured),
            "after L_KEY, deleted segment key refuses Punctured everywhere"
        );
        // Other segments remain readable.
        assert_eq!(reader.segment_key("p1", 7, 2).await.unwrap(), keys[1].1);
        // Wrong pool cannot unwrap another pool's segment key.
        assert!(reader.segment_key("p2", 7, 2).await.is_err());
        // Another database's path holds nothing of db 7.
        assert!(reader.segment_key("p1", 8, 2).await.is_err());
    }

    /// SCALE-v1 S4: listing one database reads only its prefix, leaves out
    /// tombstoned keys, and reports the `expected` each key's envelope records.
    #[tokio::test]
    async fn listing_reads_one_database_prefix_and_reports_expected_versions() {
        let (a, b) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = Arc::new(KeyHome::open("dom", a.clone(), b.clone()).await.unwrap());
        let keys = SegmentKeys::new(Arc::clone(&home), Arc::new(MemoryKms::new(Key32::new([4; 32]))));
        keys.create_segment_key("p1", 7, 1, 10, &Key32::random().unwrap()).await.unwrap();
        keys.create_segment_key("p1", 7, 2, 11, &Key32::random().unwrap()).await.unwrap();
        keys.create_segment_key("p1", 7, 3, 12, &Key32::random().unwrap()).await.unwrap();
        keys.create_segment_key("p1", 8, 4, 99, &Key32::random().unwrap()).await.unwrap();
        keys.delete_segment_key(7, 2).await.unwrap();
        let mut listed = keys.list_segment_keys("p1", 7).await.unwrap();
        listed.sort();
        assert_eq!(listed, vec![(1, Some(10)), (3, Some(12))]);
        assert_eq!(keys.list_segment_keys("p1", 8).await.unwrap(), vec![(4, Some(99))]);
        assert_eq!(keys.list_segment_keys("p1", 9).await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn a_segment_key_is_sealed_only_under_a_kek_the_secondary_holds() {
        let a = Arc::new(MemoryKeyBucket::new("a"));
        let b = Arc::new(crate::bucket::FlakyBucket::new("b"));
        let home = Arc::new(KeyHome::open("dom", a.clone(), b.clone()).await.unwrap());
        let keys = SegmentKeys::new(Arc::clone(&home), Arc::new(MemoryKms::new(Key32::new([4; 32]))));
        let kek = "keys/dom/kek/p1".to_owned();
        b.set_refuse_puts(true);
        assert!(
            matches!(keys.create_segment_key("p1", 7, 1, 10, &Key32::random().unwrap()).await, Err(Error::Unavailable(_))),
            "the KEK's follow failed, so nothing is sealed under it"
        );
        assert!(a.paths().contains(&kek) && !b.inner.paths().contains(&kek), "the primary alone holds the KEK");
        b.set_refuse_puts(false);
        keys.create_segment_key("p1", 7, 1, 10, &Key32::random().unwrap()).await.unwrap();
        assert!(b.inner.paths().contains(&kek), "the retry followed the KEK it found before sealing under it");
        assert!(b.inner.paths().contains(&format!("keys/dom/{}", seg_path(7, 1))));
        let puts = b.puts();
        keys.create_segment_key("p1", 7, 2, 11, &Key32::random().unwrap()).await.unwrap();
        assert_eq!(b.puts(), puts + 1, "a settled KEK is not followed again: the one write is the segment key's");
    }
}
