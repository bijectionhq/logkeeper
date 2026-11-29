//! Timed originals on consensus streams: the evidence, commitment and
//! installed keeper-key trust that only the consensus keeper uses. The
//! writer-driven journal verifies samples against chain attestation keys
//! instead (`writer-driven-endgame.md`, section 6.3). Deleted with the
//! consensus keeper.

use sha2::{Digest, Sha256};

pub use crate::stream::timed::{TimedOriginal, TimedOriginalClock, TimedSample};
pub(crate) use crate::stream::timed::{ORIGINAL_BYTES, SAMPLE_BYTES};
use crate::stream::wire::KeeperId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedOriginalProof {
    pub original: TimedOriginal,
    pub original_quorum_sync_upper_micros: i64,
    pub verified_evidence_sha256: [u8; 32],
}

/// A keeper's attestation that its immutable journal committed a timed original.
/// The attached stage samples authenticate when its exact bytes reached quorum.
/// A verifier must supply the enrolled catalog and its historical keeper keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimedCommitment {
    evidence: TimedEvidence,
    catalog: uuid::Uuid,
    keeper: KeeperId,
    signature: [u8; 64],
}

/// Installed keeper-key trust. Historical keys and their keeper identity bindings
/// must remain verifiable for as long as their original records are retained.
pub trait TimedOriginalVerifier: Send + Sync + 'static {
    fn verify(&self, keeper: KeeperId, statement: &[u8], signature: &[u8; 64]) -> bool;
}

const ORIGIN_BYTES: usize = ORIGINAL_BYTES + 16 * 4;
pub(crate) const EVIDENCE_BYTES: usize = ORIGIN_BYTES + 2 * SAMPLE_BYTES;
const COMMITMENT_BYTES: usize = EVIDENCE_BYTES + 16 + 16 + 64;
// Room for distinct timed wire messages and the retained evidence envelope.
pub(crate) const MAX_TIMED_PAYLOAD: usize = crate::stream::codec::PAGE_BYTES - 2 * EVIDENCE_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TimedOrigin {
    pub original: TimedOriginal,
    pub ensemble: [KeeperId; 3],
    pub proposal: u128,
}

impl TimedOrigin {
    pub(crate) fn encode(self) -> [u8; ORIGIN_BYTES] {
        let mut bytes = [0; ORIGIN_BYTES];
        bytes[..ORIGINAL_BYTES].copy_from_slice(&self.original.encode());
        for (id, slot) in self
            .ensemble
            .iter()
            .zip(bytes[ORIGINAL_BYTES..].chunks_exact_mut(16))
        {
            slot.copy_from_slice(&id.0.to_be_bytes());
        }
        bytes[ORIGIN_BYTES - 16..].copy_from_slice(&self.proposal.to_be_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; ORIGIN_BYTES] = bytes.try_into().ok()?;
        let original = TimedOriginal::decode(&bytes[..ORIGINAL_BYTES])?;
        let mut ensemble = [KeeperId(0); 3];
        for (id, slot) in ensemble
            .iter_mut()
            .zip(bytes[ORIGINAL_BYTES..].chunks_exact(16))
        {
            *id = KeeperId(u128::from_be_bytes(slot.try_into().ok()?));
        }
        let proposal = u128::from_be_bytes(bytes[ORIGIN_BYTES - 16..].try_into().ok()?);
        let origin = Self {
            original,
            ensemble,
            proposal,
        };
        origin.valid().then_some(origin)
    }

    fn valid(self) -> bool {
        let [first, second, third] = self.ensemble;
        self.original.valid()
            && self.proposal != 0
            && first.0 != 0
            && second.0 != 0
            && third.0 != 0
            && first != second
            && first != third
            && second != third
    }

    pub(crate) fn timely(self, upper_micros: i64) -> bool {
        0 < upper_micros && upper_micros < self.original.exclusive_cutoff_micros
    }

