use crate::production::*;
use vstd::prelude::*;

verus! {

pub fn chosen_is_prefix_closed(votes: &[bool], link: usize)
    requires link < votes@.len(), !votes@[link as int],
{
    let through = chosen(votes);
    assert(through <= link);
}

pub fn chosen_is_monotone(before: &[bool], after: &[bool])
    requires before@.len() <= after@.len(),
        forall|i: int| 0 <= i < before@.len() && before@[i] ==> #[trigger] after@[i],
{
    let start = chosen(before);
    let end = chosen(after);
    assert(start <= end) by {
        if end < start {
            assert(before@[end as int]);
            assert(after@[end as int]);
        }
    }
}

pub fn a_move_link_needs_both_majorities(outgoing: bool, incoming: bool) {
    let chosen = entry_has_majorities(outgoing, incoming);
    assert(chosen ==> outgoing && incoming);
}

pub fn ok_requires_choice_and_publication(end: u64, chosen: u64, published: u64) {
    let ok = ticket_ready(end, chosen, published);
    assert(ok ==> chosen >= end && published >= end);
}

pub fn a_joiner_must_cover_the_whole_prefix(accepted: Option<u64>, next: u64) {
    let ready = barrier_ready(accepted, next);
    assert(ready ==> (accepted matches Some(len) && len >= next));
}

pub fn a_move_carries_every_dispatched_trim(floor: u64, dispatched: u64, received: u64) {
    let required = move_floor(floor, dispatched);
    assert(required >= floor && required >= dispatched);
    assert(received >= required ==> received >= floor && received >= dispatched);
}

pub fn withheld_entries_are_never_sent(issued: u64, first: u64) {
    let limit = send_limit(issued, Some(first));
    assert(limit <= first && limit <= issued);
}

pub fn other_lanes_wait_for_the_learners_link(issued: u64, index: u64, accepted: Option<u64>)
    requires index <= issued, !(accepted matches Some(end) && end > index),
{
    let limit = learner_first_limit(issued, index, false, accepted);
    assert(limit == index);
}

pub fn refused_submission_cannot_send(
    too_large: bool, conflict: bool, trimmed: bool, retained: u64, added: u64, quota: u64,
) {
    let decision = refusal(too_large, conflict, trimmed, retained, added, quota);
    let sends = submit_may_send(decision);
    assert(!(decision is Admit) ==> !sends);
    assert(!too_large && !conflict && !trimmed && added > 0
        && retained as int + added as int > quota as int ==> decision is Full);
}

pub fn end_needs_a_writer_at_the_exact_record_head(
    custody: bool, expected: u64, head: u64, pending: bool, ended: bool,
) {
    let issues = end_may_issue(custody, expected, head, pending, ended);
    assert(issues ==> !custody && expected == head && !pending && !ended);
}

pub fn a_move_promises_only_after_join_and_never_on_abort(joined: bool, member: bool, aborted: bool) {
    let promise = promise_learner(joined, member, aborted);
    assert(promise ==> joined && !member && !aborted);
}

pub fn custody_admits_only_start_move(request: HolderRequest) {
    let admitted = admits_request(true, request);
    assert(admitted <==> request is StartMove);
}

/// A choice/publication target, or the learner target once the move is
/// holding, belongs to one operation. Later requests do not extend it.
/// A phase change may reset the entry and ticket counts for the next phase.
pub fn holder_operation_progress_decreases(
    target: u64,
    before: (u8, u64, usize),
    after: (u8, u64, usize),
)
    requires before.0 > after.0 || before.0 == after.0 && (
        before.1 < target && before.1 < after.1
        || before.1 <= after.1 && after.2 < before.2
    ),
{
    let before_lag = entries_remaining(target, before.1);
    let after_lag = entries_remaining(target, after.1);
    assert(after.0 < before.0 || after.0 == before.0 && (
        after_lag < before_lag || after_lag == before_lag && after.2 < before.2
    ));
}

}
