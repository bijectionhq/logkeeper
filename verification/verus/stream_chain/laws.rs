use crate::{attest, plan, production::*};
use vstd::prelude::*;

verus! {

pub fn a_link_continues_the_chain_tail_at_the_record_tail(
    index: u64, chain_tail: u64, previous_matches: bool, at: u64, tail: u64, deleted: bool,
) {
    let accepted = link_follows(index, chain_tail, previous_matches, at, tail, deleted);
    assert(accepted ==> index as int == chain_tail as int + 1);
    assert(accepted ==> previous_matches && at == tail);
}

pub fn no_link_follows_a_delete(
    index: u64, chain_tail: u64, previous_matches: bool, at: u64, tail: u64,
) {
    let accepted = link_follows(index, chain_tail, previous_matches, at, tail, true);
    assert(!accepted);
}

pub fn an_append_link_carries_the_promise(
    epoch: u64, promised: u64, seal: bool, same_identity: bool, same_proposal: bool,
) {
    let accepted = link_under_promise(epoch, promised, seal, same_identity, same_proposal);
    assert(accepted ==> epoch == promised);
    assert(accepted && seal ==> same_identity && same_proposal);
}

pub fn a_publication_cut_holds_the_links_below_its_head(
    head: u64, chain_head: u64, chain_tail: u64, at_head_link: u64, has_next: bool, next_at: u64,
) {
    let valid = publication_cut(head, chain_head, chain_tail, at_head_link, has_next, next_at);
    assert(valid ==> chain_head <= chain_tail && at_head_link <= head);
    // A link above the chain head never lies below the head.
    assert(valid && has_next ==> head <= next_at);
}

pub fn a_keeper_signs_the_committed_head_not_the_accepted_tail(head: u64, tail: u64)
    requires head <= tail
{
    let size = signed_size(head, tail);
    assert(size == head);
}

pub fn a_head_is_signed_only_by_a_member_holding_its_leaves(
    changed: bool, member: bool, cut: bool, ledger: bool,
) {
    let signs = may_sign_head(changed, member, cut, ledger);
    assert(signs ==> changed && member && cut && ledger);
}

pub fn a_link_is_signed_once_after_it_commits(
    index: u64, signed: u64, chain_head: u64, member_before: bool,
) {
    let signs = may_sign_link(index, signed, chain_head, member_before);
    assert(signs ==> index <= chain_head);
    assert(signs ==> signed < index && member_before);
}

pub fn a_learner_admits_itself_only_with_the_whole_assigned_tail(
    learner: bool, complete: bool, tail: u64, assigned: u64,
) {
    let admits = may_admit(learner, complete, tail, assigned);
    assert(admits ==> learner && complete && tail == assigned);
}

pub fn a_seal_behind_a_committed_move_is_stale(requested: u64, chain_head: u64, moved: bool) {
    let refused = stale(requested, chain_head, moved);
    assert(refused == (requested < chain_head && moved));
    assert(!moved ==> !refused);
}

pub fn a_committed_link_is_never_replaced(index: u64, chain_head: u64) {
    let differing = may_replace_link(index, chain_head, false);
    assert(index <= chain_head ==> !differing);
    let identical = may_replace_link(index, chain_head, true);
    assert(identical);
}

pub fn a_keeper_attests_only_prefixes_of_its_committed_cut(
    size: u64, link: u64, head: u64, chain_head: u64, cut_ok: bool,
    stream_matches: bool, root_matches: bool, digest_matches: bool,
) {
    let attests = attest::true_of(
        size, link, head, chain_head, cut_ok, stream_matches, root_matches, digest_matches,
    );
    assert(attests ==> size <= head && link <= chain_head);
    assert(attests ==> cut_ok && stream_matches && root_matches && digest_matches);
    assert(size == head && link == chain_head && cut_ok && stream_matches
        && root_matches && digest_matches ==> attests);
}

pub fn a_keeper_signs_only_committed_canonical_link_cuts(
    signed: u64, index: u64, chain_head: u64, size: u64, at: u64,
) {
    let signs = attest::canonical_link_cut(signed, index, chain_head, size, at);
    assert(signs ==> index <= chain_head);
    assert(signs ==> signed < index && size == at);
}

pub fn trim_preserves_the_newly_discarded_leaf_prefix(through: u64, durable_leaves: u64) {
    let may_trim = plan::leaves_cover(through, durable_leaves);
    assert(may_trim ==> through <= durable_leaves);
}

pub fn a_keeper_destroys_only_unreferenced_certified_keys(
    newest: bool, referenced: bool, certified: bool,
) {
    let destroys = attest::may_destroy_key(newest, referenced, certified);
    assert(destroys ==> !referenced);
    assert(destroys ==> !newest && certified);
}

}