    pub(crate) fn statement(self, keeper: KeeperId, upper_micros: i64) -> Vec<u8> {
        let mut bytes = b"logkeeper/stream/timed-original-stage/v1\0".to_vec();
        bytes.extend_from_slice(&self.encode());
        bytes.extend_from_slice(&keeper.0.to_be_bytes());
        bytes.extend_from_slice(&upper_micros.to_be_bytes());
        bytes
    }

    pub(crate) fn verifies(
        self,
        keeper: KeeperId,
        sample: TimedSample,
        verifier: &dyn TimedOriginalVerifier,
    ) -> bool {
        self.timely(sample.upper_micros)
            && verifier.verify(
                keeper,
                &self.statement(keeper, sample.upper_micros),
                &sample.signature,
            )
    }
}

/// The original write quorum. The first two distinct keepers in the sealed
/// ensemble are fixed for this lane, so retries cannot substitute a new pair.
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

    pub(crate) fn proof(self, verifier: &dyn TimedOriginalVerifier) -> Option<TimedOriginalProof> {
        if !self.origin.valid() {
            return None;
        }
        for (keeper, sample) in self.origin.ensemble.into_iter().zip(self.samples) {
            if !self.origin.verifies(keeper, sample, verifier) {
                return None;
            }
        }
        Some(TimedOriginalProof {
            original: self.origin.original,
            original_quorum_sync_upper_micros: self.quorum_upper_micros(),
            verified_evidence_sha256: self.digest(),
        })
    }

    /// The later of the two original-quorum stage sync bounds.
    pub(crate) fn quorum_upper_micros(&self) -> i64 {
        self.samples[0]
            .upper_micros
            .max(self.samples[1].upper_micros)
    }

    /// The evidence digest a verified proof reports.
    pub(crate) fn digest(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"logkeeper/stream/timed-original-evidence/v1\0");
        digest.update(self.encode());
        digest.finalize().into()
    }
}

impl TimedCommitment {
    #[cfg(feature = "stream")]
    pub(crate) fn sign(
        evidence: TimedEvidence,
        catalog: uuid::Uuid,
        keeper: KeeperId,
        clock: &dyn TimedOriginalClock,
        verifier: &dyn TimedOriginalVerifier,
    ) -> Option<Self> {
        evidence.proof(verifier)?;
        let mut commitment = Self {
            evidence,
            catalog,
            keeper,
            signature: [0; 64],
        };
        commitment.signature = clock.sign(&commitment.statement())?;
        Some(commitment)
    }

    /// The version 1 bytes to retain with the issuer's durable outcome.
    pub fn encode(self) -> [u8; COMMITMENT_BYTES] {
        let mut bytes = [0; COMMITMENT_BYTES];
        bytes[..EVIDENCE_BYTES].copy_from_slice(&self.evidence.encode());
        bytes[EVIDENCE_BYTES..EVIDENCE_BYTES + 16].copy_from_slice(self.catalog.as_bytes());
        bytes[EVIDENCE_BYTES + 16..EVIDENCE_BYTES + 32]
            .copy_from_slice(&self.keeper.0.to_be_bytes());
        bytes[EVIDENCE_BYTES + 32..].copy_from_slice(&self.signature);
        bytes
    }

    /// Parses saved version 1 bytes. Call `verify` before using the outcome.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; COMMITMENT_BYTES] = bytes.try_into().ok()?;
        let (evidence, signed) = bytes.split_at(EVIDENCE_BYTES);
        Some(Self {
            evidence: TimedEvidence::decode(evidence)?,
            catalog: uuid::Uuid::from_bytes(signed[..16].try_into().ok()?),
            keeper: KeeperId(u128::from_be_bytes(signed[16..32].try_into().ok()?)),
            signature: signed[32..].try_into().ok()?,
        })
    }

    /// Verifies an exact commitment without contacting the original journal.
    pub fn verify(
        self,
        catalog: uuid::Uuid,
        original: TimedOriginal,
        verifier: &dyn TimedOriginalVerifier,
    ) -> Option<TimedOriginalProof> {
        if catalog.is_nil()
            || self.catalog != catalog
            || self.keeper.0 == 0
            || self.evidence.origin.original != original
            || !verifier.verify(self.keeper, &self.statement(), &self.signature)
        {
            return None;
        }
        self.evidence.proof(verifier)
    }

    fn statement(self) -> Vec<u8> {
        let mut bytes = b"logkeeper/stream/timed-original-commitment/v1\0".to_vec();
        let encoded = self.encode();
        bytes.extend_from_slice(&encoded[..COMMITMENT_BYTES - 64]);
        bytes
    }
}

