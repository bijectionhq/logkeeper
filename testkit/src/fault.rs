//! A fault decorator over any log: [`FaultLog`] wraps an implementation of
//! the role traits and fails chosen calls once each, so a consumer's tests
//! drive its error paths without a keeper fault model.
//!
//! - [`FaultLog::inject`] queues a [`WriteError`] for the next call of one
//!   [`LogCall`] kind. Several faults of one kind answer in injection order,
//!   one call each; a call with no queued fault reaches the inner log.
//! - A faulted call never reaches the inner log: nothing it was asked to do
//!   takes effect, even when the injected error is `WriteError::Unknown` (an
//!   unknown outcome whose truth is "not applied"). A test that needs an
//!   unknown outcome that did apply uses the reference world's hooks instead.
//! - Read calls ([`HeadReads`], [`SegmentReads`], [`Clock::witness`], [`Writer::checkpoint`],
//!   [`Writer::committed_seal`]) answer a [`Refusal`]: `Definite(r)` answers
//!   `r`; `Unknown(_)` answers [`Refusal::Unreachable`], the refusal a real
//!   read gives when no quorum answered (a read has no unknown outcome).
//! - Write calls ([`Heads`], [`Maintenance::fence`],
//!   [`Maintenance::drop_segment`], [`Writer::send`] and so `append`,
//!   [`Writer::reseal`]) answer the injected [`WriteError`] as given. A
//!   faulted send's `Pending` is ready at once with the fault.
//! - A wrapped writer keeps the pipeline rule (API-v1 §5.4) after an
//!   `Append` fault at `at`: a later send above `at` fails as
//!   [`WriteError::for_later_append`] of the fault without reaching the inner
//!   log, until a send at or below `at` re-establishes the position.
//! - Every writer handed out through `Sealed::Hot` (and every writer a
//!   wrapped writer's `reseal` returns) is wrapped, so `Append`,
//!   `Checkpoint`, `CommittedSeal` and `Reseal` faults reach `Writer` calls.
//!   A faulted `reseal` hands the writer back (still wrapped) for a
//!   `Definite` fault, as a real reseal refused before any fence request was
//!   sent does, and drops it for an `Unknown` one, as a real reseal whose
//!   fence may have been sent does.
//! - An injected `Append` fault that reports equivocation
//!   (`Definite(Refusal::Equivocated { .. })` or
//!   `Unknown(UnknownCause::Equivocated { .. })`) compromises that wrapped
//!   writer, as a real one: its later appends are `Definite(Fenced)` without
//!   reaching the inner log, and its `needs_reseal()` is true.
//! - `Maintenance::trim`, `Writer::segment` and `Writer::needs_reseal` have
//!   no [`LogCall`] and always reach the inner log. [`HeadReads::feed`] calls
//!   [`logkeeper_contract::feed_via`] with both decorated ports, so
//!   `Head`, `Predecessor` and `Read` faults reach a feed's inner calls.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use bytes::Bytes;
use parking_lot::Mutex;

use logkeeper_contract::{
    AdvanceStream, FeedKeyRange, OwnerCursor, OwnerPage, Appended, BatchSeal, Birth, BoxFuture, Checkpoint, Clock, DbRef, Digest32, FenceCertificate, Feed, Fresh,
    Head, HeadReads, HeadVersion, Heads, KeeperId, Lsn, Maintenance, Member, Next, Page, Pending, PlainBatch, PoolFeed, Query, ReadResult, SegmentReads,
    Record, RecoveryBound, Refusal, ResealFailed, RetireUnborn, RetireUnbornOutcome, Scope, Sealed, SegmentId, SegmentRef, UnknownCause,
    Versioned, Witnessed, WriteError, WriteResult, Writer, feed_via,
};

