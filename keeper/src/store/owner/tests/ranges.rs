use logkeeper_contract::{Caller, FeedKey, NodeId, Scope};
use logkeeper_proto::{OwnerMutation, RangeChange, RangeId, SegRefusal, SegReply, ViewSnapshot};
use logkeeper_proto::{OwnerRefusal, OwnerReply};

use super::super::{
    AdvanceStream, FeedKeyRange, KeeperId, OwnerCursor, OwnerJournal, OwnerJournals,
    OwnerReadError, SourceIncarnation, SourceMarker,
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
const BUSY: SegReply = SegReply::Refused(SegRefusal::Busy);

struct Split {
    _directory: tempfile::TempDir,
    journals: OwnerJournals,
    parent: AdvanceStream,
    view: ViewSnapshot,
}

impl Split {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let parent = stream();
        let journals = OwnerJournals::open(
            directory.path(),
            B.keeper,
            Some(parent.scope.cell.clone()),
            Default::default(),
        )
        .unwrap();
        let before = RangeId {
            birth: parent.birth,
            bounds: parent.range.clone(),
        };
        journals.install_view(
            parent.scope.clone(),
            1,
            &ViewSnapshot {
                members: vec![A, B, C],
                ranges: vec![before.clone()],
                transitions: Vec::new(),
            },
            1,
        );
        let middle = FeedKey::new(b"m".to_vec()).unwrap();
        let ranges = vec![
            RangeId {
                birth: 2,
                bounds: FeedKeyRange {
                    start: parent.range.start.clone(),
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
                before: vec![before],
                after: ranges.clone(),
            }],
            ranges,
        };
        let mut split = Self {
            _directory: directory,
            journals,
            parent,
            view,
        };
        for source in [A, B, C] {
            assert_eq!(
                split.send(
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
        }
        split.install(2, vec![A, B, C]);
        split
    }

    fn install(&mut self, epoch: u64, members: Vec<SourceIncarnation>) {
        self.view.members = members;
        self.journals
            .install_view(self.parent.scope.clone(), epoch, &self.view, epoch as i64);
    }

    fn send(&self, view: u64, source: SourceIncarnation, mutation: OwnerMutation) -> SegReply {
        self.send_to(&self.parent, view, source, mutation)
    }

    fn send_to(
        &self,
        stream: &AdvanceStream,
        view: u64,
        source: SourceIncarnation,
        mutation: OwnerMutation,
    ) -> SegReply {
        let mut scope = stream.scope.clone();
        scope.pool = logkeeper_contract::PoolId::new(logkeeper_contract::PoolId::KEEPERS).unwrap();
        let caller = Caller {
            key: [0; 32],
            node: NodeId(source.keeper.0),
            scope,
            domain: None,
        };
        self.journals
            .receive(&caller, stream.clone(), view, mutation, view as i64)
            .unwrap()
    }

    fn mark(&self, view: u64, source: SourceIncarnation, sequence: u64) {
        assert_eq!(
            self.send(
                view,
                source,
                OwnerMutation::Boundary(SourceMarker {
                    predecessor: self.parent.clone(),
                    source,
                    sequence,
                    view: 2,
                })
            ),
            SegReply::Owner(OwnerReply::Applied { seq: sequence })
        );
    }

    fn starts(&self, view: u64) -> SegReply {
        let cursors = self.view.transitions[0]
            .scoped(&self.parent.scope)
            .successors
            .into_iter()
            .map(|stream| OwnerCursor {
                stream,
                owner: B.keeper,
                generation: 1,
                seq: 0,
            })
            .collect();
        self.send(
            view,
            B,
            OwnerMutation::Starts {
                transition: 2,
                cursors,
            },
        )
    }

    fn page(&self, view: u64, cursor: Option<&OwnerCursor>, limit: usize, now_us: i64) -> SegReply {
        let caller = Caller {
            key: [0; 32],
            node: NodeId(9),
            scope: self.parent.scope.clone(),
            domain: None,
        };
        self.journals
            .page(
                &caller,
                self.parent.clone(),
                view,
                cursor,
                None,
                &self.parent.range,
                limit,
                now_us,
            )
            .unwrap()
    }
}

#[test]
fn removing_a_marked_source_cannot_cover_an_unmarked_source() {
    let mut split = Split::new();
    split.mark(2, A, 1);
    split.mark(2, B, 1);
    assert_eq!(split.starts(2), BUSY);

    split.install(3, vec![B, C]);
    assert_eq!(split.starts(3), BUSY, "A's marker cannot stand in for C");
    assert_eq!(split.page(3, None, 10, 3), BUSY);
    let pending = observation(C, 1, b"a", 3);
    assert_eq!(
        split.send(3, C, OwnerMutation::Forward(pending.clone())),
        SegReply::Owner(OwnerReply::Applied { seq: 3 })
    );
    split.mark(3, C, 2);
    assert_eq!(
        split.starts(3),
        SegReply::Owner(OwnerReply::Applied { seq: 4 })
    );

    let SegReply::Owner(OwnerReply::Page(page)) = split.page(3, None, 10, 3) else {
        panic!("predecessor did not serve its retained prefix")
    };
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].advance, pending);
    assert!(page.successors.is_empty());
    let SegReply::Owner(OwnerReply::Page(terminal)) = split.page(3, Some(&page.next), 10, 3) else {
        panic!("predecessor did not reach its terminal")
    };
    assert_eq!(terminal.successors.len(), 2);
}

