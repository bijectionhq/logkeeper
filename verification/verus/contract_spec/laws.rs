use crate::production::*;
use vstd::prelude::*;

verus! {

fn seal_does_not_transfer_an_epoch(epoch: u64, proposal: u128, other: u128)
    requires proposal != other,
{
    let response = decide_seal(Some((epoch, proposal)), epoch, other);
    assert(response == SealDecision::Fenced);
}

fn reseal_retains_the_ballot(epoch: u64, proposal: u128) {
    let response = decide_seal(Some((epoch, proposal)), epoch, proposal);
    assert(response == SealDecision::Same);
    let held = holds(Some((epoch, proposal)), epoch, proposal);
    assert(held);
}

fn retry_requires_original_epoch(old: u64, new: u64)
    requires old != new,
{
    let retry = identical(old, new, true);
    assert(!retry);
}

fn lone_record_ignores_batch_limit(total: u128, max_append_bytes: usize) {
    let result = arg_ok(1, false, total, max_append_bytes);
    assert(!result.empty && !result.count && !result.record && !result.batch);
}

fn extending_an_ended_stream_is_refused(head: u64)
    requires head < u64::MAX,
{
    let refusal = decide_put(true, true, head + 1, 1, head, true, true);
    assert(refusal.ended);
}

fn trimmed_prefix_cannot_be_restored(head: u64, floor: u64, through: u64)
    requires head < u64::MAX, through <= head,
{
    let decision = decide_trim(true, through, floor, head);
    match decision {
        TrimDecision::Advance(next) => assert(next >= floor),
        _ => assert(false),
    }
}

fn end_requires_the_exact_cut(head: u64, size: u64)
    requires head != size,
{
    let decision = decide_end(true, None, size, head);
    assert(decision == EndDecision::Conflict);
}

fn terminal_genesis_cannot_be_reopened(size: u64) {
    let decision = decide_create(true, true, Some(size));
    assert(decision == CreateDecision::Ended(size));
}

}

verus! {

fn refused_has_no_success<T>(refusals: usize, candidate: T)
    requires refusals > 0,
{
    let success = finish_success(refusals, candidate);
    assert(success.is_none());
}

fn end_view_is_at_the_final_size(
    committed_head: u64,
    committed_floor: u64,
    final_size: Option<u64>,
    head: u64,
    floor: u64,
) {
    let allowed = shadow_bounds(committed_head, committed_floor, final_size, head, floor, true);
    assert(allowed ==> final_size == Some(head));
}

fn append_records_preserves_the_complete_prefix<T>(
    records: &mut CommittedLog<T>,
    terminal: Option<u64>,
    at: u64,
    suffix: Vec<T>,
)
    ensures
        final(records)@.len() >= old(records)@.len(),
        final(records)@.take(old(records)@.len() as int) == old(records)@,
        terminal.is_some() ==> final(records)@ == old(records)@,
{
    let ghost before = records@;
    let _ = committed::append(records, terminal, at, suffix);
    assert(records@.take(before.len() as int) =~= before);
}

spec fn put_all<T>(prefix: Seq<T>, suffix: Seq<T>) -> Seq<T>
    decreases suffix.len(),
{
    if suffix.len() == 0 {
        prefix
    } else {
        put_all(prefix.push(suffix[0]), suffix.drop_first())
    }
}

proof fn append_is_fold_of_put<T>(prefix: Seq<T>, suffix: Seq<T>)
    ensures put_all(prefix, suffix) == prefix + suffix,
    decreases suffix.len(),
{
    if suffix.len() == 0 {
        assert(prefix + suffix =~= prefix);
    } else {
        let next = prefix.push(suffix[0]);
        let rest = suffix.drop_first();
        append_is_fold_of_put(next, rest);
        assert(next + rest =~= prefix + suffix);
    }
}

spec fn sum_sizes(sizes: Seq<nat>) -> nat
    decreases sizes.len(),
{
    if sizes.len() == 0 { 0 } else { sizes[0] + sum_sizes(sizes.drop_first()) }
}

spec fn quota_steps(retained: nat, quota: nat, sizes: Seq<nat>) -> bool
    decreases sizes.len(),
{
    if sizes.len() == 0 {
        retained <= quota
    } else {
        let next = retained + sizes[0];
        next <= quota && quota_steps(next, quota, sizes.drop_first())
    }
}

proof fn append_quota_folds_over_each_record(retained: nat, quota: nat, sizes: Seq<nat>)
    ensures quota_steps(retained, quota, sizes) == (retained + sum_sizes(sizes) <= quota),
    decreases sizes.len(),
{
    reveal_with_fuel(sum_sizes, 2);
    reveal_with_fuel(quota_steps, 2);
    if sizes.len() != 0 {
        append_quota_folds_over_each_record(retained + sizes[0], quota, sizes.drop_first());
    }
}

spec fn seals_ordered(seals: Seq<(u64, Holder)>) -> bool {
    forall|i: int, j: int| 0 <= i < j < seals.len() ==>
        (#[trigger] seals[i]).0 < (#[trigger] seals[j]).0
}

fn installing_a_seal_preserves_epoch_order(seals: &mut Vec<(u64, Holder)>, epoch: u64, holder: Holder)
    requires seals_ordered(old(seals)@),
    ensures seals_ordered(final(seals)@),
{
    let ghost before = seals@;
    if install_seal(seals, epoch, holder) {
        assert forall|i: int, j: int| 0 <= i < j < seals@.len() implies
            (#[trigger] seals@[i]).0 < (#[trigger] seals@[j]).0 by {
            if j < before.len() {
                assert(seals@[j] == before[j]);
                assert(seals@[i] == before[i]);
            } else {
                assert(j == before.len());
                assert(seals@[j] == (epoch, holder));
                assert(seals@[i] == before[i]);
                if i < j - 1 {
                    assert(before[i].0 < before[j - 1].0);
                }
            }
        };
    }
}

/// A witnessed epoch meets the upper bound in Lean's acknowledged observation rule.
fn acknowledged_epoch_does_not_exceed_the_latest_seal(
    seals: &[(u64, Holder)],
    epoch: Option<u64>,
    custody: Option<bool>,
) -> (permitted: bool)
    requires seals_ordered(seals@),
    ensures
        permitted && epoch.is_some() ==>
            seals@.len() > 0 && epoch.unwrap() <= seals@[seals@.len() as int - 1].0,
{
    let permitted = witnessed_seal(seals, epoch, custody);
    if permitted {
        if let Some(epoch) = epoch {
            proof {
                let i = choose|i: int| 0 <= i < seals@.len() && (#[trigger] seals@[i]).0 == epoch;
                let last = seals@.len() as int - 1;
                if i < last {
                    assert(seals@[i].0 < seals@[last].0);
                }
            }
        }
    }
    permitted
}

}
