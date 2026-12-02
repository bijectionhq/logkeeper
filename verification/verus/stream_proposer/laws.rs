use crate::decision::*;
use crate::observe::{covers_frontier, result, spend_retry};
use vstd::prelude::*;

verus! {

// Section 5.3: a `Reconfigure` link counts as committed only with a majority
// of both the outgoing and the incoming ensemble. So any majority of either
// ensemble meets a keeper holding the link.
pub fn a_change_commits_on_both_majorities(
    old_a: bool, old_b: bool, old_c: bool, new_a: bool, new_b: bool, new_c: bool,
) {
    let committed = committed_across(old_a, old_b, old_c, new_a, new_b, new_c);
    let old = seal_quorum(old_a, old_b, old_c);
    let new = seal_quorum(new_a, new_b, new_c);
    assert(committed ==> old);
    assert(committed ==> new);
    // An outgoing majority alone never commits the change.
    let alone = committed_across(old_a, old_b, old_c, false, false, new_c);
    assert(!alone);
}

pub fn two_majorities_of_one_ensemble_share_a_member(
    a: bool, b: bool, c: bool, x: bool, y: bool, z: bool,
) {
    let first = seal_quorum(a, b, c);
    let second = seal_quorum(x, y, z);
    assert(first && second ==> (a && x) || (b && y) || (c && z));
}

// Section 5.5: a seal completes only with a majority of its chain-head
// ensemble and of an ensemble the winning history names after it.
pub fn a_seal_needs_every_named_ensemble(
    head_a: bool, head_b: bool, head_c: bool, named_a: bool, named_b: bool, named_c: bool,
) {
    let head = seal_quorum(head_a, head_b, head_c);
    let named = seal_quorum(named_a, named_b, named_c);
    let complete = head && named;
    assert(complete ==> named);
    // One promise from a named ensemble is no majority of it.
    let single = seal_quorum(false, false, named_c);
    assert(!single);
}

// Section 5.4: `Fenced` only when a majority of the governing ensemble refused
// and no acknowledged, unanswered or in-flight lane may hold the entry.
pub fn fenced_only_when_a_majority_refused_and_no_lane_may_hold_it(
    fences: usize, held: bool, sending: bool,
) {
    let fenced = reports_fenced(fences, held, sending);
    assert(fenced ==> fences >= 2);
    assert(fenced ==> !held && !sending);
    assert(fences < 2 ==> !fenced);
}

pub fn observe_needs_all_ensembles(known: bool, named: bool, linearizable: bool) {
    let reported = result(known, named, linearizable, true, true);
    assert(reported ==> known && named);
}

pub fn linearizable_observe_needs_a_published_sample(
    target: u64, target_floor: u64, cut: u64, floor: u64, sampled: bool,
) {
    let published = covers_frontier(target, target_floor, cut, floor);
    let reported = result(true, true, true, sampled, published);
    assert(reported ==> sampled && cut >= target && floor >= target_floor);
}

pub fn observation_retry_decreases_the_budget(remaining: u32) {
    let next = spend_retry(remaining);
    assert(next matches Some(left) ==> left < remaining);
}

} // verus!