#[test]
fn a_removed_live_sources_marker_is_ignored_while_remaining_members_mark() {
    let mut split = Split::new();
    split.mark(2, A, 1);
    split.install(3, vec![B, C]);
    let returned = SourceIncarnation {
        incarnation: (4 << 64) | 1,
        ..A
    };
    split.install(4, vec![returned, B, C]);

    split.mark(4, C, 1);
    assert_eq!(
        split.starts(4),
        BUSY,
        "the removed incarnation's durable marker cannot cover B"
    );
    split.mark(4, B, 1);
    assert_eq!(
        split.starts(4),
        SegReply::Owner(OwnerReply::Applied { seq: 3 })
    );
}

#[test]
fn closed_predecessor_uses_retained_floors_after_route_grace() {
    use super::super::views::GRACE_US;

    let split = Split::new();
    let pending = observation(A, 1, b"a", 1);
    assert_eq!(
        split.send(2, A, OwnerMutation::Forward(pending.clone())),
        SegReply::Owner(OwnerReply::Applied { seq: 1 })
    );
    split.mark(2, A, 2);
    split.mark(2, B, 1);
    split.mark(2, C, 1);
    assert_eq!(
        split.starts(2),
        SegReply::Owner(OwnerReply::Applied { seq: 4 })
    );

    // The due journal has yet to be visited by the bounded retention worker.
    let now = 2 + 2 * GRACE_US;
    assert_eq!(
        split.page(1, None, 1, now),
        BUSY,
        "the old view must reroute"
    );
    let SegReply::Owner(OwnerReply::Page(page)) = split.page(2, None, 1, now) else {
        panic!("closed predecessor expired its retained prefix")
    };
    assert_eq!(page.entries[0].advance, pending);
    assert!(page.successors.is_empty());
    let SegReply::Owner(OwnerReply::Page(terminal)) = split.page(2, Some(&page.next), 1, now)
    else {
        panic!("closed predecessor lost its terminal")
    };
    assert_eq!(terminal.successors.len(), 2);

    split.journals.maintain(now).unwrap();
    assert_eq!(
        split.page(2, None, 1, now),
        SegReply::Refused(SegRefusal::Owner(OwnerRefusal::CursorExpired {
            floor: page.next.clone()
        }))
    );
    assert_eq!(
        split.page(2, Some(&page.next), 1, now),
        SegReply::Owner(OwnerReply::Page(terminal))
    );
}

#[test]
fn a_closed_range_exposes_its_terminal_position_for_replay() {
    let split = Split::new();
    let caller = Caller {
        key: [0; 32],
        node: NodeId(9),
        scope: split.parent.scope.clone(),
        domain: None,
    };
    let tail = || {
        split
            .journals
            .position(&caller, split.parent.clone(), 2, None, 2)
            .unwrap()
    };
    assert_eq!(tail(), BUSY);
    for source in [A, B, C] {
        split.mark(2, source, 1);
    }
    assert_eq!(
        split.starts(2),
        SegReply::Owner(OwnerReply::Applied { seq: 3 })
    );

    let SegReply::Owner(OwnerReply::Tail(terminal)) = tail() else {
        panic!("closed predecessor has no tail")
    };
    assert_eq!(terminal.seq, 3);
    assert_eq!(
        split
            .journals
            .replay_vector(&caller, terminal.clone())
            .unwrap(),
        SegReply::Owner(OwnerReply::ReplayCursor([(A, 1), (B, 1), (C, 1)].into()))
    );
    let SegReply::Owner(OwnerReply::Page(page)) = split.page(2, Some(&terminal), 1, 2) else {
        panic!("closed predecessor has no terminal")
    };
    assert!(page.entries.is_empty());
    assert_eq!(page.next, terminal);
    assert_eq!(page.successors.len(), 2);
}

