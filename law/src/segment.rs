//! The keeper's and the writer's rules as pure functions over scalars
//! (`IDEAL.md` §0, SPEC §2.2, §5). The keeper's step
//! (`logkeeper_keeper::Segments`) and the writer (`logkeeper::Log`)
//! decide through them, so each law names one function a Verus spec states
//! pre- and postconditions over (`verification/verus/log_rules`). The
//! contract's rules (checkpoint acceptance, drop, roll, masking binding)
//! are the same kind of functions in [`crate::acceptance`].
//!
//! Positions are the `u64` inside `Lsn`. What these functions cannot see
//! (record bytes, chain digests, Ed25519 seals) reaches them as the boolean
//! the caller computed: `chain_extends`, `seal_valid`.
//!
//! | Law | Function |
//! | --- | --- |
//! | K1 append | [`admits_append`], [`held_prefix`] |
//! | K1, K2 writer scope | [`in_scope`], [`writer_authorized`] |
//! | K2 fence | [`fenced_after`], [`may_store`], [`fence_wait`] |
//! | K3 write-once | [`held_prefix`] (new records start at `accepted + 1`) |
//! | K4 masking | [`masking_step`] |
//! | K5 repair | [`seal_covers`], [`repair_keeps`] |
//! | K6 trim, expiry | [`trim_through`], [`trim_base`], [`expires`] |
//! | K7 commit | [`commit_after`] |
//! | Q query | [`summary_of`], [`summary_join`], [`answer`] |
//! | W writer | [`installs`], [`writer_may_append`], [`break_on`], [`needs_reseal`] |
//! | W append outcome | [`append_outcome`], [`append_equivocation`] |
//! | W3 `K_S` at genesis | [`genesis_step`], [`after_cas`], [`orphan_deletable`], [`listed_orphan_deletable`] |
//! | T witness time | [`witness_time`] |
//! | H HEADS-v1 seal chain | [`previous_admission`], [`previous_held`], [`seal_span_valid`], [`seal_holds`], [`seal_link`], [`seals_equivocate`] |

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

// ---- K1, K3: append ------------------------------------------------------

/// K1: an append's new records, starting at `first`, are admitted iff the
/// caller holds the writer key, the segment is not fenced, `first` is
/// `accepted + 1`, the records chain onto the keeper's last record, and the
/// batch seal verifies.
#[cfg_attr(verus_keep_ghost, verus_spec(admitted => ensures
    admitted == (writer && !fenced && first as int == accepted as int + 1
        && chain_extends && seal_valid)
))]
pub fn admits_append(
    writer: bool,
    fenced: bool,
    accepted: u64,
    first: u64,
    chain_extends: bool,
    seal_valid: bool,
) -> bool {
    writer && !fenced && accepted < u64::MAX && first == accepted + 1 && chain_extends && seal_valid
}

/// K1, K3: how many of `len` records offered at `at` fall on positions
/// this keeper already holds (`≤ accepted`); `None` is a gap. The rest
/// start exactly at `accepted + 1`, so a store never lands on a held
/// position: held positions are only compared, never written.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some(held) => at as int <= accepted as int + 1
            && held <= len
            && held as int == if accepted as int + 1 - at as int <= len as int {
                accepted as int + 1 - at as int
            } else {
                len as int
            }
            && (held < len ==> at as int + held as int == accepted as int + 1),
        None => at as int > accepted as int + 1,
    }
))]
pub fn held_prefix(accepted: u64, at: u64, len: u64) -> Option<u64> {
    if at > accepted {
        if at - accepted > 1 {
            return None;
        }
        return Some(0);
    }
    let below = accepted - at;
    if below >= len {
        Some(len)
    } else {
        Some(below + 1)
    }
}

// ---- K1, K2: writer scope ----------------------------------------------

/// R88: the scope a keeper verb needs. A storage domain spans pools: the
/// pools of a domain share one data bucket, key home and KMS key.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum VerbClass {
    /// Writes to the segment: `Genesis`, `Append`, `SealBatch`, prefix
    /// `Trim`. Only the genesis's own pool.
    Own,
    /// Reads, fences, repair and `Drop`: any pool of the genesis's storage
    /// domain, so a node of another pool of the domain can read, fence and
    /// take over a database (R88).
    Domain,
}

/// IDEAL L7 (amended by R88): a caller is in a segment's scope iff its
/// certificate's cell and storage domain are the genesis's, its pool is not
/// reserved (`keepers`, `control`), and, for an [`VerbClass::Own`] verb, its
/// pool is the genesis's. Another cell or domain is never in scope.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (same_cell && same_domain && !reserved
        && (class == VerbClass::Domain || same_pool)),
    out ==> same_cell && same_domain && !reserved,
))]
pub fn in_scope(class: VerbClass, same_cell: bool, same_domain: bool, same_pool: bool, reserved: bool) -> bool {
    let pool_ok = match class {
        VerbClass::Own => same_pool,
        VerbClass::Domain => true,
    };
    same_cell && !reserved && same_domain && pool_ok
}

/// IDEAL L7: the writer key authorizes (append, fence at any time, trim)
/// only under a certificate that is itself in its own-pool scope
/// (`in_scope(VerbClass::Own, ..)`); the right key under a certificate of
/// another cell, domain or pool is refused `NotInScope`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (key_matches && scoped),
    out ==> scoped,
))]
pub fn writer_authorized(key_matches: bool, scoped: bool) -> bool {
    key_matches && scoped
}

// ---- K2: fence -----------------------------------------------------------

/// K2: `fenced` after a step that `fence`s or not. Monotone: once set it
/// stays set.
#[cfg_attr(verus_keep_ghost, verus_spec(after => ensures
    after == (fenced || fence),
    fenced ==> after,
))]
pub fn fenced_after(fenced: bool, fence: bool) -> bool {
    fenced || fence
}

/// K2: whether a step may store records: an append only while unfenced, a
/// repair only once fenced. Once fenced, only repair moves `accepted`.
#[cfg_attr(verus_keep_ghost, verus_spec(may => ensures
    may == (repair == fenced),
    fenced ==> (may == repair),
))]
pub fn may_store(repair: bool, fenced: bool) -> bool {
    repair == fenced
}

/// SPEC r4 §2.6: how much longer a fencer must wait here, in ms; zero
/// admits. The writer and a fence of a fenced segment never wait; anyone
/// else waits until the writer has been silent for `quiet_ms`.
#[cfg_attr(verus_keep_ghost, verus_spec(wait => ensures
    (wait == 0) == (writer || fenced || silent_ms >= quiet_ms),
    wait != 0 ==> wait == quiet_ms - silent_ms,
))]
pub fn fence_wait(writer: bool, fenced: bool, silent_ms: u64, quiet_ms: u64) -> u64 {
    if writer || fenced || silent_ms >= quiet_ms {
        0
    } else {
        quiet_ms - silent_ms
    }
}

// ---- K4: masking ---------------------------------------------------------

