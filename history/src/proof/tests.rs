//! History proofs over a hand-built history: geneses, writer seals and
//! head values laid out as `Log::seal` and the writer lay them out.

use bytes::Bytes;
use journal_contract::next::log::{
    BatchSeal, CellId, DbId, DbRef, Digest32, EMPTY_CHAIN, FenceCertificate, ForkFrom, Head, KeeperId,
    LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor, Record, RootBasis, SegmentGenesis,
    SegmentId, SegmentRef, Signature, SignedFenced, chain_base, chain_fold, root_digest,
    identity::TestIdentities,
};

use super::*;
use crate::Signer;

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
            zone: zone.to_owned(),
        })
        .collect()
}

/// Every test keeper's CA-bound identity (keepers 1 to 12).
fn ids() -> &'static TestIdentities {
    static IDS: std::sync::OnceLock<TestIdentities> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        let ids = TestIdentities::new();
        for k in 1..=12 {
            ids.issue(KeeperId(k));
        }
        ids
    })
}

fn rec(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes))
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

    /// The same segment holding its first `n` records (the writer's view
    /// earlier on).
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

    /// The chain digest at `at` (`base − 1` up to the last record).
    fn chain(&self, at: u64) -> Digest32 {
        let n = (at + 1 - self.genesis.base.0) as usize;
        chain_fold(chain_base(self.id()), &self.records[..n])
    }

    fn end(&self) -> u64 {
        self.genesis.base.0 - 1 + self.records.len() as u64
    }

    /// The writer's durable seal (a flush root's) at `last`, with `commit =
    /// last`: the durable context, not a batch seal's.
    fn durable(&self, signer: &Signer, last: u64) -> BatchSeal {
        let chain = self.chain(last);
        BatchSeal {
            last: Lsn(last),
            chain,
            commit: Lsn(last),
            signature: Signature(signer.sign(&BatchSeal::durable_message(
                self.id(),
                Lsn(last),
                &chain,
                Lsn(last),
            ))),
        }
    }

    /// The writer's seal of the batch ending at `last`.
    fn seal(&self, last: u64) -> BatchSeal {
        self.seal_with(&self.signer, last)
    }

    fn seal_with(&self, signer: &Signer, last: u64) -> BatchSeal {
        self.seal_committing(signer, last, last)
    }

    /// The writer's seal of the batch ending at `last`, signed when its
    /// commit index was `commit`.
    fn seal_committing(&self, signer: &Signer, last: u64, commit: u64) -> BatchSeal {
        let chain = self.chain(last);
        let commit = Lsn(commit);
        BatchSeal {
            last: Lsn(last),
            chain,
            commit,
            signature: Signature(signer.sign(&BatchSeal::message(
                self.id(),
                Lsn(last),
                &chain,
                commit,
            ))),
        }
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
        RootBasis::sealed(
            &SegmentRef::new(self.genesis.clone()),
            Lsn(end),
            self.fence_at(end),
        )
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

    /// A proof of the record at `at`, sealed by the batch ending at
    /// `sealed`, with leaf steps up to `sealed`.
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

fn root_pred(through: u64, chain: Digest32, basis: RootBasis) -> Predecessor {
    Predecessor::Root {
        digest: root_digest(b"root"),
        through: Lsn(through),
        chain,
        basis,
    }
}

/// S1 (writer 1, records 1..=3) failed over to S2 (writer 2, records 4..=5).
fn failover() -> (Seg, Seg) {
    let mut s1 = Seg::new(1, 1, root_pred(0, EMPTY_CHAIN, RootBasis::Empty));
    s1.records = vec![
        rec(b"a"),
        Record::masking(Bytes::from_static(b"m")),
        rec(b"c"),
    ];
    let mut s2 = Seg::new(2, 4, s1.ended());
    s2.records = vec![rec(b"d"), rec(b"e")];
    (s1, s2)
}

/// A cold head parked from `seg` at `through`, with a fence certificate
/// there.
fn cold(seg: &Seg, through: u64) -> Head {
    Head::Cold {
        root: Bytes::from_static(b"root"),
        through: Lsn(through),
        chain: seg.chain(through),
        basis: seg.basis_at(through),
        last_masking: Lsn(0),
    }
}

/// A cold head parked from `seg` at its end: with its fence certificate.
fn parked(seg: &Seg) -> Head {
    Head::Cold {
        root: Bytes::from_static(b"root"),
        through: Lsn(seg.end()),
        chain: seg.chain(seg.end()),
        basis: seg.sealed(),
        last_masking: Lsn(0),
    }
}

#[test]
fn a_record_of_the_hot_segment_verifies() {
    let mut s = Seg::new(1, 1, root_pred(0, EMPTY_CHAIN, RootBasis::Empty));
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
    // In S1, reached by the walk S2 → S1.
    let proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    // In S2, the head's own segment.
    let proof = s2.proof(4, 5, vec![], Anchor::Segment);
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    // A third segment: the walk goes S3 → S2 → S1.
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
    let root_chain = s2.chain(5);
    // Cold at 5: a record in S2, and one in S1 that crosses into S2.
    let head = parked(&s2);
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    proof.steps.extend(s2.rest(3));
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    // The same proof against `End` with that root.
    let end = Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root")),
        chain: root_chain,
        basis: s2.sealed(),
        successor: None,
        lost: false,
        last_masking: Lsn(0),
    };
    assert!(proof.verify(&db(), &end, ids()).is_ok());
    // Woken again: the root is reached by the walk from S3's genesis.
    let s3 = Seg::new(3, 6, root_pred(5, root_chain, s2.sealed()));
    assert!(proof.verify(&db(), &Head::hot(s3.genesis.clone()), ids()).is_ok());
    // An end without a root anchors nothing.
    let bare = Head::End {
        end: Lsn(5),
        root: None,
        chain: root_chain,
        basis: s2.sealed(),
        successor: None,
        lost: false,
        last_masking: Lsn(0),
    };
    assert_eq!(proof.verify(&db(), &bare, ids()), Err(ProofError::NoAnchor));
}

