use std::sync::OnceLock;

use super::*;
use crate::next::CellId;
use crate::next::log::identity::TestIdentities;
use crate::next::log::{FENCED_CONTEXT, SignedFenced, chain_base};

fn ids() -> &'static TestIdentities {
    static IDS: OnceLock<TestIdentities> = OnceLock::new();
    IDS.get_or_init(TestIdentities::new)
}

fn db() -> DbRef {
    DbRef {
        cell: CellId::new("cell-a").unwrap(),
        pool: PoolId::new("pool-a").unwrap(),
        db: DbId(7),
    }
}

fn other_db() -> DbRef {
    DbRef {
        db: DbId(8),
        ..db()
    }
}

fn members() -> Vec<Member> {
    ["za", "zb", "zc"]
        .iter()
        .enumerate()
        .map(|(i, zone)| Member {
            keeper: KeeperId(i as u128 + 1),
            zone: (*zone).into(),
        })
        .collect()
}

fn writer() -> Signer {
    Signer::from_seed(&[3; 32])
}

fn genesis_with(predecessor: Predecessor, base: Lsn) -> SegmentGenesis {
    SegmentGenesis {
        format: LOG_FORMAT,
        db: db(),
        writer: [9; 32],
        writer_node: NodeId(4),
        segment_key: writer().public_key(),
        base,
        predecessor,
        members: members(),
        masking_base: Lsn(0),
        nonce: 77,
    }
}

fn segment() -> SegmentRef {
    SegmentRef::new(genesis_with(Predecessor::Empty, Lsn(1)))
}

const ROOT_BYTES: &[u8] = b"root object at 20";
const THROUGH: Lsn = Lsn(20);
const CHAIN: Digest32 = [5; 32];

fn committed_with(seal: BatchSeal) -> Checkpoint {
    Checkpoint::committed(
        &segment(),
        THROUGH,
        CHAIN,
        root_digest(ROOT_BYTES),
        Lsn(3),
        seal,
    )
}

fn committed() -> Checkpoint {
    let seg = segment();
    committed_with(sign_checkpoint(&writer(), seg.id, THROUGH, CHAIN, Lsn(25)))
}

fn certificate(segment: SegmentId, replies: &[(u128, Lsn, Digest32)]) -> FenceCertificate {
    FenceCertificate {
        replies: replies
            .iter()
            .map(|&(keeper, accepted, chain)| {
                SignedFenced::sign(
                    &ids().issue(KeeperId(keeper)),
                    segment,
                    accepted,
                    chain,
                    1_000,
                )
                .unwrap()
            })
            .collect(),
    }
}

fn sealed_with(fence: FenceCertificate) -> Checkpoint {
    Checkpoint::sealed(
        &segment(),
        THROUGH,
        CHAIN,
        root_digest(ROOT_BYTES),
        Lsn(3),
        fence,
    )
}

fn sealed() -> Checkpoint {
    let id = segment().id;
    sealed_with(certificate(id, &[(1, THROUGH, CHAIN), (2, THROUGH, CHAIN)]))
}

struct Roots(Vec<FetchedRoot>);

impl RootFetch for Roots {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0
            .iter()
            .find(|r| r.db == *db && root_digest(&r.bytes) == *digest)
            .cloned()
    }
}

fn fetched(bytes: &'static [u8], through: Lsn, chain: Digest32) -> FetchedRoot {
    FetchedRoot {
        bytes: Bytes::from_static(bytes),
        db: db(),
        through,
        chain,
        basis: RootBasis::Empty,
    }
}

fn roots() -> Roots {
    Roots(vec![fetched(ROOT_BYTES, THROUGH, CHAIN)])
}

// --- ids and encodings -----------------------------------------------------

#[test]
fn header_id_is_genesis_id_and_tagged() {
    let genesis = segment().genesis;
    let header = genesis.header();
    assert_eq!(header.id(), genesis.id());
    let mut hasher = Sha256::new();
    hasher.update(b"logkeeper/segment/v17\0");
    hasher.update(header.bytes());
    let digest = hasher.finalize();
    assert_eq!(header.id().0.to_be_bytes(), digest[..16]);
    assert!(header.well_formed() && genesis.well_formed());
}

