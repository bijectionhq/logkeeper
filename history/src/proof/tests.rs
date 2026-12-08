//! History proofs over a hand-built history (`IDEAL.md` §0.2, Design Partner
//! Rulings 1, 2, 4, 5): geneses, writer seals, checkpoints and heads laid out
//! as `Log::seal` and the writer lay them out.

use logkeeper_contract::{ColdImage, Cut};
use logkeeper_contract::Zone;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use logkeeper_contract::{
    BatchSeal, CellId, Checkpoint, DbId, DbRef, Digest32, DurablePoint, EndCause,
    FenceCertificate, Head, KeeperId, LOG_FORMAT, LossEvidence, Lsn, Member, NodeId, PoolId,
    Predecessor, Record, RootBasis, SegmentGenesis, SegmentId, SegmentRef, SignKind, Signature,
    SignedFenced, chain_base, chain_fold, chain_fold_leaves, fork_chain, leaf_digest, root_digest,
};
use logkeeper_testkit::TestIdentities;

use super::*;
use logkeeper_contract::{FetchedRoot, RootFetch, Signer};

fn db() -> DbRef {
    DbRef {
        cell: CellId::new("cell").unwrap(),
        pool: PoolId::new("pool").unwrap(),
        db: DbId(7),
    }
}

fn members(first: u128) -> Vec<Member> {
    ["a", "b", "c"]
        .into_iter()
        .zip(first..)
        .map(|(zone, keeper)| Member {
            keeper: KeeperId(keeper),
            zone: Zone::new(zone).unwrap(),
        })
        .collect()
}

/// Every test keeper's CA-bound identity (keepers 1 to 120).
fn ids() -> &'static TestIdentities {
    static IDS: std::sync::OnceLock<TestIdentities> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let ids = TestIdentities::new();
        for k in 1..=120 {
            ids.issue(KeeperId(k));
        }
        ids
    })
}

/// A stand-in sealed record `masking u8 ‖ body` (`body` stands for
/// `nonce ‖ ct ‖ tag`; proofs never open it).
fn sealed(masking: bool, body: &[u8]) -> Record {
    let mut bytes = vec![u8::from(masking)];
    bytes.extend_from_slice(body);
    Record::sealed(bytes, [0; 32]).unwrap()
}

fn rec(bytes: &'static [u8]) -> Record {
    sealed(false, bytes)
}

/// One segment as its writer built it.
struct Seg {
    genesis: SegmentGenesis,
    signer: Signer,
    records: Vec<Record>,
}

impl Seg {
    fn new(writer: u8, base: u64, predecessor: Predecessor) -> Self {
        let signer = Signer::from_seed(&[writer; 32]);
        let genesis = SegmentGenesis {
            format: LOG_FORMAT,
            feed_key: logkeeper_contract::FeedKey::default(),
            db: db(),
            writer: [writer; 32],
            writer_node: NodeId(u128::from(writer)),
            segment_key: signer.public_key(),
            base: Lsn(base),
            predecessor,
            members: members(u128::from(writer) * 10),
            masking_base: Lsn(0),
            nonce: u128::from(writer),
        };
        Self {
            genesis,
            signer,
            records: Vec::new(),
        }
    }

    fn id(&self) -> SegmentId {
        self.genesis.id()
    }

    fn clone_seg_to(&self, n: usize) -> Seg {
        Seg {
            genesis: self.genesis.clone(),
            signer: Signer::from_seed(&[self.genesis.writer[0]; 32]),
            records: self.records[..n].to_vec(),
        }
    }

    fn clone_genesis(&self) -> SegmentGenesis {
        self.genesis.clone()
    }

    /// The chain digest at `at` (`base - 1` up to the last record).
    fn chain(&self, at: u64) -> Digest32 {
        let n = (at + 1 - self.genesis.base.0) as usize;
        chain_fold(chain_base(self.id()), &self.records[..n])
    }

    fn end(&self) -> u64 {
        self.genesis.base.0 - 1 + self.records.len() as u64
    }

    /// The writer's batch seal (`SignKind::Batch`) ending at `last`.
    fn seal(&self, last: u64) -> BatchSeal {
        self.seal_with(&self.signer, last)
    }

    fn seal_with(&self, signer: &Signer, last: u64) -> BatchSeal {
        self.seal_committing(signer, last, last)
    }

    fn seal_committing(&self, signer: &Signer, last: u64, commit: u64) -> BatchSeal {
        let chain = self.chain(last);
        let commit = Lsn(commit);
        // One batch from the segment's base (HEADS-v1: `previous_last`, `previous`).
        let (previous_last, previous) = (self.genesis.base.0 - 1, chain_base(self.id()));
        let len = (last - previous_last) as usize;
        let plain_root = logkeeper_contract::plain_root(
            self.genesis.base,
            self.records[..len].iter().map(|record| record.plain_commit),
        ).unwrap();
        let payload =
            BatchSeal::payload(self.id(), Lsn(last), Lsn(previous_last), &previous, &chain, &plain_root, commit);
        BatchSeal {
            last: Lsn(last),
            previous_last: Lsn(previous_last),
            previous,
            chain,
            plain_root: plain_root,
            commit,
            signature: Signature(signer.sign(SignKind::Batch, &payload)),
        }
    }

    /// The writer's checkpoint seal (`SignKind::Checkpoint`) at `last`.
    fn checkpoint_seal(&self, signer: &Signer, last: u64) -> BatchSeal {
        let chain = self.chain(last);
        let (previous_last, previous) = (self.genesis.base.0 - 1, chain_base(self.id()));
        let len = (last - previous_last) as usize;
        let plain_root = logkeeper_contract::plain_root(
            self.genesis.base,
            self.records[..len].iter().map(|record| record.plain_commit),
        ).unwrap();
        let payload =
            BatchSeal::payload(self.id(), Lsn(last), Lsn(previous_last), &previous, &chain, &plain_root, Lsn(last));
        BatchSeal {
            last: Lsn(last),
            previous_last: Lsn(previous_last),
            previous,
            chain,
            plain_root: plain_root,
            commit: Lsn(last),
            signature: Signature(signer.sign(SignKind::Checkpoint, &payload)),
        }
    }

    /// A `CheckpointEvidence::Committed` checkpoint at `last` for `root`,
    /// backed by the writer's ordinary `BatchSeal` (`SignKind::Batch`).
    fn committed_checkpoint(&self, last: u64, root: &[u8], last_masking: u64) -> Checkpoint {
        Checkpoint::committed(
            &SegmentRef::new(self.genesis.clone()),
            Lsn(last),
            self.chain(last),
            root_digest(root),
            Lsn(last_masking),
            self.seal(last),
        )
    }

