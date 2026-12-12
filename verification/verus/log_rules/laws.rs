//! The IDEAL §0 keeper and writer laws (K1 to K7, Q, W1, W2) and the
//! contract's acceptance rules (checkpoint, drop, roll, masking binding,
//! writer scope) and the head seal table over the shipped pure rules of
//! the `logkeeper-law` crate.

use super::acceptance::{
    certificate_admits, committed_verdict, drop_covers, drop_end, fence_end, masking_bound,
    masking_of, roll_due, times_at_most, witness_inliers, CommittedVerdict,
};
use super::head::{
    transition, EndKind, EndingShape, HeadShape, NextShape, Recovered, Refusal, Transition,
};
use super::scale::{
    bucket_walk, bucket_walk_action, draining_refuses, drift_bound, member_lookup, prefix_of,
    rendezvous_best, side_of, split_prefix_bits, walk_measure, witness_reuse, BucketSeen, BucketWalk,
    MAX_BUCKET_READS, MEMBER_LOOKUP_READS,
};
use super::segment::*;
use vstd::prelude::*;

verus! {

// ---- K1, K3 --------------------------------------------------------------

/// K1: an append is admitted iff it is the writer's, unfenced, at
/// `accepted + 1`, chained and sealed.
fn k1_append_admitted_iff_every_condition(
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
    assert((writer && !fenced && first as int == accepted as int + 1 && chain_extends
        && seal_valid) ==> admitted);
}

/// K1, K2 (IDEAL L7, R88): the writer key authorizes only under a
/// certificate of the genesis's own cell, domain and pool, never a reserved
/// one.
fn k1_writer_key_needs_scope(
    key_matches: bool,
    same_cell: bool,
    same_domain: bool,
    same_pool: bool,
    reserved: bool,
) {
    let scoped = in_scope(VerbClass::Own, same_cell, same_domain, same_pool, reserved);
    let writer = writer_authorized(key_matches, scoped);
    assert(writer ==> key_matches && same_cell && same_domain && same_pool && !reserved);
    assert(key_matches && scoped ==> writer);
}

/// R88: a domain verb (read, fence, repair, drop) reaches every pool of the
/// genesis's storage domain and nothing outside it; an own-pool verb is
/// never wider than a domain verb.
fn r88_domain_verbs_stay_in_the_domain(
    same_cell: bool,
    same_domain: bool,
    same_pool: bool,
    reserved: bool,
) {
    let wide = in_scope(VerbClass::Domain, same_cell, same_domain, same_pool, reserved);
    let own = in_scope(VerbClass::Own, same_cell, same_domain, same_pool, reserved);
    assert(wide ==> same_cell && same_domain && !reserved);
    assert(same_cell && same_domain && !reserved ==> wide);
    assert(own ==> wide);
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
    let append_may = may_store(false, after);
    let repair_may = may_store(true, after);
    assert(!append_may && repair_may);
    let admitted = admits_append(true, after, accepted, first, chain_extends, seal_valid);
    assert(!admitted);
}

/// K2: a non-writer fence of an unfenced segment waits out `q`; the writer
/// never waits.
fn k2_outsiders_wait_for_silence(silent_ms: u64, quiet_ms: u64)
    requires
        silent_ms < quiet_ms,
{
    let wait = fence_wait(false, false, silent_ms, quiet_ms);
    assert(wait > 0 && wait == quiet_ms - silent_ms);
    let writer_wait = fence_wait(true, false, silent_ms, quiet_ms);
    assert(writer_wait == 0);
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
/// `accepted`, or at the base; it never decreases.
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

/// K4 (masking binding): a record's masking bit counts only if it is its
/// sealed bytes' leading byte, `masking == sealed[0]`; an empty record, or
/// one whose leading byte is neither 0 nor 1, binds no bit.
fn k4_masking_is_bound_to_the_sealed_byte(masking: bool, lead: Option<u8>) {
    let bound = masking_bound(masking, lead);
    assert(bound ==> lead == Some(if masking { 1u8 } else { 0u8 }));
    assert(lead == Some(if masking { 0u8 } else { 1u8 }) ==> !bound);
    assert(lead is None ==> !bound);
    let bit = masking_of(lead);
    assert(bound ==> bit == Some(masking));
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
    let unfenced = repair_keeps(false, accepted, from, len, top);
    assert(unfenced is None);
}

/// K5: a seal covers only within the offered records, and only if both its
/// chain and its signature check.
fn k5_cover_needs_chain_and_seal(from: u64, len: u64, last: u64, chain_matches: bool, seal_valid: bool) {
    let covers = seal_covers(from, len, last, chain_matches, seal_valid);
    assert(covers ==> chain_matches && seal_valid);
    assert(covers ==> from <= last && (last as int) < from as int + len as int);
}

// ---- K6 ------------------------------------------------------------------

/// K6(a): a trim (the writer's, under a verified covering checkpoint whose
/// `through` it passes) refuses `Overflow` when `through + 1` would overflow
/// `u64` (no saturation); otherwise it reclaims only positions at or below
/// that `through` and at or below `accepted`, advancing the lowest retained
/// position `base` strictly upward to `min(through, accepted) + 1`.
fn k6_trim_reclaims_only_covered_positions(base: u64, accepted: u64, through: u64) {
    match trim_base(base, accepted, through) {
        TrimOutcome::Advance(to) => {
            assert(through < u64::MAX);
            assert(base < to);
            assert(to - 1 <= through && to - 1 <= accepted);
        },
        TrimOutcome::Unchanged => {
            assert(through < u64::MAX);
            assert(through as int + 1 <= base || accepted as int + 1 <= base);
        },
        TrimOutcome::Overflow => assert(through == u64::MAX),
    }
}

/// K6(a), end to end: a trim the writer sends under a covering checkpoint
/// of another database, or an unverified one, reaches no keeper; one it
/// sends reclaims only positions at or below the checkpoint's `through`.
fn k6_trim_is_gated_on_a_covering_checkpoint(
    db_matches: bool,
    verified: bool,
    coverage_through: u64,
    base: u64,
    accepted: u64,
) {
    match trim_through(db_matches, verified, coverage_through) {
        Some(through) => {
            assert(db_matches && verified);
            assert(through < u64::MAX);
            match trim_base(base, accepted, through) {
                TrimOutcome::Advance(to) => assert(to - 1 <= coverage_through),
                TrimOutcome::Unchanged => {},
                // A gated trim never reaches the overflow refusal.
                TrimOutcome::Overflow => assert(false),
            }
        },
        None => assert(!db_matches || !verified || coverage_through == u64::MAX),
    }
}

/// K6(a): the retained base never decreases, over any sequence of trims.
fn k6_retained_base_never_decreases(base: u64, accepted: u64, first: u64, second: u64) {
    let once = match trim_base(base, accepted, first) {
        TrimOutcome::Advance(to) => to,
        TrimOutcome::Unchanged | TrimOutcome::Overflow => base,
    };
    assert(once >= base);
    let twice = match trim_base(once, accepted, second) {
        TrimOutcome::Advance(to) => to,
        TrimOutcome::Unchanged | TrimOutcome::Overflow => once,
    };
    assert(twice >= once && twice >= base);
}

/// K6(b): expiry takes only a segment never appended to.
fn k6_expiry_needs_an_empty_segment(now: u64, created: u64, expiry: u64, same: bool, accepted: u64, predecessor_end: u64)
    requires
        accepted != predecessor_end,
{
    let expired = expires(now, created, expiry, same, accepted, predecessor_end);
    assert(!expired);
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

// ---- Q -------------------------------------------------------------------

/// Q over a quorum of two (SPEC §5).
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
    let swapped = answer(summary_join(summary_of(b), a));
    assert(swapped == out);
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

// ---- W1, W2 --------------------------------------------------------------

/// W1: nothing is installed, so nothing is appended, before the writer's
/// own CAS succeeded.
fn w1_no_append_before_own_cas(prepared: bool, broken: bool, degraded: bool) {
    let installed = installs(prepared, false);
    assert(!installed);
    let may = writer_may_append(installed, broken, degraded);
    assert(!may);
}

/// W2: `Fenced`, `NotFound` and `Expired` break the writer: it appends no
/// more and self-seals.
fn w2_self_seal_on_fenced_not_found_or_expired(answer: MemberAnswer, degraded: bool)
    requires
        answer == MemberAnswer::Fenced || answer == MemberAnswer::NotFound
            || answer == MemberAnswer::Expired,
{
    let broken = break_on(answer);
    assert(broken is Some);
    assert(broken != Some(Break::Degraded));
    let reseal = needs_reseal(broken.is_some(), degraded);
    assert(reseal);
    let may = writer_may_append(true, broken.is_some(), degraded);
    assert(!may);
}

/// A definite append outcome rules out any member holding a sent batch.
/// A definite unreachable outcome also means the batch was never sent.
fn append_outcome_definite_only_if_nothing_held(
    sent: bool,
    any_held: bool,
    any_fenced: bool,
    any_expired: bool,
) {
    let outcome = append_outcome(sent, any_held, any_fenced, any_expired);
    assert(outcome != AppendOutcome::Unknown ==> !sent || !any_held);
    assert(outcome == AppendOutcome::DefiniteUnreachable ==> !sent);
}

/// Without a quorum, an observed equivocation takes precedence over the
/// ordinary outcome. Both decisions use the same possible-holder flag.
fn append_equivocation_definite_only_if_nothing_held(
    sent: bool,
    any_held: bool,
    any_equivocated: bool,
    any_fenced: bool,
    any_expired: bool,
) {
    let report = append_equivocation(sent, any_held, any_equivocated);
    let fallback = append_outcome(sent, any_held, any_fenced, any_expired);

    assert(report == EquivocationReport::Definite ==> !sent || !any_held);
    assert(sent && any_equivocated ==> report != EquivocationReport::NotSeen);
    assert(report == EquivocationReport::NotSeen && fallback != AppendOutcome::Unknown
        ==> !sent || !any_held);
}

// ---- W3: the segment key at genesis -------------------------------------

/// W3: a segment reaches the head CAS only from a `Ready` genesis, and a
/// `Ready` genesis had its `K_S` created: `K_S` exists before the CAS.
fn w3_key_created_before_cas(
    key_created: bool,
    created: usize,
    members: usize,
    last_attempt: bool,
    quorum: usize,
) {
    let step = genesis_step(key_created, created, members, last_attempt, quorum);
    let ready = match step {
        GenesisStep::Ready => true,
        _ => false,
    };
    assert(ready ==> key_created);
    assert(!key_created ==> !ready);
}

/// W3: after a lost or ambiguous CAS the prepared `K_S` is kept (recorded
/// as an orphan) and nothing is deleted; an ambiguous CAS does not fence.
/// Orphaned keys are deleted only after a won CAS, and never one in the
/// installed segment's head chain or above its base.
fn w3_key_never_deleted_after_a_failed_or_ambiguous_cas(
    outcome: CasOutcome,
    in_head_chain: bool,
    orphan_base: u64,
    installed_base: u64,
) {
    let after = after_cas(outcome);
    assert(outcome != CasOutcome::Won ==> after.record_orphan && !after.delete_orphans
        && !after.install);
    assert(outcome == CasOutcome::Ambiguous ==> !after.fence_unused);
    assert(after.delete_orphans ==> outcome == CasOutcome::Won);
    let deletable = orphan_deletable(in_head_chain, orphan_base, installed_base);
    assert(deletable ==> !in_head_chain && orphan_base <= installed_base);
}

// ---- T: witness time -----------------------------------------------------

/// T: a keeper's signed witness time never goes backwards: it is at least
/// the last time it signed (and its clock), over any sequence of readings,
/// and it refuses exactly when its clock is more than `max_step` past it.
fn t_witness_time_is_monotone_and_refuses_a_jump(last: i64, now: i64, next: i64, max_step: i64) {
    match witness_time(last, now, max_step) {
        Ok(at) => {
            assert(at >= last && at >= now);
            assert(now as int <= last as int + max_step as int);
            match witness_time(at, next, max_step) {
                Ok(again) => assert(again >= at && again >= last),
                Err(_) => assert(next as int > at as int + max_step as int),
            }
        },
        Err(_) => assert(now as int > last as int + max_step as int),
    }
}

/// T: a witness's inliers. No kept answer is more than `max_step` above the
/// lower median of the answers' times, every dropped one is above the
/// median, and the least time is always kept: `hi ≤ median + max_step`, and
/// `lo` is the same with or without the drop.
fn t_witness_inliers_bound_hi_and_keep_lo(times: &[i64], max_step: i64)
    requires
        max_step >= 0,
{
    match witness_inliers(times, max_step) {
        None => assert(times@.len() == 0),
        Some(w) => {
            let median = times[w.median];
            assert(forall|i: int| 0 <= i < times@.len() && w.keep@[i]
                ==> times@[i] as int <= median as int + max_step as int);
            assert(forall|i: int| 0 <= i < times@.len() && !w.keep@[i] ==> times@[i] > median);
            assert(forall|i: int| 0 <= i < times@.len()
                && (forall|k: int| 0 <= k < times@.len() ==> times@[i] <= times@[k])
                ==> w.keep@[i]);
        },
    }
}

// ---- Checkpoint acceptance -----------------------------------------------

/// Checkpoint (`Committed`, SPEC §3.2): accepted only with a verified batch
/// seal at exactly `through`, carrying the checkpoint's chain, with
/// `commit ≥ through`.
fn checkpoint_committed_needs_a_matching_committed_seal(
    through: u64,
    base: u64,
    seal_valid: bool,
    seal_last: u64,
    chain_matches: bool,
    seal_commit: u64,
) {
    let verdict = committed_verdict(through, base, seal_valid, seal_last, chain_matches, seal_commit);
    let accepted = match verdict {
        CommittedVerdict::Accepted => true,
        _ => false,
    };
    assert(accepted ==> seal_valid && seal_last == through && chain_matches);
    assert(accepted ==> seal_commit >= through && through >= base);
    assert(seal_commit < through ==> !accepted);
}

/// Checkpoint (`Sealed`, SPEC §3.2): an ordinary fence certificate admits
/// `through` only from a quorum whose max accepted `E == through`.
fn checkpoint_sealed_needs_a_quorum_at_e(
    quorum: bool,
    through: u64,
    e: u64,
    chain_matches: bool,
    predecessor_end: u64,
    chain_is_base: bool,
) {
    let admitted = certificate_admits(false, quorum, through, e, chain_matches, predecessor_end, chain_is_base);
    assert(admitted ==> quorum && through == e && chain_matches);
    assert(through != e ==> !admitted);
    assert(!quorum ==> !admitted);
}

/// Fence certificate (SPEC §3.2, `check_for`): a well-formed certificate's
/// replies are pairwise-distinct members, signed, at or above the
/// predecessor end; `E` is the max `accepted` among them, every reply at
/// `E` carries the same chain, and with three members and a quorum of two
/// a quorum is more than half of the members.
fn fence_certificate_quorum_and_end(
    members: &[u128],
    keepers: &[u128],
    accepted: &[u64],
    chains: &[[u8; 32]],
    verified: &[bool],
    predecessor_end: u64,
    base_chain: &[u8; 32],
)
    requires
        members@.len() == 3,
        accepted@.len() == keepers@.len(),
        chains@.len() == keepers@.len(),
        verified@.len() == keepers@.len(),
{
    match fence_end(members, keepers, accepted, chains, verified, predecessor_end, base_chain, 2) {
        Some(f) => {
            assert(f.quorum ==> 2 * keepers@.len() > members@.len());
            assert(forall|i: int, j: int| 0 <= i < j < keepers@.len() ==> keepers@[i] != keepers@[j]);
            assert(forall|i: int| 0 <= i < keepers@.len() ==> #[trigger] accepted@[i] <= f.end);
            assert(forall|i: int| 0 <= i < keepers@.len() ==> #[trigger] verified@[i]);
            match f.at {
                Some(k) => assert(accepted@[k as int] == f.end),
                None => assert(f.end == predecessor_end),
            }
            assert(forall|i: int, j: int| 0 <= i < keepers@.len() && 0 <= j < keepers@.len()
                && accepted@[i] == f.end && accepted@[j] == f.end
                ==> #[trigger] chains@[i]@ == #[trigger] chains@[j]@);
        },
        None => {},
    }
}

// ---- Drop ----------------------------------------------------------------

/// Drop (SPEC §1): `drop_admitted(coverage, end)` iff
/// `coverage.through ≥ end`.
fn drop_admitted_iff_covered(through: u64, end: u64) {
    let admitted = drop_covers(through, end);
    assert(admitted <==> through >= end);
}

/// Drop (SPEC §1, `admit_drop`): the end a drop must cover is the
/// recorded end if a successor recorded one, else a `Sealed` checkpoint's
/// own `through`, else the queried target; a drop is admitted only with
/// coverage at or above that end, and so above the recorded end whenever
/// there is one.
fn drop_admitted_only_with_coverage_of_e(
    through: u64,
    recorded_end: Option<u64>,
    sealed_through: Option<u64>,
    queried_target: u64,
) {
    let e = drop_end(recorded_end, sealed_through, queried_target);
    let admitted = drop_covers(through, e);
    assert(admitted ==> through >= e);
    match recorded_end {
        Some(r) => assert(admitted ==> through >= r),
        None => match sealed_through {
            Some(t) => assert(admitted ==> through >= t),
            None => assert(admitted ==> through >= queried_target),
        },
    }
}

// ---- Roll ----------------------------------------------------------------

/// Roll (SPEC §1): a segment must roll once its age reaches `D_SEG` or its
/// sealed records reach the cap, and not before.
fn roll_due_iff_a_bound_is_reached(age_ns: u128, records: u64, d_seg_ns: u128, max_records: u64) {
    let due = roll_due(age_ns, records, d_seg_ns, max_records);
    assert(due <==> (age_ns >= d_seg_ns || records >= max_records));
}

// ---- The head seal table (API-v1 §3) --------------------------------------

/// Every request against an ended head is refused with its recorded cause.
fn ended_is_absorbing(kind: EndKind, end: u64, next: NextShape, recovered: Recovered) {
    let result = transition(HeadShape::End { kind, end }, next, recovered);
    assert(result == Err::<Transition, Refusal>(Refusal::Ended { kind }));
}

/// A terminal seal ends at the requested cut, which is the recovered end
/// of a hot head or the parked cut of a cold head.
fn terminal_end_is_exact(head: HeadShape, next: NextShape, recovered: Recovered) {
    let result = transition(head, next, recovered);
    if let Ok(Transition::End { kind: EndKind::Terminal, end }) = result {
        assert(next == NextShape::End(EndingShape::Terminal { expected_end: end }));
        match head {
            HeadShape::Hot => match recovered {
                Recovered::Fenced(cut) => assert(cut.through == end),
                _ => assert(false),
            },
            HeadShape::Cold { through, .. } => {
                assert(recovered == Recovered::NotRun);
                assert(through == end);
            },
            HeadShape::End { .. } => assert(false),
        }
    }
}

/// A split needs the same fence as Terminal, and retains its own ending kind.
fn hot_split_at_recovered_cut(expected_end: u64, recovered: Recovered) {
    let split = NextShape::End(EndingShape::Split { expected_end });
    let terminal = NextShape::End(EndingShape::Terminal { expected_end });
    let result = transition(HeadShape::Hot, split, recovered);
    match recovered {
        Recovered::NotRun | Recovered::NoQuorum => {
            let terminal_result = transition(HeadShape::Hot, terminal, recovered);
            assert(result == terminal_result);
        },
        Recovered::Fenced(cut) => {
            if expected_end == cut.through {
                assert(result == Ok::<Transition, Refusal>(Transition::End {
                    kind: EndKind::Split, end: cut.through,
                }));
            } else {
                assert(result == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: cut.through }));
            }
        },
    }
}

/// A parked head splits directly at its own cut, without a fence.
fn cold_split_at_parked_cut(through: u64, checkpointed: bool, expected_end: u64, recovered: Recovered) {
    let head = HeadShape::Cold { through, checkpointed };
    let next = NextShape::End(EndingShape::Split { expected_end });
    let result = transition(head, next, recovered);
    match recovered {
        Recovered::NotRun => {
            if expected_end == through {
                assert(result == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Split, end: through }));
            } else {
                assert(result == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: through }));
            }
        },
        _ => assert(result == Err::<Transition, Refusal>(Refusal::Inconsistent)),
    }
}