#[test]
fn changing_any_header_field_changes_the_id() {
    let base = segment().genesis.header();
    let mut variants = Vec::new();
    let mut h = base.clone();
    h.db = other_db();
    variants.push(h);
    let mut h = base.clone();
    h.writer = [1; 32];
    variants.push(h);
    let mut h = base.clone();
    h.writer_node = NodeId(5);
    variants.push(h);
    let mut h = base.clone();
    h.segment_key = [1; 32];
    variants.push(h);
    let mut h = base.clone();
    h.base = Lsn(2);
    variants.push(h);
    let mut h = base.clone();
    h.predecessor_digest = [1; 32];
    variants.push(h);
    let mut h = base.clone();
    h.members[0].zone = "zz".into();
    variants.push(h);
    let mut h = base.clone();
    h.masking_base = Lsn(1);
    variants.push(h);
    let mut h = base.clone();
    h.nonce = 78;
    variants.push(h);
    for variant in variants {
        assert_ne!(variant.id(), base.id());
    }
}

#[test]
fn header_shape_is_checked() {
    let good = segment().genesis.header();
    let mut bad = good.clone();
    bad.format = LOG_FORMAT - 1;
    assert!(!bad.well_formed());
    let mut bad = good.clone();
    bad.members[1].zone = "za".into();
    assert!(!bad.well_formed());
    let mut bad = good.clone();
    bad.members.pop();
    assert!(!bad.well_formed());
    let mut bad = good.clone();
    bad.base = Lsn(0);
    assert!(!bad.well_formed());
    let mut bad = good;
    bad.masking_base = Lsn(1);
    assert!(!bad.well_formed());
}

fn predecessors() -> Vec<Predecessor> {
    let seg = segment();
    vec![
        Predecessor::Empty,
        Predecessor::Checkpoint(Box::new(sealed())),
        Predecessor::Root {
            digest: [1; 32],
            through: THROUGH,
            chain: CHAIN,
            basis: RootBasis::Fork {
                parent: Box::new(committed()),
                cap: Lsn(10),
            },
        },
        Predecessor::Segment {
            id: seg.id,
            base: Lsn(1),
            end: THROUGH,
            members: members(),
            chain: CHAIN,
            seal: Some(sign_batch(&writer(), seg.id, THROUGH, CHAIN, THROUGH)),
            fence: certificate(seg.id, &[(1, THROUGH, CHAIN), (3, THROUGH, CHAIN)]),
            checkpoint: Some(Box::new(committed())),
        },
        Predecessor::Segment {
            id: seg.id,
            base: Lsn(1),
            end: Lsn(0),
            members: members(),
            chain: chain_base(seg.id),
            seal: None,
            fence: FenceCertificate::default(),
            checkpoint: None,
        },
    ]
}

fn bases() -> Vec<RootBasis> {
    vec![
        RootBasis::Empty,
        RootBasis::Checkpoint(Box::new(committed())),
        RootBasis::Checkpoint(Box::new(sealed())),
        RootBasis::Fork {
            parent: Box::new(sealed()),
            cap: Lsn(12),
        },
        RootBasis::Reroot {
            prev: Box::new(committed()),
            leaves: vec![[1; 32], [2; 32]],
        },
        RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(sealed())),
            evidence: LossEvidence {
                keepers: vec![KeeperId(1), KeeperId(2)],
                statement: Bytes::from_static(b"ticket-1"),
            },
        },
        RootBasis::Lost {
            durable: DurablePoint::Fork {
                parent: Box::new(committed()),
                cap: Lsn(4),
            },
            evidence: LossEvidence {
                keepers: vec![KeeperId(2), KeeperId(3)],
                statement: Bytes::new(),
            },
        },
        RootBasis::Lost {
            durable: DurablePoint::Empty,
            evidence: LossEvidence {
                keepers: vec![KeeperId(1), KeeperId(3)],
                statement: Bytes::new(),
            },
        },
    ]
}

