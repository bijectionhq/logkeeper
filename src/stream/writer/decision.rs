#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

pub(crate) const QUORUM: usize = 2;

// A slot is bound to a single keeper of the ensemble and to the append request.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match ack {
        Some((accepted_epoch, tail)) => accepted_epoch == epoch && tail >= at,
        None => false,
    }
))]
pub(super) fn covers(ack: Option<(u64, u64)>, epoch: u64, at: u64) -> bool {
    match ack {
        Some((accepted_epoch, tail)) => accepted_epoch == epoch && tail >= at,
        None => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        ((a matches Some((ae, an)) && ae == epoch && an >= at)
            && (b matches Some((be, bn)) && be == epoch && bn >= at))
        || ((a matches Some((ae, an)) && ae == epoch && an >= at)
            && (c matches Some((ce, cn)) && ce == epoch && cn >= at))
        || ((b matches Some((be, bn)) && be == epoch && bn >= at)
            && (c matches Some((ce, cn)) && ce == epoch && cn >= at))
    )
))]
pub(crate) fn acknowledged(
    a: Option<(u64, u64)>,
    b: Option<(u64, u64)>,
    c: Option<(u64, u64)>,
    epoch: u64,
    at: u64,
) -> bool {
    let a = covers(a, epoch, at);
    let b = covers(b, epoch, at);
    let c = covers(c, epoch, at);
    (a && b) || (a && c) || (b && c)
}

/// Whether the right history outranks the left at seal: the highest
/// `(synced, tail, chain_tail)` wins, with an unsynced keeper lowest. Within
/// one epoch every keeper holds a prefix of one proposer's entry order, so
/// this order is prefix inclusion.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match (left, right) {
        (Some(a), Some(b)) => b > a || (b == a && (right_tail > left_tail
            || (right_tail == left_tail && right_chain > left_chain))),
        (None, Some(_)) => true,
        (None, None) => right_tail > left_tail
            || (right_tail == left_tail && right_chain > left_chain),
        (Some(_), None) => false,
    }
))]
pub(crate) fn outranks(
    left: Option<u64>,
    left_tail: u64,
    left_chain: u64,
    right: Option<u64>,
    right_tail: u64,
    right_chain: u64,
) -> bool {
    let later = right_tail > left_tail || (right_tail == left_tail && right_chain > left_chain);
    match (left, right) {
        (Some(a), Some(b)) => b > a || (b == a && later),
        (None, Some(_)) => true,
        (None, None) => later,
        (Some(_), None) => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        if head < last { head } else { last }
    )
))]
pub(crate) fn append_head(head: u64, last: u64) -> u64 {
    head.min(last)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        if issued < last { last }
        else if tail < last { last }
        else if tail < issued { tail }
        else { issued }
    )
))]
pub(crate) fn accepted_tail(tail: u64, issued: u64, last: u64) -> u64 {
    tail.min(issued).max(last)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (opened < sent)
))]
pub(super) fn fresh_sample(opened: u64, sent: u64) -> bool {
    sent > opened
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (if a < b { b } else { a })
))]
pub(crate) fn sample_index(a: u64, b: u64) -> u64 {
    a.max(b)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (floor <= start && head < start && (floor == start || matched))
))]
pub(crate) fn can_sync_from(floor: u64, head: u64, start: u64, matched: bool) -> bool {
    floor <= start && head < start && (floor == start || matched)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (same_proposal && promised == highest && synced == highest)
))]
pub(crate) fn eligible_sample(
    promised: Option<u64>,
    synced: Option<u64>,
    highest: Option<u64>,
    same_proposal: bool,
) -> bool {
    same_proposal && promised == highest && synced == highest
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (count >= 2)))]
pub(crate) fn head_quorum(count: usize) -> bool {
    count >= QUORUM
}

/// A majority of one ensemble of three, from whether each member counts.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == ((a && b) || (a && c) || (b && c))
))]
pub(crate) fn seal_quorum(a: bool, b: bool, c: bool) -> bool {
    (a && b) || (a && c) || (b && c)
}

/// Section 5.3: a `Reconfigure` link commits only once a majority of the
/// outgoing ensemble and a majority of the incoming one accept it.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (((old_a && old_b) || (old_a && old_c) || (old_b && old_c))
        && ((new_a && new_b) || (new_a && new_c) || (new_b && new_c)))
))]
pub(crate) fn committed_across(
    old_a: bool,
    old_b: bool,
    old_c: bool,
    new_a: bool,
    new_b: bool,
    new_c: bool,
) -> bool {
    seal_quorum(old_a, old_b, old_c) && seal_quorum(new_a, new_b, new_c)
}

/// Section 5.4: an append reports `Fenced` only when a majority of its
/// governing ensemble refused it as fenced and no lane may hold it: none
/// acknowledged it, none left an Append carrying it unanswered, and none is
/// still sending one.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (fences >= 2 && !held && !sending)
))]
pub(crate) fn reports_fenced(fences: usize, held: bool, sending: bool) -> bool {
    fences >= QUORUM && !held && !sending
}
