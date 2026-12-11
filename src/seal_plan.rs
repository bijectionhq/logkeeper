//! Shared client-side seal planning over the contract and the transition law.

use bytes::Bytes;
use logkeeper_law as law;

use logkeeper_contract::{
    BatchSeal, Checkpoint, ColdImage, Cut, DbRef, DurablePoint, EMPTY_CHAIN, EndCause, Ending,
    FenceCertificate, Head, IdentityVerifier, LossEvidence, Lsn, Member, NO_ROOT, Next,
    Predecessor, Refusal, RootBasis, RootFetch, SegmentId, SegmentRef, Versioned,
    chain_fold_leaves, fork_chain, root_digest,
};

/// Whether the plan has run its fence effect yet.
#[derive(Debug)]
pub enum Recovered<T> {
    NotRun,
    Ran(T),
}

#[derive(Debug)]
/// The fence either recovered a quorum or could not reach one.
pub enum FenceOutcome {
    Fenced(Box<FenceRecovery>),
    NoQuorum,
}

/// The verified result of fencing and recovering a quorum.
#[derive(Debug)]
pub struct FenceRecovery {
    pub cut: Cut,
    pub seal: Option<BatchSeal>,
    pub certificate: FenceCertificate,
}

/// The next effect of a seal. A complete head is ready for the register CAS.
/// An install still needs a fresh genesis, and an uncheckpointed loss can
/// need predecessor reads before its head can be constructed.
#[derive(Debug)]
pub enum Planned {
    Fence(SegmentRef),
    Install {
        base: Lsn,
        predecessor: Box<Predecessor>,
        masking: Lsn,
    },
    Commit(Head),
    FindBirth {
        segment: SegmentRef,
        loss: BirthLoss,
    },
}

/// A declared loss awaiting its birth basis.
#[derive(Debug)]
pub struct BirthLoss {
    evidence: LossEvidence,
    cause: EndCause,
}

/// One step of the lookup for a declared loss's durable point.
pub enum BirthStep<'a> {
    Found(DurablePoint),
    Fetch {
        id: SegmentId,
        members: &'a [Member],
    },
}

impl BirthLoss {
    /// An unavailable predecessor or an exhausted walk falls back to Empty.
    pub const MAX_LOOKUPS: usize = 64;

    pub fn step(predecessor: &Predecessor) -> BirthStep<'_> {
        BirthStep::Found(match predecessor {
            Predecessor::Empty => DurablePoint::Empty,
            Predecessor::Checkpoint(cp)
            | Predecessor::Segment {
                checkpoint: Some(cp),
                ..
            } => DurablePoint::Checkpoint(cp.clone()),
            Predecessor::Root { basis, .. } => match basis {
                RootBasis::Empty => DurablePoint::Empty,
                RootBasis::Fork { parent, cap } => DurablePoint::Fork {
                    parent: parent.clone(),
                    cap: *cap,
                },
                RootBasis::Checkpoint(cp) | RootBasis::Reroot { prev: cp, .. } => {
                    DurablePoint::Checkpoint(cp.clone())
                }
                RootBasis::Lost { durable, .. } => durable.clone(),
            },
            Predecessor::Segment {
                id,
                members,
                checkpoint: None,
                ..
            } => {
                return BirthStep::Fetch { id: *id, members };
            }
        })
    }

    /// Settles the walk's durable point into the head to commit (API-v1
    /// §4.2; the W2d-successor-effects ruling). A discovered checkpoint of
    /// `db` is verified and its root fetched here, before the CAS: the head
    /// is checkpoint-backed and carries that root. Only when the walk found
    /// no checkpoint, or the discovered one fails `Checkpoint::verify`
    /// definitely, does the SPEC §9 birth basis apply: the `Fork` the walk
    /// named, else `Empty`.
    pub fn finish(
        self,
        db: &DbRef,
        durable: DurablePoint,
        verifier: &dyn IdentityVerifier,
        roots: &dyn RootFetch,
    ) -> Head {
        match durable {
            DurablePoint::Checkpoint(cp) => {
                let fetched = if cp.db.same_database(db) {
                    cp.verify(verifier, roots).ok()
                } else {
                    None
                };
                match fetched {
                    Some(root) => self.head(DurablePoint::Checkpoint(cp), Some(root.bytes)),
                    None => self.head(DurablePoint::Empty, None),
                }
            }
            point => self.head(point, None),
        }
    }

    fn head(self, durable: DurablePoint, root: Option<Bytes>) -> Head {
        let (end, chain, last_masking) = match &durable {
            DurablePoint::Empty => (Lsn(0), EMPTY_CHAIN, Lsn(0)),
            DurablePoint::Checkpoint(cp) => (cp.through, cp.chain, cp.last_masking),
            DurablePoint::Fork { parent, cap } => (
                *cap,
                fork_chain(parent, *cap),
                parent.last_masking.min(*cap),
            ),
        };
        Head::End {
            end,
            root,
            chain,
            basis: RootBasis::Lost {
                durable,
                evidence: self.evidence,
            },
            cause: self.cause,
            last_masking,
        }
    }
}

