//! The client planner's projection of the seal law and evidence into head updates.

use bytes::Bytes;
use logkeeper::seal_plan::*;
use logkeeper_contract::*;
use logkeeper_testkit::TestIdentities;

fn member(keeper: u128, zone: &str) -> Member {
    Member {
        keeper: KeeperId(keeper),
        zone: Zone::new(zone).unwrap(),
    }
}

fn ids() -> &'static TestIdentities {
    static IDS: std::sync::OnceLock<TestIdentities> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let ids = TestIdentities::new();
        for k in 1..=6 {
            ids.issue(KeeperId(k));
        }
        ids
    })
}

fn certificate(segment: SegmentId, replies: &[(u128, u64, Digest32)]) -> FenceCertificate {
    FenceCertificate {
        replies: replies
            .iter()
            .map(|&(k, accepted, chain)| {
                SignedFenced::sign(
                    &ids().issue(KeeperId(k)),
                    segment,
                    Lsn(accepted),
                    chain,
                    1_000,
                )
                .unwrap()
            })
            .collect(),
    }
}

struct MapRoots(std::collections::HashMap<(DbRef, [u8; 32]), FetchedRoot>);

impl RootFetch for MapRoots {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0.get(&(db.clone(), *digest)).cloned()
    }
}

fn db() -> DbRef {
    DbRef {
        cell: CellId::new("c").unwrap(),
        pool: PoolId::new("p").unwrap(),
        db: DbId(7),
    }
}

fn genesis() -> SegmentGenesis {
    SegmentGenesis {
        domain: logkeeper_testkit::test_domain(),
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: db(),
        writer: [1; 32],
        writer_node: NodeId(2),
        segment_key: [5; 32],
        base: Lsn(11),
        predecessor: Predecessor::Segment {
            id: SegmentId(9),
            base: Lsn(5),
            end: Lsn(10),
            members: vec![member(1, "a"), member(2, "b"), member(3, "c")],
            chain: [6; 32],
            seal: Some(BatchSeal {
                last: Lsn(10),
                previous_last: Lsn(7),
                previous: [4; 32],
                chain: [6; 32],
                plain_root: [0; 32],
                commit: Lsn(9),
                signature: Signature([7; 64]),
            }),
            fence: certificate(SegmentId(9), &[(1, 10, [6; 32]), (2, 9, [8; 32])]),
            checkpoint: None,
        },
        members: vec![member(4, "a"), member(5, "b"), member(6, "c")],
        masking_base: Lsn(3),
        nonce: 42,
    }
}

#[test]
fn successor_preserves_the_observed_head_on_ended_refusal() {
    let cold = Versioned {
        value: Head::Cold(ColdImage {
            root: Bytes::from_static(b"parked root"),
            basis: RootBasis::Empty,
            cut: Cut {
                through: Lsn(0),
                chain: EMPTY_CHAIN,
                last_masking: Lsn(0),
            },
        }),
        version: HeadVersion(8),
        annex: Bytes::from_static(b"host annex"),
    };
    let next = Next::End(Ending::Terminal {
        expected_end: Lsn(0),
        memo: Bytes::from_static(b"done"),
    });
    let Planned::Commit(value) = successor(&cold, next, Recovered::NotRun, None).unwrap() else {
        panic!("a cold terminal seal commits directly");
    };
    assert!(matches!(
        &value,
        Head::End { root: Some(root), basis: RootBasis::Empty, .. } if root.as_ref() == b"parked root"
    ));
    let ended = Versioned { value, ..cold };
    assert_eq!(
        successor(
            &ended,
            Next::Hot { checkpoint: None },
            Recovered::NotRun,
            None
        )
        .unwrap_err(),
        Refusal::Ended {
            current: Box::new(ended)
        },
    );
}

