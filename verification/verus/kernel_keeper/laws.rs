use crate::kernel::*;
use crate::production::*;
use vstd::prelude::*;

verus! {

fn roles_open_their_own_tenure(class: IdentityClass, tenure: Tenure) {
    let allowed = role_allows(class, tenure);
    assert(allowed == ((class == IdentityClass::Writer && tenure == Tenure::Writer)
        || (class == IdentityClass::Repairer && tenure == Tenure::Custody)));
}

fn fresh_keepers_and_identical_retries_pass_the_guard(b: Ballot, guard: Guard, idle: u64, quiet: u64) {
    let fresh = guard_admits(None, b, guard, idle, quiet);
    let retry = guard_admits(Some(b), b, guard, idle, quiet);
    assert(fresh && retry);
}

fn the_genesis_quiet_period_caps_every_promise_guard(
    promised: Option<Ballot>, b: Ballot, guard: Guard, idle: u64, quiet: u64,
)
    requires idle >= quiet,
{
    let admitted = guard_admits(promised, b, guard, idle, quiet);
    assert(admitted);
}

fn discard_needs_exclusion(b: Ballot, promised: Option<Ballot>, still_named: bool, ctx: Ctx) {
    let allowed = discard_admits(b, promised, still_named, ctx);
    assert(allowed ==> !still_named && spec_authorized(ctx, b) && spec_fence_admits(promised, b));
}

fn accept_preserves_the_committed_extent(installed: bool, len: u64, cut: u64, start: u64, end: u64)
    requires cut <= len, start <= end,
{
    let plan = accept_plan(installed, len, cut, start, end);
    if let Some((keep, _, next_len)) = plan {
        assert(cut <= keep <= next_len);
        assert(installed ==> keep == len);
        assert(!installed ==> start <= cut <= end);
    }
}

fn accept_never_rewinds_cut_or_floor(cut: u64, floor: u64, requested_cut: u64, requested_floor: u64, len: u64)
    requires cut <= len,
{
    let new_cut = accepted_cut(cut, requested_cut, len);
    let new_floor = accepted_floor(floor, requested_floor);
    assert(cut <= new_cut <= len);
    assert(floor <= new_floor && requested_floor <= new_floor);
}

}