fn admission(
    current: &Versioned<Head>,
    next: &Next,
    recovered: law::Recovered,
) -> Result<law::Transition, Refusal> {
    let head = &current.value;
    law::transition(head.shape(), next.shape(head), recovered).map_err(|refusal| {
        let chain = match (recovered, head, next) {
            (law::Recovered::Fenced(cut), _, _) => cut.chain,
            (_, Head::Cold(ColdImage { cut: Cut { chain, .. }, .. }), Next::Reroot { leaves, .. }) => {
                chain_fold_leaves(*chain, leaves)
            }
            _ => EMPTY_CHAIN,
        };
        Refusal::from_law(refusal, current, chain)
    })
}

/// Verify the inputs before carrying out any effects. The unfenced law runs
/// first so that an already ended head or an inadmissible request needs no root
/// fetch. The bytes returned here belong to the supplied checkpoint, if any.
pub fn check_seal_inputs(
    db: &DbRef,
    current: &Versioned<Head>,
    next: &Next,
    verifier: &dyn IdentityVerifier,
    roots: &dyn RootFetch,
) -> Result<Option<Bytes>, Refusal> {
    admission(current, next, law::Recovered::NotRun)?;
    if let Next::End(ending) = next {
        ending.check_metadata(db)?;
    }
    let given = match next {
        Next::Hot { checkpoint } | Next::End(Ending::Moved { checkpoint, .. }) => {
            checkpoint.as_ref()
        }
        Next::End(Ending::Lost { durable, .. }) => durable.as_ref(),
        _ => None,
    };
    let fetched_root = match given {
        Some(cp) if cp.db.same_database(db) => Some(cp.verify(verifier, roots)?.bytes),
        Some(_) => return Err(Refusal::InvalidBasis),
        None => None,
    };
    if let Head::Cold(_) = &current.value {
        current.value.check_basis(db, verifier, Some(roots))?;
    }
    Ok(fetched_root)
}

/// A seal's last check before its CAS (the W2d-successor-effects ruling):
/// a planned head that its own [`Head::check_basis`] rejects is refused, never
/// committed. The roots were fetched and verified while planning
/// ([`check_seal_inputs`], [`BirthLoss::finish`]), so this checks the basis
/// against the head's cut, root digest and evidence without fetching again.
pub fn check_planned(db: &DbRef, planned: &Head, verifier: &dyn IdentityVerifier) -> Result<(), Refusal> {
    planned.check_basis(db, verifier, None)
}