/// K4: `last_masking` after laying one record at `accepted + 1`: that
/// position if the record masks, else unchanged. Monotone; trim never
/// calls it, so trimming never lowers it, and a tombstone keeps it.
#[cfg_attr(verus_keep_ghost, verus_spec(after =>
    requires
        last <= accepted,
        accepted < u64::MAX,
    ensures
        masking ==> after == accepted + 1,
        !masking ==> after == last,
        after >= last,
        after <= accepted + 1,
))]
pub fn masking_step(last: u64, accepted: u64, masking: bool) -> u64 {
    if masking { accepted + 1 } else { last }
}

// ---- K5: repair ----------------------------------------------------------

/// K5: whether the writer seal ending at `last` covers repair records laid
/// from `from` (`len` of them): it ends within them, its chain digest is
/// the one this keeper's own chain reaches there, and it verifies.
#[cfg_attr(verus_keep_ghost, verus_spec(covers => ensures
    covers == (from <= last && (last - from) < len && chain_matches && seal_valid),
    covers ==> from as int <= last as int && (last as int) < from as int + len as int,
))]
pub fn seal_covers(from: u64, len: u64, last: u64, chain_matches: bool, seal_valid: bool) -> bool {
    from <= last && last - from < len && chain_matches && seal_valid
}

/// K5: how many of `len` repair records laid from `from` are kept: those
/// through `top`, the highest covering seal. Only on a fenced segment, as
/// the continuation of this keeper's prefix (`from = accepted + 1`), and
/// never past a seal.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some(kept) => fenced
            && from as int == accepted as int + 1
            && top == Some((from + kept - 1) as u64)
            && 1 <= kept && kept <= len,
        None => !fenced || from as int != accepted as int + 1 || match top {
            Some(t) => t < from || t - from >= len,
            None => true,
        },
    }
))]
pub fn repair_keeps(
    fenced: bool,
    accepted: u64,
    from: u64,
    len: u64,
    top: Option<u64>,
) -> Option<u64> {
    if !fenced || accepted == u64::MAX || from != accepted + 1 {
        return None;
    }
    match top {
        Some(top) if top >= from && top - from < len => Some(top - from + 1),
        _ => None,
    }
}

// ---- H: HEADS-v1 seal hash chain -----------------------------------------

/// HEADS-v1 H2: what a keeper does with a seal's `previous` (the chain
/// digest it names at the batch's `at - 1`).
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum PreviousAdmission {
    /// The keeper holds its chain at `at - 1` and `previous` equals it.
    Admit,
    /// The keeper holds its chain at `at - 1` and `previous` differs: a
    /// definite refusal (`SegRefusal::Equivocated`), equivocation evidence.
    Equivocation,
    /// The keeper does not hold its chain at `at - 1` (not yet, or trimmed):
    /// never a definite refusal.
    NotYet,
}

/// HEADS-v1 H2: the keeper's admission of a seal's `previous`. `held` is
/// whether the keeper holds its chain at the batch's `at - 1`; `matches`
/// whether `previous` equals it (meaningless unless `held`).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    (out == PreviousAdmission::Admit) == (held && matches),
    (out == PreviousAdmission::Equivocation) == (held && !matches),
    (out == PreviousAdmission::NotYet) == !held,
))]
pub fn previous_admission(held: bool, matches: bool) -> PreviousAdmission {
    if !held {
        PreviousAdmission::NotYet
    } else if matches {
        PreviousAdmission::Admit
    } else {
        PreviousAdmission::Equivocation
    }
}

/// HEADS-v1 H2: whether a keeper with records `[base, accepted]` (its chain
/// held at `base - 1` too) holds its chain at `at - 1`. With
/// [`held_prefix`]: an append that passed the position check
/// (`held_prefix(accepted, at, len).is_some()`) and starts at or above
/// `base` always finds `at - 1` held, so a contiguous append never lacks
/// `at - 1` (the "not yet" case is `Gap`, decided before).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (base as int <= at as int && at as int <= accepted as int + 1 && 1 <= at),
    // `held_prefix(accepted, at, len)` is `Some` iff `at <= accepted + 1`
    // (its own `ensures`): every append it admits at or above base holds `at - 1`.
    (at as int <= accepted as int + 1 && base <= at && 1 <= at) ==> out,
))]
pub fn previous_held(base: u64, accepted: u64, at: u64, len: u64) -> bool {
    let _ = len;
    at >= 1 && base <= at && (at <= accepted || at - accepted == 1)
}

/// HEADS-v1 H1: the span `(previous_last, last]` of one writer seal.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct SealSpan {
    pub previous_last: u64,
    pub last: u64,
}

/// HEADS-v1 H1: a seal of a segment based at `base` is well formed iff its
/// batch starts at or above `base` (`previous_last >= base - 1`) and is not
/// empty, except the empty beacon of a segment with no batch
/// (`previous_last == last == base - 1`).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (previous_last as int >= base as int - 1
        && (previous_last < last
            || (previous_last == last && last as int == base as int - 1)))
))]
pub fn seal_span_valid(base: u64, previous_last: u64, last: u64) -> bool {
    let starts = previous_last >= base || base - previous_last == 1;
    starts && (previous_last < last || (previous_last == last && last < base && base - last == 1))
}

/// HEADS-v1 H8, H9: whether the seal spanning `(previous_last, last]` holds
/// position `at`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (previous_last < at && at <= last)
))]
pub fn seal_holds(previous_last: u64, last: u64, at: u64) -> bool {
    previous_last < at && at <= last
}

/// HEADS-v1 H4: whether a seal spanning `(previous_last, last]` links onto
/// the seal before it in a segment's ascending list, ending at `prev_last`:
/// it starts where that one ends, ends later, and `linked` (its `previous`
/// equals the earlier seal's `chain`).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (previous_last == prev_last && prev_last < last && linked)
))]
pub fn seal_link(prev_last: u64, last: u64, previous_last: u64, linked: bool) -> bool {
    previous_last == prev_last && prev_last < last && linked
}

/// EQUIV-RECOVER: extend a verified seal chain through the verified `held`
/// seal. `verified_through` is the chain tip reached from a checkpoint or
/// genesis anchor. `linked` says `held.previous` equals the tip's digest.
/// The caller checks signatures and each preceding link.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    held.previous_last == verified_through && verified_through < held.last && linked
        ==> out == Some(held.last),
    !(held.previous_last == verified_through && verified_through < held.last && linked)
        ==> out == None,
))]
pub fn recovery_bound(verified_through: u64, held: SealSpan, linked: bool) -> Option<u64> {
    if seal_link(verified_through, held.last, held.previous_last, linked) {
        Some(held.last)
    } else {
        None
    }
}

