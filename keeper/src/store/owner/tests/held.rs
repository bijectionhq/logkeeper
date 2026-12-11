//! Held advance-position reads at the owner: they hold until the tail
//! passes the cursor, end on a closed range, an owner move or the end of
//! serving, and are capped.

use logkeeper_proto::OwnerReply;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use logkeeper_contract::{Caller, FeedKey, MAX_ADVANCE_HOLD_MS, NodeId};
use logkeeper_proto::{
    OwnerHold, OwnerMutation, RangeChange, RangeId, SegRefusal, SegReply, ViewSnapshot,
};

use super::super::holds::AdvanceWake;
use super::super::incoming::Held;
use super::super::{
    AdvanceStream, FeedKeyRange, KeeperId, OwnerCursor, OwnerJournals, SourceIncarnation,
    SourceMarker,
};
use super::{observation, stream};

const A: SourceIncarnation = SourceIncarnation {
    keeper: KeeperId(1),
    incarnation: (1 << 64) | 1,
};
const B: SourceIncarnation = SourceIncarnation {
    keeper: KeeperId(2),
    incarnation: (1 << 64) | 2,
};
const C: SourceIncarnation = SourceIncarnation {
    keeper: KeeperId(3),
    incarnation: (1 << 64) | 3,
};
const NOW: i64 = 2;
const BUSY: SegReply = SegReply::Refused(SegRefusal::Busy);

/// Keeper B owning a ready stream at view 1: every member backfilled and
/// watermarked.
struct Live {
    _directory: tempfile::TempDir,
    journals: OwnerJournals,
    stream: AdvanceStream,
    view: ViewSnapshot,
}

impl Live {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let stream = stream();
        let journals = OwnerJournals::open(
            directory.path(),
            B.keeper,
            Some(stream.scope.cell.clone()),
            Default::default(),
        )
        .unwrap();
        let view = ViewSnapshot {
            members: vec![A, B, C],
            ranges: vec![RangeId {
                birth: stream.birth,
                bounds: stream.range.clone(),
            }],
            transitions: Vec::new(),
        };
        journals.install_view(stream.scope.clone(), 1, &view, 1);
        let live = Self {
            _directory: directory,
            journals,
            stream,
            view,
        };
        for source in [A, B, C] {
            assert_eq!(
                live.send(
                    1,
                    source,
                    OwnerMutation::Backfill {
                        source,
                        floor: 0,
                        through: 0
                    }
                ),
                SegReply::Owner(OwnerReply::Applied { seq: 0 })
            );
            assert_eq!(
                live.send(
                    1,
                    source,
                    OwnerMutation::Watermark {
                        source,
                        through: 0,
                        at_us: 1
                    }
                ),
                SegReply::Owner(OwnerReply::Applied { seq: 0 })
            );
        }
        live
    }

    fn send(&self, view: u64, source: SourceIncarnation, mutation: OwnerMutation) -> SegReply {
        let mut scope = self.stream.scope.clone();
        scope.pool = logkeeper_contract::PoolId::new(logkeeper_contract::PoolId::KEEPERS).unwrap();
        let caller = Caller {
            key: [0; 32],
            node: NodeId(source.keeper.0),
            scope,
            domain: None,
        };
        self.journals
            .receive(&caller, self.stream.clone(), view, mutation, NOW)
            .unwrap()
    }

    fn forward(&self, source: SourceIncarnation, src_seq: u64) -> u64 {
        match self.send(
            1,
            source,
            OwnerMutation::Forward(observation(source, src_seq, b"a", NOW)),
        ) {
            SegReply::Owner(OwnerReply::Applied { seq }) => seq,
            reply => panic!("a ready owner refused a forward: {reply:?}"),
        }
    }

    fn reader(&self) -> Caller {
        Caller {
            key: [0; 32],
            node: NodeId(9),
            scope: self.stream.scope.clone(),
            domain: None,
        }
    }

    fn position(&self, view: u64, hold: Option<OwnerHold>) -> SegReply {
        self.journals
            .position(
                &self.reader(),
                self.stream.clone(),
                view,
                hold.as_ref(),
                NOW,
            )
            .unwrap()
    }

    fn tail(&self, view: u64) -> OwnerCursor {
        match self.position(view, None) {
            SegReply::Owner(OwnerReply::Tail(tail)) => tail,
            reply => panic!("a ready owner has a tail: {reply:?}"),
        }
    }

    fn hold(&self, view: u64, hold: OwnerHold) -> Held {
        self.journals
            .hold(&self.reader(), self.stream.clone(), view, &hold, NOW)
            .unwrap()
    }

    fn wait(&self, view: u64, hold: OwnerHold) -> AdvanceWake {
        match self.hold(view, hold) {
            Held::Wait(wake) => wake,
            Held::Answer(reply) => panic!("an unpassed cursor was answered: {reply:?}"),
        }
    }
}