#[test]
fn successor_carries_the_recovered_certificate_and_cut_into_a_park() {
    let segment = SegmentRef::new(genesis());
    let current = Versioned {
        value: Head::hot(segment.genesis.clone()),
        version: HeadVersion(4),
        annex: Bytes::new(),
    };
    let root = Bytes::from_static(b"new root");
    let end = Lsn(14);
    let chain = [11; 32];
    let fence = certificate(segment.id, &[(4, end.0, chain), (5, end.0, chain)]);
    let next = Next::Park {
        root: root.clone(),
        through: end,
        chain,
        last_masking: Lsn(2),
    };
    assert!(matches!(
        successor(&current, next.clone(), Recovered::NotRun, None).unwrap(),
        Planned::Fence(old) if old == segment
    ));
    let recovered = || {
        Recovered::Ran(FenceOutcome::Fenced(Box::new(FenceRecovery {
            cut: Cut {
                through: end,
                chain,
                last_masking: Lsn(7),
            },
            seal: None,
            certificate: fence.clone(),
        })))
    };
    assert_eq!(
        successor(
            &current,
            Next::Park {
                root: root.clone(),
                through: end,
                chain: [12; 32],
                last_masking: Lsn(2)
            },
            recovered(),
            None,
        )
        .unwrap_err(),
        Refusal::ChainMismatch { chain },
    );
    let Planned::Commit(value) = successor(&current, next, recovered(), None).unwrap() else {
        panic!("a recovered park commits directly");
    };
    assert_eq!(
        value,
        Head::Cold(ColdImage {
            root: root.clone(),
            basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                &segment,
                end,
                chain,
                root_digest(&root),
                Lsn(7),
                fence,
            ))),
            cut: Cut {
                through: end,
                chain,
                last_masking: Lsn(7)
            },
        }),
    );
}

#[test]
fn successor_requests_the_birth_lookup_only_after_a_covered_loss() {
    let segment = SegmentRef::new(genesis());
    let current = Versioned {
        value: Head::hot(segment.genesis.clone()),
        version: HeadVersion(4),
        annex: Bytes::new(),
    };
    let next = |keepers| {
        Next::End(Ending::Lost {
            evidence: LossEvidence {
                keepers,
                statement: Bytes::from_static(b"destroyed"),
            },
            durable: None,
            successor: None,
        })
    };
    assert_eq!(
        successor(&current, next(vec![KeeperId(4)]), Recovered::NotRun, None).unwrap_err(),
        Refusal::UnprovenLoss,
    );
    assert_eq!(
        successor(
            &current,
            next(vec![KeeperId(4)]),
            Recovered::Ran(FenceOutcome::NoQuorum),
            None,
        )
        .unwrap_err(),
        Refusal::UnprovenLoss,
    );
    let next = next(vec![KeeperId(4), KeeperId(5)]);
    assert!(matches!(
        successor(&current, next.clone(), Recovered::NotRun, None).unwrap(),
        Planned::Fence(old) if old == segment
    ));
    let fence_end = Lsn(14);
    let chain = [11; 32];
    let fenced = FenceRecovery {
        cut: Cut {
            through: fence_end,
            chain,
            last_masking: Lsn(7),
        },
        seal: None,
        certificate: certificate(
            segment.id,
            &[(4, fence_end.0, chain), (5, fence_end.0, chain)],
        ),
    };
    assert_eq!(
        successor(
            &current,
            next.clone(),
            Recovered::Ran(FenceOutcome::Fenced(Box::new(fenced))),
            None,
        )
        .unwrap_err(),
        Refusal::NotLost,
    );
    let Planned::FindBirth {
        segment: lost,
        loss,
    } = successor(&current, next, Recovered::Ran(FenceOutcome::NoQuorum), None).unwrap()
    else {
        panic!("a loss without a checkpoint needs a birth lookup");
    };
    assert_eq!(lost, segment);
    assert!(matches!(
        BirthLoss::step(&lost.genesis.predecessor),
        BirthStep::Fetch {
            id: SegmentId(9),
            ..
        }
    ));
    assert!(matches!(
        loss.finish(&db(), DurablePoint::Empty, ids(), &NoRoots),
        Head::End {
            end: Lsn(0),
            chain: EMPTY_CHAIN,
            root: None,
            cause: EndCause::Lost { .. },
            ..
        }
    ));
}