/// A declared loss that keeps its newest durable root: the `End` anchors
/// proofs at the root's `through`, its chain proved by S2's writer seal.
/// Records above it (acknowledged, then lost with two keepers) do not
/// verify, and a successor woken from the root reaches it by its walk.
#[test]
fn a_lost_end_with_a_durable_root_anchors_proofs_at_its_through() {
    use journal_contract::next::log::{DurableRoot, LossEvidence};
    let (s1, mut s2) = failover();
    // S2 flushed a root at 5, then acknowledged 6 and 7.
    s2.records.extend([rec(b"f"), rec(b"g")]);
    let chain = s2.chain(5);
    let durable = DurableRoot {
        root: root_digest(b"root@5"),
        through: Lsn(5),
        chain,
        seal: s2.durable(&s2.signer, 5),
        last_masking: Lsn(2),
    };
    let m = &s2.genesis.members;
    let survivor = SignedFenced::sign(&ids().issue(m[2].keeper), s2.id(), Lsn(7), s2.chain(7), 1_000)
        .unwrap();
    let basis = RootBasis::lost(
        &SegmentRef::new(s2.genesis.clone()),
        FenceCertificate {
            replies: vec![survivor],
        },
        LossEvidence {
            keepers: vec![m[0].keeper, m[1].keeper],
            statement: Bytes::from_static(b"terminated"),
        },
        Some(durable),
    );
    let end = Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root@5")),
        chain,
        basis: basis.clone(),
        successor: None,
        lost: true,
        last_masking: Lsn(2),
    };
    // In S2 below the root, and in S1 across into S2.
    let proof = s2.proof(4, 5, vec![], Anchor::Root);
    assert!(proof.verify(&db(), &end, ids()).is_ok());
    let mut across = s1.proof(2, 3, vec![], Anchor::Root);
    across
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    across.steps.extend(leaf_steps(&s2.records[..2]));
    assert!(across.verify(&db(), &end, ids()).is_ok());
    // Above the durable root: lost.
    let mut above = s2.proof(6, 7, vec![], Anchor::Root);
    above.steps.clear();
    above.seal = s2.seal(6);
    assert_eq!(above.verify(&db(), &end, ids()), Err(ProofError::Chain));
    // A forged durable entry (a seal by another key) is refused.
    let forged = Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"root@5")),
        chain,
        successor: None,
        lost: true,
        last_masking: Lsn(2),
        basis: RootBasis::lost(
            &SegmentRef::new(s2.genesis.clone()),
            FenceCertificate { replies: vec![] },
            LossEvidence {
                keepers: vec![m[0].keeper, m[1].keeper],
                statement: Bytes::new(),
            },
            Some(DurableRoot {
                seal: s2.durable(&Signer::from_seed(&[99; 32]), 5),
                ..durable
            }),
        ),
    };
    assert_eq!(proof.verify(&db(), &forged, ids()), Err(ProofError::Basis));
    // A successor woken from the root reaches it through its genesis.
    let s3 = Seg::new(
        3,
        6,
        Predecessor::Root {
            digest: root_digest(b"root@5"),
            through: Lsn(5),
            chain,
            basis,
        },
    );
    assert!(across.verify(&db(), &Head::hot(s3.genesis.clone()), ids()).is_ok());
}

#[test]
fn a_forged_seal_is_refused() {
    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    proof.seal.signature.0[0] ^= 1;
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Seal));
    // A seal over another chain digest, re-signed by nobody.
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    proof.seal.chain[0] ^= 1;
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Seal));
}

#[test]
fn a_seal_by_another_writer_is_refused() {
    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    // S2's writer signs S1's chain: a valid signature, by the wrong key.
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    proof.seal = s1.seal_with(&s2.signer, 3);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Seal));
}

#[test]
fn a_segment_the_head_does_not_reach_is_refused() {
    let (s1, s2) = failover();
    // A losing sealer's prepared segment from S1: its writer signed
    // records, but no head ever named it.
    let mut lost = Seg::new(9, 4, s1.ended());
    lost.records = vec![rec(b"never")];
    let head = Head::hot(s2.genesis.clone());
    let proof = lost.proof(4, 4, vec![], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Unreachable));
    let proof = lost.proof(4, 4, vec![lost.genesis.clone()], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Unreachable));
    // A walk entry that is not the predecessor the link names.
    let proof = s1.proof(2, 3, vec![s2.genesis.clone()], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Unreachable));
    // A cold head reaches no segment.
    let proof = s2.proof(4, 5, vec![], Anchor::Segment);
    assert_eq!(
        proof.verify(&db(), &cold(&s2, 5), ids()),
        Err(ProofError::Unreachable)
    );
}

