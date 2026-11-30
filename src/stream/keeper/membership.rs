use std::{
    collections::{BTreeSet, HashMap},
    io,
    ops::Bound::{Excluded, Unbounded},
};

use super::state::Stream;
use crate::stream::wire::{Identity, KeeperId, LIST_MAX, Reply, Request, StreamId};

/// Derived from committed and still-pending placements on the local chains.
#[derive(Default)]
pub(super) struct Membership {
    by_member: HashMap<KeeperId, BTreeSet<StreamId>>,
}

#[derive(Default, PartialEq, Eq)]
struct Placements {
    committed: Option<[KeeperId; 3]>,
    pending: Vec<[KeeperId; 3]>,
}

impl Placements {
    fn of(stream: &Stream) -> Self {
        let mut ensembles = discoverable_ensembles(stream);
        Self {
            committed: ensembles.next(),
            pending: ensembles.collect(),
        }
    }

    fn members(&self) -> impl Iterator<Item = KeeperId> + '_ {
        self.committed
            .iter()
            .chain(&self.pending)
            .flatten()
            .copied()
    }
}

impl Membership {
    pub fn rebuild(streams: &HashMap<StreamId, Stream>) -> Self {
        let mut membership = Self::default();
        for (&id, stream) in streams {
            membership.update(id, Placements::default(), Placements::of(stream));
        }
        membership
    }

    pub fn apply(
        &mut self,
        id: StreamId,
        stream: &mut Stream,
        keeper: KeeperId,
        request: Request,
        identity: Option<Identity>,
    ) -> io::Result<Reply> {
        let before = Placements::of(stream);
        let reply = stream.apply(keeper, request, identity)?;
        self.update(id, before, Placements::of(stream));
        Ok(reply)
    }

    fn update(&mut self, id: StreamId, before: Placements, after: Placements) {
        if before == after {
            return;
        }
        for member in before.members() {
            if after.members().any(|candidate| candidate == member) {
                continue;
            }
            if let Some(ids) = self.by_member.get_mut(&member) {
                ids.remove(&id);
                if ids.is_empty() {
                    self.by_member.remove(&member);
                }
            }
        }
        for member in after.members() {
            if !before.members().any(|candidate| candidate == member) {
                self.by_member.entry(member).or_default().insert(id);
            }
        }
    }

    pub fn list(
        &self,
        streams: &HashMap<StreamId, Stream>,
        cursor: StreamId,
        member: KeeperId,
        max: u32,
    ) -> Reply {
        let max = max.min(LIST_MAX) as usize;
        let Some(ids) = self.by_member.get(&member).filter(|_| max != 0) else {
            return Reply::Listed {
                streams: Vec::new(),
            };
        };
        Reply::Listed {
            streams: ids
                .range((Excluded(cursor), Unbounded))
                .take(max)
                .map(|id| {
                    let ensemble = discoverable_ensembles(&streams[id])
                        .find(|ensemble| ensemble.contains(&member))
                        .expect("indexed ensemble");
                    (*id, ensemble)
                })
                .collect(),
        }
    }
}

fn discoverable_ensembles(stream: &Stream) -> impl Iterator<Item = [KeeperId; 3]> + '_ {
    stream
        .chain
        .iter()
        .filter(|_| !stream.deleted)
        .flat_map(|chain| chain.ensembles_from(stream.view.chain_head))
        .map(|ensemble| ensemble.map(|member| member.keeper))
}
