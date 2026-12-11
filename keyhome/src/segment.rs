//! Per-segment data keys (`IDEAL.md` §0.1), stored create-only at
//! `keys/<domain>/db/<db>/seg/<segment>` (SCALE-v1 S4) wrapped under the pool's
//! key-encryption key (`keys/<domain>/kek/<pool>`).
//!
//! - The pool's KEK is created create-only via KMS and cached per node so
//!   creating or reading a segment key makes **zero KMS calls per segment**.
//! - Each segment key `K_S` is written create-only under
//!   `db/<db:032x>/seg/<segment:032x>`, sealed under the pool KEK with
//!   AES-256-GCM. Its v3 envelope records `expected`, the head version the
//!   creating genesis attempt's CAS expects (KS-ORPHAN-v1), and the pool whose
//!   KEK wraps it (R88); the AAD binds `(pool, db, segment, expected)`. The
//!   path names the database, not the pool: after a live move to another pool
//!   of the domain one prefix holds keys wrapped under both pools' KEKs.
//!   Envelopes before v3 (no recorded pool) are refused `Unsupported`, the hard
//!   cutover that comes with `LOG_FORMAT` 22.
//! - Readers fetch `K_S` and cache it for at most [`L_KEY`] on the monotonic
//!   lease clock.
//! - Deleting `K_S` evicts the local cache slot and tombstones its object in
//!   both buckets, so subsequent reads refuse [`Error::Punctured`] once any live
//!   lease lapses (at most [`L_KEY`]).
//! - [`SegmentKeys::list_segment_keys`] lists one database's prefix only, so
//!   orphan collection costs what that database holds, never the cell. It
//!   takes no pool: each listed key is authenticated under the KEK of the pool
//!   its envelope names.
//! - A segment key is sealed only under a KEK the secondary bucket holds: a
//!   KEK found already stored is followed into the secondary, once per node,
//!   before the first segment key this node seals under it.

use std::{collections::HashMap, sync::Arc, time::Duration};

use crate::{BootClock, Error, Key32, KeyHome, Kms, L_KEY, LeaseClock, Result, leases::Leases};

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
/// The leading byte of a v3 segment-key payload: it records `expected` and its wrapping pool (R88).
const SEG_PAYLOAD_TAG: u8 = 3;
/// AES-256-GCM over a 32-byte key: nonce, key and tag.
const SEALED_KEY_LEN: usize = 12 + 32 + 16;
/// The longest pool name an envelope records (one length byte).
const MAX_POOL_LEN: usize = u8::MAX as usize;

