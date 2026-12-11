//! The contract's acceptance rules as pure functions over scalars (`IDEAL.md`
//! §0, SPEC §1 and §3.2): checkpoint acceptance, the drop rule, the roll rule,
//! the masking binding and the witness inliers. In `logkeeper-contract`,
//! `Checkpoint::verify_evidence`, `FenceCertificate::admits_for`,
//! `drop_admitted`, `logkeeper_contract::roll_due`, `Record::masking_matches_sealed`
//! and `Witnessed::inliers` decide through them, so each law names one
//! function a Verus spec states pre- and postconditions over
//! (`verification/verus/log_rules`).
//!
//! What these functions cannot see (signatures, chain digests, record bytes)
//! reaches them as the boolean or byte the caller computed.
//!
//! | Law | Function |
//! | --- | --- |
//! | Checkpoint `Committed` | [`committed_verdict`] |
//! | Checkpoint `Sealed` | [`certificate_admits`] |
//! | Drop | [`drop_covers`] |
//! | Roll | [`roll_due`] |
//! | Masking binding | [`masking_of`], [`masking_bound`] |
//! | T witness inliers | [`witness_median`], [`witness_inliers`] |

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

// ---- Checkpoint acceptance -------------------------------------------------

/// What [`committed_verdict`] decides for a `Committed` checkpoint's evidence.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum CommittedVerdict {
    Accepted,
    /// `through < genesis.base`.
    BelowBase,
    /// The batch seal does not verify under the segment key.
    BadSignature,
    /// The seal's `last` is not `through` or its chain is not the checkpoint's.
    SealMismatch,
    /// The seal's `commit < through`.
    Uncommitted,
}

/// SPEC §3.2: a `Committed` checkpoint at `through` is accepted iff
/// `through ≥ base`, its batch seal verifies, `seal.last == through`,
/// `seal.chain == chain` (`chain_matches`) and `seal.commit ≥ through`; the
/// first failed condition names the refusal.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    (out == CommittedVerdict::Accepted) == (base <= through && seal_valid
        && seal_last == through && chain_matches && seal_commit >= through),
    out == CommittedVerdict::BelowBase <==> through < base,
    out == CommittedVerdict::BadSignature <==> (base <= through && !seal_valid),
    out == CommittedVerdict::SealMismatch <==> (base <= through && seal_valid
        && (seal_last != through || !chain_matches)),
    out == CommittedVerdict::Uncommitted <==> (base <= through && seal_valid
        && seal_last == through && chain_matches && seal_commit < through),
))]
pub fn committed_verdict(
    through: u64,
    base: u64,
    seal_valid: bool,
    seal_last: u64,
    chain_matches: bool,
    seal_commit: u64,
) -> CommittedVerdict {
    if through < base {
        CommittedVerdict::BelowBase
    } else if !seal_valid {
        CommittedVerdict::BadSignature
    } else if seal_last != through || !chain_matches {
        CommittedVerdict::SealMismatch
    } else if seal_commit < through {
        CommittedVerdict::Uncommitted
    } else {
        CommittedVerdict::Accepted
    }
}

/// SPEC §3.2: whether a fence certificate (already checked reply by reply,
/// with `max` its highest `accepted`, `E`) admits the end `end`. An
/// ordinary certificate (a `Sealed` checkpoint's, a predecessor's) needs a
/// quorum, `end == E` and the chain at `E` (`chain_matches`); a declared
/// loss's certificate needs no quorum and admits only the predecessor end
/// with its base chain (`chain_is_base`).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if lost {
        !quorum && end == predecessor_end && chain_is_base
    } else {
        quorum && end == max && chain_matches
    },
    !lost && out ==> quorum && end == max,
))]
pub fn certificate_admits(
    lost: bool,
    quorum: bool,
    end: u64,
    max: u64,
    chain_matches: bool,
    predecessor_end: u64,
    chain_is_base: bool,
) -> bool {
    if lost {
        !quorum && end == predecessor_end && chain_is_base
    } else {
        quorum && end == max && chain_matches
    }
}

// ---- Fence certificate ---------------------------------------------------

/// Whether two chain digests are equal (byte by byte, so Verus sees it).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (a@ == b@)
))]
pub fn digest_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= 32,
            a@.len() == 32,
            b@.len() == 32,
            forall|j: int| 0 <= j < i ==> a@[j] == b@[j],
        decreases 32 - i,
    ))]
    while i < 32 {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(a@ =~= b@);
    }
    true
}