#[test]
fn a_record_past_the_recorded_end_is_refused() {
    let (mut s1, s2) = failover();
    // S1's writer signed a fourth record that reached only a minority;
    // the failover recorded E = 3.
    s1.records.push(rec(b"minority"));
    let head = Head::hot(s2.genesis.clone());
    let proof = s1.proof(4, 4, vec![s1.genesis.clone()], Anchor::Segment);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::BeyondEnd));
}

#[test]
fn a_flipped_masking_bit_is_refused() {
    let (s1, s2) = failover();
    let head = Head::hot(s2.genesis.clone());
    let mut proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert!(proof.record.masking);
    proof.record.masking = false;
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Chain));
    // Below a root too.
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof.record.masking = false;
    assert_eq!(proof.verify(&db(), &cold(&s1, 3), ids()), Err(ProofError::Chain));
}

#[test]
fn a_chain_that_is_not_a_prefix_of_the_root_is_refused() {
    let (s1, s2) = failover();
    // The root's chain at 5 is S2's, but the proof stops in S1.
    let proof = s1.proof(2, 3, vec![], Anchor::Root);
    assert_eq!(proof.verify(&db(), &cold(&s2, 5), ids()), Err(ProofError::Chain));
    // A root over another history at the same `through`.
    let mut other = Seg::new(2, 4, s1.ended());
    other.records = vec![rec(b"d"), rec(b"x")];
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    proof.steps.extend(s2.rest(3));
    assert_eq!(
        proof.verify(&db(), &cold(&other, 5), ids()),
        Err(ProofError::Chain)
    );
    // A root whose `through` is below the record.
    let proof = s2.proof(5, 5, vec![], Anchor::Root);
    assert_eq!(proof.verify(&db(), &cold(&s2, 4), ids()), Err(ProofError::Chain));
}

#[test]
fn a_root_the_head_does_not_reach_is_refused() {
    let (s1, s2) = failover();
    // The history: S1, S2, parked at 5, woken into S3.
    let root_chain = s2.chain(5);
    let s3 = Seg::new(3, 6, root_pred(5, root_chain, s2.sealed()));
    let head = Head::hot(s3.genesis.clone());
    // An orphan root: a losing parker's, over the minority segment `lost`
    // that continued S1 at 4 and 5. A valid root value: its chain is
    // `lost`'s chain at 5, every record writer-sealed.
    let mut lost = Seg::new(9, 4, s1.ended());
    lost.records = vec![rec(b"d"), rec(b"forged")];
    let orphan = cold(&lost, 5);
    let mut proof = lost.proof(5, 5, vec![], Anchor::Root);
    proof.steps.clear();
    // The orphan root, were it the head, would vouch for it...
    assert!(proof.verify(&db(), &orphan, ids()).is_ok());
    // ...but the current head reaches only its own root.
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Chain));
    assert_eq!(proof.verify(&db(), &cold(&s2, 5), ids()), Err(ProofError::Chain));
    // Hopping through the orphan's segment into the head's chain fails too.
    let mut proof = s1.proof(2, 3, vec![], Anchor::Root);
    proof
        .steps
        .push(Step::Genesis(Box::new(lost.genesis.clone())));
    proof.steps.extend(lost.rest(3));
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Chain));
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
fn proofs_round_trip_their_bytes() {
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
    // The decoded proof still verifies.
    assert!(
        InclusionProof::decode(&bytes)
            .unwrap()
            .verify(&db(), &cold(&s2, 5), ids())
            .is_ok()
    );
}

#[test]
fn a_link_whose_end_is_not_its_fence_certificates_is_refused() {
    let (s1, s2) = failover();
    // A buggy fencer recorded E = 2, below the quorum's max accepted 3:
    // the successor carries a certificate whose max is 3.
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
    // A forged keeper signature on the link.
    let mut forged = s2.clone_genesis();
    if let Predecessor::Segment { fence, .. } = &mut forged.predecessor {
        fence.replies[1].signature.signature[0] ^= 1;
    }
    let proof = s1.proof(2, 3, vec![s1.genesis.clone()], Anchor::Segment);
    assert_eq!(
        proof.verify(&db(), &Head::hot(forged), ids()),
        Err(ProofError::Fence)
    );
    // Fewer than a quorum on the link.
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
    if let Head::Cold { through, chain, .. } = &mut low {
        *through = Lsn(4);
        *chain = s2.chain(4);
    }
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.clear();
    assert!(proof.verify(&db(), &cold(&s2, 4), ids()).is_ok());
    assert_eq!(proof.verify(&db(), &low, ids()), Err(ProofError::Fence));
}

