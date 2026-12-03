//! Decide contract mutations over the committed state and borrowed record facts.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use super::{
    CreateDecision, EndDecision, Holder, SealDecision, TrimDecision, append_last,
    append_state_refusals, arg_ok, decide_create, decide_end, decide_seal, decide_trim,
    finish_success, overlap_count, quota_admits,
};

#[derive(Clone, Copy)]
pub(crate) struct State {
    pub(crate) head: u64,
    pub(crate) floor: u64,
    pub(crate) sealed: Option<(u64, Holder)>,
    pub(crate) ended: Option<u64>,
    pub(crate) retained: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) max_batch: usize,
    pub(crate) quota: u64,
}

#[derive(Clone, Copy)]
pub(crate) enum Mutation {
    Create(u128),
    /// A claim of `holder`'s kind at `epoch`. Release and quiet admission
    /// is decided by the shell from keeper facts the model does not keep.
    Claim {
        epoch: u64,
        holder: Holder,
    },
    Append {
        epoch: u64,
        at: u64,
        count: usize,
        any_record_too_large: bool,
        total_bytes: u128,
        matching: bool,
        added_bytes: u128,
    },
    Trim {
        epoch: u64,
        through: u64,
    },
    End {
        epoch: u64,
        size: u64,
    },
    /// Continue the log on a new segment at the head, under the caller's tenure.
    Extend {
        epoch: u64,
    },
    /// The tenure's own end, under the caller's tenure.
    Release {
        epoch: u64,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Caller {
    pub(crate) authorized: bool,
    /// The tenure this session holds or claims: its proposal and kind.
    pub(crate) holder: Holder,
    pub(crate) adopted: Option<u64>,
}

#[derive(Clone, Copy)]
pub(crate) enum Refusal {
    Unauthorized,
    NotFound,
    Fenced { epoch: u64, custody: bool },
    Ended(u64),
    Full,
    Trimmed(u64),
    Conflict(u64),
    RecordCount,
    RecordBytes,
    BatchBytes,
}

#[derive(Clone, Copy)]
pub(crate) enum Value {
    Unit,
    Stream(u128),
    Position(u64),
}

#[derive(Clone, Copy)]
pub(crate) enum Change {
    Create,
    Claim(u64, Holder),
    Append { from: u64, skip: usize, epoch: u64 },
    Trim(u64),
    End(u64),
    /// A new segment starts at the given virtual head.
    Extend(u64),
    /// The current tenure, at this epoch, committed its release.
    Release(u64),
}

#[derive(Clone, Copy)]
pub(crate) struct Success {
    pub(crate) value: Value,
    pub(crate) change: Option<Change>,
}

pub(crate) struct Plan {
    pub(crate) refusals: Vec<Refusal>,
    pub(crate) success: Option<Success>,
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(crate) struct Expected {
        pub(crate) refusals: Seq<Refusal>,
        pub(crate) success: Option<Success>,
    }

    pub(crate) open spec fn reject_when(reason: Refusal, condition: bool) -> Seq<Refusal> {
        if condition { seq![reason] } else { Seq::empty() }
    }

    pub(crate) open spec fn answer(
        refusals: Seq<Refusal>,
        value: Value,
        change: Option<Change>,
    ) -> Expected {
        Expected {
            refusals,
            success: if refusals.len() == 0 { Some(Success { value, change }) } else { None },
        }
    }

    pub(crate) open spec fn fence_reason(sealed: Option<(u64, Holder)>, epoch: u64) -> Refusal {
        match sealed {
            Some((current, holder)) if current >= epoch =>
                Refusal::Fenced { epoch: current, custody: holder matches Holder::Custody(_) },
            _ => Refusal::Fenced { epoch, custody: false },
        }
    }

    pub(crate) open spec fn holding(sealed: Option<(u64, Holder)>, caller: Caller, epoch: u64) -> bool {
        caller.adopted == Some(epoch) || sealed == Some((epoch, caller.holder))
    }

    pub(crate) open spec fn last(at: u64, count: usize) -> Option<u64> {
        let n = at as int + (if count == 0 { 0 } else { count as int - 1 });
        if n < u64::MAX { Some(n as u64) } else { None }
    }

    pub(crate) open spec fn overlap(head: u64, at: u64, count: usize) -> int {
        let offset = if at == 0 { 0 } else { at as int - 1 };
        let present = if head as int >= offset { head as int - offset } else { 0 };
        if present < count as int { present } else { count as int }
    }

    pub(crate) open spec fn spec_decide(
        limits: Limits,
        state: Option<State>,
        caller: Caller,
        mutation: Mutation,
    ) -> Expected {
        let authorization = reject_when(Refusal::Unauthorized, !caller.authorized);
        match mutation {
            Mutation::Create(id) => {
                let ended = match state {
                    Some(State { ended: Some(size), .. }) => seq![Refusal::Ended(size)],
                    _ => Seq::empty(),
                };
                answer(authorization + ended, Value::Stream(id),
                    if state.is_none() { Some(Change::Create) } else { None })
            },
            Mutation::Append { epoch, at, count, any_record_too_large, total_bytes, matching, added_bytes } => {
                let head = match state { None => 0, Some(s) => s.head };
                let ending = last(at, count);
                let arguments = authorization
                    + reject_when(Refusal::Conflict(head), count == 0 || ending.is_none())
                    + reject_when(Refusal::RecordCount, count > 4096)
                    + reject_when(Refusal::RecordBytes, any_record_too_large)
                    + reject_when(Refusal::BatchBytes, count > 1 && total_bytes as int > limits.max_batch as int);
                match state {
                    None => Expected { refusals: arguments.push(Refusal::NotFound), success: None },
                    Some(s) => {
                        let skip = overlap(s.head, at, count);
                        let adds = skip < count as int;
                        let fenced = reject_when(fence_reason(s.sealed, epoch), !holding(s.sealed, caller, epoch));
                        let ended = match s.ended {
                            Some(_) if adds => seq![Refusal::Ended(s.head)],
                            _ => Seq::empty(),
                        };
                        let invalid = at == 0 || at as int > s.head as int + 1;
                        let full = reject_when(Refusal::Full,
                            adds && !invalid && s.retained as int + added_bytes as int > limits.quota as int);
                        let trimmed = reject_when(Refusal::Trimmed(s.floor), at < s.floor);
                        let conflicts = reject_when(Refusal::Conflict(s.head), invalid || (at <= s.head && !matching));
                        let change = if adds {
                            Some(Change::Append { from: (s.head + 1) as u64, skip: skip as usize, epoch })
                        } else { None };
                        answer(arguments + fenced + ended + full + trimmed + conflicts,
                            Value::Position(match ending { Some(last) => last, None => s.head }), change)
                    },
                }
            },
            _ => match state {
                None => Expected { refusals: authorization.push(Refusal::NotFound), success: None },
                Some(s) => match mutation {
                    Mutation::Claim { epoch, holder } => {
                        let refused = match s.sealed {
                            Some((sealed, current)) => sealed > epoch || (sealed == epoch && current != holder),
                            None => false,
                        };
                        let install = match s.sealed {
                            Some((sealed, _)) => epoch > sealed,
                            None => true,
                        };
                        let ended = match s.ended {
                            Some(size) => seq![Refusal::Ended(size)],
                            None => Seq::empty(),
                        };
                        answer(authorization + reject_when(fence_reason(s.sealed, epoch), refused) + ended,
                            Value::Position(s.head), if install { Some(Change::Claim(epoch, holder)) } else { None })
                    },
                    Mutation::Trim { epoch, through } => {
                        let fenced = reject_when(fence_reason(s.sealed, epoch), !holding(s.sealed, caller, epoch));
                        let conflicts = reject_when(Refusal::Conflict(s.head), through > s.head);
                        let change = if s.floor <= through && through <= s.head {
                            Some(Change::Trim((through + 1) as u64))
                        } else { None };
                        answer(authorization + fenced + conflicts, Value::Unit, change)
                    },
                    Mutation::End { epoch, size } => {
                        let fenced = reject_when(fence_reason(s.sealed, epoch), !holding(s.sealed, caller, epoch));
                        let terminal = match s.ended {
                            Some(old) => reject_when(Refusal::Ended(old), old != size),
                            None => reject_when(Refusal::Conflict(s.head), size != s.head),
                        };
                        let change = if s.ended.is_none() && size == s.head {
                            Some(Change::End(size))
                        } else { None };
                        answer(authorization + fenced + terminal, Value::Unit, change)
                    },
                    Mutation::Extend { epoch } => {
                        let fenced = reject_when(fence_reason(s.sealed, epoch), !holding(s.sealed, caller, epoch));
                        let ended = match s.ended {
                            Some(size) => seq![Refusal::Ended(size)],
                            None => Seq::empty(),
                        };
                        answer(authorization + fenced + ended, Value::Position(s.head),
                            Some(Change::Extend(s.head)))
                    },
                    Mutation::Release { epoch } => {
                        let fenced = reject_when(fence_reason(s.sealed, epoch), !holding(s.sealed, caller, epoch));
                        let ended = match s.ended {
                            Some(size) => seq![Refusal::Ended(size)],
                            None => Seq::empty(),
                        };
                        answer(authorization + fenced + ended, Value::Unit, Some(Change::Release(epoch)))
                    },
                    _ => Expected { refusals: Seq::empty(), success: None },
                },
            },
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(
    ensures final(reasons)@ == old(reasons)@ + reject_when(reason, condition),
))]
fn reject(reasons: &mut Vec<Refusal>, reason: Refusal, condition: bool) {
    if condition {
        reasons.push(reason);
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.refusals@ == answer(reasons@, value, change).refusals,
        out.success == answer(reasons@, value, change).success,
))]
fn finish(reasons: Vec<Refusal>, value: Value, change: Option<Change>) -> Plan {
    Plan {
        success: finish_success(reasons.len(), Success { value, change }),
        refusals: reasons,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (left == right)))]
fn same_holder(left: Holder, right: Holder) -> bool {
    match (left, right) {
        (Holder::Session(left), Holder::Session(right))
        | (Holder::Custody(left), Holder::Custody(right)) => left == right,
        _ => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == fence_reason(sealed, epoch)))]
