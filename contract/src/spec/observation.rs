//! Check observations using the committed cut and borrowed payload views.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use super::{
    Holder, matches_page, page_count, permits_linear_view, permits_retained, permits_trimmed,
    shadow_bounds, witnessed_seal,
};

#[derive(Clone, Copy)]
pub(crate) struct Cut {
    pub(crate) head: u64,
    pub(crate) floor: u64,
    pub(crate) ended: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Head {
    pub(crate) cut: Cut,
    pub(crate) epoch: Option<u64>,
    pub(crate) custody: Option<bool>,
    pub(crate) mine: bool,
    pub(crate) retained: Option<u64>,
}

pub(crate) struct State<'a> {
    pub(crate) head: u64,
    pub(crate) floor: u64,
    pub(crate) ended: Option<u64>,
    pub(crate) seals: &'a [(u64, Holder)],
    pub(crate) retained: u64,
    pub(crate) proposal: u128,
    pub(crate) may_write: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Query {
    Linearizable,
    Acknowledged,
    Page { from: u64, max: usize },
}

pub(crate) enum Reply<'a> {
    Unknown,
    NotFound,
    Trimmed(u64),
    Head {
        reported: Head,
        prefix_bytes: u128,
    },
    Page {
        cut: Cut,
        expected: &'a [&'a [u8]],
        records: &'a [(u64, &'a [u8])],
    },
    Other,
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(crate) open spec fn spec_view(state: &State) -> Head {
        let n = state.seals@.len();
        let seal = if n == 0 { None } else { Some(state.seals@[n as int - 1]) };
        let (epoch, custody, mine) = match seal {
            None => (None, None, false),
            Some((epoch, Holder::Session(proposal))) =>
                (Some(epoch), Some(false), state.may_write && proposal == state.proposal),
            Some((epoch, Holder::Custody(_))) => (Some(epoch), Some(true), false),
        };
        Head {
            cut: Cut { head: state.head, floor: state.floor, ended: state.ended.is_some() },
            epoch,
            custody,
            mine,
            retained: Some(state.retained),
        }
    }

    pub(crate) open spec fn shadow(state: &State, cut: Cut) -> bool {
        cut.head <= state.head && 1 <= cut.floor <= state.floor
            && cut.floor as int <= cut.head as int + 1
            && (!cut.ended || state.ended == Some(cut.head))
    }

    pub(crate) open spec fn spec_permits(
        state: Option<&State>,
        query: Query,
        reply: &Reply,
    ) -> bool {
        if (reply matches Reply::Unknown) {
            true
        } else if let Some(state) = state {
            match (query, reply) {
                (Query::Linearizable, Reply::Head { reported, .. }) => {
                    let expected = spec_view(state);
                    reported.cut == expected.cut
                        && reported.epoch == expected.epoch
                        && reported.custody == expected.custody
                        && reported.mine == expected.mine
                        && (!expected.mine || reported.retained == expected.retained)
                },
                (Query::Acknowledged, Reply::Head { reported, prefix_bytes }) =>
                    !reported.mine && shadow(state, reported.cut)
                        && (!spec_view(state).mine
                            || (reported.retained matches Some(bytes) && bytes as int == *prefix_bytes as int))
                        && match (reported.epoch, reported.custody) {
                            (None, None) => true,
                            (Some(epoch), Some(custody)) => exists|i: int|
                                0 <= i < state.seals@.len()
                                    && (#[trigger] state.seals@[i]).0 == epoch
                                    && (state.seals@[i].1 matches Holder::Custody(_)) == custody,
                            _ => false,
                        },
                (Query::Page { from, .. }, Reply::Trimmed(floor)) =>
                    from < *floor && *floor <= state.floor,
                (Query::Page { from, max }, Reply::Page { cut, expected, records }) => {
                    let available = if from > cut.head { 0 } else { cut.head as int + 1 - from as int };
                    let count = if max as int <= available { max as int } else { available };
                    shadow(state, *cut) && from >= cut.floor
                        && expected@.len() == count && records@.len() == count
                        && forall|i: int| 0 <= i < count ==>
                            (#[trigger] records@[i]).0 as int == from as int + i
                                && records@[i].1@ == expected@[i]@
                },
                _ => false,
            }
        } else {
            reply matches Reply::NotFound
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_view(state)))]
pub(crate) fn view(state: &State<'_>) -> Head {
    let n = state.seals.len();
    let (epoch, custody, mine) = if n == 0 {
        (None, None, false)
    } else {
        let (epoch, holder) = state.seals[n - 1];
        match holder {
            Holder::Session(proposal) => (
                Some(epoch),
                Some(false),
                state.may_write && proposal == state.proposal,
            ),
            Holder::Custody(_) => (Some(epoch), Some(true), false),
        }
    };
    Head {
        cut: Cut {
            head: state.head,
            floor: state.floor,
            ended: state.ended.is_some(),
        },
        epoch,
        custody,
        mine,
        retained: Some(state.retained),
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == shadow(state, cut)))]
fn within_committed(state: &State<'_>, cut: Cut) -> bool {
    shadow_bounds(
        state.head,
        state.floor,
        state.ended,
        cut.head,
        cut.floor,
        cut.ended,
    )
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_permits(state, query, reply)))]
pub(crate) fn permits(state: Option<&State<'_>>, query: Query, reply: &Reply<'_>) -> bool {
    if matches!(reply, Reply::Unknown) {
        return true;
    }
    let Some(state) = state else {
        return matches!(reply, Reply::NotFound);
    };
    match (query, reply) {
        (Query::Linearizable, Reply::Head { reported, .. }) => {
            let expected = view(state);
            let epoch_matches = match (reported.epoch, expected.epoch) {
                (Some(reported), Some(expected)) => reported == expected,
                (None, None) => true,
                _ => false,
            };
            let tenure_matches = match (reported.custody, expected.custody) {
                (Some(reported), Some(expected)) => reported == expected,
                (None, None) => true,
                _ => false,
            };
            let header_matches = reported.cut.head == expected.cut.head
                && reported.cut.floor == expected.cut.floor
                && reported.cut.ended == expected.cut.ended
                && epoch_matches
                && tenure_matches
                && reported.mine == expected.mine;
            permits_linear_view(
                header_matches,
                expected.mine,
                reported.retained,
                state.retained,
            )
        }
        (
            Query::Acknowledged,
            Reply::Head {
                reported,
                prefix_bytes,
            },
        ) => {
            !reported.mine
                && within_committed(state, reported.cut)
                && (!view(state).mine || permits_retained(reported.retained, *prefix_bytes))
                && witnessed_seal(state.seals, reported.epoch, reported.custody)
        }
        (Query::Page { from, .. }, Reply::Trimmed(floor)) => {
            permits_trimmed(from, *floor, state.floor)
        }
        (
            Query::Page { from, max },
            Reply::Page {
                cut,
                expected,
                records,
            },
        ) => {
            within_committed(state, *cut)
                && from >= cut.floor
                && expected.len() == page_count(cut.head, from, max)
                && matches_page(from, expected, records)
        }
        _ => false,
    }
}

