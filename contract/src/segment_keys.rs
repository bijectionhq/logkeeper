//! Per-segment data keys (`IDEAL.md` §0.1): at genesis the sealer generates a
//! fresh data key `K_S`, writes it create-only to the key home at
//! `keys/<domain>/seg/<segment>` wrapped under the pool's cached KEK, and seals
//! every record payload under `K_S` with a random nonce before `append`.
//! Keepers store ciphertext only and need no keys. Readers (`read`, `feed`,
//! recovery) fetch `K_S` from the key home and cache it for at most `L_key`.
//! Deleting `S` (gated on a verified `Checkpoint` with `through >= E(S)`)
//! deletes `K_S` before asking keepers to drop their bytes.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use parking_lot::Mutex;
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::BoxFuture;
use crate::next::PoolId;
use crate::next::log::{Digest32, Lsn, SegmentId};

/// How long a reader may cache a segment key before re-reading the key home.
pub const L_KEY: Duration = Duration::from_secs(30);

/// Default maximum lifetime of one segment key (`D_seg = 24 h`, `IDEAL.md` §0.1).
pub const D_SEG: Duration = Duration::from_secs(24 * 60 * 60);

/// Maximum records a writer may seal under one segment key `K_S` before
/// rolling onto a fresh segment (`2^30` records, AES-256-GCM random-nonce
/// safety bound).
pub const MAX_SEGMENT_RECORDS: u64 = 1 << 30;

/// Domain-separation prefix for record payload AAD.
pub const PAYLOAD_TAG: &[u8] = b"logkeeper/payload/v2\0";

/// Key-home object path of `pool`'s key-encryption key:
/// `keys/<domain>/kek/<pool>`.
pub fn kek_path(domain: &str, pool: &PoolId) -> String {
    format!("keys/{domain}/kek/{}", pool.as_str())
}

/// Key-home object path of `segment`'s data key:
/// `keys/<domain>/seg/<segment>` (32 lowercase hex digits).
pub fn segment_key_path(domain: &str, segment: SegmentId) -> String {
    format!("keys/{domain}/seg/{segment}")
}

/// Whether a segment open for `age` with `records` sealed under `K_S` must
/// roll onto a fresh segment: `age >= d_seg` (`D_SEG` default) or
/// `records >= max_records` (`MAX_SEGMENT_RECORDS` default, `2^30`).
pub fn roll_due(age: Duration, records: u64, d_seg: Duration, max_records: u64) -> bool {
    // `Duration` orders exactly as its whole nanoseconds.
    crate::rules::roll_due(age.as_nanos(), records, d_seg.as_nanos(), max_records)
}

/// Plain SHA-256 over the sealed record bytes (`masking u8 || nonce || ct ||
/// tag`), used as the chain leaf digest (`IDEAL.md` §0.1). The leading masking
/// byte makes the leaf, and so every seal, checkpoint and inclusion proof,
/// bind the record's masking bit without `K_S`.
pub fn ciphertext_leaf(sealed: &[u8]) -> Digest32 {
    Sha256::digest(sealed).into()
}

/// Length of the sealed record's leading masking byte.
pub const MASKING_LEN: usize = 1;

/// The masking bit a sealed record carries in its leading byte (`0` or `1`),
/// or `None` if the record is empty or its leading byte is neither.
pub fn sealed_masking(sealed: &[u8]) -> Option<bool> {
    crate::rules::masking_of(sealed.first().copied())
}

/// 32 bytes of key material, zeroed when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Key32([u8; 32]);

impl Key32 {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn random() -> Result<Self, SegmentKeyError> {
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| SegmentKeyError::Unavailable("no system randomness".into()))?;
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

/// A segment data key as the key home hands it out, with the time left on its
/// lease (at most `L_key`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentKey {
    pub key: Key32,
    pub valid_for: Duration,
}

