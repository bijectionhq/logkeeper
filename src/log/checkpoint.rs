use logkeeper_contract::{BatchSeal, Checkpoint, Digest32, Lsn, ReadResult, Refusal};

use crate::writer::WriterCore;

use super::Log;

impl Log {
    /// Produces a [`Checkpoint`] for a cut at `through`, under the authority
    /// of the writer of the writer's segment:
    ///
    /// - `through >= segment.base`: `through` must be a batch end of `segment`
    ///   (`NotFound` otherwise) with `commit >= through` (`Uncommitted`
    ///   otherwise); `CheckpointEvidence::Committed` with a fresh writer seal
    ///   (`SignKind::Batch`, `commit` = the writer's commit).
    /// - `through < segment.base`: `through` must lie in `[base, E]` of a
    ///   sealed predecessor `P` of `segment`'s own chain (reached through
    ///   `Predecessor::Segment` links, at most [`MAX_PREDECESSORS`](crate::writer::MAX_PREDECESSORS);
    ///   `NotFound` otherwise; empty segments hold no position). If
    ///   `through == E(P)`, the evidence is `Sealed { P's header, the link's
    ///   quorum fence certificate }`. If `through < E(P)`, it is
    ///   `Committed { P's header, seal }` with a seal by `P`'s own writer key
    ///   (`last = through`, `commit = E(P)`), available only when this process
    ///   wrote `P` (a self-seal): `through` must be one of its batch ends
    ///   (`NotFound` otherwise); a predecessor this process did not write
    ///   refuses `Needed { through: E(P) }` (only `E(P)` is provable), since
    ///   the batch seals its keepers hold carry `commit < last`.
    ///
    /// `last_masking` must lie in `[masking_base, through]` of the segment
    /// the evidence names (`InvalidBasis` otherwise). Every result verifies
    /// under [`Checkpoint::verify_evidence`].
    pub(super) fn writer_checkpoint(
        &self,
        writer: &WriterCore,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint> {
        let segment = &writer.segment;
        if through < segment.genesis.base {
            return self.checkpoint_predecessor(writer, through, root, last_masking);
        }
        if last_masking < segment.genesis.masking_base || last_masking > through {
            return Err(Refusal::InvalidBasis);
        }
        let seal = Self::own_committed_seal(writer, through)?;
        Ok(Checkpoint::committed(
            segment,
            through,
            seal.chain,
            root,
            last_masking,
            seal,
        ))
    }

    pub(super) fn own_committed_seal(writer: &WriterCore, through: Lsn) -> ReadResult<BatchSeal> {
        let signer = writer.signer().ok_or(Refusal::NotWriter)?;
        let state = writer.state.lock();
        let end = state
            .ends
            .iter()
            .find(|end| end.last == through)
            .copied()
            .ok_or(Refusal::NotFound)?;
        if state.commit < end.last {
            return Err(Refusal::Uncommitted {
                commit: state.commit,
            });
        }
        // HEADS-v1 H1: the re-signature keeps the batch's span and `previous`.
        Ok(end.seal(&signer, writer.segment.id, state.commit))
    }

    /// `Writer::committed_seal_holding` (HEADS-v1 H8): the seal of the batch
    /// holding `at`, in this writer's segment (`commit` = the writer's) or
    /// in a sealed predecessor it wrote (`commit = E(P)`).
    pub(super) fn own_committed_seal_holding(writer: &WriterCore, at: Lsn) -> ReadResult<BatchSeal> {
        if at >= writer.segment.genesis.base {
            let signer = writer.signer().ok_or(Refusal::NotWriter)?;
            let state = writer.state.lock();
            let end = state
                .ends
                .iter()
                .find(|end| end.holds(at))
                .copied()
                .ok_or(Refusal::NotFound)?;
            if state.commit < end.last {
                return Err(Refusal::Uncommitted {
                    commit: state.commit,
                });
            }
            return Ok(end.seal(&signer, writer.segment.id, state.commit));
        }
        let pred = writer
            .secrets
            .lock()
            .as_ref()
            .ok_or(Refusal::NotWriter)?
            .predecessors
            .iter()
            .find(|p| p.segment.genesis.base <= at && at <= p.end)
            .cloned()
            .ok_or(Refusal::NotFound)?;
        let Some((signer, ends)) = &pred.own else {
            return Err(Refusal::Needed { through: pred.end });
        };
        let end = ends
            .iter()
            .find(|end| end.holds(at))
            .copied()
            .ok_or(Refusal::NotFound)?;
        // Past `E(P)` nothing of the batch is in the history.
        if end.last > pred.end {
            return Err(Refusal::NotFound);
        }
        Ok(end.seal(signer, pred.segment.id, pred.end))
    }

    /// `Writer::checkpoint` for a `through` in a sealed predecessor.
    fn checkpoint_predecessor(
        &self,
        writer: &WriterCore,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint> {
        let pred = writer
            .secrets
            .lock()
            .as_ref()
            .ok_or(Refusal::NotWriter)?
            .predecessors
            .iter()
            .find(|p| p.segment.genesis.base <= through && through <= p.end)
            .cloned()
            .ok_or(Refusal::NotFound)?;
        if last_masking < pred.segment.genesis.masking_base || last_masking > through {
            return Err(Refusal::InvalidBasis);
        }
        let checkpoint = if through == pred.end {
            Checkpoint::sealed(
                &pred.segment,
                through,
                pred.chain,
                root,
                last_masking,
                pred.fence.clone(),
            )
        } else {
            let Some((signer, ends)) = &pred.own else {
                return Err(Refusal::Needed { through: pred.end });
            };
            let Some(end) = ends.iter().find(|end| end.last == through).copied() else {
                // A batch end evicted from the bounded list is unknown, not absent.
                return Err(
                    if ends.front().is_some_and(|oldest| oldest.last > through) {
                        Refusal::Needed { through: pred.end }
                    } else {
                        Refusal::NotFound
                    },
                );
            };
            // Everything through `E(P)` is decided by the quorum fence, so
            // `commit = E(P)` (never above it: `admit` refuses a seal whose
            // commit exceeds the recorded end).
            let seal = end.seal(signer, pred.segment.id, pred.end);
            Checkpoint::committed(&pred.segment, through, end.chain, root, last_masking, seal)
        };
        checkpoint
            .verify_evidence(self.verifier())
            .map_err(|_| Refusal::Needed { through: pred.end })?;
        Ok(checkpoint)
    }
}
