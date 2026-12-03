#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (count > f && all_members && distinct && signatures_ok)
))]
pub(crate) fn quorum(
    count: usize,
    f: usize,
    all_members: bool,
    distinct: bool,
    signatures_ok: bool,
) -> bool {
    count > f && all_members && distinct && signatures_ok
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (same_stream && next_index && previous_matches && valid_next && certified && roster_matches)
))]
pub(crate) fn step_rule(
    same_stream: bool,
    next_index: bool,
    previous_matches: bool,
    valid_next: bool,
    certified: bool,
    roster_matches: bool,
) -> bool {
    same_stream && next_index && previous_matches && valid_next && certified && roster_matches
}

/// `tree_size` is the statement's virtual size minus the segment's base:
/// the tree is empty exactly when the segment holds no record yet.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (cut_ok && (tree_size == 0) == root_is_empty && (!ended || size == end))
))]
pub(crate) fn head_fits(
    cut_ok: bool,
    tree_size: u64,
    root_is_empty: bool,
    ended: bool,
    end: u64,
    size: u64,
) -> bool {
    cut_ok && (tree_size == 0) == root_is_empty && (!ended || size == end)
}

/// `chain_link_ok`'s conjuncts (annex 2 §2.2): the predecessor's certified
/// terminal is an `Extend` naming exactly `next`, `extend_ok` holds, and
/// both journals are in the region's anchor set.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (names_next && extend_ok && pred_anchored && next_anchored)
))]
pub(crate) fn chain_link(
    names_next: bool,
    extend_ok: bool,
    pred_anchored: bool,
    next_anchored: bool,
) -> bool {
    names_next && extend_ok && pred_anchored && next_anchored
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (id_matches && journal_matches && members_enrolled && params_valid && ensemble_valid)
))]
pub(crate) fn genesis_ok(
    id_matches: bool,
    journal_matches: bool,
    members_enrolled: bool,
    params_valid: bool,
    ensemble_valid: bool,
) -> bool {
    id_matches && journal_matches && members_enrolled && params_valid && ensemble_valid
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if enrolling { !seen } else { active }
))]
pub(crate) fn roster_step(enrolling: bool, seen: bool, active: bool) -> bool {
    if enrolling { !seen } else { active }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (candidate > current)
))]
pub(crate) fn pick_survivor(current: u64, candidate: u64) -> bool {
    candidate > current
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (from != 0 && from >= floor && (n == 0 || from as int + n as int - 1 <= end as int))
))]
pub(crate) fn page_positions_ok(from: u64, n: u64, floor: u64, end: u64) -> bool {
    from != 0 && from >= floor && (n == 0 || (from <= end && n - 1 <= end - from))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == digest_matches))]
pub(crate) fn page_digest_ok(digest_matches: bool) -> bool {
    digest_matches
}