#[test]
fn a_proof_of_an_uncommitted_position_is_refused_even_in_the_head_segment() {
    let mut s = Seg::new(1, 1, root_pred(0, EMPTY_CHAIN, RootBasis::Empty));
    s.records = vec![rec(b"a"), rec(b"b"), rec(b"c")];
    let head = Head::hot(s.genesis.clone());
    // The writer signed [1, 3] while its commit index was 1: positions 2
    // and 3 may have reached only a minority.
    let mut proof = s.proof(2, 3, vec![], Anchor::Segment);
    proof.seal = s.seal_committing(&s.signer, 3, 1);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Uncommitted));
    let mut first = s.proof(1, 3, vec![], Anchor::Segment);
    first.seal = proof.seal;
    assert!(first.verify(&db(), &head, ids()).is_ok(), "1 ≤ commit");
    // A later seal (a beacon) whose commit covers 2.
    proof.seal = s.seal_committing(&s.signer, 3, 2);
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    // Once S is fenced, a quorum certificate whose E reaches p shows it
    // committed, even under the old seal.
    proof.seal = s.seal_committing(&s.signer, 3, 1);
    proof.fence = Some(s.fence());
    assert!(proof.verify(&db(), &head, ids()).is_ok());
    let bytes = proof.bytes();
    assert_eq!(InclusionProof::decode(&bytes), Ok(proof.clone()));
    // A certificate below p, or short of a quorum, does not.
    let mut short = s.fence();
    short.replies.truncate(1);
    proof.fence = Some(short);
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Uncommitted));
    let mut low = s.clone_seg_to(1);
    low.records.truncate(1);
    proof.fence = Some(low.fence());
    assert_eq!(proof.verify(&db(), &head, ids()), Err(ProofError::Uncommitted));
}

/// An orphan root under a genuine certificate, a stripped basis, and a
/// non-lost end on a minority certificate are all refused.
#[test]
fn a_root_whose_basis_does_not_hold_anchors_nothing() {
    let (s1, s2) = failover();
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    assert!(proof.verify(&db(), &parked(&s2), ids()).is_ok());
    // An End with S2's genuine certificate at 5, but an orphan root over
    // another history at 5: the basis does not admit its chain.
    let mut other = Seg::new(9, 4, s1.ended());
    other.records = vec![rec(b"d"), rec(b"x")];
    let mut orphan = other.proof(4, 4, vec![], Anchor::Root);
    orphan.steps.extend(other.rest(4));
    let end = |chain, basis, lost| Head::End {
        end: Lsn(5),
        root: Some(Bytes::from_static(b"orphan")),
        chain,
        basis,
        successor: None,
        lost,
        last_masking: Lsn(0),
    };
    assert_eq!(
        orphan.verify(&db(), &end(other.chain(5), s2.sealed(), false), ids()),
        Err(ProofError::Fence)
    );
    assert!(
        proof
            .verify(&db(), &end(s2.chain(5), s2.sealed(), false), ids())
            .is_ok()
    );
    // A stripped basis: Cold at 5 claiming `Empty`.
    let stripped = Head::Cold {
        root: Bytes::from_static(b"root"),
        through: Lsn(5),
        chain: s2.chain(5),
        basis: RootBasis::Empty,
        last_masking: Lsn(0),
    };
    assert_eq!(proof.verify(&db(), &stripped, ids()), Err(ProofError::Basis));
    // `lost` must agree with the basis.
    assert_eq!(
        proof.verify(&db(), &end(s2.chain(5), s2.sealed(), true), ids()),
        Err(ProofError::Basis)
    );
    // A minority certificate on a plain end, even at the floor.
    let mut thin = s2.fence_at(3);
    thin.replies.truncate(1);
    let floor = RootBasis::sealed(&SegmentRef::new(s2.genesis.clone()), Lsn(3), thin);
    let floor_end = Head::End {
        end: Lsn(3),
        root: Some(Bytes::from_static(b"r")),
        chain: chain_base(s2.id()),
        basis: floor,
        successor: None,
        lost: false,
        last_masking: Lsn(0),
    };
    let mut early = s1.proof(2, 3, vec![], Anchor::Root);
    early
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    assert_eq!(early.verify(&db(), &floor_end, ids()), Err(ProofError::Fence));
}

/// A cold re-root folds leaves onto a parked root; a proof below it
/// reaches the new root's chain through those leaves.
#[test]
fn a_reroot_anchors_proofs_through_its_folded_leaves() {
    use journal_contract::next::log::{chain_fold_leaves, leaf_digest};
    let (_, s2) = failover();
    let folded = vec![leaf_digest(&rec(b"f")), leaf_digest(&rec(b"g"))];
    let chain = chain_fold_leaves(s2.chain(5), &folded);
    let basis = RootBasis::reroot(b"root", Lsn(5), s2.chain(5), s2.sealed(), folded.clone());
    let restored = |chain| Head::Cold {
        root: Bytes::from_static(b"restored"),
        through: Lsn(7),
        chain,
        basis: basis.clone(),
        last_masking: Lsn(0),
    };
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    proof
        .steps
        .extend(folded.iter().map(|leaf| Step::Leaf(*leaf)));
    assert!(proof.verify(&db(), &restored(chain), ids()).is_ok());
    // A restore that rewrote: its chain is not the fold.
    let rewritten = chain_fold_leaves(
        s2.chain(4),
        &[leaf_digest(&rec(b"x")), folded[0], folded[1]],
    );
    assert_eq!(
        proof.verify(&db(), &restored(rewritten), ids()),
        Err(ProofError::Basis)
    );
}

/// Parent roots by digest, as a caller's fetch hook.
struct Roots(std::collections::HashMap<[u8; 32], FetchedRoot>);

impl RootFetch for Roots {
    fn fetch_root(&self, parent: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        (*parent == db()).then(|| self.0.get(digest).cloned()).flatten()
    }
}