    /// A `CheckpointEvidence::Sealed` checkpoint at `end` for `root`.
    fn sealed_checkpoint(&self, end: u64, root: &[u8], last_masking: u64) -> Checkpoint {
        Checkpoint::sealed(
            &SegmentRef::new(self.genesis.clone()),
            Lsn(end),
            self.chain(end),
            root_digest(root),
            Lsn(last_masking),
            self.fence_at(end),
        )
    }

    /// Two members' signed fence replies at the current end.
    fn fence(&self) -> FenceCertificate {
        self.fence_at(self.end())
    }

    /// Two members' signed fence replies at `end`.
    fn fence_at(&self, end: u64) -> FenceCertificate {
        FenceCertificate {
            replies: self.genesis.members[..2]
                .iter()
                .map(|m| {
                    SignedFenced::sign(
                        &ids().issue(m.keeper),
                        self.id(),
                        Lsn(end),
                        self.chain(end),
                        1_000,
                    )
                    .unwrap()
                })
                .collect(),
        }
    }

    /// The root basis of a park or end at `end`.
    fn basis_at(&self, end: u64) -> RootBasis {
        RootBasis::Checkpoint(Box::new(self.sealed_checkpoint(end, b"root", 0)))
    }

    /// The root basis of a park or end at the current end.
    fn sealed(&self) -> RootBasis {
        self.basis_at(self.end())
    }

    /// The successor link at the current end, as a seal records it.
    fn ended(&self) -> Predecessor {
        let end = self.end();
        Predecessor::Segment {
            id: self.id(),
            base: self.genesis.base,
            end: Lsn(end),
            members: self.genesis.members.clone(),
            chain: self.chain(end),
            seal: (end >= self.genesis.base.0).then(|| self.seal(end)),
            fence: self.fence(),
            checkpoint: None,
        }
    }

    /// A proof of the record at `at`, sealed by the batch ending at `sealed`,
    /// with leaf steps up to `sealed`.
    fn proof(
        &self,
        at: u64,
        sealed: u64,
        walk: Vec<SegmentGenesis>,
        anchor: Anchor,
    ) -> InclusionProof {
        let i = (at - self.genesis.base.0) as usize;
        let j = (sealed - self.genesis.base.0) as usize;
        InclusionProof {
            position: Lsn(at),
            record: self.records[i].clone(),
            segment: self.genesis.clone(),
            before: self.chain(at - 1),
            steps: leaf_steps(&self.records[i + 1..=j]),
            seal: self.seal(sealed),
            walk,
            anchor,
            fence: None,
        }
    }

    /// Leaf steps after `at` to the end.
    fn rest(&self, after: u64) -> Vec<Step> {
        let i = (after + 1 - self.genesis.base.0) as usize;
        leaf_steps(&self.records[i..])
    }
}

/// Fetches roots by `(db, digest)`.
struct DbRoots(std::collections::HashMap<(DbRef, [u8; 32]), FetchedRoot>);

impl DbRoots {
    fn new() -> Self {
        Self(std::collections::HashMap::new())
    }

    fn insert(&mut self, bytes: &'static [u8], db: DbRef, through: u64, chain: Digest32, basis: RootBasis) {
        self.0.insert(
            (db.clone(), root_digest(bytes)),
            FetchedRoot {
                bytes: Bytes::from_static(bytes),
                db,
                through: Lsn(through),
                chain,
                basis,
            },
        );
    }

    fn insert_cp(&mut self, bytes: Bytes, cp: &Checkpoint, basis: RootBasis) {
        self.0.insert(
            (cp.db.clone(), root_digest(&bytes)),
            FetchedRoot {
                bytes,
                db: cp.db.clone(),
                through: cp.through,
                chain: cp.chain,
                basis,
            },
        );
    }
}

impl RootFetch for DbRoots {
    fn fetch_root(&self, parent: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0.get(&(parent.clone(), *digest)).cloned()
    }
}

struct CountingRoots {
    roots: DbRoots,
    fetches: AtomicUsize,
    max_fetches: usize,
}

impl RootFetch for CountingRoots {
    fn fetch_root(&self, db: &DbRef, digest: &Digest32) -> Option<FetchedRoot> {
        assert!(self.fetches.fetch_add(1, Ordering::Relaxed) < self.max_fetches);
        self.roots.fetch_root(db, digest)
    }
}

/// S1 (writer 1, records 1..=3) failed over to S2 (writer 2, records 4..=5).
fn failover() -> (Seg, Seg) {
    let mut s1 = Seg::new(1, 1, Predecessor::Empty);
    s1.records = vec![
        rec(b"a"),
        sealed(true, b"m"),
        rec(b"c"),
    ];
    let mut s2 = Seg::new(2, 4, s1.ended());
    s2.records = vec![rec(b"d"), rec(b"e")];
    (s1, s2)
}

/// A cold head parked from `seg` at `through`, with a `Sealed` checkpoint.
fn cold(seg: &Seg, through: u64) -> Head {
    Head::Cold(ColdImage {
        root: Bytes::from_static(b"root"),
        basis: seg.basis_at(through),
        cut: Cut { through: Lsn(through), chain: seg.chain(through), last_masking: Lsn(0) },
    })
}

/// A cold head parked from `seg` at `through`, with a `Sealed` checkpoint,
/// plus a `DbRoots` holding its root object for `Checkpoint::verify`.
fn cold_with_roots(seg: &Seg, through: u64) -> (Head, DbRoots) {
    let head = cold(seg, through);
    let mut roots = DbRoots::new();
    if let Head::Cold(ColdImage {
        basis,
        cut: Cut { through, chain, .. },
        ..
    }) = &head
    {
        roots.insert(b"root", db(), through.0, *chain, basis.clone());
    }
    (head, roots)
}

/// A cold head parked from `seg` at its end.
fn parked(seg: &Seg) -> Head {
    cold(seg, seg.end())
}

#[test]
fn a_record_of_the_hot_segment_verifies() {
    let mut s = Seg::new(1, 1, Predecessor::Empty);
    s.records = vec![rec(b"a"), rec(b"b"), rec(b"c")];
    let head = Head::hot(s.genesis.clone());
    for (at, sealed) in [(1, 2), (2, 2), (3, 3)] {
        let proof = s.proof(at, sealed, vec![], Anchor::Segment);
        assert_eq!(
            proof.verify(&db(), &head, ids()),
            Ok(Verified {
                position: Lsn(at),
                segment: s.id(),
                anchor: Anchor::Segment,
            })
        );
    }
}

#[test]
fn records_verify_after_a_failover_across_two_segments() {
    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    let proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    let proof = s2.proof(4, 5, vec![], Anchor::Segment);
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    let s3 = Seg::new(3, 6, s2.ended());
    let head = Head::hot(s3.genesis.clone());
    let proof = s1.proof(
        1,
        3,
        vec![s2.genesis.clone(), s1.genesis.clone()],
        Anchor::Segment,
    );
    assert!(proof.verify(&db(), &head, ids()).is_ok());
}