#[test]
fn every_type_round_trips_and_rejects_trailing_bytes() {
    let header = segment().genesis.header();
    assert_eq!(SegmentHeader::decode(&header.bytes()), Some(header.clone()));
    for cp in [committed(), sealed()] {
        let bytes = cp.bytes();
        assert_eq!(Checkpoint::decode(&bytes), Some(cp));
        let mut long = bytes.clone();
        long.push(0);
        assert_eq!(Checkpoint::decode(&long), None);
        assert_eq!(Checkpoint::decode(&bytes[..bytes.len() - 1]), None);
    }
    for predecessor in predecessors() {
        assert_eq!(
            Predecessor::decode(&predecessor.bytes()),
            Some(predecessor.clone())
        );
        let base = match &predecessor {
            Predecessor::Empty => Lsn(1),
            Predecessor::Checkpoint(cp) => Lsn(cp.through.0 + 1),
            Predecessor::Root { through, .. } => Lsn(through.0 + 1),
            Predecessor::Segment { end, .. } => Lsn(end.0 + 1),
        };
        let genesis = genesis_with(predecessor, base);
        assert!(genesis.well_formed(), "{genesis:?}");
        assert_eq!(
            SegmentGenesis::decode(&genesis.bytes()),
            Some(genesis.clone())
        );
        assert_eq!(genesis.header().id(), genesis.id());
        assert_eq!(
            genesis.header().predecessor_digest,
            genesis.predecessor.digest()
        );
    }
    for basis in bases() {
        assert_eq!(RootBasis::decode(&basis.bytes()), Some(basis.clone()));
        let mut long = basis.bytes();
        long.extend_from_slice(b"rest");
        assert_eq!(RootBasis::decode_prefix(&long), Some((basis, &b"rest"[..])));
    }
    for durable in [
        DurablePoint::Empty,
        DurablePoint::Checkpoint(Box::new(committed())),
        DurablePoint::Fork {
            parent: Box::new(sealed()),
            cap: Lsn(2),
        },
    ] {
        let mut bytes = Vec::new();
        durable.put(&mut bytes);
        assert_eq!(DurablePoint::decode(&bytes), Some(durable));
    }
    assert_eq!(RootBasis::decode(&[9]), None);
    assert_eq!(Predecessor::decode(&[9]), None);
}

// --- Checkpoint::verify ----------------------------------------------------

#[test]
fn committed_and_sealed_checkpoints_verify() {
    for cp in [committed(), sealed()] {
        let root = cp.verify(ids(), &roots()).unwrap();
        assert_eq!(root.bytes, Bytes::from_static(ROOT_BYTES));
        assert_eq!(cp.genesis().id(), segment().id);
    }
}

#[test]
fn committed_checkpoint_negatives() {
    let id = segment().id;
    // A seal by another key.
    let forged = sign_checkpoint(&Signer::from_seed(&[4; 32]), id, THROUGH, CHAIN, Lsn(25));
    assert_eq!(
        committed_with(forged).verify(ids(), &roots()),
        Err(CheckpointError::BadSignature)
    );
    // A batch seal is not a checkpoint seal.
    let batch = sign_batch(&writer(), id, THROUGH, CHAIN, Lsn(25));
    assert_eq!(
        committed_with(batch).verify(ids(), &roots()),
        Err(CheckpointError::BadSignature)
    );
    // commit < through.
    let early = sign_checkpoint(&writer(), id, THROUGH, CHAIN, Lsn(19));
    assert_eq!(
        committed_with(early).verify(ids(), &roots()),
        Err(CheckpointError::Uncommitted)
    );
    // The seal is for another position or chain.
    let other = sign_checkpoint(&writer(), id, Lsn(19), CHAIN, Lsn(25));
    assert_eq!(
        committed_with(other).verify(ids(), &roots()),
        Err(CheckpointError::SealMismatch)
    );
    let other = sign_checkpoint(&writer(), id, THROUGH, [6; 32], Lsn(25));
    assert_eq!(
        committed_with(other).verify(ids(), &roots()),
        Err(CheckpointError::SealMismatch)
    );
    // A seal of another segment.
    let elsewhere = sign_checkpoint(&writer(), SegmentId(1), THROUGH, CHAIN, Lsn(25));
    assert_eq!(
        committed_with(elsewhere).verify(ids(), &roots()),
        Err(CheckpointError::BadSignature)
    );
    // Wrong db: the checkpoint claims a db its genesis is not of.
    let mut cp = committed();
    cp.db = other_db();
    assert_eq!(cp.verify(ids(), &roots()), Err(CheckpointError::WrongDb));
    // last_masking out of range.
    let mut cp = committed();
    cp.last_masking = Lsn(21);
    assert_eq!(cp.verify(ids(), &roots()), Err(CheckpointError::Malformed));
}

