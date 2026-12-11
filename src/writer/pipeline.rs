//! The ordered append pipeline (API-v1 §5.4): one task per active writer that
//! takes the batches `WriterCore::send` claimed, sends them in position
//! order after a head read, and decides and delivers each outcome in
//! position order.
//!
//! An append moves through four stages:
//! 1. **Staged.** `send` claimed its span, sealed its records and queued it.
//! 2. **Checking.** A head read is running that began after the claim. One
//!    read covers every batch staged when it began, so the read runs once per
//!    dispatch round, not once per append (W4d-fence-eviction keeps its
//!    rule: every batch is sent only after a head read, begun after its
//!    claim, names this segment).
//! 3. **Sent.** The read named this segment: the batch end joins `ends`, its
//!    seal is signed with the current commit, and the request is queued on
//!    every member's lane in position order. A lane carries one request at
//!    a time, so each keeper sees this writer's batches in position order.
//! 4. **Decided**, then delivered once every earlier append is.
//!
//! Decisions are made front to back:
//! - **Committed** once a quorum holds the batch: some member accepted it,
//!   or a later batch, which by K1 it holds only on top of this one. So the
//!   committed appends are a prefix, and `commit` advances in order.
//! - **Classified** by `WriterCore::classify` (API-v1 §5.2) once every
//!   member answered it without a quorum. Every such failure breaks the
//!   writer.
//! - **Propagated** for every later sent batch once an earlier one failed:
//!   `WriteError::for_later_append`, definite after a definite failure and
//!   `Unknown(Append)` after an unknown one, never committed.
//! - **Unsent.** When the head read refuses, or the writer is broken or
//!   released before a round is sent, every batch of the round and every
//!   batch staged after it fails definitely with that refusal: nothing of
//!   them left the process. The claim frontier rewinds to the first of them,
//!   so the caller can send again from there if the writer is still live.

use std::collections::VecDeque;
use std::sync::Arc;

use futures::future::{Fuse, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use logkeeper_contract::{
    Appended, BatchSeal, BoxFuture, Digest32, KeeperId, Lsn, QUORUM, ReadResult, Refusal,
    TimeWitness, UnknownCause, WriteError, WriteResult,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use tokio::sync::{OwnedSemaphorePermit, oneshot};
use tokio::time::Instant;

use crate::PortError;

use super::{
    Answer, Batch, Entry, Lifecycle, MAX_BATCH_ENDS, Pipeline, SegmentIo, Sent, Stage, WriterCore,
    WriterState,
};

/// A member's answer, tagged with the append it answers and the member's
/// index in the genesis.
type Reply = BoxFuture<'static, (u64, usize, Answer)>;

impl Entry {
    pub(super) fn new(
        at: Lsn,
        last: Lsn,
        previous: Digest32,
        chain: Digest32,
        batch: Option<Batch>,
        reply: oneshot::Sender<WriteResult<Appended>>,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            id: 0,
            at,
            last,
            previous,
            chain,
            stage: Stage::Staged(batch),
            reply,
            _permit: permit,
        }
    }
}

impl Pipeline {
    pub(super) fn new(members: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            next_id: 0,
            failed: None,
            running: false,
            members,
        }
    }

    /// Queues a claimed append and returns whether it starts a worker.
    pub(super) fn stage(&mut self, mut entry: Entry) -> bool {
        entry.id = self.next_id;
        self.next_id += 1;
        self.entries.push_back(entry);
        !std::mem::replace(&mut self.running, true)
    }

    /// Starts a dispatch round: every staged entry now waits on the head
    /// read about to begin. False if none is staged.
    fn begin_round(&mut self) -> bool {
        let mut any = false;
        for entry in &mut self.entries {
            if let Stage::Staged(batch) = &mut entry.stage {
                entry.stage = Stage::Checking(batch.take());
                any = true;
            }
        }
        any
    }

    /// Fails every entry not yet sent with `refusal`, definitely: none of
    /// them left the process. Returns where the first of them was claimed.
    fn fail_unsent(&mut self, refusal: &Refusal) -> Option<(Lsn, Digest32)> {
        let mut first = None;
        for entry in &mut self.entries {
            if matches!(entry.stage, Stage::Staged(_) | Stage::Checking(_)) {
                first.get_or_insert((entry.at, entry.previous));
                entry.stage = Stage::Decided(Err(refusal.clone().into()));
            }
        }
        first
    }

    /// The undecided sent batch with `id`, and its last position.
    fn open(&mut self, id: u64) -> Option<(&mut Sent, Lsn)> {
        let front = self.entries.front()?.id;
        let entry = self
            .entries
            .get_mut(usize::try_from(id.checked_sub(front)?).ok()?)?;
        match &mut entry.stage {
            Stage::Sent(Some(sent)) => Some((sent, entry.last)),
            _ => None,
        }
    }

    /// `keeper` holds this writer's records through `accepted`: it acks
    /// every undecided sent batch ending there or below.
    fn ack(&mut self, keeper: KeeperId, accepted: Lsn, witnessed_us: i64) {
        for entry in &mut self.entries {
            if let Stage::Sent(Some(sent)) = &mut entry.stage
                && entry.last <= accepted
                && !sent.acks.iter().any(|(acked, _)| *acked == keeper)
            {
                sent.acks.push((keeper, witnessed_us));
            }
        }
    }
}