#[test]
fn merged_range_requires_both_predecessor_markers_from_each_source() {
    let mut split = Split::new();
    let parents = split.view.ranges.clone();
    let merged = RangeId {
        birth: 3,
        bounds: split.parent.range.clone(),
    };
    split.view.ranges = vec![merged.clone()];
    let change = RangeChange {
        view: 3,
        before: parents,
        after: vec![merged],
    };
    split.view.transitions.push(change.clone());
    split.install(3, vec![A, B, C]);
    let transition = change.scoped(&split.parent.scope);
    let successor = &transition.successors[0];
    let backfill = OwnerMutation::Backfill {
        source: B,
        floor: 0,
        through: 0,
    };
    let boundary = |predecessor: &AdvanceStream, source| {
        OwnerMutation::Boundary(SourceMarker {
            predecessor: predecessor.clone(),
            source,
            sequence: 1,
            view: 3,
        })
    };

    assert_eq!(
        split.send_to(successor, 3, B, boundary(&transition.predecessors[0], B)),
        SegReply::Owner(OwnerReply::Applied { seq: 1 })
    );
    assert_eq!(
        split.send_to(successor, 3, C, boundary(&transition.predecessors[1], C)),
        SegReply::Owner(OwnerReply::Applied { seq: 1 })
    );
    assert_eq!(split.send_to(successor, 3, B, backfill.clone()), BUSY);
    assert_eq!(
        split.send_to(successor, 3, B, boundary(&transition.predecessors[1], B)),
        SegReply::Owner(OwnerReply::Applied { seq: 1 })
    );
    assert_eq!(
        split.send_to(successor, 3, B, backfill),
        SegReply::Owner(OwnerReply::Applied { seq: 0 })
    );
}

#[test]
fn compacted_predecessor_preserves_boundaries_and_terminal_starts() {
    let directory = tempfile::tempdir().unwrap();
    let parent = stream();
    let open = || OwnerJournal::open(directory.path(), parent.clone(), B.keeper).unwrap();
    let mut journal = open();
    for source in [A, B, C] {
        assert!(journal.begin_backfill(source, 0, 0).unwrap());
        assert_eq!(
            journal
                .mark(
                    SourceMarker {
                        predecessor: parent.clone(),
                        source,
                        sequence: 1,
                        view: 2,
                    },
                    2
                )
                .unwrap(),
            Ok(true)
        );
    }
    let start = OwnerCursor {
        stream: AdvanceStream {
            birth: 2,
            ..parent.clone()
        },
        owner: B.keeper,
        generation: 1,
        seq: 0,
    };
    assert!(journal.close(2, vec![start.clone()]).unwrap());
    journal.compact().unwrap();
    drop(journal);

    let mut journal = open();
    assert_eq!(
        journal.state.closed(),
        Some((2, std::slice::from_ref(&start)))
    );
    assert_eq!(journal.state.high(), 3);
    assert!(!journal.state.has_predecessor_marks(2, 2, &[A, B, C], 2));
    assert!(journal.state.has_predecessor_marks(2, 2, &[A, B, C], 2));
    assert!(!journal.state.has_predecessor_marks(3, 2, &[B, C], 1));
    assert!(journal.state.has_predecessor_marks(3, 2, &[B, C], 1));
    assert_eq!(
        journal.ingest(observation(C, 2, b"a", 3)).unwrap(),
        Err(OwnerReadError::Invalid)
    );
}

#[test]
fn interval_lookup_only_includes_intersecting_leaves_and_held_predecessors() {
    let split = Split::new();
    let range = FeedKeyRange {
        start: FeedKey::new(b"a".to_vec()).unwrap(),
        end: Some(FeedKey::new(b"b".to_vec()).unwrap()),
    };
    let caller = Caller {
        key: [0; 32],
        node: NodeId(9),
        scope: split.parent.scope.clone(),
        domain: None,
    };
    let held = [split.parent.clone(), split.parent.clone()];
    let lookup = |scope: &Scope, held: &[AdvanceStream]| {
        split.journals.routing(&caller, scope, &range, held)
    };
    let SegReply::Owner(OwnerReply::Routes(found)) = lookup(&caller.scope, &held) else {
        panic!("no applied route")
    };
    assert_eq!(found.view, 2);
    assert_eq!(found.routes.len(), 2);
    assert!(found.routes[0].active);
    assert_eq!(found.routes[0].stream.range, split.view.ranges[0].bounds);
    assert!(!found.routes[1].active);
    assert_eq!(found.routes[1].stream, split.parent);
    assert_eq!(
        lookup(&caller.scope, &[]),
        SegReply::Owner(OwnerReply::Routes(logkeeper_contract::AdvanceRouting {
            view: 2,
            routes: vec![found.routes[0].clone()],
        }))
    );

    let foreign = Scope {
        pool: logkeeper_contract::PoolId::new("other").unwrap(),
        ..caller.scope.clone()
    };
    assert_eq!(
        lookup(&foreign, &[]),
        SegReply::Refused(SegRefusal::NotInScope)
    );
    let foreign_caller = Caller {
        scope: foreign.clone(),
        ..caller
    };
    assert_eq!(
        split
            .journals
            .routing(&foreign_caller, &foreign, &range, &[]),
        BUSY
    );
}