#[test]
fn sealed_checkpoint_negatives() {
    let id = segment().id;
    // One reply is no quorum.
    let minority = sealed_with(certificate(id, &[(1, THROUGH, CHAIN)]));
    assert_eq!(
        minority.verify(ids(), &roots()),
        Err(CheckpointError::BadQuorum)
    );
    // E is not `through`.
    let beyond = sealed_with(certificate(
        id,
        &[(1, Lsn(21), [6; 32]), (2, THROUGH, CHAIN)],
    ));
    assert_eq!(
        beyond.verify(ids(), &roots()),
        Err(CheckpointError::BadQuorum)
    );
    // A chain that is not the checkpoint's.
    let chain = sealed_with(certificate(
        id,
        &[(1, THROUGH, [6; 32]), (2, THROUGH, [6; 32])],
    ));
    assert_eq!(
        chain.verify(ids(), &roots()),
        Err(CheckpointError::BadQuorum)
    );
    // A non-member's reply.
    let outsider = sealed_with(certificate(id, &[(1, THROUGH, CHAIN), (9, THROUGH, CHAIN)]));
    assert_eq!(
        outsider.verify(ids(), &roots()),
        Err(CheckpointError::BadQuorum)
    );
    // Replies signed for another segment.
    let elsewhere = sealed_with(certificate(
        SegmentId(1),
        &[(1, THROUGH, CHAIN), (2, THROUGH, CHAIN)],
    ));
    assert_eq!(
        elsewhere.verify(ids(), &roots()),
        Err(CheckpointError::BadQuorum)
    );
    let mut cp = sealed();
    cp.db = other_db();
    assert_eq!(cp.verify(ids(), &roots()), Err(CheckpointError::WrongDb));
}

#[test]
fn the_root_must_fetch_and_match() {
    for cp in [committed(), sealed()] {
        assert_eq!(
            cp.verify(ids(), &NoRoots),
            Err(CheckpointError::RootUnavailable)
        );
        assert_eq!(
            cp.verify(ids(), &Roots(vec![fetched(ROOT_BYTES, Lsn(19), CHAIN)])),
            Err(CheckpointError::RootMismatch)
        );
        assert_eq!(
            cp.verify(ids(), &Roots(vec![fetched(ROOT_BYTES, THROUGH, [6; 32])])),
            Err(CheckpointError::RootMismatch)
        );
        // A root object of another database is not this one's.
        let mut foreign = fetched(ROOT_BYTES, THROUGH, CHAIN);
        foreign.db = other_db();
        assert_eq!(
            cp.verify(ids(), &Roots(vec![foreign])),
            Err(CheckpointError::RootUnavailable)
        );
        // The checkpoint names another root object.
        let mut other = cp.clone();
        other.root = root_digest(b"another root");
        assert_eq!(
            other.verify(ids(), &roots()),
            Err(CheckpointError::RootUnavailable)
        );
    }
    // A fetcher that returns bytes that do not digest to the name.
    struct Liar;
    impl RootFetch for Liar {
        fn fetch_root(&self, _db: &DbRef, _digest: &[u8; 32]) -> Option<FetchedRoot> {
            Some(fetched(b"not the root", THROUGH, CHAIN))
        }
    }
    assert_eq!(
        committed().verify(ids(), &Liar),
        Err(CheckpointError::RootMismatch)
    );
}

// --- bases -----------------------------------------------------------------