/// A committed checkpoint of `db()` at 12, its root, and a root store that
/// serves it: the basis of a parked `Cold` head.
fn parked_checkpoint() -> (Checkpoint, Bytes, MapRoots) {
    let writer = Signer::from_seed(&[42; 32]);
    let mut g = genesis();
    g.segment_key = writer.public_key();
    let parked = SegmentRef::new(g);
    let chain = chain_fold_leaves(chain_base(parked.id), &[[1; 32], [2; 32]]);
    let root = Bytes::from_static(b"root@12");
    let seal = BatchSeal::sign_batch(
        &writer,
        parked.id,
        Lsn(12),
        Lsn(10),
        chain_base(parked.id),
        chain,
        [0; 32],
        Lsn(12),
    );
    let cp = Checkpoint::committed(&parked, Lsn(12), chain, root_digest(&root), Lsn(11), seal);
    let mut roots = MapRoots(Default::default());
    roots.0.insert(
        (db(), root_digest(&root)),
        FetchedRoot {
            bytes: root.clone(),
            db: db(),
            through: Lsn(12),
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        },
    );
    (cp, root, roots)
}

fn covering_loss() -> LossEvidence {
    LossEvidence {
        keepers: vec![KeeperId(4), KeeperId(5)],
        statement: Bytes::from_static(b"destroyed"),
    }
}

/// W2d-successor-effects ruling (API-v1 §4.2, SPEC §9): a covered loss with
/// `durable: None` after a wake from a checkpointed `Cold` head settles on the
/// checkpoint the walk discovers, its root fetched before the CAS, and passes
/// its own basis check. A checkpoint whose verification or fetch fails
/// definitely falls back to the birth basis.
#[test]
fn a_loss_after_a_checkpointed_wake_settles_on_the_fetched_root_or_the_birth_basis() {
    let (cp, root, roots) = parked_checkpoint();
    let cold = Versioned {
        value: Head::Cold(ColdImage {
            root: root.clone(),
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            cut: Cut {
                through: cp.through,
                chain: cp.chain,
                last_masking: cp.last_masking,
            },
        }),
        version: HeadVersion(4),
        annex: Bytes::new(),
    };
    assert_eq!(cold.value.check_basis(&db(), ids(), Some(&roots)), Ok(()));
    // The wake installs the parked checkpoint itself as the predecessor.
    let Planned::Install {
        base,
        predecessor,
        masking,
    } = successor(
        &cold,
        Next::Hot { checkpoint: None },
        Recovered::NotRun,
        None,
    )
    .unwrap()
    else {
        panic!("a cold wake installs a segment");
    };
    assert_eq!(*predecessor, Predecessor::Checkpoint(Box::new(cp.clone())));
    let mut woken = genesis();
    woken.base = base;
    woken.predecessor = *predecessor;
    woken.masking_base = masking;
    let hot = Versioned {
        value: Head::hot(woken),
        version: HeadVersion(5),
        annex: Bytes::new(),
    };
    let lost = || {
        let next = Next::End(Ending::Lost {
            evidence: covering_loss(),
            durable: None,
            successor: None,
        });
        let Planned::FindBirth { segment, loss } =
            successor(&hot, next, Recovered::Ran(FenceOutcome::NoQuorum), None).unwrap()
        else {
            panic!("a loss without a given checkpoint walks for its durable point");
        };
        // The walk finds the checkpoint without any predecessor fetch.
        let BirthStep::Found(point) = BirthLoss::step(&segment.genesis.predecessor) else {
            panic!("the woken segment names its checkpoint");
        };
        assert_eq!(point, DurablePoint::Checkpoint(Box::new(cp.clone())));
        (loss, point)
    };

    let (loss, point) = lost();
    let settled = loss.finish(&db(), point, ids(), &roots);
    assert_eq!(
        settled,
        Head::End {
            end: cp.through,
            root: Some(root.clone()),
            chain: cp.chain,
            basis: RootBasis::Lost {
                durable: DurablePoint::Checkpoint(Box::new(cp.clone())),
                evidence: covering_loss(),
            },
            cause: EndCause::Lost { successor: None },
            last_masking: cp.last_masking,
        },
    );
    assert_eq!(settled.check_basis(&db(), ids(), Some(&roots)), Ok(()));
    assert_eq!(check_planned(&db(), &settled, ids()), Ok(()));

    // An unavailable root is a definite fetch failure: the birth basis.
    let (loss, point) = lost();
    let unfetched = loss.finish(&db(), point, ids(), &NoRoots);
    // So is a fetched root that does not match the checkpoint.
    let mut mismatched = MapRoots(Default::default());
    for ((key_db, digest), fetched) in &roots.0 {
        let mut fetched = fetched.clone();
        fetched.through = Lsn(11);
        mismatched.0.insert((key_db.clone(), *digest), fetched);
    }
    let (loss, point) = lost();
    let mismatch = loss.finish(&db(), point, ids(), &mismatched);
    for fallback in [unfetched, mismatch] {
        assert_eq!(
            fallback,
            Head::End {
                end: Lsn(0),
                root: None,
                chain: EMPTY_CHAIN,
                basis: RootBasis::Lost {
                    durable: DurablePoint::Empty,
                    evidence: covering_loss(),
                },
                cause: EndCause::Lost { successor: None },
                last_masking: Lsn(0),
            },
        );
        assert_eq!(fallback.check_basis(&db(), ids(), Some(&roots)), Ok(()));
        assert_eq!(check_planned(&db(), &fallback, ids()), Ok(()));
    }
}