fn woken(wake: &mut AdvanceWake) -> bool {
    matches!(
        Pin::new(wake).poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(())
    )
}

fn answered(held: Held) -> SegReply {
    match held {
        Held::Answer(reply) => reply,
        Held::Wait(_) => panic!("the read was held"),
    }
}

#[test]
fn a_held_read_waits_until_its_owner_passes_the_cursor() {
    let live = Live::new();
    let origin = live.tail(1);
    let hold = OwnerHold::after(&origin, 1_000);
    let mut wake = live.wait(1, hold);
    assert!(!woken(&mut wake));
    assert_eq!(live.journals.held(), 1);
    // Decided without waiting, the same read has no time left.
    assert_eq!(
        live.position(1, Some(hold)),
        SegReply::Owner(OwnerReply::Elapsed)
    );

    let seq = live.forward(A, 1);
    assert!(
        woken(&mut wake),
        "the append that passes the cursor wakes the read"
    );
    let SegReply::Owner(OwnerReply::Tail(tail)) = answered(live.hold(1, hold)) else {
        panic!("a passed cursor is answered with the tail")
    };
    assert_eq!(tail.seq, seq);
    assert!(origin.passed_by(&tail));
    assert_eq!(
        live.position(1, Some(hold)),
        SegReply::Owner(OwnerReply::Tail(tail.clone()))
    );
    drop(wake);
    assert_eq!(live.journals.held(), 0);

    // At the new tail it holds again; no wake-up is lost while nobody polls.
    let mut next = live.wait(1, OwnerHold::after(&tail, 1_000));
    live.forward(B, 1);
    assert!(woken(&mut next));
    drop(next);

    let tail = live.tail(1);
    assert_eq!(
        answered(live.hold(1, OwnerHold::after(&tail, 0))),
        SegReply::Owner(OwnerReply::Elapsed),
        "a zero bound decides at once"
    );
    // Another generation is passed at once: the owner's journal was replaced.
    let replaced = OwnerHold {
        generation: tail.generation.wrapping_add(1),
        ..OwnerHold::after(&tail, 1_000)
    };
    assert_eq!(
        answered(live.hold(1, replaced)),
        SegReply::Owner(OwnerReply::Tail(tail.clone()))
    );
    // A cursor ahead of the tail and a bound past the maximum are refused definitely.
    let ahead = OwnerHold {
        seq: tail.seq + 1,
        ..OwnerHold::after(&tail, 1_000)
    };
    assert_eq!(
        answered(live.hold(1, ahead)),
        SegReply::Refused(SegRefusal::Malformed)
    );
    let long = OwnerHold::after(&tail, MAX_ADVANCE_HOLD_MS + 1);
    assert_eq!(
        answered(live.hold(1, long)),
        SegReply::Refused(SegRefusal::Malformed)
    );
    assert_eq!(
        live.position(1, Some(long)),
        SegReply::Refused(SegRefusal::Malformed)
    );
    assert_eq!(live.journals.held(), 0);
}

#[test]
fn past_the_cap_a_hold_is_refused_as_busy_and_a_dropped_hold_frees_its_place() {
    let mut live = Live::new();
    live.journals.cap_holds(1);
    let hold = OwnerHold::after(&live.tail(1), 1_000);
    let first = live.wait(1, hold);
    assert_eq!(answered(live.hold(1, hold)), BUSY);
    // Cancellation: the dropped wake-up withdraws its waiter.
    drop(first);
    assert_eq!(live.journals.held(), 0);
    let second = live.wait(1, hold);
    assert_eq!(live.journals.held(), 1);
    drop(second);
    assert_eq!(live.journals.held(), 0);
}

