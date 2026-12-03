use crate::production::*;
use crate::stream::keeper::kernel::KReply;
use vstd::prelude::*;

verus! {

pub fn definite_requires_quorum(replies: usize, quorum: usize, held: bool, in_flight: bool) {
    let refused = definite(replies, quorum, held, in_flight);
    assert(refused ==> quorum > 0 && replies >= quorum && !held && !in_flight);
}

pub fn ended_requires_a_committed_end(position: u64, cut: u64) {
    let committed_end = end_committed_at(position, cut);
    let decision = classify(false, committed_end, 0, 0, 0, 0, false, false, false, false);
    assert(decision is Ended <==> position < cut);
}

pub fn unauthorized_is_definite(unauthorized: usize, quorum: usize) {
    let decision = classify(false, false, quorum, 0, unauthorized, 0, false, false, false, false);
    assert(decision is Unauthorized <==> quorum > 0 && unauthorized >= quorum);
}

pub fn active_requires_a_refusal_majority_and_no_pending_grant(
    active_or_fenced: usize, quorum: usize, active: bool, grant_pending: bool,
) {
    let reported = reports_active(active_or_fenced, quorum, active, grant_pending);
    assert(reported ==> active_or_fenced >= quorum && active && !grant_pending);
}

pub fn fence_hint_retains_the_maximum_witness_and_its_tenure(
    previous: Option<(u64, bool)>, reply: (u64, bool),
) {
    let current = fenced_current(previous, reply, 0);
    assert(current == reply || previous == Some(current));
    assert(current.0 >= reply.0);
    assert(previous matches Some(witness) ==> current.0 >= witness.0);
}

pub fn fence_ensemble_is_at_the_start_of_the_span(first: u64, last: u64) {
    let position = fence_position(first, last);
    assert(position == first);
}

pub fn busy_and_not_member_are_unavailable<P>() {
    let busy = vote_refusal(&KReply::<P>::Busy);
    let not_member = vote_refusal(&KReply::<P>::NotMember);
    assert(busy is Unavailable);
    assert(not_member is Unavailable);
}

pub fn expired_and_gone_are_missing<P>() {
    let expired = vote_refusal(&KReply::<P>::Expired);
    let gone = vote_refusal(&KReply::<P>::Gone);
    assert(expired is Missing);
    assert(gone is Missing);
}

}