/// A settled split refuses every request, including a wake.
fn settled_split_refuses_every_request(end: u64, next: NextShape, recovered: Recovered) {
    let result = transition(HeadShape::End { kind: EndKind::Split, end }, next, recovered);
    assert(result == Err::<Transition, Refusal>(Refusal::Ended { kind: EndKind::Split }));
}

/// Setting an annex keeps an open head only before any fencing. Every
/// ended head refuses the write with its recorded cause.
fn annex_is_open_head_self_transition(head: HeadShape, recovered: Recovered) {
    let result = transition(head, NextShape::SetAnnex, recovered);
    match head {
        HeadShape::End { kind, .. } => {
            assert(result == Err::<Transition, Refusal>(Refusal::Ended { kind }));
        },
        HeadShape::Hot | HeadShape::Cold { .. } => match recovered {
            Recovered::NotRun => assert(result == Ok::<Transition, Refusal>(Transition::KeepHead)),
            _ => assert(result == Err::<Transition, Refusal>(Refusal::Inconsistent)),
        },
    }
}

fn keep_head_requires_annex(head: HeadShape, next: NextShape, recovered: Recovered) {
    let result = transition(head, next, recovered);
    if let Ok(Transition::KeepHead) = result {
        assert(next == NextShape::SetAnnex && recovered == Recovered::NotRun);
        assert(!(head is End));
    }
}

/// A fence is requested only before recovery on a hot head.
fn fence_only_from_hot(head: HeadShape, next: NextShape, recovered: Recovered) {
    let result = transition(head, next, recovered);
    assert(result == Ok::<Transition, Refusal>(Transition::Fence)
        ==> head == HeadShape::Hot && recovered == Recovered::NotRun);
}

/// Declared loss requires a hot head, covering evidence and no fence quorum.
fn loss_only_without_quorum(head: HeadShape, next: NextShape, recovered: Recovered) {
    let result = transition(head, next, recovered);
    assert((result == Ok::<Transition, Refusal>(Transition::DeclareLoss)) <==>
        (head == HeadShape::Hot
            && next == NextShape::End(EndingShape::Lost { evidence_covers: true })
            && recovered == Recovered::NoQuorum));
}

struct PlannerObservation {
    head: HeadShape,
    version: u64,
    // Opaque identity for the annex bytes in this observation.
    annex: u64,
}

enum SuccessorEffect {
    Fence,
    Install { base: u64 },
    Commit(Transition),
    FindBirth,
}

enum SuccessorRefusal<'a> {
    Ended(&'a PlannerObservation),
    ChainMismatch { chain: [u8; 32] },
    Corrupted,
    RootUnavailable,
    // Position newtypes are erased in the projection.
    Retained(Refusal),
}

