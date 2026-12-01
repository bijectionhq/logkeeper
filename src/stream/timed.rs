//! Timed originals (`writer-driven-endgame.md`, section 6.3).
//!
//! A writer stages the exact payload of a timed original on the first two
//! members of the governing ensemble, its staging members. Each one syncs the
//! stage outside its log, samples its commissioned clock for an upper bound on
//! that durability event and signs the sample with its attestation key. The
//! writer then appends the record as its own entry, `Timed { evidence, payload }`.
//! Keepers verify the samples against the attestation keys their chain names
//! for the staging members, and the record's leaf carries the timing, so its
//! inclusion under a certified cut is the proof.

use std::sync::Arc;

use bytes::Bytes;
use journal_history::{Ensemble, Timing};
use sha2::{Digest, Sha256};

use super::wire::{Epoch, KeeperId, Lsn, StreamId};

/// One timed original: the exact payload a receiver sealed for one position,
/// with the receiver's cutoff and certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedOriginal {
    pub stream: StreamId,
    pub epoch: Epoch,
    pub at: Lsn,
    pub payload_sha256: [u8; 32],
    pub exclusive_cutoff_micros: i64,
    pub receiver_certificate_sha256: [u8; 32],
}

/// Privileged keeper mount for the scope and clock scale of a verified receiver
/// certificate. Calls can overlap across the keeper and its staging worker. Implementations must fail
/// closed if their authorization or conservative clock bound is unavailable.
pub trait TimedOriginalClock: Send + Sync + 'static {
    fn authorize(&self, original: &TimedOriginal) -> bool;

    /// Sample an upper bound for a durability event already completed on this
    /// keeper, in the original certificate's guarded journal clock scale.
    fn sync_upper_micros(&self, original: &TimedOriginal) -> Option<i64>;

    /// Samples independently bound originals whose payloads have all reached durability.
    fn sync_upper_micros_group(&self, originals: &[TimedOriginal]) -> Vec<Option<i64>> {
        originals.iter().map(|original| self.sync_upper_micros(original)).collect()
    }

    /// Sample a lower and an upper bound on true time, in the same clock
    /// scale, for the writer of `stream` answering `challenge`. The bounds must
    /// hold for some instant while this call runs.
    fn bounds_micros(&self, stream: StreamId, challenge: &[u8; 32]) -> Option<(i64, i64)>;

    /// Signs a keeper-generated stage sample with this keeper's attestation
    /// key, the one its chain names.
    fn sign(&self, statement: &[u8]) -> Option<[u8; 64]>;
}

const ORIGINAL_BYTES: usize = 104;
pub(crate) const SAMPLE_BYTES: usize = 72;
pub(super) const ORIGIN_BYTES: usize = ORIGINAL_BYTES + 2 * 16;
pub(crate) const EVIDENCE_BYTES: usize = ORIGIN_BYTES + 2 * SAMPLE_BYTES;
/// Room for the retained evidence in one wire page.
pub(crate) const MAX_TIMED_PAYLOAD: usize = super::codec::PAGE_BYTES - 2 * EVIDENCE_BYTES;

impl TimedOriginal {
    pub(crate) fn valid(self) -> bool {
        self.at.0 > 0
            && self.at.0 < u64::MAX
            && self.exclusive_cutoff_micros > 0
            && self.receiver_certificate_sha256 != [0; 32]
    }

    pub(crate) fn matches(self, payload: &[u8]) -> bool {
        self.valid() && self.payload_sha256 == <[u8; 32]>::from(Sha256::digest(payload))
    }

    pub(crate) fn encode(self) -> [u8; ORIGINAL_BYTES] {
        let mut bytes = [0; ORIGINAL_BYTES];
        bytes[..16].copy_from_slice(&self.stream.0.to_be_bytes());
        bytes[16..24].copy_from_slice(&self.epoch.0.to_be_bytes());
        bytes[24..32].copy_from_slice(&self.at.0.to_be_bytes());
        bytes[32..64].copy_from_slice(&self.payload_sha256);
        bytes[64..72].copy_from_slice(&self.exclusive_cutoff_micros.to_be_bytes());
        bytes[72..].copy_from_slice(&self.receiver_certificate_sha256);
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; ORIGINAL_BYTES] = bytes.try_into().ok()?;
        let original = Self {
            stream: StreamId(u128::from_be_bytes(bytes[..16].try_into().ok()?)),
            epoch: Epoch(u64::from_be_bytes(bytes[16..24].try_into().ok()?)),
            at: Lsn(u64::from_be_bytes(bytes[24..32].try_into().ok()?)),
            payload_sha256: bytes[32..64].try_into().ok()?,
            exclusive_cutoff_micros: i64::from_be_bytes(bytes[64..72].try_into().ok()?),
            receiver_certificate_sha256: bytes[72..].try_into().ok()?,
        };
        original.valid().then_some(original)
    }
}

/// One staging member's signed sync bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedSample {
    pub(crate) upper_micros: i64,
    pub(crate) signature: [u8; 64],
}

impl TimedSample {
    pub(crate) fn encode(self) -> [u8; SAMPLE_BYTES] {
        let mut bytes = [0; SAMPLE_BYTES];
        bytes[..8].copy_from_slice(&self.upper_micros.to_be_bytes());
        bytes[8..].copy_from_slice(&self.signature);
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; SAMPLE_BYTES] = bytes.try_into().ok()?;
        Some(Self {
            upper_micros: i64::from_be_bytes(bytes[..8].try_into().ok()?),
            signature: bytes[8..].try_into().ok()?,
        })
    }
}

