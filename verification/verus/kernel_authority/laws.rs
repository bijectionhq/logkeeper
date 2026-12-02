use crate::production::*;
use crate::{Entry, Lsn};
use vstd::prelude::*;

verus! {

spec fn count_true(flags: Seq<bool>) -> nat
    decreases flags.len(),
{
    if flags.len() == 0 { 0 }
    else { (if flags[0] { 1nat } else { 0nat }) + count_true(flags.drop_first()) }
}

proof fn disjoint_votes_fit(left: Seq<bool>, right: Seq<bool>)
    requires
        left.len() == right.len(),
        forall|i: int| 0 <= i < left.len() ==> !(#[trigger] left[i] && #[trigger] right[i]),
    ensures count_true(left) + count_true(right) <= left.len(),
    decreases left.len(),
{
    if left.len() > 0 {
        let l = left.drop_first();
        let r = right.drop_first();
        assert forall|i: int| 0 <= i < l.len() implies !(#[trigger] l[i] && #[trigger] r[i]) by {
            assert(l[i] == left[i + 1]);
            assert(r[i] == right[i + 1]);
        }
        disjoint_votes_fit(l, r);
        assert(!(left[0] && right[0]));
    }
}

proof fn two_majorities_intersect(left: Seq<bool>, right: Seq<bool>)
    requires
        left.len() == right.len(),
        left.len() < 2 * count_true(left),
        left.len() < 2 * count_true(right),
    ensures exists|i: int| 0 <= i < left.len() && #[trigger] left[i] && #[trigger] right[i],
{
    if !(exists|i: int| 0 <= i < left.len() && #[trigger] left[i] && #[trigger] right[i]) {
        disjoint_votes_fit(left, right);
    }
}

fn production_majorities_intersect(left: &[bool], right: &[bool], n: u8, a: usize, b: usize)
    requires
        left@.len() == n, right@.len() == n,
        a == count_true(left@), b == count_true(right@),
{
    if majority(n, a) && majority(n, b) {
        let ghost l = left@;
        let ghost r = right@;
        proof {
            if !(exists|i: int| 0 <= i < l.len() && #[trigger] l[i] && #[trigger] r[i]) {
                disjoint_votes_fit(l, r);
            }
            assert(exists|i: int| 0 <= i < l.len() && #[trigger] l[i] && #[trigger] r[i]);
        }
    }
}

pub open spec fn positioned<P>(log: Seq<Entry<P>>, ats: Seq<Lsn>, head: nat) -> bool
    decreases log.len(),
{
    if log.len() == 0 { ats.len() == 0 }
    else {
        match log[0] {
            Entry::Record(_) => positioned(log.drop_first(), ats, head + 1),
            Entry::Link(link) => ats.len() > 0 && ats[0].0 == head && link.at.0 == head
                && positioned(log.drop_first(), ats.drop_first(), head),
        }
    }
}

proof fn first_link_at_or_above_head<P>(log: Seq<Entry<P>>, ats: Seq<Lsn>, head: nat)
    requires positioned(log, ats, head), ats.len() > 0,
    ensures head <= ats[0].0,
    decreases log.len(),
{
    match log[0] {
        Entry::Record(_) => first_link_at_or_above_head(log.drop_first(), ats, head + 1),
        Entry::Link(_) => {},
    }
}

proof fn well_placed_prefix_cut<P>(log: Seq<Entry<P>>, ats: Seq<Lsn>, head: nat, end: nat)
    requires positioned(log, ats, head), end <= log.len(),
    ensures
        spec_cut_ok(ats, head + end - link_count(log.take(end as int)),
            link_count(log.take(end as int)) as int),
    decreases end,
{
    let links = link_count(log.take(end as int));
    if end == 0 {
        if ats.len() != 0 { first_link_at_or_above_head(log, ats, head); }
    } else {
        let prefix = log.take(end as int);
        assert(prefix[0] == log[0]);
        assert(prefix.drop_first() =~= log.drop_first().take(end as int - 1));
        match log[0] {
            Entry::Record(_) => {
                well_placed_prefix_cut(log.drop_first(), ats, head + 1, (end - 1) as nat);
            },
            Entry::Link(_) => {
                let ks = ats.drop_first();
                well_placed_prefix_cut(log.drop_first(), ks, head, (end - 1) as nat);
                link_count_bounded(prefix.drop_first());
                if links > 1 { assert(ks[links - 2] == ats[links - 1]); }
                if links < ats.len() { assert(ks[links - 1] == ats[links as int]); }
            },
        }
    }
}

fn cut_of_a_well_placed_prefix_is_valid<P>(log: &[Entry<P>], ats: &[Lsn], end: u64)
    requires positioned(log@, ats@, 0), end <= log@.len(),
{
    let (size, links) = cut_of(log, end);
    proof { well_placed_prefix_cut(log@, ats@, 0, end as nat); }
    let valid = cut_ok(ats, size, links);
    assert(valid);
}

spec fn prefix<P>(left: Seq<P>, right: Seq<P>) -> bool {
    left.len() <= right.len() && left == right.take(left.len() as int)
}

fn rank_orders_prefixes_of_one_ballot<P>(epoch: u64, left: &[P], right: &[P])
    requires prefix(left@, right@) || prefix(right@, left@),
{
    let a = epoch_rank(Some(epoch), left.len() as u64);
    let b = epoch_rank(Some(epoch), right.len() as u64);
    proof {
        if left.len() == right.len() {
            assert(left@.take(left@.len() as int) =~= left@);
            assert(right@.take(right@.len() as int) =~= right@);
        }
    }
    assert((a.1 <= b.1) == prefix(left@, right@));
}

}