#[test]
fn records_below_a_root_verify_by_the_root_chain() {
    let (s1, s2) = failover();
    let cp = s2.sealed_checkpoint(5, b"root", 0);
    let mut roots = DbRoots::new();
    roots.insert(b"root", db(), 5, cp.chain, RootBasis::Checkpoint(Box::new(cp.clone())));

    // Cold at 5: a record in S2, and one in S1 that crosses into S2.
    let head = parked(&s2);
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    assert!(
        proof
            .verify_with(&db(), &head, ids(), &roots, Lsn(0))
            .is_ok()
    );
    // Without `RootFetch`, `Checkpoint::verify` fails closed (`RootUnavailable`).
    assert_eq!(
        proof.verify(&db(), &head, ids()),
        Err(ProofError::RootUnavailable)
    );
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    proof.steps.extend(s2.rest(3));
    assert!(
        proof
            .verify_with(&db(), &head, ids(), &roots, Lsn(0))
            .is_ok()
    );

    // The same proof against `End` with that root.
    let end = Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root")),
        chain: cp.chain,
        basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        cause: EndCause::Terminal {
            last: None,
            memo: Bytes::new(),
        },
        last_masking: Lsn(0),
    };
    assert!(
        proof
            .verify_with(&db(), &end, ids(), &roots, Lsn(0))
            .is_ok()
    );

    // Woken again from `Predecessor::Checkpoint(cp)`: verifies via `Checkpoint::verify(fetch)`.
    let s3 = Seg::new(3, 6, Predecessor::Checkpoint(Box::new(cp)));
    assert!(
        proof
            .verify_with(&db(), &Head::hot(s3.genesis.clone()), ids(), &roots, Lsn(0))
            .is_ok()
    );
    // Without `RootFetch`, the checkpoint's root cannot be fetched.
    assert_eq!(
        proof.verify(&db(), &Head::hot(s3.genesis.clone()), ids()),
        Err(ProofError::RootUnavailable)
    );

    // An end without a root anchors nothing.
    let bare = Head::End {
        end: Lsn(5),
        root: None,
        chain: s2.chain(5),
        basis: s2.sealed(),
        cause: EndCause::Terminal {
            last: None,
            memo: Bytes::new(),
        },
        last_masking: Lsn(0),
    };
    assert_eq!(proof.verify(&db(), &bare, ids()), Err(ProofError::NoAnchor));
}

#[test]
fn a_lost_end_with_a_durable_checkpoint_anchors_proofs_at_its_through() {
    let (s1, mut s2) = failover();
    s2.records.extend([rec(b"f"), rec(b"g")]);
    let cp = s2.committed_checkpoint(5, b"root@5", 2);
    let m = &s2.genesis.members;
    let evidence = LossEvidence {
        keepers: vec![m[0].keeper, m[1].keeper],
        statement: Bytes::from_static(b"terminated"),
    };
    let basis = RootBasis::Lost {
        durable: DurablePoint::Checkpoint(Box::new(cp.clone())),
        evidence: evidence.clone(),
    };
    let end = Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root@5")),
        chain: cp.chain,
        basis: basis.clone(),
        cause: EndCause::Lost { successor: None },
        last_masking: Lsn(2),
    };
    let mut roots = DbRoots::new();
    roots.insert(b"root@5", db(), 5, cp.chain, basis.clone());
    let proof = s2.proof(4, 5, vec![], Anchor::Root);
    assert!(
        proof
            .verify_with(&db(), &end, ids(), &roots, Lsn(0))
            .is_ok()
    );

    let mut across = s1.proof(2, 3, vec![], Anchor::Root);
    across
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    across.steps.extend(leaf_steps(&s2.records[..2]));
    assert!(
        across
            .verify_with(&db(), &end, ids(), &roots, Lsn(0))
            .is_ok()
    );

    // Above the durable checkpoint: lost.
    let mut above = s2.proof(6, 7, vec![], Anchor::Root);
    above.steps.clear();
    above.seal = s2.seal(6);
    assert_eq!(
        above.verify_with(&db(), &end, ids(), &roots, Lsn(0)),
        Err(ProofError::BeyondEnd)
    );

    // A forged durable checkpoint (signed by another key) is refused.
    let mut forged_cp = cp.clone();
    forged_cp.evidence = logkeeper_contract::CheckpointEvidence::Committed {
        genesis: s2.genesis.header(),
        batch_seal: s2.seal_with(&Signer::from_seed(&[99; 32]), 5),
    };
    let forged = Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root@5")),
        chain: cp.chain,
        basis: RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(forged_cp)),
            evidence: evidence.clone(),
        },
        cause: EndCause::Lost { successor: None },
        last_masking: Lsn(2),
    };
    assert_eq!(proof.verify(&db(), &forged, ids()), Err(ProofError::Basis));

    // A SignKind::Checkpoint signature is refused on Committed BatchSeal evidence
    // (must be signed under SignKind::Batch).
    let mut wrong_kind = cp.clone();
    wrong_kind.evidence = logkeeper_contract::CheckpointEvidence::Committed {
        genesis: s2.genesis.header(),
        batch_seal: s2.checkpoint_seal(&s2.signer, 5),
    };
    let wrong_kind_head = Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root@5")),
        chain: cp.chain,
        basis: RootBasis::Lost {
            durable: DurablePoint::Checkpoint(Box::new(wrong_kind)),
            evidence,
        },
        cause: EndCause::Lost { successor: None },
        last_masking: Lsn(2),
    };
    assert_eq!(
        proof.verify(&db(), &wrong_kind_head, ids()),
        Err(ProofError::Basis)
    );

    // A successor woken from the lost root reaches it through its genesis.
    let mut s3 = Seg::new(
        3,
        6,
        Predecessor::Root {
            digest: root_digest(b"root@5"),
            through: Lsn(5),
            chain: cp.chain,
            basis,
        },
    );
    s3.genesis.masking_base = Lsn(2);
    assert!(
        across
            .verify_with(&db(), &Head::hot(s3.genesis.clone()), ids(), &roots, Lsn(0))
            .is_ok()
    );
}

#[test]
fn a_forged_seal_is_refused() {
    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    proof.seal.signature.0[0] ^= 1;
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Seal));
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    proof.seal.chain[0] ^= 1;
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Seal));
    // A Checkpoint signature (`SignKind::Checkpoint`) is refused as a Batch seal.
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    proof.seal = s1.checkpoint_seal(&s1.signer, 3);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Seal));
}

#[test]
fn a_seal_by_another_writer_is_refused() {
    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    proof.seal = s1.seal_with(&s2.signer, 3);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Seal));
}

