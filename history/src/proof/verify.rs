use std::sync::atomic::{AtomicUsize, Ordering};

use logkeeper_contract::{
    BatchSeal, DbRef, Digest32, DurablePoint, FetchedRoot, Head, IdentityVerifier, Lsn, NoRoots,
    Predecessor, RootBasis, RootFetch, SegmentGenesis, SegmentId, SegmentRef, SignKind, chain_base,
    leaf_digest, verify_signature,
};
use sha2::{Digest as _, Sha256};

use super::anchor::{descend_forks, fenced, map_checkpoint_err};
use super::{InclusionProof, MAX_PROOF_ITEMS, ProofError, Step, Verified};

impl InclusionProof {
    /// Checks the proof against `head` with `NoRoots` and minimum position `0`.
    pub fn verify(
        &self,
        db: &DbRef,
        head: &Head,
        verifier: &dyn IdentityVerifier,
    ) -> Result<Verified, ProofError> {
        self.verify_with(db, head, verifier, &NoRoots, Lsn(0))
    }

    /// Checks the proof against `head`, fetching checkpoint roots through
    /// `roots` and refusing any record below `min_position` (`HistoryWindow`).
    /// The budget is `2 + 2 * walk.len() + steps.len()` root fetches, using
    /// the item counts in the proof encoding. Exceeding it returns `RootFetchBudget`.
    pub fn verify_with(
        &self,
        db: &DbRef,
        head: &Head,
        verifier: &dyn IdentityVerifier,
        roots: &dyn RootFetch,
        min_position: Lsn,
    ) -> Result<Verified, ProofError> {
        if self.walk.len() > MAX_PROOF_ITEMS || self.steps.len() > MAX_PROOF_ITEMS {
            return Err(ProofError::Encoding);
        }
        let segment = check_record_seal(self, min_position)?;
        let roots = BudgetedRoots {
            source: roots,
            // Head anchor and its first parent, up to two checkpoint checks
            // per encoded walk entry, and one per encoded chain step.
            limit: 2 + 2 * self.walk.len() + self.steps.len(),
            attempts: AtomicUsize::new(0),
        };
        let result = check_anchor(self, db, head, segment, verifier, &roots)
            .and_then(|target| walk_steps(self, segment, target, verifier, &roots));
        if roots.attempts.load(Ordering::Relaxed) > roots.limit {
            return Err(ProofError::RootFetchBudget);
        }
        result?;
        Ok(Verified {
            position: self.position,
            segment,
            anchor: self.anchor,
        })
    }
}

struct BudgetedRoots<'a> {
    source: &'a dyn RootFetch,
    limit: usize,
    attempts: AtomicUsize,
}

impl RootFetch for BudgetedRoots<'_> {
    fn fetch_root(&self, db: &DbRef, digest: &Digest32) -> Option<FetchedRoot> {
        if self.attempts.fetch_add(1, Ordering::Relaxed) >= self.limit {
            return None;
        }
        self.source.fetch_root(db, digest)
    }
}

fn check_record_seal(proof: &InclusionProof, min_position: Lsn) -> Result<SegmentId, ProofError> {
    if proof.position < min_position {
        return Err(ProofError::HistoryWindow);
    }
    // The leaf binds the masking bit only as the sealed bytes' leading byte.
    if !proof.record.masking_matches_sealed() {
        return Err(ProofError::Masking);
    }
    let segment = proof.segment.id();
    if !proof.segment.well_formed() {
        return Err(ProofError::Genesis);
    }
    // The writer's batch seal (`SignKind::Batch`) covers the record.
    let payload = proof.seal.payload_of(segment);
    if !verify_signature(
        &proof.segment.segment_key,
        SignKind::Batch,
        &payload,
        &proof.seal.signature.0,
    ) {
        return Err(ProofError::Seal);
    }
    if proof.position < proof.segment.base || proof.seal.last < proof.position {
        return Err(ProofError::Chain);
    }
    if proof.seal.last == proof.position
        && proof.seal.previous_last.0.checked_add(1) == Some(proof.position.0)
        && !proof.seal.matches_plain_commits(std::iter::once(proof.record.plain_commit))
    {
        return Err(ProofError::Seal);
    }
    Ok(segment)
}

