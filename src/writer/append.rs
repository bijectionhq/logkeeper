use std::sync::Arc;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::{
    Appended, BatchSeal, Lsn, QUORUM, Record, Refusal, TimeWitness, UnknownCause, WriteError,
    WriteResult, chain_step, plain_root, roll_due, seal_record_payload,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, seal_verifies};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::port::PortError;

use super::{BatchEnd, Lifecycle, MAX_BATCH_ENDS, SegmentIo, WriterCore};

impl WriterCore {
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
    pub(super) async fn append(
        self: &Arc<Self>,
        io: &dyn SegmentIo,
        at: Lsn,
        records: Vec<Record>,
    ) -> WriteResult<Appended> {
        let segment = &self.segment;
        if let Err(error) = io.check_writer_epoch(segment).await {
            if error == Refusal::Fenced {
                self.mark(Refusal::Fenced);
            }
            return Err(error.into());
        }
        if records.len() > logkeeper_contract::MAX_APPEND_RECORDS {
            return Err(Refusal::TooLarge {
                max: logkeeper_contract::MAX_APPEND_RECORDS,
            }
            .into());
        }
        // When the batch leaves: its acks' keeper times were read after it.
        let sent_at = Instant::now();
        let (last, batch_chain, sent, receivers) = {
            let mut state = self.state.lock();
            match &state.lifecycle {
                Lifecycle::Broken(refusal, _) => return Err(refusal.clone().into()),
                Lifecycle::Released => return Err(Refusal::NotWriter.into()),
                Lifecycle::Live(_) | Lifecycle::Degraded(_) => {}
            }
            if roll_due(
                self.created_at.elapsed(),
                state.encryptions,
                self.tuning.segment_lifetime,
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
            let (signer, data_key) = (secrets.signer.clone(), secrets.data_key.clone());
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
            (last, batch_chain, seal, self.send(&request))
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
                Some(law::Break::Degraded) => self.state.lock().lifecycle.degrade(),
            }
            if acks.len() >= QUORUM {
                break;
            }
        }
        if !pending.is_empty() {
            let rest = Arc::downgrade(self);
            tokio::spawn(async move {
                while let Some((_, reply)) = pending.next().await {
                    let Some(writer) = rest.upgrade() else { return };
                    match law::break_on(member_answer(&reply, Lsn(0))) {
                        None => {}
                        Some(law::Break::Fenced) => writer.mark(Refusal::Fenced),
                        Some(law::Break::Expired) => writer.mark(Refusal::Expired),
                        Some(law::Break::Degraded) => {
                            writer.state.lock().lifecycle.degrade()
                        }
                    }
                }
            });
        }
        // A missing slot carries no fence evidence. On the slow path, use
        // the database's own head chain to recognize a retired segment.
        if acks.len() < QUORUM && missing && !fenced {
            fenced = matches!(io.recorded_end(segment).await, Ok(Some(_)));
        }
        if fenced {
            self.mark(Refusal::Fenced);
        } else if expired || (missing && acks.len() >= QUORUM) {
            self.mark(Refusal::Expired);
        }
        if acks.len() >= QUORUM {
            // S3: the acks' keeper time is the node's reusable time too.
            io.note_acks(&acks, sent_at);
            let witnessed = TimeWitness::of(acks);
            {
                let mut state = self.state.lock();
                state.commit = state.commit.max(last);
            }
            self.notify.notify_one();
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
                    self.mark(Refusal::Fenced);
                    return Err(Refusal::Equivocated {
                        held: equivocation.flatten().map(Box::new),
                        sent: Box::new(sent),
                    }.into());
                }
                law::EquivocationReport::Unknown => {
                    self.mark(Refusal::Fenced);
                    return Err(WriteError::unknown(UnknownCause::Equivocated {
                        held: equivocation.flatten().map(Box::new),
                        sent: Box::new(sent),
                    }));
                }
                law::EquivocationReport::NotSeen => {}
            }
            match law::append_outcome(true, maybe_held, fenced, expired) {
                law::AppendOutcome::Definite(law::Break::Fenced) => {
                    self.mark(Refusal::Fenced);
                    Err(Refusal::Fenced.into())
                }
                law::AppendOutcome::Definite(law::Break::Expired) => {
                    self.mark(Refusal::Expired);
                    Err(Refusal::Expired.into())
                }
                // A member may hold the batch (or every member refused it for
                // another reason): unknown. The writer is broken either way,
                // so its next append refuses before sending.
                _ => {
                    self.mark(if fenced {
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
        // `Fenced`); `WriterCore::append` reports the equivocation itself.
        Ok(Ok(SegReply::Refused(SegRefusal::Equivocated { .. }))) => law::MemberAnswer::Fenced,
        _ => law::MemberAnswer::Other,
    }
}