#[test]
fn a_segment_the_head_does_not_reach_is_refused() {
    let (s1, s2) = failover();
    let mut lost = Seg::new(9, 4, s1.ended());
    lost.records = vec![rec(b"never")];
    let head = Head::hot(s2.genesis.clone());
    let proof = lost.proof(4, 4, vec![], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Unreachable));
    let proof = lost.proof(4, 4, vec![lost.genesis.clone()], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Unreachable));
    let proof = s1.proof(2, 3, vec![s2.genesis.clone()], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Unreachable));
    let proof = s2.proof(4, 5, vec![], Anchor::Segment);
    assert_eq!(
        proof.verify(&db(), &cold(&s2, 5), ids()),
        Err(ProofError::Unreachable)
    );
}

#[test]
fn a_record_past_the_recorded_end_is_refused() {
    let (mut s1, s2) = failover();
    s1.records.push(rec(b"minority"));
    let head = Head::hot(s2.genesis.clone());
    let proof = s1.proof(4, 4, vec![s1.genesis.clone()], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::BeyondEnd));
}

#[test]
fn a_tampered_record_or_flipped_masking_bit_is_refused() {
    use logkeeper_contract::{Key32, open_record_payload, seal_record_payload};

    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    let (cold_s1, roots_s1) = cold_with_roots(&s1, 3);
    let genuine = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert!(genuine.record.masking, "position 2 is a masking record");
    assert!(genuine.verify(&db(), &head, ids()).is_ok());
    // Each tampering, against a segment anchor and a root anchor.
    let tampered = |change: &dyn Fn(&mut Record)| {
        let mut by_segment = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
        change(&mut by_segment.record);
        let mut by_root = s1.proof(2, 3, vec![], Anchor::Root);
        change(&mut by_root.record);
        [
            by_segment.verify(&db(), &head, ids()),
            by_root.verify_with(&db(), &cold_s1, ids(), &roots_s1, Lsn(0)),
        ]
    };
    // Plain ciphertext_leaf binds the sealed bytes: altering them fails the chain check.
    assert_eq!(
        tampered(&|r| *r = sealed(true, b"tampered")),
        [Err(ProofError::Chain), Err(ProofError::Chain)]
    );
    // The masking bit flipped alone disagrees with the sealed bytes' leading byte.
    assert_eq!(
        tampered(&|r| r.masking = !r.masking),
        [Err(ProofError::Masking), Err(ProofError::Masking)]
    );
    // Flipped with its leading byte, the leaf (so the chain) no longer holds.
    assert_eq!(
        tampered(&|r| *r = sealed(!r.masking, &r.bytes[1..])),
        [Err(ProofError::Chain), Err(ProofError::Chain)]
    );
    // A leading byte that is no masking bit at all.
    assert_eq!(
        tampered(&|r| r.bytes = Bytes::from_static(b"\x02m")),
        [Err(ProofError::Masking), Err(ProofError::Masking)]
    );

    // The masking bit is also bound in the AES-256-GCM AAD (`payload_aad`):
    // opening a sealed record with a flipped masking bit is refused.
    let key = Key32::random().unwrap();
    let seg_id = s1.id();
    let sealed = seal_record_payload(&key, seg_id, Lsn(2), true, b"masking-payload").unwrap();
    assert_eq!(
        open_record_payload(&key, seg_id, Lsn(2), true, &sealed).unwrap(),
        b"masking-payload"
    );
    assert!(open_record_payload(&key, seg_id, Lsn(2), false, &sealed).is_err());
}

#[test]
fn a_chain_that_is_not_a_prefix_of_the_root_is_refused() {
    let (s1, s2) = failover();
    let (cold_s2_5, roots_s2_5) = cold_with_roots(&s2, 5);
    let proof = s1.proof(2, 3, vec![], Anchor::Root);
    assert_eq!(
        proof.verify_with(&db(), &cold_s2_5, ids(), &roots_s2_5, Lsn(0)),
        Err(ProofError::Chain)
    );
    let mut other = Seg::new(2, 4, s1.ended());
    other.records = vec![rec(b"d"), rec(b"x")];
    let (cold_other, roots_other) = cold_with_roots(&other, 5);
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    proof.steps.extend(s2.rest(3));
    assert_eq!(
        proof.verify_with(&db(), &cold_other, ids(), &roots_other, Lsn(0)),
        Err(ProofError::Chain)
    );
    let (cold_s2_4, roots_s2_4) = cold_with_roots(&s2, 4);
    let proof = s2.proof(5, 5, vec![], Anchor::Root);
    assert_eq!(
        proof.verify_with(&db(), &cold_s2_4, ids(), &roots_s2_4, Lsn(0)),
        Err(ProofError::BeyondEnd)
    );
}

#[test]
fn another_database_is_refused() {
    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    let proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    let mut other = db();
    other.db = DbId(8);
    assert_eq!(proof.verify(&other, &head, ids()), Err(ProofError::Genesis));
}

#[test]
fn proofs_round_trip_and_refuse_old_version_tag() {
    let (s1, s2) = failover();
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    proof.steps.extend(s2.rest(3));
    let bytes = proof.bytes();
    assert!(bytes.starts_with(PROOF_TAG));
    assert_eq!(InclusionProof::decode(&bytes), Ok(proof.clone()));
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(InclusionProof::decode(&trailing), Err(ProofError::Encoding));
    assert_eq!(
        InclusionProof::decode(&bytes[..bytes.len() - 1]),
        Err(ProofError::Encoding)
    );
    let mut old = b"logkeeper/proof/v18\0".to_vec();
    old.extend_from_slice(&bytes[PROOF_TAG.len()..]);
    assert_eq!(InclusionProof::decode(&old), Err(ProofError::Encoding));
    // The record is encoded as its sealed bytes alone; a leading byte that
    // is no masking bit does not decode.
    let mut bad = proof.clone();
    bad.record.bytes = Bytes::from_static(b"\x02m");
    assert_eq!(InclusionProof::decode(&bad.bytes()), Err(ProofError::Encoding));
    let (cold_s2_5, roots_s2_5) = cold_with_roots(&s2, 5);
    assert!(
        InclusionProof::decode(&bytes)
            .unwrap()
            .verify_with(&db(), &cold_s2_5, ids(), &roots_s2_5, Lsn(0))
            .is_ok()
    );
}