/// Why a segment key operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegmentKeyError {
    /// The segment's key was deleted (dropped) and is gone for good.
    Punctured,
    /// No key was ever stored for this segment.
    NotFound,
    /// A key already exists for this segment (create-only conflict).
    Conflict,
    /// The key home or KMS could not be reached; the call may have taken effect.
    Unavailable(String),
    /// Throttled or contended: nothing happened; retry later.
    Busy(String),
    /// Stored key material does not decode or authenticate.
    Corrupt(String),
    /// A pool or segment name the key home cannot represent.
    Invalid(String),
}

impl fmt::Display for SegmentKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Punctured => f.write_str("the segment key was deleted"),
            Self::NotFound => f.write_str("the segment key was not found"),
            Self::Conflict => f.write_str("a key already exists for this segment"),
            Self::Unavailable(m) => write!(f, "segment key unavailable: {m}"),
            Self::Busy(m) => write!(f, "segment key home busy: {m}"),
            Self::Corrupt(m) => write!(f, "segment key corrupt: {m}"),
            Self::Invalid(m) => write!(f, "segment key request invalid: {m}"),
        }
    }
}

impl std::error::Error for SegmentKeyError {}

/// The key home's per-segment data keys (`keys/<domain>/seg/<segment>`).
/// Implemented by `keyhome::SegmentKeys` (with the `logkeeper` feature) and by
/// [`MemorySegmentKeys`] for tests.
pub trait SegmentKeys: Send + Sync {
    /// Writes `key` create-only for `segment` in `pool`, wrapped under the
    /// pool's cached key-encryption key. Refuses [`SegmentKeyError::Conflict`]
    /// if a key already exists, or [`SegmentKeyError::Punctured`] if deleted.
    fn create<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>>;

    /// Reads `K_S` for `segment` in `pool`, cached for at most `L_key`.
    /// Refuses [`SegmentKeyError::Punctured`] once deleted.
    fn get<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>>;

    /// Deletes `K_S` for `segment` (idempotent; subsequent reads refuse
    /// [`SegmentKeyError::Punctured`]).
    fn delete<'a>(&'a self, segment: SegmentId) -> BoxFuture<'a, Result<(), SegmentKeyError>>;
}

/// The AAD binding a sealed record payload to its segment, position, and masking bit.
pub fn payload_aad(segment: SegmentId, position: Lsn, masking: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(PAYLOAD_TAG.len() + 16 + 8 + 1);
    out.extend_from_slice(PAYLOAD_TAG);
    out.extend_from_slice(&segment.0.to_be_bytes());
    out.extend_from_slice(&position.0.to_be_bytes());
    out.push(u8::from(masking));
    out
}

/// Seals a single record's plaintext bytes under `key` (`K_S`) with AES-256-GCM
/// and a caller-supplied 96-bit `nonce`, producing `masking u8 || nonce || ct ||
/// tag` and binding `(segment, position, masking)` in [`payload_aad`] too.
///
/// Production callers must use [`seal_record_payload`] (fresh random nonce);
/// this entry point exists for deterministic test vectors.
pub fn seal_record_payload_with_nonce(
    key: &Key32,
    segment: SegmentId,
    position: Lsn,
    masking: bool,
    nonce: [u8; NONCE_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, SegmentKeyError> {
    let sealing = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key.as_bytes())
            .map_err(|_| SegmentKeyError::Invalid("AES-256-GCM key".into()))?,
    );
    let aad = payload_aad(segment, position, masking);
    let mut body = plaintext.to_vec();
    sealing
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&aad),
            &mut body,
        )
        .map_err(|_| SegmentKeyError::Invalid("record payload did not seal".into()))?;
    let mut out = Vec::with_capacity(MASKING_LEN + NONCE_LEN + body.len());
    out.push(u8::from(masking));
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Seals a single record's plaintext bytes under `key` (`K_S`) with AES-256-GCM
/// and a fresh random 96-bit nonce, producing `masking u8 || nonce || ct ||
/// tag` and binding `(segment, position, masking)` in [`payload_aad`] too.
pub fn seal_record_payload(
    key: &Key32,
    segment: SegmentId,
    position: Lsn,
    masking: bool,
    plaintext: &[u8],
) -> Result<Vec<u8>, SegmentKeyError> {
    let mut nonce = [0; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| SegmentKeyError::Unavailable("no system randomness".into()))?;
    seal_record_payload_with_nonce(key, segment, position, masking, nonce, plaintext)
}