/// What a staging member signs: the original and the two staging members,
/// the first two members of the ensemble governing the original's position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TimedOrigin {
    pub original: TimedOriginal,
    pub staging: [KeeperId; 2],
}

impl TimedOrigin {
    pub(crate) fn encode(self) -> [u8; ORIGIN_BYTES] {
        let mut bytes = [0; ORIGIN_BYTES];
        bytes[..ORIGINAL_BYTES].copy_from_slice(&self.original.encode());
        bytes[ORIGINAL_BYTES..ORIGINAL_BYTES + 16].copy_from_slice(&self.staging[0].0.to_be_bytes());
        bytes[ORIGINAL_BYTES + 16..].copy_from_slice(&self.staging[1].0.to_be_bytes());
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; ORIGIN_BYTES] = bytes.try_into().ok()?;
        let keeper = |at: usize| {
            bytes[at..at + 16]
                .try_into()
                .ok()
                .map(|id| KeeperId(u128::from_be_bytes(id)))
        };
        let origin = Self {
            original: TimedOriginal::decode(&bytes[..ORIGINAL_BYTES])?,
            staging: [keeper(ORIGINAL_BYTES)?, keeper(ORIGINAL_BYTES + 16)?],
        };
        origin.valid().then_some(origin)
    }

    fn valid(self) -> bool {
        let [first, second] = self.staging;
        self.original.valid() && first.0 != 0 && second.0 != 0 && first != second
    }

    pub(crate) fn timely(self, upper_micros: i64) -> bool {
        0 < upper_micros && upper_micros < self.original.exclusive_cutoff_micros
    }

    pub(crate) fn statement(self, keeper: KeeperId, upper_micros: i64) -> Vec<u8> {
        let mut bytes = b"logkeeper/stream/timed-original-stage\0".to_vec();
        bytes.extend_from_slice(&self.encode());
        bytes.extend_from_slice(&keeper.0.to_be_bytes());
        bytes.extend_from_slice(&upper_micros.to_be_bytes());
        bytes
    }

    /// Whether `sample` is `keeper`'s timely bound, signed by `attestation`.
    pub(crate) fn verifies(
        self,
        keeper: KeeperId,
        sample: TimedSample,
        attestation: &[u8; 32],
    ) -> bool {
        self.timely(sample.upper_micros)
            && journal_history::verify_signature(
                attestation,
                &self.statement(keeper, sample.upper_micros),
                &sample.signature,
            )
    }
}

/// The original's staging members and their samples, in staging order. It
/// binds one payload, one position and one cutoff, so it is never part of a
/// batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedEvidence {
    pub(crate) origin: TimedOrigin,
    pub(crate) samples: [TimedSample; 2],
}

impl TimedEvidence {
    pub(crate) fn encode(self) -> [u8; EVIDENCE_BYTES] {
        let mut bytes = [0; EVIDENCE_BYTES];
        bytes[..ORIGIN_BYTES].copy_from_slice(&self.origin.encode());
        for (sample, slot) in self
            .samples
            .iter()
            .zip(bytes[ORIGIN_BYTES..].chunks_exact_mut(SAMPLE_BYTES))
        {
            slot.copy_from_slice(&sample.encode());
        }
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; EVIDENCE_BYTES] = bytes.try_into().ok()?;
        let origin = TimedOrigin::decode(&bytes[..ORIGIN_BYTES])?;
        let samples = [
            TimedSample::decode(&bytes[ORIGIN_BYTES..ORIGIN_BYTES + SAMPLE_BYTES])?,
            TimedSample::decode(&bytes[ORIGIN_BYTES + SAMPLE_BYTES..])?,
        ];
        samples
            .iter()
            .all(|sample| origin.timely(sample.upper_micros))
            .then_some(Self { origin, samples })
    }

    pub fn original(&self) -> TimedOriginal {
        self.origin.original
    }

    /// Whether both staging members belong to `ensemble`, the one governing
    /// the original's position, and their samples verify under the
    /// attestation keys it names.
    pub(crate) fn verify(&self, ensemble: &Ensemble) -> bool {
        self.origin.valid()
            && self
                .origin
                .staging
                .into_iter()
                .zip(self.samples)
                .all(|(keeper, sample)| {
                    ensemble
                        .iter()
                        .find(|member| member.keeper == keeper)
                        .and_then(|member| member.attestation)
                        .is_some_and(|key| self.origin.verifies(keeper, sample, &key))
                })
    }

    /// The later of the two staging members' sync bounds.
    pub(crate) fn quorum_upper_micros(&self) -> i64 {
        self.samples[0]
            .upper_micros
            .max(self.samples[1].upper_micros)
    }

    pub(crate) fn digest(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"logkeeper/stream/timed-original-evidence\0");
        digest.update(self.encode());
        digest.finalize().into()
    }

    /// The timing the original's leaf carries.
    pub(crate) fn timing(&self) -> Timing {
        let original = self.origin.original;
        Timing {
            exclusive_cutoff_micros: original.exclusive_cutoff_micros,
            receiver_certificate_sha256: original.receiver_certificate_sha256,
            quorum_sync_upper_micros: self.quorum_upper_micros(),
            evidence_sha256: self.digest(),
        }
    }
}

/// Interim (P3 part 2 moves the writer's lanes to `wire::Entry`): the
/// retained form of one record in append lanes and recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Ordinary(Bytes),
    Timed {
        evidence: Arc<TimedEvidence>,
        payload: Bytes,
    },
}

impl Entry {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Ordinary(payload) => payload.len(),
            Self::Timed { payload, .. } => EVIDENCE_BYTES + payload.len(),
        }
    }
}
