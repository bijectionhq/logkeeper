//! At-rest epoch keys (IDEAL §2.1, SPEC r4 §2.9): keepers seal the records
//! they store under a daily key per `{cell, pool}`, held in the key home.
//! A day's key is forgotten once no keeper holds a record of that day, so
//! every copy of those records (the WAL, disk images, backups) becomes
//! unreadable.
//!
//! - [`EpochKeys`] is the key home as Logkeeper sees it. RTDB's `keyhome`
//!   crate implements it (`KeyHomeEpochKeys`); [`MemoryEpochKeys`] models it
//!   for tests and [`LocalEpochKeys`] is an interim file-backed home for
//!   single-host deployments.
//! - [`EpochCache`] is a keeper process's view: one `epoch_key` call per
//!   `(scope, day)`, shared by concurrent callers, kept at most
//!   `min(lease, valid_for)` from the call, and paced through an [`Admission`]. It derives the keeper's own
//!   sealing key from the epoch key.
//! - [`SealKey`] seals with ChaCha20-Poly1305 under a random 96-bit nonce.
//!
//! The day is `floor(wall µs / 86 400 000 000)` of the keeper's own clock,
//! folded monotonic by the store: never a client's.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use journal_contract::BoxFuture;
use journal_contract::next::log::KeeperId;
use parking_lot::Mutex;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use tokio::time::Instant;
use zeroize::Zeroize;

use super::admission::{Admission, Pacing};

/// Microseconds in a day.
pub const DAY_US: i64 = 86_400_000_000;

/// The epoch of a wall-clock instant, in µs since the Unix epoch.
pub fn day_of(wall_us: i64) -> u32 {
    u32::try_from(wall_us.max(0) / DAY_US).unwrap_or(u32::MAX)
}

/// The default key lease, `L_key` (IDEAL §10): a key is used at most this
/// long after it was fetched.
pub const L_KEY: Duration = Duration::from_secs(30);

/// Whose epoch key: a `{cell, pool}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EpochScope {
    pub cell: String,
    pub pool: String,
}

/// 32 bytes of key material, zeroed when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Key32([u8; 32]);

impl Key32 {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn random() -> Result<Self, EpochKeyError> {
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| EpochKeyError::Unavailable("no system randomness".into()))?;
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Key32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key32(..)")
    }
}

impl Drop for Key32 {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// An epoch key as the key home hands it out: the key, and how long it may
/// still be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpochKey {
    pub key: Key32,
    /// The time left on the key home's own lease of the key, at most
    /// `L_key`: a caller uses the key at most this long after receiving it,
    /// so a forgotten key is usable for at most one `L_key` in all.
    pub valid_for: Duration,
}

/// Why an epoch key could not be had.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EpochKeyError {
    /// The epoch was forgotten: its key is gone for good and is never
    /// created again.
    Punctured,
    /// The key home or KMS could not be reached; the call may have taken
    /// effect.
    Unavailable(String),
    /// Throttled: nothing happened; retry later.
    Busy(String),
    /// Stored key material does not decode or authenticate.
    Corrupt(String),
    /// A scope or day the key home cannot name.
    Invalid(String),
}

impl fmt::Display for EpochKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Punctured => f.write_str("the epoch key was forgotten"),
            Self::Unavailable(m) => write!(f, "epoch key unavailable: {m}"),
            Self::Busy(m) => write!(f, "epoch key home busy: {m}"),
            Self::Corrupt(m) => write!(f, "epoch key corrupt: {m}"),
            Self::Invalid(m) => write!(f, "epoch key request invalid: {m}"),
        }
    }
}

impl std::error::Error for EpochKeyError {}

/// The key home's daily epoch keys, as keepers use them. RTDB's
/// `keyhome::KeyHomeEpochKeys` implements this over its inherent
/// `epoch_key(cell, pool, day)` and `forget_epoch(cell, pool, day)`.
pub trait EpochKeys: Send + Sync {
    /// The key of `(scope, day)`, creating it if no one has: create-only,
    /// so the first creator's key wins. A forgotten epoch refuses
    /// [`EpochKeyError::Punctured`]. An implementation may cache a key for
    /// at most `L_key`; `valid_for` is what is left of that lease (`L_key`
    /// for a key read from the source of truth), and the caller uses the
    /// key no longer than that.
    fn epoch_key<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<EpochKey, EpochKeyError>>;