pub struct SegmentKeys {
    home: Arc<KeyHome>,
    kms: Arc<dyn Kms>,
    /// Cached pool KEKs, one per pool: zero KMS calls per segment.
    keks: parking_lot::Mutex<HashMap<String, KekSlot>>,
    /// The bucket object is keyed by database and segment. The cached key also records its authenticated pool.
    leases: Leases<(u128, u128), (String, Key32)>,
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

/// The AAD of a v3 payload: it binds the pool, the database, the segment and `expected`.
fn seg_aad(pool: &str, db: u128, segment: u128, expected: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(25 + 2 + pool.len() + 16 + 16 + 8);
    out.extend_from_slice(b"logkeeper/keyhome/seg/v3\0");
    out.extend_from_slice(&u16::try_from(pool.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(pool.as_bytes());
    out.extend_from_slice(&db.to_be_bytes());
    out.extend_from_slice(&segment.to_be_bytes());
    out.extend_from_slice(&expected.to_be_bytes());
    out
}

/// A v3 payload: its version byte, `expected` (big-endian), the wrapping pool
/// (one length byte, then its name), and the sealed key.
fn seg_payload(pool: &str, expected: u64, sealed: &[u8]) -> Result<Vec<u8>> {
    let len = u8::try_from(pool.len())
        .map_err(|_| Error::Invalid(format!("pool {pool:?} is longer than {MAX_POOL_LEN} bytes")))?;
    let mut payload = Vec::with_capacity(1 + 8 + 1 + pool.len() + sealed.len());
    payload.push(SEG_PAYLOAD_TAG);
    payload.extend_from_slice(&expected.to_be_bytes());
    payload.push(len);
    payload.extend_from_slice(pool.as_bytes());
    payload.extend_from_slice(sealed);
    Ok(payload)
}

/// A v3 envelope before it is opened: the pool whose KEK wraps it, the
/// `expected` head version it records, and the sealed key. Neither field is
/// trusted until [`open_payload`] authenticates them under that pool's KEK.
struct Envelope<'a> {
    pool: &'a str,
    expected: u64,
    sealed: &'a [u8],
}

/// Parses a v3 envelope. An earlier envelope is refused `Unsupported`.
fn envelope(payload: &[u8]) -> Result<Envelope<'_>> {
    match payload.first() {
        Some(&SEG_PAYLOAD_TAG) => {}
        Some(&tag) if tag < SEG_PAYLOAD_TAG => {
            return Err(Error::Unsupported(format!(
                "segment key envelope v{tag} records no pool; v{SEG_PAYLOAD_TAG} is required"
            )));
        }
        _ => return Err(Error::Corrupt("invalid segment key envelope".into())),
    }
    let corrupt = || Error::Corrupt("invalid segment key envelope".into());
    let expected = u64::from_be_bytes(payload.get(1..9).ok_or_else(corrupt)?.try_into().expect("eight bytes"));
    let len = usize::from(*payload.get(9).ok_or_else(corrupt)?);
    let pool = payload.get(10..10 + len).ok_or_else(corrupt)?;
    let pool = std::str::from_utf8(pool).map_err(|_| corrupt())?;
    check_segment_name(pool, "pool").map_err(|_| corrupt())?;
    let sealed = &payload[10 + len..];
    if sealed.len() != SEALED_KEY_LEN {
        return Err(corrupt());
    }
    Ok(Envelope { pool, expected, sealed })
}

/// Opens a database-bound key under `kek`, the KEK of the envelope's pool.
fn open_payload(kek: &Key32, db: u128, segment: u128, envelope: &Envelope<'_>) -> Result<Key32> {
    let aad = seg_aad(envelope.pool, db, segment, envelope.expected);
    let bytes = crate::open(kek, &aad, envelope.sealed)?;
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| Error::Corrupt("a segment key is 32 bytes".into()))?;
    Ok(Key32::new(array))
}

impl SegmentKeys {
    pub fn new(home: Arc<KeyHome>, kms: Arc<dyn Kms>) -> Self {
        Self::with_clock(home, kms, Arc::new(BootClock))
    }

    pub fn with_clock(home: Arc<KeyHome>, kms: Arc<dyn Kms>, clock: Arc<dyn LeaseClock>) -> Self {
        Self {
            home,
            kms,
            keks: parking_lot::Mutex::default(),
            leases: Leases::new(clock),
        }
    }

    fn kek_slot(&self, pool: &str) -> KekSlot {
        Arc::clone(self.keks.lock().entry(pool.to_owned()).or_default())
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
                        *held = Some(Kek {
                            key: fresh.clone(),
                            settled: true,
                        });
                        return Ok(fresh);
                    }
                    Err(Error::Conflict) => {
                        self.fetch_kek(&path, settle).await?.ok_or_else(|| {
                            Error::Busy(format!("pool KEK {path} vanished as it was created"))
                        })?
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        // A KEK this node already unwrapped is not unwrapped again: a KEK is create-only, so the stored one is it.
        let kek = match held.take() {
            Some(kek) => kek.key,
            None => self.kms.unwrap(&context, &stored.payload).await?,
        };
        *held = Some(Kek {
            key: kek.clone(),
            settled: settle,
        });
        Ok(kek)
    }