impl WriterCore {
    /// Runs until all appends and replies are handled or the core stops.
    pub(super) async fn run(self: Arc<Self>, io: Arc<dyn SegmentIo>) {
        let mut replies: FuturesUnordered<Reply> = FuturesUnordered::new();
        let mut check: Fuse<BoxFuture<'static, ReadResult<()>>> = Fuse::terminated();
        let mut checking = false;
        loop {
            let begin_round = {
                let mut state = self.state.lock();
                let pipeline = &mut state.pipeline;
                if pipeline.entries.is_empty() && replies.is_empty() {
                    // Clearing this under the claim lock gives the next
                    // claim sole responsibility for starting a new worker.
                    pipeline.running = false;
                    return;
                }
                !checking && pipeline.begin_round()
            };
            if begin_round {
                checking = true;
                let (core, io) = (self.clone(), io.clone());
                let read: BoxFuture<'static, ReadResult<()>> =
                    Box::pin(async move { io.check_writer_epoch(&core.segment).await });
                check = read.fuse();
            }
            tokio::select! {
                () = self.stop.cancelled() => break,
                () = self.staged.notified() => {}
                result = &mut check, if checking => {
                    checking = false;
                    self.dispatch(result, &mut replies);
                }
                Some((id, member, answer)) = replies.next(), if !replies.is_empty() => {
                    self.answer(id, member, answer);
                }
            }
            self.settle(io.as_ref()).await;
            self.publish_commit();
        }
        self.abandon();
    }