/// The seal guard (W2d-successor-effects ruling): the head the defect
/// committed, a checkpoint-backed loss without the checkpoint's root, fails
/// its own basis check, so `check_planned` refuses it before any CAS.
#[test]
fn the_seal_guard_refuses_a_planned_head_that_fails_its_basis_check() {
    let (cp, root, _) = parked_checkpoint();
    let planned = |root: Option<Bytes>| Head::End {
        end: cp.through,
        root,
        chain: cp.chain,
        basis: RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(cp.clone())),
            evidence: covering_loss(),
        },
        cause: EndCause::Lost { successor: None },
        last_masking: cp.last_masking,
    };
    assert_eq!(
        check_planned(&db(), &planned(None), ids()),
        Err(Refusal::InvalidBasis)
    );
    assert_eq!(
        check_planned(&db(), &planned(Some(root.clone())), ids()),
        Ok(())
    );
    // A loss basis under another cause keeps the same root rule, and its
    // evidence must still verify (API-v1 §4.2).
    let terminal = |root: Option<Bytes>, evidence: LossEvidence| Head::End {
        end: cp.through,
        root,
        chain: cp.chain,
        basis: RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(cp.clone())),
            evidence,
        },
        cause: EndCause::Terminal {
            last: None,
            memo: Bytes::new(),
        },
        last_masking: cp.last_masking,
    };
    assert_eq!(
        check_planned(&db(), &terminal(None, covering_loss()), ids()),
        Err(Refusal::InvalidBasis)
    );
    assert_eq!(
        check_planned(&db(), &terminal(Some(root.clone()), covering_loss()), ids()),
        Ok(())
    );
    assert_eq!(
        check_planned(&db(), &terminal(Some(root), stripped_loss()), ids()),
        Err(Refusal::UnprovenLoss)
    );
}

/// Loss evidence that covers no lost quorum: a single keeper.
fn stripped_loss() -> LossEvidence {
    LossEvidence {
        keepers: vec![KeeperId(4)],
        statement: Bytes::from_static(b"destroyed"),
    }
}