#[test]
fn a_link_whose_end_is_not_its_fence_certificates_is_refused() {
    let (s1, s2) = failover();
    let mut early = Seg::new(2, 3, s1.ended());
    if let Predecessor::Segment {
        end, chain, seal, ..
    } = &mut early.genesis.predecessor
    {
        *end = Lsn(2);
        *chain = s1.chain(2);
        *seal = Some(s1.seal(2));
    }
    let head = Head::hot(early.genesis.clone());
    let proof = s1.proof(2, 2, vec![s1.genesis.clone()], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Fence));

    let mut forged = s2.clone_genesis();
    if let Predecessor::Segment { fence, .. } = &mut forged.predecessor {
        fence.replies[1].signature.signature[0] ^= 1;
    }
    let proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert_eq!(
        proof.verify(&db(), &Head::hot(forged), ids()),
        Err(ProofError::Fence)
    );

    let mut thin = s2.clone_genesis();
    if let Predecessor::Segment { fence, .. } = &mut thin.predecessor {
        fence.replies.truncate(1);
    }
    assert_eq!(
        proof.verify(&db(), &Head::hot(thin), ids()),
        Err(ProofError::Fence)
    );

    // A parked head whose `through` is below its certificate's max.
    let mut low = parked(&s2);
    if let Head::Cold(ColdImage { cut: Cut { through, chain, .. }, .. }) = &mut low {
        *through = Lsn(4);
        *chain = s2.chain(4);
    }
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.clear();
    let (cold_s2_4, roots_s2_4) = cold_with_roots(&s2, 4);
    assert!(
        proof
            .verify_with(&db(), &cold_s2_4, ids(), &roots_s2_4, Lsn(0))
            .is_ok()
    );
    assert_eq!(
        proof.verify_with(&db(), &low, ids(), &roots_s2_4, Lsn(0)),
        Err(ProofError::Basis)
    );
}

#[test]
fn a_proof_of_an_uncommitted_position_is_refused_even_in_the_head_segment() {
    let mut s = Seg::new(1, 1, Predecessor::Empty);
    s.records = vec![rec(b"a"), rec(b"b"), rec(b"c")];
    let head = Head::hot(s.genesis.clone());
    let mut proof = s.proof(2, 3, vec![], Anchor::Segment);
    proof.seal = s.seal_committing(&s.signer, 3, 1);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Uncommitted));

    let mut first = s.proof(1, 3, vec![], Anchor::Segment);
    first.seal = proof.seal;
    assert!(first.verify(&db(), &head, ids()).is_ok());

    proof.seal = s.seal_committing(&s.signer, 3, 2);
    assert!(proof.verify(&db(), &head, ids()).is_ok());

    proof.seal = s.seal_committing(&s.signer, 3, 1);
    proof.fence = Some(s.fence());
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    let bytes = proof.bytes();
    assert_eq!(InclusionProof::decode(&bytes), Ok(proof.clone()));

    let mut short = s.fence();
    short.replies.truncate(1);
    proof.fence = Some(short);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Uncommitted));

    let mut low = s.clone_seg_to(1);
    low.records.truncate(1);
    proof.fence = Some(low.fence());
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Uncommitted));
}

#[test]
fn a_root_whose_basis_does_not_hold_anchors_nothing() {
    let (s1, s2) = failover();
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    let (parked_s2, roots_s2) = cold_with_roots(&s2, 5);
    assert!(
        proof
            .verify_with(&db(), &parked_s2, ids(), &roots_s2, Lsn(0))
            .is_ok()
    );

    let mut other = Seg::new(9, 4, s1.ended());
    other.records = vec![rec(b"d"), rec(b"x")];
    let mut orphan = other.proof(4, 4, vec![], Anchor::Root);
    orphan.steps.extend(other.rest(4));
    let end = |chain, basis, cause| Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root")),
        chain,
        basis,
        cause,
        last_masking: Lsn(0),
    };
    let terminal = || EndCause::Terminal {
        last: None,
        memo: Bytes::new(),
    };
    assert_eq!(
        orphan.verify(&db(), &end(other.chain(5), s2.sealed(), terminal()), ids()),
        Err(ProofError::Basis)
    );
    assert!(
        proof
            .verify_with(
                &db(),
                &end(s2.chain(5), s2.sealed(), terminal()),
                ids(),
                &roots_s2,
                Lsn(0)
            )
            .is_ok()
    );
    let stripped = Head::Cold(ColdImage {
        root: Bytes::from_static(b"root"),
        basis: RootBasis::Empty,
        cut: Cut { through: Lsn(5), chain: s2.chain(5), last_masking: Lsn(0) },
    });
    assert_eq!(proof.verify(&db(), &stripped, ids()), Err(ProofError::Basis));
    assert_eq!(
        proof.verify(&db(), &end(s2.chain(5), s2.sealed(), EndCause::Lost { successor: None }), ids()),
        Err(ProofError::Basis)
    );

    let mut thin = s2.fence_at(3);
    thin.replies.truncate(1);
    let bad_end_cp = Checkpoint::sealed(
        &SegmentRef::new(s2.genesis.clone()),
        Lsn(3),
        chain_base(s2.id()),
        root_digest(b"r"),
        Lsn(0),
        thin,
    );
    let bad_end = Head::End {
        end: Lsn(3),
        root: Some(Bytes::from_static(b"r")),
        chain: chain_base(s2.id()),
        basis: RootBasis::Checkpoint(Box::new(bad_end_cp)),
        cause: EndCause::Terminal {
            last: None,
            memo: Bytes::new(),
        },
        last_masking: Lsn(0),
    };
    let mut early = s1.proof(2, 3, vec![], Anchor::Root);
    early
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    assert_eq!(early.verify(&db(), &bad_end, ids()), Err(ProofError::Fence));
}

#[test]
fn a_reroot_anchors_proofs_through_its_folded_leaves() {
    let (_, s2) = failover();
    let prev = s2.sealed_checkpoint(5, b"root", 0);
    let folded = vec![leaf_digest(&rec(b"f")), leaf_digest(&rec(b"g"))];
    let chain = chain_fold_leaves(prev.chain, &folded);
    let basis = RootBasis::Reroot {
        prev: Box::new(prev.clone()),
        leaves: folded.clone(),
    };
    let mut roots = DbRoots::new();
    roots.insert(b"root", db(), 5, prev.chain, RootBasis::Checkpoint(Box::new(prev)));

    let restored = |chain| Head::Cold(ColdImage {
        root: Bytes::from_static(b"restored"),
        basis: basis.clone(),
        cut: Cut { through: Lsn(7), chain, last_masking: Lsn(0) },
    });
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    proof
        .steps
        .extend(folded.iter().map(|leaf| Step::Leaf(*leaf)));
    assert!(
        proof
            .verify_with(&db(), &restored(chain), ids(), &roots, Lsn(0))
            .is_ok()
    );
    // Without fetching `prev.root`, `Checkpoint::verify` refuses.
    assert_eq!(
        proof.verify(&db(), &restored(chain), ids()),
        Err(ProofError::RootUnavailable)
    );
    // A restore that rewrote: its chain is not the fold.
    let rewritten = chain_fold_leaves(
        s2.chain(4),
        &[leaf_digest(&rec(b"x")), folded[0], folded[1]],
    );
    assert_eq!(
        proof.verify_with(&db(), &restored(rewritten), ids(), &roots, Lsn(0)),
        Err(ProofError::Basis)
    );
}