/// Whether `keeper` is one of `members`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == exists|j: int| 0 <= j < members@.len() && members@[j] == keeper
))]
pub fn is_member(members: &[u128], keeper: u128) -> bool {
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= members@.len(),
            forall|j: int| 0 <= j < i ==> members@[j] != keeper,
        decreases members@.len() - i,
    ))]
    while i < members.len() {
        if members[i] == keeper {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether `keepers[at]` already appears before `at`.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        at < keepers@.len(),
    ensures
        out == exists|j: int| 0 <= j < at && keepers@[j] == keepers@[at as int],
))]
pub fn seen_before(keepers: &[u128], at: usize) -> bool {
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= at,
            at < keepers@.len(),
            forall|j: int| 0 <= j < i ==> keepers@[j] != keepers@[at as int],
        decreases at - i,
    ))]
    while i < at {
        if keepers[i] == keepers[at] {
            return true;
        }
        i += 1;
    }
    false
}

/// The end `E` a fence certificate names (SPEC §3.2): `end`, the reply whose
/// chain is the chain at `E` (`None`: the segment's base chain at
/// `predecessor_end`), and whether its replies reach `quorum`.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct FenceEnd {
    pub end: u64,
    pub at: Option<usize>,
    pub quorum: bool,
}

/// SPEC §3.2, `FenceCertificate::check_for`: a certificate is well formed
/// iff every reply is a member's, no member replies twice, each reply's
/// signature verified, each is at or above `predecessor_end` (at it, with
/// the base chain), and every reply at the highest `accepted` carries the
/// same chain. Then `E` is the max `accepted` (or `predecessor_end` if
/// none is above it), and the certificate is a quorum iff its distinct
/// member replies number at least `quorum`.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        accepted@.len() == keepers@.len(),
        chains@.len() == keepers@.len(),
        verified@.len() == keepers@.len(),
    ensures
        match out {
            Some(f) => {
                &&& forall|i: int| 0 <= i < keepers@.len() ==> {
                    &&& verified@[i]
                    &&& exists|j: int| 0 <= j < members@.len() && members@[j] == keepers@[i]
                    &&& predecessor_end <= accepted@[i] <= f.end
                    &&& (accepted@[i] == predecessor_end ==> chains@[i]@ == base_chain@)
                    &&& (accepted@[i] == f.end ==> chains@[i]@ == match f.at {
                        Some(k) => chains@[k as int]@,
                        None => base_chain@,
                    })
                }
                &&& forall|i: int, j: int| 0 <= i < j < keepers@.len() ==> keepers@[i] != keepers@[j]
                &&& match f.at {
                    Some(k) => k < keepers@.len() && accepted@[k as int] == f.end
                        && f.end > predecessor_end,
                    None => f.end == predecessor_end,
                }
                &&& f.quorum == (keepers@.len() >= quorum)
            },
            None => true,
        }
))]
#[allow(clippy::too_many_arguments)]
pub fn fence_end(
    members: &[u128],
    keepers: &[u128],
    accepted: &[u64],
    chains: &[[u8; 32]],
    verified: &[bool],
    predecessor_end: u64,
    base_chain: &[u8; 32],
    quorum: usize,
) -> Option<FenceEnd> {
    let n = keepers.len();
    let mut end = predecessor_end;
    let mut at: Option<usize> = None;
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            n == keepers@.len(),
            accepted@.len() == n,
            chains@.len() == n,
            verified@.len() == n,
            i <= n,
            predecessor_end <= end,
            forall|x: int| 0 <= x < i ==> {
                &&& verified@[x]
                &&& exists|j: int| 0 <= j < members@.len() && members@[j] == keepers@[x]
                &&& predecessor_end <= accepted@[x] <= end
                &&& (accepted@[x] == predecessor_end ==> chains@[x]@ == base_chain@)
            },
            forall|x: int, y: int| 0 <= x < y < i ==> keepers@[x] != keepers@[y],
            match at {
                Some(k) => k < i && accepted@[k as int] == end && end > predecessor_end,
                None => end == predecessor_end,
            },
        decreases n - i,
    ))]
    while i < n {
        if !is_member(members, keepers[i])
            || seen_before(keepers, i)
            || accepted[i] < predecessor_end
            || (accepted[i] == predecessor_end && !digest_eq(&chains[i], base_chain))
            || !verified[i]
        {
            return None;
        }
        if accepted[i] > end {
            end = accepted[i];
            at = Some(i);
        }
        i += 1;
    }
    let end_chain: &[u8; 32] = match at {
        Some(k) => &chains[k],
        None => base_chain,
    };
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            n == keepers@.len(),
            accepted@.len() == n,
            chains@.len() == n,
            i <= n,
            end_chain@ == match at {
                Some(k) => chains@[k as int]@,
                None => base_chain@,
            },
            forall|x: int| 0 <= x < i ==> (accepted@[x] == end ==> chains@[x]@ == end_chain@),
        decreases n - i,
    ))]
    while i < n {
        if accepted[i] == end && !digest_eq(&chains[i], end_chain) {
            return None;
        }
        i += 1;
    }
    Some(FenceEnd {
        end,
        at,
        quorum: n >= quorum,
    })
}