/// One kind of log call a [`FaultLog`] can fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LogCall {
    /// [`HeadReads::head`].
    Head,
    /// [`Heads::birth`].
    Birth,
    /// [`Heads::seal`].
    Seal,
    /// [`Heads::set_annex`].
    SetAnnex,
    /// [`Writer::send`] (and so `append`) of a wrapped writer.
    Append,
    /// [`SegmentReads::query`].
    Query,
    /// [`HeadReads::fresh`].
    Fresh,
    /// [`SegmentReads::predecessor`].
    Predecessor,
    /// [`SegmentReads::genesis`].
    Genesis,
    /// [`SegmentReads::read`].
    Read,
    /// [`Maintenance::fence`].
    Fence,
    /// [`Writer::checkpoint`] of a wrapped writer.
    Checkpoint,
    /// [`Writer::committed_seal`] of a wrapped writer.
    CommittedSeal,
    /// [`Maintenance::drop_segment`].
    DropSegment,
    /// [`Clock::witness`].
    Witness,
    /// [`Writer::reseal`] of a wrapped writer.
    Reseal,
    /// [`PoolFeed::advances`].
    Advances,
}

/// The queued faults, shared by a [`FaultLog`] and every writer it wraps.
#[derive(Default)]
struct Faults {
    queued: Mutex<HashMap<LogCall, VecDeque<WriteError>>>,
}

impl Faults {
    fn push(&self, call: LogCall, error: WriteError) {
        self.queued.lock().entry(call).or_default().push_back(error);
    }

    /// The next fault of `call`, consumed.
    fn take(&self, call: LogCall) -> Option<WriteError> {
        self.queued.lock().get_mut(&call)?.pop_front()
    }

    /// The next fault of `call` as a read's refusal.
    fn take_refusal(&self, call: LogCall) -> Option<Refusal> {
        self.take(call).map(as_refusal)
    }

    fn pending(&self, call: LogCall) -> usize {
        self.queued.lock().get(&call).map_or(0, VecDeque::len)
    }
}

/// A read's refusal for an injected [`WriteError`]: `Definite(r)` is `r`;
/// `Unknown(_)` is [`Refusal::Unreachable`] (no quorum answered the read).
fn as_refusal(error: WriteError) -> Refusal {
    match error {
        WriteError::Definite(refusal) => refusal,
        WriteError::Unknown(_) => Refusal::Unreachable,
    }
}

/// A log whose calls fail on demand (see the module docs for the rules).
pub struct FaultLog<L> {
    inner: L,
    faults: Arc<Faults>,
}

impl<L> FaultLog<L> {
    /// `inner`, with no fault queued.
    pub fn new(inner: L) -> Self {
        Self {
            inner,
            faults: Arc::default(),
        }
    }

    /// Fails the next `call` once with `error` (after any fault of the same
    /// kind queued before it).
    pub fn inject(&self, call: LogCall, error: WriteError) {
        self.faults.push(call, error);
    }

    /// How many faults of `call` are still queued.
    pub fn pending(&self, call: LogCall) -> usize {
        self.faults.pending(call)
    }

    /// The wrapped log (calls on it bypass the faults).
    pub fn inner(&self) -> &L {
        &self.inner
    }
}

impl<L: Heads> Heads for FaultLog<L> {
    fn birth<'a>(&'a self, db: &'a DbRef, birth: Birth) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        let fault = self.faults.take(LogCall::Birth);
        Box::pin(async move {
            if let Some(error) = fault {
                return Err(error);
            }
            self.inner.birth(db, birth).await
        })
    }

    fn retire_unborn(&self, order: RetireUnborn) -> BoxFuture<'_, WriteResult<RetireUnbornOutcome>> {
        let fault = self.faults.take(LogCall::Birth);
        Box::pin(async move {
            if let Some(error) = fault {
                return Err(error);
            }
            self.inner.retire_unborn(order).await
        })
    }

    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, WriteResult<Sealed>> {
        let fault = self.faults.take(LogCall::Seal);
        Box::pin(async move {
            if let Some(error) = fault {
                return Err(error);
            }
            let sealed = self.inner.seal(db, expected, next).await?;
            Ok(wrap_sealed(sealed, &self.faults))
        })
    }

    fn set_annex<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        annex: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        let fault = self.faults.take(LogCall::SetAnnex);
        Box::pin(async move {
            if let Some(error) = fault {
                return Err(error);
            }
            self.inner.set_annex(db, expected, annex).await
        })
    }
}

