use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::{
    Appended, BatchSeal, BoxFuture, Checkpoint, Digest32, Head, Lsn, Next, QUORUM, ReadResult,
    Record, Refusal, ResealFailed, Sealed, SegmentId, TimeWitness, UnknownCause, WriteError,
    WriteResult, Writer, chain_step, plain_root, roll_due, seal_record_payload,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, seal_verifies};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::port::PortError;
use crate::writer::{BatchEnd, MAX_BATCH_ENDS, WriterCore, WriterHandle, WriterHost};

use super::{Log, after_send, refusal_error};

impl Log {
    /// Seals every record payload under `K_S` (random nonce, AES-256-GCM) and
    /// appends ciphertext to a quorum of keepers. Refuses `Expired` once
    /// `D_seg` (`segment_lifetime`) has elapsed or the batch would pass
    /// `max_segment_records`.
    ///
    /// API-v1 §5.2: the failure is `Definite` only if nothing was sent
    /// (`Gap`, `TooLarge`, a roll due, the writer already broken or degraded,
    /// payload sealing failed), or every member refused the batch and some
    /// answered `Fenced` (else `Expired`): then no keeper holds it. Every
    /// other failure is `Unknown(Append)`, a post-send `Fenced` with a member
    /// that may hold the batch included: reseal, and the recovered end `E`
    /// tells whether the batch landed. Either way the writer is marked for
    /// reseal. `Writer::append` of the handle over `writer`.
    ///
    /// HEADS-v1, "Equivocation reaches the writer": a member that answers
    /// `Equivocated` stored nothing of this request. Without a quorum, if no
    /// member can hold the batch the failure is the definite
    /// `Refusal::Equivocated { held, sent }`, else
    /// `Unknown(UnknownCause::Equivocated { held, sent })`
    /// (`law::append_equivocation`): `sent` is this batch's seal, `held` a
    /// member's evidence that verifies under the segment key and equivocates
    /// with it. Any `Equivocated` answer, even after a quorum acknowledged
    /// the batch, marks the writer `Fenced`: its capability is compromised,
    /// so every later append refuses `Fenced` before sending, as a withdrawn
    /// handle's would.
    async fn writer_append(
        &self,
        writer: &Arc<WriterCore>,
        at: Lsn,
        records: Vec<Record>,
    ) -> WriteResult<Appended> {
        let writer = writer.clone();
        let segment = &writer.segment;
        self.check_split_open(segment.db()).await?;
        // The handle's keys: absent once it dropped (nothing may seal then).
        let (signer, data_key) = {
            let secrets = writer.secrets.lock();
            let secrets = secrets.as_ref().ok_or(Refusal::NotWriter)?;
            (secrets.signer.clone(), secrets.data_key.clone())
        };
        if records.len() > logkeeper_contract::MAX_APPEND_RECORDS {
            return Err(Refusal::TooLarge {
                max: logkeeper_contract::MAX_APPEND_RECORDS,
            }
            .into());
        }
        // When the batch leaves: its acks' keeper times were read after it.
        let sent_at = Instant::now();
        let (last, batch_chain, sent, receivers) = {
            let mut state = writer.state.lock();
            if roll_due(
                writer.created_at.elapsed(),
                state.encryptions,
                self.inner.config.segment_lifetime,
                self.inner.config.max_segment_records,
            ) || state.encryptions.saturating_add(records.len() as u64)
                > self.inner.config.max_segment_records
            {
                state.broken = Some(Refusal::Expired);
                return Err(Refusal::Expired.into());
            }
            // Nothing is sent below: each refusal here is definite.
            let degraded = writer.degraded.load(Ordering::Relaxed);
            if !law::writer_may_append(true, state.broken.is_some(), degraded) {
                return Err(state.broken.clone().unwrap_or(Refusal::Unreachable).into());
            }
            if at != state.next {
                return Err(Refusal::Gap {
                    accepted: Lsn(state.next.0 - 1),
                }
                .into());
            }
            if records.is_empty() {
                return Ok(Appended {
                    end: Lsn(at.0 - 1),
                    chain: state.chain,
                    witnessed: TimeWitness::default(),
                });
            }
            let next = at.0.checked_add(records.len() as u64).ok_or(Refusal::Exhausted)?;
            let last = Lsn(next - 1);
            // Seal payloads under K_S with random nonces; keepers also store the opaque commitments.
            // Count every encryption under K_S (including unacknowledged/failed appends).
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
            // HEADS-v1 H1: this batch is `(at - 1, last]`, and `previous` the
            // chain at `at - 1` (`chain_base` for the first batch).
            let end = BatchEnd {
                last,
                previous_last: Lsn(at.0 - 1),
                previous: state.chain,
                chain: state.chain,
                plain_root: plain_root(at, sealed_records.iter().map(|record| record.plain_commit))
                    .ok_or(Refusal::Corrupted)?,
            };
            state.chain = sealed_records
                .iter()
                .fold(state.chain, |chain, record| chain_step(&chain, record));
            let batch_chain = state.chain;
            let end = BatchEnd {
                chain: batch_chain,
                ..end
            };
            state.next = Lsn(next);
            state.last_activity = Instant::now();
            let seal = end.seal(&signer, segment.id, state.commit);
            let ends = Arc::make_mut(&mut state.ends);
            if ends.len() == MAX_BATCH_ENDS {
                ends.pop_front();
            }
            ends.push_back(end);
            let request = SegRequest::Append {
                segment: segment.id,
                at,
                records: sealed_records,
                seal,
            };
            (last, batch_chain, seal, writer.send(&request))
        };
        let mut pending: FuturesUnordered<_> = receivers
            .into_iter()
            .zip(segment.genesis.members.iter().map(|m| m.keeper))
            .map(|(receiver, keeper)| async move { (keeper, receiver.await) })
            .collect();
        let mut acks = Vec::new();
        let mut fenced = false;
        let mut expired = false;
        let mut missing = false;
        // Whether some member may hold this batch: it accepted (even below
        // `last`), or its reply never came back, so it may have stored the
        // batch unseen. Only when every member definitely refused is
        // `Expired` a promise that nothing of the batch was appended.
        let mut maybe_held = false;
        // Some member answered `Equivocated` (it stored nothing): `Some`,
        // with the first evidence that verifies and equivocates, if any.
        let mut equivocation: Option<Option<BatchSeal>> = None;
        while let Some((keeper, reply)) = pending.next().await {
            if !matches!(reply, Ok(Ok(SegReply::Refused(_)))) {
                maybe_held = true;
            }
            if let Ok(Ok(SegReply::Refused(SegRefusal::Equivocated { held }))) = &reply {
                let evidence = held.filter(|held| {
                    seal_verifies(&segment.genesis, segment.id, held) && held.equivocates(&sent)
                });
                equivocation = Some(equivocation.flatten().or(evidence));
            }
            if matches!(reply, Ok(Ok(SegReply::Refused(SegRefusal::NotFound)))) {
                missing = true;
            }
            match law::break_on(member_answer(&reply, last)) {
                None => {
                    if let Ok(Ok(SegReply::Accepted { witnessed_us, .. })) = reply {
                        acks.push((keeper, witnessed_us));
                    }
                }
                Some(law::Break::Fenced) => fenced = true,
                Some(law::Break::Expired) => {
                    expired |= matches!(reply, Ok(Ok(SegReply::Refused(SegRefusal::Expired))));
                }
                Some(law::Break::Degraded) => writer.degraded.store(true, Ordering::Relaxed),
            }
            if acks.len() >= QUORUM {
                break;
            }
        }
        if !pending.is_empty() {
            let rest = Arc::downgrade(&writer);
            tokio::spawn(async move {
                while let Some((_, reply)) = pending.next().await {
                    let Some(writer) = rest.upgrade() else { return };
                    match law::break_on(member_answer(&reply, Lsn(0))) {
                        None => {}
                        Some(law::Break::Fenced) => writer.mark(Refusal::Fenced),
                        Some(law::Break::Expired) => writer.mark(Refusal::Expired),
                        Some(law::Break::Degraded) => {
                            writer.degraded.store(true, Ordering::Relaxed)
                        }
                    }
                }
            });
        }
        // A missing slot carries no fence evidence. On the slow path, use
        // the database's own head chain to recognize a retired segment.
        if acks.len() < QUORUM && missing && !fenced {
            fenced = matches!(self.find_recorded_end(segment).await, Ok(Some(_)));
        }
        if fenced {
            writer.mark(Refusal::Fenced);
        } else if expired || (missing && acks.len() >= QUORUM) {
            writer.mark(Refusal::Expired);
        }
        if acks.len() >= QUORUM {
            // S3: the acks' keeper time is the node's reusable time too.
            self.note_acks(&acks, sent_at);
            let witnessed = TimeWitness::of(acks);
            {
                let mut state = writer.state.lock();
                state.commit = state.commit.max(last);
            }
            writer.notify.notify_one();
            Ok(Appended {
                end: last,
                chain: batch_chain,
                witnessed,
            })
        } else {
            // The batch was sent and no quorum acknowledged it (API-v1 §5.2).
            // An `Equivocated` member is reported first: the writer is
            // compromised (marked `Fenced` above), whatever else answered.
            match law::append_equivocation(true, maybe_held, equivocation.is_some()) {
                law::EquivocationReport::Definite => {
                    writer.mark(Refusal::Fenced);
                    let held = equivocation.flatten();
                    return Err(
                        refusal_error(SegRefusal::Equivocated { held }, Some(&sent)).into(),
                    );
                }
                law::EquivocationReport::Unknown => {
                    writer.mark(Refusal::Fenced);
                    return Err(WriteError::unknown(UnknownCause::Equivocated {
                        held: equivocation.flatten().map(Box::new),
                        sent: Box::new(sent),
                    }));
                }
                law::EquivocationReport::NotSeen => {}
            }
            match law::append_outcome(true, maybe_held, fenced, expired) {
                law::AppendOutcome::Definite(law::Break::Fenced) => {
                    writer.mark(Refusal::Fenced);
                    Err(Refusal::Fenced.into())
                }
                law::AppendOutcome::Definite(law::Break::Expired) => {
                    writer.mark(Refusal::Expired);
                    Err(Refusal::Expired.into())
                }
                // A member may hold the batch (or every member refused it for
                // another reason): unknown. The writer is broken either way,
                // so its next append refuses before sending.
                _ => {
                    writer.mark(if fenced {
                        Refusal::Fenced
                    } else if expired {
                        Refusal::Expired
                    } else {
                        Refusal::Unreachable
                    });
                    Err(WriteError::unknown(UnknownCause::Append))
                }
            }
        }
    }

