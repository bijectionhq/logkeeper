use logkeeper_contract::{Lsn, PlainBatch, Record, SegmentGenesis, SegmentId};
use logkeeper_law as law;
use logkeeper_proto::{Event, SegRefusal, SegReply, SegRequest, SegState};

use super::{Caller, Segments, Slot, in_scope, live::Live, refused, tombstone};

impl Segments {
    pub fn live(&self) -> usize {
        self.live_count
    }

    /// The published state is immutable to queries while a batch is syncing.
    pub(crate) fn read_durable(&self, caller: &Caller, request: SegRequest) -> SegReply {
        if let SegRequest::Advances { scope, intervals, limit } = &request {
            return self.read_advances(caller, scope, intervals, *limit);
        }
        let id = request.segment().expect("a segment read names a segment");
        let live = match self.slots.get(&id) {
            None => return SegReply::Refused(SegRefusal::NotFound),
            Some(Slot::Tombstone { accepted, commit, last_masking, .. }) => {
                return if matches!(request, SegRequest::Query { .. }) {
                    SegReply::Fenced(tombstone(*accepted, *commit, *last_masking))
                } else {
                    SegReply::Refused(SegRefusal::Fenced)
                };
            }
            Some(Slot::Live(live)) => live,
        };
        let scoped = in_scope(caller, &live.genesis);
        let key = caller.key == live.genesis.writer;
        let writer = law::writer_authorized(key, scoped);
        if key && !writer {
            return SegReply::Refused(SegRefusal::NotInScope);
        }
        match request {
            SegRequest::Query { .. } => Self::query(live, writer, scoped).0,
            SegRequest::Read { from, max, .. } => Self::read(live, writer, scoped, from, max).0,
            SegRequest::Describe { .. } => Self::describe(live, writer, scoped).0,
            SegRequest::PlainBatch { at, .. } => Self::plain_batch(live, writer, scoped, at).0,
            _ => unreachable!("only read requests use the published state"),
        }
    }

    pub fn state(&self, segment: SegmentId) -> Option<SegState> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(live.state()),
            Slot::Tombstone {
                accepted,
                commit,
                last_masking,
                ..
            } => Some(tombstone(*accepted, *commit, *last_masking)),
        }
    }

    pub fn list(&self) -> Vec<(SegmentId, SegState)> {
        self.slots
            .keys()
            .filter_map(|id| Some((*id, self.state(*id)?)))
            .collect()
    }

    pub fn genesis_of(&self, segment: SegmentId) -> Option<&SegmentGenesis> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(live.genesis.as_ref()),
            Slot::Tombstone { .. } => None,
        }
    }

    pub(super) fn query(live: &Live, writer: bool, scoped: bool) -> (SegReply, Vec<Event>) {
        if !writer && !scoped {
            return refused(SegRefusal::NotInScope);
        }
        if let Err(refusal) = live.check_state_plain() {
            return refused(refusal);
        }
        (SegReply::State(live.state()), Vec::new())
    }

    pub(super) fn read(
        live: &Live,
        writer: bool,
        scoped: bool,
        from: Lsn,
        max: u32,
    ) -> (SegReply, Vec<Event>) {
        if !writer && !scoped {
            return refused(SegRefusal::NotInScope);
        }
        if from < live.base {
            return refused(SegRefusal::Trimmed { base: live.base });
        }
        let start = from.max(live.base);
        let mut records: Vec<(Lsn, Record)> = Vec::new();
        for at in
            (start.0..=live.accepted.0).take(max.min(logkeeper_proto::MAX_RECORDS) as usize)
        {
            if let Some(record) = live.held(Lsn(at)) {
                records.push((Lsn(at), record.clone()));
            } else {
                break;
            }
        }
        let chain = live
            .chain_at(Lsn(start.0 - 1))
            .unwrap_or_default();
        let end = records
            .last()
            .map_or(Lsn(live.base.0.saturating_sub(1)), |(at, _)| *at);
        let mut seals = Vec::new();
        let mut plain_prefix = Vec::new();
        if start <= end {
            for (_, seal) in live.seals.range(start..) {
                if seal.previous_last >= end {
                    break;
                }
                if let Err(refusal) = live.check_plain(seal, Lsn(0), &[]) {
                    return refused(refusal);
                }
                if seal.last > end {
                    break;
                }
                if seals.is_empty() && seal.previous_last < start {
                    plain_prefix.extend((seal.previous_last.0 + 1..start.0).map(|at| {
                        live.plain_commit(Lsn(at)).expect("checked above")
                    }));
                }
                seals.push(*seal);
            }
        }
        (
            SegReply::Records {
                state: live.state(),
                chain,
                records,
                seals,
                plain_prefix,
            },
            Vec::new(),
        )
    }

    pub(super) fn plain_batch(live: &Live, writer: bool, scoped: bool, at: Lsn) -> (SegReply, Vec<Event>) {
        if !writer && !scoped {
            return refused(SegRefusal::NotInScope);
        }
        let Some((_, seal)) = live.seals.range(at..).next().filter(|(_, seal)| seal.holds(at)) else {
            return refused(SegRefusal::NotFound);
        };
        let Some(commits) = live.batch_commits(seal, Lsn(0), &[])
            .filter(|commits| seal.matches_plain_commits(commits.iter().copied()))
        else {
            return refused(SegRefusal::PlainRootMismatch { seal: *seal });
        };
        (SegReply::PlainBatch(PlainBatch { seal: *seal, commits }), Vec::new())
    }

    pub(super) fn describe(live: &Live, writer: bool, scoped: bool) -> (SegReply, Vec<Event>) {
        if !writer && !scoped {
            return refused(SegRefusal::NotInScope);
        }
        (
            SegReply::Described {
                genesis: live.genesis.as_ref().clone(),
            },
            Vec::new(),
        )
    }
}
