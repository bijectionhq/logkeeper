use super::{
    BoxFuture, Epoch, Genesis, Journal, JournalError, KeyDigest, Lsn, Mode, NodeId, Page,
    Placement, Reader, Record, Result, Scope, Stamp, StreamId, Tenure, View, storage::Storage,
};
use crate::spec::{self, Delta, Mut, Session, Stream, Value};
use std::{
    collections::HashMap,
    future::{Future, poll_fn},
    io,
    path::Path,
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Poll, Waker},
    time::Duration,
};

#[cfg(not(test))]
use std::time::Instant;
#[cfg(test)]
use tokio::time::Instant;

pub use crate::spec::Limits;

/// A reference journal sharing one in-memory state across its handles.
///
/// It keeps each virtual log as one record sequence plus its segment list:
/// `extend` starts a new segment at the head with the new placement's
/// scopes, and positions never reset. Limits come from each log's genesis.
/// It has no colder tier, so `View.archived` is the head and an append under
/// `Durability::Archived` is acknowledged as soon as it commits. It has no
/// anchor signers, so `stamp` is `Unavailable`. Claim admission measures
/// quiet from the log's last tenure activity on this process's clock.
#[derive(Clone, Default)]
pub struct MemoryJournal(Arc<Engine>);

impl MemoryJournal {
    pub fn new() -> Self {
        Self::default()
    }
}

/// A single-file reference journal sharing one durable state across its handles.
///
/// Open the file once and share the journal or its handles. The file stays
/// exclusively locked until the last handle is dropped.
#[derive(Clone)]
pub struct FileJournal(Arc<Engine>);

impl FileJournal {
    /// Recovers complete committed deltas and truncates an incomplete final frame.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let (storage, streams, generation) = Storage::open(path.as_ref())?;
        Ok(Self(Arc::new(Engine::new(streams, Some(storage), generation))))
    }
}

/// What a node certificate names, for a reference handle (CONTRACT §5).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Principal {
    /// The certificate's key digest: the tenure key of its claims.
    pub key: KeyDigest,
    /// The node id its SAN names.
    pub node: NodeId,
    pub scope: Scope,
    /// Role steward: may claim Custody tenures in its cell.
    pub steward: bool,
}

impl Principal {
    /// A node (role `node`) in `scope`.
    pub fn node(key: KeyDigest, node: NodeId, scope: Scope) -> Self {
        Self {
            key,
            node,
            scope,
            steward: false,
        }
    }

    /// A steward of `scope`'s cell.
    pub fn steward(key: KeyDigest, node: NodeId, scope: Scope) -> Self {
        Self {
            key,
            node,
            scope,
            steward: true,
        }
    }
}

macro_rules! handles {
    ($journal:ty) => {
        impl $journal {
            /// Opens a fresh session for `caller`. Admission follows each
            /// segment's `writer_scope` and `reader_scope` and the caller's
            /// role (CONTRACT §5, §10).
            pub fn handle(&self, caller: Principal) -> impl Journal + use<> {
                self.0.handle(caller)
            }

            /// Opens a read-only view for `caller`.
            pub fn reader(&self, caller: Principal) -> impl Reader + use<> {
                self.0.handle(caller)
            }
        }
    };
}

handles!(MemoryJournal);
handles!(FileJournal);

struct Engine {
    inner: Mutex<Inner>,
    generation: u64,
    restarted: Instant,
    next_session: AtomicU64,
    next_reader: AtomicU64,
}

type Wakeups = HashMap<u64, Waker>;

struct Inner {
    streams: HashMap<StreamId, Stream>,
    storage: Option<Storage>,
    failed: bool,
    activity: HashMap<StreamId, Instant>,
    readers: HashMap<StreamId, Wakeups>,
}

impl Inner {
    fn available(&self) -> Result<()> {
        if self.failed {
            return Err(JournalError::Unavailable);
        }
        Ok(())
    }

    fn stream(&self, stream: StreamId) -> &Stream {
        self.streams.get(&stream).unwrap_or(&Stream::Absent)
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new(HashMap::new(), None, 0)
    }
}

impl Engine {
    fn new(streams: HashMap<StreamId, Stream>, storage: Option<Storage>, generation: u64) -> Self {
        Self {
            inner: Mutex::new(Inner {
                streams,
                storage,
                failed: false,
                activity: HashMap::new(),
                readers: HashMap::new(),
            }),
            generation,
            restarted: Instant::now(),
            next_session: AtomicU64::new(0),
            next_reader: AtomicU64::new(0),
        }
    }

    fn handle(self: &Arc<Self>, caller: Principal) -> Handle {
        // Never wraps: a reused sequence would reuse a proposal. (The
        // `fetch_update` form is deprecated on current toolchains, and its
        // `try_update` rename is newer than the MSRV.)
        let mut sequence = self.next_session.load(Ordering::Relaxed);
        loop {
            let next = sequence
                .checked_add(1)
                .expect("reference journal exhausted session IDs");
            match self.next_session.compare_exchange_weak(
                sequence,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => sequence = current,
            }
        }
        let proposal = (u128::from(self.generation) << 64) | u128::from(sequence);
        Handle {
            engine: Arc::clone(self),
            session: Session {
                proposal,
                key: caller.key,
                node: caller.node,
                scope: caller.scope,
                steward: caller.steward,
            },
        }
    }

