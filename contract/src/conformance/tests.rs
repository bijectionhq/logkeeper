use super::*;
use crate::{
    BoxFuture, Genesis, Result,
    reference::{FileJournal, MemoryJournal},
    test_support::{Scratch, block_on, panics_at},
};
use std::task::Context;

fn genesis(nonce: u128) -> Genesis {
    Genesis::new(Bytes::copy_from_slice(&nonce.to_be_bytes()))
}

/// The nonce of a stream the suite created, or zero.
fn which(stream: StreamId) -> u128 {
    (1..=BATCH_STREAM + 1)
        .chain(FIRST_SEED_STREAM..FIRST_SEED_STREAM + u128::from(SEEDS))
        .find(|nonce| genesis(*nonce).stream_id() == stream)
        .unwrap_or(0)
}

async fn run_controlled(make: impl Fn(Identity) -> Arc<dyn Journal>) {
    let start = tokio::time::Instant::now();
    run_with_clock(make, genesis, || start.elapsed(), tokio::time::sleep).await;
}

#[test]
fn memory() {
    let journal = MemoryJournal::new(LIMITS);
    block_on(run_controlled(|identity| {
        Arc::new(journal.handle(identity))
    }));
}

#[test]
fn file() {
    let scratch = Scratch::new();
    let journal = FileJournal::open(scratch.path().join("journal"), LIMITS).unwrap();
    block_on(run_controlled(|identity| {
        Arc::new(journal.handle(identity))
    }));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    LoseRecord,
    WrongPage,
    SealEnd,
    RejectReseal,
    SealTie,
    StaleAppend,
    WrongCaller,
    FutureHead,
    ForgetRetry,
    AcceptConflict,
    AcceptGap,
    ForgetTrim,
    WrongTrimCaller,
    TrimBeyondEnd,
    PollEarly,
    LoseWake,
    TimeoutEarly,
    MissingAsEmpty,
    IgnoreRecordSize,
    IgnoreQuota,
    KeepTrimmedBytes,
    ForgetTombstone,
    StaleHistoryHead,
    FutureHistoryHead,
    WrongStream,
    ForgetCreate,
    ReuseStream,
    AcceptEmptyBatch,
    ForgetBatchRetry,
    AcceptOverlap,
    PartialBatch,
}

struct Broken {
    journal: MemoryJournal,
    inner: Arc<dyn Journal>,
    identity: Identity,
    fault: Fault,
    sealed: AtomicBool,
}

impl Broken {
    async fn bypass_fence(&self, stream: StreamId, at: Lsn, payload: Vec<Bytes>) -> Result<Lsn> {
        for identity in [
            Identity::from_static("urn:logkeeper:client:2"),
            Identity::from_static("urn:logkeeper:client:3"),
        ] {
            let result = self
                .journal
                .handle(identity)
                .append(stream, Epoch(2), at, payload.clone())
                .await;
            if !matches!(result, Err(Fenced { .. })) {
                return result;
            }
        }
        unreachable!("the fixture has a sealed owner");
    }
}

