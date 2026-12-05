use logkeeper_contract::{ColdImage, Cut};
use logkeeper_contract::{
    Checkpoint, DbRef, Digest32, DurablePoint, EndCause, FenceCertificate, Head, IdentityVerifier,
    Lsn, Predecessor, Refusal, RootBasis, RootFetch, SegmentGenesis, SegmentId, SegmentRef,
};

use super::{Anchor, InclusionProof, ProofError};

impl InclusionProof {
    pub(super) fn resolve_anchor(
        &self,
        db: &DbRef,
        head: &Head,
        segment: SegmentId,
        verifier: &dyn IdentityVerifier,
        roots: &dyn RootFetch,
    ) -> Result<(Option<Lsn>, Option<RootAnchor>, usize), ProofError> {
        // Terminal and split ends from Hot anchor at the fenced final
        // segment, capped at the recorded end.
        let mut final_end = None;
        let mut walk_start = 0;
        let top = match head {
            Head::Hot { genesis, .. } => genesis,
            Head::End { end, root: None, cause: EndCause::Split { .. }, .. } => {
                let header = head.split_segment().ok_or(ProofError::NoAnchor)?;
                head.check_basis(db, verifier, None)
                    .map_err(|error| map_checkpoint_err(error, false))?;
                final_end = Some(*end);
                if header.id() == segment {
                    &self.segment
                } else {
                    let top = self.walk.first().ok_or(ProofError::Unreachable)?;
                    if top.id() != header.id() || !top.well_formed() {
                        return Err(ProofError::Genesis);
                    }
                    walk_start = 1;
                    top
                }
            }
            Head::End {
                end,
                cause:
                    EndCause::Terminal {
                        last: Some(last), ..
                    },
                ..
            } => {
                final_end = Some(*end);
                &**last
            }
            Head::Cold(ColdImage {
                basis,
                cut: Cut { through, chain, .. },
                ..
            })
            | Head::End {
                end: through,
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
                        through: *through,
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
        let mut walk_count = walk_start;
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
        let (current, end) = walk_segments(db, top, &self.walk[walk_start..walk_count], verifier)?;
        let end = end.or(final_end);
        match self.anchor {
            Anchor::Segment => {
                if current.id() == segment {
                    Ok((end, None, walk_count))
                } else {
                    Err(ProofError::Unreachable)
                }
            }
            Anchor::Root => {
                let anchor = root_from_predecessor(db, &current.predecessor, verifier, roots)?;
                Ok((None, Some(anchor), walk_count))
            }
        }
    }
}

fn root_from_predecessor(
    db: &DbRef,
    predecessor: &Predecessor,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<RootAnchor, ProofError> {
    match predecessor {
        Predecessor::Checkpoint(cp) => {
            if !cp.db.same_database(db) {
                return Err(ProofError::Basis);
            }
            verify_checkpoint_anchor(cp, verifier, roots, false)
        }
        Predecessor::Segment {
            checkpoint: Some(cp),
            ..
        } => {
            if !cp.db.same_database(db) {
                return Err(ProofError::Basis);
            }
            verify_checkpoint_anchor(cp, verifier, roots, false)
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
                .map_err(|e| map_checkpoint_err(e, matches!(basis, RootBasis::Fork { .. })))?;
            Ok(RootAnchor {
                db: db.clone(),
                through: *through,
                chain: *chain,
                basis: basis.clone(),
            })
        }
        _ => Err(ProofError::NoAnchor),
    }
}

/// A verified root/checkpoint anchor for one database.
pub(super) struct RootAnchor {
    pub(super) db: DbRef,
    pub(super) through: Lsn,
    pub(super) chain: Digest32,
    basis: RootBasis,
}

pub(super) fn map_checkpoint_err(err: impl Into<Refusal>, fork: bool) -> ProofError {
    match err.into() {
        Refusal::RootUnavailable => ProofError::RootUnavailable,
        Refusal::InvalidFence => ProofError::Fence,
        Refusal::ForkParent => ProofError::ForkParent,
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
    let basis = match fetched.basis {
        // A fork discovered after fetching a checkpoint needs a walk from
        // its authenticated segment header to the fork's genesis.
        RootBasis::Fork { .. }
        | RootBasis::Lost {
            durable: DurablePoint::Fork { .. },
            ..
        } => RootBasis::Checkpoint(Box::new(cp.clone())),
        basis => basis,
    };
    Ok(RootAnchor {
        db: cp.db.clone(),
        through: cp.through,
        chain: cp.chain,
        basis,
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

/// Descends from `start` across fork boundaries until reaching an anchor
/// belonging to `target_db`. The start can carry a fork directly. Each later
/// fork is reached by consuming geneses from `walk`.
///
/// If a database woke and parked after forking (so its newest root has
/// `RootBasis::Checkpoint(cp)` rather than `RootBasis::Fork`), `walk`
/// supplies the geneses from `cp.genesis()` down to its `Predecessor::Root`
/// carrying `RootBasis::Fork`.
pub(super) fn descend_forks(
    start: RootAnchor,
    target_db: &DbRef,
    position: Lsn,
    walk: &[SegmentGenesis],
    walk_pos: &mut usize,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<RootAnchor, ProofError> {
    let mut current = start;
    while !current.db.same_database(target_db) {
        match current.basis {
            RootBasis::Fork { parent, cap }
            | RootBasis::Lost {
                durable: DurablePoint::Fork { parent, cap },
                ..
            } => {
                if position > cap {
                    return Err(ProofError::BeyondEnd);
                }
                current = verify_checkpoint_anchor(&parent, verifier, roots, true)?;
            }
            RootBasis::Reroot { prev, .. } => {
                if !prev.db.same_database(&current.db) || position > prev.through {
                    return Err(ProofError::Genesis);
                }
                current = verify_checkpoint_anchor(&prev, verifier, roots, false)?;
            }
            RootBasis::Checkpoint(cp)
            | RootBasis::Lost {
                durable: DurablePoint::Checkpoint(cp),
                ..
            } => {
                current =
                    walk_checkpoint_predecessors(&current.db, &cp, walk, walk_pos, verifier, roots)?;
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

fn walk_checkpoint_predecessors(
    db: &DbRef,
    cp: &Checkpoint,
    walk: &[SegmentGenesis],
    walk_pos: &mut usize,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<RootAnchor, ProofError> {
    // `db` woke after forking and later produced `cp`.
    // Consume geneses from `walk` starting at `cp.genesis().id()`
    // until we reach a `Predecessor::Root` or `Predecessor::Checkpoint`.
    let first = walk.get(*walk_pos).ok_or(ProofError::Unreachable)?;
    if !first.db.same_database(db) || first.id() != cp.genesis().id() {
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
                    || !next_gen.db.same_database(db)
                {
                    return Err(ProofError::Unreachable);
                }
                fenced(fence, next_gen, *end, chain, verifier)?;
                *walk_pos += 1;
                cur_gen = next_gen;
            }
            Predecessor::Checkpoint(older) => {
                if !older.db.same_database(db) {
                    return Err(ProofError::Unreachable);
                }
                return verify_checkpoint_anchor(older, verifier, roots, false);
            }
            Predecessor::Root {
                through,
                chain,
                basis,
                ..
            } => {
                return Ok(RootAnchor {
                    db: db.clone(),
                    through: *through,
                    chain: *chain,
                    basis: basis.clone(),
                });
            }
            Predecessor::Empty => return Err(ProofError::Genesis),
        }
    }
}

pub(super) fn fenced(
    fence: &FenceCertificate,
    genesis: &SegmentGenesis,
    end: Lsn,
    chain: &Digest32,
    verifier: &dyn IdentityVerifier,
) -> Result<(), ProofError> {
    fence
        .admits(&SegmentRef::new(genesis.clone()), end, chain, logkeeper_contract::Admit::Fenced, verifier)
        .map_err(|_| ProofError::Fence)
}
