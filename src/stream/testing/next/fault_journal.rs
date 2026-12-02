//! Scripted faults at the next journal contract boundary.

use std::{collections::HashMap, future::Future, sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::next::{
    BoxFuture, Epoch, Genesis, Guard, Journal, JournalError, Lsn, Mode, Page, Reader, Result,
    StreamId, Tenure, View,
};
use parking_lot::Mutex;

/// A next journal call. The two head modes have independent fault scripts.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Call {
    Create,
    Seal,
    Append,
    Read,
    Head(Mode),
    Trim,
    End,
}

/// The treatment of one scripted call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Fault {
    /// Delay invocation of the wrapped journal.
    Delay(Duration),
    /// Skip the call and report an unknown outcome.
    Unavailable,
    /// Issue the call, then discard its reply and report an unknown outcome.
    DropReply,
    Fenced {
        current: Epoch,
        tenure: Tenure,
    },
    Conflict {
        head: Lsn,
    },
    Ended {
        size: Lsn,
    },
    Unauthorized,
    Full,
    TooLarge {
        max: usize,
    },
    /// Return a synthetic view without calling the wrapped reader.
    Head(View),
}

/// Wraps a next journal or a reader with faults at specified call counts.
pub struct FaultJournal<J: ?Sized> {
    journal: Arc<J>,
    script: Mutex<Script>,
}

#[derive(Default)]
struct Script {
    planned: HashMap<(Call, u64), Fault>,
    calls: HashMap<Call, u64>,
}

impl<J: ?Sized> FaultJournal<J> {
    pub fn new(journal: Arc<J>) -> Self {
        Self {
            journal,
            script: Mutex::default(),
        }
    }

    pub fn inner(&self) -> &Arc<J> {
        &self.journal
    }

    /// Fault the next matching call.
    pub fn inject(&self, call: Call, fault: Fault) {
        self.inject_at(call, 1, fault);
    }

    /// Fault the `nth` next matching call, counting from one.
    pub fn inject_at(&self, call: Call, nth: u64, fault: Fault) {
        assert!(nth > 0, "calls count from one");
        assert!(
            !matches!(fault, Fault::Head(_)) || matches!(call, Call::Head(_)),
            "a synthetic view requires a head call"
        );
        let mut script = self.script.lock();
        let previous = script.calls.get(&call).copied().unwrap_or(0);
        let at = previous.checked_add(nth).expect("call count overflow");
        script.planned.insert((call, at), fault);
    }

    /// Remove outstanding faults.
    pub fn clear(&self) {
        self.script.lock().planned.clear();
    }

    pub fn calls(&self, call: Call) -> u64 {
        self.script.lock().calls.get(&call).copied().unwrap_or(0)
    }

    fn next_fault(&self, call: Call) -> Option<Fault> {
        let mut script = self.script.lock();
        let count = script.calls.entry(call).or_default();
        *count += 1;
        let at = *count;
        script.planned.remove(&(call, at))
    }

    async fn faulted<T, F: Future<Output = Result<T>>>(
        &self,
        call: Call,
        issue: impl FnOnce() -> F,
        synthetic_view: fn(View) -> Result<T>,
    ) -> Result<T> {
        match self.next_fault(call) {
            None => issue().await,
            Some(Fault::Delay(duration)) => {
                tokio::time::sleep(duration).await;
                issue().await
            }
            Some(Fault::DropReply) => {
                let _ = issue().await;
                Err(JournalError::Unavailable)
            }
            Some(Fault::Unavailable) => Err(JournalError::Unavailable),
            Some(Fault::Fenced { current, tenure }) => {
                Err(JournalError::Fenced { current, tenure })
            }
            Some(Fault::Conflict { head }) => Err(JournalError::Conflict { head }),
            Some(Fault::Ended { size }) => Err(JournalError::Ended { size }),
            Some(Fault::Unauthorized) => Err(JournalError::Unauthorized),
            Some(Fault::Full) => Err(JournalError::Full),
            Some(Fault::TooLarge { max }) => Err(JournalError::TooLarge { max }),
            Some(Fault::Head(view)) => synthetic_view(view),
        }
    }

    async fn invoke<T, F: Future<Output = Result<T>>>(
        &self,
        call: Call,
        issue: impl FnOnce() -> F,
    ) -> Result<T> {
        self.faulted(call, issue, |_| unreachable!("head-only fault"))
            .await
    }
}

