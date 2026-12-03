//! The r4 keeper and writer laws (K1 to K8, Q, W) over the shipped pure
//! rules of `src/stream/log/rules.rs`. UNVERIFIED: written without a Verus
//! toolchain; see `verification/formal-inventory.md`.

use super::rules::*;
use vstd::prelude::*;

verus! {

// ---- K1, K3 --------------------------------------------------------------

/// K1: an admitted append is the writer's, unfenced, at `accepted + 1`,
/// chained and sealed.
fn k1_admitted_append_meets_every_condition(
    writer: bool,
    fenced: bool,
    accepted: u64,
    first: u64,
    chain_extends: bool,
    seal_valid: bool,
) {
    let admitted = admits_append(writer, fenced, accepted, first, chain_extends, seal_valid);
    assert(admitted ==> writer && !fenced && chain_extends && seal_valid);
    assert(admitted ==> first as int == accepted as int + 1);
}

/// K3: the records of a batch a keeper stores land only above `accepted`:
/// the `i`-th new record goes to `accepted + 1 + i`. Held positions are
/// compared, never written.
fn k3_stores_land_above_accepted(accepted: u64, at: u64, len: u64, i: u64)
    requires
        i < len,
{
    match held_prefix(accepted, at, len) {
        Some(held) => {
            if held <= i {
                assert(at as int + i as int > accepted as int);
            }
        },
        None => assert(at as int > accepted as int + 1),
    }
}

// ---- K2 ------------------------------------------------------------------

/// K2: a fenced keeper stays fenced, admits no append, and stores only by
/// repair.
fn k2_fence_is_permanent_and_stops_appends(
    fence: bool,
    accepted: u64,
    first: u64,
    chain_extends: bool,
    seal_valid: bool,
) {
    let after = fenced_after(true, fence);
    assert(after);
    assert(!may_store(false, after));
    assert(may_store(true, after));
    assert(!admits_append(true, after, accepted, first, chain_extends, seal_valid));
}

/// SPEC r4 §2.6: a non-writer fence of an unfenced segment waits out `q`.
fn k2_outsiders_wait_for_silence(silent_ms: u64, quiet_ms: u64)
    requires
        silent_ms < quiet_ms,
{
    let wait = fence_wait(false, false, silent_ms, quiet_ms);
    assert(wait > 0 && wait == quiet_ms - silent_ms);
    assert(fence_wait(true, false, silent_ms, quiet_ms) == 0);
}

// ---- K4 ------------------------------------------------------------------

/// The highest masking position among `bits` laid at `accepted + 1 ..`,
/// or `last` if none masks.
pub open spec fn highest_masking(last: u64, accepted: u64, bits: Seq<bool>) -> int
    decreases bits.len(),
{
    if bits.len() == 0 {
        last as int
    } else if bits.last() {
        accepted as int + bits.len()
    } else {
        highest_masking(last, accepted, bits.drop_last())
    }
}

/// K4: laying records one by one through `masking_step` leaves
/// `last_masking` at the highest masking position at or below the new
/// `accepted`, or at the base; it never decreases. (Trim never calls
/// `masking_step`, so trimming keeps it; a tombstone keeps it too, which
/// the Rust tests check.)
fn k4_last_masking_is_the_highest_masking_position(last: u64, accepted: u64, bits: &[bool])
    -> (out: u64)
    requires
        last <= accepted,
        accepted as int + bits@.len() < u64::MAX as int,
    ensures
        out as int == highest_masking(last, accepted, bits@),
        out >= last,
{
    let mut out = last;
    let mut at = accepted;
    let mut i: usize = 0;
    while i < bits.len()
        invariant
            last <= accepted,
            accepted as int + bits@.len() < u64::MAX as int,
            i <= bits@.len(),
            at as int == accepted as int + i as int,
            last <= out <= at,
            out as int == highest_masking(last, accepted, bits@.take(i as int)),
        decreases bits@.len() - i,
    {
        out = masking_step(out, at, bits[i]);
        at = at + 1;
        assert(bits@.take(i as int + 1).drop_last() =~= bits@.take(i as int));
        i = i + 1;
    }
    assert(bits@.take(bits@.len() as int) =~= bits@);
    out
}

// ---- K5 ------------------------------------------------------------------

/// K5: a repair keeps records only on a fenced keeper, from `accepted + 1`,
/// through a covering seal, and never more than offered.
fn k5_repair_is_a_sealed_continuation(
    fenced: bool,
    accepted: u64,
    from: u64,
    len: u64,
    top: Option<u64>,
) {
    match repair_keeps(fenced, accepted, from, len, top) {
        Some(kept) => {
            assert(fenced);
            assert(from as int == accepted as int + 1);
            assert(1 <= kept <= len);
            assert(top == Some((from + kept - 1) as u64));
        },
        None => {},
    }
    assert(repair_keeps(false, accepted, from, len, top).is_none());
}

/// K5: a seal covers only within the offered records, and only if both its
/// chain and its signature check.
fn k5_cover_needs_chain_and_seal(from: u64, len: u64, last: u64, chain_matches: bool, seal_valid: bool) {
    let covers = seal_covers(from, len, last, chain_matches, seal_valid);
    assert(covers ==> chain_matches && seal_valid);
    assert(covers ==> from <= last && (last as int) < from as int + len as int);
}

// ---- K6 ------------------------------------------------------------------

/// K6(a): a trim removes only at or below the `through` given.
fn k6_trim_stays_at_or_below_through(floor: u64, accepted: u64, through: u64) {
    match trim_floor(floor, accepted, through) {
        Some(to) => assert(floor < to && to <= through && to <= accepted),
        None => {},
    }
}

/// K6(b): expiry takes only a segment never appended to.
fn k6_expiry_needs_an_empty_segment(now: u64, created: u64, expiry: u64, same: bool, accepted: u64, floor: u64)
    requires
        accepted != floor,
{
    assert(!expires(now, created, expiry, same, accepted, floor));
}

// ---- K7 ------------------------------------------------------------------

/// K7: within a keeper incarnation, commit_seen never decreases across any
/// sequence of seals; replay folds the stored seals through the same rule,
/// so after a restart it is ≥ the max commit over replayed seals.
fn k7_commit_seen_is_monotone(seen: u64, a: u64, b: u64) {
    let once = commit_after(seen, a);
    let twice = commit_after(once, b);
    assert(once >= seen && twice >= once && twice >= a && twice >= b);
}

// ---- K8 ------------------------------------------------------------------

/// K8: a day is forgotten only when some hint exists, every keeper born by
/// then published its manifest of the day or is retired through it, and
/// every manifest entry is covered: by a verified floor through its
/// highest held position, or, above it, by a floor that proves the
/// segment sealed (T1(c): nothing above a sealed end was committed). An
/// ordinary writer trim covers nothing above its `through`. One
/// unaccounted keeper or one uncovered entry forbids it.
fn k8_forget_needs_full_coverage(
    born: u32,
    day: u32,
    published: bool,
    retired: bool,
    floor: Option<u64>,
    sealed: bool,
    held: u64,
) {
    let accounted = keeper_accounted(born, day, published, retired);
    let covered = entry_covered(floor, sealed, held);
    assert(born <= day && !published && !retired ==> !accounted);
    assert(floor is None ==> !covered);
    assert((floor is Some && floor.unwrap() < held && !sealed) ==> !covered);
    assert((floor is Some && sealed) ==> covered);
    assert(forget_admitted(true, accounted, covered) ==> accounted && covered);
    assert(!forget_admitted(false, true, true));
}

// ---- Q -------------------------------------------------------------------

/// Q over a quorum of two (SPEC r4 §2.5).
fn q_two(a: Answer, b: Answer) {
    let out = answer(summary_join(summary_of(a), b));
    let target = if a.accepted > b.accepted { a.accepted } else { b.accepted };
    let held = if a.accepted < b.accepted { a.accepted } else { b.accepted };
    let seen = if a.commit_seen > b.commit_seen { a.commit_seen } else { b.commit_seen };
    let masking = if a.last_masking > b.last_masking { a.last_masking } else { b.last_masking };
    let commit = if held > seen { held } else { seen };
    assert(out.fenced == (a.fenced || b.fenced));
    assert(out.target == target);
    assert(out.commit == if commit < target { commit } else { target });
    assert(out.last_masking == if masking < target { masking } else { target });
    // Order does not matter: the answer is a function of the quorum.
    assert(answer(summary_join(summary_of(b), a)) == out);
}

/// Q over a quorum of three: `fenced` is any, `target` the max accepted,
/// `commit` at least the min accepted (capped at `target`).
fn q_three(a: Answer, b: Answer, c: Answer) {
    let out = answer(summary_join(summary_join(summary_of(a), b), c));
    assert(out.fenced == (a.fenced || b.fenced || c.fenced));
    assert(out.target >= a.accepted && out.target >= b.accepted && out.target >= c.accepted);
    assert(out.target == a.accepted || out.target == b.accepted || out.target == c.accepted);
    assert(out.commit >= a.accepted || out.commit >= b.accepted || out.commit >= c.accepted);
    assert(out.commit <= out.target && out.last_masking <= out.target);
}

// ---- W -------------------------------------------------------------------

/// W: nothing is installed, so nothing is appended, before the writer's
/// own CAS succeeded.
fn w_no_append_before_own_cas(prepared: bool, broken: bool, degraded: bool) {
    assert(!installs(prepared, false));
    assert(!writer_may_append(installs(prepared, false), broken, degraded));
}

/// W: `Fenced`, `NotFound` and `Expired` break the writer: it appends no
/// more and self-seals.
fn w_self_seal_on_fenced_not_found_or_expired(answer: MemberAnswer, degraded: bool)
    requires
        answer == MemberAnswer::Fenced || answer == MemberAnswer::NotFound
            || answer == MemberAnswer::Expired,
{
    let broken = break_on(answer);
    assert(broken.is_some());
    assert(broken != Some(Break::Degraded));
    assert(needs_reseal(broken.is_some(), degraded));
    assert(!writer_may_append(true, broken.is_some(), degraded));
}

} // verus!