/// Plan a seal from checked inputs without doing I/O. The observed version
/// and annex are carried into an `Ended` refusal. After a `Fence` effect,
/// plan again with its outcome and the same observed head and request.
pub fn successor(
    current: &Versioned<Head>,
    next: Next,
    recovered: Recovered<FenceOutcome>,
    fetched_root: Option<Bytes>,
) -> Result<Planned, Refusal> {
    let shape = match &recovered {
        Recovered::NotRun => law::Recovered::NotRun,
        Recovered::Ran(FenceOutcome::NoQuorum) => law::Recovered::NoQuorum,
        Recovered::Ran(FenceOutcome::Fenced(r)) => law::Recovered::Fenced(law::Cut {
            through: r.cut.through.0,
            chain: r.cut.chain,
        }),
    };
    let transition = admission(current, &next, shape)?;
    match (&current.value, recovered) {
        (Head::Hot { genesis, .. }, Recovered::NotRun) if transition == law::Transition::Fence => {
            Ok(Planned::Fence(SegmentRef::new(genesis.clone())))
        }
        (Head::Hot { genesis, .. }, Recovered::Ran(FenceOutcome::Fenced(recovery))) => {
            fenced_successor(
                SegmentRef::new(genesis.clone()),
                transition,
                next,
                *recovery,
                fetched_root,
            )
        }
        (Head::Hot { genesis, .. }, Recovered::Ran(FenceOutcome::NoQuorum)) => {
            match (transition, next) {
                (
                    law::Transition::DeclareLoss,
                    Next::End(Ending::Lost {
                        evidence,
                        durable,
                        successor,
                    }),
                ) => {
                    let loss = BirthLoss {
                        evidence,
                        cause: EndCause::Lost { successor },
                    };
                    match durable {
                        Some(cp) => {
                            let root = fetched_root.ok_or(Refusal::RootUnavailable)?;
                            Ok(Planned::Commit(
                                loss.head(DurablePoint::Checkpoint(Box::new(cp)), Some(root)),
                            ))
                        }
                        None => Ok(Planned::FindBirth {
                            segment: SegmentRef::new(genesis.clone()),
                            loss,
                        }),
                    }
                }
                _ => Err(Refusal::Corrupted),
            }
        }
        (head @ Head::Cold(_), Recovered::NotRun) => cold_successor(head, transition, next),
        _ => Err(Refusal::Corrupted),
    }
}

fn cold_successor(
    head: &Head,
    transition: law::Transition,
    next: Next,
) -> Result<Planned, Refusal> {
    let Head::Cold(ColdImage {
        root,
        basis,
        cut: Cut { through, chain, last_masking },
    }) = head
    else {
        return Err(Refusal::Corrupted);
    };
    let cause = match (transition, next) {
        (law::Transition::Install { base }, Next::Hot { checkpoint: None }) => {
            let predecessor = match basis {
                RootBasis::Empty => Predecessor::Empty,
                RootBasis::Checkpoint(cp) => Predecessor::Checkpoint(cp.clone()),
                _ => Predecessor::Root {
                    digest: root_digest(root),
                    through: *through,
                    chain: *chain,
                    basis: basis.clone(),
                },
            };
            return Ok(Planned::Install {
                base: Lsn(base),
                predecessor: Box::new(predecessor),
                masking: *last_masking,
            });
        }
        (
            law::Transition::Reroot { .. },
            Next::Reroot {
                root,
                through: to,
                chain: folded,
                leaves,
                last_masking: masking,
            },
        ) => {
            let basis = RootBasis::fold(*through, *chain, basis, to, folded, leaves)?;
            return Ok(Planned::Commit(Head::Cold(ColdImage {
                root,
                basis,
                cut: Cut { through: to, chain: folded, last_masking: masking.max(*last_masking).min(to) },
            })));
        }
        (
            law::Transition::End {
                kind: law::EndKind::Moved,
                ..
            },
            Next::End(Ending::Moved {
                to,
                checkpoint: None,
            }),
        ) => EndCause::Moved { to, last: None },
        (
            law::Transition::End {
                kind: law::EndKind::Terminal,
                ..
            },
            Next::End(Ending::Terminal { memo, .. }),
        ) => EndCause::Terminal { last: None, memo },
        (
            law::Transition::End {
                kind: law::EndKind::Split,
                ..
            },
            Next::End(Ending::Split { successors, .. }),
        ) => EndCause::Split { successors },
        _ => return Err(Refusal::Corrupted),
    };
    Ok(Planned::Commit(Head::End {
        end: *through,
        root: Some(root.clone()),
        chain: *chain,
        basis: basis.clone(),
        cause,
        last_masking: *last_masking,
    }))
}