    /// Deletes the key of `(scope, day)` for every keeper of the scope.
    /// Idempotent; every later `epoch_key` of it refuses `Punctured`.
    fn forget_epoch<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<(), EpochKeyError>>;
}

/// Faults a [`MemoryEpochKeys`] injects into its next `epoch_key` calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EpochFaults {
    /// Refuse this many calls with `Busy`.
    pub busy: u32,
    /// Refuse every call with `Unavailable` while set.
    pub down: bool,
}

#[derive(Default)]
struct MemoryState {
    /// `None` is a tombstone: the epoch was forgotten.
    keys: HashMap<(EpochScope, u32), Option<Key32>>,
    calls: u64,
    faults: EpochFaults,
    valid_for: Duration,
}

/// An in-memory key home: create-only keys, forget to a tombstone, and
/// `Punctured` for ever after. Keys are handed out with a configurable
/// `valid_for` ([`L_KEY`] by default).
pub struct MemoryEpochKeys {
    state: Mutex<MemoryState>,
}

impl Default for MemoryEpochKeys {
    fn default() -> Self {
        Self {
            state: Mutex::new(MemoryState {
                valid_for: L_KEY,
                ..MemoryState::default()
            }),
        }
    }
}

impl MemoryEpochKeys {
    pub fn new() -> Self {
        Self::default()
    }

    /// The `valid_for` of every later `epoch_key` answer.
    pub fn set_valid_for(&self, valid_for: Duration) {
        self.state.lock().valid_for = valid_for;
    }

    /// `epoch_key` calls so far (unwraps, in the key home's terms).
    pub fn calls(&self) -> u64 {
        self.state.lock().calls
    }

    pub fn fault(&self, faults: EpochFaults) {
        self.state.lock().faults = faults;
    }

    /// Whether `(scope, day)` was forgotten.
    pub fn forgotten(&self, scope: &EpochScope, day: u32) -> bool {
        matches!(
            self.state.lock().keys.get(&(scope.clone(), day)),
            Some(None)
        )
    }
}

impl EpochKeys for MemoryEpochKeys {
    fn epoch_key<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<EpochKey, EpochKeyError>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            let mut state = self.state.lock();
            state.calls += 1;
            if state.faults.down {
                return Err(EpochKeyError::Unavailable("key home down".into()));
            }
            if state.faults.busy > 0 {
                state.faults.busy -= 1;
                return Err(EpochKeyError::Busy("throttled".into()));
            }
            let valid_for = state.valid_for;
            let entry = state.keys.entry((scope.clone(), day));
            let key = match entry {
                std::collections::hash_map::Entry::Occupied(held) => {
                    held.get().clone().ok_or(EpochKeyError::Punctured)?
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let key = Key32::random()?;
                    slot.insert(Some(key.clone()));
                    key
                }
            };
            Ok(EpochKey { key, valid_for })
        })
    }

    fn forget_epoch<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<(), EpochKeyError>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            self.state.lock().keys.insert((scope.clone(), day), None);
            Ok(())
        })
    }
}

/// An interim key home in a local directory: `<dir>/<cell>/<pool>/<day>`
/// holds the 32 key bytes, created with `create_new` (the first creator
/// wins); forgetting truncates the file to a zero-length tombstone and
/// syncs it. **Not L6**: the keys sit on the keeper's host, so this only
/// keeps them off the data volume. Production keepers use the key home
/// (RTDB's `keyhome`). It reads the file on every call, so each key is
/// valid for a full [`L_KEY`].
pub struct LocalEpochKeys {
    dir: PathBuf,
}

fn path_segment(name: &str) -> Result<&str, EpochKeyError> {
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if valid {
        Ok(name)
    } else {
        Err(EpochKeyError::Invalid(format!(
            "{name:?} is not one path segment"
        )))
    }
}