#[cfg(not(verus_keep_ghost))]
pub(super) mod projected {
    use crate::next::{Epoch, JournalError, Lsn, Mode, Result, Tenure, View};

    use super::{Cut, Head, Query, Reply, State};
    use crate::spec::{
        committed,
        model::{Live, Obs, Session, Stream, Value, unknown},
        page_count,
    };

    fn state<'a>(live: &'a Live, session: &Session) -> State<'a> {
        State {
            head: live.head().0,
            floor: live.floor().0,
            ended: live.state.ended,
            seals: &live.state.seals,
            retained: live.state.retained,
            proposal: session.proposal,
            // Proposals are fresh per handle: only the claiming session's
            // proposal can match a `Holder::Session`. A released tenure no
            // longer holds the view.
            may_write: live.released().is_none(),
        }
    }

    pub(in crate::spec) fn view(stream: &Stream, session: &Session) -> Option<View> {
        let live = stream.live()?;
        let head = super::view(&state(live, session));
        Some(View {
            head: Lsn(head.cut.head),
            floor: Lsn(head.cut.floor),
            epoch: head.epoch.map(Epoch),
            tenure: head.custody.map(|custody| {
                if custody {
                    Tenure::Custody
                } else {
                    Tenure::Writer
                }
            }),
            mine: head.mine,
            ended: head.cut.ended,
            retained_bytes: head.retained,
            writer: live.writer(),
            holder_node: live.holder_node(),
            released: live.released().is_some(),
            released_to: live.released().flatten(),
            writer_scope: live.tail().writer_scope.clone(),
            archived: live.archived(),
            fork: live.root().spec().fork,
            last_masking: live.last_masking(Lsn(head.cut.head)),
        })
    }

    pub(in crate::spec) fn permits(
        stream: &Stream,
        session: &Session,
        observation: &Obs,
        result: &Result<Value>,
    ) -> bool {
        let live = stream.live();
        let from = match *observation {
            Obs::Head(_) => None,
            Obs::Read(from, _) => Some(from),
        };
        // Admission (CONTRACT §5): `Unauthorized` exactly when the session's
        // scope may not read every segment the observation spans.
        let admitted = live.is_none_or(|live| live.may_read(session, from));
        match result {
            Err(JournalError::Unauthorized) => return !admitted,
            Err(error) if unknown(error) => return true,
            _ if !admitted => return false,
            _ => {}
        }
        if let (Some(live), Ok(Value::View(reported))) = (live, result) {
            // A Writer tenure names the key that sealed it, and the archive cut never passes the head nor falls below an
            // acknowledged `Durability::Archived` append.
            let writer_ok = match reported.epoch {
                None => reported.writer.is_none(),
                Some(_) if reported.tenure == Some(Tenure::Custody) => true,
                Some(_) => reported.writer.is_some(),
            };
            // History labels name sessions, not certificates: the key's
            // value is not compared with the label's.
            if !writer_ok
                || reported.archived > reported.head
                || reported.archived < live.acked()
                || reported.released_to.is_some() && !reported.released
            {
                return false;
            }
            // CONTRACT §5a: never below the committed masking records up to
            // the reported head; above them only from an uncommitted tail,
            // and never above the head.
            if reported.head <= live.head()
                && (reported.last_masking < live.last_masking(reported.head)
                    || reported.last_masking > reported.head)
            {
                return false;
            }
            // `head_lin` reports the current tenure's claimer, release and
            // the tail's writer scope. Like keys, node ids come from
            // certificates, so only their presence is compared.
            if matches!(observation, Obs::Head(Mode::Linearizable))
                && (reported.holder_node.is_some() != live.holder_node().is_some()
                    || reported.released != live.released().is_some()
                    || reported.released_to != live.released().flatten()
                    || reported.writer_scope != live.tail().writer_scope)
            {
                return false;
            }
        }
        let projected = live.map(|live| state(live, session));
        let state = projected.as_ref();
        let query = match *observation {
            Obs::Head(Mode::Linearizable) => Query::Linearizable,
            Obs::Head(Mode::Acknowledged) => Query::Acknowledged,
            Obs::Read(from, max) => Query::Page { from: from.0, max },
        };
        let reply = match result {
            Err(error) if unknown(error) => Reply::Unknown,
            Err(JournalError::NotFound) => Reply::NotFound,
            Err(JournalError::Trimmed { floor }) => Reply::Trimmed(floor.0),
            Ok(Value::View(reported)) => {
                let prefix_bytes = if matches!(query, Query::Acknowledged)
                    && state.is_some_and(|state| super::view(state).mine)
                {
                    live.map_or(0, |live| {
                        let count = page_count(reported.head.0, reported.floor.0, usize::MAX);
                        committed::slice(&live.state.log, reported.floor.0.saturating_sub(1), count)
                            .iter()
                            .map(|(_, record)| record.len() as u128)
                            .sum()
                    })
                } else {
                    0
                };
                Reply::Head {
                    reported: Head {
                        cut: Cut {
                            head: reported.head.0,
                            floor: reported.floor.0,
                            ended: reported.ended,
                        },
                        epoch: reported.epoch.map(|epoch| epoch.0),
                        custody: reported.tenure.map(|tenure| tenure == Tenure::Custody),
                        mine: reported.mine,
                        retained: reported.retained_bytes,
                    },
                    prefix_bytes,
                }
            }
            Ok(Value::Page(page)) => {
                let expected: Vec<_> = match (live, query) {
                    (Some(live), Query::Page { from, max }) => {
                        let count = page_count(page.head.0, from, max);
                        committed::slice(&live.state.log, from.saturating_sub(1), count)
                            .iter()
                            .map(|(_, bytes)| bytes.as_ref())
                            .collect()
                    }
                    _ => Vec::new(),
                };
                let records: Vec<_> = page
                    .records
                    .iter()
                    .map(|(position, bytes)| (position.0, bytes.as_ref()))
                    .collect();
                return super::permits(
                    state,
                    query,
                    &Reply::Page {
                        cut: Cut {
                            head: page.head.0,
                            floor: page.floor.0,
                            ended: page.ended,
                        },
                        expected: &expected,
                        records: &records,
                    },
                );
            }
            _ => Reply::Other,
        };
        super::permits(state, query, &reply)
    }
}
