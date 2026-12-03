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

// ---- Drop ------------------------------------------------------------------

/// SPEC §1, guarded drop: a segment ended at `end` (`E(S)`) may be dropped
/// only under a checkpoint whose `through ≥ end`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (through >= end)
))]
pub fn drop_covers(through: u64, end: u64) -> bool {
    through >= end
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
}
