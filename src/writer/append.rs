//! Claiming an append ([`WriterCore::send`]) and classifying the answers to
//! one sent batch (API-v1 §5.2). The pipeline task (`super::pipeline`)
//! sends the claimed batches and decides their outcomes in position order.

use std::sync::Arc;

use logkeeper_contract::{
    BatchSeal, Lsn, Pending, Record, Refusal, UnknownCause, WriteError, WriteResult, chain_step,
    plain_root, seal_record_payload,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, seal_verifies};
use tokio::sync::{TryAcquireError, oneshot};

use super::pipeline::member_answer;
use super::{Answer, Batch, BatchEnd, Entry, Lifecycle, SegmentIo, WriterCore};

impl WriterCore {
    /// API-v1 §5.4: claims `[at, at + records.len())`, seals every payload
    /// under `K_S` (random nonce, AES-256-GCM) and stages the batch for the
    /// pipeline task, in one step under the state lock, so sends claim in
    /// call order. Every refusal here is definite and claims nothing:
    /// - `TooLarge`; a broken (its refusal), released (`NotWriter`) or
    ///   degraded (`Unreachable`) writer; payload sealing failed;
    /// - `Expired` once `D_seg` (`segment_lifetime`) has elapsed or the batch
    ///   would pass `max_segment_records`, which also breaks the writer;
    /// - `Gap { accepted }` when `at` is not the next unclaimed position;
    /// - `Busy` while `pipeline_depth` appends are claimed and undelivered.
    ///
    /// The batch leaves only after a head read that began after this claim
    /// names this segment (W4d-fence-eviction). The pipeline delivers the
    /// outcome to the returned [`Pending`].
    pub(super) fn send(
        self: &Arc<Self>,
        io: &Arc<dyn SegmentIo>,
        at: Lsn,
        records: Vec<Record>,
    ) -> WriteResult<Pending> {
        let segment = &self.segment;
        if records.len() > logkeeper_contract::MAX_APPEND_RECORDS {
            return Err(Refusal::TooLarge {
                max: logkeeper_contract::MAX_APPEND_RECORDS,
            }
            .into());
        }
        let (last, receiver, start) = {
            let mut state = self.state.lock();
            match &state.lifecycle {
                Lifecycle::Broken(refusal, _) => return Err(refusal.clone().into()),
                Lifecycle::Released => return Err(Refusal::NotWriter.into()),
                Lifecycle::Live(_) | Lifecycle::Degraded(_) => {}
            }
            if law::roll_due(
                self.created_at.elapsed().as_nanos(),
                state.encryptions,
                self.tuning.segment_lifetime.as_nanos(),
                self.tuning.max_segment_records,
            ) || state.encryptions.saturating_add(records.len() as u64)
                > self.tuning.max_segment_records
            {
                state.lifecycle.break_with(Refusal::Expired);
                return Err(Refusal::Expired.into());
            }
            let Lifecycle::Live(secrets) = &state.lifecycle else {
                return Err(Refusal::Unreachable.into());
            };
            let data_key = secrets.data_key.clone();
            if at != state.next {
                return Err(Refusal::Gap {
                    accepted: Lsn(state.next.0 - 1),
                }
                .into());
            }
            let next =
                at.0.checked_add(records.len() as u64)
                    .ok_or(Refusal::Exhausted)?;
            let permit = match self.capacity.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(TryAcquireError::NoPermits) => return Err(Refusal::Busy.into()),
                Err(TryAcquireError::Closed) => return Err(Refusal::NotWriter.into()),
            };
            let last = Lsn(next - 1);
            let previous = state.chain;
            let batch = if records.is_empty() {
                None
            } else {
                // Seal payloads under K_S with random nonces; keepers also
                // store the opaque commitments. Count every encryption under
                // K_S, including those of batches never sent or never
                // acknowledged.
                let mut sealed_records = Vec::with_capacity(records.len());
                for (i, record) in records.into_iter().enumerate() {
                    state.encryptions = state.encryptions.saturating_add(1);
                    let pos = Lsn(at.0 + i as u64);
                    let ct = seal_record_payload(
                        &data_key,
                        segment.id,
                        pos,
                        record.masking,
                        &record.bytes,
                    )
                    .map_err(|_| Refusal::Unreachable)?;
                    sealed_records.push(Record {
                        bytes: ct.into(),
                        masking: record.masking,
                        plain_commit: record.plain_commit,
                    });
                }
                // HEADS-v1 H1: this batch is `(at - 1, last]`, and `previous`
                // the chain at `at - 1` (`chain_base` for the first batch).
                let chain = sealed_records
                    .iter()
                    .fold(previous, |chain, record| chain_step(&chain, record));
                let end = BatchEnd {
                    last,
                    previous_last: Lsn(at.0 - 1),
                    previous,
                    chain,
                    plain_root: plain_root(
                        at,
                        sealed_records.iter().map(|record| record.plain_commit),
                    )
                    .ok_or(Refusal::Corrupted)?,
                };
                Some(Batch {
                    records: sealed_records,
                    end,
                })
            };
            let chain = batch.as_ref().map_or(previous, |batch| batch.end.chain);
            state.chain = chain;
            state.next = Lsn(next);
            let (reply, receiver) = oneshot::channel();
            let start = state
                .pipeline
                .stage(Entry::new(at, last, previous, chain, batch, reply, permit));
            (last, receiver, start)
        };
        if start {
            self.runtime.spawn(self.clone().run(io.clone()));
        } else {
            self.staged.notify_one();
        }
        Ok(Pending::new(
            at,
            last,
            Box::pin(async move {
                // The pipeline delivers every claimed append before its task
                // ends; a lost reply means it died with the batch maybe sent.
                receiver
                    .await
                    .unwrap_or_else(|_| Err(WriteError::unknown(UnknownCause::Append)))
            }),
        ))
    }

    /// API-v1 §5.2 for one sent batch `(.., last]` that no quorum
    /// acknowledged, once every member answered it: definite only if every
    /// member refused it, so none can hold it, and some refused `Fenced` or
    /// `Expired`; every other outcome is `Unknown(Append)`, a post-send
    /// `Fenced` with a member that may hold the batch included. Either way
    /// the writer is marked for reseal.
    ///
    /// HEADS-v1, "Equivocation reaches the writer": a member that answers
    /// `Equivocated` stored nothing of this request. If no member can hold
    /// the batch the failure is the definite
    /// `Refusal::Equivocated { held, sent }`, else
    /// `Unknown(UnknownCause::Equivocated { held, sent })`
    /// (`law::append_equivocation`): `sent` is this batch's seal, `held` a
    /// member's evidence that verifies under the segment key and equivocates
    /// with it. Any `Equivocated` answer marks the writer `Fenced`: its
    /// capability is compromised, so every later send refuses `Fenced`.
    ///
    /// A missing slot carries no fence evidence. On this slow path the
    /// database's own head chain tells whether the segment was retired.
    pub(super) async fn classify(
        &self,
        io: &dyn SegmentIo,
        sent: &BatchSeal,
        answers: &[Answer],
        last: Lsn,
    ) -> WriteError {
        let segment = &self.segment;
        // Whether some member may hold this batch: it accepted (even below
        // `last`), or its reply never came back, so it may have stored the
        // batch unseen. Only when every member definitely refused is
        // `Expired` a promise that nothing of the batch was appended.
        let maybe_held = answers
            .iter()
            .any(|answer| !matches!(answer, Ok(SegReply::Refused(_))));
        // Some member answered `Equivocated` (it stored nothing): `Some`,
        // with the first evidence that verifies and equivocates, if any.
        let mut equivocation: Option<Option<BatchSeal>> = None;
        let mut fenced = false;
        let mut expired = false;
        let mut missing = false;
        for answer in answers {
            if let Ok(SegReply::Refused(SegRefusal::Equivocated { held })) = answer {
                let evidence = held.filter(|held| {
                    seal_verifies(&segment.genesis, segment.id, held) && held.equivocates(sent)
                });
                equivocation = Some(equivocation.flatten().or(evidence));
            }
            missing |= matches!(answer, Ok(SegReply::Refused(SegRefusal::NotFound)));
            match law::break_on(member_answer(answer, last)) {
                Some(law::Break::Fenced) => fenced = true,
                Some(law::Break::Expired) => {
                    expired |= matches!(answer, Ok(SegReply::Refused(SegRefusal::Expired)));
                }
                Some(law::Break::Degraded) | None => {}
            }
        }
        if missing && !fenced {
            fenced = matches!(io.recorded_end(segment).await, Ok(Some(_)));
        }
        // The batch was sent and no quorum acknowledged it (API-v1 §5.2).
        // An `Equivocated` member is reported first: the writer is
        // compromised, whatever else answered.
        match law::append_equivocation(true, maybe_held, equivocation.is_some()) {
            law::EquivocationReport::Definite => {
                self.mark(Refusal::Fenced);
                return Refusal::Equivocated {
                    held: equivocation.flatten().map(Box::new),
                    sent: Box::new(*sent),
                }
                .into();
            }
            law::EquivocationReport::Unknown => {
                self.mark(Refusal::Fenced);
                return WriteError::unknown(UnknownCause::Equivocated {
                    held: equivocation.flatten().map(Box::new),
                    sent: Box::new(*sent),
                });
            }
            law::EquivocationReport::NotSeen => {}
        }
        match law::append_outcome(true, maybe_held, fenced, expired) {
            law::AppendOutcome::Definite(law::Break::Fenced) => {
                self.mark(Refusal::Fenced);
                Refusal::Fenced.into()
            }
            law::AppendOutcome::Definite(law::Break::Expired) => {
                self.mark(Refusal::Expired);
                Refusal::Expired.into()
            }
            // A member may hold the batch (or every member refused it for
            // another reason): unknown. The writer is broken either way, so
            // its next send refuses before claiming.
            _ => {
                self.mark(if fenced {
                    Refusal::Fenced
                } else if expired {
                    Refusal::Expired
                } else {
                    Refusal::Unreachable
                });
                WriteError::unknown(UnknownCause::Append)
            }
        }
    }

    /// What an answer to a batch that is already decided still tells the
    /// writer: a fence, an expiry or a degraded member.
    pub(super) fn heed(&self, answer: &Answer) {
        match law::break_on(member_answer(answer, Lsn(0))) {
            None => {}
            Some(law::Break::Fenced) => self.mark(Refusal::Fenced),
            Some(law::Break::Expired) => self.mark(Refusal::Expired),
            Some(law::Break::Degraded) => self.state.lock().lifecycle.degrade(),
        }
    }
}
