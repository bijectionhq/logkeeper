//! The acceptance checks that read across the vocabulary and answer with a
//! [`Refusal`]: a checkpoint built from a segment and verified against its
//! fetched root, a fence certificate's admission, a basis's check and fold,
//! and a head's basis check.
//!
//! `Refusal` names `Head`, which names every type below it, so these checks
//! sit above all of them: each is an `impl` of the type it checks, kept here
//! so the module graph has no cycle (CRATE-GRAPH R8b).

use bytes::Bytes;

use crate::basis::{DurablePoint, FetchedRoot, RootBasis, RootFetch};
use crate::checkpoint::{Checkpoint, CheckpointError, CheckpointEvidence, fork_chain, root_digest};
use crate::error::{ReadResult, Refusal};
use crate::feed_key::FeedKey;
use crate::genesis::SegmentRef;
use crate::head::{
    Birth, ColdImage, Cut, EndCause, Ending, Head, HeadVersion, MAX_SPLIT_SUCCESSORS, MAX_TERMINAL_MEMO, Next, Versioned,
    distinct_split_successors,
};
use crate::identity::{DbRef, IdentityVerifier, Member};
use crate::segment::{
    Admit, BatchSeal, Digest32, EMPTY_CHAIN, FenceCertificate, Lsn, QUORUM, SegmentHeader, SegmentId,
    chain_base, chain_fold_leaves,
};
use logkeeper_law as law;

impl Birth {
    /// The initial register observation and its permanent feed key.
    pub fn initial_head(self) -> ReadResult<(Versioned<Head>, FeedKey)> {
        let version = HeadVersion(self.after.0.checked_add(1).ok_or(Refusal::Corrupted)?);
        let mut image = self.image;
        image.cut.last_masking = image.cut.last_masking.min(image.cut.through);
        let value = Head::Cold(image);
        Ok((Versioned { value, version, annex: Bytes::new() }, self.feed_key))
    }
}