impl LocalEpochKeys {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, scope: &EpochScope, day: u32) -> Result<PathBuf, EpochKeyError> {
        Ok(self
            .dir
            .join(path_segment(&scope.cell)?)
            .join(path_segment(&scope.pool)?)
            .join(day.to_string()))
    }

    fn read(path: &Path) -> Result<Option<Key32>, EpochKeyError> {
        let bytes = std::fs::read(path).map_err(unavailable)?;
        match bytes.len() {
            0 => Err(EpochKeyError::Punctured),
            32 => Ok(Some(Key32::new(bytes.try_into().expect("32 bytes")))),
            _ => Err(EpochKeyError::Corrupt(path.display().to_string())),
        }
    }

    fn key_now(&self, scope: &EpochScope, day: u32) -> Result<Key32, EpochKeyError> {
        let path = self.path(scope, day)?;
        if path.exists() {
            return Self::read(&path)?.ok_or(EpochKeyError::Punctured);
        }
        let parent = path.parent().expect("a key path has a parent");
        std::fs::create_dir_all(parent).map_err(unavailable)?;
        let key = Key32::random()?;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(key.as_bytes()).map_err(unavailable)?;
                file.sync_all().map_err(unavailable)?;
                crate::stream::durability::sync_directory(parent).map_err(unavailable)?;
                Ok(key)
            }
            // Another creator won: read its key.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Self::read(&path)?.ok_or(EpochKeyError::Punctured)
            }
            Err(error) => Err(unavailable(error)),
        }
    }

    fn forget_now(&self, scope: &EpochScope, day: u32) -> Result<(), EpochKeyError> {
        let path = self.path(scope, day)?;
        let parent = path.parent().expect("a key path has a parent");
        std::fs::create_dir_all(parent).map_err(unavailable)?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(unavailable)?;
        file.sync_all().map_err(unavailable)?;
        crate::stream::durability::sync_directory(parent).map_err(unavailable)
    }
}

fn unavailable(error: io::Error) -> EpochKeyError {
    EpochKeyError::Unavailable(error.to_string())
}

impl EpochKeys for LocalEpochKeys {
    fn epoch_key<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<EpochKey, EpochKeyError>> {
        Box::pin(async move {
            Ok(EpochKey {
                key: self.key_now(scope, day)?,
                valid_for: L_KEY,
            })
        })
    }

    fn forget_epoch<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<(), EpochKeyError>> {
        Box::pin(async move { self.forget_now(scope, day) })
    }
}

/// One keeper's sealing key for `(scope, day)`: HKDF-SHA256 of the epoch
/// key, bound to the keeper, the scope and the day, so each keeper draws
/// its random nonces under a key of its own.
pub struct SealKey {
    day: u32,
    aead: LessSafeKey,
}

impl fmt::Debug for SealKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SealKey(day {})", self.day)
    }
}

/// The HKDF salt of a keeper's WAL sealing key.
const SEAL_SALT: &[u8] = b"logkeeper/wal/seal/v1";

impl SealKey {
    pub fn derive(epoch: &Key32, keeper: KeeperId, scope: &EpochScope, day: u32) -> Self {
        let keeper = keeper.0.to_be_bytes();
        let day_bytes = day.to_be_bytes();
        let cell_len = [u8::try_from(scope.cell.len()).unwrap_or(u8::MAX)];
        let info: [&[u8]; 5] = [
            &keeper,
            &cell_len,
            scope.cell.as_bytes(),
            scope.pool.as_bytes(),
            &day_bytes,
        ];
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, SEAL_SALT).extract(epoch.as_bytes());
        let okm = prk
            .expand(&info, &CHACHA20_POLY1305)
            .expect("HKDF output fits the AEAD key");
        Self {
            day,
            aead: LessSafeKey::new(UnboundKey::from(okm)),
        }
    }

    pub fn day(&self) -> u32 {
        self.day
    }

    /// Seals `plaintext` under a fresh random nonce, binding `aad`.
    pub fn seal(&self, aad: &[u8], plaintext: &[u8]) -> io::Result<([u8; NONCE_LEN], Vec<u8>)> {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| io::Error::other("no system randomness"))?;
        let mut out = plaintext.to_vec();
        self.aead
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut out,
            )
            .map_err(|_| io::Error::other("seal failed"))?;
        Ok((nonce, out))
    }

    /// Opens what [`SealKey::seal`] sealed; `None` if anything was altered.
    pub fn open(&self, nonce: [u8; NONCE_LEN], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let mut buffer = sealed.to_vec();
        let plain = self
            .aead
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad), &mut buffer)
            .ok()?;
        let len = plain.len();
        buffer.truncate(len);
        Some(buffer)
    }
}

enum Cached {
    /// Usable until `until`: `min(lease, valid_for)` after the call that
    /// fetched it was sent (at or before the key was received).
    Key { key: Arc<SealKey>, until: Instant },
    /// Forgotten: permanent, never asked again.
    Punctured,
}

type Slot = Arc<tokio::sync::Mutex<Option<Cached>>>;

/// How many times a `Busy` key home is retried (paced) before the caller
/// sees `Busy`.
const BUSY_RETRIES: u32 = 4;