/// HEADS-v1 H7: two seals of one segment, both verifying under its writer
/// key, with spans `a` and `b`, equivocate iff (1) they end at one position
/// and differ in `previous_last`, `previous`, `chain` or `plain_root`; or (2) one starts
/// where the other ends and its `previous` is not the other's `chain`
/// (`b_follows_a`: `b.previous == a.chain`; `a_follows_b` likewise); or (3)
/// their spans overlap without being equal. Honest batches partition a
/// segment and a re-signature keeps span, `previous`, `chain` and `plain_root`.
/// For v3, `same_chain` compares both `chain` and `plain_root` at the same end.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if a.last == b.last {
        !(a.previous_last == b.previous_last && same_previous && same_chain)
    } else if b.previous_last == a.last {
        !b_follows_a
    } else if a.previous_last == b.last {
        !a_follows_b
    } else {
        (if a.previous_last > b.previous_last { a.previous_last } else { b.previous_last })
            < (if a.last < b.last { a.last } else { b.last })
    },
    (a.last == b.last && a.previous_last == b.previous_last && same_previous && same_chain) ==> !out,
))]
pub fn seals_equivocate(
    a: SealSpan,
    b: SealSpan,
    same_previous: bool,
    same_chain: bool,
    b_follows_a: bool,
    a_follows_b: bool,
) -> bool {
    if a.last == b.last {
        !(a.previous_last == b.previous_last && same_previous && same_chain)
    } else if b.previous_last == a.last {
        !b_follows_a
    } else if a.previous_last == b.last {
        !a_follows_b
    } else {
        let start = if a.previous_last > b.previous_last {
            a.previous_last
        } else {
            b.previous_last
        };
        let end = if a.last < b.last { a.last } else { b.last };
        start < end
    }
}

/// HEADS-v1 H1, H7: what a keeper does with a seal sent at the `last` of a
/// seal it already holds (a beacon, or a re-signed `committed_seal`).
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum ResealAdmission {
    /// A re-signature of the held seal: same `previous_last`, `previous` and
    /// `chain` and `plain_root` (only `commit` may differ).
    Admit,
    /// Another `previous_last`, `previous`, `chain` or `plain_root` at the same end: a
    /// definite refusal (`SegRefusal::Equivocated { held }`, `held` the held
    /// seal, which equivocates with it by `seals_equivocate`'s same-end case).
    Equivocation,
}

/// HEADS-v1 H1: a re-signature of a batch end keeps that end's
/// `previous_last`, `previous`, `chain` and `plain_root`. `held_previous_last` and
/// `sent_previous_last` are the two seals' `previous_last` at one `last`;
/// `same_previous` compares `previous`. `same_chain` compares both `chain`
/// and `plain_root`. Exactly `seals_equivocate`'s same-end case, negated.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    (out == ResealAdmission::Admit)
        == (sent_previous_last == held_previous_last && same_previous && same_chain),
    (out == ResealAdmission::Equivocation)
        == (sent_previous_last != held_previous_last || !same_previous || !same_chain),
))]
pub fn reseal_admission(
    held_previous_last: u64,
    sent_previous_last: u64,
    same_previous: bool,
    same_chain: bool,
) -> ResealAdmission {
    if held_previous_last == sent_previous_last && same_previous && same_chain {
        ResealAdmission::Admit
    } else {
        ResealAdmission::Equivocation
    }
}

// ---- K6: trim and expiry -------------------------------------------------

/// Outcome of K6(a) [`trim_base`]: checked arithmetic, no saturation at `u64::MAX`.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum TrimOutcome {
    /// Advance the lowest retained position `base` to `to` (`min(through, accepted) + 1`).
    Advance(u64),
    /// Already at or past the covered prefix; `base` is unchanged.
    Unchanged,
    /// `through == u64::MAX` (`through + 1` would overflow `u64`): invalid position.
    Overflow,
}

/// K6(a): the lowest retained position `base` a `trim(through)` moves to:
/// refuses [`TrimOutcome::Overflow`] when `through + 1` would overflow `u64`
/// (no saturation), otherwise reclaims positions `<= through` (capped at
/// `accepted`), advancing `base` strictly upward to `min(through, accepted) + 1`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        TrimOutcome::Overflow => through == u64::MAX,
        TrimOutcome::Advance(to) => through < u64::MAX
            && base < to
            && to <= through + 1
            && to <= accepted + 1
            && (to == through + 1 || to == accepted + 1),
        TrimOutcome::Unchanged => through < u64::MAX
            && (if through < accepted { through } else { accepted }) + 1 <= base,
    }
))]
pub fn trim_base(base: u64, accepted: u64, through: u64) -> TrimOutcome {
    let covered = if through < accepted {
        through
    } else {
        accepted
    };
    if through == u64::MAX || covered == u64::MAX {
        TrimOutcome::Overflow
    } else {
        let to = covered + 1;
        if to <= base {
            TrimOutcome::Unchanged
        } else {
            TrimOutcome::Advance(to)
        }
    }
}

/// K6(a), the writer's gate (`Log::trim`): the `through` a writer sends
/// keepers to trim is the covering checkpoint's own `through`, and only
/// once that checkpoint is of the segment's database (`db_matches`) and
/// verified (`Checkpoint::verify`), and never through `u64::MAX`, which
/// the keeper's [`trim_base`] would refuse as an overflow.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some(through) => db_matches && verified && through == coverage_through
            && through < u64::MAX,
        None => !(db_matches && verified) || coverage_through == u64::MAX,
    }
))]
pub fn trim_through(db_matches: bool, verified: bool, coverage_through: u64) -> Option<u64> {
    if db_matches && verified && coverage_through < u64::MAX {
        Some(coverage_through)
    } else {
        None
    }
}

/// K6(b): keeper expiry drops a segment only if it is still the one created
/// then, has never been appended to (`accepted` is still `predecessor_end`,
/// and `accepted` never decreases), and is at least `expiry_ms` old.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (same_creation && accepted == predecessor_end
        && now_ms >= created_ms && now_ms - created_ms >= expiry_ms),
    out ==> accepted == predecessor_end,
))]
pub fn expires(
    now_ms: u64,
    created_ms: u64,
    expiry_ms: u64,
    same_creation: bool,
    accepted: u64,
    predecessor_end: u64,
) -> bool {
    same_creation
        && accepted == predecessor_end
        && now_ms >= created_ms
        && now_ms - created_ms >= expiry_ms
}

// ---- K7: commit ----------------------------------------------------------

/// K7: within a keeper process, `commit_seen` never decreases (a
/// tombstone keeps it); after a restart it restarts at ≥ the max commit
/// over replayed seals, since replay notes every stored seal through this
/// rule. Beacon commits are not persisted, so a restart may lower it.
#[cfg_attr(verus_keep_ghost, verus_spec(after => ensures
    after >= seen,
    after >= offered,
    after == seen || after == offered,
))]
pub fn commit_after(seen: u64, offered: u64) -> u64 {
    if offered > seen { offered } else { seen }
}

// ---- Q: query ------------------------------------------------------------

/// One keeper's query answer (SPEC r4 §2.5).
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct Answer {
    pub fenced: bool,
    pub accepted: u64,
    pub commit_seen: u64,
    pub last_masking: u64,
}