/// Design Partner Ruling 1 & 2:
/// - Fork child's chain is seeded by `fork_chain(&parent, cap)` and its
///   `masking_base = min(parent.last_masking, cap)`.
/// - Inherited records are proved directly through `parent` with `p <= cap`,
///   using the fork basis carried by the head.
/// - Records above `cap` are refused with `BeyondEnd`.
#[test]
fn inherited_records_verify_directly_through_parent_checkpoint() {
    let (_, s2) = failover();
    let child = DbRef {
        db: DbId(8),
        ..db()
    };
    let parent_cp = s2.sealed_checkpoint(5, b"parent-root", 2);
    let mut roots = DbRoots::new();
    roots.insert(
        b"parent-root",
        db(),
        5,
        parent_cp.chain,
        RootBasis::Checkpoint(Box::new(parent_cp.clone())),
    );
    let child_head = |cap: u64| Head::Cold(ColdImage {
        root: Bytes::from_static(b"child-root"),
        basis: RootBasis::Fork {
            parent: Box::new(parent_cp.clone()),
            cap: Lsn(cap),
        },
        cut: Cut { through: Lsn(cap), chain: fork_chain(&parent_cp, Lsn(cap)), last_masking: parent_cp.last_masking.min(Lsn(cap)) },
    });

    // At cap = 4 (< parent.through = 5): record 4 extends to parent's chain at 5.
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    assert!(
        proof
            .verify_with(&child, &child_head(4), ids(), &roots, Lsn(0))
            .is_ok()
    );
    // Without RootFetch, parent checkpoint cannot be fetched.
    assert_eq!(
        proof.verify(&child, &child_head(4), ids()),
        Err(ProofError::RootUnavailable)
    );
    // Stopping at cap (4) does not reach parent's checkpoint chain at 5.
    let short = s2.proof(4, 4, vec![], Anchor::Root);
    assert_eq!(
        short.verify_with(&child, &child_head(4), ids(), &roots, Lsn(0)),
        Err(ProofError::Chain)
    );
    // Record 5 > cap 4: refused as BeyondEnd.
    let above = s2.proof(5, 5, vec![], Anchor::Root);
    assert_eq!(
        above.verify_with(&child, &child_head(4), ids(), &roots, Lsn(0)),
        Err(ProofError::BeyondEnd)
    );
    // Lying parent root digest or chain in RootFetch is refused as ForkParent.
    let mut swapped = DbRoots::new();
    swapped.0.insert(
        (db(), root_digest(b"parent-root")),
        FetchedRoot {
            bytes: Bytes::from_static(b"other-bytes"),
            db: db(),
            through: Lsn(5),
            chain: parent_cp.chain,
            basis: RootBasis::Checkpoint(Box::new(parent_cp.clone())),
        },
    );
    assert_eq!(
        proof.verify_with(&child, &child_head(4), ids(), &swapped, Lsn(0)),
        Err(ProofError::ForkParent)
    );
}

/// Nineteen intermediate children woke and parked, and the twentieth is cold.
/// After declared loss, each child can adopt its surviving fork basis in a
/// new pool. Every edge still inherits the original database's record.
fn unmaterialized_forks(loss: Option<&LossEvidence>) -> (DbRef, Head, DbRoots, InclusionProof) {
    let (_, ancestor) = failover();
    let mut previous = ancestor.sealed_checkpoint(5, b"ancestor-root", 2);
    let mut roots = DbRoots::new();
    roots.insert_cp(
        Bytes::from_static(b"ancestor-root"),
        &previous,
        RootBasis::Checkpoint(Box::new(previous.clone())),
    );
    let cap = Lsn(5);
    let fork_basis = |parent| {
        let parent = Box::new(parent);
        match loss {
            Some(evidence) => RootBasis::Lost {
                durable: DurablePoint::Fork { parent, cap },
                evidence: evidence.clone(),
            },
            None => RootBasis::Fork { parent, cap },
        }
    };
    let mut walk = Vec::new();
    for level in 1..20 {
        let mut segment = Seg::new(
            3,
            6,
            Predecessor::Root {
                digest: root_digest(format!("fork-root-{level}").as_bytes()),
                through: cap,
                chain: fork_chain(&previous, cap),
                basis: fork_basis(previous.clone()),
            },
        );
        segment.genesis.db.db = DbId(100 + level);
        segment.genesis.masking_base = previous.last_masking.min(cap);
        segment.records = vec![rec(b"child-rec")];
        let parked_root = Bytes::from(format!("parked-root-{level}"));
        previous = segment.sealed_checkpoint(6, &parked_root, segment.genesis.masking_base.0);
        roots.insert_cp(
            parked_root,
            &previous,
            RootBasis::Checkpoint(Box::new(previous.clone())),
        );
        walk.push(segment.genesis);
    }
    walk.reverse();

    let leaf = DbRef {
        db: DbId(120),
        ..db()
    };
    let cut = Cut {
        through: cap,
        chain: fork_chain(&previous, cap),
        last_masking: previous.last_masking.min(cap),
    };
    let head = Head::Cold(ColdImage {
        root: Bytes::from_static(b"leaf-root"),
        basis: fork_basis(previous),
        cut,
    });
    let mut proof = ancestor.proof(4, 4, walk, Anchor::Root);
    proof.steps.extend(ancestor.rest(4));
    (leaf, head, roots, proof)
}

#[test]
fn an_inherited_record_verifies_through_twenty_forks() {
    let (leaf, head, roots, proof) = unmaterialized_forks(None);
    let proof = InclusionProof::decode(&proof.bytes()).unwrap();
    let verified = Verified {
        position: Lsn(4),
        segment: proof.segment.id(),
        anchor: Anchor::Root,
    };
    assert_eq!(
        proof.verify_with(&leaf, &head, ids(), &roots, Lsn(0)),
        Ok(verified),
    );

    let Head::Cold(ColdImage {
        root,
        basis: RootBasis::Fork { parent, cap },
        cut: Cut { through, chain, last_masking },
    }) = head
    else {
        unreachable!();
    };
    let lost = Head::End {
        end: through,
        root: Some(root),
        chain,
        basis: RootBasis::Lost {
            durable: DurablePoint::Fork { parent, cap },
            evidence: LossEvidence {
                keepers: vec![KeeperId(1), KeeperId(2)],
                statement: Bytes::from_static(b"lost"),
            },
        },
        cause: EndCause::Lost { successor: None },
        last_masking,
    };
    assert_eq!(
        proof.verify_with(&leaf, &lost, ids(), &roots, Lsn(0)),
        Ok(verified),
    );
}