/// A fork child inherits records at or below its cut: their proof verifies
/// against the child's head through the parent root the fork names, which
/// the verifier fetches and checks (digest, chain, basis), recursively and
/// at most `D_FORK` deep. A fork whose stated parent chain is not the
/// parent root's is refused, and so is one whose parent root is missing.
#[test]
fn an_inherited_record_verifies_through_the_fetched_parent_root() {
    use journal_contract::next::log::RootPrev;
    let (_, s2) = failover();
    let child = DbRef {
        db: DbId(8),
        ..db()
    };
    let parent_root = FetchedRoot {
        bytes: Bytes::from_static(b"parent-root"),
        db: db(),
        through: Lsn(5),
        chain: s2.chain(5),
        basis: s2.sealed(),
    };
    let fork = |chain: Digest32| RootBasis::Fork {
        parent: db(),
        from: ForkFrom::Root(Box::new(RootPrev {
            root: root_digest(b"parent-root"),
            through: Lsn(5),
            chain,
            basis: s2.sealed(),
            leaves: Vec::new(),
        })),
        cap: Lsn(5),
    };
    let head = |basis| Head::Cold {
        root: Bytes::from_static(b"child-root"),
        through: Lsn(5),
        chain: s2.chain(5),
        basis,
        last_masking: Lsn(0),
    };
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    let roots = Roots([(root_digest(b"parent-root"), parent_root.clone())].into());
    assert!(proof.verify_with(&child, &head(fork(s2.chain(5))), ids(), &roots, Lsn(0)).is_ok());
    // Without the hook the parent root is unavailable.
    assert_eq!(
        proof.verify(&child, &head(fork(s2.chain(5))), ids()),
        Err(ProofError::RootUnavailable)
    );
    // The parent root's real chain is not the one the fork states.
    let mut other = Seg::new(9, 4, s2.clone_genesis().predecessor);
    other.records = vec![rec(b"d"), rec(b"x")];
    let lying = Roots(
        [(
            root_digest(b"parent-root"),
            FetchedRoot {
                chain: other.chain(5),
                ..parent_root.clone()
            },
        )]
        .into(),
    );
    assert_eq!(
        proof.verify_with(&child, &head(fork(s2.chain(5))), ids(), &lying, Lsn(0)),
        Err(ProofError::ForkParent)
    );
    // Bytes that do not digest to the named root.
    let swapped = Roots(
        [(
            root_digest(b"parent-root"),
            FetchedRoot {
                bytes: Bytes::from_static(b"another-root"),
                db: db(),
                ..parent_root.clone()
            },
        )]
        .into(),
    );
    assert_eq!(
        proof.verify_with(&child, &head(fork(s2.chain(5))), ids(), &swapped, Lsn(0)),
        Err(ProofError::ForkParent)
    );
    // A chain of forks deeper than D_FORK is refused; D_FORK deep is not.
    let nested = |depth: usize| {
        let mut map = std::collections::HashMap::new();
        let mut basis = s2.sealed();
        for level in 0..depth {
            let bytes = Bytes::from(format!("root-{level}"));
            map.insert(
                root_digest(&bytes),
                FetchedRoot {
                    bytes: bytes.clone(),
                    db: db(),
                    through: Lsn(5),
                    chain: s2.chain(5),
                    basis: basis.clone(),
                },
            );
            basis = RootBasis::Fork {
                parent: db(),
                from: ForkFrom::Root(Box::new(RootPrev {
                    root: root_digest(&bytes),
                    through: Lsn(5),
                    chain: s2.chain(5),
                    basis,
                    leaves: Vec::new(),
                })),
                cap: Lsn(5),
            };
        }
        (basis, Roots(map))
    };
    let (deep, roots) = nested(D_FORK);
    assert!(proof.verify_with(&child, &head(deep), ids(), &roots, Lsn(0)).is_ok());
    let (deeper, roots) = nested(D_FORK + 1);
    assert_eq!(
        proof.verify_with(&child, &head(deeper), ids(), &roots, Lsn(0)),
        Err(ProofError::ForkParent)
    );
}

/// A fork cut below the parent's newest root: the child's `through` is its
/// cap, an inherited record at or below the cap verifies by its chain to
/// the fetched parent root, and one above the cap is refused.
#[test]
fn an_inherited_record_above_the_cap_is_refused() {
    use journal_contract::next::log::RootPrev;
    let (_, s2) = failover();
    let child = DbRef {
        db: DbId(8),
        ..db()
    };
    let parent_root = FetchedRoot {
        bytes: Bytes::from_static(b"parent-root"),
        db: db(),
        through: Lsn(5),
        chain: s2.chain(5),
        basis: s2.sealed(),
    };
    let roots = Roots([(root_digest(b"parent-root"), parent_root)].into());
    let head = Head::Cold {
        root: Bytes::from_static(b"child-root"),
        through: Lsn(4),
        chain: s2.chain(4),
        basis: RootBasis::Fork {
            parent: db(),
            from: ForkFrom::Root(Box::new(RootPrev {
                root: root_digest(b"parent-root"),
                through: Lsn(5),
                chain: s2.chain(5),
                basis: s2.sealed(),
                leaves: Vec::new(),
            })),
            cap: Lsn(4),
        },
        last_masking: Lsn(0),
    };
    assert_eq!(head.check_basis(ids()), Ok(()));
    // At the cap: its chain reaches the parent root at 5.
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(s2.rest(4));
    assert!(proof.verify_with(&child, &head, ids(), &roots, Lsn(0)).is_ok());
    // Stopping at the child's cap does not reach the parent root.
    let short = s2.proof(4, 4, vec![], Anchor::Root);
    assert_eq!(
        short.verify_with(&child, &head, ids(), &roots, Lsn(0)),
        Err(ProofError::Chain)
    );
    // Above the cap: not inherited.
    let above = s2.proof(5, 5, vec![], Anchor::Root);
    assert_eq!(
        above.verify_with(&child, &head, ids(), &roots, Lsn(0)),
        Err(ProofError::BeyondEnd)
    );
}

