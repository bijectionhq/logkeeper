//! Timed originals as entries (`writer-driven-endgame.md`, section 6.3).
//!
//! The writer reserves the original's position under its sealed epoch, stages
//! the exact payload on the governing ensemble's first two members, checks
//! their samples against the attestation keys the stream's chain names and
//! appends `Timed { evidence, payload }` as its own entry. The proof is the
//! record's inclusion under a certified cut, which any reader verifies
//! against the anchor (D11).

use std::sync::Arc;

use bytes::Bytes;
use journal_contract::{JournalError, Lsn, Result};
use journal_history::Inclusion;

use super::{Io, KeeperId, Reply, Request, Writer};
use crate::stream::timed::{
    Entry, MAX_TIMED_PAYLOAD, TimedEvidence, TimedOrigin, TimedOriginal, TimedSample,
};

/// The route's provisioned limit for timed payloads.
pub(super) struct Authority {
    max_payload_bytes: usize,
}

impl Writer {
    /// Enable timed originals of at most `max_payload_bytes`, a limit the
    /// route's keepers support.
    pub fn with_timed_original(mut self, max_payload_bytes: usize) -> Self {
        self.timed_authority = (max_payload_bytes > 0).then(|| {
            Arc::new(Authority {
                max_payload_bytes: max_payload_bytes.min(MAX_TIMED_PAYLOAD),
            })
        });
        self
    }

    pub fn maximum_timed_original_bytes(&self) -> Option<usize> {
        Some(self.timed_authority.as_ref()?.max_payload_bytes)
    }

    /// Append `payload` as the timed original `original` under the calling
    /// writer's sealed epoch and return its verified inclusion. A retry of an
    /// original that already committed returns its inclusion.
    pub async fn append_timed_original(
        &self,
        original: TimedOriginal,
        payload: Bytes,
    ) -> Result<Inclusion> {
        if !original.matches(&payload) {
            return Err(JournalError::Unavailable);
        }
        let max = self
            .maximum_timed_original_bytes()
            .ok_or(JournalError::Unavailable)?;
        if payload.len() > max {
            return Err(JournalError::TooLarge { max });
        }
        let stream = self.stream(original.stream).await?;
        let _mutation = stream.mutation.lock().await;
        let active = match self.active(&stream, original.epoch) {
            Ok(active) => active,
            // A replaced writer's original may have committed.
            Err(error) => return self.prove_timed_original(original).await.map_err(|_| error),
        };
        let entry = match active.timed_entry(original) {
            Some(entry) => entry,
            None => {
                let previous = Lsn(original.at.0 - 1);
                if active.head() != previous {
                    // A timed append may have finished while this request waited.
                    return self.prove_timed_original(original).await;
                }
                active.published(previous).await?;
                active.reserve_timed(original)?;
                active.retry_lanes();
                // The first two members of the governing ensemble stage it.
                let ensemble = super::reconfigure::members(&stream, &active)
                    .ok_or(JournalError::Unavailable)?;
                let staging = [ensemble[0].keeper, ensemble[1].keeper];
                let sample = |keeper| stage(&self.io, keeper, original, payload.clone());
                let (first, second) = tokio::try_join!(sample(staging[0]), sample(staging[1]))?;
                let evidence = TimedEvidence {
                    origin: TimedOrigin { original, staging },
                    samples: [first, second],
                };
                if !evidence.verify(&ensemble) {
                    return Err(JournalError::Unavailable);
                }
                Entry::Timed {
                    evidence: Arc::new(evidence),
                    payload,
                }
            }
        };
        active.append(original.at, entry).await?;
        // The publication round's shares certify a head that covers it.
        active.published(original.at).await?;
        self.prove_timed_original(original).await
    }

    /// The verified inclusion of a committed timed original. Any reader can
    /// prove it, including after the writer has been replaced.
    pub async fn prove_timed_original(&self, original: TimedOriginal) -> Result<Inclusion> {
        if !original.valid() {
            return Err(JournalError::Unavailable);
        }
        let inclusion = self
            .inclusion_covering(original.stream, original.at)
            .await?;
        let leaf = inclusion.leaf;
        let timed = leaf.timing.is_some_and(|timing| {
            timing.exclusive_cutoff_micros == original.exclusive_cutoff_micros
                && timing.receiver_certificate_sha256 == original.receiver_certificate_sha256
        });
        if !timed
            || leaf.writer_epoch != original.epoch
            || leaf.payload_sha256 != original.payload_sha256
        {
            return Err(JournalError::Unavailable);
        }
        Ok(inclusion)
    }
}

async fn stage(
    io: &Io,
    keeper: KeeperId,
    original: TimedOriginal,
    payload: Bytes,
) -> Result<TimedSample> {
    match io
        .call(
            keeper,
            Request::StageOriginal {
                stream: original.stream,
                original,
                payload,
            },
        )
        .await?
    {
        Reply::OriginalSample(sample) => Ok(sample),
        _ => Err(JournalError::Unavailable),
    }
}