#[test]
fn an_honest_declared_loss_descent_reaches_the_fetch_bound() {
    let loss = LossEvidence {
        keepers: vec![KeeperId(1), KeeperId(2)],
        statement: Bytes::from_static(b"lost"),
    };
    let (child, head, roots, proof) = unmaterialized_forks(Some(&loss));
    let proof = InclusionProof::decode(&proof.bytes()).unwrap();
    assert_eq!(proof.walk.len(), 19);
    // The head and descent each fetch the first parent. Every walk entry
    // supplies one more loss fork, and the leaf steps fetch nothing.
    let expected_fetches = 2 + proof.walk.len();
    let roots = CountingRoots {
        roots,
        fetches: AtomicUsize::new(0),
        max_fetches: expected_fetches,
    };
    assert_eq!(
        proof.verify_with(&child, &head, ids(), &roots, Lsn(0)),
        Ok(Verified {
            position: proof.position,
            segment: proof.segment.id(),
            anchor: Anchor::Root,
        }),
    );
    assert_eq!(roots.fetches.load(Ordering::Relaxed), expected_fetches);
}

#[test]
fn a_truncated_or_reordered_fork_walk_is_refused() {
    let (leaf, head, mut roots, mut proof) = unmaterialized_forks(None);
    // The root source's advertised fork still needs the checkpoint's genesis.
    let oldest = proof.walk.last().unwrap();
    let Predecessor::Root { basis, .. } = &oldest.predecessor else {
        unreachable!();
    };
    let root = roots.0.values_mut().find(|root| root.db == oldest.db).unwrap();
    root.basis = basis.clone();
    assert!(proof.verify_with(&leaf, &head, ids(), &roots, Lsn(0)).is_ok());

    proof.walk.truncate(proof.walk.len() - 1);
    assert_eq!(
        proof.verify_with(&leaf, &head, ids(), &roots, Lsn(0)),
        Err(ProofError::Unreachable),
    );
    proof.walk.swap(0, 1);
    assert_eq!(
        proof.verify_with(&leaf, &head, ids(), &roots, Lsn(0)),
        Err(ProofError::Unreachable),
    );
}

#[test]
fn a_fetched_root_cycle_exhausts_the_proof_budget() {
    // The fetched root refers back to the same checkpoint through a reroot.
    // The proof supplies no walk or chain steps, so only two fetches are allowed.
    let mut parent = Seg::new(1, 1, Predecessor::Empty);
    parent.genesis.db.db = DbId(8);
    parent.records.push(rec(b"parent"));
    let cp = parent.committed_checkpoint(1, b"parent-root", 0);
    let mut roots = DbRoots::new();
    roots.insert_cp(
        Bytes::from_static(b"parent-root"),
        &cp,
        RootBasis::Reroot {
            prev: Box::new(cp.clone()),
            leaves: Vec::new(),
        },
    );
    let roots = CountingRoots {
        roots,
        fetches: AtomicUsize::new(0),
        max_fetches: 2,
    };
    let cap = cp.through;
    let chain = fork_chain(&cp, cap);
    let head = Head::Cold(ColdImage {
        root: Bytes::from_static(b"child-root"),
        basis: RootBasis::Fork {
            parent: Box::new(cp),
            cap,
        },
        cut: Cut { through: cap, chain, last_masking: Lsn(0) },
    });
    let mut ancestor = Seg::new(2, 1, Predecessor::Empty);
    ancestor.records.push(rec(b"ancestor"));
    let proof = ancestor.proof(1, 1, Vec::new(), Anchor::Root);
    let child = DbRef {
        db: DbId(9),
        ..db()
    };
    assert_eq!(
        proof.verify_with(&child, &head, ids(), &roots, Lsn(0)),
        Err(ProofError::RootFetchBudget),
    );
    assert_eq!(roots.fetches.load(Ordering::Relaxed), 2);
}

/// A fork from an awake parent's `Committed` checkpoint (flush root `F`) works
/// identically to a `Sealed` checkpoint, and respects the caller's minimum position.
#[test]
fn a_fork_from_an_awake_parents_committed_checkpoint() {
    let (s1, mut s2) = failover();
    s2.records.push(rec(b"f"));
    let child = DbRef {
        db: DbId(8),
        ..db()
    };
    let f_cp = s2.committed_checkpoint(5, b"F", 2);
    let mut roots = DbRoots::new();
    roots.insert(
        b"F",
        db(),
        5,
        f_cp.chain,
        RootBasis::Checkpoint(Box::new(f_cp.clone())),
    );
    let head = Head::Cold(ColdImage {
        root: Bytes::from_static(b"child-root"),
        basis: RootBasis::Fork {
            parent: Box::new(f_cp.clone()),
            cap: Lsn(4),
        },
        cut: Cut { through: Lsn(4), chain: fork_chain(&f_cp, Lsn(4)), last_masking: Lsn(2) },
    });
    assert_eq!(head.check_basis(&child, ids(), Some(&roots)), Ok(()));

    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(leaf_steps(&s2.records[1..2]));
    assert!(
        proof
            .verify_with(&child, &head, ids(), &roots, Lsn(1))
            .is_ok()
    );
    assert_eq!(
        proof.verify_with(&child, &head, ids(), &roots, Lsn(5)),
        Err(ProofError::HistoryWindow)
    );

    let mut across = s1.proof(2, 3, vec![], Anchor::Root);
    across
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    across.steps.extend(leaf_steps(&s2.records[..2]));
    assert!(
        across
            .verify_with(&child, &head, ids(), &roots, Lsn(0))
            .is_ok()
    );

    let mut above = s2.proof(5, 5, vec![], Anchor::Root);
    above.steps.clear();
    assert_eq!(
        above.verify_with(&child, &head, ids(), &roots, Lsn(0)),
        Err(ProofError::BeyondEnd)
    );
}

/// After 40 handovers, each carrying a handover `Checkpoint` in
/// `Predecessor::Segment.checkpoint`, a record of the first segment verifies
/// against the Hot head by chain extension to the newest checkpoint (one hop
/// from the head).
#[test]
fn a_record_forty_handovers_back_verifies_against_the_newest_checkpoint() {
    let mut segments = vec![Seg::new(1, 1, Predecessor::Empty)];
    segments[0].records = vec![rec(b"a"), rec(b"b")];
    let mut roots = DbRoots::new();
    for k in 1..=40u8 {
        let previous = segments.last().unwrap();
        let end = previous.end();
        let root_bytes = Bytes::from(format!("flush-{k}"));
        let cp = previous.committed_checkpoint(end, &root_bytes, 0);
        roots.insert_cp(
            root_bytes,
            &cp,
            RootBasis::Checkpoint(Box::new(cp.clone())),
        );
        let mut link = previous.ended();
        if let Predecessor::Segment { checkpoint: c, .. } = &mut link {
            *c = Some(Box::new(cp));
        }
        let mut next = Seg::new(k + 1, end + 1, link);
        next.records = vec![rec(b"x"), rec(b"y")];
        assert!(next.genesis.well_formed());
        segments.push(next);
    }
    let head = Head::hot(segments[40].genesis.clone());
    let mut proof = segments[0].proof(1, 2, vec![], Anchor::Root);
    for seg in &segments[1..40] {
        proof
            .steps
            .push(Step::Genesis(Box::new(seg.genesis.clone())));
        proof.steps.extend(leaf_steps(&seg.records));
    }
    assert_eq!(
        proof.verify_with(&db(), &head, ids(), &roots, Lsn(1)),
        Ok(Verified {
            position: Lsn(1),
            segment: segments[0].id(),
            anchor: Anchor::Root,
        })
    );
    assert_eq!(
        proof.verify_with(&db(), &head, ids(), &roots, Lsn(2)),
        Err(ProofError::HistoryWindow)
    );
    let mut short = proof.clone();
    short.steps.pop();
    assert_eq!(
        short.verify_with(&db(), &head, ids(), &roots, Lsn(0)),
        Err(ProofError::Chain)
    );
}