fn fenced(sealed: Option<(u64, Holder)>, epoch: u64) -> Refusal {
    match sealed {
        Some((current, holder)) if current >= epoch => Refusal::Fenced {
            epoch: current,
            custody: matches!(holder, Holder::Custody(_)),
        },
        _ => Refusal::Fenced {
            epoch,
            custody: false,
        },
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == holding(sealed, caller, epoch)))]
fn held(sealed: Option<(u64, Holder)>, caller: Caller, epoch: u64) -> bool {
    let adopted = matches!(caller.adopted, Some(adopted) if adopted == epoch);
    let current = match sealed {
        Some((sealed_epoch, holder)) => sealed_epoch == epoch && same_holder(holder, caller.holder),
        None => false,
    };
    adopted || current
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires state matches Some(live) ==> live.head < u64::MAX,
    ensures
        out.refusals@ == spec_decide(limits, state, caller, mutation).refusals,
        out.success == spec_decide(limits, state, caller, mutation).success,
))]
pub(crate) fn decide(
    limits: Limits,
    state: Option<State>,
    caller: Caller,
    mutation: Mutation,
) -> Plan {
    let mut reasons = Vec::new();
    reject(&mut reasons, Refusal::Unauthorized, !caller.authorized);
    if let Mutation::Create(id) = mutation {
        let ended = match state {
            Some(live) => live.ended,
            None => None,
        };
        if let CreateDecision::Ended(size) = decide_create(true, state.is_some(), ended) {
            reasons.push(Refusal::Ended(size));
        }
        let change = if state.is_none() {
            Some(Change::Create)
        } else {
            None
        };
        return finish(reasons, Value::Stream(id), change);
    }

    let head = match state {
        Some(live) => live.head,
        None => 0,
    };
    let mut ending = None;
    if let Mutation::Append {
        at,
        count,
        any_record_too_large,
        total_bytes,
        ..
    } = mutation
    {
        let arguments = arg_ok(count, any_record_too_large, total_bytes, limits.max_batch);
        ending = append_last(at, count);
        reject(
            &mut reasons,
            Refusal::Conflict(head),
            arguments.empty || ending.is_none(),
        );
        reject(&mut reasons, Refusal::RecordCount, arguments.count);
        reject(&mut reasons, Refusal::RecordBytes, arguments.record);
        reject(&mut reasons, Refusal::BatchBytes, arguments.batch);
    }

    let Some(state) = state else {
        reasons.push(Refusal::NotFound);
        return Plan {
            refusals: reasons,
            success: None,
        };
    };
    match mutation {
        Mutation::Claim { epoch, holder } => {
            let comparable = match state.sealed {
                Some((epoch, current)) => {
                    Some((epoch, if same_holder(current, holder) { 1 } else { 0 }))
                }
                None => None,
            };
            let change = match decide_seal(comparable, epoch, 1) {
                SealDecision::Fenced => {
                    reasons.push(fenced(state.sealed, epoch));
                    None
                }
                SealDecision::Install => Some(Change::Claim(epoch, holder)),
                SealDecision::Same => None,
            };
            if let Some(size) = state.ended {
                reasons.push(Refusal::Ended(size));
            }
            finish(reasons, Value::Position(head), change)
        }
        Mutation::Append {
            epoch,
            at,
            count,
            matching,
            added_bytes,
            ..
        } => {
            let skip = overlap_count(head, at, count);
            let adds = skip < count;
            let room = quota_admits(state.retained, added_bytes, limits.quota);
            let denied = append_state_refusals(
                held(state.sealed, caller, epoch),
                state.ended.is_some(),
                at,
                state.floor,
                head,
                matching,
                adds,
                room,
            );
            reject(&mut reasons, fenced(state.sealed, epoch), denied.fenced);
            reject(&mut reasons, Refusal::Ended(head), denied.ended);
            reject(&mut reasons, Refusal::Full, denied.full);
            reject(&mut reasons, Refusal::Trimmed(state.floor), denied.trimmed);
            reject(&mut reasons, Refusal::Conflict(head), denied.conflict);
            let change = if adds {
                Some(Change::Append {
                    from: head + 1,
                    skip,
                    epoch,
                })
            } else {
                None
            };
            let last = match ending {
                Some(last) => last,
                None => head,
            };
            finish(reasons, Value::Position(last), change)
        }
        Mutation::Trim { epoch, through } => {
            reject(
                &mut reasons,
                fenced(state.sealed, epoch),
                !held(state.sealed, caller, epoch),
            );
            let change = match decide_trim(true, through, state.floor, head) {
                TrimDecision::Conflict => {
                    reasons.push(Refusal::Conflict(head));
                    None
                }
                TrimDecision::Advance(floor) if floor > state.floor => Some(Change::Trim(floor)),
                _ => None,
            };
            finish(reasons, Value::Unit, change)
        }
        Mutation::End { epoch, size } => {
            reject(
                &mut reasons,
                fenced(state.sealed, epoch),
                !held(state.sealed, caller, epoch),
            );
            let change = match decide_end(true, state.ended, size, head) {
                EndDecision::Conflict => {
                    reasons.push(Refusal::Conflict(head));
                    None
                }
                EndDecision::Ended(size) => {
                    reasons.push(Refusal::Ended(size));
                    None
                }
                EndDecision::Install => Some(Change::End(size)),
                _ => None,
            };
            finish(reasons, Value::Unit, change)
        }
        Mutation::Extend { epoch } => {
            reject(
                &mut reasons,
                fenced(state.sealed, epoch),
                !held(state.sealed, caller, epoch),
            );
            if let Some(size) = state.ended {
                reasons.push(Refusal::Ended(size));
            }
            finish(reasons, Value::Position(head), Some(Change::Extend(head)))
        }
        Mutation::Release { epoch } => {
            reject(
                &mut reasons,
                fenced(state.sealed, epoch),
                !held(state.sealed, caller, epoch),
            );
            if let Some(size) = state.ended {
                reasons.push(Refusal::Ended(size));
            }
            finish(reasons, Value::Unit, Some(Change::Release(epoch)))
        }
        Mutation::Create(_) => unreachable!(),
    }
}
