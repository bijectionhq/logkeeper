//! [`FaultJournal`]: scripted faults at chosen journal calls (H6).

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::{
    BoxFuture, Epoch, Genesis, Journal, JournalError, Lsn, Page, Result, StreamId,
};
use journal_history::{Anchor, Archive, Consistency, Cut, History, Inclusion, KeeperRef, Survivor};
use parking_lot::Mutex;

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

#[derive(Default)]
struct State {
    /// For each verb, faults by the call count at which they fire.
    planned: BTreeMap<(Call, u64), Fault>,
    calls: BTreeMap<Call, u64>,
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

    /// Drop every planned fault.
    pub fn clear(&self) {
        self.state.lock().planned.clear();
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
            self.journal.append(stream, epoch, at, records),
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

    fn salvage_read(
        &self,
        stream: StreamId,
        keeper: KeeperRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'_, Result<Page>> {
        self.journal.salvage_read(stream, keeper, from, max)
    }

    fn salvage_archive(
        &self,
        stream: StreamId,
        keeper: KeeperRef,
    ) -> BoxFuture<'_, Result<Archive>> {
        self.journal.salvage_archive(stream, keeper)
    }
}