// ---- Drop ------------------------------------------------------------------

/// SPEC §1, guarded drop: a segment ended at `end` (`E(S)`) may be dropped
/// only under a checkpoint whose `through ≥ end`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (through >= end)
))]
pub fn drop_covers(through: u64, end: u64) -> bool {
    through >= end
}

/// SPEC §1, guarded drop: the end `E(S)` a drop must cover. The end the
/// successor's genesis recorded for `S`, if one names it; else, for a
/// `Sealed` checkpoint of `S` itself, its `through` (which its verified
/// certificate made `E`); else the quorum's `target` (max `accepted`) of
/// the fenced segment.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == match recorded_end {
        Some(e) => e,
        None => match sealed_through {
            Some(t) => t,
            None => queried_target,
        },
    }
))]
pub fn drop_end(recorded_end: Option<u64>, sealed_through: Option<u64>, queried_target: u64) -> u64 {
    match recorded_end {
        Some(e) => e,
        None => match sealed_through {
            Some(t) => t,
            None => queried_target,
        },
    }
}

/// R88 GC, cross-pool coverage: a checkpoint may cover a drop of segment
/// `S` iff it names `S`'s own database reference (`same_ref`, the pool
/// included), or, only along a `Moved` edge recorded in `S`'s ended head
/// (`along_moved`: the checkpoint names the edge's target `(pool, db)`), the
/// same database (`same_database`: cell and id) in `S`'s storage domain
/// (`same_domain`). Any other pool, database or domain never covers.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (same_ref || (along_moved && same_database && same_domain))
))]
pub fn drop_coverage_admitted(
    same_ref: bool,
    along_moved: bool,
    same_database: bool,
    same_domain: bool,
) -> bool {
    same_ref || (along_moved && same_database && same_domain)
}

/// R88 GC, split retention: a successor of a split sealed from Hot releases
/// the parent's final segment (and every segment below it) only once its
/// head was read (`read`: an unreadable or unborn successor head fails
/// closed), names no checkpoint of the parent's database (`names_parent`),
/// and rests on a verified checkpoint of its own database (`own_basis`: it
/// re-rooted onto its own durable state). The parent's segments may be
/// dropped only when every successor releases them.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (read && !names_parent && own_basis)
))]
pub fn split_successor_releases(read: bool, names_parent: bool, own_basis: bool) -> bool {
    read && !names_parent && own_basis
}

// ---- Roll ------------------------------------------------------------------

/// SPEC §1, segment rolling: a segment open for `age_ns` with `records`
/// sealed under its key must roll once `age_ns ≥ d_seg_ns` or
/// `records ≥ max_records`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (age_ns >= d_seg_ns || records >= max_records)
))]
pub fn roll_due(age_ns: u128, records: u64, d_seg_ns: u128, max_records: u64) -> bool {
    age_ns >= d_seg_ns || records >= max_records
}

// ---- Masking binding -------------------------------------------------------

/// SPEC §1, masking bit: the bit a sealed record's leading byte `lead`
/// carries (`0` or `1`); `None` if the record is empty or the byte is
/// neither.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == match lead {
        Some(0u8) => Some(false),
        Some(1u8) => Some(true),
        _ => None::<bool>,
    }
))]
pub fn masking_of(lead: Option<u8>) -> Option<bool> {
    match lead {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    }
}

