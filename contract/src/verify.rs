//! The acceptance checks that read across the vocabulary and answer with a
//! [`LogError`]: a checkpoint built from a segment and verified against its
//! fetched root, a fence certificate's admission, a basis's check and fold,
//! and a head's basis check.
//!
//! `LogError` names `Head`, which names every type below it, so these checks
//! sit above all of them: each is an `impl` of the type it checks, kept here
//! so the module graph has no cycle (CRATE-GRAPH R8b).

use crate::basis::{DurablePoint, FetchedRoot, RootBasis, RootFetch};
use crate::checkpoint::{Checkpoint, CheckpointError, CheckpointEvidence, fork_chain, root_digest};
use crate::error::{LogError, LogResult};
use crate::genesis::SegmentRef;
use crate::head::Head;
use crate::identity::{DbRef, IdentityVerifier, Member};
use crate::segment::{
    BatchSeal, Digest32, EMPTY_CHAIN, FenceCertificate, Lsn, QUORUM, SegmentHeader, SegmentId,
    chain_base, chain_fold_leaves,
};
use logkeeper_law as law;

fn check_checkpoint(
    cp: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: Option<&dyn RootFetch>,
    fork_error: bool,
) -> LogResult<()> {
    let result = match fetch {
        Some(fetch) => cp.verify(verifier, fetch).map(|_| ()),
        None => cp.verify_evidence(verifier),
    };
    result.map_err(|e| match (fork_error, e) {
        (true, CheckpointError::RootMismatch) => LogError::ForkParent,
        (_, e) => e.into(),
    })
}

impl Checkpoint {
    /// Constructs a `Sealed` checkpoint from a fenced segment.
    pub fn sealed(
        segment: &SegmentRef,
        through: Lsn,
        chain: Digest32,
        root: Digest32,
        last_masking: Lsn,
        fence_certificate: FenceCertificate,
    ) -> Self {
        Self {
            db: segment.genesis.db.clone(),
            through,
            chain,
            root,
            last_masking,
            evidence: CheckpointEvidence::Sealed {
                genesis: segment.genesis.header(),
                fence_certificate,
            },
        }
    }

    /// Constructs a `Committed` checkpoint from a writer's `SignKind::Checkpoint` seal.
    pub fn committed(
        segment: &SegmentRef,
        through: Lsn,
        chain: Digest32,
        root: Digest32,
        last_masking: Lsn,
        batch_seal: BatchSeal,
    ) -> Self {
        Self {
            db: segment.genesis.db.clone(),
            through,
            chain,
            root,
            last_masking,
            evidence: CheckpointEvidence::Committed {
                genesis: segment.genesis.header(),
                batch_seal,
            },
        }
    }

    /// Constructs a `Committed` checkpoint from a segment's header and a seal
    /// its writer produced earlier — typically [`LogApi::committed_seal`],
    /// captured by the caller with a pending cut while that writer was alive.
    /// Anyone holding the header (e.g. a successor writer after failover,
    /// from the predecessor walk) can build it; it verifies under
    /// [`Self::verify`] iff `seal.last == through`, `seal.chain == chain`,
    /// `seal.commit >= through`, and the seal verifies under
    /// `header.segment_key`. Same as [`Self::committed`] with
    /// `segment.genesis.header()`.
    pub fn committed_from(
        header: SegmentHeader,
        through: Lsn,
        chain: Digest32,
        root: Digest32,
        last_masking: Lsn,
        seal: BatchSeal,
    ) -> Self {
        Self {
            db: header.db.clone(),
            through,
            chain,
            root,
            last_masking,
            evidence: CheckpointEvidence::Committed {
                genesis: header,
                batch_seal: seal,
            },
        }
    }

    /// The single checkpoint check (`IDEAL.md` §0.2):
    /// 1. verifies the signature under `genesis.segment_key` (`SignKind::Checkpoint`)
    ///    or the quorum fence certificate, and `genesis.db == self.db`;
    /// 2. fetches `self.root` via `fetch` (`RootUnavailable` if absent) and checks
    ///    that its `db`, digest, `through`, and `chain` match (`RootMismatch` otherwise).
    pub fn verify(
        &self,
        verifier: &dyn IdentityVerifier,
        fetch: &dyn RootFetch,
    ) -> Result<FetchedRoot, CheckpointError> {
        self.verify_evidence(verifier)?;
        let fetched = fetch
            .fetch_root(&self.db, &self.root)
            .ok_or(CheckpointError::RootUnavailable)?;
        if fetched.db == self.db
            && root_digest(&fetched.bytes) == self.root
            && fetched.through == self.through
            && fetched.chain == self.chain
        {
            Ok(fetched)
        } else {
            Err(CheckpointError::RootMismatch)
        }
    }
}

