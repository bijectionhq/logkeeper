//! Paced recovery after a zone loss (SPEC r4 §5.6, Q7, Q8).
//!
//! Every awake segment with a member in the lost zone runs on two of three
//! keepers until its writer self-seals onto fresh members. The reseal storm
//! is one conditional put per awake database, so it is paced:
//!
//! - **Order**: largest unflushed tail first (Q7), so the databases with
//!   the most to lose leave the two-of-three window first. The caller
//!   supplies the weight (RTDB knows its unflushed bytes).
//! - **Admission**: at most `rate` reseals start per second and
//!   `in_flight` run at once ([`Pacing`]).
//! - **Throttling queues** (Q8): a reseal refused `Busy` (S3 `SlowDown`)
//!   waits `retry` and goes back in line at its weight. It never fails.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::future::Future;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::{DbRef, Head, Next, Refusal, Sealed, WriteError, WriteResult};

use crate::admission::{Admission, Pacing};
use crate::log::Log;

/// A paced reseal queue.
#[derive(Clone)]
pub struct ResealQueue {
    admission: Admission,
    /// How long a `Busy` reseal waits before it queues again.
    retry: Duration,
}

impl ResealQueue {
    pub fn new(pacing: Pacing, retry: Duration) -> Self {
        Self {
            admission: Admission::new(pacing),
            retry,
        }
    }

    /// Runs `reseal` once for every database, heaviest `weight` first (ties
    /// in the given order), through the queue's admission. `Busy` results
    /// are retried; every other result is returned, in completion order.
    pub async fn run<T, F, Fut>(
        &self,
        dbs: Vec<DbRef>,
        weight: impl Fn(&DbRef) -> u64,
        reseal: F,
    ) -> Vec<(DbRef, WriteResult<T>)>
    where
        F: Fn(DbRef) -> Fut,
        Fut: Future<Output = WriteResult<T>>,
    {
        let mut queue: BinaryHeap<(u64, Reverse<usize>)> = dbs
            .iter()
            .enumerate()
            .map(|(i, db)| (weight(db), Reverse(i)))
            .collect();
        let mut running = FuturesUnordered::new();
        let mut done = Vec::with_capacity(dbs.len());
        loop {
            tokio::select! {
                biased;
                Some((entry, result)) = running.next(), if !running.is_empty() => {
                    let (_, Reverse(i)): (u64, Reverse<usize>) = entry;
                    match result {
                        Err(WriteError::Definite(Refusal::Busy)) => queue.push(entry),
                        result => done.push((dbs[i].clone(), result)),
                    }
                }
                admitted = self.admission.admit(), if !queue.is_empty() => {
                    let entry = queue.pop().expect("the queue is not empty");
                    let call = reseal(dbs[entry.1.0].clone());
                    let retry = self.retry;
                    running.push(async move {
                        let result = call.await;
                        if matches!(result, Err(WriteError::Definite(Refusal::Busy))) {
                            tokio::time::sleep(retry).await;
                        }
                        drop(admitted);
                        (entry, result)
                    });
                }
                else => break,
            }
        }
        done
    }
}

impl Log {
    /// The self-seal of every database in `dbs` whose head this node writes
    /// (a zone loss), largest `unflushed` first, paced by `queue` (`docs/endgame/IMPLEMENTATION.md`, client recovery). Each seals `Next::Hot` from the head's current version and
    /// returns the new segment's only writer; a writer the caller still holds
    /// for the old segment is fenced by it. An ended head is `Ended`, a head
    /// this node does not write is `NotWriter`.
    pub async fn reseal_paced(
        &self,
        queue: &ResealQueue,
        dbs: Vec<DbRef>,
        unflushed: impl Fn(&DbRef) -> u64,
    ) -> Vec<(DbRef, WriteResult<Sealed>)> {
        queue
            .run(dbs, unflushed, |db| {
                let log = self.clone();
                async move {
                    let head = match log.head(&db).await {
                        Ok(Some(head)) => head,
                        Ok(None) => return Err(WriteError::Definite(Refusal::NotFound)),
                        Err(refusal) => return Err(WriteError::Definite(refusal)),
                    };
                    match &head.value {
                        Head::Hot { writer, .. } if *writer == log.key() => {
                            log.seal(&db, head.version, Next::Hot { checkpoint: None })
                                .await
                        }
                        Head::End { .. } => Err(WriteError::Definite(Refusal::Ended {
                            current: Box::new(head.clone()),
                        })),
                        _ => Err(WriteError::Definite(Refusal::NotWriter)),
                    }
                }
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::{CellId, DbId, PoolId};
    use parking_lot::Mutex;
    use std::sync::Arc;
    use tokio::time::Instant;

    fn db(n: u128) -> DbRef {
        DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(n),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reseals_run_largest_unflushed_first_and_busy_queues() {
        let queue = ResealQueue::new(
            Pacing {
                rate: 0.0,
                burst: 1,
                in_flight: 1,
            },
            Duration::from_millis(50),
        );
        let started = Arc::new(Mutex::new(Vec::new()));
        let busy = Arc::new(Mutex::new(2));
        let weights = [(1, 10u64), (2, 500), (3, 0), (4, 500), (5, 70)];
        let dbs: Vec<DbRef> = weights.iter().map(|(n, _)| db(*n)).collect();
        let done = queue
            .run(
                dbs,
                |d| weights.iter().find(|(n, _)| *n == d.db.0).unwrap().1,
                |d| {
                    let started = Arc::clone(&started);
                    let busy = Arc::clone(&busy);
                    async move {
                        started.lock().push(d.db.0);
                        let mut left = busy.lock();
                        if d.db.0 == 5 && *left > 0 {
                            *left -= 1;
                            return Err(WriteError::Definite(Refusal::Busy));
                        }
                        Ok(d.db.0)
                    }
                },
            )
            .await;
        // 500, 500 (ties in the given order), 70 (Busy twice: it queues
        // again at its weight), 10, 0.
        assert_eq!(*started.lock(), vec![2, 4, 5, 5, 5, 1, 3]);
        assert_eq!(done.len(), 5);
        assert!(
            done.iter().all(|(d, r)| r == &Ok(d.db.0)),
            "Busy never fails"
        );
        let other = queue
            .run(
                vec![db(9)],
                |_| 0,
                |_| async { Err::<(), _>(WriteError::Definite(Refusal::Unreachable)) },
            )
            .await;
        assert_eq!(
            other,
            vec![(db(9), Err(WriteError::Definite(Refusal::Unreachable)))]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn reseals_are_admitted_at_the_configured_rate() {
        let queue = ResealQueue::new(
            Pacing {
                rate: 20.0,
                burst: 1,
                in_flight: 8,
            },
            Duration::ZERO,
        );
        let start = Instant::now();
        let done = queue
            .run((0..41).map(db).collect(), |_| 0, |_| async { Ok(()) })
            .await;
        assert_eq!(done.len(), 41);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(1990), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(2200), "{elapsed:?}");
    }
}
