//! Quorum clock samples (`target-journal.md`, section 6.4).

use futures::future::join_all;
use journal_contract::{JournalError, Result, StreamId};

use super::{Reply, Request, Writer};
use crate::stream::clock::{ClockBound, QuorumClock};

impl Writer {
    /// Bounds on true time from the stream's governing ensemble, each signed
    /// for one fresh challenge under the attestation key the verified chain
    /// names for its keeper. `Unavailable` unless a majority answers with a
    /// bound that verifies.
    pub async fn sample_clock(&self, stream: StreamId) -> Result<QuorumClock> {
        let known = self.locate(stream).await?;
        let ensemble = known.chain.checkpoint().ensemble;
        let mut challenge = [0; 32];
        challenge[..16].copy_from_slice(&uuid::Uuid::new_v4().as_u128().to_be_bytes());
        challenge[16..].copy_from_slice(&uuid::Uuid::new_v4().as_u128().to_be_bytes());
        let replies = join_all(ensemble.iter().map(|member| {
            self.io
                .call(member.keeper, Request::SampleClock { stream, challenge })
        }))
        .await;
        let bounds = ensemble
            .iter()
            .zip(replies)
            .filter_map(|(member, reply)| match reply {
                Ok(Reply::ClockSample(sample))
                    if member.attestation.is_some_and(|key| {
                        sample.verifies(stream, member.keeper, &challenge, &key)
                    }) =>
                {
                    Some(ClockBound {
                        keeper: member.keeper,
                        lower_micros: sample.lower_micros,
                        upper_micros: sample.upper_micros,
                    })
                }
                _ => None,
            })
            .collect();
        QuorumClock::new(bounds, &ensemble).ok_or(JournalError::Unavailable)
    }
}
