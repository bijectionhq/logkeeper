//! The contract's acceptance rules as pure functions over scalars (`IDEAL.md`
//! §0, SPEC §1 and §3.2): checkpoint acceptance, the drop rule, the roll rule
//! and the masking binding. [`crate::next::log::Checkpoint::verify_evidence`],
//! [`crate::next::log::FenceCertificate::admits_for`],
//! [`crate::next::log::drop_admitted`], [`crate::segment_keys::roll_due`] and
//! [`crate::next::Record::masking_matches_sealed`] decide through them, so each
//! law names one function a Verus spec states pre- and postconditions over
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
    fn the_drop_end_prefers_the_recorded_end() {
        assert_eq!(drop_end(Some(3), Some(5), 9), 3);
        assert_eq!(drop_end(None, Some(5), 9), 5);
        assert_eq!(drop_end(None, None, 9), 9);
    }
}