impl Journal for Broken {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>> {
        Box::pin(async move {
            let stream = genesis.stream_id();
            if self.fault == Fault::LoseRecord
                && which(stream) == SEQUENCE_STREAM
                && self.inner.head(stream).await == Ok(Lsn(1))
            {
                self.journal
                    .handle(Identity::from_static("urn:logkeeper:client:1"))
                    .trim(stream, Epoch(1), Lsn(1))
                    .await?;
            }
            match (self.fault, which(stream)) {
                (Fault::WrongStream, SEQUENCE_STREAM) => {
                    return self
                        .inner
                        .create(genesis)
                        .await
                        .map(|id| StreamId(id.0 ^ 1));
                }
                (Fault::ForgetCreate, SEQUENCE_STREAM) if self.inner.head(stream).await.is_ok() => {
                    return Err(NotFound);
                }
                (Fault::ReuseStream, nonce) if nonce == BATCH_STREAM + 1 => {
                    return self
                        .inner
                        .create(self::genesis(BATCH_STREAM))
                        .await
                        .map(|_| stream);
                }
                _ => {}
            }
            self.inner.create(genesis).await
        })
    }

    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            let result = self.inner.seal(stream, epoch).await;
            if which(stream) != FENCING_STREAM || epoch != Epoch(2) {
                return result;
            }
            match self.fault {
                Fault::SealEnd => result.map(|_| Lsn(0)),
                Fault::RejectReseal
                    if result.is_ok() && self.sealed.swap(true, Ordering::Relaxed) =>
                {
                    Err(Fenced { current: epoch })
                }
                Fault::SealTie if result.is_err() => self.inner.head(stream).await,
                _ => result,
            }
        })
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            let first = records.first().map_or(&b""[..], |record| record.as_ref());
            let last = Lsn((at.0 + records.len() as u64).saturating_sub(1));
            match (self.fault, which(stream), at, first) {
                (Fault::StaleAppend, FENCING_STREAM, _, b"stale")
                | (Fault::WrongCaller, FENCING_STREAM, _, b"wrong") => {
                    return self.bypass_fence(stream, at, records).await;
                }
                (Fault::ForgetRetry, RETRY_STREAM, Lsn(1), b"original")
                    if self.inner.head(stream).await == Ok(Lsn(2)) =>
                {
                    return Err(Conflict { head: Lsn(2) });
                }
                (Fault::AcceptConflict, RETRY_STREAM, Lsn(1), b"other")
                | (Fault::AcceptGap, RETRY_STREAM, Lsn(4), b"")
                | (Fault::IgnoreRecordSize, LIMITS_STREAM, Lsn(1), b"123456789")
                | (Fault::IgnoreQuota, LIMITS_STREAM, Lsn(3), _)
                | (Fault::AcceptOverlap, BATCH_STREAM, Lsn(3), b"x") => return Ok(last),
                (Fault::AcceptEmptyBatch, BATCH_STREAM, _, _) if records.is_empty() => {
                    return Ok(at);
                }
                (Fault::ForgetBatchRetry, BATCH_STREAM, Lsn(2), b"b") => {
                    return Err(Conflict { head: Lsn(3) });
                }
                (Fault::PartialBatch, BATCH_STREAM, Lsn(1), b"a") => {
                    return self
                        .inner
                        .append(stream, epoch, at, records[..1].to_vec())
                        .await;
                }
                (Fault::KeepTrimmedBytes, LIMITS_STREAM, Lsn(3), _)
                    if self.inner.read(stream, Lsn(1), 1, Duration::ZERO).await
                        == Err(Trimmed { floor: Lsn(2) }) =>
                {
                    return Err(Full { floor: Lsn(2) });
                }
                _ => {}
            }
            self.inner.append(stream, epoch, at, records).await
        })
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>> {
        Box::pin(async move {
            let wait = match (self.fault, which(stream), from) {
                (Fault::PollEarly, POLL_STREAM, Lsn(2))
                | (Fault::TimeoutEarly, POLL_STREAM, Lsn(3)) => Duration::ZERO,
                _ => wait,
            };
            let mut read = self.inner.read(stream, from, max, wait);
            let result = if self.fault == Fault::LoseWake
                && which(stream) == POLL_STREAM
                && self.identity == Identity::from_static("urn:logkeeper:client:3")
                && from == Lsn(2)
            {
                poll_fn(|_| read.as_mut().poll(&mut Context::from_waker(Waker::noop()))).await
            } else {
                read.await
            };
            let mut page = result?;
            if self.fault == Fault::WrongPage && which(stream) == SEQUENCE_STREAM && max == 1 {
                page.records[0].1 = Bytes::from_static(b"draft");
            }
            Ok(page)
        })
    }

    fn head(&self, stream: StreamId) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            let result = self.inner.head(stream).await;
            match self.fault {
                Fault::FutureHead if which(stream) == SEQUENCE_STREAM => {
                    result.map(|head| Lsn(head.0 + 1))
                }
                Fault::MissingAsEmpty
                    if which(stream) == LIMITS_STREAM && result == Err(NotFound) =>
                {
                    Ok(Lsn(0))
                }
                Fault::StaleHistoryHead if which(stream) >= FIRST_SEED_STREAM => {
                    result.map(|_| Lsn(0))
                }
                Fault::FutureHistoryHead if which(stream) >= FIRST_SEED_STREAM => {
                    result.map(|head| Lsn(head.0 + 1))
                }
                _ => result,
            }
        })
    }

    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if which(stream) == TRIM_STREAM
                && match self.fault {
                    Fault::ForgetTrim => {
                        through == Lsn(2)
                            && self.identity == Identity::from_static("urn:logkeeper:client:1")
                    }
                    Fault::WrongTrimCaller => {
                        self.identity == Identity::from_static("urn:logkeeper:client:2")
                    }
                    Fault::TrimBeyondEnd => through == Lsn(4),
                    _ => false,
                }
            {
                return Ok(());
            }
            self.inner.trim(stream, epoch, through).await
        })
    }

    fn delete(&self, stream: StreamId) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if self.fault == Fault::ForgetTombstone && which(stream) == LIMITS_STREAM {
                return Ok(());
            }
            self.inner.delete(stream).await
        })
    }
}