/// The consensus keeper's timed-original mount: the installed keeper-key
/// trust file and, on a signing keeper, its clock.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimedOriginalConfig {
    trust_file: std::path::PathBuf,
    original: Option<crate::stream::transport::ClockConfig>,
}

const MAX_TRUST_BYTES: u64 = 64 * 1024;

// Keep the registry compatible with RTDB_TIMED_ORIGINAL_TRUST_FILE on the
// paired RTDB adapter. The optional writer limit never grants keeper authority.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustConfiguration {
    keepers: Vec<TrustedKeeper>,
    maximum_payload_bytes: Option<usize>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustedKeeper {
    identity: uuid::Uuid,
    verification_key: [u8; 32],
}

struct Trust(std::collections::BTreeMap<u128, [u8; 32]>);

impl Trust {
    fn read(path: &std::path::Path, tls_public_key: &[u8]) -> std::io::Result<Self> {
        use crate::stream::codec::invalid;
        let bytes = crate::stream::transport::read_mount(path, MAX_TRUST_BYTES, false)?;
        let config: TrustConfiguration = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("invalid timed-original keeper trust registry"))?;
        let mut keys = std::collections::BTreeMap::new();
        let mut public_keys = std::collections::BTreeSet::new();
        for keeper in config.keepers {
            if keeper.identity.is_nil()
                || keeper.verification_key == [0; 32]
                || keeper.verification_key.as_slice() == tls_public_key
                || !public_keys.insert(keeper.verification_key)
                || keys
                    .insert(keeper.identity.as_u128(), keeper.verification_key)
                    .is_some()
            {
                return Err(invalid(
                    "invalid or reused timed-original keeper verification key",
                ));
            }
        }
        if keys.len() < 2 || config.maximum_payload_bytes == Some(0) {
            return Err(invalid("invalid timed-original keeper trust registry"));
        }
        Ok(Self(keys))
    }
}

impl TimedOriginalVerifier for Trust {
    fn verify(&self, keeper: KeeperId, statement: &[u8], signature: &[u8; 64]) -> bool {
        self.0.get(&keeper.0).is_some_and(|key| {
            crate::stream::transport::verify_signature(key, statement, signature)
        })
    }
}

impl TimedOriginalConfig {
    pub(crate) fn check_tls_key(&self, tls_public_key: &[u8]) -> std::io::Result<()> {
        Trust::read(&self.trust_file, tls_public_key).map(|_| ())
    }

    /// Loads the installed trust and, when configured, the signing clock,
    /// whose attestation key must be this keeper's installed key.
    pub(crate) fn authority(
        self,
        id: KeeperId,
        tls_public_key: &[u8],
        runtime: tokio::runtime::Handle,
    ) -> std::io::Result<super::TimedAuthority> {
        let trust = Trust::read(&self.trust_file, tls_public_key)?;
        let reserved: Vec<[u8; 32]> = trust.0.values().copied().collect();
        let clock = self
            .original
            .map(|config| {
                let (clock, key) = config.load(id, tls_public_key, &reserved, runtime)?;
                if trust.0.get(&id.0) != Some(&key) {
                    return Err(crate::stream::codec::invalid(
                        "timed-original signer does not match this keeper's installed key",
                    ));
                }
                Ok(clock)
            })
            .transpose()?;
        Ok(super::TimedAuthority {
            verifier: std::sync::Arc::new(trust),
            clock,
        })
    }
}