    /// The stored KEK at `path`: brought into the secondary first where `settle`, else as any bucket serves it.
    async fn fetch_kek(&self, path: &str, settle: bool) -> Result<Option<crate::StoredKey<'_>>> {
        if settle {
            self.home.settle(path).await
        } else {
            self.home.read(path).await
        }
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
        let aad = seg_aad(pool, db, segment, expected);
        let sealed = crate::seal(&kek, &aad, key.as_bytes())?;
        let payload = seg_payload(pool, expected, &sealed)?;
        let slot = self.leases.slot((db, segment));
        let _guard = slot.lock().await;
        let started = self.leases.now();
        self.home
            .write(&seg_path(db, segment), None, &payload)
            .await?;
        let _ = slot.store((pool.to_owned(), key.clone()), started + L_KEY);
        Ok(())
    }

    /// Reads `K_S` for `segment` of `db` wrapped under `pool`'s KEK, cached
    /// for at most [`L_KEY`]. `pool` is the pool of the segment's genesis
    /// (`genesis.db.pool`), never the caller's own: after a live move a node of
    /// pool `q` reads its predecessor's keys under KEK `p` (R88). A key whose
    /// envelope names another pool is refused `Corrupt`.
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
        let slot = self.leases.slot((db, segment));
        let _guard = slot.lock().await;
        if let Some(((cached_pool, key), remaining)) = slot.live()
            && cached_pool == pool
        {
            return Ok((key, remaining));
        }
        let started = self.leases.now();
        let path = seg_path(db, segment);
        let Some(stored) = self.home.read(&path).await? else {
            return Err(Error::NotFound(path));
        };
        let parsed = envelope(&stored.payload)?;
        if parsed.pool != pool {
            return Err(Error::Corrupt(format!(
                "segment key {path} is wrapped under pool {:?}, not {pool:?}",
                parsed.pool
            )));
        }
        let kek = self.pool_kek(pool, KekUse::Open).await?;
        let key = open_payload(&kek, db, segment, &parsed)?;
        let remaining = slot
            .store((pool.to_owned(), key.clone()), started + L_KEY)
            .ok_or_else(|| Error::Busy("segment key lease elapsed during read".into()))?;
        Ok((key, remaining))
    }

    /// Overwrites `keys/<domain>/db/<db>/seg/<segment>` with a tombstone in
    /// both buckets and evicts any local cached lease. Idempotent.
    pub async fn delete_segment_key(&self, db: u128, segment: u128) -> Result<()> {
        let slot = self.leases.slot((db, segment));
        let _guard = slot.lock().await;
        slot.clear();
        self.home.tombstone(&seg_path(db, segment)).await?;
        Ok(())
    }

    /// The live data keys of `db` as `(segment, pool, expected)`: the pool
    /// whose KEK wraps each and the head version its envelope records, found
    /// by listing `keys/<domain>/db/<db>/seg/` only. Tombstoned keys are left
    /// out. It takes no pool (R88): after a live move the prefix holds keys
    /// wrapped under several pools of the domain, and each listed key is
    /// authenticated under the cached KEK of the pool its envelope names, so a
    /// recorded pool and `expected` are the ones its creator bound.
    pub async fn list_segment_keys(&self, db: u128) -> Result<Vec<(u128, String, u64)>> {
        let prefix = seg_prefix(db);
        let mut out = Vec::new();
        for relative in self.home.list(&prefix).await? {
            let Some(name) = relative.strip_prefix(&prefix) else {
                continue;
            };
            // Only `<segment:032x>` objects are segment keys.
            if name.len() != 32
                || !name
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            {
                continue;
            }
            let Ok(segment) = u128::from_str_radix(name, 16) else {
                continue;
            };
            let stored = match self.home.read(&relative).await {
                Ok(Some(stored)) => stored,
                // Deleted (tombstoned) or gone since the listing: not live.
                Ok(None) | Err(Error::Punctured) => continue,
                Err(error) => return Err(error),
            };
            let parsed = envelope(&stored.payload)?;
            let kek = self.pool_kek(parsed.pool, KekUse::Open).await?;
            open_payload(&kek, db, segment, &parsed)?;
            out.push((segment, parsed.pool.to_owned(), parsed.expected));
        }
        Ok(out)
    }
}