/// A keeper process's epoch keys: one `epoch_key` call per `(scope, day)`
/// at a time, its result shared by concurrent callers and kept at most
/// `min(lease, valid_for)` from the call, every call paced by an
/// [`Admission`].
pub struct EpochCache {
    keys: Arc<dyn EpochKeys>,
    keeper: KeeperId,
    lease: Duration,
    admission: Admission,
    slots: Mutex<HashMap<(EpochScope, u32), Slot>>,
}

impl EpochCache {
    /// A cache over `keys` for `keeper`, leasing keys for [`L_KEY`] and
    /// admitting four unwraps at a time, 50 per second.
    pub fn new(keys: Arc<dyn EpochKeys>, keeper: KeeperId) -> Self {
        Self::with(keys, keeper, L_KEY, Pacing::per_second(50.0, 8, 4))
    }

    pub fn with(
        keys: Arc<dyn EpochKeys>,
        keeper: KeeperId,
        lease: Duration,
        pacing: Pacing,
    ) -> Self {
        Self {
            keys,
            keeper,
            lease,
            admission: Admission::new(pacing),
            slots: Mutex::default(),
        }
    }

    pub fn keeper(&self) -> KeeperId {
        self.keeper
    }

    pub fn lease(&self) -> Duration {
        self.lease
    }

    fn slot(&self, scope: &EpochScope, day: u32) -> Slot {
        Arc::clone(
            self.slots
                .lock()
                .entry((scope.clone(), day))
                .or_default(),
        )
    }

    /// The sealing key of `(scope, day)`: from the cache until it expires,
    /// else by one paced `epoch_key` call that concurrent callers share.
    pub async fn key(&self, scope: &EpochScope, day: u32) -> Result<Arc<SealKey>, EpochKeyError> {
        let slot = self.slot(scope, day);
        let mut held = slot.lock().await;
        match &*held {
            Some(Cached::Punctured) => return Err(EpochKeyError::Punctured),
            Some(Cached::Key { key, until }) if Instant::now() < *until => {
                return Ok(Arc::clone(key));
            }
            _ => {}
        }
        let mut busy = 0;
        let epoch = loop {
            let fetched = Instant::now();
            let result = {
                let _admitted = self.admission.admit().await;
                self.keys.epoch_key(scope, day).await
            };
            match result {
                Ok(epoch) => break (fetched + self.lease.min(epoch.valid_for), epoch),
                Err(EpochKeyError::Busy(_)) if busy < BUSY_RETRIES => {
                    busy += 1;
                    tokio::time::sleep(Duration::from_millis(20 << busy)).await;
                }
                Err(EpochKeyError::Punctured) => {
                    *held = Some(Cached::Punctured);
                    return Err(EpochKeyError::Punctured);
                }
                Err(error) => {
                    *held = None;
                    return Err(error);
                }
            }
        };
        let key = Arc::new(SealKey::derive(&epoch.1.key, self.keeper, scope, day));
        *held = Some(Cached::Key {
            key: Arc::clone(&key),
            until: epoch.0,
        });
        Ok(key)
    }

    /// A cached key of `(scope, day)` even past its expiry, for sealing only:
    /// a keeper keeps sealing under the previous epoch's key through a key
    /// home outage at the rollover (SPEC r4 §2.9).
    pub fn sealing_fallback(&self, scope: &EpochScope, day: u32) -> Option<Arc<SealKey>> {
        let slot = self.slots.lock().get(&(scope.clone(), day)).cloned()?;
        let held = slot.try_lock().ok()?;
        match &*held {
            Some(Cached::Key { key, .. }) => Some(Arc::clone(key)),
            _ => None,
        }
    }

    /// Forgets `(scope, day)` in the key home and here.
    pub async fn forget(&self, scope: &EpochScope, day: u32) -> Result<(), EpochKeyError> {
        let slot = self.slot(scope, day);
        let mut held = slot.lock().await;
        let _admitted = self.admission.admit().await;
        self.keys.forget_epoch(scope, day).await?;
        *held = Some(Cached::Punctured);
        Ok(())
    }