#[test]
fn an_owner_move_or_the_end_of_serving_ends_a_hold_with_a_definite_answer() {
    let live = Live::new();
    let origin = live.tail(1);
    let hold = OwnerHold::after(&origin, 1_000);
    let mut moved = live.wait(1, hold);

    // View 2 removes this keeper from the stream's owners.
    let view = ViewSnapshot {
        members: vec![A, C],
        ..live.view.clone()
    };
    live.journals
        .install_view(live.stream.scope.clone(), 2, &view, NOW);
    assert!(
        woken(&mut moved),
        "a view change wakes the reads held in its scope"
    );
    assert_eq!(
        answered(live.hold(2, hold)),
        BUSY,
        "the owner moved: the read is refused as an unheld one is"
    );
    assert_eq!(live.position(2, None), BUSY);
    drop(moved);

    // The old view still serves through its grace, until serving ends.
    let mut ended = live.wait(1, hold);
    live.journals.end_holds();
    assert!(woken(&mut ended));
    assert_eq!(
        answered(live.hold(1, hold)),
        SegReply::Refused(SegRefusal::Stopping)
    );
    assert_eq!(live.tail(1), origin, "unheld reads are still served");
    drop(ended);
    assert_eq!(live.journals.held(), 0);
}

#[test]
fn a_range_that_closes_during_a_hold_ends_it_and_answers_its_final_tail() {
    let live = Live::new();
    let origin = live.tail(1);
    let hold = OwnerHold::after(&origin, 1_000);
    let mut split = live.wait(1, hold);

    let parent = RangeId {
        birth: live.stream.birth,
        bounds: live.stream.range.clone(),
    };
    let middle = FeedKey::new(b"m".to_vec()).unwrap();
    let ranges = vec![
        RangeId {
            birth: 2,
            bounds: FeedKeyRange {
                start: live.stream.range.start.clone(),
                end: Some(middle.clone()),
            },
        },
        RangeId {
            birth: 2,
            bounds: FeedKeyRange {
                start: middle,
                end: None,
            },
        },
    ];
    let view = ViewSnapshot {
        members: vec![A, B, C],
        transitions: vec![RangeChange {
            view: 2,
            before: vec![parent],
            after: ranges.clone(),
        }],
        ranges,
    };
    live.journals
        .install_view(live.stream.scope.clone(), 2, &view, NOW);
    assert!(
        woken(&mut split),
        "the transition that starts closing the range wakes its reads"
    );
    assert_eq!(
        answered(live.hold(2, hold)),
        BUSY,
        "a closing range answers as an unheld read does"
    );
    drop(split);

    for source in [A, B, C] {
        let marker = SourceMarker {
            predecessor: live.stream.clone(),
            source,
            sequence: 1,
            view: 2,
        };
        assert_eq!(
            live.send(2, source, OwnerMutation::Boundary(marker)),
            SegReply::Owner(OwnerReply::Applied { seq: 1 })
        );
    }
    let cursors = view.transitions[0]
        .scoped(&live.stream.scope)
        .successors
        .into_iter()
        .map(|stream| OwnerCursor {
            stream,
            owner: B.keeper,
            generation: 1,
            seq: 0,
        })
        .collect();
    assert!(matches!(
        live.send(
            2,
            B,
            OwnerMutation::Starts {
                transition: 2,
                cursors
            }
        ),
        SegReply::Owner(OwnerReply::Applied { .. })
    ));

    // The closed range's tail is final: a hold at it is answered at once.
    let terminal = live.tail(2);
    assert_eq!(
        answered(live.hold(2, OwnerHold::after(&terminal, 1_000))),
        SegReply::Owner(OwnerReply::Tail(terminal.clone()))
    );
    assert_eq!(
        live.position(2, Some(OwnerHold::after(&terminal, 1_000))),
        SegReply::Owner(OwnerReply::Tail(terminal))
    );
    assert_eq!(live.journals.held(), 0);
}
