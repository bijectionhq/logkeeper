//! A keeper's segments (SPEC r4 §2.2 to §2.8): the pure per-keeper state
//! machine behind the segment wire. The keeper shell (in-process or over
//! mTLS) derives the [`Caller`] from the authenticated peer, reads its own
//! monotonic clock, persists every [`Event`] before it replies, and replays
//! events on restart.
//!
//! Rules, each decided here and nowhere else:
//! - **Genesis**: an in-scope caller, a well-formed genesis (three members
//!   in three distinct zones), this keeper a member under its own zone.
//!   A tombstoned or fenced id refuses (`Fenced`), so a late genesis for a
//!   segment already fenced or dropped never revives it (Q2).
//! - **Append**: only the genesis writer's key, never after `fenced`, at
//!   `accepted + 1` (a retry of held positions must carry the same bytes).
//! - **Fence**: the writer at any time; any in-scope caller once the writer
//!   has been silent for `q` here, or once the segment is already fenced.
//!   Permanent.
//! - **Repair**: only on a fenced segment, as a continuation of this
//!   keeper's own prefix; held positions must match.

use std::collections::{HashMap, VecDeque};

use journal_contract::next::log::{
    CellId, KeeperId, KeyDigest, Lsn, PoolId, Record, SegmentGenesis, SegmentId,
};

/// Who is calling, from the authenticated peer: its key and the `{cell,
/// pool}` its certificate names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub key: KeyDigest,
    pub cell: CellId,
    pub pool: PoolId,
}

/// One request on the segment wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegRequest {
    Genesis {
        genesis: SegmentGenesis,
    },
    Append {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The writer's commit index, piggybacked.
        commit: Lsn,
    },
    /// The writer's commit index alone; also proves the writer is alive.
    Beacon {
        segment: SegmentId,
        commit: Lsn,
    },
    Fence {
        segment: SegmentId,
    },
    Repair {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
    },
    Query {
        segment: SegmentId,
    },
    Read {
        segment: SegmentId,
        from: Lsn,
        max: u32,
    },
    /// The segment's genesis, for walking predecessors.
    Describe {
        segment: SegmentId,
    },
    Trim {
        segment: SegmentId,
        through: Lsn,
    },
    Drop {
        segment: SegmentId,
    },
}

impl SegRequest {
    /// The segment a request names (its genesis's id for `Genesis`).
    pub fn segment(&self) -> SegmentId {
        match self {
            SegRequest::Genesis { genesis } => genesis.id(),
            SegRequest::Append { segment, .. }
            | SegRequest::Beacon { segment, .. }
            | SegRequest::Fence { segment }
            | SegRequest::Repair { segment, .. }
            | SegRequest::Query { segment }
            | SegRequest::Read { segment, .. }
            | SegRequest::Describe { segment }
            | SegRequest::Trim { segment, .. }
            | SegRequest::Drop { segment } => *segment,
        }
    }
}

/// A keeper's view of one segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegState {
    pub fenced: bool,
    pub accepted: Lsn,
    pub commit: Lsn,
    pub last_masking: Lsn,
    pub floor: Lsn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegReply {
    Created,
    Accepted {
        accepted: Lsn,
    },
    /// The fence took (or had taken) effect here.
    Fenced(SegState),
    State(SegState),
    Records {
        state: SegState,
        records: Vec<(Lsn, Record)>,
    },
    Described {
        genesis: SegmentGenesis,
    },
    Refused(SegRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegRefusal {
    Fenced,
    NotWriter,
    NotSilent {
        remaining_ms: u64,
    },
    NotInScope,
    NotMember,
    Malformed,
    FormatUnsupported,
    Gap {
        accepted: Lsn,
    },
    /// Different bytes at a position this keeper holds.
    Conflict {
        at: Lsn,
    },
    /// Repair asked of a segment this keeper has not seen fenced.
    NotFenced,
    Full,
    NotFound,
    Trimmed {
        floor: Lsn,
    },
}

/// A durable change. The shell persists it before replying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Created {
        genesis: SegmentGenesis,
    },
    Accepted {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
    },
    Fenced {
        segment: SegmentId,
    },
    Trimmed {
        segment: SegmentId,
        through: Lsn,
    },
    Dropped {
        segment: SegmentId,
    },
}