impl<L: crate::TakeOver> crate::TakeOver for FaultLog<L> {
    /// A queued [`LogCall::Seal`] fault fails the take-over once (it ends
    /// the source head by a seal); its writer is wrapped as `seal`'s.
    fn take_over<'a>(
        &'a self,
        source: &'a DbRef,
        expected: HeadVersion,
    ) -> BoxFuture<'a, WriteResult<Sealed>> {
        let fault = self.faults.take(LogCall::Seal);
        Box::pin(async move {
            if let Some(error) = fault {
                return Err(error);
            }
            let sealed = self.inner.take_over(source, expected).await?;
            Ok(wrap_sealed(sealed, &self.faults))
        })
    }
}

fn wrap_sealed(sealed: Sealed, faults: &Arc<Faults>) -> Sealed {
    match sealed {
        Sealed::Hot { head, writer } => Sealed::Hot {
            head,
            writer: FaultWriter::wrap(writer, faults.clone()),
        },
        settled @ Sealed::Settled(_) => settled,
    }
}

impl<L: HeadReads + SegmentReads> HeadReads for FaultLog<L> {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        let fault = self.faults.take_refusal(LogCall::Head);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.head(db).await
        })
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>> {
        let fault = self.faults.take_refusal(LogCall::Fresh);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.fresh(db).await
        })
    }

    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Feed>> {
        Box::pin(feed_via(self, self, db, from, max))
    }
}

impl<L: SegmentReads> SegmentReads for FaultLog<L> {
    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>> {
        let fault = self.faults.take_refusal(LogCall::Query);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.query(segment).await
        })
    }

    fn read<'a>(&'a self, segment: &'a SegmentRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Page>> {
        let fault = self.faults.take_refusal(LogCall::Read);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.read(segment, from, max).await
        })
    }

    fn predecessor<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>> {
        let fault = self.faults.take_refusal(LogCall::Predecessor);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.predecessor(segment).await
        })
    }

    fn genesis<'a>(&'a self, segment: SegmentId, members: &'a [Member]) -> BoxFuture<'a, ReadResult<SegmentRef>> {
        let fault = self.faults.take_refusal(LogCall::Genesis);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.genesis(segment, members).await
        })
    }

    /// HEADS-v1: faulted as [`LogCall::Query`] (one query round).
    fn latest_seal<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<BatchSeal>>> {
        let fault = self.faults.take_refusal(LogCall::Query);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.latest_seal(segment).await
        })
    }

    /// HEADS-v1: faulted as [`LogCall::Read`] (one keeper read).
    fn seals_after<'a>(
        &'a self,
        segment: &'a SegmentRef,
        after: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Vec<BatchSeal>>> {
        let fault = self.faults.take_refusal(LogCall::Read);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.seals_after(segment, after, max).await
        })
    }

    /// HEADS-v1: faulted as [`LogCall::Read`] (one keeper read).
    fn plain_batch<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<PlainBatch>> {
        let fault = self.faults.take_refusal(LogCall::Read);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.plain_batch(segment, at).await
        })
    }

    fn seal_holding<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<BatchSeal>> {
        let fault = self.faults.take_refusal(LogCall::Read);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.seal_holding(segment, at).await
        })
    }

    /// EQUIV-RECOVER: faulted as [`LogCall::Read`].
    fn recovery_bound<'a>(
        &'a self,
        segment: &'a SegmentRef,
        held: &'a BatchSeal,
    ) -> BoxFuture<'a, ReadResult<RecoveryBound>> {
        let fault = self.faults.take_refusal(LogCall::Read);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.recovery_bound(segment, held).await
        })
    }
}