/// Opens a record payload sealed by [`seal_record_payload`] under the same
/// `(key, segment, position, masking)`. Refuses (`Corrupt`) a record whose
/// leading masking byte is not `masking`, before and besides the AAD check.
pub fn open_record_payload(
    key: &Key32,
    segment: SegmentId,
    position: Lsn,
    masking: bool,
    sealed: &[u8],
) -> Result<Vec<u8>, SegmentKeyError> {
    if sealed.len() < MASKING_LEN + NONCE_LEN + AES_256_GCM.tag_len() {
        return Err(SegmentKeyError::Corrupt(
            "sealed record shorter than masking byte, nonce and tag".into(),
        ));
    }
    if sealed_masking(sealed) != Some(masking) {
        return Err(SegmentKeyError::Corrupt(
            "sealed record masking byte disagrees with its masking bit".into(),
        ));
    }
    let sealed = &sealed[MASKING_LEN..];
    let opening = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key.as_bytes())
            .map_err(|_| SegmentKeyError::Invalid("AES-256-GCM key".into()))?,
    );
    let nonce = Nonce::try_assume_unique_for_key(&sealed[..NONCE_LEN])
        .map_err(|_| SegmentKeyError::Corrupt("nonce".into()))?;
    let aad = payload_aad(segment, position, masking);
    let mut body = sealed[NONCE_LEN..].to_vec();
    let plaintext = opening
        .open_in_place(nonce, Aad::from(&aad), &mut body)
        .map_err(|_| SegmentKeyError::Corrupt("sealed record did not authenticate".into()))?;
    Ok(plaintext.to_vec())
}

enum Entry {
    Live { pool: PoolId, key: Key32 },
    Deleted,
}

/// In-memory per-segment key store for tests and [`crate::next::log::MemoryLog`].
#[derive(Default)]
pub struct MemorySegmentKeys {
    entries: Mutex<HashMap<SegmentId, Entry>>,
    created: Mutex<Vec<(SegmentId, [u8; 32])>>,
}

impl MemorySegmentKeys {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `segment` currently holds a live key (not deleted and not absent).
    pub fn has_live(&self, segment: SegmentId) -> bool {
        matches!(self.entries.lock().get(&segment), Some(Entry::Live { .. }))
    }

    /// Whether `segment`'s key was deleted (tombstoned).
    pub fn is_deleted(&self, segment: SegmentId) -> bool {
        matches!(self.entries.lock().get(&segment), Some(Entry::Deleted))
    }

    /// Every K_S ever created here, deleted ones included, in creation order.
    pub fn created(&self) -> Vec<(SegmentId, Key32)> {
        self.created
            .lock()
            .iter()
            .map(|(segment, key)| (*segment, Key32::new(*key)))
            .collect()
    }

    /// The K_S-uniqueness invariant: no two K_S ever created here wrap the
    /// same data key, so an orphan K_S decrypts nothing of another segment.
    /// Returns the first pair of segments that share a key.
    pub fn shared_data_key(&self) -> Option<(SegmentId, SegmentId)> {
        let created = self.created.lock();
        let mut seen = HashMap::new();
        for (segment, key) in created.iter() {
            if let Some(first) = seen.insert(*key, *segment) {
                return Some((first, *segment));
            }
        }
        None
    }
}

