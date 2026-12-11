//! Held advance-position reads (`OwnerRequest::Tail` with an
//! [`OwnerHold`]). Each waits on one owner stream for its tail to pass the
//! held position.
//!
//! A waiter is admitted under its stream's journal lock, after the journal
//! showed a tail that does not pass it. Every journal operation publishes
//! the tail under the same lock before releasing it, so no advance falls
//! between a waiter's check and its admission. Publishing wakes exactly the
//! waiters the tail passes, found by an ordered range, never by a scan or a
//! timer. A closed range, a failed journal, a view change in the scope or
//! the end of serving wakes every waiter concerned, so the read decides
//! again and ends with the answer an unheld read would give.
//!
//! Memory is bounded: at most `limit` waiters live at once, each a fixed
//! size whatever its wait, and a dropped wake-up withdraws its waiter.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use logkeeper_contract::{AdvanceStream, Scope};
use logkeeper_proto::OwnerHold;
use parking_lot::Mutex;

/// Most advance-position reads one keeper holds at once. A read beyond it
/// is answered at once with the busy refusal (`SegRefusal::Busy`),
/// never queued.
pub const MAX_HELD_ADVANCES: usize = 4_096;

/// A waiter's place in its stream: the held generation and sequence, then
/// its admission number, which makes the place unique.
type Place = (u128, u64, u64);

struct Waiter {
    woken: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Waiter {
    fn wake(&self) -> Option<Waker> {
        self.woken.store(true, Ordering::SeqCst);
        self.waker.lock().take()
    }
}

#[derive(Default)]
struct Waiting {
    streams: HashMap<AdvanceStream, BTreeMap<Place, Arc<Waiter>>>,
    /// Live wake-ups, woken or not: the cap counts held reads until dropped.
    held: usize,
    admitted: u64,
    ended: bool,
}

/// Why a hold was not admitted.
pub(in crate::store) enum Refused {
    /// [`MAX_HELD_ADVANCES`] reads are already held.
    Full,
    /// The keeper has stopped holding reads ([`Holds::end`]).
    Ended,
}

/// The keeper's held reads, keyed by stream.
pub(in crate::store) struct Holds {
    waiting: Arc<Mutex<Waiting>>,
    limit: usize,
}

impl Holds {
    pub(in crate::store) fn new(limit: usize) -> Self {
        Self {
            waiting: Arc::default(),
            limit,
        }
    }

    /// Hold a read of `stream` past `hold`'s position. Call under the
    /// stream's journal lock, after its tail was seen not to pass `hold`.
    pub(in crate::store) fn admit(
        &self,
        stream: &AdvanceStream,
        hold: &OwnerHold,
    ) -> Result<AdvanceWake, Refused> {
        let mut waiting = self.waiting.lock();
        if waiting.ended {
            return Err(Refused::Ended);
        }
        if waiting.held >= self.limit {
            return Err(Refused::Full);
        }
        waiting.held += 1;
        let place = (hold.generation, hold.seq, waiting.admitted);
        waiting.admitted = waiting.admitted.wrapping_add(1);
        let waiter = Arc::new(Waiter {
            woken: AtomicBool::new(false),
            waker: Mutex::new(None),
        });
        waiting
            .streams
            .entry(stream.clone())
            .or_default()
            .insert(place, Arc::clone(&waiter));
        Ok(AdvanceWake {
            waiting: Arc::clone(&self.waiting),
            stream: stream.clone(),
            place,
            waiter,
        })
    }

    /// `stream`'s journal of `generation` now ends at `seq`. Wake the
    /// waiters this tail passes, or every waiter once the range is `closed`
    /// (its tail is final).
    pub(in crate::store) fn publish(
        &self,
        stream: &AdvanceStream,
        generation: u128,
        seq: u64,
        closed: bool,
    ) {
        let wakers = {
            let mut waiting = self.waiting.lock();
            let Some(places) = waiting.streams.get_mut(stream) else {
                return;
            };
            let passed = if closed {
                std::mem::take(places)
            } else {
                take_passed(places, generation, seq)
            };
            if places.is_empty() {
                waiting.streams.remove(stream);
            }
            wakers(passed)
        };
        wakers.into_iter().for_each(Waker::wake);
    }

