//! [`FaultJournal`]: scripted faults at chosen journal calls (H6).

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::{
    BoxFuture, Epoch, Genesis, Journal, JournalError, Lsn, Page, Result, StreamId,
};
use journal_history::{Anchor, Archive, Consistency, Cut, History, Inclusion, Survivor};
use parking_lot::Mutex;
use tokio::sync::oneshot;

/// A journal verb.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Call {
    Create,
    Seal,
    Append,
    Read,
    Head,
    Trim,
    Delete,
}

/// What a faulted call does instead of, or after, reaching the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Wait, then issue the call.
    Delay(Duration),
    /// Return `Unavailable` without issuing the call.
    Unavailable,
    /// Issue the call, then return `Unavailable` whatever happened: the
    /// outcome of a mutation becomes unknown to the caller.
    DropReply,
    /// Return `Fenced { current }` without issuing the call.
    Fenced { current: Epoch },
    /// Return `Conflict { head }` without issuing the call.
    Conflict { head: Lsn },
    /// `head()` returns this position, which may regress, without issuing
    /// the call. Only meaningful at a `Head` call.
    Head(Lsn),
}

/// Wraps a journal and injects faults at chosen calls. It replaces RTDB's
/// `rtdb_logkeeper::simulation::FaultJournal`, and forwards [`History`]
/// unchanged when the wrapped journal serves it.
pub struct FaultJournal<J: ?Sized> {
    journal: Arc<J>,
    state: Mutex<State>,
}

/// A pending one-shot gate on an exact append's reply.
pub struct AppendReplyGate(oneshot::Receiver<PausedAppendReply>);

impl AppendReplyGate {
    /// Waits until the underlying journal has returned. An error means that
    /// the matching append or its wrapper was dropped before reaching the gate.
    pub async fn reached(self) -> std::result::Result<PausedAppendReply, oneshot::error::RecvError> {
        self.0.await
    }
}

/// The real append result before it is delivered to the caller. Dropping this
/// handle releases the reply unchanged, as does dropping the pending gate.
pub struct PausedAppendReply {
    result: Result<Lsn>,
    decision: oneshot::Sender<AppendReplyDelivery>,
}

impl PausedAppendReply {
    pub fn result(&self) -> &Result<Lsn> {
        &self.result
    }

    /// Releases the real reply. Returns whether the caller was still waiting.
    pub fn deliver(self) -> bool {
        self.decision.send(AppendReplyDelivery::Deliver).is_ok()
    }

    /// Resolves the caller with `Unavailable`, without changing the journal.
    /// Returns whether the caller was still waiting.
    pub fn drop_reply(self) -> bool {
        self.decision.send(AppendReplyDelivery::Drop).is_ok()
    }
}

enum AppendReplyDelivery {
    Deliver,
    Drop,
}

#[derive(Default)]
struct State {
    /// For each verb, faults by the call count at which they fire.
    planned: BTreeMap<(Call, u64), Fault>,
    calls: BTreeMap<Call, u64>,
    append_replies: BTreeMap<(StreamId, Epoch, Lsn), oneshot::Sender<PausedAppendReply>>,
}

impl<J: ?Sized> FaultJournal<J> {
    pub fn new(journal: Arc<J>) -> Self {
        Self {
            journal,
            state: Mutex::default(),
        }
    }

    /// The wrapped journal.
    pub fn inner(&self) -> &Arc<J> {
        &self.journal
    }

    /// Fault the next `call`.
    pub fn inject(&self, call: Call, fault: Fault) {
        self.inject_at(call, 1, fault);
    }

    /// Fault the `nth` next `call`, counting from 1.
    pub fn inject_at(&self, call: Call, nth: u64, fault: Fault) {
        assert!(nth > 0, "calls count from 1");
        let mut state = self.state.lock();
        let at = state.calls.get(&call).copied().unwrap_or(0) + nth;
        state.planned.insert((call, at), fault);
    }

    /// Pauses the reply to the first issued append at `stream`, `epoch`, and
    /// `at`. Arms before starting the call. A synthetic refusal that skips
    /// the underlying journal does not consume this gate.
    pub fn gate_append_reply(&self, stream: StreamId, epoch: Epoch, at: Lsn) -> AppendReplyGate {
        let (ready, reached) = oneshot::channel();
        let mut state = self.state.lock();
        state.append_replies.retain(|_, gate| !gate.is_closed());
        let entry = state.append_replies.entry((stream, epoch, at));
        let std::collections::btree_map::Entry::Vacant(entry) = entry else {
            panic!("an append reply gate is already armed at {stream:?}/{epoch:?}/{at:?}");
        };
        entry.insert(ready);
        AppendReplyGate(reached)
    }