    /// The head read of a round answered `result`. If it named this segment
    /// and the writer is still live or degraded, sends the round's batches
    /// in position order; else fails every unsent batch definitely.
    fn dispatch(self: &Arc<Self>, result: ReadResult<()>, replies: &mut FuturesUnordered<Reply>) {
        let mut state = self.state.lock();
        let WriterState {
            next,
            chain,
            commit,
            lifecycle,
            ends,
            pipeline,
            lanes,
            ..
        } = &mut *state;
        if result == Err(Refusal::Fenced) {
            lifecycle.break_with(Refusal::Fenced);
        }
        let refusal = match (&*lifecycle, result) {
            (Lifecycle::Broken(refusal, _), _) => Some(refusal.clone()),
            (Lifecycle::Released, _) => Some(Refusal::NotWriter),
            (_, Err(error)) => Some(error),
            (Lifecycle::Live(_) | Lifecycle::Degraded(_), Ok(())) => None,
        };
        let signer = match (refusal, lifecycle.secrets()) {
            (None, Some(secrets)) => secrets.signer.clone(),
            (refusal, _) => {
                // Nothing of this round, nor of any batch claimed after it,
                // left the process: each fails definitely, and the claim
                // frontier rewinds to the first of them.
                if let Some((at, previous)) =
                    pipeline.fail_unsent(&refusal.unwrap_or(Refusal::NotWriter))
                {
                    *next = at;
                    *chain = previous;
                }
                return;
            }
        };
        let now = Instant::now();
        for entry in &mut pipeline.entries {
            let Stage::Checking(batch) = &mut entry.stage else {
                continue;
            };
            let Some(Batch { records, end }) = batch.take() else {
                entry.stage = Stage::Sent(None);
                continue;
            };
            let seal = end.seal(&signer, self.segment.id, *commit);
            let sent_ends = Arc::make_mut(ends);
            if sent_ends.len() == MAX_BATCH_ENDS {
                sent_ends.pop_front();
            }
            sent_ends.push_back(end);
            let request = SegRequest::Append {
                segment: self.segment.id,
                at: entry.at,
                records,
                seal,
            };
            let id = entry.id;
            for (member, receiver) in self.post(lanes, &request).into_iter().enumerate() {
                replies.push(Box::pin(async move {
                    (
                        id,
                        member,
                        receiver.await.unwrap_or(Err(PortError::Unreachable)),
                    )
                }));
            }
            entry.stage = Stage::Sent(Some(Sent {
                sent_at: now,
                seal,
                answers: vec![None; pipeline.members],
                acks: Vec::new(),
            }));
        }
    }

    /// Member `member` answered the append `id`.
    fn answer(&self, id: u64, member: usize, answer: Answer) {
        let keeper = self.segment.genesis.members[member].keeper;
        let mut state = self.state.lock();
        let WriterState {
            lifecycle,
            pipeline,
            ..
        } = &mut *state;
        let open = pipeline.open(id).map(|(_, last)| last);
        let Some(last) = open else {
            // Decided already (committed, or failed after an earlier one):
            // the answer can still fence, expire or degrade the writer.
            drop(state);
            self.heed(&answer);
            return;
        };
        if let Some(law::Break::Degraded) = law::break_on(member_answer(&answer, last)) {
            lifecycle.degrade();
        }
        if let Ok(SegReply::Accepted {
            accepted,
            witnessed_us,
        }) = &answer
        {
            pipeline.ack(keeper, *accepted, *witnessed_us);
        }
        if let Some((sent, _)) = pipeline.open(id) {
            sent.answers[member] = Some(answer);
        }
    }

    /// Decides and delivers what it can, front to back (module docs). Only
    /// a classification without a quorum awaits, for the head chain.
    async fn settle(&self, io: &dyn SegmentIo) {
        loop {
            let Some((seal, answers, last)) = self.advance(io) else {
                return;
            };
            let error = self.classify(io, &seal, &answers, last).await;
            let mut state = self.state.lock();
            let pipeline = &mut state.pipeline;
            if let Some(front) = pipeline.entries.front_mut() {
                front.stage = Stage::Decided(Err(error.clone()));
            }
            pipeline.failed = Some(error);
        }
    }