/// A quorum's answers folded so far.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct Summary {
    /// Any responder fenced.
    pub fenced: bool,
    /// Min `accepted`.
    pub held: u64,
    /// Max `accepted`.
    pub target: u64,
    /// Max `commit_seen`.
    pub seen: u64,
    /// Max `last_masking`.
    pub masking: u64,
}

/// The combined answer of a quorum.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct Combined {
    pub fenced: bool,
    pub target: u64,
    pub commit: u64,
    pub last_masking: u64,
}

/// Q: the summary of one answer.
#[cfg_attr(verus_keep_ghost, verus_spec(s => ensures
    s.fenced == a.fenced && s.held == a.accepted && s.target == a.accepted
        && s.seen == a.commit_seen && s.masking == a.last_masking
))]
pub fn summary_of(a: Answer) -> Summary {
    Summary {
        fenced: a.fenced,
        held: a.accepted,
        target: a.accepted,
        seen: a.commit_seen,
        masking: a.last_masking,
    }
}

/// Q: folds one more answer in: `fenced` is any, `held` the min accepted,
/// `target` the max accepted, `seen` and `masking` the max.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.fenced == (s.fenced || a.fenced),
    out.held == if a.accepted < s.held { a.accepted } else { s.held },
    out.target == if a.accepted > s.target { a.accepted } else { s.target },
    out.seen == if a.commit_seen > s.seen { a.commit_seen } else { s.seen },
    out.masking == if a.last_masking > s.masking { a.last_masking } else { s.masking },
))]
pub fn summary_join(s: Summary, a: Answer) -> Summary {
    Summary {
        fenced: s.fenced || a.fenced,
        held: if a.accepted < s.held {
            a.accepted
        } else {
            s.held
        },
        target: if a.accepted > s.target {
            a.accepted
        } else {
            s.target
        },
        seen: if a.commit_seen > s.seen {
            a.commit_seen
        } else {
            s.seen
        },
        masking: if a.last_masking > s.masking {
            a.last_masking
        } else {
            s.masking
        },
    }
}

/// Q: the answer of a quorum's summary (SPEC r4 §2.5): `commit` is the
/// higher of min `accepted` and max `commit_seen`, and `last_masking` the
/// max among records at or below `target`. Both are capped at `target`,
/// so the answer is a position in the history it is at.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.fenced == s.fenced,
    out.target == s.target,
    out.commit == {
        let c = if s.held > s.seen { s.held } else { s.seen };
        if c < s.target { c } else { s.target }
    },
    out.last_masking == if s.masking < s.target { s.masking } else { s.target },
    out.commit <= out.target && out.last_masking <= out.target,
))]
pub fn answer(s: Summary) -> Combined {
    let commit = if s.held > s.seen { s.held } else { s.seen };
    Combined {
        fenced: s.fenced,
        target: s.target,
        commit: if commit < s.target { commit } else { s.target },
        last_masking: if s.masking < s.target {
            s.masking
        } else {
            s.target
        },
    }
}

// ---- W: writer -----------------------------------------------------------

/// What one member answered a writer's append.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum MemberAnswer {
    /// `Accepted` through the batch's last position.
    Accepted,
    Fenced,
    NotFound,
    Expired,
    /// Anything else: a refusal, a short ack, a lost call.
    Other,
}

/// Why a writer stops appending to its segment.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum Break {
    /// A member fenced the segment.
    Fenced,
    /// A member no longer holds it (`NotFound`, or its tombstone `Expired`).
    Expired,
    /// A member failed or answered out of turn.
    Degraded,
}

/// W: the writer installs a segment (and so may append to it) only after
/// it observed its own CAS naming it succeed.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (prepared && cas_won),
    out ==> cas_won,
))]
pub fn installs(prepared: bool, cas_won: bool) -> bool {
    prepared && cas_won
}

/// W: the writer may append only to a segment it installed, and only while
/// no member broke it.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (installed && !broken && !degraded),
))]
pub fn writer_may_append(installed: bool, broken: bool, degraded: bool) -> bool {
    installed && !broken && !degraded
}

/// W: what an answer does to the writer. `Fenced`, `NotFound` and
/// `Expired` break it so that it self-seals.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    (answer == MemberAnswer::Accepted) == out.is_none(),
    answer == MemberAnswer::Fenced ==> out == Some(Break::Fenced),
    (answer == MemberAnswer::NotFound || answer == MemberAnswer::Expired)
        ==> out == Some(Break::Expired),
    answer == MemberAnswer::Other ==> out == Some(Break::Degraded),
))]
pub fn break_on(answer: MemberAnswer) -> Option<Break> {
    match answer {
        MemberAnswer::Accepted => None,
        MemberAnswer::Fenced => Some(Break::Fenced),
        MemberAnswer::NotFound | MemberAnswer::Expired => Some(Break::Expired),
        MemberAnswer::Other => Some(Break::Degraded),
    }
}

/// What a failed append tells its caller (API-v1 §5.2, with the design
/// partner's condition: `Unreachable` is definite only when nothing was sent).
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum AppendOutcome {
    /// Every member refused the sent batch, so none holds it: `Fenced` if
    /// any answered `Fenced`, else `Expired`.
    Definite(Break),
    /// Nothing was sent: the caller substitutes its own pre-send refusal
    /// (`Gap`, `TooLarge`, a roll due, a broken or degraded writer,
    /// `Unreachable`).
    DefiniteUnreachable,
    /// The batch was sent and may be held: it landed iff a reseal recovers
    /// `E >= last`.
    Unknown,
}

/// W: the outcome of an append that no quorum acknowledged. `sent`: a
/// request went to the members. `any_held`: some member accepted (even
/// short) or never answered. `any_fenced` / `any_expired`: the refusals seen.
/// Definite only if nothing was sent, or if no member can hold the batch and
/// some member answered `Fenced` (else `Expired`); every other sent batch is
/// unknown.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    !sent ==> out == AppendOutcome::DefiniteUnreachable,
    sent && any_held ==> out == AppendOutcome::Unknown,
    sent && !any_held && any_fenced ==> out == AppendOutcome::Definite(Break::Fenced),
    sent && !any_held && !any_fenced && any_expired ==> out == AppendOutcome::Definite(Break::Expired),
    sent && !any_held && !any_fenced && !any_expired ==> out == AppendOutcome::Unknown,
))]
pub fn append_outcome(sent: bool, any_held: bool, any_fenced: bool, any_expired: bool) -> AppendOutcome {
    if !sent {
        AppendOutcome::DefiniteUnreachable
    } else if any_held {
        AppendOutcome::Unknown
    } else if any_fenced {
        AppendOutcome::Definite(Break::Fenced)
    } else if any_expired {
        AppendOutcome::Definite(Break::Expired)
    } else {
        AppendOutcome::Unknown
    }
}