impl FenceCertificate {
    pub fn check(
        &self,
        segment: &SegmentRef,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<(Lsn, Digest32, bool)> {
        self.check_for(
            segment.id,
            segment.genesis.predecessor_end(),
            &segment.genesis.members,
            verifier,
        )
    }

    pub fn check_for(
        &self,
        id: SegmentId,
        predecessor_end: Lsn,
        members: &[Member],
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<(Lsn, Digest32, bool)> {
        let base_chain = chain_base(id);
        let members: Vec<u128> = members.iter().map(|m| m.keeper.0).collect();
        let keepers: Vec<u128> = self.replies.iter().map(|r| r.keeper.0).collect();
        let accepted: Vec<u64> = self.replies.iter().map(|r| r.accepted.0).collect();
        let chains: Vec<Digest32> = self.replies.iter().map(|r| r.chain).collect();
        let verified: Vec<bool> = self
            .replies
            .iter()
            .map(|r| r.verifies(id, verifier))
            .collect();
        let end = law::fence_end(
            &members,
            &keepers,
            &accepted,
            &chains,
            &verified,
            predecessor_end.0,
            &base_chain,
            QUORUM,
        )
        .ok_or(LogError::InvalidFence)?;
        let chain = end.at.map_or(base_chain, |k| self.replies[k].chain);
        Ok((Lsn(end.end), chain, end.quorum))
    }

    pub fn admits(
        &self,
        segment: &SegmentRef,
        end: Lsn,
        chain: &Digest32,
        lost: bool,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<()> {
        self.admits_for(
            segment.id,
            segment.genesis.predecessor_end(),
            &segment.genesis.members,
            end,
            chain,
            lost,
            verifier,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn admits_for(
        &self,
        id: SegmentId,
        predecessor_end: Lsn,
        members: &[Member],
        end: Lsn,
        chain: &Digest32,
        lost: bool,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<()> {
        let (max, at, quorum) = self.check_for(id, predecessor_end, members, verifier)?;
        let ok = law::certificate_admits(
            lost,
            quorum,
            end.0,
            max.0,
            *chain == at,
            predecessor_end.0,
            lost && *chain == chain_base(id),
        );
        if ok {
            Ok(())
        } else {
            Err(LogError::InvalidFence)
        }
    }
}

impl RootBasis {
    /// Checks that this basis admits `(db, through, chain, last_masking)` and,
    /// when `root` is present, its digest. When `fetch` is `Some`, also runs
    /// [`Checkpoint::verify`] (root fetch); when `None` (keepers at genesis),
    /// runs [`Checkpoint::verify_evidence`].
    #[allow(clippy::too_many_arguments)]
    pub fn check(
        &self,
        db: &DbRef,
        through: Lsn,
        chain: &Digest32,
        last_masking: Lsn,
        root: Option<&[u8]>,
        verifier: &dyn IdentityVerifier,
        fetch: Option<&dyn RootFetch>,
    ) -> LogResult<()> {
        match self {
            RootBasis::Empty => {
                if through.0 == 0 && *chain == EMPTY_CHAIN && last_masking.0 == 0 {
                    Ok(())
                } else {
                    Err(LogError::InvalidBasis)
                }
            }
            RootBasis::Checkpoint(cp) => {
                if !cp.db.same_database(db)
                    || cp.through != through
                    || cp.chain != *chain
                    || cp.last_masking != last_masking
                    || root.is_some_and(|r| !cp.names(r))
                {
                    return Err(LogError::InvalidBasis);
                }
                if root.is_some() {
                    check_checkpoint(cp, verifier, fetch, false)
                } else {
                    check_checkpoint(cp, verifier, None, false)
                }
            }
            RootBasis::Fork { parent, cap } => {
                if *cap > parent.through
                    || through != *cap
                    || *chain != fork_chain(parent, *cap)
                    || last_masking != parent.last_masking.min(*cap)
                {
                    return Err(LogError::InvalidBasis);
                }
                check_checkpoint(parent, verifier, fetch, true)
            }
            RootBasis::Reroot { prev, leaves } => {
                if !prev.db.same_database(db) || leaves.is_empty() {
                    return Err(LogError::InvalidBasis);
                }
                let folded = u64::try_from(leaves.len()).ok();
                if folded.and_then(|n| prev.through.0.checked_add(n)) != Some(through.0)
                    || chain_fold_leaves(prev.chain, leaves) != *chain
                    || last_masking < prev.last_masking
                    || last_masking > through
                {
                    return Err(LogError::InvalidBasis);
                }
                check_checkpoint(prev, verifier, fetch, false)
            }
            RootBasis::Lost { durable, evidence } => {
                if !evidence.has_quorum_loss() {
                    return Err(LogError::UnprovenLoss);
                }
                match durable {
                    DurablePoint::Empty => {
                        if through.0 == 0 && *chain == EMPTY_CHAIN && last_masking.0 == 0 {
                            Ok(())
                        } else {
                            Err(LogError::InvalidBasis)
                        }
                    }
                    DurablePoint::Fork { parent, cap } => {
                        if *cap > parent.through
                            || through != *cap
                            || *chain != fork_chain(parent, *cap)
                            || last_masking != parent.last_masking.min(*cap)
                        {
                            return Err(LogError::InvalidBasis);
                        }
                        check_checkpoint(parent, verifier, fetch, true)
                    }
                    DurablePoint::Checkpoint(cp) => {
                        if !cp.db.same_database(db)
                            || cp.through != through
                            || cp.chain != *chain
                            || cp.last_masking != last_masking
                            || root.is_some_and(|r| !cp.names(r))
                        {
                            return Err(LogError::InvalidBasis);
                        }
                        check_checkpoint(cp, verifier, fetch, false)
                    }
                }
            }
        }
    }

    /// Builds a `Reroot` basis for a `Cold -> Cold` transition folding `leaves`
    /// onto `prev_basis`. Collapses chained re-roots onto the same `prev`
    /// checkpoint. Refuses `Empty` or `Fork` (no checkpoint of this database yet).
    pub fn fold(
        prev_through: Lsn,
        prev_chain: Digest32,
        prev_basis: &RootBasis,
        through: Lsn,
        chain: Digest32,
        leaves: Vec<Digest32>,
    ) -> LogResult<Self> {
        if through <= prev_through {
            return Err(LogError::StaleRoot {
                through: prev_through,
            });
        }
        if u64::try_from(leaves.len()).ok() != Some(through.0 - prev_through.0) {
            return Err(LogError::InvalidBasis);
        }
        let folded = chain_fold_leaves(prev_chain, &leaves);
        if folded != chain {
            return Err(LogError::ChainMismatch { chain: folded });
        }
        let (prev, mut all_leaves) = match prev_basis {
            RootBasis::Checkpoint(cp) => (cp.clone(), Vec::new()),
            RootBasis::Reroot {
                prev,
                leaves: prior,
            } => (prev.clone(), prior.clone()),
            RootBasis::Lost {
                durable: DurablePoint::Checkpoint(cp),
                ..
            } => (cp.clone(), Vec::new()),
            RootBasis::Empty | RootBasis::Fork { .. } | RootBasis::Lost { .. } => {
                return Err(LogError::InvalidBasis);
            }
        };
        all_leaves.extend(leaves);
        Ok(RootBasis::Reroot {
            prev,
            leaves: all_leaves,
        })
    }
}

impl Head {
    /// Verifies a `Cold` or `End` head's basis against `db`, `through`/`end`,
    /// `chain`, `last_masking`, `root`, and `lost`.
    pub fn check_basis(
        &self,
        db: &DbRef,
        verifier: &dyn IdentityVerifier,
        fetch: Option<&dyn RootFetch>,
    ) -> LogResult<()> {
        match self {
            Head::Hot { .. } => Ok(()),
            Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking,
            } => basis.check(
                db,
                *through,
                chain,
                *last_masking,
                Some(root),
                verifier,
                fetch,
            ),
            Head::End {
                end,
                root,
                chain,
                basis,
                lost,
                last_masking,
                ..
            } => {
                if *lost != basis.is_lost() {
                    return Err(LogError::UnprovenLoss);
                }
                if matches!(
                    basis,
                    RootBasis::Lost {
                        durable: DurablePoint::Checkpoint(_),
                        ..
                    }
                ) && root.is_none()
                {
                    return Err(LogError::InvalidBasis);
                }
                basis.check(
                    db,
                    *end,
                    chain,
                    *last_masking,
                    root.as_deref(),
                    verifier,
                    fetch,
                )
            }
        }
    }
}
