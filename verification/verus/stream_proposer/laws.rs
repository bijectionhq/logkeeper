use crate::observe::{covers_frontier, result, spend_retry};
use crate::production::{matches_ticket, next_ticket};
use vstd::prelude::*;

verus! {

pub fn next_ticket_increases(previous: u64) {
    let next = next_ticket(previous);
    assert(next matches Some(ticket) ==> ticket > previous);
    assert(next.is_none() <==> previous == u64::MAX);
}

pub fn reply_matches_only_its_ticket(issued: u64, received: u64) {
    let matched = matches_ticket(issued, received);
    assert(matched <==> issued == received);
}

pub fn observe_requires_segment_quorum(quorate: bool, linearizable: bool) {
    let reported = result(quorate, linearizable, true, true);
    assert(reported ==> quorate);
}

pub fn linearizable_observe_needs_a_published_sample(
    target: u64, target_floor: u64, cut: u64, floor: u64, sampled: bool,
) {
    let published = covers_frontier(target, target_floor, cut, floor);
    let reported = result(true, true, sampled, published);
    assert(reported ==> sampled && cut >= target && floor >= target_floor);
}

pub fn observation_retry_decreases_the_budget(remaining: u32) {
    let next = spend_retry(remaining);
    assert(next matches Some(left) ==> left < remaining);
}

} // verus!
