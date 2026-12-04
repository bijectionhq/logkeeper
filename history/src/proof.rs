//! History proofs (`IDEAL.md` §0.2, Design Partner Ruling 1): a record is in a
//! database's history, checked against its current head.
//!
//! - **Anchor:** the newest [`Checkpoint`] reachable from the head (for
//!   [`Anchor::Root`]), or a segment reachable along the head's predecessor
//!   walk (for [`Anchor::Segment`]).
//! - **Own records (`segment.db.same_database(db)`: same cell and database
//!   id; the pool is placement, so a moved database's records stay its
//!   own):** the chain steps extend from `position` through `seal` to the
//!   anchor's `(through, chain)` (crossing segments of `db` via
//!   [`Step::Genesis`]).
//! - **Inherited records (another database id, Ruling 1):** a fork child starts
//!   a fresh chain seeded by `fork_chain(parent, cap)`. The cap is only a read
//!   filter, so inherited records are proved directly through the parent
//!   checkpoint with `position <= cap`, descending only across fork boundaries
//!   up to [`D_FORK`] = 8.

use logkeeper_contract::{
    BatchSeal, Checkpoint, DbRef, Digest32, DurablePoint, FenceCertificate, Head, IdentityVerifier,
    LogError, Lsn, Predecessor, Record, RootBasis, RootFetch, SegmentGenesis, SegmentId, SegmentRef,
    leaf_digest,
};

mod codec;
mod verify;

/// The tag of [`InclusionProof::bytes`] (bumped when the record's masking
/// bit moved into its sealed bytes: the bit is no longer encoded apart).
pub const PROOF_TAG: &[u8] = b"logkeeper/proof/v13\0";

/// Most chain steps or walk entries one proof may carry.
pub const MAX_PROOF_ITEMS: usize = 1 << 20;

/// Most fork boundaries a proof may descend (`D_fork`).
pub const D_FORK: usize = 8;


/// A record's leaf digest: plain `SHA-256` over the sealed record bytes
/// `masking u8 ‖ nonce ‖ ct ‖ tag` (`ciphertext_leaf(&record.bytes)`).
pub fn record_digest(record: &Record) -> Digest32 {
    leaf_digest(record)
}

/// One step of a chain after the proven record (within one database).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// The next record's leaf digest: `chain(q) = SHA-256(chain(q - 1) ‖ leaf)`.
    Leaf(Digest32),
    /// The next segment of the same database, whose predecessor ends at the
    /// current position with the current chain digest. The chain continues at
    /// `chain_base(id)`.
    Genesis(Box<SegmentGenesis>),
}

/// What makes the record's segment part of the current history.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    /// The walk from a Hot head reaches the record's segment.
    Segment,
    /// Anchored on the newest verified checkpoint / root reachable from the head.
    Root,
}

/// A record's inclusion proof (format `logkeeper/proof/v13`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InclusionProof {
    pub position: Lsn,
    /// Ciphertext record as stored on keepers (leaf = SHA-256 over ciphertext).
    pub record: Record,
    /// Genesis of the segment `S` holding the record.
    pub segment: SegmentGenesis,
    /// `S`'s chain digest at `position - 1`.
    pub before: Digest32,
    /// Chain steps from `position` to `seal.last` and (for `Anchor::Root`) on
    /// to the anchor's `(through, chain)`.
    pub steps: Vec<Step>,
    /// `S`'s writer's batch seal (`SignKind::Batch`) covering `position`.
    pub seal: BatchSeal,
    /// Geneses walked from the head (or from a checkpoint's `SegmentHeader`
    /// down to a fork boundary when descending across a woken-and-parked fork
    /// child).
    pub walk: Vec<SegmentGenesis>,
    pub anchor: Anchor,
    /// Optional quorum fence certificate of `S` for a record of the head's own
    /// segment above `seal.commit` once `S` is fenced.
    pub fence: Option<FenceCertificate>,
}

/// Why a proof was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofError {
    Encoding,
    Genesis,
    Seal,
    Chain,
    Unreachable,
    BeyondEnd,
    Uncommitted,
    Basis,
    Fence,
    NoAnchor,
    ForkParent,
    RootUnavailable,
    HistoryWindow,
    Masking,
}