/// What a failed append's caller learns when a member answered
/// `Equivocated` (HEADS-v1, "Equivocation reaches the writer"). The
/// companion of [`append_outcome`], which it leaves unchanged.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum EquivocationReport {
    /// Nothing was sent, or no member answered `Equivocated`:
    /// [`append_outcome`] alone decides.
    NotSeen,
    /// Every member refused the sent batch, so none holds it from this
    /// request, and some answered `Equivocated`: the definite
    /// `Refusal::Equivocated`.
    Definite,
    /// Some member answered `Equivocated` while another accepted or never
    /// answered, so it may hold the batch: `UnknownCause::Equivocated`. The
    /// caller still learns of the equivocation without a claim that
    /// nothing was appended.
    Unknown,
}

/// W: whether an append that no quorum acknowledged reports equivocation,
/// and how. `sent` and `any_held` are [`append_outcome`]'s (an `Equivocated`
/// member stored nothing, so it is not `any_held`); `any_equivocated`: some
/// member answered `Equivocated`. Definite only if no member can hold the
/// batch; whenever a member answered `Equivocated` after a send, it is
/// reported.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    !(sent && any_equivocated) ==> out == EquivocationReport::NotSeen,
    sent && any_equivocated && !any_held ==> out == EquivocationReport::Definite,
    sent && any_equivocated && any_held ==> out == EquivocationReport::Unknown,
    out == EquivocationReport::Definite ==> sent && !any_held,
))]
pub fn append_equivocation(sent: bool, any_held: bool, any_equivocated: bool) -> EquivocationReport {
    if !sent || !any_equivocated {
        EquivocationReport::NotSeen
    } else if any_held {
        EquivocationReport::Unknown
    } else {
        EquivocationReport::Definite
    }
}

/// W: the writer self-seals once broken or degraded.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (broken || degraded),
))]
pub fn needs_reseal(broken: bool, degraded: bool) -> bool {
    broken || degraded
}

// ---- W3: the segment key at genesis ----------------------------------------

/// What one genesis attempt decided (SPEC §1, Genesis).
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum GenesisStep {
    /// Enough keepers created the segment and `K_S` is in the key home: the
    /// segment may be named in the head CAS.
    Ready,
    /// Enough keepers created it but `K_S` was not created: fence it, fail.
    KeyFailed,
    /// Too few keepers: try other members.
    Retry,
}

/// W3: a genesis attempt is `Ready` (and only then may its segment reach the
/// head CAS) iff enough keepers created it (all members, or a quorum on
/// the last attempt) and `K_S` was created: `K_S` exists before the CAS.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    ({
        let enough = created == members || (last_attempt && created >= quorum);
        &&& (out == GenesisStep::Ready) == (enough && key_created)
        &&& (out == GenesisStep::KeyFailed) == (enough && !key_created)
        &&& (out == GenesisStep::Retry) == !enough
    }),
))]
pub fn genesis_step(
    key_created: bool,
    created: usize,
    members: usize,
    last_attempt: bool,
    quorum: usize,
) -> GenesisStep {
    if created == members || (last_attempt && created >= quorum) {
        if key_created {
            GenesisStep::Ready
        } else {
            GenesisStep::KeyFailed
        }
    } else {
        GenesisStep::Retry
    }
}

/// How the head CAS naming a new segment ended.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum CasOutcome {
    Won,
    Lost,
    /// The register call failed: the CAS may or may not have landed.
    Ambiguous,
}

/// What the writer does with the prepared segment and its `K_S` after the
/// head CAS.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct AfterCas {
    /// Install the segment (and write to it).
    pub install: bool,
    /// Keep its `K_S` as an orphan candidate for a later winning CAS.
    pub record_orphan: bool,
    /// Fence its keepers (only when the CAS certainly lost).
    pub fence_unused: bool,
    /// Delete orphaned keys of earlier attempts (only after a win).
    pub delete_orphans: bool,
}

/// W3: after a won CAS the segment is installed and orphaned keys of
/// earlier attempts may be deleted; after a lost or ambiguous CAS its
/// `K_S` is kept (recorded as an orphan), never deleted, and only a
/// certainly-lost CAS fences its keepers.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.install == (outcome == CasOutcome::Won),
    out.delete_orphans == (outcome == CasOutcome::Won),
    out.record_orphan == (outcome != CasOutcome::Won),
    out.fence_unused == (outcome == CasOutcome::Lost),
))]
pub fn after_cas(outcome: CasOutcome) -> AfterCas {
    match outcome {
        CasOutcome::Won => AfterCas {
            install: true,
            record_orphan: false,
            fence_unused: false,
            delete_orphans: true,
        },
        CasOutcome::Lost => AfterCas {
            install: false,
            record_orphan: true,
            fence_unused: true,
            delete_orphans: false,
        },
        CasOutcome::Ambiguous => AfterCas {
            install: false,
            record_orphan: true,
            fence_unused: false,
            delete_orphans: false,
        },
    }
}

/// W3: after a winning CAS installed a segment at `installed_base`, an
/// orphaned `K_S` may be deleted only if its segment is not in the
/// installed segment's head chain and its base is at or below
/// `installed_base`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (!in_head_chain && orphan_base <= installed_base),
))]
pub fn orphan_deletable(in_head_chain: bool, orphan_base: u64, installed_base: u64) -> bool {
    !in_head_chain && orphan_base <= installed_base
}

/// W3, KS-ORPHAN-v1 (SCALE-v1 S4): after a winning CAS installed head
/// version `head`, a `K_S` found by listing its database's key prefix may be
/// deleted only if
/// - no head, root or checkpoint reached from the installed head names its
///   segment (`named`);
/// - `expected < head`: that CAS is decided, and it did not install the
///   segment (else the segment would be named), so it never will; a key that
///   expected `head` or later belongs to a successor still to come;
/// - where the chain walk stopped before the database's first segment
///   (`has_floor`), `floor <= expected`, with `floor` the expected version of
///   a segment the walk reached: every unwalked chain segment was installed
///   earlier and expected less, so a key at or above the floor that is not
///   named is no chain segment.
///
/// A listing alone never licenses a delete: every conjunct is required.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (!named && expected < head && (!has_floor || floor <= expected)),
))]
pub fn listed_orphan_deletable(
    named: bool,
    expected: u64,
    head: u64,
    has_floor: bool,
    floor: u64,
) -> bool {
    !named && expected < head && (!has_floor || floor <= expected)
}

// ---- T: witness time ----------------------------------------------------

/// T: a keeper's clock moved further past its last signed witness time
/// than the step bound allows; it signs nothing.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct ClockJump;