/// SPEC §1, masking bit: a record's `masking` is trusted (a keeper accepts
/// it, a reader opens it, a proof counts it) only if it is the sealed
/// bytes' leading byte: `masking == sealed[0]`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (lead == Some(if masking { 1u8 } else { 0u8 }))
))]
pub fn masking_bound(masking: bool, lead: Option<u8>) -> bool {
    match masking_of(lead) {
        Some(bit) => bit == masking,
        None => false,
    }
}

// ---- Witness inliers -------------------------------------------------------

#[cfg(verus_keep_ghost)]
verus! {

/// How many of `times` are at or below `t`.
pub open spec fn times_at_most(times: Seq<i64>, t: i64) -> nat
    decreases times.len(),
{
    if times.len() == 0 {
        0
    } else {
        times_at_most(times.drop_last(), t) + if times.last() <= t { 1nat } else { 0nat }
    }
}

/// Every one of `times` is at or below a bound at or above all of them.
pub proof fn lemma_times_at_most_all(times: Seq<i64>, t: i64)
    requires
        forall|i: int| 0 <= i < times.len() ==> times[i] <= t,
    ensures
        times_at_most(times, t) == times.len(),
    decreases times.len(),
{
    if times.len() > 0 {
        lemma_times_at_most_all(times.drop_last(), t);
    }
}

} // verus!

/// How many of `times` are at or below `t`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out as int == times_at_most(times@, t),
))]
pub fn count_at_most(times: &[i64], t: i64) -> usize {
    let mut count: usize = 0;
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= times@.len(),
            count <= i,
            count as int == times_at_most(times@.take(i as int), t),
        decreases times@.len() - i,
    ))]
    while i < times.len() {
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(times@.take(i as int + 1).drop_last() =~= times@.take(i as int));
        }
        if times[i] <= t {
            count += 1;
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(times@.take(times@.len() as int) =~= times@);
    }
    count
}

/// T: the lower median of a witness's answer times, as an index into
/// `times`: the least of them that at least half of them (`n - n / 2`) are
/// at or below. `None` iff `times` is empty.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        None => times@.len() == 0,
        Some(m) => {
            &&& m < times@.len()
            &&& times_at_most(times@, times@[m as int]) >= times@.len() - times@.len() / 2
            &&& forall|k: int| 0 <= k < times@.len()
                && times_at_most(times@, times@[k]) >= times@.len() - times@.len() / 2
                ==> times@[m as int] <= times@[k]
        },
    }
))]
pub fn witness_median(times: &[i64]) -> Option<usize> {
    let n = times.len();
    let half = n - n / 2;
    let mut median: Option<usize> = None;
    let mut top: usize = 0;
    let mut j: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            n == times@.len(),
            half == n - n / 2,
            j <= n,
            j > 0 ==> top < j,
            forall|k: int| 0 <= k < j ==> times@[k] <= times@[top as int],
            match median {
                Some(m) => {
                    &&& m < j
                    &&& times_at_most(times@, times@[m as int]) >= half
                    &&& forall|k: int| 0 <= k < j && times_at_most(times@, times@[k]) >= half
                        ==> times@[m as int] <= times@[k]
                },
                None => forall|k: int| 0 <= k < j ==> times_at_most(times@, times@[k]) < half,
            },
        decreases n - j,
    ))]
    while j < n {
        if j == 0 || times[j] > times[top] {
            top = j;
        }
        if count_at_most(times, times[j]) >= half {
            let lower = match median {
                Some(m) => times[j] < times[m],
                None => true,
            };
            if lower {
                median = Some(j);
            }
        }
        j += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        if n > 0 {
            lemma_times_at_most_all(times@, times@[top as int]);
        }
    }
    median
}

/// T: which of a witness's answer times count toward its `lo` and `hi`
/// ([`witness_inliers`]): the lower median's index and, per answer, whether
/// it is kept.
#[derive(Clone)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct WitnessInliers {
    pub median: usize,
    pub keep: Vec<bool>,
}