    /// The writer key of `segment`'s writer in this process, while its handle
    /// lives: a stolen key, for the integration tests that forge a second
    /// holder's seals (HEADS-v1, "Equivocation reaches the writer"). Only
    /// under the off-by-default `testing` feature, which
    /// `logkeeper-testkit` turns on in test builds; no production build has
    /// it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn writer_signer(&self, segment: SegmentId) -> Option<Arc<logkeeper_contract::Signer>> {
        let core = self.inner.writers.lock().get(&segment)?.upgrade()?;
        core.signer()
    }

    /// Whether the writer should self-seal its segment: a member fenced it,
    /// was lost, `D_seg` (`segment_lifetime`) elapsed, or `max_segment_records`
    /// (`2^30`) encryptions have been performed under `K_S`.
    fn writer_needs_reseal(&self, w: &WriterCore) -> bool {
        let state = w.state.lock();
        let expired = roll_due(
            w.created_at.elapsed(),
            state.encryptions,
            self.inner.config.segment_lifetime,
            self.inner.config.max_segment_records,
        );
        expired || law::needs_reseal(state.broken.is_some(), w.is_degraded())
    }

    /// `Writer::reseal` (`IDEAL.md` §0.1 `D_seg` roll & hygiene, Ruling 3):
    /// seals the head onto fresh members and a fresh key `K_S`, carrying an
    /// optional handover [`Checkpoint`], from the head's current version.
    /// Refusals decided before any fence request was sent return the handle;
    /// an `End` head is `Ended { current }` and returns none.
    async fn reseal_handle(
        &self,
        handle: WriterHandle,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Box<dyn Writer>, ResealFailed> {
        let keep = |error: WriteError, handle: WriterHandle| ResealFailed {
            error,
            writer: Some(Box::new(handle) as Box<dyn Writer>),
        };
        let db = handle.core.segment.db().clone();
        let head = match self.head(&db).await {
            Ok(Some(head)) => head,
            Ok(None) => return Err(keep(Refusal::NotFound.into(), handle)),
            Err(refusal) => return Err(keep(refusal.into(), handle)),
        };
        match &head.value {
            // TERM-v1: an ended head is never resealed.
            Head::End { .. } => Err(ResealFailed {
                error: Refusal::Ended {
                    current: Box::new(head.clone()),
                }
                .into(),
                writer: None,
            }),
            Head::Hot { segment, .. } if *segment == handle.core.segment.id => {
                let mut sent = false;
                match self
                    .seal_steps(&db, head.version, Some(&head.value), Next::Hot { checkpoint }, &mut sent)
                    .await
                {
                    // The old handle drops here: its keys are zeroized.
                    Ok(Sealed::Hot { writer, .. }) => Ok(writer),
                    Ok(Sealed::Settled(_)) => Err(ResealFailed {
                        error: Refusal::Corrupted.into(),
                        writer: None,
                    }),
                    Err(error) if matches!(error.definite(), Some(Refusal::Ended { .. })) => {
                        Err(ResealFailed { error, writer: None })
                    }
                    Err(error) if sent => Err(ResealFailed {
                        error: after_send(error, UnknownCause::Keepers),
                        writer: None,
                    }),
                    Err(error) => Err(keep(error, handle)),
                }
            }
            // Another seal moved the head past this writer's segment.
            _ => Err(keep(
                Refusal::HeadMoved {
                    current: Box::new(head.clone()),
                }
                .into(),
                handle,
            )),
        }
    }
}