#[test]
fn basis_checks() {
    let d = db();
    let cp = committed();
    let all = roots();
    let fetch: Option<&dyn RootFetch> = Some(&all);
    // Empty.
    assert!(
        RootBasis::Empty
            .check(&d, Lsn(0), &EMPTY_CHAIN, Lsn(0), Some(b"r"), ids(), fetch)
            .is_ok()
    );
    assert!(
        RootBasis::Empty
            .check(&d, Lsn(1), &EMPTY_CHAIN, Lsn(0), Some(b"r"), ids(), fetch)
            .is_err()
    );
    // Checkpoint: must match the head's point and root.
    let basis = RootBasis::Checkpoint(Box::new(cp.clone()));
    assert_eq!(
        basis.check(&d, THROUGH, &CHAIN, Lsn(3), Some(ROOT_BYTES), ids(), fetch),
        Ok(())
    );
    assert_eq!(
        basis.check(&d, Lsn(21), &CHAIN, Lsn(3), Some(ROOT_BYTES), ids(), fetch),
        Err(LogError::InvalidBasis)
    );
    assert_eq!(
        basis.check(&d, THROUGH, &CHAIN, Lsn(3), Some(b"other"), ids(), fetch),
        Err(LogError::InvalidBasis)
    );
    assert_eq!(
        basis.check(
            &d,
            THROUGH,
            &CHAIN,
            Lsn(3),
            Some(ROOT_BYTES),
            ids(),
            Some(&NoRoots)
        ),
        Err(LogError::RootUnavailable)
    );
    // Fork: cap <= parent.through.
    let fork = RootBasis::Fork {
        parent: Box::new(cp.clone()),
        cap: Lsn(12),
    };
    let seed = fork_chain(&cp, Lsn(12));
    assert_eq!(
        fork.check(
            &other_db(),
            Lsn(12),
            &seed,
            Lsn(3),
            Some(b"child"),
            ids(),
            fetch
        ),
        Ok(())
    );
    let beyond = RootBasis::Fork {
        parent: Box::new(cp.clone()),
        cap: Lsn(21),
    };
    let seed = fork_chain(&cp, Lsn(21));
    assert_eq!(
        beyond.check(
            &other_db(),
            Lsn(21),
            &seed,
            Lsn(3),
            Some(b"child"),
            ids(),
            fetch
        ),
        Err(LogError::InvalidBasis)
    );
    // Reroot: chain-folds the leaves from prev.chain.
    let leaves = vec![[1; 32], [2; 32]];
    let folded = chain_fold_leaves(CHAIN, &leaves);
    let reroot = RootBasis::fold(THROUGH, CHAIN, &basis, Lsn(22), folded, leaves.clone()).unwrap();
    assert_eq!(
        reroot,
        RootBasis::Reroot {
            prev: Box::new(cp.clone()),
            leaves: leaves.clone()
        }
    );
    assert_eq!(
        reroot.check(&d, Lsn(22), &folded, Lsn(3), Some(b"r2"), ids(), fetch),
        Ok(())
    );
    assert_eq!(
        reroot.check(&d, Lsn(22), &CHAIN, Lsn(3), Some(b"r2"), ids(), fetch),
        Err(LogError::InvalidBasis)
    );
    assert_eq!(
        reroot.check(&d, Lsn(23), &folded, Lsn(3), Some(b"r2"), ids(), fetch),
        Err(LogError::InvalidBasis)
    );
    assert_eq!(
        RootBasis::fold(THROUGH, CHAIN, &basis, Lsn(22), CHAIN, leaves.clone()),
        Err(LogError::ChainMismatch { chain: folded })
    );
    assert_eq!(
        RootBasis::fold(
            Lsn(0),
            EMPTY_CHAIN,
            &RootBasis::Empty,
            Lsn(2),
            chain_fold_leaves(EMPTY_CHAIN, &leaves),
            leaves
        ),
        Err(LogError::InvalidBasis)
    );
    // Lost: valid evidence, durable is a Committed or Sealed checkpoint.
    for durable in [committed(), sealed()] {
        let lost = RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(durable)),
            evidence: LossEvidence {
                keepers: vec![KeeperId(1), KeeperId(2)],
                statement: Bytes::new(),
            },
        };
        assert_eq!(
            lost.check(&d, THROUGH, &CHAIN, Lsn(3), Some(ROOT_BYTES), ids(), fetch),
            Ok(())
        );
        assert!(lost.checkpoint().is_some());
    }
    let unproven = RootBasis::Lost {
        durable: DurablePoint::Checkpoint(Box::new(cp)),
        evidence: LossEvidence {
            keepers: vec![KeeperId(1), KeeperId(1)],
            statement: Bytes::new(),
        },
    };
    assert_eq!(
        unproven.check(&d, THROUGH, &CHAIN, Lsn(3), Some(ROOT_BYTES), ids(), fetch),
        Err(LogError::UnprovenLoss)
    );
    let lost_empty = RootBasis::Lost {
        durable: DurablePoint::Empty,
        evidence: LossEvidence {
            keepers: vec![KeeperId(1), KeeperId(3)],
            statement: Bytes::new(),
        },
    };
    assert_eq!(
        lost_empty.check(&d, Lsn(0), &EMPTY_CHAIN, Lsn(0), None, ids(), fetch),
        Ok(())
    );
}

