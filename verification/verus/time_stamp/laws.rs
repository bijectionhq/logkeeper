use crate::production::accept_bound;
use vstd::prelude::*;

verus! {

pub open spec fn spec_admitted(members: Seq<(u128, nat, nat)>, f: nat) -> bool {
    members.len() > f
        && (forall|i: int| 0 <= i < members.len() ==>
            0 < (#[trigger] members[i]).1 && members[i].1 <= members[i].2)
        && (forall|i: int, j: int| 0 <= i < j < members.len() ==>
            (#[trigger] members[i]).0 != (#[trigger] members[j]).0)
}

pub open spec fn spec_accept_bound(
    members: Seq<(u128, nat, nat)>,
    f: nat,
    out: Option<(nat, nat)>,
) -> bool {
    match out {
        None => !spec_admitted(members, f),
        Some((lower, upper)) =>
            spec_admitted(members, f)
                && (forall|i: int| 0 <= i < members.len() ==>
                    lower <= (#[trigger] members[i]).1 && members[i].2 <= upper)
                && (exists|i: int| 0 <= i < members.len() && lower == (#[trigger] members[i]).1)
                && (exists|i: int| 0 <= i < members.len() && upper == (#[trigger] members[i]).2),
    }
}

pub open spec fn project_member(member: (u128, i64, i64)) -> (u128, nat, nat) {
    (member.0, member.1 as nat, member.2 as nat)
}

pub open spec fn project_members(members: Seq<(u128, i64, i64)>) -> Seq<(u128, nat, nat)> {
    Seq::new(members.len(), |i: int| project_member(members[i]))
}

pub open spec fn project_bound(out: Option<(i64, i64)>) -> Option<(nat, nat)> {
    match out {
        Some((lower, upper)) => Some((lower as nat, upper as nat)),
        None => None,
    }
}

spec fn valid_intervals(members: Seq<(u128, i64, i64)>) -> bool {
    forall|i: int| 0 <= i < members.len() ==>
        0 < (#[trigger] members[i]).1 && members[i].1 <= members[i].2
}

spec fn distinct_keepers(members: Seq<(u128, i64, i64)>) -> bool {
    forall|i: int, j: int| 0 <= i < j < members.len() ==>
        (#[trigger] members[i]).0 != (#[trigger] members[j]).0
}

proof fn projection_preserves_admission(members: Seq<(u128, i64, i64)>, f: nat)
    requires forall|i: int| 0 <= i < members.len() ==>
        0 <= (#[trigger] members[i]).1 && 0 <= members[i].2,
    ensures spec_admitted(project_members(members), f) <==>
        (members.len() > f && valid_intervals(members) && distinct_keepers(members)),
{
    let projected = project_members(members);
    assert(projected.len() == members.len());
    if valid_intervals(members) && distinct_keepers(members) && members.len() > f {
        assert forall|i: int| 0 <= i < projected.len()
            implies 0 < (#[trigger] projected[i]).1 && projected[i].1 <= projected[i].2 by {
            assert(projected[i] == project_member(members[i]));
            assert(0 < members[i].1 && members[i].1 <= members[i].2);
        }
        assert forall|i: int, j: int| 0 <= i < j < projected.len()
            implies (#[trigger] projected[i]).0 != (#[trigger] projected[j]).0 by {
            assert(projected[i] == project_member(members[i]));
            assert(projected[j] == project_member(members[j]));
            assert(members[i].0 != members[j].0);
        }
        assert(spec_admitted(projected, f));
    }
    if spec_admitted(projected, f) {
        assert forall|i: int| 0 <= i < members.len()
            implies 0 < (#[trigger] members[i]).1 && members[i].1 <= members[i].2 by {
            assert(projected[i] == project_member(members[i]));
            assert(0 < projected[i].1 && projected[i].1 <= projected[i].2);
        }
        assert forall|i: int, j: int| 0 <= i < j < members.len()
            implies (#[trigger] members[i]).0 != (#[trigger] members[j]).0 by {
            assert(projected[i] == project_member(members[i]));
            assert(projected[j] == project_member(members[j]));
            assert(projected[i].0 != projected[j].0);
        }
        assert(valid_intervals(members) && distinct_keepers(members));
    }
}

pub(crate) fn an_executable_result_matches_the_link_relation(members: &[(u128, i64, i64)], f: usize)
    -> (out: Option<(i64, i64)>)
    requires forall|i: int| 0 <= i < members.len() ==>
        0 <= (#[trigger] members@[i]).1 && 0 <= members@[i].2,
    ensures spec_accept_bound(project_members(members@), f as nat, project_bound(out)),
{
    let out = accept_bound(members, f);
    proof {
        projection_preserves_admission(members@, f as nat);
        let projected = project_members(members@);
        if let Some((lower, upper)) = out {
            assert forall|i: int| 0 <= i < projected.len()
                implies lower as nat <= (#[trigger] projected[i]).1
                    && projected[i].2 <= upper as nat by {
                assert(projected[i] == project_member(members@[i]));
                assert(lower <= members@[i].1 && members@[i].2 <= upper);
            }
            let low = choose|i: int| 0 <= i < members.len() && lower == (#[trigger] members@[i]).1;
            let high = choose|i: int| 0 <= i < members.len() && upper == (#[trigger] members@[i]).2;
            assert(projected[low] == project_member(members@[low]));
            assert(projected[high] == project_member(members@[high]));
            assert(exists|i: int| 0 <= i < projected.len() && lower as nat == (#[trigger] projected[i]).1);
            assert(exists|i: int| 0 <= i < projected.len() && upper as nat == (#[trigger] projected[i]).2);
        }
    }
    out
}

pub(crate) fn a_majority_of_distinct_members_is_required() {
    let too_few = accept_bound(&[(1, 1, 4)], 1);
    let repeated = accept_bound(&[(1, 1, 4), (1, 2, 5)], 1);
    assert(too_few.is_none());
    assert(repeated.is_none());
}

pub(crate) fn the_interval_includes_each_verified_members_bound() {
    let bounds = accept_bound(&[(1, 4, 7), (2, 2, 6), (3, 3, 8)], 1);
    assert(bounds == Some((2, 8)));
}

} // verus!