    fn mutate(&self, stream: StreamId, caller: &Session, mutation: &Mut) -> Result<Value> {
        let mut inner = self.inner.lock().unwrap();
        inner.available()?;
        let idle_ms = if matches!(mutation, Mut::Claim(..)) {
            let touched = inner
                .activity
                .get(&stream)
                .copied()
                .unwrap_or(self.restarted);
            let elapsed = Instant::now().saturating_duration_since(touched);
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        } else {
            0
        };
        let (value, change) =
            spec::decide_reference(inner.stream(stream), caller, mutation, idle_ms)?;

        let Some(delta) = change else {
            if matches!(mutation, Mut::Claim(..)) {
                inner.activity.insert(stream, Instant::now());
            }
            return Ok(value);
        };
        let activity = matches!(
            &delta,
            Delta::Claimed(..) | Delta::Appended(..) | Delta::Ended(..)
        );

        if let Some(storage) = &mut inner.storage
            && storage.persist(stream, &delta).is_err()
        {
            inner.failed = true;
            let readers = std::mem::take(&mut inner.readers);
            drop(inner);
            for waker in readers.into_values().flat_map(HashMap::into_values) {
                waker.wake();
            }
            return Err(JournalError::Unavailable);
        }

        assert!(spec::apply(inner.streams.entry(stream).or_default(), delta));
        if activity {
            inner.activity.insert(stream, Instant::now());
        }
        let wake = inner.readers.remove(&stream);
        drop(inner);
        for waker in wake.into_iter().flat_map(HashMap::into_values) {
            waker.wake();
        }
        Ok(value)
    }

    fn head(&self, stream: StreamId, session: &Session, mode: Mode) -> Result<View> {
        let mut inner = self.inner.lock().unwrap();
        inner.available()?;
        let view = spec::observe_head(inner.stream(stream), session, mode)?;
        if view.mine {
            inner.activity.insert(stream, Instant::now());
        }
        Ok(view)
    }

    async fn read(
        &self,
        stream: StreamId,
        session: &Session,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> Result<Page> {
        #[cfg(not(test))]
        let mut timeout = pin!(crate::timer::Sleep::new(wait));
        #[cfg(test)]
        let mut timeout = pin!(tokio::time::sleep(wait));
        let mut registration = Registration {
            engine: self,
            stream,
            id: None,
        };
        poll_fn(|cx| {
            let mut inner = self.inner.lock().unwrap();
            inner.available()?;
            let live = spec::read_start(inner.stream(stream), session, from)?;
            if live.ended().is_some() || from <= live.head() || timeout.as_mut().poll(cx).is_ready()
            {
                return Poll::Ready(Ok(live.page(from, max)));
            }

            let id = *registration
                .id
                .get_or_insert_with(|| self.next_reader.fetch_add(1, Ordering::Relaxed));
            inner
                .readers
                .entry(stream)
                .or_default()
                .insert(id, cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

struct Registration<'a> {
    engine: &'a Engine,
    stream: StreamId,
    id: Option<u64>,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id else { return };
        let mut inner = self.engine.inner.lock().unwrap();
        if let Some(readers) = inner.readers.get_mut(&self.stream) {
            readers.remove(&id);
            if readers.is_empty() {
                inner.readers.remove(&self.stream);
            }
        }
    }
}

struct Handle {
    engine: Arc<Engine>,
    session: Session,
}

impl Handle {
    fn mutate(&self, stream: StreamId, mutation: Mut) -> Result<Value> {
        self.engine.mutate(stream, &self.session, &mutation)
    }
}

impl Reader for Handle {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>> {
        Box::pin(async move { self.engine.head(stream, &self.session, mode) })
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>> {
        Box::pin(self.engine.read(stream, &self.session, from, max, wait))
    }
}

impl Journal for Handle {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>> {
        Box::pin(async move {
            let stream = genesis.stream_id();
            self.mutate(stream, Mut::Create(genesis)).map(|_| stream)
        })
    }

    fn claim(&self, stream: StreamId, epoch: Epoch, kind: Tenure) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            match self.mutate(stream, Mut::Claim(epoch, kind))? {
                Value::Position(head) => Ok(head),
                _ => unreachable!("a claim returns the head"),
            }
        })
    }

    fn release(
        &self,
        stream: StreamId,
        epoch: Epoch,
        to: Option<NodeId>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.mutate(stream, Mut::Release(epoch, to)).map(drop) })
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            match self.mutate(stream, Mut::Append(epoch, at, records))? {
                Value::Position(last) => Ok(last),
                _ => unreachable!("an append returns the last position"),
            }
        })
    }

    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.mutate(stream, Mut::Trim(epoch, through)).map(drop) })
    }

    fn end(
        &self,
        stream: StreamId,
        epoch: Epoch,
        size: Lsn,
        dispose: bool,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.mutate(stream, Mut::End(epoch, size, dispose)).map(drop) })
    }

    /// Starts a new segment at the head under the caller's tenure. The
    /// reference keeps one record sequence, so only the admission scopes and
    /// the epoch floor of the tail change.
    fn extend(&self, stream: StreamId, epoch: Epoch, to: Placement) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            match self.mutate(stream, Mut::Extend(epoch, to))? {
                Value::Position(head) => Ok(head),
                _ => unreachable!("an extend returns the head"),
            }
        })
    }

    fn stamp(&self, _challenge: [u8; 32]) -> BoxFuture<'_, Result<Stamp>> {
        Box::pin(async { Err(JournalError::Unavailable) })
    }
}