    /// Drop every planned fault and disarm gates that have yet to be claimed.
    pub fn clear(&self) {
        let mut state = self.state.lock();
        state.planned.clear();
        state.append_replies.clear();
    }

    /// How many `call`s this wrapper has seen.
    pub fn calls(&self, call: Call) -> u64 {
        self.state.lock().calls.get(&call).copied().unwrap_or(0)
    }

    fn next(&self, call: Call) -> Option<Fault> {
        let mut state = self.state.lock();
        let count = state.calls.entry(call).or_insert(0);
        *count += 1;
        let at = *count;
        state.planned.remove(&(call, at))
    }

    async fn append_with_gate(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> Result<Lsn>
    where
        J: Journal,
    {
        let ready = self.state.lock().append_replies.remove(&(stream, epoch, at));
        let result = self.journal.append(stream, epoch, at, records).await;
        if let Some(ready) = ready {
            let (decision, delivery) = oneshot::channel();
            let paused = PausedAppendReply { result: result.clone(), decision };
            if ready.send(paused).is_ok() && matches!(delivery.await, Ok(AppendReplyDelivery::Drop)) {
                return Err(JournalError::Unavailable);
            }
        }
        result
    }

    /// Run `issue` under the fault planned for this `call`.
    async fn faulted<T>(
        &self,
        call: Call,
        issue: impl std::future::Future<Output = Result<T>>,
        head: impl FnOnce(Lsn) -> Option<T>,
    ) -> Result<T> {
        match self.next(call) {
            None => issue.await,
            Some(Fault::Delay(delay)) => {
                tokio::time::sleep(delay).await;
                issue.await
            }
            Some(Fault::Unavailable) => Err(JournalError::Unavailable),
            Some(Fault::DropReply) => {
                let _ = issue.await;
                Err(JournalError::Unavailable)
            }
            Some(Fault::Fenced { current }) => Err(JournalError::Fenced { current }),
            Some(Fault::Conflict { head }) => Err(JournalError::Conflict { head }),
            Some(Fault::Head(at)) => match head(at) {
                Some(value) => Ok(value),
                None => issue.await,
            },
        }
    }
}

impl<J: Journal + ?Sized> Journal for FaultJournal<J> {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>> {
        Box::pin(self.faulted(Call::Create, self.journal.create(genesis), |_| None))
    }

    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(self.faulted(Call::Seal, self.journal.seal(stream, epoch), |_| None))
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(self.faulted(
            Call::Append,
            self.append_with_gate(stream, epoch, at, records),
            |_| None,
        ))
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>> {
        Box::pin(self.faulted(
            Call::Read,
            self.journal.read(stream, from, max, wait),
            |_| None,
        ))
    }

    fn head(&self, stream: StreamId) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(self.faulted(Call::Head, self.journal.head(stream), Some))
    }

    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.faulted(
            Call::Trim,
            self.journal.trim(stream, epoch, through),
            |_| None,
        ))
    }

    fn delete(&self, stream: StreamId) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.faulted(Call::Delete, self.journal.delete(stream), |_| None))
    }
}

impl<J: History + ?Sized> History for FaultJournal<J> {
    fn anchor(&self) -> &Anchor {
        self.journal.anchor()
    }

    fn cut(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Cut>> {
        self.journal.cut(stream, size)
    }

    fn inclusion(&self, stream: StreamId, at: Lsn, size: Lsn) -> BoxFuture<'_, Result<Inclusion>> {
        self.journal.inclusion(stream, at, size)
    }

    fn consistency(&self, earlier: Cut, later: Cut) -> BoxFuture<'_, Result<Consistency>> {
        self.journal.consistency(earlier, later)
    }

    fn archive(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Archive>> {
        self.journal.archive(stream, size)
    }

    fn survivors(&self, stream: StreamId) -> BoxFuture<'_, Result<Vec<Survivor>>> {
        self.journal.survivors(stream)
    }

    fn salvage_read<'a>(
        &'a self,
        survivor: &'a Survivor,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, Result<Page>> {
        self.journal.salvage_read(survivor, from, max)
    }

    fn salvage_archive<'a>(&'a self, survivor: &'a Survivor) -> BoxFuture<'a, Result<Archive>> {
        self.journal.salvage_archive(survivor)
    }
}