fn member_answer(
    reply: &Result<Result<SegReply, PortError>, oneshot::error::RecvError>,
    last: Lsn,
) -> law::MemberAnswer {
    match reply {
        Ok(Ok(SegReply::Accepted { accepted, .. })) if *accepted >= last => {
            law::MemberAnswer::Accepted
        }
        Ok(Ok(SegReply::Refused(SegRefusal::Fenced))) => law::MemberAnswer::Fenced,
        Ok(Ok(SegReply::Refused(SegRefusal::NotFound))) => law::MemberAnswer::NotFound,
        Ok(Ok(SegReply::Refused(SegRefusal::Expired))) => law::MemberAnswer::Expired,
        // HEADS-v1, "Equivocation reaches the writer": another holder of the
        // writer key signed a disagreeing seal. The writer breaks as if
        // fenced (its capability is compromised: later appends refuse
        // `Fenced`); `Log::writer_append` reports the equivocation itself.
        Ok(Ok(SegReply::Refused(SegRefusal::Equivocated { .. }))) => law::MemberAnswer::Fenced,
        _ => law::MemberAnswer::Other,
    }
}

/// A [`WriterHandle`] reaches the log that installed it through this.
impl WriterHost for Log {
    fn append<'a>(
        &'a self,
        core: &'a Arc<WriterCore>,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, WriteResult<Appended>> {
        Box::pin(self.writer_append(core, at, records))
    }

    fn checkpoint(&self, core: &WriterCore, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint> {
        self.writer_checkpoint(core, through, root, last_masking)
    }

    fn committed_seal(&self, core: &WriterCore, through: Lsn) -> ReadResult<BatchSeal> {
        Self::own_committed_seal(core, through)
    }

    fn committed_seal_holding(&self, core: &WriterCore, at: Lsn) -> ReadResult<BatchSeal> {
        Self::own_committed_seal_holding(core, at)
    }

    fn needs_reseal(&self, core: &WriterCore) -> bool {
        self.writer_needs_reseal(core)
    }

    fn reseal(
        &self,
        handle: WriterHandle,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>> {
        let log = self.clone();
        Box::pin(async move { log.reseal_handle(handle, checkpoint).await })
    }

    fn release(&self, segment: SegmentId) {
        let mut writers = self.inner.writers.lock();
        // Only a core that no handle holds any more is forgotten.
        if writers
            .get(&segment)
            .is_some_and(|core| core.upgrade().is_none_or(|core| core.released()))
        {
            writers.remove(&segment);
        }
    }
}