/// A pool move: the database ends in pool `pool` and is adopted into
/// `pool-b` with the old pool's checkpoint as its basis. Records written in
/// the old pool stay the database's own (same cell and id; the pool is
/// placement), anchored by the moved head, its next segment, and a later
/// checkpoint taken in the new pool.
#[test]
fn proofs_anchor_across_a_database_moved_to_another_pool() {
    let (s1, s2) = failover();
    let cp = s2.sealed_checkpoint(5, b"root", 0);
    let mut roots = DbRoots::new();
    roots.insert(b"root", db(), 5, cp.chain, RootBasis::Checkpoint(Box::new(cp.clone())));
    let moved = DbRef {
        pool: PoolId::new("pool-b").unwrap(),
        ..db()
    };

    // A record of S1, crossing into S2, up to the moved checkpoint.
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    proof.steps.extend(s2.rest(3));

    // (1) The adopted cold head in the new pool.
    let adopted = Head::Cold(ColdImage {
        root: Bytes::from_static(b"root"),
        basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        cut: Cut { through: Lsn(5), chain: cp.chain, last_masking: Lsn(0) },
    });
    assert!(proof.verify_with(&moved, &adopted, ids(), &roots, Lsn(0)).is_ok());

    // (2) Woken in the new pool from `Predecessor::Checkpoint(cp)`.
    let mut s3 = Seg::new(3, 6, Predecessor::Checkpoint(Box::new(cp.clone())));
    s3.genesis.db = moved.clone();
    s3.records = vec![rec(b"f"), rec(b"g")];
    assert!(s3.genesis.well_formed());
    assert!(
        proof
            .verify_with(&moved, &Head::hot(s3.genesis.clone()), ids(), &roots, Lsn(0))
            .is_ok()
    );

    // (3) Parked again in the new pool: the S1 record crosses S2 and S3.
    let cp3 = s3.sealed_checkpoint(7, b"root3", 0);
    roots.insert(
        b"root3",
        moved.clone(),
        7,
        cp3.chain,
        RootBasis::Checkpoint(Box::new(cp3.clone())),
    );
    let chain = cp3.chain;
    let parked = Head::Cold(ColdImage {
        root: Bytes::from_static(b"root3"),
        basis: RootBasis::Checkpoint(Box::new(cp3)),
        cut: Cut { through: Lsn(7), chain, last_masking: Lsn(0) },
    });
    let mut across = proof.clone();
    across
        .steps
        .push(Step::Genesis(Box::new(s3.genesis.clone())));
    across.steps.extend(s3.rest(5));
    assert!(across.verify_with(&moved, &parked, ids(), &roots, Lsn(0)).is_ok());

    // Another cell, or another database id, is still refused.
    let other_cell = DbRef {
        cell: CellId::new("cell-b").unwrap(),
        ..moved.clone()
    };
    assert!(proof.verify_with(&other_cell, &adopted, ids(), &roots, Lsn(0)).is_err());
    let other_db = DbRef {
        db: DbId(8),
        ..moved
    };
    assert!(proof.verify_with(&other_db, &adopted, ids(), &roots, Lsn(0)).is_err());
}

/// TM4 (API-v1 §2.6): a terminal end from Hot anchors proofs at its fenced
/// final segment (`last`), capped at `end`, and walks down from it exactly
/// as from a hot genesis. A record above `end` (one a minority accepted) is
/// refused, and a rootless end of any other cause still anchors nothing.
#[test]
fn a_record_of_a_terminal_log_proves_through_its_last_segment() {
    let (s1, mut s2) = failover();
    let end = s2.end();
    let terminal = |last: &Seg| Head::End {
        end: Lsn(end),
        root: None,
        chain: last.chain(end),
        basis: last.basis_at(end),
        cause: EndCause::Terminal {
            last: Some(Box::new(last.genesis.clone())),
            memo: Bytes::new(),
        },
        last_masking: Lsn(0),
    };
    let head = terminal(&s2);
    // A record of the final segment.
    assert_eq!(
        s2.proof(4, end, vec![], Anchor::Segment).verify(&db(), &head, ids()),
        Ok(Verified {
            position: Lsn(4),
            segment: s2.id(),
            anchor: Anchor::Segment,
        })
    );
    // A record of its predecessor, walked down from `last`.
    let proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    // A minority record above the final cut is never proved.
    s2.records.push(rec(b"minority"));
    let above = s2.proof(end + 1, end + 1, vec![], Anchor::Segment);
    assert_eq!(above.verify(&db(), &terminal(&s2), ids()), Err(ProofError::BeyondEnd));
    // A rootless end of another cause anchors nothing.
    let lost = Head::End {
        end: Lsn(end),
        root: None,
        chain: s2.chain(end),
        basis: RootBasis::Lost {
            durable: DurablePoint::Empty,
            evidence: LossEvidence {
                keepers: vec![KeeperId(1), KeeperId(2)],
                statement: Bytes::from_static(b"lost"),
            },
        },
        cause: EndCause::Lost { successor: None },
        last_masking: Lsn(0),
    };
    assert_eq!(
        s2.proof(4, end, vec![], Anchor::Segment).verify(&db(), &lost, ids()),
        Err(ProofError::NoAnchor)
    );
}

#[test]
fn split_proofs_are_anchored_by_the_fenced_header() {
    let (s1, mut s2) = failover();
    let end = s2.end();
    let head = Head::End {
        end: Lsn(end),
        root: None,
        chain: s2.chain(end),
        basis: s2.basis_at(end),
        cause: EndCause::Split { successors: Vec::new() },
        last_masking: Lsn(0),
    };
    assert!(s2.proof(4, end, vec![], Anchor::Segment).verify(&db(), &head, ids()).is_ok());
    let walk = vec![s2.genesis.clone(), s1.genesis.clone()];
    assert!(s1.proof(2, 3, walk, Anchor::Segment).verify(&db(), &head, ids()).is_ok());
    let missing = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert_eq!(missing.verify(&db(), &head, ids()), Err(ProofError::Genesis));
    s2.records.push(rec(b"minority"));
    let above = s2.proof(end + 1, end + 1, vec![], Anchor::Segment);
    assert_eq!(above.verify(&db(), &head, ids()), Err(ProofError::BeyondEnd));
}