impl<L: PoolFeed> PoolFeed for FaultLog<L> {
    fn advances<'a>(
        &'a self, stream: &'a AdvanceStream, view: u64, owners: &'a [KeeperId], cursor: Option<&'a OwnerCursor>,
        interval: &'a FeedKeyRange, limit: usize,
    ) -> BoxFuture<'a, ReadResult<OwnerPage>> {
        let fault = self.faults.take_refusal(LogCall::Advances);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.advances(stream, view, owners, cursor, interval, limit).await
        })
    }

    fn advance_position<'a>(
        &'a self, stream: &'a AdvanceStream, view: u64, owners: &'a [KeeperId],
    ) -> BoxFuture<'a, ReadResult<OwnerCursor>> {
        self.inner.advance_position(stream, view, owners)
    }

    fn await_advance<'a>(
        &'a self, view: u64, cursor: &'a OwnerCursor, bound: std::time::Duration,
    ) -> BoxFuture<'a, ReadResult<logkeeper_contract::HeldAdvance>> {
        self.inner.await_advance(view, cursor, bound)
    }
}

impl<L: Maintenance> Maintenance for FaultLog<L> {
    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>> {
        let fault = self.faults.take(LogCall::Fence);
        Box::pin(async move {
            if let Some(error) = fault {
                return Err(error);
            }
            self.inner.fence(segment).await
        })
    }

    /// Never faulted (no [`LogCall`]).
    fn trim<'a>(&'a self, segment: &'a SegmentRef, coverage: &'a Checkpoint) -> BoxFuture<'a, WriteResult<()>> {
        self.inner.trim(segment, coverage)
    }

    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        let fault = self.faults.take(LogCall::DropSegment);
        Box::pin(async move {
            if let Some(error) = fault {
                return Err(error);
            }
            self.inner.drop_segment(segment, coverage).await
        })
    }
}

impl<L: Clock> Clock for FaultLog<L> {
    fn witness<'a>(&'a self, scope: &'a Scope, nonce: [u8; 32]) -> BoxFuture<'a, ReadResult<Witnessed>> {
        let fault = self.faults.take_refusal(LogCall::Witness);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.witness(scope, nonce).await
        })
    }

    fn bounded_time<'a>(&'a self, scope: &'a Scope) -> BoxFuture<'a, ReadResult<Witnessed>> {
        let fault = self.faults.take_refusal(LogCall::Witness);
        Box::pin(async move {
            if let Some(refusal) = fault {
                return Err(refusal);
            }
            self.inner.bounded_time(scope).await
        })
    }
}

/// A writer of a [`FaultLog`]: the inner writer, failing `Append`,
/// `Checkpoint`, `CommittedSeal` and `Reseal` faults.
struct FaultWriter {
    inner: Box<dyn Writer>,
    faults: Arc<Faults>,
    /// An injected `Append` fault reported equivocation: the capability is
    /// compromised, every later append is `Definite(Fenced)`.
    compromised: AtomicBool,
    /// The last injected `Append` fault and its position, while no send
    /// has re-established the position.
    failed: Mutex<Option<(Lsn, WriteError)>>,
}

impl FaultWriter {
    fn wrap(inner: Box<dyn Writer>, faults: Arc<Faults>) -> Box<dyn Writer> {
        Box::new(FaultWriter {
            inner,
            faults,
            compromised: AtomicBool::new(false),
            failed: Mutex::new(None),
        })
    }
}

/// Whether `error` reports equivocation (HEADS-v1, "Equivocation reaches
/// the writer"), definite or not.
fn equivocation(error: &WriteError) -> bool {
    matches!(
        error,
        WriteError::Definite(Refusal::Equivocated { .. })
            | WriteError::Unknown(logkeeper_contract::Unknown {
                cause: UnknownCause::Equivocated { .. },
            })
    )
}

impl Writer for FaultWriter {
    fn segment(&self) -> &SegmentRef {
        self.inner.segment()
    }