    /// Wake every waiter on `stream`: its journal failed or closed, and the
    /// reads decide again.
    pub(in crate::store) fn release(&self, stream: &AdvanceStream) {
        let wakers = {
            let mut waiting = self.waiting.lock();
            let Some(places) = waiting.streams.remove(stream) else {
                return;
            };
            wakers(places)
        };
        wakers.into_iter().for_each(Waker::wake);
    }

    /// Wake every waiter in `scope`: its view changed, so an owner may have
    /// moved and every read there decides again.
    pub(in crate::store) fn release_scope(&self, scope: &Scope) {
        let wakers = {
            let mut waiting = self.waiting.lock();
            let mut woken = Vec::new();
            waiting.streams.retain(|stream, places| {
                if stream.scope != *scope {
                    return true;
                }
                woken.extend(wakers(std::mem::take(places)));
                false
            });
            woken
        };
        wakers.into_iter().for_each(Waker::wake);
    }

    /// Stop holding reads: wake every waiter, and refuse every later hold
    /// with [`Refused::Ended`].
    pub(in crate::store) fn end(&self) {
        let wakers = {
            let mut waiting = self.waiting.lock();
            waiting.ended = true;
            std::mem::take(&mut waiting.streams)
                .into_values()
                .flat_map(wakers)
                .collect::<Vec<_>>()
        };
        wakers.into_iter().for_each(Waker::wake);
    }

    #[cfg(test)]
    pub(in crate::store) fn held(&self) -> usize {
        self.waiting.lock().held
    }

    #[cfg(test)]
    pub(in crate::store) fn waiting(&self) -> usize {
        self.waiting
            .lock()
            .streams
            .values()
            .map(BTreeMap::len)
            .sum()
    }
}

/// Split off the places that the tail (`generation`, `seq`) passes: every
/// other generation, and its own generation below `seq`.
fn take_passed(
    places: &mut BTreeMap<Place, Arc<Waiter>>,
    generation: u128,
    seq: u64,
) -> BTreeMap<Place, Arc<Waiter>> {
    let mut at_or_after = places.split_off(&(generation, seq, 0));
    let mut passed = std::mem::take(places);
    if let Some(next) = generation.checked_add(1) {
        passed.append(&mut at_or_after.split_off(&(next, 0, 0)));
    }
    *places = at_or_after;
    passed
}

fn wakers(places: BTreeMap<Place, Arc<Waiter>>) -> Vec<Waker> {
    places
        .into_values()
        .filter_map(|waiter| waiter.wake())
        .collect()
}

/// A held read's wake-up: ready once its stream's tail may have passed the
/// held position, or its range, journal or view changed, or the keeper
/// stopped holding. The read then decides again. Dropping it (a cancelled
/// call or a closed connection) withdraws the waiter and frees its place
/// under [`MAX_HELD_ADVANCES`].
pub struct AdvanceWake {
    waiting: Arc<Mutex<Waiting>>,
    stream: AdvanceStream,
    place: Place,
    waiter: Arc<Waiter>,
}

impl Future for AdvanceWake {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if self.waiter.woken.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        {
            let mut waker = self.waiter.waker.lock();
            if !waker
                .as_ref()
                .is_some_and(|waker| waker.will_wake(context.waker()))
            {
                *waker = Some(context.waker().clone());
            }
        }
        // A wake between the first check and storing the waker found no
        // waker to take: this second check sees it.
        if self.waiter.woken.load(Ordering::SeqCst) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl Drop for AdvanceWake {
    fn drop(&mut self) {
        let mut waiting = self.waiting.lock();
        waiting.held -= 1;
        if let Some(places) = waiting.streams.get_mut(&self.stream) {
            places.remove(&self.place);
            if places.is_empty() {
                waiting.streams.remove(&self.stream);
            }
        }
    }
}

impl std::fmt::Debug for AdvanceWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdvanceWake")
            .field("stream", &self.stream)
            .field("woken", &self.waiter.woken.load(Ordering::SeqCst))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::task::Wake;

    use logkeeper_contract::{CellId, FeedKeyRange, PoolId};

    use super::*;

    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn stream(pool: &str, birth: u64) -> AdvanceStream {
        AdvanceStream {
            scope: Scope {
                cell: CellId::new("c1").unwrap(),
                pool: PoolId::new(pool).unwrap(),
            },
            birth,
            range: FeedKeyRange::default(),
        }
    }

    fn hold(generation: u128, seq: u64) -> OwnerHold {
        OwnerHold {
            generation,
            seq,
            bound_ms: 1_000,
        }
    }