/// T: the time a keeper signs in a witness, given the last time it signed
/// (`last`), its wall clock (`now`) and how far past `last` it may sign
/// (`max_step`). It signs `max(now, last)`, so its signed time never goes
/// backwards, and refuses iff `now > last + max_step`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Ok(at) => at >= last && at >= now && (at == last || at == now)
            && now as int <= last as int + max_step as int,
        Err(_) => now as int > last as int + max_step as int,
    }
))]
pub fn witness_time(last: i64, now: i64, max_step: i64) -> Result<i64, ClockJump> {
    if now as i128 > last as i128 + max_step as i128 {
        Err(ClockJump)
    } else if now < last {
        Ok(last)
    } else {
        Ok(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator: the laws are checked over many
    /// inputs without a property-testing dependency.
    pub(crate) struct Gen(u64);

    impl Gen {
        pub(crate) fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
        }
        pub(crate) fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        pub(crate) fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
        pub(crate) fn bool(&mut self) -> bool {
            self.next() & 1 == 1
        }
        /// Small values, and some near the ends of `u64`.
        fn pos(&mut self) -> u64 {
            match self.below(8) {
                0 => u64::MAX - self.below(3),
                1 => self.below(3),
                _ => self.below(40),
            }
        }
    }

    #[test]
    fn k1_append_admitted_iff_every_condition() {
        let mut g = Gen::new(1);
        for _ in 0..20_000 {
            let (w, f, c, s) = (g.bool(), g.bool(), g.bool(), g.bool());
            let accepted = g.pos();
            let first = if g.bool() {
                accepted.wrapping_add(1)
            } else {
                g.pos()
            };
            let expect = w && !f && u128::from(first) == u128::from(accepted) + 1 && c && s;
            assert_eq!(admits_append(w, f, accepted, first, c, s), expect);
        }
    }

    #[test]
    fn k1_k3_new_records_start_just_above_accepted() {
        let mut g = Gen::new(2);
        for _ in 0..20_000 {
            let (accepted, at, len) = (g.pos(), g.pos(), g.below(50));
            let (a, t, l) = (i128::from(accepted), i128::from(at), i128::from(len));
            match held_prefix(accepted, at, len) {
                None => assert!(t > a + 1),
                Some(held) => {
                    assert!(t <= a + 1);
                    assert_eq!(i128::from(held), (a + 1 - t).min(l));
                    if held < len {
                        assert_eq!(t + i128::from(held), a + 1);
                    }
                }
            }
        }
    }

    #[test]
    fn k2_fenced_is_monotone_and_only_repair_stores_after_it() {
        for (fenced, fence) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(fenced_after(fenced, fence), fenced || fence);
            assert!(!fenced || fenced_after(fenced, fence));
        }
        assert!(may_store(false, false) && !may_store(true, false));
        assert!(!may_store(false, true) && may_store(true, true));
        let mut g = Gen::new(3);
        for _ in 0..10_000 {
            let (w, f, silent, quiet) = (g.bool(), g.bool(), g.pos(), g.pos());
            let wait = fence_wait(w, f, silent, quiet);
            assert_eq!(wait == 0, w || f || silent >= quiet);
            if wait != 0 {
                assert_eq!(wait, quiet - silent);
            }
        }
    }

    #[test]
    fn k4_last_masking_is_the_highest_masking_position_or_the_base() {
        let mut g = Gen::new(4);
        for _ in 0..2_000 {
            let base = g.below(20);
            let masking_base = g.below(base + 1);
            let (mut accepted, mut last) = (base, masking_base);
            let mut highest = None;
            for _ in 0..g.below(30) {
                let masking = g.below(4) == 0;
                let before = last;
                last = masking_step(last, accepted, masking);
                accepted += 1;
                if masking {
                    highest = Some(accepted);
                }
                assert!(last >= before && last <= accepted);
                assert_eq!(last, highest.unwrap_or(masking_base));
            }
        }
    }

    #[test]
    fn k5_repair_keeps_only_a_sealed_continuation_of_a_fenced_prefix() {
        let mut g = Gen::new(5);
        for _ in 0..20_000 {
            let (fenced, accepted, len) = (g.bool(), g.pos(), g.below(40));
            let from = if g.bool() {
                accepted.wrapping_add(1)
            } else {
                g.pos()
            };
            let top = g.bool().then(|| from.wrapping_add(g.below(50)));
            match repair_keeps(fenced, accepted, from, len, top) {
                Some(kept) => {
                    assert!(fenced && u128::from(from) == u128::from(accepted) + 1);
                    assert!(kept >= 1 && kept <= len);
                    assert_eq!(top, Some(from + (kept - 1)));
                }
                None => assert!(
                    !fenced
                        || u128::from(from) != u128::from(accepted) + 1
                        || top.is_none_or(|t| t < from || t - from >= len)
                ),
            }
            let last = g.pos();
            let (c, s) = (g.bool(), g.bool());
            let covers = seal_covers(from, len, last, c, s);
            assert_eq!(
                covers,
                from <= last && u128::from(last) < u128::from(from) + u128::from(len) && c && s
            );
        }
    }

    #[test]
    fn k6_trim_never_passes_through_and_expiry_needs_an_old_empty_segment() {
        let mut g = Gen::new(6);
        for _ in 0..20_000 {
            let (base, accepted, through) = (g.pos().max(1), g.pos(), g.pos());
            match trim_base(base, accepted, through) {
                TrimOutcome::Overflow => assert_eq!(through, u64::MAX),
                TrimOutcome::Advance(to) => {
                    assert!(through < u64::MAX);
                    assert!(base < to && to <= through + 1 && to <= accepted.saturating_add(1));
                }
                TrimOutcome::Unchanged => {
                    assert!(through < u64::MAX);
                    assert!(through.min(accepted) < base);
                }
            }
            let (now, created, expiry) = (g.pos(), g.pos(), g.pos());
            let (same, acc, gf) = (g.bool(), g.below(3), g.below(3));
            assert_eq!(
                expires(now, created, expiry, same, acc, gf),
                same && acc == gf && now.checked_sub(created).is_some_and(|age| age >= expiry)
            );
        }
        // No saturation: through == u64::MAX is always refused with Overflow.
        assert_eq!(trim_base(1, 10, u64::MAX), TrimOutcome::Overflow);
        assert_eq!(trim_base(u64::MAX, u64::MAX, u64::MAX), TrimOutcome::Overflow);
        assert_eq!(trim_base(u64::MAX, u64::MAX, u64::MAX - 1), TrimOutcome::Unchanged);
        assert_eq!(
            trim_base(u64::MAX - 1, u64::MAX, u64::MAX - 1),
            TrimOutcome::Advance(u64::MAX)
        );
    }

    #[test]
    fn k7_commit_seen_is_monotone() {
        let mut g = Gen::new(7);
        let mut seen = 0;
        for _ in 0..10_000 {
            let offered = g.pos();
            let after = commit_after(seen, offered);
            assert!(after >= seen && after >= offered);
            assert!(after == seen || after == offered);
            seen = after;
        }
    }

    #[test]
    fn t_witness_time_is_monotone_and_bounded() {
        let mut g = Gen::new(11);
        let mut last = 0i64;
        for _ in 0..10_000 {
            let now = last + (g.below(2_000) as i64) - 1_000;
            let step = g.below(600) as i64;
            match witness_time(last, now, step) {
                Ok(at) => {
                    assert!(at >= last && at >= now && now <= last + step);
                    last = at;
                }
                Err(ClockJump) => assert!(now > last + step),
            }
        }
        assert_eq!(witness_time(10, 5, 0), Ok(10));
        assert_eq!(witness_time(10, 11, 0), Err(ClockJump));
        assert_eq!(witness_time(i64::MAX, i64::MIN, i64::MAX), Ok(i64::MAX));
        assert_eq!(witness_time(i64::MIN, i64::MAX, 0), Err(ClockJump));
    }

    /// Q against the SPEC table, over every quorum of two or three.
    #[test]
    fn q_combination_is_the_spec_table() {
        let mut g = Gen::new(8);
        for _ in 0..20_000 {
            let n = 2 + g.below(2) as usize;
            let answers: Vec<Answer> = (0..n)
                .map(|_| {
                    let accepted = g.below(20);
                    Answer {
                        fenced: g.below(4) == 0,
                        accepted,
                        commit_seen: g.below(25),
                        last_masking: g.below(accepted + 1),
                    }
                })
                .collect();
            let s = answers[1..]
                .iter()
                .fold(summary_of(answers[0]), |s, a| summary_join(s, *a));
            let out = answer(s);
            let target = answers.iter().map(|a| a.accepted).max().unwrap();
            let held = answers.iter().map(|a| a.accepted).min().unwrap();
            let seen = answers.iter().map(|a| a.commit_seen).max().unwrap();
            let masking = answers.iter().map(|a| a.last_masking).max().unwrap();
            assert_eq!(out.fenced, answers.iter().any(|a| a.fenced));
            assert_eq!(out.target, target);
            assert_eq!(out.commit, held.max(seen).min(target));
            assert_eq!(out.last_masking, masking.min(target));
            assert!(
                out.commit >= held,
                "a position the whole quorum holds is committed"
            );
            // The fold is order-independent: a pure function of the set.
            let r = answers[..n - 1]
                .iter()
                .rev()
                .fold(summary_of(answers[n - 1]), |s, a| summary_join(s, *a));
            assert_eq!(answer(r), out);
        }
    }

    #[test]
    fn w_only_an_installed_unbroken_writer_appends_and_refusals_self_seal() {
        assert!(!installs(true, false) && !installs(false, true) && installs(true, true));
        for (i, b, d) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            assert_eq!(writer_may_append(i, b, d), i && !b && !d);
        }
        assert_eq!(break_on(MemberAnswer::Accepted), None);
        assert_eq!(break_on(MemberAnswer::Fenced), Some(Break::Fenced));
        assert_eq!(break_on(MemberAnswer::NotFound), Some(Break::Expired));
        assert_eq!(break_on(MemberAnswer::Expired), Some(Break::Expired));
        assert_eq!(break_on(MemberAnswer::Other), Some(Break::Degraded));
        for answer in [
            MemberAnswer::Fenced,
            MemberAnswer::NotFound,
            MemberAnswer::Expired,
        ] {
            let broken = break_on(answer).is_some();
            assert!(needs_reseal(broken, false) && !writer_may_append(true, broken, false));
        }
    }

    #[test]
    fn the_writer_key_authorizes_only_in_scope() {
        for cell in [false, true] {
            for domain in [false, true] {
                for pool in [false, true] {
                    for reserved in [false, true] {
                        let own = in_scope(VerbClass::Own, cell, domain, pool, reserved);
                        assert_eq!(own, cell && domain && pool && !reserved);
                        let wide = in_scope(VerbClass::Domain, cell, domain, pool, reserved);
                        assert_eq!(wide, cell && domain && !reserved);
                        assert!(!own || wide, "an own-pool verb is never wider than a domain verb");
                        for key in [false, true] {
                            assert_eq!(writer_authorized(key, own), key && own);
                        }
                    }
                }
            }
        }
    }

    /// R88 test 1 (law): another pool of the same domain is in scope for
    /// reads, fences, repair and drop, and out of scope for writes.
    #[test]
    fn another_pool_of_the_domain_reads_and_fences_but_never_writes() {
        assert!(in_scope(VerbClass::Domain, true, true, false, false));
        assert!(!in_scope(VerbClass::Own, true, true, false, false));
        assert!(!writer_authorized(true, in_scope(VerbClass::Own, true, true, false, false)));
    }

    /// R88 test 2 (law): another domain or cell, and a reserved pool, are
    /// never in scope, for any verb class.
    #[test]
    fn another_domain_cell_or_a_reserved_pool_is_never_in_scope() {
        for class in [VerbClass::Own, VerbClass::Domain] {
            for pool in [false, true] {
                assert!(!in_scope(class, true, false, pool, false));
                assert!(!in_scope(class, false, true, pool, false));
                assert!(!in_scope(class, true, true, pool, true));
            }
        }
    }

    #[test]
    fn w3_segment_key_exists_before_the_cas_and_survives_a_failed_one() {
        assert_eq!(genesis_step(true, 3, 3, false, 2), GenesisStep::Ready);
        assert_eq!(genesis_step(false, 3, 3, false, 2), GenesisStep::KeyFailed);
        assert_eq!(genesis_step(true, 2, 3, false, 2), GenesisStep::Retry);
        assert_eq!(genesis_step(true, 2, 3, true, 2), GenesisStep::Ready);
        assert_eq!(genesis_step(true, 1, 3, true, 2), GenesisStep::Retry);
        let won = after_cas(CasOutcome::Won);
        assert!(won.install && won.delete_orphans && !won.record_orphan && !won.fence_unused);
        let lost = after_cas(CasOutcome::Lost);
        assert!(!lost.install && !lost.delete_orphans && lost.record_orphan && lost.fence_unused);
        let ambiguous = after_cas(CasOutcome::Ambiguous);
        assert!(!ambiguous.install && !ambiguous.delete_orphans);
        assert!(ambiguous.record_orphan && !ambiguous.fence_unused);
        assert!(orphan_deletable(false, 3, 3) && !orphan_deletable(true, 3, 3));
        assert!(!orphan_deletable(false, 4, 3));
        // KS-ORPHAN-v1: a listed key needs every conjunct.
        assert!(listed_orphan_deletable(false, 4, 5, false, 0));
        assert!(!listed_orphan_deletable(true, 4, 5, false, 0), "named");
        assert!(!listed_orphan_deletable(false, 5, 5, false, 0), "expected the installed head");
        assert!(!listed_orphan_deletable(false, 6, 5, false, 0), "a later successor");
        assert!(!listed_orphan_deletable(false, 2, 5, true, 3), "below the walked floor");
        assert!(listed_orphan_deletable(false, 3, 5, true, 3));
    }

    #[test]
    fn the_trim_target_is_a_verified_covering_checkpoints_through() {
        assert_eq!(trim_through(true, true, 7), Some(7));
        assert_eq!(trim_through(false, true, 7), None);
        assert_eq!(trim_through(true, false, 7), None);
        assert_eq!(trim_through(true, true, u64::MAX), None);
    }

    #[test]
    fn append_outcome_is_definite_only_if_nothing_is_held() {
        for any_held in [false, true] {
            for any_fenced in [false, true] {
                for any_expired in [false, true] {
                    // Nothing sent: definite, whatever else is claimed.
                    assert_eq!(
                        append_outcome(false, any_held, any_fenced, any_expired),
                        AppendOutcome::DefiniteUnreachable
                    );
                    let out = append_outcome(true, any_held, any_fenced, any_expired);
                    if any_held {
                        assert_eq!(out, AppendOutcome::Unknown);
                    }
                    if out != AppendOutcome::Unknown {
                        assert!(!any_held, "definite while a member may hold the batch");
                    }
                }
            }
        }
        assert_eq!(append_outcome(true, false, true, true), AppendOutcome::Definite(Break::Fenced));
        assert_eq!(append_outcome(true, false, false, true), AppendOutcome::Definite(Break::Expired));
        // A sent batch every member refused for another reason is still
        // unknown: `Unreachable` is definite only when nothing was sent.
        assert_eq!(append_outcome(true, false, false, false), AppendOutcome::Unknown);
    }

    #[test]
    fn append_equivocation_is_definite_only_if_nothing_is_held() {
        for sent in [false, true] {
            for any_held in [false, true] {
                for any_equivocated in [false, true] {
                    let out = append_equivocation(sent, any_held, any_equivocated);
                    assert_eq!(out == EquivocationReport::NotSeen, !(sent && any_equivocated));
                    if out == EquivocationReport::Definite {
                        assert!(sent && !any_held, "definite while a member may hold the batch");
                    }
                    if sent && any_equivocated && any_held {
                        assert_eq!(out, EquivocationReport::Unknown);
                    }
                }
            }
        }
        assert_eq!(append_equivocation(true, false, true), EquivocationReport::Definite);
    }

    #[test]
    fn recovery_bound_requires_a_strict_link_to_the_verified_tip() {
        let held = SealSpan { previous_last: 5, last: 8 };
        assert_eq!(recovery_bound(5, held, true), Some(8));
        assert_eq!(recovery_bound(5, held, false), None);
        assert_eq!(recovery_bound(4, held, true), None);
        assert_eq!(recovery_bound(6, held, true), None);
        let empty = SealSpan { previous_last: 5, last: 5 };
        assert_eq!(recovery_bound(5, empty, true), None);
    }

    #[test]
    fn heads_previous_admission_is_definite_only_when_held() {
        assert_eq!(previous_admission(true, true), PreviousAdmission::Admit);
        assert_eq!(previous_admission(true, false), PreviousAdmission::Equivocation);
        assert_eq!(previous_admission(false, true), PreviousAdmission::NotYet);
        assert_eq!(previous_admission(false, false), PreviousAdmission::NotYet);
    }

    #[test]
    fn heads_a_contiguous_append_holds_its_previous() {
        // Every append that passes the position check and starts at or
        // above base finds `at - 1` held.
        for base in 1..6u64 {
            for accepted in (base - 1)..10 {
                for at in 1..14u64 {
                    for len in 1..4u64 {
                        if held_prefix(accepted, at, len).is_some() && at >= base {
                            assert!(previous_held(base, accepted, at, len), "{base} {accepted} {at} {len}");
                        }
                    }
                }
            }
        }
        // Past `accepted + 1` it is a gap, not held; below base, trimmed.
        assert!(!previous_held(1, 4, 6, 1));
        assert_eq!(held_prefix(4, 6, 1), None);
        assert!(!previous_held(5, 7, 3, 1));
    }

    #[test]
    fn heads_seal_spans_links_and_equivocation() {
        // Spans: a batch, or the empty beacon at base - 1 only.
        assert!(seal_span_valid(1, 0, 3));
        assert!(seal_span_valid(1, 0, 0));
        assert!(!seal_span_valid(5, 3, 7));
        assert!(!seal_span_valid(1, 4, 4));
        assert!(!seal_span_valid(1, 5, 4));
        assert!(seal_holds(4, 7, 5) && seal_holds(4, 7, 7));
        assert!(!seal_holds(4, 7, 4) && !seal_holds(4, 7, 8));
        // Links: start where the previous ends, end later, chain on.
        assert!(seal_link(4, 7, 4, true));
        assert!(!seal_link(4, 7, 4, false));
        assert!(!seal_link(4, 7, 3, true));
        assert!(!seal_link(7, 7, 7, true));
        let span = |previous_last, last| SealSpan { previous_last, last };
        // Same end: any difference equivocates; a re-signature does not.
        assert!(!seals_equivocate(span(2, 5), span(2, 5), true, true, false, false));
        assert!(seals_equivocate(span(2, 5), span(2, 5), false, true, false, false));
        assert!(seals_equivocate(span(2, 5), span(2, 5), true, false, false, false));
        assert!(seals_equivocate(span(2, 5), span(3, 5), true, true, false, false));
        // Adjacent: the later must chain onto the earlier.
        assert!(!seals_equivocate(span(2, 5), span(5, 9), false, false, true, false));
        assert!(seals_equivocate(span(2, 5), span(5, 9), false, false, false, false));
        assert!(!seals_equivocate(span(5, 9), span(2, 5), false, false, false, true));
        // Overlapping but unequal spans equivocate; disjoint ones do not.
        assert!(seals_equivocate(span(2, 5), span(3, 9), false, false, false, false));
        assert!(seals_equivocate(span(2, 9), span(4, 6), false, false, false, false));
        assert!(!seals_equivocate(span(2, 5), span(6, 9), false, false, false, false));
    }

    #[test]
    fn heads_reseal_keeps_previous() {
        // RTDB P29: base -> A@1, A -> B@2, then B@2 re-signed with
        // `previous = base`: another `previous_last` (0 for 1), or the same
        // `previous_last` with another `previous`, is equivocation.
        assert_eq!(reseal_admission(1, 1, true, true), ResealAdmission::Admit);
        assert_eq!(reseal_admission(1, 0, true, true), ResealAdmission::Equivocation);
        assert_eq!(reseal_admission(1, 1, false, true), ResealAdmission::Equivocation);
        assert_eq!(reseal_admission(1, 1, true, false), ResealAdmission::Equivocation);
        // It is `seals_equivocate`'s same-end case: a refused reseal and the
        // held seal are evidence by themselves.
        let span = |previous_last, last| SealSpan { previous_last, last };
        for held in 0..4u64 {
            for sent in 0..4u64 {
                for same_previous in [false, true] {
                    for same_chain in [false, true] {
                        let refused = reseal_admission(held, sent, same_previous, same_chain)
                            == ResealAdmission::Equivocation;
                        let equivocate = seals_equivocate(
                            span(held, 4),
                            span(sent, 4),
                            same_previous,
                            same_chain,
                            false,
                            false,
                        );
                        assert_eq!(refused, equivocate, "{held} {sent} {same_previous} {same_chain}");
                    }
                }
            }
        }
    }
}