    fn send(&self, at: Lsn, records: Vec<Record>) -> WriteResult<Pending> {
        // A compromised writer refuses before anything is sent, and takes
        // no fault (nothing reaches the log).
        if self.compromised.load(Ordering::Relaxed) {
            return Err(Refusal::Fenced.into());
        }
        let last = Lsn(at.0.saturating_add(records.len() as u64).saturating_sub(1));
        let failed = |error: WriteError| {
            Ok(Pending::new(at, last, Box::pin(async move { Err::<Appended, WriteError>(error) })))
        };
        {
            let mut earlier = self.failed.lock();
            match &*earlier {
                Some((failed_at, error)) if at > *failed_at => return failed(error.for_later_append()),
                Some(_) => *earlier = None,
                None => {}
            }
        }
        if let Some(error) = self.faults.take(LogCall::Append) {
            if equivocation(&error) {
                self.compromised.store(true, Ordering::Relaxed);
            }
            *self.failed.lock() = Some((at, error.clone()));
            return failed(error);
        }
        self.inner.send(at, records)
    }

    fn ready(&self) -> BoxFuture<'_, ()> {
        self.inner.ready()
    }

    fn checkpoint(&self, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint> {
        if let Some(refusal) = self.faults.take_refusal(LogCall::Checkpoint) {
            return Err(refusal);
        }
        self.inner.checkpoint(through, root, last_masking)
    }

    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal> {
        if let Some(refusal) = self.faults.take_refusal(LogCall::CommittedSeal) {
            return Err(refusal);
        }
        self.inner.committed_seal(through)
    }

    /// Faulted as [`LogCall::CommittedSeal`].
    fn committed_seal_holding(&self, at: Lsn) -> ReadResult<BatchSeal> {
        if let Some(refusal) = self.faults.take_refusal(LogCall::CommittedSeal) {
            return Err(refusal);
        }
        self.inner.committed_seal_holding(at)
    }

    fn needs_reseal(&self) -> bool {
        self.compromised.load(Ordering::Relaxed) || self.inner.needs_reseal()
    }

    fn reseal(
        self: Box<Self>,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>> {
        let FaultWriter {
            inner,
            faults,
            compromised,
            failed,
        } = *self;
        // A writer handed back is the same capability: still compromised if
        // it was. A resealed one writes a new segment under a new key.
        let compromised = compromised.into_inner();
        let failed = failed.into_inner();
        let back = move |inner: Box<dyn Writer>, faults: Arc<Faults>| -> Box<dyn Writer> {
            Box::new(FaultWriter {
                inner,
                faults,
                compromised: AtomicBool::new(compromised),
                failed: Mutex::new(failed),
            })
        };
        let fault = faults.take(LogCall::Reseal);
        Box::pin(async move {
            if let Some(error) = fault {
                // Handed back only when the refusal is definite: a real reseal
                // whose fence may have been sent keeps no writer.
                let writer = match &error {
                    WriteError::Definite(_) => Some(back(inner, faults)),
                    WriteError::Unknown(_) => None,
                };
                return Err(ResealFailed { error, writer });
            }
            match inner.reseal(checkpoint).await {
                Ok(writer) => Ok(FaultWriter::wrap(writer, faults)),
                Err(ResealFailed { error, writer }) => Err(ResealFailed {
                    error,
                    writer: writer.map(|writer| back(writer, faults)),
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use bytes::Bytes;
    use logkeeper_contract::{
        AdvanceStream, Birth, CellId, DbId, DbRef, FeedKeyRange, HeadReads, Heads, KeeperId, Lsn,
        Maintenance, Next, NoRoots, NodeId, OwnerCursor, PoolFeed, PoolId, Record, Refusal, Scope,
        SegmentReads, UnknownCause, WriteError,
    };

    use super::{FaultLog, LogCall};
    use crate::MemoryLog;
    use crate::test_support::block_on;

    fn db() -> DbRef {
        DbRef {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
            db: DbId(1),
        }
    }

    fn log() -> FaultLog<MemoryLog> {
        let world = MemoryLog::world(Duration::from_secs(60));
        FaultLog::new(MemoryLog::handle(
            &world,
            [1; 32],
            NodeId(1),
            CellId::new("cell").unwrap(),
            PoolId::new("pool").unwrap(),
            Arc::new(NoRoots),
        ))
    }

    #[test]
    fn a_fault_fails_the_next_call_once_and_applies_nothing() {
        block_on(async {
            let log = log();
            let db = db();
            log.inject(LogCall::Birth, WriteError::unknown(UnknownCause::Register));
            assert_eq!(
                log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await,
                Err(WriteError::unknown(UnknownCause::Register))
            );
            // Nothing was created, and the fault is spent.
            assert_eq!(log.head(&db).await, Ok(None));
            assert_eq!(log.pending(LogCall::Birth), 0);
            assert!(log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.is_ok());
        });
    }

    #[test]
    fn an_annex_fault_is_consumed_without_writing() {
        block_on(async {
            let log = log();
            let db = db();
            let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let annex = Bytes::from_static(b"host");
            let unknown = WriteError::unknown(UnknownCause::Register);
            log.inject(LogCall::SetAnnex, unknown.clone());
            assert_eq!(log.set_annex(&db, cold.version, annex.clone()).await, Err(unknown));
            assert_eq!(log.head(&db).await, Ok(Some(cold.clone())));
            let updated = log.set_annex(&db, cold.version, annex.clone()).await.unwrap();
            assert_eq!(updated.annex, annex);
        });
    }

    #[test]
    fn pool_feed_faults_are_consumed_once() {
        block_on(async {
            let log = log();
            let db = db();
            let scope = Scope { cell: db.cell, pool: db.pool };
            let stream = AdvanceStream { scope, birth: 1, range: FeedKeyRange::default() };
            let owner = KeeperId(1);
            let retired = Refusal::CursorExpired {
                floor: OwnerCursor { generation: 3, seq: 12, stream: stream.clone(), owner },
            };
            log.inject(LogCall::Advances, retired.clone().into());
            assert_eq!(log.advances(&stream, 1, &[owner], None, &stream.range, 1).await, Err(retired));
            assert!(log.advances(&stream, 1, &[owner], None, &stream.range, 1).await.unwrap().entries.is_empty());
        });
    }

    #[test]
    fn faults_of_one_kind_answer_in_injection_order() {
        block_on(async {
            let log = log();
            let db = db();
            log.inject(LogCall::Head, Refusal::Busy.into());
            log.inject(LogCall::Head, Refusal::NotFound.into());
            assert_eq!(log.pending(LogCall::Head), 2);
            assert_eq!(log.head(&db).await, Err(Refusal::Busy));
            assert_eq!(log.head(&db).await, Err(Refusal::NotFound));
            assert_eq!(log.head(&db).await, Ok(None));
        });
    }

    #[test]
    fn a_fault_of_one_kind_leaves_other_calls_alone() {
        block_on(async {
            let log = log();
            let db = db();
            log.inject(LogCall::Fence, Refusal::Unreachable.into());
            assert_eq!(log.head(&db).await, Ok(None));
            assert!(log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.is_ok());
            assert_eq!(log.pending(LogCall::Fence), 1);
        });
    }

    #[test]
    fn a_read_answers_unreachable_for_an_unknown_fault() {
        block_on(async {
            let log = log();
            let db = db();
            log.inject(LogCall::Fresh, WriteError::unknown(UnknownCause::Keepers));
            assert_eq!(log.fresh(&db).await.err(), Some(Refusal::Unreachable));
            log.inject(LogCall::Witness, WriteError::unknown(UnknownCause::Keepers));
            let scope = Scope {
                cell: db.cell.clone(),
                pool: db.pool.clone(),
            };
            assert_eq!(
                logkeeper_contract::Clock::witness(&log, &scope, [0; 32]).await.err(),
                Some(Refusal::Unreachable)
            );
        });
    }

    #[test]
    fn writers_of_a_hot_seal_carry_the_faults() {
        block_on(async {
            let log = log();
            let db = db();
            let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let (_, writer) = log
                .seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts();
            let writer = writer.unwrap();
            log.inject(LogCall::Append, WriteError::unknown(UnknownCause::Append));
            assert_eq!(
                async { writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])])?.await }.await.err(),
                Some(WriteError::unknown(UnknownCause::Append))
            );
            // The faulted batch committed nothing: the next append is at 1.
            let appended = writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])]).unwrap().await.unwrap();
            assert_eq!(appended.end, Lsn(1));

            log.inject(LogCall::CommittedSeal, Refusal::Uncommitted { commit: Lsn(0) }.into());
            assert_eq!(
                writer.committed_seal(Lsn(1)).err(),
                Some(Refusal::Uncommitted { commit: Lsn(0) })
            );
            assert!(writer.committed_seal(Lsn(1)).is_ok());

            log.inject(LogCall::Checkpoint, Refusal::NotFound.into());
            assert_eq!(
                writer.checkpoint(Lsn(1), [0; 32], Lsn(0)).err(),
                Some(Refusal::NotFound)
            );
        });
    }

    /// API-v1 §5.4: a send above a faulted one fails as the pipeline says
    /// (`for_later_append`) without reaching the inner log, until a send at
    /// the faulted position re-establishes it.
    #[test]
    fn a_send_after_a_faulted_one_fails_until_the_position_is_re_established() {
        block_on(async {
            let log = log();
            let db = db();
            let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let (_, writer) = log
                .seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts();
            let writer = writer.unwrap();
            log.inject(LogCall::Append, WriteError::unknown(UnknownCause::Append));
            let faulted = writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])]).unwrap();
            let later = writer.send(Lsn(2), vec![Record::plain(&b"b"[..], [0; 32])]).unwrap();
            assert_eq!(faulted.await.err(), Some(WriteError::unknown(UnknownCause::Append)));
            assert_eq!(later.await.err(), Some(WriteError::unknown(UnknownCause::Append)));
            assert_eq!(log.query(writer.segment()).await.unwrap().target, Lsn(0));
            let appended = writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])]).unwrap().await.unwrap();
            assert_eq!(appended.end, Lsn(1));

            log.inject(LogCall::Append, Refusal::Unreachable.into());
            assert_eq!(
                async { writer.send(Lsn(2), vec![Record::plain(&b"b"[..], [0; 32])])?.await }.await.err(),
                Some(Refusal::Unreachable.into())
            );
            assert_eq!(
                async { writer.send(Lsn(3), vec![Record::plain(&b"c"[..], [0; 32])])?.await }.await.err(),
                Some(Refusal::Unreachable.into())
            );
            assert_eq!(async { writer.send(Lsn(2), vec![Record::plain(&b"b"[..], [0; 32])])?.await }.await.map(|a| a.end), Ok(Lsn(2)));
        });
    }

    /// HEADS-v1, "Equivocation reaches the writer": an injected append
    /// fault that reports equivocation compromises the writer, definite or
    /// unknown: later appends are `Definite(Fenced)` before reaching the
    /// inner log, and the writer needs a reseal.
    #[test]
    fn an_equivocation_fault_compromises_the_writer() {
        block_on(async {
            let log = log();
            let db = db();
            let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let (_, writer) = log
                .seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts();
            let writer = writer.unwrap();
            let appended = writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])]).unwrap().await.unwrap();
            let sent = writer.committed_seal(appended.end).unwrap();
            let equivocated = WriteError::unknown(UnknownCause::Equivocated {
                held: None,
                sent: Box::new(sent),
            });
            log.inject(LogCall::Append, equivocated.clone());
            assert!(!writer.needs_reseal());
            assert_eq!(
                async { writer.send(Lsn(2), vec![Record::plain(&b"b"[..], [0; 32])])?.await }.await.err(),
                Some(equivocated)
            );
            assert!(writer.needs_reseal());
            // Compromised: refused before sending, no fault taken, nothing
            // appended.
            log.inject(LogCall::Append, WriteError::unknown(UnknownCause::Append));
            assert_eq!(
                async { writer.send(Lsn(2), vec![Record::plain(&b"b"[..], [0; 32])])?.await }.await.err(),
                Some(Refusal::Fenced.into())
            );
            assert_eq!(log.pending(LogCall::Append), 1);
            assert_eq!(log.query(writer.segment()).await.unwrap().target, Lsn(1));

            // The definite check owns a separate fault queue.
            let log = self::log();
            let other = DbRef { db: DbId(2), ..db.clone() };
            let cold = log.birth(&other, Birth::empty(other.db, Bytes::from_static(b"r"))).await.unwrap();
            let (_, writer) = log
                .seal(&other, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts();
            let writer = writer.unwrap();
            let definite: WriteError = Refusal::Equivocated {
                held: None,
                sent: Box::new(sent),
            }
            .into();
            log.inject(LogCall::Append, definite.clone());
            assert_eq!(
                async { writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])])?.await }.await.err(),
                Some(definite)
            );
            assert_eq!(
                async { writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])])?.await }.await.err(),
                Some(Refusal::Fenced.into())
            );
        });
    }

    #[test]
    fn a_faulted_reseal_returns_the_writer_only_when_definite() {
        block_on(async {
            let log = log();
            let db = db();
            let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let writer = log
                .seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts()
                .1
                .unwrap();
            let segment = writer.segment().id;

            log.inject(LogCall::Reseal, Refusal::Busy.into());
            let failed = writer.reseal(None).await.unwrap_err();
            assert_eq!(failed.error, WriteError::Definite(Refusal::Busy));
            let writer = failed.writer.expect("a definite fault hands the writer back");
            assert_eq!(writer.segment().id, segment);

            // The returned writer is still wrapped, and a clean reseal
            // returns a wrapped writer of a new segment.
            let writer = writer.reseal(None).await.unwrap();
            assert_ne!(writer.segment().id, segment);
            log.inject(LogCall::Append, Refusal::Fenced.into());
            assert_eq!(
                async { writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])])?.await }.await.err(),
                Some(WriteError::Definite(Refusal::Fenced))
            );

            log.inject(LogCall::Reseal, WriteError::unknown(UnknownCause::Keepers));
            let failed = writer.reseal(None).await.unwrap_err();
            assert_eq!(failed.error, WriteError::unknown(UnknownCause::Keepers));
            assert!(failed.writer.is_none());
        });
    }

    #[test]
    fn feed_and_maintenance_calls_take_their_faults() {
        block_on(async {
            let log = log();
            let db = db();
            let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let writer = log
                .seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts()
                .1
                .unwrap();
            let segment = writer.segment().clone();

            // `feed` keeps the trait default, so its inner `read` is faulted.
            log.inject(LogCall::Read, Refusal::Corrupted.into());
            assert_eq!(log.feed(&db, Lsn(1), 10).await.err(), Some(Refusal::Corrupted));

            log.inject(LogCall::Fence, WriteError::unknown(UnknownCause::Keepers));
            assert_eq!(
                log.fence(&segment).await.err(),
                Some(WriteError::unknown(UnknownCause::Keepers))
            );
            // The faulted fence fenced nothing.
            assert!(!log.query(&segment).await.unwrap().fenced);

            log.inject(LogCall::Query, Refusal::NotInScope.into());
            assert_eq!(log.query(&segment).await.err(), Some(Refusal::NotInScope));
            log.inject(LogCall::Predecessor, Refusal::Unreachable.into());
            assert_eq!(log.predecessor(&segment).await.err(), Some(Refusal::Unreachable));
            log.inject(LogCall::Genesis, Refusal::NotFound.into());
            assert_eq!(
                log.genesis(segment.id, &segment.genesis.members).await.err(),
                Some(Refusal::NotFound)
            );
        });
    }
}
