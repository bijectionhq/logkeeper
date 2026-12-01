//! Quorum clock samples (`target-journal.md`, section 6.4).
//!
//! A keeper with a commissioned clock mount answers `SampleClock` with a
//! bound on true time taken while it handled the request, signed with the
//! attestation key its chain names. A writer collects the bounds of the
//! governing ensemble and judges its own clock against a majority of them, so
//! one drifting machine, writer or keeper, cannot set the writer's time.

use journal_history::Member;

use super::wire::{KeeperId, StreamId};

pub(crate) const CLOCK_SAMPLE_BYTES: usize = 80;

/// One keeper's signed bound on true time, `lower_micros <= t <= upper_micros`,
/// for the writer's challenge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample {
    pub(crate) lower_micros: i64,
    pub(crate) upper_micros: i64,
    pub(crate) signature: [u8; 64],
}

impl ClockSample {
    pub(crate) fn valid_bounds(lower_micros: i64, upper_micros: i64) -> bool {
        0 < lower_micros && lower_micros <= upper_micros
    }

    pub(crate) fn statement(
        stream: StreamId,
        keeper: KeeperId,
        challenge: &[u8; 32],
        lower_micros: i64,
        upper_micros: i64,
    ) -> Vec<u8> {
        let mut bytes = b"logkeeper/stream/clock-sample\0".to_vec();
        bytes.extend_from_slice(&stream.0.to_be_bytes());
        bytes.extend_from_slice(&keeper.0.to_be_bytes());
        bytes.extend_from_slice(challenge);
        bytes.extend_from_slice(&lower_micros.to_be_bytes());
        bytes.extend_from_slice(&upper_micros.to_be_bytes());
        bytes
    }

    /// Whether this is `keeper`'s bound for `challenge` on `stream`, signed by
    /// `attestation`.
    pub(crate) fn verifies(
        self,
        stream: StreamId,
        keeper: KeeperId,
        challenge: &[u8; 32],
        attestation: &[u8; 32],
    ) -> bool {
        Self::valid_bounds(self.lower_micros, self.upper_micros)
            && journal_history::verify_signature(
                attestation,
                &Self::statement(
                    stream,
                    keeper,
                    challenge,
                    self.lower_micros,
                    self.upper_micros,
                ),
                &self.signature,
            )
    }

    pub(crate) fn encode(self) -> [u8; CLOCK_SAMPLE_BYTES] {
        let mut bytes = [0; CLOCK_SAMPLE_BYTES];
        bytes[..8].copy_from_slice(&self.lower_micros.to_be_bytes());
        bytes[8..16].copy_from_slice(&self.upper_micros.to_be_bytes());
        bytes[16..].copy_from_slice(&self.signature);
        bytes
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; CLOCK_SAMPLE_BYTES] = bytes.try_into().ok()?;
        let sample = Self {
            lower_micros: i64::from_be_bytes(bytes[..8].try_into().ok()?),
            upper_micros: i64::from_be_bytes(bytes[8..16].try_into().ok()?),
            signature: bytes[16..].try_into().ok()?,
        };
        Self::valid_bounds(sample.lower_micros, sample.upper_micros).then_some(sample)
    }
}

/// One ensemble member's verified bound on true time while it answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockBound {
    pub keeper: KeeperId,
    pub lower_micros: i64,
    pub upper_micros: i64,
}

/// The verified bounds of at least a majority of the governing ensemble,
/// all answering one challenge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuorumClock {
    bounds: Vec<ClockBound>,
    quorum: usize,
}

impl QuorumClock {
    /// `None` unless the bounds come from distinct members of `ensemble` and
    /// number at least its majority.
    pub(crate) fn new(bounds: Vec<ClockBound>, ensemble: &[Member]) -> Option<Self> {
        let quorum = ensemble.len() / 2 + 1;
        let members = bounds.iter().all(|bound| {
            ensemble.iter().any(|member| member.keeper == bound.keeper)
        });
        let distinct = bounds
            .iter()
            .enumerate()
            .all(|(i, bound)| bounds[..i].iter().all(|other| other.keeper != bound.keeper));
        (members && distinct && bounds.len() >= quorum).then_some(Self { bounds, quorum })
    }

    pub fn bounds(&self) -> &[ClockBound] {
        &self.bounds
    }

    /// How many bounds a judgement needs: a majority of the ensemble.
    pub fn quorum(&self) -> usize {
        self.quorum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_round_trips_and_rejects_inverted_bounds() {
        let sample = ClockSample {
            lower_micros: 10,
            upper_micros: 12,
            signature: [7; 64],
        };
        assert_eq!(ClockSample::decode(&sample.encode()), Some(sample));
        let inverted = ClockSample {
            lower_micros: 12,
            upper_micros: 10,
            ..sample
        };
        assert_eq!(ClockSample::decode(&inverted.encode()), None);
    }
}