impl std::fmt::Display for ProofError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Encoding => "malformed proof encoding",
            Self::Genesis => "a genesis of another database, or malformed",
            Self::Seal => "the batch seal does not verify under the segment's key",
            Self::Chain => "the chain does not reach the anchor's digest",
            Self::Unreachable => "the segment is not reachable from the head",
            Self::BeyondEnd => "the record is past its segment's recorded end or fork cap",
            Self::Uncommitted => "the record is not shown committed",
            Self::Basis => "a root's basis or checkpoint does not hold",
            Self::Fence => "a recorded end's fence certificate does not hold",
            Self::NoAnchor => "the head has no anchor for this proof",
            Self::ForkParent => "a fork's parent checkpoint does not match or exceeds D_FORK",
            Self::RootUnavailable => "a checkpoint's root object is unavailable",
            Self::HistoryWindow => "the record is below the caller's minimum position",
            Self::Masking => "the record's masking bit is not its sealed bytes' leading byte",
        })
    }
}

impl std::error::Error for ProofError {}

/// What a valid proof established.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Verified {
    pub position: Lsn,
    pub segment: SegmentId,
    pub anchor: Anchor,
}

/// The leaf steps of `records`, in order.
pub fn leaf_steps<'a>(records: impl IntoIterator<Item = &'a Record>) -> Vec<Step> {
    records
        .into_iter()
        .map(|record| Step::Leaf(leaf_digest(record)))
        .collect()
}

/// A verified root/checkpoint anchor for one database.
struct RootAnchor {
    db: DbRef,
    through: Lsn,
    chain: Digest32,
    basis: RootBasis,
}

fn map_checkpoint_err(err: impl Into<LogError>, fork: bool) -> ProofError {
    match err.into() {
        LogError::RootUnavailable => ProofError::RootUnavailable,
        LogError::InvalidFence => ProofError::Fence,
        LogError::ForkParent => ProofError::ForkParent,
        _ if fork => ProofError::ForkParent,
        _ => ProofError::Basis,
    }
}

fn verify_checkpoint_anchor(
    cp: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
    fork: bool,
) -> Result<RootAnchor, ProofError> {
    let fetched = cp
        .verify(verifier, roots)
        .map_err(|e| map_checkpoint_err(e, fork))?;
    Ok(RootAnchor {
        db: cp.db.clone(),
        through: cp.through,
        chain: cp.chain,
        basis: fetched.basis,
    })
}

/// Walks `walk` starting from `start` (a genesis whose id is already
/// authenticated) along `Predecessor::Segment` links, checking every link's
/// quorum fence certificate, returning the final genesis and its recorded end
/// (or `None` if `walk` was empty).
fn walk_segments<'a>(
    db: &DbRef,
    start: &'a SegmentGenesis,
    walk: &'a [SegmentGenesis],
    verifier: &dyn IdentityVerifier,
) -> Result<(&'a SegmentGenesis, Option<Lsn>), ProofError> {
    let mut current = start;
    let mut end = None;
    for genesis in walk {
        let Predecessor::Segment {
            id,
            base,
            end: e,
            chain,
            fence,
            ..
        } = &current.predecessor
        else {
            return Err(ProofError::Unreachable);
        };
        if genesis.id() != *id || genesis.base != *base {
            return Err(ProofError::Unreachable);
        }
        if !genesis.db.same_database(db) {
            return Err(ProofError::Genesis);
        }
        fenced(fence, genesis, *e, chain, verifier)?;
        end = Some(*e);
        current = genesis;
    }
    Ok((current, end))
}