mod logkeeper_keys {
    use futures::future::BoxFuture;
    use logkeeper_contract::{
        DbId, DbRef, HeadVersion, Key32, ListedSegmentKey, PoolId, SegmentId, SegmentKey,
        SegmentKeyError, SegmentKeys as ContractSegmentKeys,
    };

    use super::SegmentKeys;
    use crate::Error;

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
            Error::NotFound(_) => SegmentKeyError::NotFound,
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
            key: &'a Key32,
        ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
            Box::pin(async move {
                self.create_segment_key(db.pool.as_str(), db.db.0, segment.0, expected.0, key)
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
                Ok(SegmentKey { key, valid_for })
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
            db: DbId,
        ) -> BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>> {
            Box::pin(async move {
                let listed = self.list_segment_keys(db.0).await.map_err(map_error)?;
                listed
                    .into_iter()
                    .map(|(segment, pool, expected)| {
                        // The envelope's pool was authenticated and checked as one path segment.
                        let pool = PoolId::new(pool.as_str()).ok_or_else(|| {
                            SegmentKeyError::Corrupt(format!("segment key pool {pool:?} is not a pool name"))
                        })?;
                        Ok(ListedSegmentKey {
                            segment: SegmentId(segment),
                            pool,
                            expected: HeadVersion(expected),
                        })
                    })
                    .collect()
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
            writer
                .create_segment_key("p1", 7, seg, 3, &k)
                .await
                .unwrap();
            keys.push((seg, k));
        }
        assert_eq!(
            kms.wraps.load(Ordering::SeqCst),
            1,
            "one wrap for the pool KEK"
        );
        assert_eq!(kms.unwraps.load(Ordering::SeqCst), 0);
        // Create-only: re-creating an existing segment refuses Conflict.
        assert_eq!(
            writer
                .create_segment_key("p1", 7, 1, 3, &Key32::random().unwrap())
                .await,
            Err(Error::Conflict)
        );
        // Check exact path format keys/<domain>/db/<db>/seg/<segment>.
        assert!(
            a.paths()
                .contains(&format!("keys/dom/db/{:032x}/seg/{:032x}", 7u128, 1u128))
        );
        assert!(
            b.paths()
                .contains(&format!("keys/dom/db/{:032x}/seg/{:032x}", 7u128, 1u128))
        );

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
        let keys = SegmentKeys::new(
            Arc::clone(&home),
            Arc::new(MemoryKms::new(Key32::new([4; 32]))),
        );
        keys.create_segment_key("p1", 7, 1, 10, &Key32::random().unwrap())
            .await
            .unwrap();
        keys.create_segment_key("p1", 7, 2, 11, &Key32::random().unwrap())
            .await
            .unwrap();
        keys.create_segment_key("p1", 7, 3, 12, &Key32::random().unwrap())
            .await
            .unwrap();
        keys.create_segment_key("p1", 8, 4, 99, &Key32::random().unwrap())
            .await
            .unwrap();
        keys.delete_segment_key(7, 2).await.unwrap();
        let mut listed = keys.list_segment_keys(7).await.unwrap();
        listed.sort();
        assert_eq!(
            listed,
            vec![(1, "p1".to_owned(), 10), (3, "p1".to_owned(), 12)]
        );
        assert_eq!(
            keys.list_segment_keys(8).await.unwrap(),
            vec![(4, "p1".to_owned(), 99)]
        );
        assert_eq!(keys.list_segment_keys(9).await.unwrap(), Vec::new());
    }

    /// R88 test 12 (key home): after a live move from `p1` to `p2`, one
    /// database prefix holds keys wrapped under both pools' KEKs. The listing
    /// takes no pool, authenticates each key under the KEK its envelope names,
    /// and reports that pool; a reader opens each key under its genesis pool
    /// only. A forged envelope pool fails authentication.
    #[tokio::test]
    async fn a_listing_after_a_move_authenticates_keys_of_both_pools() {
        let (a, b) = (
            Arc::new(MemoryKeyBucket::new("a")),
            Arc::new(MemoryKeyBucket::new("b")),
        );
        let home = Arc::new(KeyHome::open("dom", a.clone(), b.clone()).await.unwrap());
        let kms = Arc::new(MemoryKms::new(Key32::new([5; 32])));
        let p1 = SegmentKeys::new(Arc::clone(&home), kms.clone());
        let p2 = SegmentKeys::new(Arc::clone(&home), kms.clone());
        let (k1, k2) = (Key32::random().unwrap(), Key32::random().unwrap());
        p1.create_segment_key("p1", 7, 1, 4, &k1).await.unwrap();
        // The live move's successor segment, created by a node of `p2` at `v+1`.
        p2.create_segment_key("p2", 7, 2, 5, &k2).await.unwrap();

        // Any node of the domain lists both, under the pools that wrap them.
        for node in [&p1, &p2] {
            let mut listed = node.list_segment_keys(7).await.unwrap();
            listed.sort();
            assert_eq!(listed, vec![(1, "p1".to_owned(), 4), (2, "p2".to_owned(), 5)]);
        }
        // A node of `p2` reads its predecessor's key under KEK `p1`, the
        // predecessor genesis's pool, and never under its own.
        assert_eq!(p2.segment_key("p1", 7, 1).await.unwrap(), k1);
        assert!(matches!(p2.segment_key("p2", 7, 1).await, Err(Error::Corrupt(_))));
        assert_eq!(p1.segment_key("p2", 7, 2).await.unwrap(), k2);

        // An envelope rewritten to name another pool does not authenticate:
        // the AAD binds the pool the creator wrapped it under.
        let path = seg_path(7, 1);
        let stored = home.read(&path).await.unwrap().unwrap();
        let parsed = envelope(&stored.payload).unwrap();
        let forged = seg_payload("p2", parsed.expected, parsed.sealed).unwrap();
        let fresh = SegmentKeys::new(Arc::clone(&home), kms.clone());
        let forged_open = fresh.pool_kek("p2", KekUse::Open).await.unwrap();
        assert!(open_payload(&forged_open, 7, 1, &envelope(&forged).unwrap()).is_err());

        // A v2 envelope (no recorded pool) is refused: the hard cutover.
        let mut v2 = vec![2u8];
        v2.extend_from_slice(&4u64.to_be_bytes());
        v2.extend_from_slice(parsed.sealed);
        assert!(matches!(envelope(&v2), Err(Error::Unsupported(_))));
    }

    #[tokio::test]
    async fn a_segment_key_is_sealed_only_under_a_kek_the_secondary_holds() {
        let a = Arc::new(MemoryKeyBucket::new("a"));
        let b = Arc::new(crate::bucket::FlakyBucket::new("b"));
        let home = Arc::new(KeyHome::open("dom", a.clone(), b.clone()).await.unwrap());
        let keys = SegmentKeys::new(
            Arc::clone(&home),
            Arc::new(MemoryKms::new(Key32::new([4; 32]))),
        );
        let kek = "keys/dom/kek/p1".to_owned();
        b.set_refuse_puts(true);
        assert!(
            matches!(
                keys.create_segment_key("p1", 7, 1, 10, &Key32::random().unwrap())
                    .await,
                Err(Error::Unavailable(_))
            ),
            "the KEK's follow failed, so nothing is sealed under it"
        );
        assert!(
            a.paths().contains(&kek) && !b.inner.paths().contains(&kek),
            "the primary alone holds the KEK"
        );
        b.set_refuse_puts(false);
        keys.create_segment_key("p1", 7, 1, 10, &Key32::random().unwrap())
            .await
            .unwrap();
        assert!(
            b.inner.paths().contains(&kek),
            "the retry followed the KEK it found before sealing under it"
        );
        assert!(
            b.inner
                .paths()
                .contains(&format!("keys/dom/{}", seg_path(7, 1)))
        );
        let puts = b.puts();
        keys.create_segment_key("p1", 7, 2, 11, &Key32::random().unwrap())
            .await
            .unwrap();
        assert_eq!(
            b.puts(),
            puts + 1,
            "a settled KEK is not followed again: the one write is the segment key's"
        );
    }
}