struct Live {
    genesis: SegmentGenesis,
    /// Records `(floor, accepted]`.
    records: VecDeque<Record>,
    floor: Lsn,
    accepted: Lsn,
    commit: Lsn,
    fenced: bool,
    last_masking: Lsn,
    /// This keeper's monotonic milliseconds at the writer's last message.
    last_heard: u64,
}

impl Live {
    fn state(&self) -> SegState {
        SegState {
            fenced: self.fenced,
            accepted: self.accepted,
            commit: self.commit,
            last_masking: self.last_masking,
            floor: self.floor,
        }
    }

    fn record(&self, at: Lsn) -> Option<&Record> {
        if at <= self.floor || at > self.accepted {
            return None;
        }
        self.records.get((at.0 - self.floor.0 - 1) as usize)
    }

    /// Checks `records` at `at` against held positions and returns the
    /// suffix that extends `accepted`, or a refusal.
    fn extension(&self, at: Lsn, records: &[Record]) -> Result<usize, SegRefusal> {
        if at.0 > self.accepted.0 + 1 {
            return Err(SegRefusal::Gap {
                accepted: self.accepted,
            });
        }
        if at < self.genesis.base {
            return Err(SegRefusal::Malformed);
        }
        let held = usize::try_from(self.accepted.0 + 1 - at.0).unwrap_or(usize::MAX);
        for (i, record) in records.iter().take(held).enumerate() {
            let position = Lsn(at.0 + i as u64);
            if let Some(mine) = self.record(position)
                && mine != record
            {
                return Err(SegRefusal::Conflict { at: position });
            }
        }
        Ok(held.min(records.len()))
    }

    fn extend(&mut self, records: impl IntoIterator<Item = Record>) {
        for record in records {
            self.accepted = Lsn(self.accepted.0 + 1);
            if record.masking {
                self.last_masking = self.accepted;
            }
            self.records.push_back(record);
        }
    }
}

enum Slot {
    Live(Box<Live>),
    /// A dropped segment: kept so a late append or genesis refuses (Q2).
    Tombstone {
        accepted: Lsn,
    },
}

/// Every segment one keeper holds.
pub struct Segments {
    keeper: KeeperId,
    zone: String,
    /// `q`: writer silence before a non-writer fence is admitted.
    quiet_ms: u64,
    /// Most live segments (`Full` beyond).
    capacity: usize,
    slots: HashMap<SegmentId, Slot>,
}

fn in_scope(caller: &Caller, genesis: &SegmentGenesis) -> bool {
    caller.cell == genesis.db.cell && caller.pool == genesis.db.pool
}