#[test]
fn heads_check_their_basis() {
    let all = roots();
    let cold = Head::Cold {
        root: Bytes::from_static(ROOT_BYTES),
        through: THROUGH,
        chain: CHAIN,
        basis: RootBasis::Checkpoint(Box::new(sealed())),
        last_masking: Lsn(3),
    };
    assert_eq!(cold.check_basis(&db(), ids(), Some(&all)), Ok(()));
    assert_eq!(cold.recorded(), THROUGH);
    let end = Head::End {
        end: THROUGH,
        root: Some(Bytes::from_static(ROOT_BYTES)),
        chain: CHAIN,
        basis: RootBasis::Checkpoint(Box::new(sealed())),
        successor: None,
        lost: true,
        last_masking: Lsn(3),
    };
    assert_eq!(
        end.check_basis(&db(), ids(), Some(&all)),
        Err(LogError::UnprovenLoss)
    );
    let hot = Head::hot(segment().genesis);
    assert_eq!(hot.segment().map(|s| s.id), Some(segment().id));
}

// --- drop and roll ---------------------------------------------------------

#[test]
fn a_drop_needs_coverage_through_the_segment_end() {
    let cp = committed();
    assert!(drop_admitted(&cp, Lsn(19)));
    assert!(drop_admitted(&cp, THROUGH));
    assert!(!drop_admitted(&cp, Lsn(21)));
    let seg = segment();
    assert_eq!(check_drop(&seg, THROUGH, &cp, ids(), &roots()), Ok(()));
    assert_eq!(
        check_drop(&seg, Lsn(21), &cp, ids(), &roots()),
        Err(LogError::Needed { through: Lsn(21) })
    );
    assert_eq!(
        check_drop(&seg, THROUGH, &cp, ids(), &NoRoots),
        Err(LogError::RootUnavailable)
    );
    let mut foreign = cp;
    foreign.db = other_db();
    assert_eq!(
        check_drop(&seg, THROUGH, &foreign, ids(), &roots()),
        Err(LogError::InvalidBasis)
    );
}

#[test]
fn a_writer_rolls_at_least_every_d_seg() {
    assert_eq!(D_SEG, Duration::from_secs(86_400));
    assert!(!roll_due(Duration::from_secs(86_399), D_SEG));
    assert!(roll_due(D_SEG, D_SEG));
}

// --- signing ---------------------------------------------------------------

#[test]
fn sign_kind_contexts_are_pinned_and_separated() {
    assert_eq!(SignKind::Batch.context(), b"logkeeper/batch/v1\0");
    assert_eq!(SignKind::Checkpoint.context(), b"logkeeper/checkpoint/v1\0");
    assert_eq!(SignKind::Fenced.context(), b"logkeeper/fenced/v1\0");
    assert_eq!(
        SignKind::Attestation.context(),
        b"logkeeper/attestation/v1\0"
    );
    // The current fence replies are already SignKind::Fenced signatures.
    assert_eq!(SignKind::Fenced.context(), FENCED_CONTEXT);
    assert_eq!(SignKind::Batch.key(), SignKey::SegmentWriter);
    assert_eq!(SignKind::Checkpoint.key(), SignKey::SegmentWriter);
    assert_eq!(SignKind::Fenced.key(), SignKey::Identity);
    assert_eq!(SignKind::Attestation.key(), SignKey::Identity);

    let signer = writer();
    let key = signer.public_key();
    let writer_kinds = [SignKind::Batch, SignKind::Checkpoint];
    for a in writer_kinds {
        let sig = sign(&signer, a, b"payload");
        assert!(verify(&key, a, b"payload", &sig));
        assert!(!verify(&key, a, b"payloaD", &sig));
        for b in SignKind::ALL {
            if a != b {
                assert_ne!(a.context(), b.context());
                assert!(!verify(&key, b, b"payload", &sig));
            }
        }
    }

    let keeper = ids().issue(KeeperId(1));
    for a in [SignKind::Fenced, SignKind::Attestation] {
        let sig = sign_identity(&keeper, a, b"payload").unwrap();
        assert!(verify_identity(ids(), KeeperId(1), 0, a, b"payload", &sig));
        for b in SignKind::ALL {
            if a != b {
                assert!(!verify_identity(ids(), KeeperId(1), 0, b, b"payload", &sig));
            }
        }
    }
    assert!(sign_identity(&keeper, SignKind::Batch, b"payload").is_err());
}