    /// The synchronous part of `settle`: delivers decided entries at the
    /// front and decides the front sent batch when it can. Returns the
    /// front batch's seal, answers and last position when it needs
    /// classifying.
    fn advance(&self, io: &dyn SegmentIo) -> Option<(BatchSeal, Vec<Answer>, Lsn)> {
        let mut state = self.state.lock();
        let WriterState {
            commit,
            lifecycle,
            pipeline,
            ..
        } = &mut *state;
        loop {
            let Pipeline {
                entries, failed, ..
            } = &mut *pipeline;
            if matches!(entries.front()?.stage, Stage::Decided(_)) {
                if let Some(Entry {
                    stage: Stage::Decided(outcome),
                    reply,
                    ..
                }) = entries.pop_front()
                {
                    // Its permit returns to `pipeline_depth` here.
                    let _ = reply.send(outcome);
                }
                continue;
            }
            let front = entries.front_mut()?;
            let outcome = match &front.stage {
                Stage::Staged(_) | Stage::Checking(_) | Stage::Decided(_) => return None,
                Stage::Sent(_) if failed.is_some() => Err(failed.as_ref().map_or_else(
                    || WriteError::unknown(UnknownCause::Append),
                    WriteError::for_later_append,
                )),
                Stage::Sent(None) => Ok(Appended {
                    end: front.last,
                    chain: front.chain,
                    witnessed: TimeWitness::default(),
                }),
                Stage::Sent(Some(sent)) if sent.acks.len() >= QUORUM => {
                    // A quorum holds the batch, and every earlier one is
                    // committed (they were decided first). A member that
                    // answered a fence or an expiry still breaks the writer.
                    let answered = || sent.answers.iter().flatten();
                    if answered().any(|answer| {
                        law::break_on(member_answer(answer, front.last)) == Some(law::Break::Fenced)
                    }) {
                        lifecycle.break_with(Refusal::Fenced);
                    } else if answered().any(|answer| {
                        matches!(
                            answer,
                            Ok(SegReply::Refused(
                                SegRefusal::Expired | SegRefusal::NotFound
                            ))
                        )
                    }) {
                        lifecycle.break_with(Refusal::Expired);
                    }
                    // S3: the acks' keeper time is the node's reusable time too.
                    io.note_acks(&sent.acks, sent.sent_at);
                    *commit = (*commit).max(front.last);
                    Ok(appended(front.last, front.chain, sent.acks.clone()))
                }
                Stage::Sent(Some(sent)) => {
                    if sent.answers.iter().any(Option::is_none) {
                        return None;
                    }
                    let answers = sent.answers.iter().flatten().cloned().collect();
                    return Some((sent.seal, answers, front.last));
                }
            };
            front.stage = Stage::Decided(outcome);
        }
    }

    /// The core stopped: fails every unsent append definitely with the
    /// writer's refusal, settles every sent undecided one as unknown (or as
    /// the propagated failure), and delivers them all in position order.
    fn abandon(&self) {
        let mut state = self.state.lock();
        let refusal = match &state.lifecycle {
            Lifecycle::Broken(refusal, _) => refusal.clone(),
            _ => Refusal::NotWriter,
        };
        let pipeline = &mut state.pipeline;
        let mut failed = pipeline.failed.clone();
        for entry in &mut pipeline.entries {
            let outcome = match &entry.stage {
                Stage::Decided(_) => continue,
                Stage::Staged(_) | Stage::Checking(_) => Err(refusal.clone().into()),
                Stage::Sent(_) if failed.is_some() => Err(failed
                    .as_ref()
                    .map_or_else(|| refusal.clone().into(), WriteError::for_later_append)),
                Stage::Sent(None) => Ok(Appended {
                    end: entry.last,
                    chain: entry.chain,
                    witnessed: TimeWitness::default(),
                }),
                Stage::Sent(Some(_)) => {
                    let error = WriteError::unknown(UnknownCause::Append);
                    failed = Some(error.clone());
                    Err(error)
                }
            };
            entry.stage = Stage::Decided(outcome);
        }
        while let Some(Entry { stage, reply, .. }) = pipeline.entries.pop_front() {
            if let Stage::Decided(outcome) = stage {
                let _ = reply.send(outcome);
            }
        }
    }
}

/// A committed append: its batch `(.., last]`, the chain at `last`, and
/// the keeper times of the members that acknowledged it.
fn appended(last: Lsn, chain: Digest32, acks: Vec<(KeeperId, i64)>) -> Appended {
    Appended {
        end: last,
        chain,
        witnessed: TimeWitness::of(acks),
    }
}