fn rejects(fault: Fault, check: &str) {
    let journal = MemoryJournal::new(LIMITS);
    panics_at(check, || {
        block_on(run_controlled(|identity| {
            Arc::new(Broken {
                journal: journal.clone(),
                inner: Arc::new(journal.handle(identity.clone())),
                identity,
                fault,
                sealed: AtomicBool::new(false),
            })
        }));
    });
}

macro_rules! controls {
    ($($test:ident => $fault:ident, $check:ident;)*) => {$(
        #[test]
        fn $test() {
            rejects(Fault::$fault, $check);
        }
    )*};
}

controls! {
    rejects_lost_record => LoseRecord, SEQUENCE;
    rejects_wrong_page => WrongPage, EXACT_READ;
    rejects_wrong_seal_end => SealEnd, SEAL_HEAD;
    rejects_failed_reseal => RejectReseal, SAME_SEAL;
    rejects_seal_tie => SealTie, EQUAL_EPOCH;
    rejects_stale_append => StaleAppend, STALE_EPOCH;
    rejects_wrong_caller => WrongCaller, APPEND_IDENTITY;
    rejects_future_head => FutureHead, HEAD;
    rejects_forgotten_retry => ForgetRetry, RETRY;
    rejects_accepted_conflict => AcceptConflict, CONFLICT;
    rejects_accepted_gap => AcceptGap, GAP;
    rejects_forgotten_trim => ForgetTrim, TRIM_RACE;
    rejects_wrong_trim_caller => WrongTrimCaller, TRIM_FENCE;
    rejects_trim_beyond_end => TrimBeyondEnd, TRIM_HEAD;
    rejects_early_poll => PollEarly, POLL_PENDING;
    rejects_lost_wake => LoseWake, POLL_WAKE;
    rejects_early_timeout => TimeoutEarly, POLL_TIMEOUT;
    rejects_missing_as_empty => MissingAsEmpty, MISSING;
    rejects_ignored_record_size => IgnoreRecordSize, TOO_LARGE;
    rejects_ignored_quota => IgnoreQuota, FULL;
    rejects_retained_quota => KeepTrimmedBytes, TRIM_SPACE;
    rejects_forgotten_tombstone => ForgetTombstone, TOMBSTONE;
    rejects_stale_history_head => StaleHistoryHead, RANDOM;
    rejects_future_history_head => FutureHistoryHead, RANDOM;
    rejects_wrong_stream => WrongStream, CREATE_ID;
    rejects_forgotten_create => ForgetCreate, CREATE_AGAIN;
    rejects_reused_stream => ReuseStream, DISTINCT;
    rejects_accepted_empty_batch => AcceptEmptyBatch, EMPTY;
    rejects_forgotten_batch_retry => ForgetBatchRetry, BATCH_RETRY;
    rejects_accepted_overlap => AcceptOverlap, OVERLAP;
    rejects_partial_batch => PartialBatch, BATCH;
}

#[test]
fn batch_limits_refuse_the_whole_batch() {
    let limits = Limits {
        max_append_bytes: 4,
        ..LIMITS
    };
    let journal = MemoryJournal::new(limits).handle(Clients::identity(0));
    {
        block_on(async {
            let stream = journal.create(genesis(1)).await.unwrap();
            journal.seal(stream, Epoch(1)).await.unwrap();
            let three = Bytes::from_static(b"abc");
            assert_eq!(
                journal
                    .append(stream, Epoch(1), Lsn(1), vec![three.clone(), three.clone()])
                    .await,
                Err(TooLarge { max: 4 })
            );
            assert_eq!(
                journal
                    .append(stream, Epoch(1), Lsn(1), vec![Bytes::new(); 4097])
                    .await,
                Err(TooLarge { max: 4096 })
            );
            assert_eq!(journal.head(stream).await, Ok(Lsn(0)));
            assert_eq!(
                journal
                    .append(stream, Epoch(1), Lsn(1), vec![Bytes::new(); 4096])
                    .await,
                Ok(Lsn(4096))
            );
        });
    }
}
