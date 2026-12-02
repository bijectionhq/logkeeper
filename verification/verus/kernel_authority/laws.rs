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

}
