//! Run the keeper reducer with resident payloads and synchronous persistence in
//! tests. Each call is its own round: a change is signed with the keeper's
//! [`test_history`](super::test_history) key, and the reply carries the shares.

use std::collections::HashMap;

use journal_history::merkle::Frontier;

use super::{
    History, Limits, ledger, membership::Membership, round,
    rules::Decision,
    state::{self, ExtentReader, Stream},
    test_history,
};
use crate::stream::{codec, wire::*};

#[derive(Default)]
pub(crate) struct Memory {
    streams: HashMap<StreamId, Stream>,
    membership: Membership,
    /// The leaves through each stream's head, while no gap interrupts them.
    frontiers: HashMap<StreamId, Frontier>,
    history: Option<History>,
}

impl Memory {
    /// Replace this keeper's history keys, as a restart with a new key does.
    #[cfg(test)]
    pub(crate) fn set_history(&mut self, history: History) {
        self.history = Some(history);
    }

    /// The ensemble `id`'s chain names after its tail.
    pub(crate) fn ensemble(&self, id: StreamId) -> Option<[KeeperId; 3]> {
        self.streams.get(&id)?.ensemble()
    }

    pub(crate) fn view(&self, id: StreamId) -> Option<&StreamView> {
        self.streams.get(&id).map(|stream| &stream.view)
    }

    pub(crate) fn call(
        &mut self,
        keeper: KeeperId,
        identity: &Identity,
        request: Request,
        limits: &Limits,
    ) -> Reply {
        if let Request::List {
            cursor,
            member,
            max,
        } = request
        {
            return self.membership.list(&self.streams, cursor, member, max);
        }
        if matches!(
            request,
            Request::Leaves { .. }
                | Request::Path { .. }
                | Request::Consistency { .. }
                | Request::HeadShare { .. }
                | Request::Damaged { .. }
                | Request::Restore { .. }
        ) {
            return Reply::Refused(Refusal::Unauthorized);
        }
        let history = self.history.get_or_insert_with(|| test_history(keeper));
        let id = codec::stream(&request);
        let assigned = match &request {
            Request::Append { at, entries, .. } => {
                super::rules::last(*at, state::record_count(entries))
            }
            Request::Sync {
                from,
                entries,
                complete: true,
                ..
            } => super::rules::last(*from, state::record_count(entries)),
            _ => None,
        };
        let stream = self.streams.get(&id);
        let mut reader = ExtentReader::default();
        let (mut reply, changed) = match state::decide(
            stream,
            keeper,
            history.public(),
            &request,
            identity,
            true,
            limits,
            &mut reader,
        )
        .unwrap()
        {
            Decision::Reply(reply) => (reply, false),
            Decision::Persist => (
                self.membership
                    .apply(
                        id,
                        self.streams.entry(id).or_default(),
                        keeper,
                        request,
                        Some(identity.clone()),
                    )
                    .unwrap(),
                true,
            ),
            Decision::Page { through } => {
                let (Request::Read { from, max, .. } | Request::Recover { from, max, .. }) =
                    &request
                else {
                    unreachable!()
                };
                let stream = stream.unwrap();
                return if matches!(request, Request::Recover { .. }) {
                    stream.recover(id, *from, *max, through, &mut reader).unwrap()
                } else {
                    stream.page(*from, *max, through, &mut reader).unwrap()
                };
            }
        };
        let Some(state) = self.streams.get_mut(&id) else {
            return reply;
        };
        let frontier = self.frontiers.entry(id).or_default();
        if state.deleted || state.departed {
            *frontier = Frontier::default();
        }
        while frontier.size() < state.view.head.0 && frontier.size() + 1 >= state.view.floor.0 {
            let at = Lsn(frontier.size() + 1);
            let Ok(leaf) = ledger::leaf_of(state, id, at, &mut reader) else {
                break;
            };
            frontier.push(leaf.hash());
        }
        let complete = frontier.size() == state.view.head.0;
        let mut items = Vec::new();
        if changed {
            let root = complete.then(|| frontier.root());
            items.extend(round::statements(keeper, history, id, state, state.signed, root));
            state.signed = (state.view.head, state.view.chain_head);
        }
        let admission = assigned.and_then(|assigned| {
            round::admission(keeper, history, id, state, assigned, complete)
        });
        let with_admission = admission.is_some();
        items.extend(admission);
        let mut shares = if items.is_empty() {
            Vec::new()
        } else {
            round::sign(keeper, history, &items)
        };
        let admission = with_admission.then(|| shares.pop().expect("an admission share"));
        let certificates = round::certificates(id, &items, &shares);
        round::attach(&mut reply, &certificates, admission);
        if let Reply::Sealed { view, .. } | Reply::Checked(view) = &mut reply {
            view.ledger_complete = frontier.size() + 1 >= state.view.floor.0;
            view.idle_ms = state.idle_ms();
        }
        round::keep(keeper, &mut self.streams, &items, &shares);
        reply
    }
}