#[test]
fn batch_seals_match_the_current_batch_signature() {
    let seal = sign_batch(&writer(), SegmentId(42), Lsn(5), CHAIN, Lsn(4));
    let message = BatchSeal::message(SegmentId(42), Lsn(5), &CHAIN, Lsn(4));
    assert!(crate::next::log::verify_signature(
        &writer().public_key(),
        &message,
        &seal.signature.0
    ));
}

// --- segment keys and payloads ---------------------------------------------

#[test]
fn payload_seal_open_and_tamper() {
    let key = Key32::random().unwrap();
    let seg = SegmentId(42);
    let one = seal_record_payload(&key, seg, Lsn(7), false, b"secret").unwrap();
    let two = seal_record_payload(&key, seg, Lsn(7), false, b"secret").unwrap();
    assert_ne!(one, two, "each seal draws a fresh nonce");
    assert_eq!(
        open_record_payload(&key, seg, Lsn(7), false, &one).unwrap(),
        b"secret"
    );
    assert_ne!(ciphertext_leaf(&one), ciphertext_leaf(&two));
    assert_eq!(
        ciphertext_leaf(&one),
        <[u8; 32]>::from(Sha256::digest(&one))
    );

    let fixed =
        seal_record_payload_with_nonce(&key, [1; 12], seg, Lsn(7), true, b"secret").unwrap();
    assert_eq!(
        fixed,
        seal_record_payload_with_nonce(&key, [1; 12], seg, Lsn(7), true, b"secret").unwrap()
    );
    assert_eq!(&fixed[..12], &[1; 12]);
    assert_eq!(
        open_record_payload(&key, seg, Lsn(7), true, &fixed).unwrap(),
        b"secret"
    );

    let corrupt =
        |r: Result<Vec<u8>, SegmentKeyError>| matches!(r, Err(SegmentKeyError::Corrupt(_)));
    assert!(corrupt(open_record_payload(
        &key,
        SegmentId(43),
        Lsn(7),
        false,
        &one
    )));
    assert!(corrupt(open_record_payload(&key, seg, Lsn(8), false, &one)));
    assert!(corrupt(open_record_payload(&key, seg, Lsn(7), true, &one)));
    assert!(corrupt(open_record_payload(
        &Key32::new([2; 32]),
        seg,
        Lsn(7),
        false,
        &one
    )));
    for i in 0..one.len() {
        let mut tampered = one.clone();
        tampered[i] ^= 1;
        assert!(corrupt(open_record_payload(
            &key,
            seg,
            Lsn(7),
            false,
            &tampered
        )));
    }
    assert!(corrupt(open_record_payload(
        &key,
        seg,
        Lsn(7),
        false,
        &one[..27]
    )));
}

#[test]
fn segment_keys_are_create_only_and_deleted_means_gone() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        let keys = MemorySegmentKeys::new();
        let pool = PoolId::new("pool-a").unwrap();
        let seg = SegmentId(42);
        let key = Key32::new([7; 32]);
        assert_eq!(keys.get(&pool, seg).await, Err(SegmentKeyError::NotFound));
        keys.create(&pool, seg, &key).await.unwrap();
        assert_eq!(
            keys.create(&pool, seg, &Key32::new([8; 32])).await,
            Err(SegmentKeyError::Conflict)
        );
        let got = keys.get(&pool, seg).await.unwrap();
        assert_eq!(got.key, key);
        assert!(got.valid_for <= L_KEY);
        let other_pool = PoolId::new("pool-b").unwrap();
        assert!(matches!(
            keys.get(&other_pool, seg).await,
            Err(SegmentKeyError::Corrupt(_))
        ));
        keys.delete(seg).await.unwrap();
        keys.delete(seg).await.unwrap();
        assert!(keys.is_deleted(seg) && !keys.has_live(seg));
        assert_eq!(keys.get(&pool, seg).await, Err(SegmentKeyError::Punctured));
        assert_eq!(
            keys.create(&pool, seg, &key).await,
            Err(SegmentKeyError::Punctured)
        );
    });
    assert_eq!(
        kek_path("dom", &PoolId::new("pool-a").unwrap()),
        "keys/dom/kek/pool-a"
    );
    assert_eq!(
        segment_key_path("dom", SegmentId(0xab)),
        "keys/dom/seg/000000000000000000000000000000ab"
    );
}
