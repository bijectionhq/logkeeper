use std::{
    collections::{BTreeSet, HashMap},
    io,
    ops::Bound::{Excluded, Unbounded},
};

use super::state::Stream;
use crate::stream::wire::{Identity, KeeperId, LIST_MAX, Reply, Request, StreamId};

/// Derived from the local chains, with an ordered set of copies per member.
/// Learners and departed copies are included under the members their chains name.
#[derive(Default)]
pub(super) struct Membership {
    by_member: HashMap<KeeperId, BTreeSet<StreamId>>,
}

impl Membership {
    pub fn rebuild(streams: &HashMap<StreamId, Stream>) -> Self {
        let mut membership = Self::default();
        for (&id, stream) in streams {
            membership.update(id, None, listed_ensemble(stream));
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
        let before = listed_ensemble(stream);
        let reply = stream.apply(keeper, request, identity)?;
        self.update(id, before, listed_ensemble(stream));
        Ok(reply)
    }

    fn update(
        &mut self,
        id: StreamId,
        before: Option<[KeeperId; 3]>,
        after: Option<[KeeperId; 3]>,
    ) {
        if before == after {
            return;
        }
        for member in before.into_iter().flatten() {
            if after.is_some_and(|members| members.contains(&member)) {
                continue;
            }
            if let Some(ids) = self.by_member.get_mut(&member) {
                ids.remove(&id);
                if ids.is_empty() {
                    self.by_member.remove(&member);
                }
            }
        }
        for member in after.into_iter().flatten() {
            if !before.is_some_and(|members| members.contains(&member)) {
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
                .map(|id| (*id, streams[id].ensemble().expect("indexed ensemble")))
                .collect(),
        }
    }
}

fn listed_ensemble(stream: &Stream) -> Option<[KeeperId; 3]> {
    if stream.deleted {
        return None;
    }
    stream.ensemble()
}