fn check_checkpoint(
    cp: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: Option<&dyn RootFetch>,
    fork_error: bool,
) -> ReadResult<()> {
    let result = match fetch {
        Some(fetch) => cp.verify(verifier, fetch).map(|_| ()),
        None => cp.verify_evidence(verifier),
    };
    result.map_err(|e| match (fork_error, e) {
        (true, CheckpointError::RootMismatch) => Refusal::ForkParent,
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
    /// its writer produced earlier — typically [`crate::Writer::committed_seal`],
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
    ) -> ReadResult<(Lsn, Digest32, bool)> {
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
    ) -> ReadResult<(Lsn, Digest32, bool)> {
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
        .ok_or(Refusal::InvalidFence)?;
        let chain = end.at.map_or(base_chain, |k| self.replies[k].chain);
        Ok((Lsn(end.end), chain, end.quorum))
    }

    pub fn admits(
        &self,
        segment: &SegmentRef,
        end: Lsn,
        chain: &Digest32,
        admit: Admit,
        verifier: &dyn IdentityVerifier,
    ) -> ReadResult<()> {
        self.admits_for(
            segment.id,
            segment.genesis.predecessor_end(),
            &segment.genesis.members,
            end,
            chain,
            admit,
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
        admit: Admit,
        verifier: &dyn IdentityVerifier,
    ) -> ReadResult<()> {
        let (max, at, quorum) = self.check_for(id, predecessor_end, members, verifier)?;
        let lost = admit == Admit::Lost;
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
            Err(Refusal::InvalidFence)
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
    ) -> ReadResult<()> {
        match self {
            RootBasis::Empty => {
                if through.0 == 0 && *chain == EMPTY_CHAIN && last_masking.0 == 0 {
                    Ok(())
                } else {
                    Err(Refusal::InvalidBasis)
                }
            }
            RootBasis::Checkpoint(cp) => {
                if !cp.db.same_database(db)
                    || cp.through != through
                    || cp.chain != *chain
                    || cp.last_masking != last_masking
                    || root.is_some_and(|r| !cp.names(r))
                {
                    return Err(Refusal::InvalidBasis);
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
                    return Err(Refusal::InvalidBasis);
                }
                check_checkpoint(parent, verifier, fetch, true)
            }
            RootBasis::Reroot { prev, leaves } => {
                if !prev.db.same_database(db) || leaves.is_empty() {
                    return Err(Refusal::InvalidBasis);
                }
                let folded = u64::try_from(leaves.len()).ok();
                if folded.and_then(|n| prev.through.0.checked_add(n)) != Some(through.0)
                    || chain_fold_leaves(prev.chain, leaves) != *chain
                    || last_masking < prev.last_masking
                    || last_masking > through
                {
                    return Err(Refusal::InvalidBasis);
                }
                check_checkpoint(prev, verifier, fetch, false)
            }
            RootBasis::Lost { durable, evidence } => {
                if !evidence.has_quorum_loss() {
                    return Err(Refusal::UnprovenLoss);
                }
                match durable {
                    DurablePoint::Empty => {
                        if through.0 == 0 && *chain == EMPTY_CHAIN && last_masking.0 == 0 {
                            Ok(())
                        } else {
                            Err(Refusal::InvalidBasis)
                        }
                    }
                    DurablePoint::Fork { parent, cap } => {
                        if *cap > parent.through
                            || through != *cap
                            || *chain != fork_chain(parent, *cap)
                            || last_masking != parent.last_masking.min(*cap)
                        {
                            return Err(Refusal::InvalidBasis);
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
                            return Err(Refusal::InvalidBasis);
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
    ) -> ReadResult<Self> {
        if through <= prev_through {
            return Err(Refusal::StaleRoot {
                through: prev_through,
            });
        }
        if u64::try_from(leaves.len()).ok() != Some(through.0 - prev_through.0) {
            return Err(Refusal::InvalidBasis);
        }
        let folded = chain_fold_leaves(prev_chain, &leaves);
        if folded != chain {
            return Err(Refusal::ChainMismatch { chain: folded });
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
                return Err(Refusal::InvalidBasis);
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
    /// `chain`, `last_masking` and `root`. An `End` whose cause is `Lost`
    /// needs a `Lost` basis (`UnprovenLoss` otherwise). A `Lost` basis under
    /// another cause (`Terminal`, `Moved` or `Split` of a cold head born after
    /// a declared loss) is admitted iff its loss evidence verifies, the same
    /// check that admitted the cold head: the basis is a fact about the
    /// database's origin, and ending it does not change that (API-v1 §4.2).
    pub fn check_basis(
        &self,
        db: &DbRef,
        verifier: &dyn IdentityVerifier,
        fetch: Option<&dyn RootFetch>,
    ) -> ReadResult<()> {
        match self {
            Head::Hot { .. } => Ok(()),
            Head::Cold(ColdImage {
                root,
                basis,
                cut: Cut { through, chain, last_masking },
            }) => basis.check(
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
                cause,
                last_masking,
            } => {
                // A `Lost` cause needs a `Lost` basis. The converse is not
                // required: a `Lost` basis under another cause keeps the
                // evidence its cold predecessor carried, and `basis.check`
                // below refuses it as `UnprovenLoss` unless that evidence
                // covers a lost quorum.
                if matches!(cause, EndCause::Lost { .. }) && !basis.is_lost() {
                    return Err(Refusal::UnprovenLoss);
                }
                if matches!(
                    basis,
                    RootBasis::Lost {
                        durable: DurablePoint::Checkpoint(_),
                        ..
                    }
                ) && root.is_none()
                {
                    return Err(Refusal::InvalidBasis);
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

// ---- The law's view (API-v1 §2.2) ------------------------------------------

/// A checkpoint's cut as the law sees it.
fn cut(cp: &Checkpoint) -> law::Cut {
    law::Cut {
        through: cp.through.0,
        chain: cp.chain,
    }
}

impl Head {
    /// The law's view of this head (`logkeeper_law::transition`).
    pub fn shape(&self) -> law::HeadShape {
        match self {
            Head::Hot { .. } => law::HeadShape::Hot,
            Head::Cold(ColdImage { basis, cut: Cut { through, .. }, .. }) => law::HeadShape::Cold {
                through: through.0,
                checkpointed: matches!(
                    basis,
                    RootBasis::Checkpoint(_)
                        | RootBasis::Reroot { .. }
                        | RootBasis::Lost {
                            durable: DurablePoint::Checkpoint(_),
                            ..
                        }
                ),
            },
            Head::End { end, cause, .. } => law::HeadShape::End {
                kind: cause.kind(),
                end: end.0,
            },
        }
    }

    /// `Some(kind)` for an `End` head.
    pub fn end_kind(&self) -> Option<law::EndKind> {
        match self {
            Head::End { cause, .. } => Some(cause.kind()),
            _ => None,
        }
    }
}

impl EndCause {
    /// The law's name for this cause.
    pub fn kind(&self) -> law::EndKind {
        match self {
            EndCause::Moved { .. } => law::EndKind::Moved,
            EndCause::Lost { .. } => law::EndKind::Lost,
            EndCause::Terminal { .. } => law::EndKind::Terminal,
            EndCause::Split { .. } => law::EndKind::Split,
        }
    }
}

impl Next {
    /// The law's view of `next` against `head`:
    /// - `evidence_covers` is `LossEvidence::covers` over a hot head's
    ///   members (`false` for any other head);
    /// - `fold_matches` is `chain_fold_leaves(cold chain, leaves) == chain`
    ///   (`false` for a non-cold head);
    /// - the checkpoint cuts are `(cp.through, cp.chain)`;
    /// - a split projects only its `expected_end`.
    ///
    /// It verifies nothing: a seal verifies every checkpoint before it calls
    /// this (API-v1 §4.1 step 4).
    pub fn shape(&self, head: &Head) -> law::NextShape {
        match self {
            Next::Hot { checkpoint } => law::NextShape::Hot {
                handover: checkpoint.as_ref().map(|cp| cp.through.0),
            },
            Next::Park { through, chain, .. } => law::NextShape::Park {
                cut: law::Cut {
                    through: through.0,
                    chain: *chain,
                },
            },
            Next::Reroot {
                through,
                chain,
                leaves,
                ..
            } => law::NextShape::Reroot {
                through: through.0,
                leaves: u64::try_from(leaves.len()).unwrap_or(u64::MAX),
                fold_matches: match head {
                    Head::Cold(ColdImage { cut: Cut { chain: cold, .. }, .. }) => chain_fold_leaves(*cold, leaves) == *chain,
                    _ => false,
                },
            },
            Next::End(Ending::Moved { checkpoint, .. }) => {
                law::NextShape::End(law::EndingShape::Moved {
                    checkpoint: checkpoint.as_ref().map(cut),
                })
            }
            Next::End(Ending::Lost { evidence, .. }) => {
                law::NextShape::End(law::EndingShape::Lost {
                    evidence_covers: match head {
                        Head::Hot { genesis, .. } => evidence.covers(&genesis.members),
                        _ => false,
                    },
                })
            }
            Next::End(Ending::Terminal { expected_end, .. }) => {
                law::NextShape::End(law::EndingShape::Terminal {
                    expected_end: expected_end.0,
                })
            }
            Next::End(Ending::Split { expected_end, .. }) => {
                law::NextShape::End(law::EndingShape::Split { expected_end: expected_end.0 })
            }
        }
    }
}

impl Ending {
    /// Validates opaque ending metadata before sending a fence.
    /// A split list above the limit returns `TooLarge`. A duplicate or parent identity
    /// returns `InvalidBasis`.
    pub fn check_metadata(&self, parent: &DbRef) -> ReadResult<()> {
        match self {
            Ending::Terminal { memo, .. } if memo.len() > MAX_TERMINAL_MEMO => {
                Err(Refusal::MemoTooLarge { len: memo.len() })
            }
            Ending::Split { successors, .. } => {
                if successors.len() > MAX_SPLIT_SUCCESSORS {
                    return Err(Refusal::TooLarge { max: MAX_SPLIT_SUCCESSORS });
                }
                if !distinct_split_successors(parent, successors) {
                    return Err(Refusal::InvalidBasis);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Whether `head` already records this ending: the replay test after a
    /// seal whose outcome is unknown (API-v1 §5.3).
    /// - `Terminal`: `End { cause: Terminal { memo }, end }` with
    ///   `end == expected_end` and the same memo;
    /// - `Split`: the same expected end and ordered successor refs and filter digests;
    /// - `Moved`: `End { cause: Moved { to } }` with the same `to`;
    /// - `Lost`: `End { cause: Lost { successor } }` with the same successor.
    pub fn settled_by(&self, head: &Head) -> bool {
        let Head::End { end, cause, .. } = head else {
            return false;
        };
        match (self, cause) {
            (
                Ending::Terminal { expected_end, memo },
                EndCause::Terminal {
                    memo: recorded, ..
                },
            ) => end == expected_end && memo == recorded,
            (
                Ending::Split { expected_end, successors },
                EndCause::Split { successors: recorded },
            ) => end == expected_end && successors == recorded,
            (Ending::Moved { to, .. }, EndCause::Moved { to: recorded, .. }) => to == recorded,
            (
                Ending::Lost { successor, .. },
                EndCause::Lost {
                    successor: recorded,
                },
            ) => successor == recorded,
            _ => false,
        }
    }
}

impl Refusal {
    /// The contract refusal for a law refusal (API-v1 §2.2):
    /// - `Ended { .. }` becomes `Ended { current }`;
    /// - `ChainMismatch` carries `chain`, the chain the seal compared against
    ///   (the recovered chain at `E` for `Park` and `Moved`, the fold for
    ///   `Reroot`);
    /// - positions become `Lsn`;
    /// - `Unreachable` (the fence reached no quorum) stays `Unreachable`; a
    ///   seal that sent the fence reports it as `WriteError::Unknown` instead
    ///   (nothing is definite once a request left this process);
    /// - `Inconsistent` becomes `Corrupted`.
    pub fn from_law(refusal: law::Refusal, current: &Versioned<Head>, chain: Digest32) -> Refusal {
        match refusal {
            law::Refusal::Ended { .. } => Refusal::Ended {
                current: Box::new(current.clone()),
            },
            law::Refusal::InvalidBasis => Refusal::InvalidBasis,
            law::Refusal::TailBeyondRoot { end } => Refusal::TailBeyondRoot { end: Lsn(end) },
            law::Refusal::RootBeyondTail { end } => Refusal::RootBeyondTail { end: Lsn(end) },
            law::Refusal::ChainMismatch => Refusal::ChainMismatch { chain },
            law::Refusal::StaleRoot { through } => Refusal::StaleRoot {
                through: Lsn(through),
            },
            law::Refusal::UnprovenLoss => Refusal::UnprovenLoss,
            law::Refusal::NotLost => Refusal::NotLost,
            law::Refusal::EndMismatch { actual } => Refusal::EndMismatch {
                actual: Lsn(actual),
            },
            law::Refusal::Unreachable => Refusal::Unreachable,
            law::Refusal::Exhausted => Refusal::Exhausted,
            law::Refusal::Inconsistent => Refusal::Corrupted,
        }
    }
}