/// A fork from an awake parent's fresh flush root `F` (`ForkFrom::Flush`):
/// S1 (from the parent's last checked root) failed over to S2, which
/// flushed `F` at 5. The fork at cap 4 is accepted, inherited records at or
/// below the cap verify through `F`'s chain, and forged entries are
/// refused: another key's seal, a segment not continuous with the prior
/// root, a cap above `F`, another database's segment, and a fetched root
/// of another database.
#[test]
fn a_fork_from_an_awake_parents_flush_root() {
    use journal_contract::next::log::{DurableRoot, LogError, RootPrev};
    let (s1, mut s2) = failover();
    s2.records.push(rec(b"f"));
    let child = DbRef {
        db: DbId(8),
        ..db()
    };
    let durable = DurableRoot {
        root: root_digest(b"F"),
        through: Lsn(5),
        chain: s2.chain(5),
        seal: s2.durable(&s2.signer, 5),
        last_masking: Lsn(2),
    };
    let prior = RootPrev {
        root: root_digest(b"root"),
        through: Lsn(0),
        chain: EMPTY_CHAIN,
        basis: RootBasis::Empty,
        leaves: Vec::new(),
    };
    let flush = |durable: DurableRoot, segment: &Seg, walk: Vec<SegmentGenesis>, cap: u64| Head::Cold {
        root: Bytes::from_static(b"child-root"),
        through: Lsn(cap),
        chain: s2.chain(cap),
        basis: RootBasis::Fork {
            parent: db(),
            from: ForkFrom::Flush {
                durable,
                segment: Box::new(segment.genesis.clone()),
                walk,
                prior: Some(Box::new(prior.clone())),
            },
            cap: Lsn(cap),
        },
        last_masking: Lsn(0),
    };
    let head = flush(durable, &s2, vec![s1.genesis.clone()], 4);
    assert_eq!(head.check_basis(ids()), Ok(()));
    // At the cap, in S2, and in S1 across into S2: both reach F's chain.
    let mut proof = s2.proof(4, 4, vec![], Anchor::Root);
    proof.steps.extend(leaf_steps(&s2.records[1..2]));
    assert!(proof.verify(&child, &head, ids()).is_ok());
    let mut across = s1.proof(2, 3, vec![], Anchor::Root);
    across
        .steps
        .push(Step::Genesis(Box::new(s2.genesis.clone())));
    across.steps.extend(leaf_steps(&s2.records[..2]));
    assert!(across.verify(&child, &head, ids()).is_ok());
    // Above the cap: not inherited.
    let mut above = s2.proof(5, 5, vec![], Anchor::Root);
    above.steps.clear();
    assert_eq!(above.verify(&child, &head, ids()), Err(ProofError::BeyondEnd));
    // A fetched F must be the parent's, with F's digest.
    let fetched = |db: DbRef| {
        Roots(
            [(
                root_digest(b"F"),
                FetchedRoot {
                    bytes: Bytes::from_static(b"F"),
                    db,
                    through: Lsn(5),
                    chain: s2.chain(5),
                    basis: RootBasis::Empty,
                },
            )]
            .into(),
        )
    };
    assert!(proof.verify_with(&child, &head, ids(), &fetched(db()), Lsn(0)).is_ok());
    let elsewhere = DbRef {
        db: DbId(77),
        ..db()
    };
    assert_eq!(
        proof.verify_with(&child, &head, ids(), &fetched(elsewhere.clone()), Lsn(0)),
        Err(ProofError::ForkParent)
    );
    // Forged entries.
    let refused = |head: Head| head.check_basis(ids());
    let stranger = DurableRoot {
        seal: s2.durable(&Signer::from_seed(&[99; 32]), 5),
        ..durable
    };
    assert_eq!(
        refused(flush(stranger, &s2, vec![s1.genesis.clone()], 4)),
        Err(LogError::InvalidBasis),
        "a seal from another key"
    );
    assert_eq!(
        refused(flush(durable, &s2, vec![], 4)),
        Err(LogError::InvalidBasis),
        "a segment not continuous with the prior root"
    );
    let mut orphan = Seg::new(9, 4, root_pred(3, s1.chain(3), s1.basis_at(3)));
    orphan.records = s2.records.clone();
    let orphan_durable = DurableRoot {
        chain: orphan.chain(5),
        seal: orphan.durable(&orphan.signer, 5),
        ..durable
    };
    assert_eq!(
        refused(flush(orphan_durable, &orphan, vec![], 4)),
        Err(LogError::InvalidBasis),
        "continuous with another root than the prior"
    );
    assert_eq!(
        refused(flush(durable, &s2, vec![s1.genesis.clone()], 6)),
        Err(LogError::InvalidBasis),
        "cap > through"
    );
    let mut foreign = Seg::new(2, 4, s1.ended());
    foreign.genesis.db = elsewhere;
    foreign.records = s2.records.clone();
    let foreign_durable = DurableRoot {
        chain: foreign.chain(5),
        seal: foreign.durable(&foreign.signer, 5),
        ..durable
    };
    assert_eq!(
        refused(flush(foreign_durable, &foreign, vec![s1.genesis.clone()], 4)),
        Err(LogError::InvalidBasis),
        "a segment of another database"
    );
}