impl Segments {
    pub fn new(keeper: KeeperId, zone: impl Into<String>, quiet_ms: u64, capacity: usize) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            quiet_ms,
            capacity,
            slots: HashMap::new(),
        }
    }

    pub fn keeper(&self) -> KeeperId {
        self.keeper
    }

    pub fn quiet_ms(&self) -> u64 {
        self.quiet_ms
    }

    /// Live segments held.
    pub fn live(&self) -> usize {
        self.slots
            .values()
            .filter(|slot| matches!(slot, Slot::Live(_)))
            .count()
    }

    /// The keeper's view of `segment`, for tests and inspection.
    pub fn state(&self, segment: SegmentId) -> Option<SegState> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(live.state()),
            Slot::Tombstone { accepted } => Some(SegState {
                fenced: true,
                accepted: *accepted,
                commit: *accepted,
                last_masking: Lsn(0),
                floor: *accepted,
            }),
        }
    }

    /// Every segment held, with its state.
    pub fn list(&self) -> Vec<(SegmentId, SegState)> {
        self.slots
            .keys()
            .filter_map(|id| Some((*id, self.state(*id)?)))
            .collect()
    }

    /// A live segment's genesis.
    pub fn genesis_of(&self, segment: SegmentId) -> Option<&SegmentGenesis> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(&live.genesis),
            Slot::Tombstone { .. } => None,
        }
    }

    /// Re-applies a persisted event on restart. Silence restarts at `now`:
    /// a keeper never reports a writer silent across its own restart.
    pub fn replay(&mut self, event: Event, now_ms: u64) {
        match event {
            Event::Created { genesis } => {
                let id = genesis.id();
                self.slots.entry(id).or_insert_with(|| {
                    let base = genesis.base;
                    let masking = genesis.masking_base;
                    Slot::Live(Box::new(Live {
                        genesis,
                        records: VecDeque::new(),
                        floor: Lsn(base.0 - 1),
                        accepted: Lsn(base.0 - 1),
                        commit: Lsn(base.0 - 1),
                        fenced: false,
                        last_masking: masking,
                        last_heard: now_ms,
                    }))
                });
            }
            Event::Accepted {
                segment,
                at,
                records,
            } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment)
                    && let Ok(skip) = live.extension(at, &records)
                {
                    live.extend(records.into_iter().skip(skip));
                    live.last_heard = now_ms;
                }
            }
            Event::Fenced { segment } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    live.fenced = true;
                }
            }
            Event::Trimmed { segment, through } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    let through = through.min(live.accepted);
                    while live.floor < through {
                        live.records.pop_front();
                        live.floor = Lsn(live.floor.0 + 1);
                    }
                }
            }
            Event::Dropped { segment } => {
                let accepted = match self.slots.get(&segment) {
                    Some(Slot::Live(live)) => live.accepted,
                    Some(Slot::Tombstone { accepted }) => *accepted,
                    None => Lsn(0),
                };
                self.slots.insert(segment, Slot::Tombstone { accepted });
            }
        }
    }

    /// Decides one request. Returns the reply and the events to persist
    /// (already applied to the state) before the reply is sent.
    pub fn step(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        request: SegRequest,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        if let SegRequest::Genesis { genesis } = request {
            return self.genesis(caller, now_ms, genesis);
        }
        let id = request.segment();
        let live = match self.slots.get_mut(&id) {
            None => return refused(SegRefusal::NotFound),
            Some(Slot::Tombstone { accepted }) => {
                let accepted = *accepted;
                return match request {
                    SegRequest::Fence { .. }
                    | SegRequest::Query { .. }
                    | SegRequest::Drop { .. } => (
                        SegReply::Fenced(SegState {
                            fenced: true,
                            accepted,
                            commit: accepted,
                            last_masking: Lsn(0),
                            floor: accepted,
                        }),
                        Vec::new(),
                    ),
                    _ => refused(SegRefusal::Fenced),
                };
            }
            Some(Slot::Live(live)) => live,
        };
        let writer = caller.key == live.genesis.writer;
        let scoped = in_scope(caller, &live.genesis);
        match request {
            SegRequest::Genesis { .. } => unreachable!("handled above"),
            SegRequest::Append {
                at,
                records,
                commit,
                ..
            } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                if live.fenced {
                    return refused(SegRefusal::Fenced);
                }
                live.last_heard = now_ms;
                let skip = match live.extension(at, &records) {
                    Ok(skip) => skip,
                    Err(refusal) => return refused(refusal),
                };
                live.commit = live.commit.max(commit);
                if skip == records.len() {
                    return (
                        SegReply::Accepted {
                            accepted: live.accepted,
                        },
                        Vec::new(),
                    );
                }
                let new: Vec<Record> = records.into_iter().skip(skip).collect();
                let from = Lsn(live.accepted.0 + 1);
                live.extend(new.iter().cloned());
                (
                    SegReply::Accepted {
                        accepted: live.accepted,
                    },
                    vec![Event::Accepted {
                        segment: id,
                        at: from,
                        records: new,
                    }],
                )
            }
            SegRequest::Beacon { commit, .. } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                if live.fenced {
                    return refused(SegRefusal::Fenced);
                }
                live.last_heard = now_ms;
                live.commit = live.commit.max(commit);
                (SegReply::State(live.state()), Vec::new())
            }
            SegRequest::Fence { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !writer && !live.fenced {
                    let silent = now_ms.saturating_sub(live.last_heard);
                    if silent < self.quiet_ms {
                        return refused(SegRefusal::NotSilent {
                            remaining_ms: self.quiet_ms - silent,
                        });
                    }
                }
                let events = if live.fenced {
                    Vec::new()
                } else {
                    live.fenced = true;
                    vec![Event::Fenced { segment: id }]
                };
                (SegReply::Fenced(live.state()), events)
            }
            SegRequest::Repair { at, records, .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !live.fenced {
                    return refused(SegRefusal::NotFenced);
                }
                let skip = match live.extension(at, &records) {
                    Ok(skip) => skip,
                    Err(refusal) => return refused(refusal),
                };
                if skip == records.len() {
                    return (SegReply::State(live.state()), Vec::new());
                }
                let new: Vec<Record> = records.into_iter().skip(skip).collect();
                let from = Lsn(live.accepted.0 + 1);
                live.extend(new.iter().cloned());
                (
                    SegReply::State(live.state()),
                    vec![Event::Accepted {
                        segment: id,
                        at: from,
                        records: new,
                    }],
                )
            }
            SegRequest::Query { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                (SegReply::State(live.state()), Vec::new())
            }
            SegRequest::Read { from, max, .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if from <= live.floor && from >= live.genesis.base {
                    return refused(SegRefusal::Trimmed { floor: live.floor });
                }
                let start = from.max(live.genesis.base).max(Lsn(live.floor.0 + 1));
                let records = (start.0..=live.accepted.0)
                    .take(max.min(super::wire::MAX_RECORDS) as usize)
                    .filter_map(|at| live.record(Lsn(at)).map(|r| (Lsn(at), r.clone())))
                    .collect();
                (
                    SegReply::Records {
                        state: live.state(),
                        records,
                    },
                    Vec::new(),
                )
            }
            SegRequest::Describe { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                (
                    SegReply::Described {
                        genesis: live.genesis.clone(),
                    },
                    Vec::new(),
                )
            }
            SegRequest::Trim { through, .. } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                let through = through.min(live.accepted);
                if through <= live.floor {
                    return (SegReply::State(live.state()), Vec::new());
                }
                while live.floor < through {
                    live.records.pop_front();
                    live.floor = Lsn(live.floor.0 + 1);
                }
                (
                    SegReply::State(live.state()),
                    vec![Event::Trimmed {
                        segment: id,
                        through,
                    }],
                )
            }
            SegRequest::Drop { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !live.fenced {
                    return refused(SegRefusal::NotFenced);
                }
                let state = live.state();
                self.slots.insert(
                    id,
                    Slot::Tombstone {
                        accepted: state.accepted,
                    },
                );
                (
                    SegReply::Fenced(state),
                    vec![Event::Dropped { segment: id }],
                )
            }
        }
    }

    fn genesis(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        genesis: SegmentGenesis,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        if !in_scope(caller, &genesis) {
            return refused(SegRefusal::NotInScope);
        }
        if genesis.format != journal_contract::next::log::LOG_FORMAT {
            return refused(SegRefusal::FormatUnsupported);
        }
        if !genesis.well_formed() {
            return refused(SegRefusal::Malformed);
        }
        // Q6(d): this keeper is a member under the zone its own certificate names.
        if !genesis
            .members
            .iter()
            .any(|m| m.keeper == self.keeper && m.zone == self.zone)
        {
            return refused(SegRefusal::NotMember);
        }
        let id = genesis.id();
        match self.slots.get(&id) {
            Some(Slot::Live(live)) if !live.fenced => return (SegReply::Created, Vec::new()),
            Some(_) => return refused(SegRefusal::Fenced),
            None => {}
        }
        if self.live() >= self.capacity {
            return refused(SegRefusal::Full);
        }
        let event = Event::Created { genesis };
        self.replay(event.clone(), now_ms);
        (SegReply::Created, vec![event])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use journal_contract::next::log::{DbId, DbRef, LOG_FORMAT, Member, NodeId, Predecessor};

    fn caller(key: u8) -> Caller {
        Caller {
            key: [key; 32],
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
        }
    }

    fn genesis(nonce: u128) -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(1),
            },
            writer: [1; 32],
            writer_node: NodeId(1),
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: ["a", "b", "c"]
                .iter()
                .zip(1..)
                .map(|(zone, k)| Member {
                    keeper: KeeperId(k),
                    zone: (*zone).to_owned(),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce,
        }
    }

    fn rec(b: &'static [u8]) -> Record {
        Record::plain(Bytes::from_static(b))
    }

    #[test]
    fn a_read_larger_than_one_wire_page_leaves_the_suffix_for_the_next_read() {
        use super::super::wire::{MAX_RECORDS, decode_reply, encode_reply};

        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16);
        let genesis = genesis(1);
        let segment = genesis.id();
        let writer = caller(1);
        assert_eq!(
            keeper.step(&writer, 0, SegRequest::Genesis { genesis }).0,
            SegReply::Created
        );
        let last = u64::from(MAX_RECORDS) + 1;
        let mut next = 1;
        while next <= last {
            let count = (last - next + 1).min(journal_contract::MAX_APPEND_RECORDS as u64);
            let accepted = Lsn(next + count - 1);
            let request = SegRequest::Append {
                segment,
                at: Lsn(next),
                records: vec![rec(b"r"); count as usize],
                commit: Lsn(0),
            };
            assert_eq!(keeper.step(&writer, 0, request).0, SegReply::Accepted { accepted });
            next = accepted.0 + 1;
        }

        let read = |from| SegRequest::Read { segment, from, max: MAX_RECORDS + 1 };
        let page = keeper.step(&writer, 0, read(Lsn(1))).0;
        assert_eq!(decode_reply(&encode_reply(&page)), Some(page.clone()));
        let SegReply::Records { records, .. } = page else { panic!("expected a read page") };
        assert_eq!(records.len(), MAX_RECORDS as usize);
        assert_eq!(records.last().map(|(at, _)| *at), Some(Lsn(u64::from(MAX_RECORDS))));

        let tail = keeper.step(&writer, 0, read(Lsn(last))).0;
        let SegReply::Records { records, .. } = tail else { panic!("expected the remaining record") };
        assert_eq!(records, vec![(Lsn(last), rec(b"r"))]);
    }

    #[test]
    fn appends_come_only_from_the_writer_and_stop_at_the_fence() {
        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16);
        let g = genesis(1);
        let id = g.id();
        assert_eq!(
            keeper
                .step(&caller(1), 0, SegRequest::Genesis { genesis: g })
                .0,
            SegReply::Created
        );
        let append = |at, r| SegRequest::Append {
            segment: id,
            at: Lsn(at),
            records: vec![r],
            commit: Lsn(0),
        };
        assert_eq!(
            keeper.step(&caller(2), 0, append(1, rec(b"x"))).0,
            SegReply::Refused(SegRefusal::NotWriter)
        );
        assert_eq!(
            keeper.step(&caller(1), 0, append(1, rec(b"a"))).0,
            SegReply::Accepted { accepted: Lsn(1) }
        );
        // A retry with the same bytes is idempotent; other bytes conflict.
        assert_eq!(
            keeper.step(&caller(1), 0, append(1, rec(b"a"))).0,
            SegReply::Accepted { accepted: Lsn(1) }
        );
        assert_eq!(
            keeper.step(&caller(1), 0, append(1, rec(b"z"))).0,
            SegReply::Refused(SegRefusal::Conflict { at: Lsn(1) })
        );
        assert_eq!(
            keeper.step(&caller(1), 0, append(3, rec(b"c"))).0,
            SegReply::Refused(SegRefusal::Gap { accepted: Lsn(1) })
        );
        // A non-writer must wait for silence; the writer may fence at once.
        assert_eq!(
            keeper
                .step(&caller(2), 500, SegRequest::Fence { segment: id })
                .0,
            SegReply::Refused(SegRefusal::NotSilent { remaining_ms: 500 })
        );
        let (reply, events) = keeper.step(&caller(2), 1000, SegRequest::Fence { segment: id });
        assert!(matches!(
            reply,
            SegReply::Fenced(SegState {
                fenced: true,
                accepted: Lsn(1),
                ..
            })
        ));
        assert_eq!(events, vec![Event::Fenced { segment: id }]);
        assert_eq!(
            keeper.step(&caller(1), 1000, append(2, rec(b"b"))).0,
            SegReply::Refused(SegRefusal::Fenced)
        );
        // Anyone in scope may fence a fenced segment again (no-op).
        assert!(matches!(
            keeper
                .step(&caller(3), 1000, SegRequest::Fence { segment: id })
                .0,
            SegReply::Fenced(_)
        ));
    }

    #[test]
    fn a_dropped_segment_leaves_a_tombstone() {
        let mut keeper = Segments::new(KeeperId(1), "a", 0, 16);
        let g = genesis(2);
        let id = g.id();
        keeper.step(&caller(1), 0, SegRequest::Genesis { genesis: g.clone() });
        assert_eq!(
            keeper
                .step(&caller(2), 0, SegRequest::Drop { segment: id })
                .0,
            SegReply::Refused(SegRefusal::NotFenced)
        );
        keeper.step(&caller(1), 0, SegRequest::Fence { segment: id });
        assert!(matches!(
            keeper
                .step(&caller(2), 0, SegRequest::Drop { segment: id })
                .0,
            SegReply::Fenced(_)
        ));
        assert_eq!(
            keeper
                .step(&caller(1), 0, SegRequest::Genesis { genesis: g })
                .0,
            SegReply::Refused(SegRefusal::Fenced)
        );
        assert_eq!(
            keeper
                .step(
                    &caller(1),
                    0,
                    SegRequest::Append {
                        segment: id,
                        at: Lsn(1),
                        records: vec![rec(b"late")],
                        commit: Lsn(0)
                    }
                )
                .0,
            SegReply::Refused(SegRefusal::Fenced)
        );
    }

    #[test]
    fn genesis_needs_three_zones_and_this_keepers_own_zone() {
        let mut keeper = Segments::new(KeeperId(1), "a", 0, 16);
        let mut g = genesis(3);
        g.members[2].zone = "b".to_owned();
        assert_eq!(
            keeper
                .step(&caller(1), 0, SegRequest::Genesis { genesis: g })
                .0,
            SegReply::Refused(SegRefusal::Malformed)
        );
        let mut elsewhere = Segments::new(KeeperId(1), "z", 0, 16);
        assert_eq!(
            elsewhere
                .step(
                    &caller(1),
                    0,
                    SegRequest::Genesis {
                        genesis: genesis(4)
                    }
                )
                .0,
            SegReply::Refused(SegRefusal::NotMember)
        );
    }

    #[test]
    fn repair_extends_only_a_fenced_prefix_and_replay_restores_state() {
        let mut keeper = Segments::new(KeeperId(1), "a", 0, 16);
        let g = genesis(5);
        let id = g.id();
        let mut log = Vec::new();
        let mut run = |keeper: &mut Segments, who: u8, request| {
            let (reply, events) = keeper.step(&caller(who), 0, request);
            log.extend(events);
            reply
        };
        run(&mut keeper, 1, SegRequest::Genesis { genesis: g.clone() });
        let repair = SegRequest::Repair {
            segment: id,
            at: Lsn(1),
            records: vec![rec(b"a"), Record::masking(Bytes::from_static(b"m"))],
        };
        assert_eq!(
            run(&mut keeper, 2, repair.clone()),
            SegReply::Refused(SegRefusal::NotFenced)
        );
        run(&mut keeper, 2, SegRequest::Fence { segment: id });
        assert!(matches!(
            run(&mut keeper, 2, repair),
            SegReply::State(SegState {
                accepted: Lsn(2),
                last_masking: Lsn(2),
                ..
            })
        ));
        let mut restarted = Segments::new(KeeperId(1), "a", 0, 16);
        for event in log {
            restarted.replay(event, 0);
        }
        assert_eq!(restarted.state(id), keeper.state(id));
    }
}