/// Descends from `start` across fork boundaries (bounded by `D_FORK`) until
/// reaching an anchor belonging to `target_db`.
///
/// If a database woke and parked after forking (so its newest root has
/// `RootBasis::Checkpoint(cp)` rather than `RootBasis::Fork`), `walk_cursor`
/// supplies the geneses from `cp.genesis()` down to its `Predecessor::Root`
/// carrying `RootBasis::Fork`.
fn descend_forks(
    start: RootAnchor,
    target_db: &DbRef,
    position: Lsn,
    walk: &[SegmentGenesis],
    walk_pos: &mut usize,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<RootAnchor, ProofError> {
    let mut current = start;
    let mut forks = 0usize;
    while !current.db.same_database(target_db) {
        match current.basis {
            RootBasis::Fork { parent, cap } => {
                if position > cap {
                    return Err(ProofError::BeyondEnd);
                }
                forks += 1;
                if forks > D_FORK {
                    return Err(ProofError::ForkParent);
                }
                current = verify_checkpoint_anchor(&parent, verifier, roots, true)?;
            }
            RootBasis::Lost {
                durable: DurablePoint::Fork { parent, cap },
                ..
            } => {
                if position > cap {
                    return Err(ProofError::BeyondEnd);
                }
                forks += 1;
                if forks > D_FORK {
                    return Err(ProofError::ForkParent);
                }
                current = verify_checkpoint_anchor(&parent, verifier, roots, true)?;
            }
            RootBasis::Reroot { prev, .. } => {
                if position > prev.through {
                    return Err(ProofError::Genesis);
                }
                current = verify_checkpoint_anchor(&prev, verifier, roots, false)?;
            }
            RootBasis::Checkpoint(cp)
            | RootBasis::Lost {
                durable: DurablePoint::Checkpoint(cp),
                ..
            } => {
                // `current.db` woke after forking and later produced `cp`.
                // Consume geneses from `walk` starting at `cp.genesis().id()`
                // until we reach a `Predecessor::Root` or `Predecessor::Checkpoint`.
                let first = walk.get(*walk_pos).ok_or(ProofError::Unreachable)?;
                if !first.db.same_database(&current.db) || first.id() != cp.genesis().id() {
                    return Err(ProofError::Unreachable);
                }
                *walk_pos += 1;
                let mut cur_gen = first;
                loop {
                    match &cur_gen.predecessor {
                        Predecessor::Segment {
                            id,
                            base,
                            end,
                            chain,
                            fence,
                            ..
                        } => {
                            let next_gen = walk.get(*walk_pos).ok_or(ProofError::Unreachable)?;
                            if next_gen.id() != *id
                                || next_gen.base != *base
                                || !next_gen.db.same_database(&current.db)
                            {
                                return Err(ProofError::Unreachable);
                            }
                            fenced(fence, next_gen, *end, chain, verifier)?;
                            *walk_pos += 1;
                            cur_gen = next_gen;
                        }
                        Predecessor::Checkpoint(older) => {
                            current = verify_checkpoint_anchor(older, verifier, roots, false)?;
                            break;
                        }
                        Predecessor::Root {
                            through,
                            chain,
                            basis,
                            ..
                        } => {
                            current = RootAnchor {
                                db: current.db.clone(),
                                through: *through,
                                chain: *chain,
                                basis: basis.clone(),
                            };
                            break;
                        }
                        Predecessor::Empty => return Err(ProofError::Genesis),
                    }
                }
            }
            RootBasis::Empty
            | RootBasis::Lost {
                durable: DurablePoint::Empty,
                ..
            } => return Err(ProofError::Genesis),
        }
    }
    Ok(current)
}

impl InclusionProof {
    fn resolve_anchor(
        &self,
        db: &DbRef,
        head: &Head,
        segment: SegmentId,
        verifier: &dyn IdentityVerifier,
        roots: &dyn RootFetch,
    ) -> Result<(Option<Lsn>, Option<RootAnchor>, usize), ProofError> {
        let top = match head {
            Head::Hot { genesis, .. } => genesis,
            Head::Cold {
                through,
                chain,
                basis,
                ..
            } => {
                if self.anchor == Anchor::Segment {
                    return Err(ProofError::Unreachable);
                }
                head.check_basis(db, verifier, Some(roots))
                    .map_err(|e| map_checkpoint_err(e, matches!(basis, RootBasis::Fork { .. })))?;
                return Ok((
                    None,
                    Some(RootAnchor {
                        db: db.clone(),
                        through: *through,
                        chain: *chain,
                        basis: basis.clone(),
                    }),
                    0,
                ));
            }
            Head::End {
                end,
                root: Some(_),
                chain,
                basis,
                ..
            } => {
                if self.anchor == Anchor::Segment {
                    return Err(ProofError::Unreachable);
                }
                head.check_basis(db, verifier, Some(roots))
                    .map_err(|e| map_checkpoint_err(e, matches!(basis, RootBasis::Fork { .. })))?;
                return Ok((
                    None,
                    Some(RootAnchor {
                        db: db.clone(),
                        through: *end,
                        chain: *chain,
                        basis: basis.clone(),
                    }),
                    0,
                ));
            }
            Head::End { root: None, .. } => return Err(ProofError::NoAnchor),
        };
        if !top.db.same_database(db) {
            return Err(ProofError::Genesis);
        }
        // For Hot heads, walk `self.walk` along `Predecessor::Segment` links of `db`
        // (stopping when a link does not match, in case trailing entries belong to
        // fork descent below a parked child).
        let mut walk_count = 0;
        if self.anchor == Anchor::Segment {
            walk_count = self.walk.len();
        } else {
            // Walk only as many entries as continue `db`'s `Predecessor::Segment` chain.
            let mut cursor = top;
            while let Some(next) = self.walk.get(walk_count) {
                let Predecessor::Segment { id, .. } = &cursor.predecessor else {
                    break;
                };
                if !next.db.same_database(db) || next.id() != *id {
                    break;
                }
                walk_count += 1;
                cursor = next;
            }
        }
        let (current, end) = walk_segments(db, top, &self.walk[..walk_count], verifier)?;
        match self.anchor {
            Anchor::Segment => {
                if current.id() == segment {
                    Ok((end, None, walk_count))
                } else {
                    Err(ProofError::Unreachable)
                }
            }
            Anchor::Root => match &current.predecessor {
                Predecessor::Checkpoint(cp) => {
                    if !cp.db.same_database(db) {
                        return Err(ProofError::Basis);
                    }
                    let anchor = verify_checkpoint_anchor(cp, verifier, roots, false)?;
                    Ok((None, Some(anchor), walk_count))
                }
                Predecessor::Segment {
                    checkpoint: Some(cp),
                    ..
                } => {
                    if !cp.db.same_database(db) {
                        return Err(ProofError::Basis);
                    }
                    let anchor = verify_checkpoint_anchor(cp, verifier, roots, false)?;
                    Ok((None, Some(anchor), walk_count))
                }
                Predecessor::Root {
                    through,
                    chain,
                    basis,
                    ..
                } => {
                    let last_masking = match basis {
                        RootBasis::Fork { parent, cap } => parent.last_masking.min(*cap),
                        RootBasis::Checkpoint(cp) => cp.last_masking,
                        RootBasis::Reroot { prev, .. } => prev.last_masking,
                        RootBasis::Lost {
                            durable: DurablePoint::Checkpoint(cp),
                            ..
                        } => cp.last_masking,
                        RootBasis::Lost {
                            durable: DurablePoint::Fork { parent, cap },
                            ..
                        } => parent.last_masking.min(*cap),
                        RootBasis::Empty
                        | RootBasis::Lost {
                            durable: DurablePoint::Empty,
                            ..
                        } => Lsn(0),
                    };
                    basis
                        .check(
                            db,
                            *through,
                            chain,
                            last_masking,
                            None,
                            verifier,
                            Some(roots),
                        )
                        .map_err(|e| {
                            map_checkpoint_err(e, matches!(basis, RootBasis::Fork { .. }))
                        })?;
                    Ok((
                        None,
                        Some(RootAnchor {
                            db: db.clone(),
                            through: *through,
                            chain: *chain,
                            basis: basis.clone(),
                        }),
                        walk_count,
                    ))
                }
                _ => Err(ProofError::NoAnchor),
            },
        }
    }
}

fn fenced(
    fence: &FenceCertificate,
    genesis: &SegmentGenesis,
    end: Lsn,
    chain: &Digest32,
    verifier: &dyn IdentityVerifier,
) -> Result<(), ProofError> {
    fence
        .admits(&SegmentRef::new(genesis.clone()), end, chain, false, verifier)
        .map_err(|_| ProofError::Fence)
}

#[cfg(test)]
mod tests;