/// Fetches roots by database and digest.
struct DbRoots(std::collections::HashMap<(DbRef, [u8; 32]), FetchedRoot>);

impl RootFetch for DbRoots {
    fn fetch_root(&self, parent: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0.get(&(parent.clone(), *digest)).cloned()
    }
}

/// Proofs do not stop at a checkpoint. G parks at 3; P forks G at cap 2,
/// wakes into p1 (records 3, 4), flushes a checkpoint root at 4 (its object
/// stores a `FlushBasis`), seals into p2 with that checkpoint, and flushes
/// F at 6; C forks P from F (a `ForkFrom::Flush` whose continuity ends at
/// the checkpoint). G's record at 2 verifies for C by chain extension to
/// F, the parent root C's fork names, crossing from G into P at P's fork
/// boundary. Below the caller's read floor it is `HistoryWindow`.
#[test]
fn a_grandparent_record_verifies_through_a_checkpointed_flush_fork() {
    use journal_contract::next::log::{Checkpoint, DurableRoot, FlushBasis, RootPrev};
    let named = |n| DbRef {
        db: DbId(n),
        ..db()
    };
    let (g, p, c) = (named(1), named(2), named(3));
    let mut g1 = Seg::new(1, 1, root_pred(0, EMPTY_CHAIN, RootBasis::Empty));
    g1.genesis.db = g.clone();
    g1.records = vec![rec(b"a"), rec(b"b"), rec(b"c")];
    let g_root = RootPrev {
        root: root_digest(b"G-root"),
        through: Lsn(3),
        chain: g1.chain(3),
        basis: g1.basis_at(3),
        leaves: Vec::new(),
    };
    let p_fork = RootBasis::Fork {
        parent: g.clone(),
        from: ForkFrom::Root(Box::new(g_root.clone())),
        cap: Lsn(2),
    };
    let p_root = RootPrev {
        root: root_digest(b"P-root"),
        through: Lsn(2),
        chain: g1.chain(2),
        basis: p_fork.clone(),
        leaves: Vec::new(),
    };
    let mut p1 = Seg::new(
        2,
        3,
        Predecessor::Root {
            digest: p_root.root,
            through: p_root.through,
            chain: p_root.chain,
            basis: p_fork.clone(),
        },
    );
    p1.genesis.db = p.clone();
    p1.records = vec![rec(b"d"), rec(b"e")];
    let checkpoint = DurableRoot {
        root: root_digest(b"P-flush-4"),
        through: Lsn(4),
        chain: p1.chain(4),
        seal: p1.durable(&p1.signer, 4),
        last_masking: Lsn(0),
    };
    let mut p2 = Seg::new(
        3,
        5,
        Predecessor::Segment {
            id: p1.id(),
            base: Lsn(3),
            end: Lsn(4),
            members: p1.genesis.members.clone(),
            chain: p1.chain(4),
            seal: Some(p1.seal(4)),
            fence: p1.fence_at(4),
            checkpoint: Some(Box::new(Checkpoint::of(checkpoint, &p1.genesis))),
        },
    );
    p2.genesis.db = p.clone();
    p2.records = vec![rec(b"f"), rec(b"g")];
    assert!(p2.genesis.well_formed());
    let f = DurableRoot {
        root: root_digest(b"F"),
        through: Lsn(6),
        chain: p2.chain(6),
        seal: p2.durable(&p2.signer, 6),
        last_masking: Lsn(0),
    };
    let head = Head::Cold {
        root: Bytes::from_static(b"C-root"),
        through: Lsn(6),
        chain: f.chain,
        basis: RootBasis::Fork {
            parent: p.clone(),
            from: ForkFrom::Flush {
                durable: f,
                segment: Box::new(p2.genesis.clone()),
                walk: Vec::new(),
                prior: None,
            },
            cap: Lsn(6),
        },
        last_masking: Lsn(0),
    };
    assert_eq!(head.check_basis(ids()), Ok(()));
    // The checkpoint root's object stores its FlushBasis.
    let flush_basis = |seal| {
        RootBasis::Flush(Box::new(FlushBasis {
            segment: Box::new(p1.genesis.clone()),
            seal,
            walk: Vec::new(),
            prior: Some(Box::new(p_root.clone())),
        }))
    };
    let roots = |checkpoint_basis: RootBasis| {
        DbRoots(
            [
                (
                    (g.clone(), g_root.root),
                    FetchedRoot {
                        bytes: Bytes::from_static(b"G-root"),
                        db: g.clone(),
                        through: Lsn(3),
                        chain: g1.chain(3),
                        basis: g1.basis_at(3),
                    },
                ),
                (
                    (p.clone(), checkpoint.root),
                    FetchedRoot {
                        bytes: Bytes::from_static(b"P-flush-4"),
                        db: p.clone(),
                        through: Lsn(4),
                        chain: p1.chain(4),
                        basis: checkpoint_basis,
                    },
                ),
            ]
            .into(),
        )
    };
    let good = roots(flush_basis(checkpoint.seal));
    assert_eq!(flush_basis(checkpoint.seal).check(Lsn(4), &p1.chain(4), ids()), Ok(()));
    // G's record at 2, sealed there, its chain extended across the fork
    // boundary into P (p1's root forks G at cap 2), through the checkpoint
    // link into p2, to F: no root below F is fetched.
    let mut inherited = g1.proof(2, 2, vec![], Anchor::Root);
    inherited
        .steps
        .push(Step::Genesis(Box::new(p1.genesis.clone())));
    inherited.steps.extend(leaf_steps(&p1.records));
    inherited
        .steps
        .push(Step::Genesis(Box::new(p2.genesis.clone())));
    inherited.steps.extend(leaf_steps(&p2.records));
    assert!(inherited.verify_with(&c, &head, ids(), &good, Lsn(1)).is_ok());
    assert!(inherited.verify_with(&c, &head, ids(), &good, Lsn(2)).is_ok());
    assert!(
        inherited.verify_with(&c, &head, ids(), &NoRoots, Lsn(0)).is_ok(),
        "F is proved by its seal; nothing else is fetched"
    );
    assert_eq!(
        inherited.verify_with(&c, &head, ids(), &good, Lsn(3)),
        Err(ProofError::HistoryWindow),
        "below the read floor"
    );
    // Stopping at G's root (the old descent's anchor) does not reach F.
    let short = g1.proof(2, 3, vec![], Anchor::Root);
    assert_eq!(
        short.verify_with(&c, &head, ids(), &good, Lsn(0)),
        Err(ProofError::Chain)
    );
    // Into another database only at its fork boundary: entering P past the
    // cut is refused.
    let mut astray = g1.proof(2, 3, vec![], Anchor::Root);
    astray
        .steps
        .push(Step::Genesis(Box::new(p2.genesis.clone())));
    assert!(astray.verify_with(&c, &head, ids(), &good, Lsn(0)).is_err());
    // P's own record at 3 needs nothing below the checkpoint: its chain
    // crosses into p2 and reaches F.
    let mut own = p1.proof(3, 4, vec![], Anchor::Root);
    own.steps.push(Step::Genesis(Box::new(p2.genesis.clone())));
    own.steps.extend(leaf_steps(&p2.records));
    assert!(own.verify_with(&c, &head, ids(), &NoRoots, Lsn(0)).is_ok());
}

