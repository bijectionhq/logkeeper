use super::authority::{set_slot, zone_count_ok};
use super::production::*;
use vstd::prelude::*;

verus! {

fn a_quorum_needs_f_plus_one_distinct_members(count: usize, f: usize) {
    let accepted = quorum(count, f, true, true, true);
    assert(accepted == (count > f));
}

fn an_outsider_or_duplicate_share_rejects(count: usize, f: usize, members: bool, distinct: bool)
    requires !members || !distinct,
{
    let accepted = quorum(count, f, members, distinct, true);
    assert(!accepted);
}

fn an_invalid_signature_rejects(count: usize, f: usize) {
    let accepted = quorum(count, f, true, true, false);
    assert(!accepted);
}

fn a_link_continues_index_digest_and_at(
    stream: bool, index: bool, previous: bool, next: bool,
) {
    let accepted = step_rule(stream, index, previous, next, true, true);
    assert(accepted == (stream && index && previous && next));
}

fn a_reconfigure_changes_one_slot_to_an_enrolled_member<T>(
    outgoing: &mut Vec<T>, slot: usize, member: T, certified: bool, enrolled: bool,
)
    requires slot < old(outgoing)@.len(), old(outgoing)@[slot as int] != member,
{
    let ghost before = outgoing@;
    // The verified kernel applies the move, and verifier admission couples it
    // to the certified input and its authenticated roster lookup.
    set_slot(outgoing, slot, member);
    let accepted = step_rule(true, true, true, true, certified, enrolled);
    assert(accepted ==> certified && enrolled
        && outgoing@ == before.update(slot as int, member)) by {
        assert(outgoing@ =~= before.update(slot as int, member));
    }
}

fn a_head_lies_in_its_cut(size: u64, empty: bool, cut: bool) {
    let accepted = head_fits(cut, size, empty, false, 0);
    assert(accepted ==> cut);
}

fn an_empty_root_is_exactly_size_zero(size: u64, empty: bool) {
    let accepted = head_fits(true, size, empty, false, 0);
    assert(accepted == (empty == (size == 0)));
}

fn a_head_under_an_end_is_the_final_size(size: u64, end: u64) {
    let accepted = head_fits(true, size, size == 0, true, end);
    assert(accepted == (size == end));
}

fn genesis_checks_its_identity_and_roster(id: bool, journal: bool, enrolled: bool) {
    let accepted = genesis_ok(id, journal, enrolled, true, true);
    assert(accepted == (id && journal && enrolled));
}

fn genesis_checks_params_and_domains(params: bool, zone_members: usize, f: u8) {
    let ensemble = zone_count_ok(zone_members, f);
    let accepted = genesis_ok(true, true, true, params, ensemble);
    assert(accepted == (params && zone_members <= f as usize));
}

fn a_keeper_id_is_never_reused(seen: bool) {
    let enroll = roster_step(true, seen, false);
    assert(enroll == !seen);
}

fn retirement_or_rotation_requires_an_active_id(active: bool) {
    let change = roster_step(false, true, active);
    assert(change == active);
}

fn the_picked_survivor_has_the_greatest_end(current: u64, other: u64) {
    let replace = pick_survivor(current, other);
    let winner = if replace { other } else { current };
    assert(winner >= current && winner >= other);
}

fn a_page_is_contiguous_within_floor_and_end(start: u64, n: u64, floor: u64, end: u64, i: u64)
    requires i < n,
{
    let accepted = page_positions_ok(start, n, floor, end);
    assert(accepted ==> start as int + i as int >= floor as int
        && start as int + i as int <= end as int);
}

fn a_page_payload_matches_its_archived_digest(matches: bool) {
    let accepted = page_digest_ok(matches);
    assert(accepted == matches);
}

}