    /// Poll once with a counting waker; true when ready.
    fn ready(wake: &mut AdvanceWake, count: &Arc<Count>) -> bool {
        let waker = Waker::from(Arc::clone(count));
        Pin::new(wake)
            .poll(&mut Context::from_waker(&waker))
            .is_ready()
    }

    #[test]
    fn a_tail_wakes_only_the_waiters_it_passes() {
        let holds = Holds::new(8);
        let s = stream("p1", 1);
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let mut at_two = holds.admit(&s, &hold(7, 2)).ok().unwrap();
        let mut at_five = holds.admit(&s, &hold(7, 5)).ok().unwrap();
        let mut older = holds.admit(&s, &hold(6, 9)).ok().unwrap();
        let mut newer = holds.admit(&s, &hold(8, 0)).ok().unwrap();
        for wake in [&mut at_two, &mut at_five, &mut older, &mut newer] {
            assert!(!ready(wake, &count));
        }

        // The tail at the held position passes nobody in its generation.
        holds.publish(&s, 7, 2, false);
        assert!(!ready(&mut at_two, &count));
        assert!(!ready(&mut at_five, &count));
        // Other generations are always passed.
        assert!(ready(&mut older, &count));
        assert!(ready(&mut newer, &count));
        assert_eq!(count.0.load(Ordering::SeqCst), 2);

        holds.publish(&s, 7, 3, false);
        assert!(ready(&mut at_two, &count));
        assert!(
            !ready(&mut at_five, &count),
            "a tail below the held position must not wake it"
        );
        assert_eq!(count.0.load(Ordering::SeqCst), 3);
        assert_eq!(holds.waiting(), 1);
        assert_eq!(holds.held(), 4, "woken reads stay held until dropped");

        // Another stream's tail wakes nobody here.
        holds.publish(&stream("p1", 2), 7, 100, false);
        assert!(!ready(&mut at_five, &count));
        // A closed range wakes every waiter: its tail is final.
        holds.publish(&s, 7, 5, true);
        assert!(ready(&mut at_five, &count));
        assert_eq!(holds.waiting(), 0);
        drop((at_two, at_five, older, newer));
        assert_eq!(holds.held(), 0);
    }

    #[test]
    fn the_cap_refuses_definitely_and_a_dropped_wake_frees_its_place() {
        let holds = Holds::new(2);
        let s = stream("p1", 1);
        let first = holds.admit(&s, &hold(7, 1)).ok().unwrap();
        let second = holds.admit(&s, &hold(7, 1)).ok().unwrap();
        assert!(matches!(holds.admit(&s, &hold(7, 1)), Err(Refused::Full)));
        assert_eq!(holds.held(), 2);

        // Cancellation: dropping a wake-up withdraws its waiter, no leak.
        drop(first);
        assert_eq!(holds.held(), 1);
        assert_eq!(holds.waiting(), 1);
        let third = holds.admit(&s, &hold(7, 1)).ok().unwrap();
        drop((second, third));
        assert_eq!(holds.held(), 0);
        assert_eq!(holds.waiting(), 0);
        holds.publish(&s, 7, 2, false);
    }

    #[test]
    fn a_view_change_wakes_its_scope_and_the_end_wakes_all_and_refuses() {
        let holds = Holds::new(8);
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let mut here = holds.admit(&stream("p1", 1), &hold(7, 1)).ok().unwrap();
        let mut there = holds.admit(&stream("p2", 1), &hold(7, 1)).ok().unwrap();
        let mut failed = holds.admit(&stream("p2", 2), &hold(7, 1)).ok().unwrap();
        for wake in [&mut here, &mut there, &mut failed] {
            assert!(!ready(wake, &count));
        }

        holds.release_scope(&stream("p1", 1).scope);
        assert!(ready(&mut here, &count));
        assert!(!ready(&mut there, &count));
        holds.release(&stream("p2", 2));
        assert!(ready(&mut failed, &count));
        assert!(!ready(&mut there, &count));

        holds.end();
        assert!(ready(&mut there, &count));
        assert_eq!(count.0.load(Ordering::SeqCst), 3);
        assert!(matches!(
            holds.admit(&stream("p1", 1), &hold(7, 1)),
            Err(Refused::Ended)
        ));
        drop((here, there, failed));
        assert_eq!(holds.held(), 0);
    }
}