/// Effect and refusal projection of `seal_plan::{admission, successor}`.
/// `folded_chain` is the cold chain folded over the request's leaves.
/// `check_seal_inputs` supplies root bytes for an explicit verified checkpoint.
fn successor_refines_admission<'a>(
    current: &'a PlannerObservation,
    next: NextShape,
    recovered: Recovered,
    folded_chain: [u8; 32],
    durable_supplied: bool,
    fetched_root: bool,
) -> (out: (Result<Transition, Refusal>, Result<SuccessorEffect, SuccessorRefusal<'a>>))
    requires
        !(next is SetAnnex),
        match (current.head, next) {
            (HeadShape::Hot, NextShape::End(EndingShape::Moved { checkpoint: Some(_) })) =>
                fetched_root,
            (HeadShape::Hot, NextShape::End(EndingShape::Lost { .. })) =>
                durable_supplied ==> fetched_root,
            _ => true,
        },
    ensures
        match out.0 {
            Err(Refusal::Ended { .. }) => out.1 == Err(SuccessorRefusal::Ended(current)),
            Err(Refusal::ChainMismatch) => match (recovered, current.head, next) {
                (Recovered::Fenced(cut), _, _) =>
                    out.1 == Err(SuccessorRefusal::ChainMismatch { chain: cut.chain }),
                (_, HeadShape::Cold { .. }, NextShape::Reroot { .. }) =>
                    out.1 == Err(SuccessorRefusal::ChainMismatch { chain: folded_chain }),
                _ => false,
            },
            Err(Refusal::Inconsistent) => out.1 == Err(SuccessorRefusal::Corrupted),
            Err(refusal) => out.1 == Err(SuccessorRefusal::Retained(refusal)),
            Ok(Transition::Fence) =>
                out.1 == Ok(SuccessorEffect::Fence)
                    && current.head == HeadShape::Hot && recovered == Recovered::NotRun,
            Ok(Transition::Install { base }) => out.1 == Ok(SuccessorEffect::Install { base }),
            Ok(Transition::DeclareLoss) =>
                current.head == HeadShape::Hot && recovered == Recovered::NoQuorum
                    && next == NextShape::End(EndingShape::Lost { evidence_covers: true })
                    && out.1 == (if durable_supplied {
                        Ok(SuccessorEffect::Commit(Transition::DeclareLoss))
                    } else {
                        Ok(SuccessorEffect::FindBirth)
                    }),
            Ok(Transition::KeepHead) => false,
            Ok(effect) => out.1 == Ok(SuccessorEffect::Commit(effect)),
        },
        match current.head {
            HeadShape::End { kind, .. } =>
                out.0 == Err(Refusal::Ended { kind })
                    && out.1 == Err(SuccessorRefusal::Ended(current)),
            _ => true,
        },
{
    let decision = transition(current.head, next, recovered);
    let planned = match decision {
        Err(Refusal::Ended { .. }) => Err(SuccessorRefusal::Ended(current)),
        Err(Refusal::ChainMismatch) => {
            let chain = match (recovered, current.head, next) {
                (Recovered::Fenced(cut), _, _) => cut.chain,
                (_, HeadShape::Cold { .. }, NextShape::Reroot { .. }) => folded_chain,
                // A chain mismatch compares either the recovered cut or the cold fold.
                _ => {
                    proof { assert(false); }
                    folded_chain
                },
            };
            Err(SuccessorRefusal::ChainMismatch { chain })
        },
        Err(Refusal::Inconsistent) => Err(SuccessorRefusal::Corrupted),
        Err(refusal) => Err(SuccessorRefusal::Retained(refusal)),
        Ok(effect) => match (current.head, recovered, effect, next) {
            (HeadShape::Hot, Recovered::NotRun, Transition::Fence, _) =>
                Ok(SuccessorEffect::Fence),
            (HeadShape::Hot, Recovered::Fenced(_), Transition::Install { base }, NextShape::Hot { .. })
            | (HeadShape::Cold { .. }, Recovered::NotRun, Transition::Install { base },
                NextShape::Hot { handover: None }) => Ok(SuccessorEffect::Install { base }),
            (HeadShape::Hot, Recovered::Fenced(_), Transition::Park { .. }, NextShape::Park { .. })
            | (HeadShape::Cold { .. }, Recovered::NotRun, Transition::End { kind: EndKind::Moved, .. },
                NextShape::End(EndingShape::Moved { checkpoint: None }))
            | (HeadShape::Hot, Recovered::Fenced(_), Transition::End { kind: EndKind::Moved, .. },
                NextShape::End(EndingShape::Moved { checkpoint: None }))
            | (HeadShape::Hot, Recovered::Fenced(_), Transition::End { kind: EndKind::Terminal, .. },
                NextShape::End(EndingShape::Terminal { .. }))
            | (HeadShape::Cold { .. }, Recovered::NotRun, Transition::End { kind: EndKind::Terminal, .. },
                NextShape::End(EndingShape::Terminal { .. }))
            | (HeadShape::Hot, Recovered::Fenced(_), Transition::End { kind: EndKind::Split, .. },
                NextShape::End(EndingShape::Split { .. }))
            | (HeadShape::Cold { .. }, Recovered::NotRun, Transition::End { kind: EndKind::Split, .. },
                NextShape::End(EndingShape::Split { .. })) => Ok(SuccessorEffect::Commit(effect)),
            (
                HeadShape::Cold { through, checkpointed },
                Recovered::NotRun,
                Transition::Reroot { .. },
                NextShape::Reroot { through: to, leaves, fold_matches },
            ) => {
                // RootBasis::fold repeats these checks when it builds the basis.
                if to <= through {
                    Err(SuccessorRefusal::Retained(Refusal::StaleRoot { through }))
                } else if leaves != to - through {
                    Err(SuccessorRefusal::Retained(Refusal::InvalidBasis))
                } else if !fold_matches {
                    Err(SuccessorRefusal::ChainMismatch { chain: folded_chain })
                } else if !checkpointed {
                    Err(SuccessorRefusal::Retained(Refusal::InvalidBasis))
                } else {
                    Ok(SuccessorEffect::Commit(effect))
                }
            },
            (HeadShape::Hot, Recovered::Fenced(_), Transition::End { kind: EndKind::Moved, .. },
                NextShape::End(EndingShape::Moved { checkpoint: Some(_) })) => {
                if fetched_root {
                    Ok(SuccessorEffect::Commit(effect))
                } else {
                    Err(SuccessorRefusal::RootUnavailable)
                }
            },
            (HeadShape::Hot, Recovered::NoQuorum, Transition::DeclareLoss,
                NextShape::End(EndingShape::Lost { .. })) => {
                if !durable_supplied {
                    Ok(SuccessorEffect::FindBirth)
                } else if fetched_root {
                    Ok(SuccessorEffect::Commit(effect))
                } else {
                    Err(SuccessorRefusal::RootUnavailable)
                }
            },
            _ => Err(SuccessorRefusal::Corrupted),
        },
    };
    (decision, planned)
}

/// An installed base is one past the cut and stays in the position space.
fn install_base_is_end_plus_one(head: HeadShape, next: NextShape, recovered: Recovered) {
    let result = transition(head, next, recovered);
    if let Ok(Transition::Install { base }) = result {
        assert(base < u64::MAX);
        match head {
            HeadShape::Hot => match recovered {
                Recovered::Fenced(cut) => assert(base as int == cut.through as int + 1),
                _ => assert(false),
            },
            HeadShape::Cold { through, .. } => assert(base as int == through as int + 1),
            HeadShape::End { .. } => assert(false),
        }
    }
}

// ---- Rendezvous ranking -----------------------------------------

spec fn rendezvous_precedes(scores: Seq<u64>, first: usize, second: usize) -> bool {
    scores[first as int] > scores[second as int]
        || (scores[first as int] == scores[second as int] && first < second)
}

/// Each pass takes the next member of the stable descending ranking.
fn rendezvous_walk_is_a_ranking(scores: &[u64], mut taken: Vec<bool>, passes: usize)
    -> (ranked: Vec<usize>)
    requires
        passes <= scores@.len(),
        taken@.len() == scores@.len(),
        forall|j: int| 0 <= j < taken@.len() ==> !(#[trigger] taken@[j]),
    ensures
        ranked@.len() == passes,
        ranked@.no_duplicates(),
        forall|i: int| 0 <= i < ranked@.len() ==> (#[trigger] ranked@[i]) < scores@.len(),
        forall|i: int, j: int| 0 <= i < j < ranked@.len()
            ==> #[trigger] rendezvous_precedes(scores@, ranked@[i], ranked@[j]),
        forall|i: int, j: int| 0 <= i < ranked@.len() && 0 <= j < scores@.len()
            && !ranked@.contains(j as usize)
            ==> #[trigger] rendezvous_precedes(scores@, ranked@[i], j as usize),
{
    broadcast use vstd::seq::group_seq_lemmas;
    broadcast use vstd::set_lib::range_set_properties;
    broadcast use vstd::set::group_set_lemmas;

    let score_count = scores.len();
    let mut ranked = Vec::<usize>::new();
    let ghost mut free = Set::range(0, scores@.len() as int);
    while ranked.len() < passes
        invariant
            ranked@.len() <= passes <= scores@.len(),
            scores@.len() == score_count,
            taken@.len() == scores@.len(),
            free.len() + ranked@.len() == scores@.len(),
            forall|j: int| #[trigger] free.contains(j)
                <==> (0 <= j < scores@.len() && !taken@[j]),
            forall|j: int| 0 <= j < scores@.len()
                ==> (#[trigger] taken@[j]) == ranked@.contains(j as usize),
            forall|i: int| 0 <= i < ranked@.len() ==> (#[trigger] ranked@[i]) < scores@.len(),
            forall|i: int, j: int| 0 <= i < j < ranked@.len()
                ==> #[trigger] rendezvous_precedes(scores@, ranked@[i], ranked@[j]),
            forall|i: int, j: int| 0 <= i < ranked@.len() && 0 <= j < scores@.len() && !taken@[j]
                ==> #[trigger] rendezvous_precedes(scores@, ranked@[i], j as usize),
        decreases passes - ranked@.len(),
    {
        let winner = match rendezvous_best(scores, taken.as_slice()) {
            Some(winner) => winner,
            None => {
                assert forall|j: int| #[trigger] free.contains(j) implies false by {
                    assert(0 <= j < scores@.len() && !taken@[j]);
                    assert(taken@[j]);
                };
                assert(free =~= Set::<int>::empty());
                assert(false);
                return ranked;
            },
        };
        let ghost prior = ranked@;
        let ghost prior_taken = taken@;
        let ghost prior_free = free;
        assert(prior_free.contains(winner as int));
        taken[winner] = true;
        ranked.push(winner);
        proof {
            free = prior_free.remove(winner as int);
            assert(taken@ == prior_taken.update(winner as int, true));
            assert(ranked@ == prior.push(winner));
            assert forall|j: int| #[trigger] free.contains(j)
                <==> (0 <= j < scores@.len() && !taken@[j]) by {
                assert(prior_free.contains(j)
                    <==> (0 <= j < scores@.len() && !prior_taken[j]));
            };
            assert forall|j: int| 0 <= j < scores@.len()
                implies (#[trigger] taken@[j]) == ranked@.contains(j as usize) by {
                if j == winner as int {
                    assert(ranked@[prior.len() as int] == winner);
                    assert(ranked@.contains(j as usize));
                } else {
                    assert(taken@[j] == prior_taken[j]);
                    assert(prior_taken[j] == prior.contains(j as usize));
                    assert(0 <= j <= usize::MAX);
                    assert((j as usize) as int == j);
                    if prior.contains(j as usize) {
                        let i = choose|i: int| 0 <= i < prior.len() && prior[i] == j as usize;
                        assert(ranked@[i] == prior[i]);
                    }
                    if ranked@.contains(j as usize) {
                        let i = choose|i: int| 0 <= i < ranked@.len() && ranked@[i] == j as usize;
                        assert(i <= prior.len());
                        if i == prior.len() {
                            assert(ranked@[i] == winner);
                            assert(j as usize == winner);
                            assert(j == winner as int);
                            assert(false);
                        }
                        assert(i < prior.len());
                        assert(prior[i] == j as usize);
                    }
                }
            };
            assert forall|i: int, j: int| 0 <= i < j < ranked@.len()
                implies #[trigger] rendezvous_precedes(scores@, ranked@[i], ranked@[j]) by {
                assert(ranked@[i] == prior[i]);
                if j < prior.len() {
                    assert(ranked@[j] == prior[j]);
                    assert(rendezvous_precedes(scores@, prior[i], prior[j]));
                } else {
                    assert(ranked@[j] == winner);
                    assert(rendezvous_precedes(scores@, prior[i], winner));
                }
            };
            assert forall|i: int, j: int| 0 <= i < ranked@.len() && 0 <= j < scores@.len() && !taken@[j]
                implies #[trigger] rendezvous_precedes(scores@, ranked@[i], j as usize) by {
                assert(0 <= j <= usize::MAX);
                assert((j as usize) as int == j);
                assert(j != winner as int && !prior_taken[j]);
                if i < prior.len() {
                    assert(ranked@[i] == prior[i]);
                    assert(rendezvous_precedes(scores@, prior[i], j as usize));
                } else {
                    assert(i == prior.len());
                    assert(ranked@[i] == winner);
                    assert(scores@[j] <= scores@[winner as int]);
                    if j < winner as int {
                        assert(scores@[j] < scores@[winner as int]);
                    }
                    assert(winner as int != j);
                    assert(rendezvous_precedes(scores@, winner, j as usize));
                }
            };
        }
    }
    assert forall|i: int, j: int| 0 <= i < ranked@.len() && 0 <= j < ranked@.len() && i != j
        implies ranked@[i] != ranked@[j] by {
        if i < j {
            assert(rendezvous_precedes(scores@, ranked@[i], ranked@[j]));
        } else {
            assert(rendezvous_precedes(scores@, ranked@[j], ranked@[i]));
        }
    };
    ranked
}

// ---- Bounded placement ------------------------------------------

struct PlacementCandidate {
    rank: u32,
    active: bool,
    excluded: bool,
}

impl PlacementCandidate {
    spec fn eligible(self) -> bool {
        self.active && !self.excluded
    }
}

struct ZoneNomination {
    first: usize,
    second: Option<usize>,
    prefer_second: bool,
}

spec fn lowest_eligible_bucket(candidates: Seq<PlacementCandidate>, index: usize) -> bool {
    &&& index < candidates.len()
    &&& candidates[index as int].eligible()
    &&& forall|j: int| 0 <= j < candidates.len() && (#[trigger] candidates[j]).eligible()
        ==> candidates[index as int].rank <= candidates[j].rank
}

impl ZoneNomination {
    spec fn selected(self) -> usize {
        match self.second {
            Some(second) if self.prefer_second => second,
            _ => self.first,
        }
    }

    spec fn from_best_bucket(self, candidates: Seq<PlacementCandidate>) -> bool {
        lowest_eligible_bucket(candidates, self.first)
            && match self.second {
                Some(second) => second != self.first && lowest_eligible_bucket(candidates, second),
                None => true,
            }
    }
}

spec fn placement_scored(nominations: Seq<Option<ZoneNomination>>) -> nat
    decreases nominations.len(),
{
    if nominations.len() == 0 {
        0
    } else {
        placement_scored(nominations.drop_last()) + match nominations.last() {
            None => 0nat,
            Some(nomination) => if nomination.second is Some { 2nat } else { 1nat },
        }
    }
}

proof fn placement_scoring_is_bounded(nominations: Seq<Option<ZoneNomination>>)
    ensures placement_scored(nominations) <= 2 * nominations.len(),
    decreases nominations.len(),
{
    if nominations.len() > 0 {
        placement_scoring_is_bounded(nominations.drop_last());
        assert(nominations.drop_last().len() + 1 == nominations.len());
        reveal_with_fuel(placement_scored, 2);
    } else {
        reveal_with_fuel(placement_scored, 1);
    }
}

/// Each zone nominates from its lowest bucket of active, non-excluded
/// keepers before ranking up to two candidates. The zone
/// order is the ranking of zones with nominations. Compare either pair
/// member by load and truncate that zone order to the first three.
spec fn placement_members(
    nominations: Seq<Option<ZoneNomination>>,
    zone_order: Seq<usize>,
) -> Option<Seq<(usize, usize)>> {
    if zone_order.len() < 3 {
        None
    } else {
        Some(Seq::new(3, |i: int| {
            let zone = zone_order[i];
            let nomination = nominations[zone as int]->0;
            (zone, nomination.selected())
        }))
    }
}

spec fn valid_placement_nominations(
    zones: Seq<Seq<PlacementCandidate>>,
    nominations: Seq<Option<ZoneNomination>>,
    zone_order: Seq<usize>,
) -> bool {
    &&& nominations.len() == zones.len()
    &&& zone_order.no_duplicates()
    &&& forall|i: int| 0 <= i < zone_order.len() ==> (#[trigger] zone_order[i]) < zones.len()
        && (nominations[zone_order[i] as int] is Some)
    &&& forall|z: int| 0 <= z < zones.len() ==> match (#[trigger] nominations[z]) {
        Some(nomination) => nomination.from_best_bucket(zones[z]),
        None => true,
    }
}

proof fn choose_one_per_zone(
    zones: Seq<Seq<PlacementCandidate>>,
    nominations: Seq<Option<ZoneNomination>>,
    zone_order: Seq<usize>,
)
    requires
        valid_placement_nominations(zones, nominations, zone_order),
    ensures
        placement_scored(nominations) <= 2 * zones.len(),
        match placement_members(nominations, zone_order) {
            None => zone_order.len() < 3,
            Some(members) => {
                &&& members.len() == 3
                &&& forall|i: int, j: int| 0 <= i < j < members.len()
                    ==> (#[trigger] members[i]).0 != (#[trigger] members[j]).0
                &&& forall|i: int| 0 <= i < members.len()
                    ==> (#[trigger] members[i]).0 < zones.len()
                        && lowest_eligible_bucket(zones[members[i].0 as int], members[i].1)
            },
        },
{
    placement_scoring_is_bounded(nominations);
    if zone_order.len() >= 3 {
        broadcast use vstd::seq::group_seq_lemmas;
        let members = placement_members(nominations, zone_order)->0;
        assert(members.len() == 3);
        assert forall|i: int, j: int| 0 <= i < j < members.len()
            implies (#[trigger] members[i]).0 != (#[trigger] members[j]).0 by {
            assert(members[i].0 == zone_order[i]);
            assert(members[j].0 == zone_order[j]);
        };
        assert forall|i: int| 0 <= i < members.len()
            implies (#[trigger] members[i]).0 < zones.len()
                && lowest_eligible_bucket(zones[members[i].0 as int], members[i].1) by {
            let zone = zone_order[i];
            assert(zone < zones.len() && (nominations[zone as int] is Some));
            let nomination = nominations[zone as int]->0;
            assert(nomination.from_best_bucket(zones[zone as int]));
            assert(members[i] == (zone, nomination.selected()));
        };
    }
}

spec fn zone_has_placeable_keeper(candidates: Seq<PlacementCandidate>) -> bool {
    exists|i: int| 0 <= i < candidates.len() && (#[trigger] candidates[i]).eligible()
}

/// The filter used by `choose_scored` precedes both bucket and keeper ranking.
proof fn choose_active(
    zones: Seq<Seq<PlacementCandidate>>,
    nominations: Seq<Option<ZoneNomination>>,
    zone_order: Seq<usize>,
)
    requires
        valid_placement_nominations(zones, nominations, zone_order),
    ensures
        forall|z: int| 0 <= z < zones.len() && !(#[trigger] zone_has_placeable_keeper(zones[z]))
            ==> (nominations[z] is None) && !zone_order.map_values(|zone: usize| zone as int).contains(z),
        match placement_members(nominations, zone_order) {
            None => true,
            Some(members) => forall|i: int| #![trigger members[i]]
                0 <= i < members.len() ==> {
                let (zone, index) = members[i];
                &&& zone < zones.len()
                &&& index < zones[zone as int].len()
                &&& zones[zone as int][index as int].active
                &&& !zones[zone as int][index as int].excluded
            },
        },
{
    broadcast use vstd::seq::group_seq_lemmas;
    choose_one_per_zone(zones, nominations, zone_order);

    assert forall|z: int| 0 <= z < zones.len() && !(#[trigger] zone_has_placeable_keeper(zones[z]))
        implies (nominations[z] is None) && !zone_order.map_values(|zone: usize| zone as int).contains(z) by {
        if let Some(nomination) = nominations[z] {
            assert(nomination.from_best_bucket(zones[z]));
            assert(zones[z][nomination.first as int].eligible());
            assert(exists|i: int| 0 <= i < zones[z].len() && (#[trigger] zones[z][i]).eligible()) by {
                let i = nomination.first as int;
                assert(zones[z][i].eligible());
            };
            assert(zone_has_placeable_keeper(zones[z]));
            assert(false);
        }
        assert(nominations[z] is None);
        let numbered_zones = zone_order.map_values(|zone: usize| zone as int);
        if numbered_zones.contains(z) {
            let i = choose|i: int| 0 <= i < numbered_zones.len() && numbered_zones[i] == z;
            assert(numbered_zones[i] == zone_order[i] as int);
            assert(nominations[zone_order[i] as int] is Some);
        }
    };

    if let Some(members) = placement_members(nominations, zone_order) {
        assert forall|i: int| #![trigger members[i]]
            0 <= i < members.len() implies {
            let (zone, index) = members[i];
            &&& zone < zones.len()
            &&& index < zones[zone as int].len()
            &&& zones[zone as int][index as int].active
            &&& !zones[zone as int][index as int].excluded
        } by {
            let (zone, index) = members[i];
            assert(lowest_eligible_bucket(zones[zone as int], index));
        };
    }
}

// ---- New segments on draining keepers ------------------------------------------

#[derive(Clone, Copy)]
enum GenesisSlot {
    Absent,
    UnfencedLive,
    FencedOrTombstoned,
}

enum ModeledGenesisReply {
    ValidationRefusal,
    Fenced,
    Draining,
    Full,
    Created,
}

struct ModeledGenesisStep {
    reply: ModeledGenesisReply,
    slot: GenesisSlot,
    created_event: bool,
}

/// Scope, format, shape, predecessor and membership validation are modeled
/// by `valid`. Only the successful new genesis replays a Created event.
/// The returned slot is the one subsequent read, fence and append look up
/// until another operation changes it.
fn draining_definite(
    valid: bool,
    slot: GenesisSlot,
    draining: bool,
    has_capacity: bool,
) -> (out: ModeledGenesisStep)
    ensures
        !valid ==> out.reply == ModeledGenesisReply::ValidationRefusal,
        valid && slot == GenesisSlot::FencedOrTombstoned
            ==> out.reply == ModeledGenesisReply::Fenced,
        valid && slot == GenesisSlot::UnfencedLive
            ==> out.reply == ModeledGenesisReply::Created && !out.created_event,
        (out.reply == ModeledGenesisReply::Draining)
            <==> (valid && slot == GenesisSlot::Absent && draining),
        !out.created_event ==> out.slot == slot,
        out.created_event <==> (valid && slot == GenesisSlot::Absent && !draining && has_capacity),
        out.created_event ==> out.reply == ModeledGenesisReply::Created
            && out.slot == GenesisSlot::UnfencedLive,
{
    let reply = if !valid {
        ModeledGenesisReply::ValidationRefusal
    } else {
        match slot {
            GenesisSlot::UnfencedLive => ModeledGenesisReply::Created,
            GenesisSlot::FencedOrTombstoned => ModeledGenesisReply::Fenced,
            GenesisSlot::Absent => {
                if draining_refuses(draining, false) {
                    ModeledGenesisReply::Draining
                } else if !has_capacity {
                    ModeledGenesisReply::Full
                } else {
                    return ModeledGenesisStep {
                        reply: ModeledGenesisReply::Created,
                        slot: GenesisSlot::UnfencedLive,
                        created_event: true,
                    };
                }
            },
        }
    };
    ModeledGenesisStep { reply, slot, created_event: false }
}

enum ModeledGenesisRefusal {
    Full,
    Other,
}

/// `prepare` folds each response into the round. The other members' votes
/// are supplied as a count. Only the Draining branch's refusal mapping is
/// in scope here. A final round can still finish using the other votes.
fn draining_reply_is_not_a_created_vote(
    reply: ModeledGenesisReply,
    other_created: usize,
    members: usize,
    key_created: bool,
    last_attempt: bool,
    quorum: usize,
) -> (out: (usize, bool, Option<ModeledGenesisRefusal>, GenesisStep))
    requires
        other_created < members,
    ensures
        reply == ModeledGenesisReply::Draining ==> {
            &&& out.0 == other_created
            &&& out.1
            &&& out.2 == Some(ModeledGenesisRefusal::Full)
            &&& (out.3 == GenesisStep::Retry) == (!last_attempt || other_created < quorum)
            &&& (out.3 == GenesisStep::Ready)
                == (last_attempt && other_created >= quorum && key_created)
        },
{
    let (created, excluded, refusal) = match reply {
        ModeledGenesisReply::Created => (other_created + 1, false, None),
        ModeledGenesisReply::Draining => (other_created, true, Some(ModeledGenesisRefusal::Full)),
        _ => (other_created, true, Some(ModeledGenesisRefusal::Other)),
    };
    let next = genesis_step(key_created, created, members, last_attempt, quorum);
    (created, excluded, refusal, next)
}

// ---- Witness reuse ------------------------------------------------

/// Rounded drift is monotone and grows by at most the elapsed increment.
proof fn drift_increment_is_bounded(earlier: u64, later: u64, ppm: u64)
    requires
        earlier <= later,
        ppm <= 1_000_000,
    ensures
        0 <= drift_bound(later, ppm) - drift_bound(earlier, ppm)
            <= later as int - earlier as int,
{
    use vstd::arithmetic::div_mod::{
        lemma_div_is_ordered, lemma_fundamental_div_mod, lemma_fundamental_div_mod_converse,
        lemma_mod_division_less_than_divisor,
    };
    use vstd::arithmetic::mul::{
        lemma_mul_inequality, lemma_mul_is_commutative, lemma_mul_is_distributive_sub,
    };

    let scale = 1_000_000int;
    let rate = ppm as int;
    let delta = later as int - earlier as int;
    let first = earlier as int * rate + (scale - 1);
    let last = later as int * rate + (scale - 1);
    let upper = first + delta * scale;
    lemma_mul_inequality(earlier as int, later as int, rate);
    lemma_div_is_ordered(first, last, scale);

    lemma_mul_is_distributive_sub(rate, later as int, earlier as int);
    lemma_mul_is_commutative(rate, later as int);
    lemma_mul_is_commutative(rate, earlier as int);
    lemma_mul_inequality(rate, scale, delta);
    lemma_mul_is_commutative(rate, delta);
    lemma_mul_is_commutative(scale, delta);
    assert(last <= upper);
    lemma_div_is_ordered(last, upper, scale);

    // Adding whole multiples of the divisor adds exactly that many to the quotient.
    lemma_fundamental_div_mod(first, scale);
    lemma_mod_division_less_than_divisor(first, scale);
    assert(upper == (first / scale + delta) * scale + first % scale);
    lemma_fundamental_div_mod_converse(upper, scale, first / scale + delta, first % scale);
}

fn witness_reuse_monotone(
    lo: i64,
    hi: i64,
    earlier: u64,
    later: u64,
    reuse: u64,
    ppm: u64,
    max_step: u64,
)
    requires
        earlier <= later,
        ppm <= 1_000_000,
{
    let first = witness_reuse(lo, hi, earlier, reuse, ppm, max_step);
    let last = witness_reuse(lo, hi, later, reuse, ppm, max_step);
    if let (Some(first), Some(last)) = (first, last) {
        proof { drift_increment_is_bounded(earlier, later, ppm); }
        assert(first.lo <= last.lo);
        assert(first.hi <= last.hi);
        assert(first.hi as int - first.lo as int <= last.hi as int - last.lo as int);
    }
}

fn witness_reuse_bounded(lo: i64, hi: i64, elapsed: u64, reuse: u64, ppm: u64, max_step: u64)
    requires
        ppm <= 1_000_000,
{
    if let Some(window) = witness_reuse(lo, hi, elapsed, reuse, ppm, max_step) {
        assert(window.hi as int - hi as int <= max_step as int);
        assert(window.hi as int - window.lo as int <= max_step as int);
    }
}

// ---- Witness sampling --------------------------------------------

/// The caller uses a limit of three for the distinct zone list and two for
/// the keepers in each picked zone. Source indices break score ties.
fn witness_pick_prefix(scores: &[u64], taken: Vec<bool>, limit: usize) -> (picks: Vec<usize>)
    requires
        taken@.len() == scores@.len(),
        forall|i: int| 0 <= i < taken@.len() ==> !(#[trigger] taken@[i]),
    ensures
        picks@.len() == if scores@.len() < limit { scores@.len() } else { limit as nat },
        picks@.no_duplicates(),
        forall|i: int| 0 <= i < picks@.len() ==> (#[trigger] picks@[i]) < scores@.len(),
{
    let n = scores.len();
    let passes = if n < limit { n } else { limit };
    rendezvous_walk_is_a_ranking(scores, taken, passes)
}

spec fn witness_request_count(attempts: Seq<nat>) -> nat
    decreases attempts.len(),
{
    if attempts.len() == 0 {
        0
    } else {
        witness_request_count(attempts.drop_last()) + attempts.last()
    }
}

/// Each selected zone stops at its first valid reply or after two attempts.
proof fn witness_request_bound(attempts: Seq<nat>)
    requires
        attempts.len() <= 3,
        forall|i: int| 0 <= i < attempts.len() ==> #[trigger] attempts[i] <= 2,
    ensures
        witness_request_count(attempts) <= 2 * attempts.len(),
        witness_request_count(attempts) <= 6,
    decreases attempts.len(),
{
    broadcast use vstd::seq::group_seq_lemmas;
    reveal_with_fuel(witness_request_count, 2);
    if attempts.len() > 0 {
        let prior = attempts.drop_last();
        assert forall|i: int| 0 <= i < prior.len() implies #[trigger] prior[i] <= 2 by {
            assert(prior[i] == attempts[i]);
        };
        assert(attempts.last() == attempts[attempts.len() - 1]);
        witness_request_bound(prior);
    }
}

struct WitnessSample {
    zone: usize,
    keeper: u128,
}

spec fn sample_has_keeper(answers: Seq<WitnessSample>, keeper: u128) -> bool {
    exists|i: int| 0 <= i < answers.len() && (#[trigger] answers[i]).keeper == keeper
}

spec fn distinct_witness_samples(answers: Seq<WitnessSample>) -> bool {
    forall|i: int, j: int| 0 <= i < j < answers.len()
        ==> (#[trigger] answers[i]).zone != (#[trigger] answers[j]).zone
            && answers[i].keeper != answers[j].keeper
}

/// Per-zone reply validation has already checked the requested cell, nonce,
/// keeper and zone. The join appends only replies from a new keeper.
spec fn count_witness_reply(
    prior: Seq<WitnessSample>,
    reply: Option<WitnessSample>,
) -> Seq<WitnessSample> {
    match reply {
        Some(answer) if !sample_has_keeper(prior, answer.keeper) => prior.push(answer),
        _ => prior,
    }
}

#[verifier::opaque]
spec fn covers_witness_zones(samples: Seq<WitnessSample>, picks: Seq<usize>, zone_index: int) -> bool {
    forall|i: int| #![trigger samples[i]]
        0 <= i < samples.len()
        ==> picks.take(zone_index + 1).contains(samples[i].zone)
}

proof fn witness_join_keeps_distinct_answers(
    prior: Seq<WitnessSample>,
    reply: Option<WitnessSample>,
    picks: Seq<usize>,
    zone_index: int,
)
    requires
        0 <= zone_index < picks.len(),
        picks.no_duplicates(),
        prior.len() <= zone_index,
        distinct_witness_samples(prior),
        forall|i: int| #![trigger prior[i]]
            0 <= i < prior.len() ==> exists|j: int| 0 <= j < zone_index
                && (#[trigger] picks[j]) == prior[i].zone,
        reply is Some ==> (reply->0).zone == picks[zone_index],
    ensures
        count_witness_reply(prior, reply).len() <= zone_index + 1,
        distinct_witness_samples(count_witness_reply(prior, reply)),
        covers_witness_zones(count_witness_reply(prior, reply), picks, zone_index),
{
    broadcast use vstd::seq::group_seq_lemmas;
    let next = count_witness_reply(prior, reply);
    if let Some(answer) = reply {
        if !sample_has_keeper(prior, answer.keeper) {
            assert(next == prior.push(answer));
            assert(next[prior.len() as int] == answer);
            assert forall|i: int, j: int| 0 <= i < j < next.len()
                implies (#[trigger] next[i]).zone != (#[trigger] next[j]).zone
                    && next[i].keeper != next[j].keeper by {
                assert(next[i] == prior[i]);
                if j < prior.len() {
                    assert(next[j] == prior[j]);
                } else {
                    assert(j == prior.len());
                    assert(next[j] == answer);
                    let z = choose|z: int| 0 <= z < zone_index && picks[z] == prior[i].zone;
                    assert(picks[z] != picks[zone_index]);
                    if prior[i].keeper == answer.keeper {
                        assert(sample_has_keeper(prior, answer.keeper));
                    }
                }
            };
        }
    }
    assert(next.len() <= prior.len() + 1);
    let covered = picks.take(zone_index + 1);
    assert(covers_witness_zones(next, picks, zone_index)) by {
        reveal(covers_witness_zones);
        assert forall|i: int| 0 <= i < next.len()
            implies #[trigger] covered.contains(next[i].zone) by {
            let j = if i < prior.len() {
                assert(next[i] == prior[i]);
                choose|j: int| 0 <= j < zone_index && picks[j] == prior[i].zone
            } else {
                assert(reply is Some);
                assert(i == prior.len());
                assert(next[i] == reply->0);
                zone_index
            };
            assert(0 <= j < covered.len());
            assert(covered[j] == picks[j]);
            assert(covered[j] == next[i].zone);
            assert(covered.contains(next[i].zone));
        };
    };
}

spec fn witness_extents(times: Seq<i64>) -> (i64, i64)
    decreases times.len(),
{
    if times.len() <= 1 {
        (times[0], times[0])
    } else {
        let (lo, hi) = witness_extents(times.drop_last());
        let t = times.last();
        (if t < lo { t } else { lo }, if t > hi { t } else { hi })
    }
}

proof fn witness_extents_are_min_and_max(times: Seq<i64>)
    requires
        times.len() > 0,
    ensures
        times.contains(witness_extents(times).0),
        times.contains(witness_extents(times).1),
        forall|i: int| 0 <= i < times.len()
            ==> witness_extents(times).0 <= #[trigger] times[i] <= witness_extents(times).1,
    decreases times.len(),
{
    broadcast use vstd::seq::group_seq_lemmas;
    reveal_with_fuel(witness_extents, 2);
    if times.len() == 1 {
        assert(times.contains(times[0]));
    } else {
        let prior = times.drop_last();
        witness_extents_are_min_and_max(prior);
        let (lo, hi) = witness_extents(prior);
        let low_index = choose|i: int| 0 <= i < prior.len() && prior[i] == lo;
        let high_index = choose|i: int| 0 <= i < prior.len() && prior[i] == hi;
        assert(times[low_index] == lo && times[high_index] == hi);
        assert(times.contains(lo) && times.contains(hi));
        assert(times.contains(times.last()));
        assert forall|i: int| 0 <= i < times.len()
            implies witness_extents(times).0 <= #[trigger] times[i] <= witness_extents(times).1 by {
            if i < prior.len() {
                assert(times[i] == prior[i]);
            } else {
                assert(times[i] == times.last());
            }
        };
    }
}

enum WitnessRefusal {
    NotInScope,
    Unreachable,
}

/// After filtering the counted answers by the mask from the law, the
/// number of inlier times equals the number of distinct inlier zones.
spec fn witness_sample_result(inliers: Seq<i64>, refused: bool)
    -> Result<(i64, i64), WitnessRefusal>
{
    if inliers.len() >= 2 {
        Ok(witness_extents(inliers))
    } else if refused {
        Err(WitnessRefusal::NotInScope)
    } else {
        Err(WitnessRefusal::Unreachable)
    }
}

proof fn witness_sampling_result(inliers: Seq<i64>, refused: bool)
    ensures
        (witness_sample_result(inliers, refused) is Ok) <==> inliers.len() >= 2,
        (witness_sample_result(inliers, refused) == Err(WitnessRefusal::NotInScope))
            <==> inliers.len() < 2 && refused,
        (witness_sample_result(inliers, refused) == Err(WitnessRefusal::Unreachable))
            <==> inliers.len() < 2 && !refused,
        match witness_sample_result(inliers, refused) {
            Ok((lo, hi)) => inliers.contains(lo) && inliers.contains(hi)
                && forall|i: int| 0 <= i < inliers.len() ==> lo <= #[trigger] inliers[i] <= hi,
            Err(_) => true,
        },
{
    if inliers.len() >= 2 {
        witness_extents_are_min_and_max(inliers);
    }
}

fn witness_samples_keep_inliers(times: &[i64], max_step: i64)
    requires
        times@.len() <= 3,
        max_step >= 0,
{
    match witness_inliers(times, max_step) {
        None => assert(times@.len() == 0),
        Some(inliers) => {
            let median = times[inliers.median];
            assert(forall|i: int| 0 <= i < times@.len() ==> (#[trigger] inliers.keep@[i])
                == (times@[i] as int <= median as int + max_step as int));
            assert(forall|i: int| 0 <= i < times@.len()
                && (forall|j: int| 0 <= j < times@.len() ==> times@[i] <= times@[j])
                ==> inliers.keep@[i]);
        },
    }
}

proof fn count_at_most_for_three(times: Seq<i64>, bound: i64)
    requires
        times.len() == 3,
    ensures
        times_at_most(times, bound)
            == (if times[0] <= bound { 1nat } else { 0nat })
                + (if times[1] <= bound { 1nat } else { 0nat })
                + (if times[2] <= bound { 1nat } else { 0nat }),
{
    broadcast use vstd::seq::group_seq_lemmas;
    reveal_with_fuel(times_at_most, 4);
    let first_two = times.drop_last();
    let first = first_two.drop_last();
    assert(first_two.len() == 2 && first.len() == 1 && first.drop_last().len() == 0);
    assert(times.last() == times[2]);
    assert(first_two.last() == times[1]);
    assert(first.last() == times[0]);
}

/// The middle of three answers is the lower median, in any arrival order.
fn witness_drops_one_stuck_answer(
    times: &[i64],
    max_step: i64,
    first: usize,
    second: usize,
    stuck: usize,
)
    requires
        times@.len() == 3,
        max_step >= 0,
        first < 3 && second < 3 && stuck < 3,
        first != second && first != stuck && second != stuck,
        times@[first as int] <= times@[second as int],
        times@[stuck as int] as int > times@[second as int] as int + max_step as int,
{
    match witness_inliers(times, max_step) {
        None => assert(false),
        Some(inliers) => {
            let middle = times[second];
            let median = times[inliers.median];
            proof {
                assert(first == 0 || first == 1 || first == 2);
                assert(second == 0 || second == 1 || second == 2);
                assert(stuck == 0 || stuck == 1 || stuck == 2);
                count_at_most_for_three(times@, middle);
                assert(times_at_most(times@, middle) >= 2);
                assert(median <= middle);
                if median < middle {
                    count_at_most_for_three(times@, median);
                    assert(times_at_most(times@, median) <= 1);
                    assert(times_at_most(times@, median) >= 2);
                    assert(false);
                }
            }
            assert(inliers.keep@[first as int] && inliers.keep@[second as int]);
            assert(!inliers.keep@[stuck as int]);
        },
    }
}

// ---- Hint bucket splits ----------------------------------------

spec fn split_members(members: Set<u64>, depth: u32, side: bool) -> Set<u64> {
    members.filter(|hash: u64| side_of(hash, depth) == side)
}

/// The publisher puts each member exactly in the child that its hash names.
proof fn split_partitions(members: Set<u64>, depth: u32, parent: u64)
    requires
        depth < 64,
        forall|h: u64| #[trigger] members.contains(h) ==> prefix_of(h, depth) == parent,
    ensures
        split_members(members, depth, false).intersect(split_members(members, depth, true))
            =~= Set::<u64>::empty(),
        split_members(members, depth, false).union(split_members(members, depth, true)) =~= members,
        forall|h: u64| #[trigger] split_members(members, depth, false).contains(h)
            ==> prefix_of(h, (depth + 1) as u32) == (parent << 1u64),
        forall|h: u64| #[trigger] split_members(members, depth, true).contains(h)
            ==> prefix_of(h, (depth + 1) as u32) == ((parent << 1u64) | 1u64),
{
    broadcast use vstd::set::group_set_lemmas;
    let low = split_members(members, depth, false);
    let high = split_members(members, depth, true);
    assert(low.intersect(high) =~= Set::<u64>::empty());
    assert(low.union(high) =~= members);

    assert forall|h: u64| #[trigger] low.contains(h)
        implies prefix_of(h, (depth + 1) as u32) == (parent << 1u64) by {
        split_prefix_bits(h, depth);
        assert(members.contains(h) && !side_of(h, depth));
        assert(prefix_of(h, depth) == parent);
        assert((parent << 1u64) | 0u64 == (parent << 1u64)) by (bit_vector);
    };
    assert forall|h: u64| #[trigger] high.contains(h)
        implies prefix_of(h, (depth + 1) as u32) == ((parent << 1u64) | 1u64) by {
        split_prefix_bits(h, depth);
        assert(members.contains(h) && side_of(h, depth));
        assert(prefix_of(h, depth) == parent);
    };
}

// ---- Bounded bucket descent ------------------------------------

/// Arbitrary replies, including a split observed while initially ascending
/// and a missing bucket after going down. Reserve one read for termination.
fn walk_terminates(start: u32, replies: &[BucketSeen]) -> (reads: u32)
    requires
        start <= 64,
        replies@.len() >= MAX_BUCKET_READS,
    ensures
        1 <= reads <= MAX_BUCKET_READS,
{
    assert(MAX_BUCKET_READS == 130);
    let mut depth = start;
    let mut descending = false;
    let mut reads = 0u32;
    while reads < MAX_BUCKET_READS
        invariant
            depth <= 64,
            replies@.len() >= MAX_BUCKET_READS,
            0 <= walk_measure(depth, descending),
            reads as int + walk_measure(depth, descending) < MAX_BUCKET_READS as int,
        decreases walk_measure(depth, descending),
    {
        let seen = replies[reads as usize];
        reads += 1;
        match bucket_walk(depth, descending, seen) {
            BucketWalk::Read { depth: next, descending: down } => {
                depth = next;
                descending = down;
            },
            BucketWalk::Found | BucketWalk::Empty => return reads,
        }
    }
    assert(false);
    reads
}

/// The direct lookup spends one GET; only a miss starts the bucket walk.
fn member_lookup_bounded(cached: u32, direct_found: bool, replies: &[BucketSeen]) -> (gets: u32)
    requires
        !direct_found ==> replies@.len() >= MAX_BUCKET_READS,
    ensures
        1 <= gets <= MEMBER_LOOKUP_READS,
        direct_found ==> gets == 1,
{
    assert(MEMBER_LOOKUP_READS == 1 + MAX_BUCKET_READS);
    assert(MAX_BUCKET_READS == 130);
    let (depth, follow_walk) = member_lookup(cached, direct_found);
    if follow_walk {
        1 + walk_terminates(depth, replies)
    } else {
        1
    }
}

/// A trie maps (depth, prefix) to its summary kind (true for a split).
/// Each non-root bucket has a split parent; a published split has both
/// children. The empty map is a zone before its root is written.
#[verifier::opaque]
spec fn complete_bucket_trie(trie: Map<(u32, u64), bool>) -> bool {
    forall|bucket: (u32, u64)| #[trigger] trie.dom().contains(bucket) ==> {
        let (depth, prefix) = bucket;
        &&& depth <= 64
        &&& if depth == 0 {
            prefix == 0
        } else {
            let parent = ((depth - 1) as u32, prefix >> 1u64);
            trie.dom().contains(parent) && trie[parent]
        }
        &&& trie[bucket] ==> depth < 64
            && trie.dom().contains(((depth + 1) as u32, prefix << 1u64))
            && trie.dom().contains(((depth + 1) as u32, (prefix << 1u64) | 1u64))
    }
}

spec fn target_bucket_seen(trie: Map<(u32, u64), bool>, target: u64, depth: u32) -> BucketSeen {
    let bucket = (depth, prefix_of(target, depth));
    if !trie.dom().contains(bucket) {
        BucketSeen::Missing
    } else if trie[bucket] {
        BucketSeen::Split
    } else {
        BucketSeen::Leaf
    }
}

#[verifier::rlimit(30)]
proof fn target_ancestor_is_split(trie: Map<(u32, u64), bool>, target: u64, depth: u32, ancestor: u32)
    requires
        complete_bucket_trie(trie),
        ancestor < depth <= 64,
        target_bucket_seen(trie, target, depth) != BucketSeen::Missing,
    ensures
        target_bucket_seen(trie, target, ancestor) == BucketSeen::Split,
    decreases depth - ancestor,
{
    let parent_depth = (depth - 1) as u32;
    let bucket = (depth, prefix_of(target, depth));
    assert(trie.dom().contains(bucket));
    split_prefix_bits(target, parent_depth);
    let parent = (parent_depth, prefix_of(target, parent_depth));
    assert(parent == (parent_depth, prefix_of(target, depth) >> 1u64));
    assert(trie.dom().contains(parent) && trie[parent]) by {
        reveal(complete_bucket_trie);
        assert(trie.dom().contains(bucket));
    };
    assert(target_bucket_seen(trie, target, parent_depth) == BucketSeen::Split);
    if ancestor < parent_depth {
        target_ancestor_is_split(trie, target, parent_depth, ancestor);
    }
}

enum TrieWalkResult {
    Found { depth: u32, prefix: u64 },
    Empty { depth: u32 },
    Exhausted,
}

spec fn walk_trie(
    trie: Map<(u32, u64), bool>,
    target: u64,
    depth: u32,
    descending: bool,
    budget: nat,
) -> TrieWalkResult
    decreases budget,
{
    if budget == 0 {
        TrieWalkResult::Exhausted
    } else {
        match bucket_walk_action(depth, descending, target_bucket_seen(trie, target, depth)) {
            BucketWalk::Found => TrieWalkResult::Found { depth, prefix: prefix_of(target, depth) },
            BucketWalk::Empty => TrieWalkResult::Empty { depth },
            BucketWalk::Read { depth: next, descending: down } =>
                walk_trie(trie, target, next, down, (budget - 1) as nat),
        }
    }
}

#[verifier::rlimit(30)]
proof fn walk_finds_leaf_from(
    trie: Map<(u32, u64), bool>,
    target: u64,
    depth: u32,
    descending: bool,
    leaf: u32,
    budget: nat,
)
    requires
        complete_bucket_trie(trie),
        depth <= 64 && leaf <= 64,
        descending ==> depth <= leaf,
        walk_measure(depth, descending) < budget,
        target_bucket_seen(trie, target, leaf) == BucketSeen::Leaf,
    ensures
        walk_trie(trie, target, depth, descending, budget)
            == (TrieWalkResult::Found { depth: leaf, prefix: prefix_of(target, leaf) }),
    decreases budget,
{
    assert(budget > 0);
    reveal_with_fuel(walk_trie, 2);
    if depth < leaf {
        target_ancestor_is_split(trie, target, leaf, depth);
        let child = (depth + 1) as u32;
        assert(walk_measure(child, true) < walk_measure(depth, descending));
        walk_finds_leaf_from(trie, target, child, true, leaf, (budget - 1) as nat);
    } else if leaf < depth {
        assert(!descending);
        if target_bucket_seen(trie, target, depth) != BucketSeen::Missing {
            target_ancestor_is_split(trie, target, depth, leaf);
            assert(false);
        }
        let parent = (depth - 1) as u32;
        assert(walk_measure(parent, false) < walk_measure(depth, descending));
        walk_finds_leaf_from(trie, target, parent, false, leaf, (budget - 1) as nat);
    }
}

#[verifier::rlimit(30)]
proof fn walk_finds_leaf(trie: Map<(u32, u64), bool>, target: u64, cached: u32, leaf: u32)
    requires
        complete_bucket_trie(trie),
        cached <= 64 && leaf <= 64,
        target_bucket_seen(trie, target, leaf) == BucketSeen::Leaf,
    ensures
        walk_trie(trie, target, cached, false, MAX_BUCKET_READS as nat)
            == (TrieWalkResult::Found { depth: leaf, prefix: prefix_of(target, leaf) }),
{
    assert(MAX_BUCKET_READS == 130);
    walk_finds_leaf_from(trie, target, cached, false, leaf, MAX_BUCKET_READS as nat);
}

#[verifier::rlimit(30)]
proof fn walk_without_root(trie: Map<(u32, u64), bool>, target: u64, depth: u32, budget: nat)
    requires
        complete_bucket_trie(trie),
        depth <= 64,
        !trie.dom().contains((0u32, 0u64)),
        walk_measure(depth, false) < budget,
    ensures
        walk_trie(trie, target, depth, false, budget) == (TrieWalkResult::Empty { depth: 0 }),
    decreases budget,
{
    assert(budget > 0 && target_bucket_seen(trie, target, 0) == BucketSeen::Missing);
    reveal_with_fuel(walk_trie, 2);
    if depth > 0 {
        if target_bucket_seen(trie, target, depth) != BucketSeen::Missing {
            target_ancestor_is_split(trie, target, depth, 0);
            assert(false);
        }
        walk_without_root(trie, target, (depth - 1) as u32, (budget - 1) as nat);
    }
}

// ---- Keeper admission and batch coverage -------------------------

fn contiguous_holds_previous(base: u64, accepted: u64, at: u64, len: u64)
    requires
        base as int <= accepted as int + 1,
{
    match held_prefix(accepted, at, len) {
        Some(_) if base <= at && 1 <= at => {
            let holds = previous_held(base, accepted, at, len);
            assert(at as int <= accepted as int + 1);
            assert(holds);
        },
        Some(_) => {},
        None => assert(at as int > accepted as int + 1),
    }
}

#[derive(Clone, Copy)]
enum KeeperSealPath {
    Append,
    DuplicateAppend,
    Beacon,
    Repair,
}

#[derive(Clone, Copy)]
struct CheckedSealValues {
    previous: u64,
    held_previous: Option<u64>,
    tip: u64,
    held_tip: Option<u64>,
    /// The held same-end seal, if any, compared by `Live::reseal_conflict`.
    held_seal_conflicts: Option<bool>,
}

enum ComparedSealValue {
    Previous,
    SameEndSeal,
    Tip,
}

spec fn held_digest_differs(held: Option<u64>, signed: u64) -> bool {
    (held is Some) && held != Some(signed)
}

spec fn compares_same_end_seal(path: KeeperSealPath) -> bool {
    path == KeeperSealPath::Beacon || path == KeeperSealPath::DuplicateAppend
}

/// Models the comparison branches reached after the caller's validation and
/// position checks. Repair calls the previous-value gate for each covering
/// seal, using its local candidate chain for positions past accepted.
/// The returned state is the keeper's record, seal and commit state as
/// modeled by `law_tests.rs`. Append and Beacon can update `last_heard`
/// before these checks. That timer is outside the returned projection.
fn held_equivocation_refusal<State>(
    reached_checks: bool,
    path: KeeperSealPath,
    values: CheckedSealValues,
    before: State,
) -> (out: Option<(ComparedSealValue, State, usize)>)
    ensures
        (out is Some) <==> (reached_checks
            && (held_digest_differs(values.held_previous, values.previous)
                || (compares_same_end_seal(path) && values.held_seal_conflicts == Some(true))
                || (path == KeeperSealPath::Beacon && held_digest_differs(values.held_tip, values.tip)))),
        match out {
            Some((compared, after, events)) => after == before && events == 0 && match compared {
                ComparedSealValue::Previous => held_digest_differs(values.held_previous, values.previous),
                ComparedSealValue::SameEndSeal => compares_same_end_seal(path)
                    && values.held_seal_conflicts == Some(true),
                ComparedSealValue::Tip => path == KeeperSealPath::Beacon
                    && held_digest_differs(values.held_tip, values.tip),
            },
            None => true,
        },
{
    if !reached_checks {
        return None;
    }
    let same_end_seal = match path {
        KeeperSealPath::Beacon | KeeperSealPath::DuplicateAppend => true,
        _ => false,
    };
    if same_end_seal {
        if let Some(true) = values.held_seal_conflicts {
            return Some((ComparedSealValue::SameEndSeal, before, 0));
        }
    }
    let (held_previous, previous_matches) = match values.held_previous {
        Some(held) => (true, held == values.previous),
        None => (false, false),
    };
    let previous = previous_admission(held_previous, previous_matches);
    if let PreviousAdmission::Equivocation = previous {
        return Some((ComparedSealValue::Previous, before, 0));
    }
    if let KeeperSealPath::Beacon = path {
        if let Some(held) = values.held_tip {
            if held != values.tip {
                return Some((ComparedSealValue::Tip, before, 0));
            }
        }
    }
    None
}

spec fn adjacent_spans(a: SealSpan, b: SealSpan) -> bool {
    a.last == b.previous_last && a.last < b.last
}

spec fn span_holds(span: SealSpan, position: u64) -> bool {
    span.previous_last < position <= span.last
}

fn seal_rules_match_spans(a: SealSpan, b: SealSpan, position: u64, linked: bool) {
    let b_links = seal_link(a.last, b.last, b.previous_last, linked);
    let held = seal_holds(b.previous_last, b.last, position);
    assert(b_links == (adjacent_spans(a, b) && linked));
    assert(held == span_holds(b, position));
}

spec fn spans_link_in_order(spans: Seq<SealSpan>) -> bool {
    forall|i: int| 1 <= i < spans.len() ==> #[trigger] adjacent_spans(spans[i - 1], spans[i])
}

proof fn linked_spans_are_ordered(spans: Seq<SealSpan>, first: int, last: int)
    requires
        spans_link_in_order(spans),
        0 <= first < last < spans.len(),
    ensures
        spans[first].last <= spans[last].previous_last,
        spans[first].last < spans[last].last,
    decreases last - first,
{
    assert(adjacent_spans(spans[last - 1], spans[last]));
    if first < last - 1 {
        linked_spans_are_ordered(spans, first, last - 1);
    }
}

proof fn linked_spans_cover_position(spans: Seq<SealSpan>, position: u64, end: int)
    requires
        spans_link_in_order(spans),
        0 <= end < spans.len(),
        spans[0].previous_last < position <= spans[end].last,
    ensures
        exists|i: int| 0 <= i <= end && #[trigger] span_holds(spans[i], position),
    decreases end,
{
    if position > spans[end].previous_last {
        assert(span_holds(spans[end], position));
    } else {
        assert(end > 0);
        assert(adjacent_spans(spans[end - 1], spans[end]));
        linked_spans_cover_position(spans, position, end - 1);
    }
}

/// Consecutive links order the batch ends and give exactly one covering
/// batch for each position between the first start and the last end.
proof fn chain_of_links(spans: Seq<SealSpan>, position: u64)
    requires
        spans.len() > 0,
        spans_link_in_order(spans),
    ensures
        forall|i: int, j: int| 0 <= i < j < spans.len()
            ==> (#[trigger] spans[i]).last <= (#[trigger] spans[j]).previous_last
                && spans[i].last < spans[j].last,
        spans[0].previous_last < position <= spans[spans.len() - 1].last
            ==> exists|i: int| 0 <= i < spans.len() && #[trigger] span_holds(spans[i], position),
        forall|i: int, j: int| 0 <= i < spans.len() && 0 <= j < spans.len()
            && #[trigger] span_holds(spans[i], position) && #[trigger] span_holds(spans[j], position)
            ==> i == j,
{
    assert forall|i: int, j: int| 0 <= i < j < spans.len()
        implies (#[trigger] spans[i]).last <= (#[trigger] spans[j]).previous_last
            && spans[i].last < spans[j].last by {
        linked_spans_are_ordered(spans, i, j);
    };
    if spans[0].previous_last < position <= spans[spans.len() - 1].last {
        linked_spans_cover_position(spans, position, spans.len() - 1);
    }
    assert forall|i: int, j: int| 0 <= i < spans.len() && 0 <= j < spans.len()
        && #[trigger] span_holds(spans[i], position) && #[trigger] span_holds(spans[j], position)
        implies i == j by {
        if i < j {
            linked_spans_are_ordered(spans, i, j);
        } else if j < i {
            linked_spans_are_ordered(spans, j, i);
        }
    };
}

spec fn record_chain<D, R>(
    step: spec_fn(D, R) -> D,
    states: Seq<D>,
    records: Seq<R>,
    end: int,
) -> bool {
    &&& 0 <= end < states.len()
    &&& end <= records.len()
    &&& forall|i: int| 0 <= i < end ==> (#[trigger] states[i + 1]) == step(states[i], records[i])
}

spec fn record_hash_collision_at<D, R>(
    step: spec_fn(D, R) -> D,
    left: Seq<D>,
    left_records: Seq<R>,
    right: Seq<D>,
    right_records: Seq<R>,
    i: int,
) -> bool {
    left[i] != right[i] && step(left[i], left_records[i]) == step(right[i], right_records[i])
}

/// A batch links its previous digest to its end by folding the same record
/// hash as each other batch. Index both candidate folds by segment position;
/// the signed ends can occur at different batch boundaries in the two folds.
/// Equal final digests bind every earlier digest, or there is a record hash
/// collision with two different preceding digests.
proof fn earlier_chains_agree_or_collide<D, R>(
    step: spec_fn(D, R) -> D,
    left: Seq<D>,
    left_records: Seq<R>,
    right: Seq<D>,
    right_records: Seq<R>,
    end: int,
)
    requires
        record_chain(step, left, left_records, end),
        record_chain(step, right, right_records, end),
        left[end] == right[end],
    ensures
        (forall|i: int| 0 <= i <= end ==> #[trigger] left[i] == #[trigger] right[i])
            || exists|i: int| 0 <= i < end
                && #[trigger] record_hash_collision_at(step, left, left_records, right, right_records, i),
    decreases end,
{
    if end > 0 {
        let previous = end - 1;
        if left[previous] == right[previous] {
            earlier_chains_agree_or_collide(step, left, left_records, right, right_records, previous);
            if exists|i: int| 0 <= i < previous
                && #[trigger] record_hash_collision_at(step, left, left_records, right, right_records, i) {
                let i = choose|i: int| 0 <= i < previous
                    && record_hash_collision_at(step, left, left_records, right, right_records, i);
                assert(0 <= i < end);
            } else {
                assert forall|i: int| 0 <= i <= end implies #[trigger] left[i] == #[trigger] right[i] by {
                    if i < end {
                        assert(i <= previous);
                    }
                };
            }
        } else {
            let a = step(left[previous], left_records[previous]);
            let b = step(right[previous], right_records[previous]);
            assert(left[previous + 1] == left[end] && right[previous + 1] == right[end]);
            assert(a == left[end] && b == right[end]);
            assert(record_hash_collision_at(step, left, left_records, right, right_records, previous));
        }
    }
}

// ---- Equivocation between signed seals ---------------------------------------

#[derive(Clone, Copy)]
struct ModeledSeal {
    span: SealSpan,
    previous: u64,
    chain: u64,
    plain_root: u64,
    commit: u64,
}

spec fn seals_conflict(a: ModeledSeal, b: ModeledSeal) -> bool {
    if a.span.last == b.span.last {
        a.span.previous_last != b.span.previous_last || a.previous != b.previous
            || a.chain != b.chain || a.plain_root != b.plain_root
    } else if b.span.previous_last == a.span.last {
        b.previous != a.chain
    } else if a.span.previous_last == b.span.last {
        a.previous != b.chain
    } else {
        (if a.span.previous_last > b.span.previous_last { a.span.previous_last } else { b.span.previous_last })
            < (if a.span.last < b.span.last { a.span.last } else { b.span.last })
    }
}

/// Digest equality stands for the equality of the corresponding signed
/// digests. Both seals are from one segment and have verified under its key.
fn modeled_seals_equivocate(a: ModeledSeal, b: ModeledSeal) -> (conflict: bool)
    ensures conflict == seals_conflict(a, b),
{
    seals_equivocate(
        a.span, b.span, a.previous == b.previous, a.chain == b.chain && a.plain_root == b.plain_root,
        b.previous == a.chain, a.previous == b.chain,
    )
}

/// At a shared seal end, the keeper's refusal and the two-seal evidence
/// predicate make the same decision. Commit is outside both comparisons.
fn reseal_refusal_is_evidence(held: ModeledSeal, sent: ModeledSeal) -> (admission: ResealAdmission)
    requires
        held.span.last == sent.span.last,
    ensures
        (admission == ResealAdmission::Equivocation) == seals_conflict(held, sent),
        (admission == ResealAdmission::Admit) == !seals_conflict(held, sent),
{
    let admission = reseal_admission(
        held.span.previous_last, sent.span.previous_last,
        held.previous == sent.previous, held.chain == sent.chain && held.plain_root == sent.plain_root,
    );
    let evidence = modeled_seals_equivocate(held, sent);
    assert((admission == ResealAdmission::Equivocation) == evidence);
    admission
}

/// This gate runs after signature verification in Beacon and duplicate
/// Append. On success the caller can continue to its other checks and note
/// the seal. On refusal it returns the original seal and no event, and
/// preserves the record, seal and commit state at entry to the gate.
fn held_reseal_step<State>(held: ModeledSeal, sent: ModeledSeal, before: State)
    -> (out: Result<State, (ModeledSeal, State, usize)>)
    requires
        held.span.last == sent.span.last,
    ensures
        match out {
            Ok(after) => !seals_conflict(held, sent) && after == before,
            Err((evidence, after, events)) =>
                evidence == held && seals_conflict(evidence, sent) && after == before && events == 0,
        },
{
    match reseal_refusal_is_evidence(held, sent) {
        ResealAdmission::Admit => Ok(before),
        ResealAdmission::Equivocation => Err((held, before, 0)),
    }
}

/// RTDB P29: base -> A@1 -> B@2 cannot be re-signed as base -> B@2
/// after the keeper holds the original seal ending at 2.
fn base_to_b_reseal_is_refused(base: u64, a: u64, b: u64)
    requires
        base != a,
{
    let held = ModeledSeal {
        span: SealSpan { previous_last: 1, last: 2 },
        previous: a, chain: b, plain_root: 0, commit: 1,
    };
    let sent = ModeledSeal {
        span: SealSpan { previous_last: 0, last: 2 },
        previous: base, chain: b, plain_root: 0, commit: 2,
    };
    let out = held_reseal_step(held, sent, ());
    assert(out is Err);
    let sent_with_same_start = ModeledSeal { span: held.span, ..sent };
    let out = held_reseal_step(held, sent_with_same_start, ());
    assert(out is Err);
}

/// A v3 seal with the same span and ciphertext digests but another signed
/// plaintext root is evidence at the held end. Commit-only reseals pass.
fn same_span_different_plain_roots_conflict(held: ModeledSeal, other_root: u64, commit: u64)
    requires other_root != held.plain_root,
{
    let changed = ModeledSeal { plain_root: other_root, commit, ..held };
    let resigned = ModeledSeal { commit, ..held };
    let conflict = modeled_seals_equivocate(held, changed);
    let refuses = reseal_refusal_is_evidence(held, changed);
    let admits = reseal_refusal_is_evidence(held, resigned);
    assert(conflict && refuses == ResealAdmission::Equivocation);
    assert(admits == ResealAdmission::Admit);
}

spec fn seal_is_from_batch(
    seal: ModeledSeal,
    spans: Seq<SealSpan>,
    digests: spec_fn(u64) -> u64,
    roots: spec_fn(int) -> u64,
    i: int,
) -> bool {
    &&& 0 <= i < spans.len()
    &&& seal.span == spans[i]
    &&& seal.previous == digests(seal.span.previous_last)
    &&& seal.chain == digests(seal.span.last)
    &&& seal.plain_root == roots(i)
}

/// The spans partition the segment apart from an optional initial empty
/// beacon. All seals of that partition use the same digest at each position.
/// A re-signature can change commit without changing any input to H7.
fn honest_never_equivocates(
    a: ModeledSeal,
    b: ModeledSeal,
    base: u64,
    end: u64,
    Ghost(spans): Ghost<Seq<SealSpan>>,
    Ghost(digests): Ghost<spec_fn(u64) -> u64>,
    Ghost(roots): Ghost<spec_fn(int) -> u64>,
    Ghost(i): Ghost<int>,
    Ghost(j): Ghost<int>,
) -> (conflict: bool)
    requires
        1 <= base,
        spans.len() > 0,
        spans[0].previous_last as int == base as int - 1,
        spans[0].previous_last <= spans[0].last,
        spans[spans.len() - 1].last == end,
        spans_link_in_order(spans),
        seal_is_from_batch(a, spans, digests, roots, i),
        seal_is_from_batch(b, spans, digests, roots, j),
    ensures
        !conflict,
{
    let conflict = modeled_seals_equivocate(a, b);
    proof {
        if i > 0 {
            assert(adjacent_spans(spans[i - 1], spans[i]));
        }
        if j > 0 {
            assert(adjacent_spans(spans[j - 1], spans[j]));
        }
        assert(a.span.previous_last <= a.span.last && b.span.previous_last <= b.span.last);
        if i < j {
            linked_spans_are_ordered(spans, i, j);
            assert(a.span.last <= b.span.previous_last && a.span.last < b.span.last);
            assert(b.span.previous_last == a.span.last ==> b.previous == a.chain);
        } else if j < i {
            linked_spans_are_ordered(spans, j, i);
            assert(b.span.last <= a.span.previous_last && b.span.last < a.span.last);
            assert(a.span.previous_last == b.span.last ==> a.previous == b.chain);
        } else {
            assert(a.span == b.span && a.previous == b.previous
                && a.chain == b.chain && a.plain_root == b.plain_root);
        }
    }
    conflict
}

spec fn proper_seal_span(seal: ModeledSeal) -> bool {
    seal.span.previous_last <= seal.span.last
        && (seal.span.previous_last == seal.span.last ==> seal.previous == seal.chain)
}

spec fn seal_disagreement(a: ModeledSeal, b: ModeledSeal) -> bool {
    ||| (a.span.last == b.span.last
        && (a.span.previous_last != b.span.previous_last || a.previous != b.previous
            || a.chain != b.chain || a.plain_root != b.plain_root))
    ||| (b.span.previous_last == a.span.last && b.previous != a.chain)
    ||| (a.span.previous_last == b.span.last && a.previous != b.chain)
    ||| (a.span != b.span && a.span.previous_last < b.span.last && b.span.previous_last < a.span.last
        && a.span.previous_last < a.span.last && b.span.previous_last < b.span.last)
}

fn disagreement_is_evident(a: ModeledSeal, b: ModeledSeal) -> (conflict: bool)
    requires
        proper_seal_span(a),
        proper_seal_span(b),
    ensures
        seal_disagreement(a, b) ==> conflict,
{
    modeled_seals_equivocate(a, b)
}

spec fn seal_disputes_at(seal: ModeledSeal, at: u64, digest: u64) -> bool {
    seal.span.last >= at && ((seal.span.last == at && seal.chain != digest)
        || (seal.span.previous_last == at && seal.previous != digest))
}

/// Model `Live::evidence`: a root-only mismatch with the records contributes
/// no second signed seal. Evidence here requires a disputed ciphertext
/// digest at the given position as well as a two-seal conflict.
fn held_equivocation_evidence(
    supplied: ModeledSeal,
    held: &[ModeledSeal],
    at: u64,
    digest: u64,
) -> (out: Option<usize>)
    ensures
        match out {
            Some(i) => i < held@.len() && seal_disputes_at(held@[i as int], at, digest)
                && seals_conflict(held@[i as int], supplied),
            None => forall|i: int| 0 <= i < held@.len()
                ==> !(seal_disputes_at(#[trigger] held@[i], at, digest) && seals_conflict(held@[i], supplied)),
        },
{
    let mut i = 0usize;
    while i < held.len()
        invariant
            i <= held@.len(),
            forall|j: int| 0 <= j < i
                ==> !(seal_disputes_at(#[trigger] held@[j], at, digest) && seals_conflict(held@[j], supplied)),
        decreases held@.len() - i,
    {
        let candidate = held[i];
        let disputes = candidate.span.last >= at && ((candidate.span.last == at && candidate.chain != digest)
            || (candidate.span.previous_last == at && candidate.previous != digest));
        assert(disputes == seal_disputes_at(candidate, at, digest));
        if disputes && modeled_seals_equivocate(candidate, supplied) {
            return Some(i);
        }
        i += 1;
    }
    None
}

// ---- EQUIV-RECOVER bound on the quorum-held chain --------------------------

spec fn recovery_link_at(
    seals: Seq<ModeledSeal>,
    index: int,
    anchor: u64,
    anchor_chain: u64,
) -> bool {
    let (through, chain) = if index == 0 {
        (anchor, anchor_chain)
    } else {
        (seals[index - 1].span.last, seals[index - 1].chain)
    };
    seals[index].span.previous_last == through
        && through < seals[index].span.last
        && seals[index].previous == chain
}

spec fn verified_recovery_prefix(
    seals: Seq<ModeledSeal>,
    count: int,
    anchor: u64,
    anchor_chain: u64,
    through: u64,
    chain: u64,
) -> bool {
    &&& 0 <= count <= seals.len()
    &&& if count == 0 {
        through == anchor && chain == anchor_chain
    } else {
        through == seals[count - 1].span.last && chain == seals[count - 1].chain
    }
    &&& forall|i: int| 0 <= i < count ==> #[trigger] recovery_link_at(seals, i, anchor, anchor_chain)
}

proof fn extend_recovery_prefix(
    seals: Seq<ModeledSeal>,
    index: int,
    anchor: u64,
    anchor_chain: u64,
    through: u64,
    chain: u64,
)
    requires
        verified_recovery_prefix(seals, index, anchor, anchor_chain, through, chain),
        index < seals.len(),
        seals[index].span.previous_last == through,
        through < seals[index].span.last,
        seals[index].previous == chain,
    ensures
        verified_recovery_prefix(
            seals, index + 1, anchor, anchor_chain, seals[index].span.last, seals[index].chain,
        ),
{
    assert(recovery_link_at(seals, index, anchor, anchor_chain));
    assert forall|i: int| 0 <= i < index + 1
        implies #[trigger] recovery_link_at(seals, i, anchor, anchor_chain) by {
        if i >= index {
            assert(i == index);
        }
    };
}

spec fn recovery_prefix_holds(seals: Seq<ModeledSeal>, count: int, position: u64) -> bool {
    exists|i: int| 0 <= i < count && #[trigger] span_holds(seals[i].span, position)
}

proof fn recovery_prefix_covers(
    seals: Seq<ModeledSeal>,
    count: int,
    anchor: u64,
    anchor_chain: u64,
    through: u64,
    chain: u64,
    position: u64,
)
    requires
        verified_recovery_prefix(seals, count, anchor, anchor_chain, through, chain),
        anchor < position <= through,
    ensures
        recovery_prefix_holds(seals, count, position),
{
    broadcast use vstd::seq::group_seq_lemmas;
    assert(count > 0);
    let spans = Seq::new(count as nat, |i: int| seals[i].span);
    assert(spans[0].previous_last == anchor) by {
        assert(recovery_link_at(seals, 0, anchor, anchor_chain));
    };
    assert(spans[count - 1].last == through);
    assert forall|i: int| 1 <= i < spans.len()
        implies #[trigger] adjacent_spans(spans[i - 1], spans[i]) by {
        assert(recovery_link_at(seals, i, anchor, anchor_chain));
    };
    chain_of_links(spans, position);
    let i = choose|i: int| 0 <= i < spans.len() && span_holds(spans[i], position);
    assert(span_holds(seals[i].span, position));
}

spec fn member_confirms_held_end(
    seals: Seq<ModeledSeal>,
    count: usize,
    anchor: u64,
    anchor_chain: u64,
    held: ModeledSeal,
) -> bool {
    &&& 0 < count <= seals.len()
    &&& verified_recovery_prefix(seals, count as int, anchor, anchor_chain, held.span.last, held.chain)
    &&& seals[count as int - 1].span.previous_last == held.span.previous_last
    &&& seals[count as int - 1].previous == held.previous
}

/// Flatten the ciphertext-verified pages returned by `read_seal_page` for
/// one keeper. The invariant is preserved at every seal, including links
/// crossing a page boundary. An incomplete read can supply a prefix only.
fn read_held_chain_model(
    anchor: u64,
    anchor_chain: u64,
    held: ModeledSeal,
    seals: &[ModeledSeal],
) -> (out: Option<(u64, usize)>)
    ensures
        match out {
            None => true,
            Some((bound, count)) => {
                &&& bound == held.span.last
                &&& member_confirms_held_end(seals@, count, anchor, anchor_chain, held)
                &&& forall|position: u64| anchor < position <= bound
                    ==> #[trigger] recovery_prefix_holds(seals@, count as int, position)
            },
        },
{
    let mut through = anchor;
    let mut chain = anchor_chain;
    let mut index = 0usize;
    while index < seals.len()
        invariant
            verified_recovery_prefix(seals@, index as int, anchor, anchor_chain, through, chain),
        decreases seals@.len() - index,
    {
        let seal = seals[index];
        if seal.span.last == held.span.last {
            let bound = recovery_bound(through, held.span, held.previous == chain);
            if let Some(bound) = bound {
                let admission = reseal_refusal_is_evidence(held, seal);
                if let ResealAdmission::Admit = admission {
                    let count = index + 1;
                    proof {
                        assert(bound == held.span.last);
                        assert(!seals_conflict(held, seal));
                        assert(seal.span.previous_last == held.span.previous_last);
                        assert(seal.previous == held.previous && seal.chain == held.chain);
                        extend_recovery_prefix(seals@, index as int, anchor, anchor_chain, through, chain);
                        assert forall|position: u64| anchor < position <= bound
                            implies #[trigger] recovery_prefix_holds(seals@, count as int, position) by {
                            recovery_prefix_covers(
                                seals@, count as int, anchor, anchor_chain, bound, held.chain, position,
                            );
                        };
                    }
                    return Some((bound, count));
                }
            }
            return None;
        }
        if seal.span.last > held.span.previous_last || !seal_link(
            through, seal.span.last, seal.span.previous_last, seal.previous == chain,
        ) {
            return None;
        }
        proof {
            extend_recovery_prefix(seals@, index as int, anchor, anchor_chain, through, chain);
        }
        through = seal.span.last;
        chain = seal.chain;
        index += 1;
    }
    None
}

struct MemberRecoveryPages<'a> {
    keeper: u128,
    seals: &'a [ModeledSeal],
}

/// One reply stream per distinct genesis member, in completion order.
/// A competing history at the same end cannot count unless it independently
/// establishes the entire chain and ends with the supplied batch.
fn recovery_quorum_confirms_held(
    anchor: u64,
    anchor_chain: u64,
    held: ModeledSeal,
    members: &[MemberRecoveryPages<'_>],
) -> (out: Option<(u64, usize, usize, usize, usize)>)
    requires
        members@.len() == 3,
        forall|i: int, j: int| 0 <= i < j < members@.len()
            ==> (#[trigger] members@[i]).keeper != (#[trigger] members@[j]).keeper,
    ensures
        match out {
            None => true,
            Some((bound, first, first_count, second, second_count)) => {
                &&& bound == held.span.last
                &&& first < second < members@.len()
                &&& members@[first as int].keeper != members@[second as int].keeper
                &&& member_confirms_held_end(members@[first as int].seals@, first_count, anchor, anchor_chain, held)
                &&& member_confirms_held_end(members@[second as int].seals@, second_count, anchor, anchor_chain, held)
            },
        },
{
    let mut first: Option<(usize, usize)> = None;
    let mut i = 0usize;
    while i < members.len()
        invariant
            i <= members@.len(),
            forall|a: int, b: int| 0 <= a < b < members@.len()
                ==> (#[trigger] members@[a]).keeper != (#[trigger] members@[b]).keeper,
            match first {
                None => true,
                Some((j, count)) => j < i
                    && member_confirms_held_end(members@[j as int].seals@, count, anchor, anchor_chain, held),
            },
        decreases members@.len() - i,
    {
        let seals = members[i].seals;
        if let Some((bound, count)) = read_held_chain_model(anchor, anchor_chain, held, seals) {
            if let Some((j, first_count)) = first {
                return Some((bound, j, first_count, i, count));
            }
            first = Some((i, count));
        }
        i += 1;
    }
    None
}

} // verus!