/// A database's own records do not descend root by root: after 40
/// handovers, each after a flush whose checkpoint the next genesis's link
/// carries, a record of the first segment verifies against the Hot head by
/// chain extension to the newest checkpoint (one hop from the head),
/// however many checkpoints lie between. The proof grows with the distance.
#[test]
fn a_record_forty_handovers_back_verifies_against_the_newest_checkpoint() {
    use journal_contract::next::log::{Checkpoint, DurableRoot};
    let mut segments = vec![Seg::new(1, 1, root_pred(0, EMPTY_CHAIN, RootBasis::Empty))];
    segments[0].records = vec![rec(b"a"), rec(b"b")];
    for k in 1..=40u8 {
        let previous = segments.last().unwrap();
        let end = previous.end();
        let checkpoint = DurableRoot {
            root: root_digest(format!("flush-{k}").as_bytes()),
            through: Lsn(end),
            chain: previous.chain(end),
            seal: previous.durable(&previous.signer, end),
            last_masking: Lsn(0),
        };
        let mut link = previous.ended();
        if let Predecessor::Segment { checkpoint: c, .. } = &mut link {
            *c = Some(Box::new(Checkpoint::of(checkpoint, &previous.genesis)));
        }
        let mut next = Seg::new(k + 1, end + 1, link);
        next.records = vec![rec(b"x"), rec(b"y")];
        assert!(next.genesis.well_formed());
        segments.push(next);
    }
    let head = Head::hot(segments[40].genesis.clone());
    let mut proof = segments[0].proof(1, 2, vec![], Anchor::Root);
    for seg in &segments[1..40] {
        proof.steps.push(Step::Genesis(Box::new(seg.genesis.clone())));
        proof.steps.extend(leaf_steps(&seg.records));
    }
    assert_eq!(
        proof.verify_with(&db(), &head, ids(), &NoRoots, Lsn(1)),
        Ok(Verified {
            position: Lsn(1),
            segment: segments[0].id(),
            anchor: Anchor::Root,
        })
    );
    // Below the floor the caller passes, it is out of the window.
    assert_eq!(
        proof.verify_with(&db(), &head, ids(), &NoRoots, Lsn(2)),
        Err(ProofError::HistoryWindow)
    );
    // Short of the checkpoint, the chain reaches no anchor.
    let mut short = proof.clone();
    short.steps.pop();
    assert_eq!(short.verify(&db(), &head, ids()), Err(ProofError::Chain));
}