/// The successor-basis ruling (API-v1 §4.2): a cold head born after a
/// declared loss and then ended `Terminal`, `Moved` or `Split`, without a
/// wake, carries forward the same `RootBasis::Lost` with the same verified
/// loss evidence, and the planned head passes `check_planned`. With the
/// evidence stripped, the same flow is refused `UnprovenLoss`. This is also
/// the mutation control for a cold successor that drops or rewrites the
/// evidence: the planned basis must equal the cold head's.
#[test]
fn an_end_of_a_cold_head_born_after_a_loss_carries_its_loss_evidence() {
    let (cp, root, _) = parked_checkpoint();
    let born = |durable: DurablePoint, evidence: LossEvidence| {
        let (root, cut) = match &durable {
            DurablePoint::Checkpoint(cp) => (
                root.clone(),
                Cut {
                    through: cp.through,
                    chain: cp.chain,
                    last_masking: cp.last_masking,
                },
            ),
            _ => (
                Bytes::from_static(b"reborn"),
                Cut {
                    through: Lsn(0),
                    chain: EMPTY_CHAIN,
                    last_masking: Lsn(0),
                },
            ),
        };
        Versioned {
            value: Head::Cold(ColdImage {
                root,
                basis: RootBasis::Lost { durable, evidence },
                cut,
            }),
            version: HeadVersion(2),
            annex: Bytes::new(),
        }
    };
    let endings = |end: Lsn| {
        [
            Next::End(Ending::Terminal {
                expected_end: end,
                memo: Bytes::from_static(b"done"),
            }),
            Next::End(Ending::Moved {
                to: (PoolId::new("q").unwrap(), DbId(3)),
                checkpoint: None,
            }),
            Next::End(Ending::Split {
                successors: vec![
                    (
                        DbRef {
                            db: DbId(8),
                            ..db()
                        },
                        [6; 32],
                    ),
                    (
                        DbRef {
                            db: DbId(9),
                            ..db()
                        },
                        [7; 32],
                    ),
                ],
                expected_end: end,
            }),
        ]
    };
    for durable in [
        DurablePoint::Empty,
        DurablePoint::Checkpoint(Box::new(cp.clone())),
    ] {
        let cold = born(durable.clone(), covering_loss());
        assert_eq!(
            cold.value.check_basis(&db(), ids(), None),
            Ok(()),
            "the birth is admitted"
        );
        let Head::Cold(ColdImage {
            basis: cold_basis,
            cut,
            ..
        }) = &cold.value
        else {
            unreachable!()
        };
        for next in endings(cut.through) {
            let Planned::Commit(ended) =
                successor(&cold, next.clone(), Recovered::NotRun, None).unwrap()
            else {
                panic!("a cold end commits directly: {next:?}");
            };
            let Head::End { basis, cause, .. } = &ended else {
                panic!("expected an end, got {ended:?}");
            };
            assert!(!matches!(cause, EndCause::Lost { .. }));
            assert_eq!(
                basis, cold_basis,
                "the end keeps the cold head's loss evidence: {next:?}"
            );
            assert_eq!(check_planned(&db(), &ended, ids()), Ok(()), "{next:?}");
        }

        // The same flow with the evidence stripped: the cold head fails its
        // own check, and so does every end planned from it.
        let stripped = born(durable, stripped_loss());
        assert_eq!(
            stripped.value.check_basis(&db(), ids(), None),
            Err(Refusal::UnprovenLoss)
        );
        for next in endings(cut.through) {
            let Planned::Commit(ended) =
                successor(&stripped, next.clone(), Recovered::NotRun, None).unwrap()
            else {
                panic!("a cold end commits directly: {next:?}");
            };
            assert_eq!(
                check_planned(&db(), &ended, ids()),
                Err(Refusal::UnprovenLoss),
                "{next:?}"
            );
        }
    }
}