fn fenced_successor(
    segment: SegmentRef,
    transition: law::Transition,
    next: Next,
    r: FenceRecovery,
    fetched_root: Option<Bytes>,
) -> Result<Planned, Refusal> {
    let (cause, root, digest, masking) = match (transition, next) {
        (law::Transition::Install { base }, Next::Hot { checkpoint }) => {
            return Ok(Planned::Install {
                base: Lsn(base),
                masking: r.cut.last_masking,
                predecessor: Box::new(Predecessor::Segment {
                    id: segment.id,
                    base: segment.genesis.base,
                    end: r.cut.through,
                    members: segment.genesis.members,
                    chain: r.cut.chain,
                    seal: r.seal,
                    fence: r.certificate,
                    checkpoint: checkpoint.map(Box::new),
                }),
            });
        }
        (
            law::Transition::Park { through },
            Next::Park {
                root,
                chain,
                last_masking,
                ..
            },
        ) => {
            let through = Lsn(through);
            let masking = last_masking.max(r.cut.last_masking).min(through);
            let cp = Checkpoint::sealed(
                &segment,
                r.cut.through,
                r.cut.chain,
                root_digest(&root),
                masking,
                r.certificate,
            );
            return Ok(Planned::Commit(Head::Cold(ColdImage {
                root,
                basis: RootBasis::Checkpoint(Box::new(cp)),
                cut: Cut { through, chain, last_masking: masking },
            })));
        }
        (
            law::Transition::End {
                kind: law::EndKind::Moved,
                ..
            },
            Next::End(Ending::Moved {
                to,
                checkpoint: Some(cp),
            }),
        ) => {
            let masking = cp.last_masking.max(r.cut.last_masking).min(r.cut.through);
            let root = fetched_root.ok_or(Refusal::RootUnavailable)?;
            (EndCause::Moved { to, last: None }, Some(root), cp.root, masking)
        }
        // R88 live move: rootless at the recovered end, like a terminal seal
        // from Hot; the adopting pool continues the fenced segment `last`.
        (
            law::Transition::End {
                kind: law::EndKind::Moved,
                ..
            },
            Next::End(Ending::Moved {
                to,
                checkpoint: None,
            }),
        ) => {
            let cause = EndCause::Moved {
                to,
                last: Some(Box::new(segment.genesis.clone())),
            };
            (cause, None, NO_ROOT, r.cut.last_masking)
        }
        (
            law::Transition::End {
                kind: law::EndKind::Terminal,
                ..
            },
            Next::End(Ending::Terminal { memo, .. }),
        ) => {
            let cause = EndCause::Terminal {
                last: Some(Box::new(segment.genesis.clone())),
                memo,
            };
            (cause, None, NO_ROOT, r.cut.last_masking)
        }
        (
            law::Transition::End {
                kind: law::EndKind::Split,
                ..
            },
            Next::End(Ending::Split { successors, .. }),
        ) => (EndCause::Split { successors }, None, NO_ROOT, r.cut.last_masking),
        _ => return Err(Refusal::Corrupted),
    };
    let cp = Checkpoint::sealed(&segment, r.cut.through, r.cut.chain, digest, masking, r.certificate);
    Ok(Planned::Commit(Head::End {
        end: r.cut.through,
        root,
        chain: r.cut.chain,
        basis: RootBasis::Checkpoint(Box::new(cp)),
        cause,
        last_masking: masking,
    }))
}