    /// Cached keys at or past their expiry: [`EpochCache::key`] re-asks the
    /// key home for them, and a `Punctured` answer means the records of
    /// that epoch must leave memory too.
    pub fn stale(&self) -> BTreeSet<(EpochScope, u32)> {
        self.slots
            .lock()
            .iter()
            .filter(|(_, slot)| {
                slot.try_lock().is_ok_and(|held| {
                    matches!(&*held, Some(Cached::Key { until, .. }) if Instant::now() >= *until)
                })
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> EpochScope {
        EpochScope {
            cell: "c".into(),
            pool: "p".into(),
        }
    }

    #[tokio::test]
    async fn an_epoch_key_round_trips_and_is_create_only() {
        let keys = MemoryEpochKeys::new();
        let first = keys.epoch_key(&scope(), 7).await.unwrap();
        assert_eq!(keys.epoch_key(&scope(), 7).await.unwrap(), first);
        assert_ne!(keys.epoch_key(&scope(), 8).await.unwrap().key, first.key);
        assert_eq!(first.valid_for, L_KEY);
        let first = first.key;
        let seal = SealKey::derive(&first, KeeperId(1), &scope(), 7);
        let (nonce, sealed) = seal.seal(b"aad", b"payload").unwrap();
        assert_ne!(&sealed[..7], b"payload");
        let again = SealKey::derive(&keys.epoch_key(&scope(), 7).await.unwrap().key, KeeperId(1), &scope(), 7);
        assert_eq!(again.open(nonce, b"aad", &sealed).unwrap(), b"payload");
        assert!(again.open(nonce, b"aaD", &sealed).is_none(), "tampered AAD");
        let other = SealKey::derive(&first, KeeperId(2), &scope(), 7);
        assert!(other.open(nonce, b"aad", &sealed).is_none(), "another keeper's key");

        keys.forget_epoch(&scope(), 7).await.unwrap();
        keys.forget_epoch(&scope(), 7).await.unwrap();
        assert_eq!(keys.epoch_key(&scope(), 7).await, Err(EpochKeyError::Punctured));
        assert!(keys.forgotten(&scope(), 7));
    }

    #[tokio::test]
    async fn local_epoch_keys_are_create_only_and_forget_to_a_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let keys = LocalEpochKeys::new(dir.path());
        let key = keys.epoch_key(&scope(), 3).await.unwrap();
        assert_eq!(key.valid_for, L_KEY);
        assert_eq!(LocalEpochKeys::new(dir.path()).epoch_key(&scope(), 3).await.unwrap(), key);
        keys.forget_epoch(&scope(), 3).await.unwrap();
        keys.forget_epoch(&scope(), 3).await.unwrap();
        assert_eq!(keys.epoch_key(&scope(), 3).await, Err(EpochKeyError::Punctured));
        let bad = EpochScope {
            cell: "..".into(),
            pool: "p".into(),
        };
        assert!(matches!(keys.epoch_key(&bad, 3).await, Err(EpochKeyError::Invalid(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn the_cache_shares_one_call_within_its_lease_and_retries_busy() {
        let home = Arc::new(MemoryEpochKeys::new());
        let cache = Arc::new(EpochCache::with(
            home.clone(),
            KeeperId(1),
            Duration::from_secs(30),
            Pacing::concurrent(2),
        ));
        let calls = (0..16).map(|_| {
            let cache = Arc::clone(&cache);
            tokio::spawn(async move { cache.key(&scope(), 9).await.map(|k| k.day()) })
        });
        for call in futures::future::join_all(calls).await {
            assert_eq!(call.unwrap(), Ok(9));
        }
        assert_eq!(home.calls(), 1, "one unwrap per (scope, day)");
        tokio::time::advance(Duration::from_secs(31)).await;
        assert_eq!(cache.stale().len(), 1);
        home.fault(EpochFaults { busy: 2, down: false });
        cache.key(&scope(), 9).await.unwrap();
        assert_eq!(home.calls(), 4, "a lapsed lease asks again; Busy is retried");
        assert!(cache.stale().is_empty());
        cache.forget(&scope(), 9).await.unwrap();
        assert_eq!(cache.key(&scope(), 9).await.unwrap_err(), EpochKeyError::Punctured);
        assert_eq!(home.calls(), 4, "a punctured epoch is never asked again");
    }

    #[tokio::test(start_paused = true)]
    async fn a_cache_entry_expires_at_valid_for_below_the_lease() {
        let home = Arc::new(MemoryEpochKeys::new());
        home.set_valid_for(Duration::from_secs(10));
        let cache = EpochCache::with(home.clone(), KeeperId(1), L_KEY, Pacing::concurrent(2));
        cache.key(&scope(), 9).await.unwrap();
        tokio::time::advance(Duration::from_secs(9)).await;
        assert!(cache.stale().is_empty());
        cache.key(&scope(), 9).await.unwrap();
        assert_eq!(home.calls(), 1, "still within valid_for");
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(cache.stale().len(), 1, "expired at valid_for, not at L_key");
        cache.key(&scope(), 9).await.unwrap();
        assert_eq!(home.calls(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_forgotten_key_is_refused_by_the_cache_within_valid_for() {
        let home = Arc::new(MemoryEpochKeys::new());
        home.set_valid_for(Duration::from_secs(10));
        let cache = EpochCache::with(home.clone(), KeeperId(1), L_KEY, Pacing::concurrent(2));
        cache.key(&scope(), 9).await.unwrap();
        // Forgotten through another keeper, straight in the key home.
        home.forget_epoch(&scope(), 9).await.unwrap();
        tokio::time::advance(Duration::from_secs(9)).await;
        cache.key(&scope(), 9).await.unwrap();
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(cache.key(&scope(), 9).await.unwrap_err(), EpochKeyError::Punctured);
    }

    /// A key home that caches each key for `L_key` from its read of the
    /// source and hands it out with the rest of that lease as `valid_for`.
    struct LeasingHome {
        source: MemoryEpochKeys,
        cached: Mutex<HashMap<(EpochScope, u32), (Key32, Instant)>>,
    }

    impl EpochKeys for LeasingHome {
        fn epoch_key<'a>(
            &'a self,
            scope: &'a EpochScope,
            day: u32,
        ) -> BoxFuture<'a, Result<EpochKey, EpochKeyError>> {
            Box::pin(async move {
                let id = (scope.clone(), day);
                if let Some((key, read)) = self.cached.lock().get(&id)
                    && read.elapsed() < L_KEY
                {
                    return Ok(EpochKey {
                        key: key.clone(),
                        valid_for: L_KEY - read.elapsed(),
                    });
                }
                let read = Instant::now();
                let fresh = self.source.epoch_key(scope, day).await?;
                self.cached.lock().insert(id, (fresh.key.clone(), read));
                Ok(fresh)
            })
        }

        fn forget_epoch<'a>(
            &'a self,
            scope: &'a EpochScope,
            day: u32,
        ) -> BoxFuture<'a, Result<(), EpochKeyError>> {
            self.source.forget_epoch(scope, day)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_forgotten_at_t_is_unusable_everywhere_after_t_plus_l_key() {
        // The key home reads the source at t0 (keeper A's fetch). Keeper B
        // fetches at t0 + `fetch`, from the key home's cached copy; the
        // epoch is forgotten at the source at t = t0 + `forget`, before or
        // after B's fetch. Forgetting just after t0 and fetching late is
        // the case where two full leases would add up to 2 * L_key.
        let ms = Duration::from_millis;
        let cases = [
            (ms(1), ms(29_000)),
            (ms(1), ms(29_999)),
            (ms(15_000), ms(14_999)),
            (ms(29_000), ms(28_999)),
            (ms(29_999), ms(29_998)),
            (ms(10_000), ms(20_000)),
        ];
        for (forget, fetch) in cases {
            let home = Arc::new(LeasingHome {
                source: MemoryEpochKeys::new(),
                cached: Mutex::default(),
            });
            let a = EpochCache::with(home.clone(), KeeperId(1), L_KEY, Pacing::concurrent(2));
            let b = EpochCache::with(home.clone(), KeeperId(2), L_KEY, Pacing::concurrent(2));
            let t0 = Instant::now();
            a.key(&scope(), 9).await.unwrap();
            let mut events = [(forget, true), (fetch, false)];
            events.sort();
            for (at, is_forget) in events {
                tokio::time::advance(t0 + at - Instant::now()).await;
                if is_forget {
                    home.source.forget_epoch(&scope(), 9).await.unwrap();
                } else {
                    b.key(&scope(), 9).await.unwrap();
                }
            }
            tokio::time::advance(t0 + forget + L_KEY - Instant::now()).await;
            let case = format!("forget at {forget:?}, B fetched at {fetch:?}");
            assert!(home.epoch_key(&scope(), 9).await.is_err(), "{case}: key home");
            for cache in [&a, &b] {
                assert!(cache.sealing_fallback(&scope(), 9).is_some(), "{case}: was cached");
                assert_eq!(
                    cache.key(&scope(), 9).await.unwrap_err(),
                    EpochKeyError::Punctured,
                    "{case}: keeper {:?}",
                    cache.keeper()
                );
            }
        }
    }
}