pub(super) fn member_answer(answer: &Answer, last: Lsn) -> law::MemberAnswer {
    match answer {
        Ok(SegReply::Accepted { accepted, .. }) if *accepted >= last => law::MemberAnswer::Accepted,
        Ok(SegReply::Refused(SegRefusal::Fenced)) => law::MemberAnswer::Fenced,
        Ok(SegReply::Refused(SegRefusal::NotFound)) => law::MemberAnswer::NotFound,
        Ok(SegReply::Refused(SegRefusal::Expired)) => law::MemberAnswer::Expired,
        // HEADS-v1, "Equivocation reaches the writer": another holder of the
        // writer key signed a disagreeing seal. The writer breaks as if
        // fenced (its capability is compromised: later sends refuse
        // `Fenced`); `WriterCore::classify` reports the equivocation itself.
        Ok(SegReply::Refused(SegRefusal::Equivocated { .. })) => law::MemberAnswer::Fenced,
        _ => law::MemberAnswer::Other,
    }
}

#[cfg(test)]
mod tests {
    use logkeeper_contract::{SegmentId, Signer};
    use tokio::sync::Semaphore;

    use super::*;

    fn entry(at: u64, len: u64) -> (Entry, oneshot::Receiver<WriteResult<Appended>>) {
        let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let (reply, receiver) = oneshot::channel();
        let entry = Entry::new(
            Lsn(at),
            Lsn(at + len - 1),
            [at as u8; 32],
            [(at + len) as u8; 32],
            None,
            reply,
            permit,
        );
        (entry, receiver)
    }

    /// An ack covers every undecided sent batch through the acked
    /// position, never one above it; a failed head read fails every unsent
    /// entry and rewinds to the first of them.
    #[test]
    fn acks_cover_the_sent_prefix_and_unsent_entries_fail_and_rewind() {
        let mut pipeline = Pipeline::new(3);
        let mut receivers = Vec::new();
        for at in [1, 3, 5] {
            let (entry, receiver) = entry(at, 2);
            pipeline.stage(entry);
            receivers.push(receiver);
        }
        assert!(pipeline.begin_round());
        assert!(
            !pipeline.begin_round(),
            "a round takes each staged entry once"
        );
        let seal = super::super::sign_seal(
            &Signer::from_seed(&[1; 32]),
            SegmentId(1),
            Lsn(2),
            Lsn(0),
            [0; 32],
            [0; 32],
            [0; 32],
            Lsn(0),
        );
        for entry in pipeline.entries.iter_mut().take(2) {
            entry.stage = Stage::Sent(Some(Sent {
                sent_at: Instant::now(),
                seal,
                answers: vec![None; 3],
                acks: Vec::new(),
            }));
        }
        pipeline.ack(KeeperId(7), Lsn(2), 11);
        pipeline.ack(KeeperId(8), Lsn(4), 12);
        pipeline.ack(KeeperId(8), Lsn(4), 13);
        let acked =
            |pipeline: &mut Pipeline, id| pipeline.open(id).map(|(sent, _)| sent.acks.clone());
        assert_eq!(
            acked(&mut pipeline, 0),
            Some(vec![(KeeperId(7), 11), (KeeperId(8), 12)])
        );
        assert_eq!(acked(&mut pipeline, 1), Some(vec![(KeeperId(8), 12)]));
        assert_eq!(
            acked(&mut pipeline, 2),
            None,
            "the third entry was not sent"
        );
        assert_eq!(
            pipeline.fail_unsent(&Refusal::Unreachable),
            Some((Lsn(5), [5; 32]))
        );
        assert!(matches!(
            pipeline.entries[2].stage,
            Stage::Decided(Err(WriteError::Definite(Refusal::Unreachable)))
        ));
        assert!(pipeline.open(0).is_some() && pipeline.open(1).is_some());
        assert_eq!(
            pipeline.fail_unsent(&Refusal::Unreachable),
            None,
            "sent entries are never failed unsent"
        );
    }
}
