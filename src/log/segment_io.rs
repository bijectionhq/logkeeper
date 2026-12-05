use logkeeper_contract::{
    BoxFuture, Checkpoint, IdentityVerifier, KeeperId, Lsn, Head, Next, ReadResult,
    Refusal, Sealed, SegmentId, SegmentRef, UnknownCause, Writer,
};
use tokio::time::Instant;

use crate::writer::{ResealRefusal, SegmentIo};

use super::{Log, after_send};

impl Log {
    /// The writer key of `segment`'s writer in this process, while its handle
    /// lives: a stolen key, for the integration tests that forge a second
    /// holder's seals (HEADS-v1, "Equivocation reaches the writer"). Only
    /// under the off-by-default `testing` feature, which
    /// `logkeeper-testkit` turns on in test builds; no production build has
    /// it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn writer_signer(&self, segment: SegmentId) -> Option<std::sync::Arc<logkeeper_contract::Signer>> {
        let core = self.segments.local.lock().writer(segment)?;
        core.signer()
    }

    async fn reseal_segment(
        &self,
        segment: &SegmentRef,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Box<dyn Writer>, ResealRefusal> {
        let db = segment.db();
        let head = self.head(db).await
            .and_then(|head| head.ok_or(Refusal::NotFound))
            .map_err(|error| ResealRefusal::Retain(error.into()))?;
        match &head.value {
            Head::End { .. } => Err(ResealRefusal::Consume(Refusal::Ended {
                current: Box::new(head.clone()),
            }.into())),
            Head::Hot { segment: current, .. } if *current == segment.id => {
                let mut sent = false;
                match self
                    .seal_steps(db, head.version, Some(&head.value), Next::Hot { checkpoint }, &mut sent)
                    .await
                {
                    Ok(Sealed::Hot { writer, .. }) => Ok(writer),
                    Ok(Sealed::Settled(_)) => Err(ResealRefusal::Consume(Refusal::Corrupted.into())),
                    Err(error) if matches!(error.definite(), Some(Refusal::Ended { .. })) => {
                        Err(ResealRefusal::Consume(error))
                    }
                    Err(error) if sent => {
                        Err(ResealRefusal::Consume(after_send(error, UnknownCause::Keepers)))
                    }
                    Err(error) => Err(ResealRefusal::Retain(error)),
                }
            }
            _ => Err(ResealRefusal::Retain(Refusal::HeadMoved {
                current: Box::new(head.clone()),
            }.into())),
        }
    }
}

impl SegmentIo for Log {
    fn check_writer_epoch<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<()>> {
        Box::pin(self.heads.check_writer_epoch(segment))
    }

    fn recorded_end<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<Lsn>>> {
        Box::pin(self.segments.find_recorded_end(segment))
    }

    fn note_acks(&self, acks: &[(KeeperId, i64)], sent_at: Instant) {
        self.clock.note_acks(acks, sent_at);
    }

    fn verifier(&self) -> &dyn IdentityVerifier {
        Log::verifier(self)
    }

    fn reseal<'a>(
        &'a self,
        segment: &'a SegmentRef,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'a, Result<Box<dyn Writer>, ResealRefusal>> {
        Box::pin(self.reseal_segment(segment, checkpoint))
    }

    fn release(&self, segment: SegmentId) {
        self.segments.local.lock().release(segment);
    }
}