/// T: a witness keeps the answers at most `max_step` above the lower median
/// of their times ([`witness_median`]) and drops the rest, so a minority of
/// keepers stuck far in the future cannot push `hi` out. The least time is
/// at or below the median, so it is always kept and `lo` never moves.
/// `None` iff `times` is empty.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        None => times@.len() == 0,
        Some(w) => {
            &&& w.median < times@.len()
            &&& times_at_most(times@, times@[w.median as int])
                >= times@.len() - times@.len() / 2
            &&& forall|k: int| 0 <= k < times@.len()
                && times_at_most(times@, times@[k]) >= times@.len() - times@.len() / 2
                ==> times@[w.median as int] <= times@[k]
            &&& w.keep@.len() == times@.len()
            &&& forall|i: int| 0 <= i < times@.len() ==> w.keep@[i]
                == (times@[i] as int <= times@[w.median as int] as int + max_step as int)
        },
    }
))]
pub fn witness_inliers(times: &[i64], max_step: i64) -> Option<WitnessInliers> {
    let median = witness_median(times)?;
    let bound = times[median] as i128 + max_step as i128;
    let mut keep: Vec<bool> = Vec::new();
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= times@.len(),
            median < times@.len(),
            bound == times@[median as int] as int + max_step as int,
            keep@.len() == i,
            forall|k: int| 0 <= k < i ==> keep@[k]
                == (times@[k] as int <= times@[median as int] as int + max_step as int),
        decreases times@.len() - i,
    ))]
    while i < times.len() {
        keep.push(times[i] as i128 <= bound);
        i += 1;
    }
    Some(WitnessInliers { median, keep })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_accepts_exactly_a_matching_committed_seal() {
        for through in 0..4u64 {
            for base in 0..4u64 {
                for last in 0..4u64 {
                    for commit in 0..4u64 {
                        for valid in [false, true] {
                            for chain in [false, true] {
                                let out =
                                    committed_verdict(through, base, valid, last, chain, commit);
                                let ok = base <= through
                                    && valid
                                    && last == through
                                    && chain
                                    && commit >= through;
                                assert_eq!(out == CommittedVerdict::Accepted, ok);
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(
            committed_verdict(1, 2, true, 1, true, 1),
            CommittedVerdict::BelowBase
        );
        assert_eq!(
            committed_verdict(2, 1, false, 2, true, 2),
            CommittedVerdict::BadSignature
        );
        assert_eq!(
            committed_verdict(2, 1, true, 3, true, 3),
            CommittedVerdict::SealMismatch
        );
        assert_eq!(
            committed_verdict(2, 1, true, 2, true, 1),
            CommittedVerdict::Uncommitted
        );
    }

    #[test]
    fn a_sealed_certificate_needs_a_quorum_at_its_end() {
        assert!(certificate_admits(false, true, 5, 5, true, 1, false));
        assert!(!certificate_admits(false, true, 4, 5, true, 1, false));
        assert!(!certificate_admits(false, false, 5, 5, true, 1, false));
        assert!(!certificate_admits(false, true, 5, 5, false, 1, false));
        assert!(certificate_admits(true, false, 1, 5, false, 1, true));
        assert!(!certificate_admits(true, true, 1, 5, false, 1, true));
    }

    #[test]
    fn drop_roll_and_masking_rules() {
        assert!(drop_covers(5, 5) && drop_covers(6, 5) && !drop_covers(4, 5));
        assert!(!roll_due(9, 0, 10, 4) && roll_due(10, 0, 10, 4) && roll_due(0, 4, 10, 4));
        assert_eq!(masking_of(Some(0)), Some(false));
        assert_eq!(masking_of(Some(1)), Some(true));
        assert_eq!(masking_of(Some(2)), None);
        assert_eq!(masking_of(None), None);
        assert!(masking_bound(false, Some(0)) && masking_bound(true, Some(1)));
        assert!(!masking_bound(true, Some(0)) && !masking_bound(false, Some(1)));
        assert!(!masking_bound(false, Some(2)) && !masking_bound(false, None));
    }

    #[test]
    fn fence_end_is_the_max_over_distinct_signed_members() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        let base = [0u8; 32];
        let members = [10u128, 11, 12];
        let f = fence_end(&members, &[10, 11], &[5, 7], &[a, b], &[true, true], 4, &base, 2)
            .expect("well formed");
        assert_eq!((f.end, f.at, f.quorum), (7, Some(1), true));
        // A non-member, a duplicate, an unsigned reply, a reply below the
        // predecessor end, or two chains at E are refused.
        assert!(fence_end(&members, &[13], &[5], &[a], &[true], 4, &base, 2).is_none());
        assert!(fence_end(&members, &[10, 10], &[5, 5], &[a, a], &[true, true], 4, &base, 2).is_none());
        assert!(fence_end(&members, &[10], &[5], &[a], &[false], 4, &base, 2).is_none());
        assert!(fence_end(&members, &[10], &[3], &[a], &[true], 4, &base, 2).is_none());
        assert!(fence_end(&members, &[10, 11], &[5, 5], &[a, b], &[true, true], 4, &base, 2).is_none());
        let at_start = fence_end(&members, &[10], &[4], &[base], &[true], 4, &base, 2).unwrap();
        assert_eq!((at_start.end, at_start.at, at_start.quorum), (4, None, false));
        assert!(fence_end(&members, &[10], &[4], &[a], &[true], 4, &base, 2).is_none());
    }

    #[test]
    /// R88 test 10 (law): only the segment's own reference, or the same
    /// database in the same domain along a recorded `Moved` edge, covers.
    fn drop_coverage_follows_only_a_recorded_move_in_the_domain() {
        for same_ref in [false, true] {
            for along in [false, true] {
                for database in [false, true] {
                    for domain in [false, true] {
                        assert_eq!(
                            drop_coverage_admitted(same_ref, along, database, domain),
                            same_ref || (along && database && domain)
                        );
                    }
                }
            }
        }
        assert!(drop_coverage_admitted(true, false, false, false));
        assert!(drop_coverage_admitted(false, true, true, true));
        assert!(!drop_coverage_admitted(false, false, true, true), "no recorded edge");
        assert!(!drop_coverage_admitted(false, true, false, true), "another database");
        assert!(!drop_coverage_admitted(false, true, true, false), "another domain");
    }

    #[test]
    /// R88 test 11 (law): a split successor releases the parent only once
    /// read, re-rooted on its own checkpoint, and naming none of the parent's.
    fn a_split_successor_releases_the_parent_only_once_rerooted() {
        assert!(split_successor_releases(true, false, true));
        assert!(!split_successor_releases(false, false, true), "unreadable fails closed");
        assert!(!split_successor_releases(true, true, true), "still names the parent");
        assert!(!split_successor_releases(true, false, false), "not re-rooted yet");
    }

    #[test]
    fn the_drop_end_prefers_the_recorded_end() {
        assert_eq!(drop_end(Some(3), Some(5), 9), 3);
        assert_eq!(drop_end(None, Some(5), 9), 5);
        assert_eq!(drop_end(None, None, 9), 9);
    }

    /// T: the median is the lower median (`sorted[(n - 1) / 2]`), an
    /// answer is kept iff it is at most `max_step` above it, and the least
    /// time is always kept. Exhaustive over small inputs.
    #[test]
    fn witness_inliers_keep_the_median_neighbourhood() {
        assert_eq!(witness_inliers(&[], 10), None);
        let values = [-5i64, 0, 3, 20, 100];
        for n in 1..=5u32 {
            for code in 0..values.len().pow(n) {
                let mut c = code;
                let times: Vec<i64> = (0..n)
                    .map(|_| {
                        let v = values[c % values.len()];
                        c /= values.len();
                        v
                    })
                    .collect();
                let mut sorted = times.clone();
                sorted.sort_unstable();
                for step in [0i64, 10, 1000] {
                    let w = witness_inliers(&times, step).unwrap();
                    let median = sorted[(times.len() - 1) / 2];
                    assert_eq!(times[w.median], median, "{times:?}");
                    for (t, keep) in times.iter().zip(&w.keep) {
                        assert_eq!(*keep, *t <= median + step, "{times:?}");
                    }
                    let lo = *sorted.first().unwrap();
                    assert!(times.iter().zip(&w.keep).any(|(t, k)| *k && *t == lo));
                }
            }
        }
        // One stuck keeper of three is dropped; two of three are the median.
        let keep = |times: &[i64]| witness_inliers(times, 10).unwrap().keep;
        assert_eq!(keep(&[0, 1, 1_000]), vec![true, true, false]);
        assert_eq!(keep(&[0, 1_000, 1_001]), vec![true, true, true]);
        // Of two answers the lower is the median: a stuck one is dropped.
        assert_eq!(keep(&[1_000, 0]), vec![false, true]);
        assert_eq!(keep(&[i64::MAX, i64::MIN]), vec![false, true]);
        assert_eq!(witness_inliers(&[i64::MAX, i64::MAX], i64::MAX).unwrap().keep, vec![true, true]);
    }
}