impl SegmentKeys for MemorySegmentKeys {
    fn create<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        let result = {
            let mut entries = self.entries.lock();
            match entries.get(&segment) {
                Some(Entry::Live { .. }) => Err(SegmentKeyError::Conflict),
                Some(Entry::Deleted) => Err(SegmentKeyError::Punctured),
                None => {
                    entries.insert(
                        segment,
                        Entry::Live {
                            pool: pool.clone(),
                            key: key.clone(),
                        },
                    );
                    self.created.lock().push((segment, *key.as_bytes()));
                    Ok(())
                }
            }
        };
        Box::pin(async move { result })
    }

    fn get<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
        let result = {
            let entries = self.entries.lock();
            match entries.get(&segment) {
                Some(Entry::Live {
                    pool: stored,
                    key,
                }) if stored == pool => Ok(SegmentKey {
                    key: key.clone(),
                    valid_for: L_KEY,
                }),
                Some(Entry::Live { .. }) => {
                    Err(SegmentKeyError::Corrupt("segment key belongs to another pool".into()))
                }
                Some(Entry::Deleted) => Err(SegmentKeyError::Punctured),
                None => Err(SegmentKeyError::NotFound),
            }
        };
        Box::pin(async move { result })
    }

    fn delete<'a>(&'a self, segment: SegmentId) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        self.entries.lock().insert(segment, Entry::Deleted);
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_payload_seals_with_random_nonce_and_binds_segment_position_and_masking() {
        let key = Key32::random().unwrap();
        let seg = SegmentId(42);
        let one = seal_record_payload(&key, seg, Lsn(7), false, b"secret").unwrap();
        let two = seal_record_payload(&key, seg, Lsn(7), false, b"secret").unwrap();
        assert_ne!(one, two, "each seal uses a fresh random nonce");
        assert_eq!(
            open_record_payload(&key, seg, Lsn(7), false, &one).unwrap(),
            b"secret"
        );
        assert!(open_record_payload(&key, SegmentId(43), Lsn(7), false, &one).is_err());
        assert!(open_record_payload(&key, seg, Lsn(8), false, &one).is_err());
        assert!(open_record_payload(&key, seg, Lsn(7), true, &one).is_err());
        let other = Key32::random().unwrap();
        assert!(open_record_payload(&other, seg, Lsn(7), false, &one).is_err());
        assert_eq!(one[0], 0, "the masking byte leads the sealed record");
        assert_eq!(sealed_masking(&one), Some(false));
        let three = seal_record_payload(&key, seg, Lsn(7), true, b"secret").unwrap();
        assert_eq!(sealed_masking(&three), Some(true));
        // Flipping the leading byte alone is refused, with or without the bit.
        let mut flipped = three.clone();
        flipped[0] = 0;
        assert!(open_record_payload(&key, seg, Lsn(7), false, &flipped).is_err());
        assert!(open_record_payload(&key, seg, Lsn(7), true, &flipped).is_err());
        assert_ne!(ciphertext_leaf(&flipped), ciphertext_leaf(&three));
        assert_eq!(sealed_masking(&[2]), None);
        assert_eq!(sealed_masking(&[]), None);
        assert_eq!(ciphertext_leaf(&one), Sha256::digest(&one).as_slice());
        assert_ne!(ciphertext_leaf(&one), ciphertext_leaf(&two));
    }

    #[test]
    fn roll_due_fires_on_age_or_record_bound() {
        assert!(!roll_due(Duration::from_secs(10), 0, D_SEG, MAX_SEGMENT_RECORDS));
        assert!(roll_due(D_SEG, 0, D_SEG, MAX_SEGMENT_RECORDS));
        assert!(!roll_due(
            Duration::from_secs(1),
            MAX_SEGMENT_RECORDS - 1,
            D_SEG,
            MAX_SEGMENT_RECORDS
        ));
        assert!(roll_due(
            Duration::from_secs(1),
            MAX_SEGMENT_RECORDS,
            D_SEG,
            MAX_SEGMENT_RECORDS
        ));
    }

    #[test]
    fn key_paths_follow_ideal_layout() {
        let pool = PoolId::new("pool-a").unwrap();
        assert_eq!(kek_path("prod", &pool), "keys/prod/kek/pool-a");
        assert_eq!(
            segment_key_path("prod", SegmentId(0x2a)),
            "keys/prod/seg/0000000000000000000000000000002a"
        );
    }
}