impl<J: Reader + ?Sized> Reader for FaultJournal<J> {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>> {
        Box::pin(self.faulted(
            Call::Head(mode),
            move || self.journal.head(stream, mode),
            Ok,
        ))
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>> {
        Box::pin(self.invoke(Call::Read, move || {
            self.journal.read(stream, from, max, wait)
        }))
    }
}

impl<J: Journal + ?Sized> Journal for FaultJournal<J> {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>> {
        Box::pin(self.invoke(Call::Create, move || self.journal.create(genesis)))
    }

    fn seal(&self, stream: StreamId, epoch: Epoch, guard: Guard) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(self.invoke(Call::Seal, move || self.journal.seal(stream, epoch, guard)))
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(self.invoke(Call::Append, move || {
            self.journal.append(stream, epoch, at, records)
        }))
    }

    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.invoke(Call::Trim, move || {
            self.journal.trim(stream, epoch, through)
        }))
    }

    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.invoke(Call::End, move || self.journal.end(stream, epoch, size)))
    }
}

#[cfg(test)]
pub(in crate::stream::testing) async fn assert_scripted_faults() {
    use journal_contract::next::{Identity, MemoryJournal};

    let memory = MemoryJournal::default();
    let journal = Arc::new(memory.handle(Identity::from_static("urn:logkeeper:client:fault")));
    let faulted = FaultJournal::new(journal.clone());
    let stream = journal
        .create(Genesis::new(Bytes::from_static(b"h6")))
        .await
        .unwrap();
    let epoch = Epoch(1);
    assert_eq!(journal.seal(stream, epoch, Guard::None).await, Ok(Lsn(0)));

    let delay = Duration::from_secs(2);
    faulted.inject(Call::Append, Fault::Delay(delay));
    let records = || vec![Bytes::from_static(b"record")];
    let append = faulted.append(stream, epoch, Lsn(1), records());
    tokio::pin!(append);
    assert!(futures::poll!(&mut append).is_pending());
    assert_eq!(
        journal.head(stream, Mode::Acknowledged).await.unwrap().head,
        Lsn(0)
    );
    tokio::time::advance(delay).await;
    assert_eq!(append.await, Ok(Lsn(1)));

    faulted.inject(Call::Append, Fault::DropReply);
    assert_eq!(
        faulted.append(stream, epoch, Lsn(2), records()).await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        journal.head(stream, Mode::Acknowledged).await.unwrap().head,
        Lsn(2)
    );

    for (fault, error) in [
        (Fault::Unavailable, JournalError::Unavailable),
        (
            Fault::Fenced {
                current: Epoch(9),
                tenure: Tenure::Custody,
            },
            JournalError::Fenced {
                current: Epoch(9),
                tenure: Tenure::Custody,
            },
        ),
        (
            Fault::Conflict { head: Lsn(2) },
            JournalError::Conflict { head: Lsn(2) },
        ),
        (
            Fault::Ended { size: Lsn(2) },
            JournalError::Ended { size: Lsn(2) },
        ),
        (Fault::Unauthorized, JournalError::Unauthorized),
        (Fault::Full, JournalError::Full),
        (
            Fault::TooLarge { max: 1 },
            JournalError::TooLarge { max: 1 },
        ),
    ] {
        faulted.inject(Call::Append, fault);
        assert_eq!(
            faulted.append(stream, epoch, Lsn(3), records()).await,
            Err(error)
        );
    }
    let current = journal.head(stream, Mode::Acknowledged).await.unwrap();
    assert_eq!(current.head, Lsn(2));
    let regressed = View {
        head: Lsn(1),
        retained_bytes: None,
        ..current.clone()
    };
    let head = Call::Head(Mode::Acknowledged);
    faulted.inject_at(head, 2, Fault::Head(regressed.clone()));
    assert_eq!(
        faulted.head(stream, Mode::Acknowledged).await,
        Ok(current.clone())
    );
    assert_eq!(
        faulted.head(stream, Mode::Linearizable).await.unwrap().head,
        Lsn(2)
    );
    assert_eq!(
        faulted.head(stream, Mode::Acknowledged).await,
        Ok(regressed)
    );
    assert_eq!(faulted.head(stream, Mode::Acknowledged).await, Ok(current));
    assert_eq!(faulted.calls(head), 3);
    assert_eq!(faulted.calls(Call::Head(Mode::Linearizable)), 1);
}