fn check_anchor(
    proof: &InclusionProof,
    db: &DbRef,
    head: &Head,
    segment: SegmentId,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<Option<(Lsn, Digest32)>, ProofError> {
    let (end, root_anchor, mut walk_pos) =
        proof.resolve_anchor(db, head, segment, verifier, roots)?;

    let target = match root_anchor {
        None => {
            if !proof.segment.db.same_database(db) {
                return Err(ProofError::Genesis);
            }
            if walk_pos != proof.walk.len() {
                return Err(ProofError::Unreachable);
            }
            None
        }
        Some(anchor) => {
            let anchor = if !proof.segment.db.same_database(&anchor.db) {
                descend_forks(
                    anchor,
                    &proof.segment.db,
                    proof.position,
                    &proof.walk,
                    &mut walk_pos,
                    verifier,
                    roots,
                )?
            } else {
                anchor
            };
            if walk_pos != proof.walk.len() {
                return Err(ProofError::Unreachable);
            }
            if proof.position > anchor.through {
                return Err(ProofError::BeyondEnd);
            }
            Some((anchor.through, anchor.chain))
        }
    };

    if let Some(end) = end
        && proof.position > end
    {
        return Err(ProofError::BeyondEnd);
    }

    // Head's own segment: must be committed (`position <= seal.commit` or quorum fence).
    if end.is_none() && target.is_none() && proof.position > proof.seal.commit {
        let fenced_ok = proof.fence.as_ref().is_some_and(|fence| {
            matches!(
                fence.check(&SegmentRef::new(proof.segment.clone()), verifier),
                Ok((e, _, true)) if proof.position <= e
            )
        });
        if !fenced_ok {
            return Err(ProofError::Uncommitted);
        }
    }
    Ok(target)
}

fn walk_steps(
    proof: &InclusionProof,
    segment: SegmentId,
    target: Option<(Lsn, Digest32)>,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<(), ProofError> {
    // Extend the chain within `proof.segment.db` from `proof.position`
    // through `proof.seal` to `target`.
    let mut chain = step_chain(&proof.before, &leaf_digest(&proof.record));
    let mut at = proof.position;
    let mut current = segment;
    let mut current_genesis = &proof.segment;
    let mut sealed = proof.seal.last == at && proof.seal.chain == chain;
    let mut rooted = target == Some((at, chain));

    for next in &proof.steps {
        match next {
            Step::Leaf(leaf) => {
                at = Lsn(at.0.checked_add(1).ok_or(ProofError::Chain)?);
                chain = step_chain(&chain, leaf);
            }
            Step::Genesis(genesis) => {
                if target.is_none() || !sealed {
                    return Err(ProofError::Chain);
                }
                if !genesis.well_formed() || !genesis.db.same_database(&proof.segment.db) {
                    return Err(ProofError::Genesis);
                }
                let continues = step_continues_chain(
                    &proof.segment.db,
                    &genesis.predecessor,
                    current,
                    current_genesis,
                    (at, chain),
                    verifier,
                    roots,
                )?;
                if !continues {
                    return Err(ProofError::Chain);
                }
                current = genesis.id();
                current_genesis = genesis;
                chain = chain_base(current);
            }
        }
        if current == segment && proof.seal.last == at {
            sealed = proof.seal.chain == chain;
            if !sealed {
                return Err(ProofError::Chain);
            }
        }
        if target == Some((at, chain)) {
            rooted = true;
        }
    }

    if !sealed || (target.is_some() && !rooted) {
        return Err(ProofError::Chain);
    }
    Ok(())
}

fn step_continues_chain(
    db: &DbRef,
    predecessor: &Predecessor,
    current: SegmentId,
    current_genesis: &SegmentGenesis,
    (at, chain): (Lsn, Digest32),
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<bool, ProofError> {
    let continues = match predecessor {
        Predecessor::Segment {
            id,
            base,
            end,
            chain: c,
            fence,
            ..
        } => {
            if *id == current && *base == current_genesis.base && *end == at && *c == chain {
                fenced(fence, current_genesis, *end, c, verifier)?;
                true
            } else {
                false
            }
        }
        Predecessor::Checkpoint(cp) => {
            if cp.db.same_database(db) && cp.through == at && cp.chain == chain {
                cp.verify(verifier, roots)
                    .map_err(|e| map_checkpoint_err(e, false))?;
                true
            } else {
                false
            }
        }
        Predecessor::Root {
            through,
            chain: c,
            basis,
            ..
        } => {
            if *through == at && *c == chain {
                let last_masking = match basis {
                    RootBasis::Checkpoint(cp) => cp.last_masking,
                    RootBasis::Reroot { prev, .. } => prev.last_masking,
                    RootBasis::Fork { parent, cap } => parent.last_masking.min(*cap),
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
                        c,
                        last_masking,
                        None,
                        verifier,
                        Some(roots),
                    )
                    .map_err(|e| map_checkpoint_err(e, false))?;
                true
            } else {
                false
            }
        }
        Predecessor::Empty => false,
    };
    Ok(continues)
}

fn step_chain(chain: &Digest32, leaf: &Digest32) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(chain);
    hasher.update(leaf);
    hasher.finalize().into()
}
