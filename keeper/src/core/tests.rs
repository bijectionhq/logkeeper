mod witness;

use std::sync::Arc;

use logkeeper_contract::{
    BatchSeal, CellId, Checkpoint, DbId, DbRef, Digest32, FenceCertificate, KeeperId, LOG_FORMAT,
    Lsn, Member, NodeId, PoolId, Predecessor, Record, Scope, SegmentGenesis, SegmentId, SegmentRef,
    chain_base, chain_step, root_digest,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use logkeeper_testkit::TestIdentities;

use super::{Caller, Segments};

/// A test writer: a segment key and the chain it signs.
#[cfg(test)]
pub(crate) struct TestWriter {
    signer: logkeeper_contract::Signer,
    segment: SegmentId,
    chain: Digest32,
    last: Lsn,
}

#[cfg(test)]
#[allow(dead_code)]
impl TestWriter {
    pub(crate) fn key(seed: u8) -> [u8; 32] {
        logkeeper_contract::Signer::from_seed(&[seed; 32]).public_key()
    }

    pub(crate) fn new(seed: u8, genesis: &SegmentGenesis) -> Self {
        let segment = genesis.id();
        Self {
            signer: logkeeper_contract::Signer::from_seed(&[seed; 32]),
            segment,
            chain: chain_base(segment),
            last: genesis.predecessor_end(),
        }
    }

    pub(crate) fn seal(&self, last: Lsn, chain: Digest32, commit: Lsn) -> BatchSeal {
        BatchSeal::sign_batch(&self.signer, self.segment, last, chain, commit)
    }

    pub(crate) fn wrong_kind_seal(&self, last: Lsn, chain: Digest32) -> BatchSeal {
        use logkeeper_contract::{SignKind, Signature};
        let payload = BatchSeal::payload(self.segment, last, &chain, last);
        BatchSeal {
            last,
            chain,
            commit: last,
            signature: Signature(self.signer.sign(SignKind::Checkpoint, &payload)),
        }
    }

    pub(crate) fn trim(&self) -> SegRequest {
        SegRequest::Trim {
            segment: self.segment,
            through: self.last,
        }
    }

    pub(crate) fn append(&mut self, records: Vec<Record>, commit: Lsn) -> SegRequest {
        let at = Lsn(self.last.0 + 1);
        for record in &records {
            self.chain = chain_step(&self.chain, record);
            self.last = Lsn(self.last.0 + 1);
        }
        let seal = self.seal(self.last, self.chain, commit);
        SegRequest::Append {
            segment: self.segment,
            at,
            records,
            seal,
        }
    }

    pub(crate) fn beacon(&self, commit: Lsn) -> SegRequest {
        SegRequest::Beacon {
            segment: self.segment,
            seal: self.seal(self.last, self.chain, commit),
        }
    }
}

fn caller(key: u8, pool: &str) -> Caller {
    Caller {
        key: [key; 32],
        node: NodeId(u128::from(key)),
        scope: Scope {
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new(pool).unwrap(),
        },
    }
}

fn genesis(predecessor: Predecessor, base: u64, writer_seed: u8) -> SegmentGenesis {
    SegmentGenesis {
        format: LOG_FORMAT,
        db: DbRef {
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new("p1").unwrap(),
            db: DbId(1),
        },
        writer: [writer_seed; 32],
        writer_node: NodeId(u128::from(writer_seed)),
        segment_key: TestWriter::key(writer_seed),
        base: Lsn(base),
        predecessor,
        members: ["a", "b", "c"]
            .into_iter()
            .zip(1u128..)
            .map(|(z, k)| Member {
                keeper: KeeperId(k),
                zone: z.to_owned(),
            })
            .collect(),
        masking_base: Lsn(0),
        nonce: u128::from(writer_seed),
    }
}

#[test]
fn append_fence_repair_trim_drop_and_checkpoint_predecessor() {
    let ids = Arc::new(TestIdentities::new());
    let id1 = Arc::new(ids.issue(KeeperId(1)));
    let id2 = Arc::new(ids.issue(KeeperId(2)));
    let mut k1 = Segments::new(KeeperId(1), "a", 1_000, 16)
        .with_identity(id1)
        .with_verifier(ids.clone());
    let mut k2 = Segments::new(KeeperId(2), "b", 1_000, 16)
        .with_identity(id2)
        .with_verifier(ids.clone());

    let g1 = genesis(Predecessor::Empty, 1, 1);
    let w = caller(1, "p1");
    let other = caller(2, "p1");
    // L8: unknown genesis format is refused FormatUnsupported.
    let mut bad_fmt = g1.clone();
    bad_fmt.format = LOG_FORMAT + 1;
    assert_eq!(
        k1.step(&w, 0, SegRequest::Genesis { genesis: bad_fmt }).0,
        SegReply::Refused(SegRefusal::FormatUnsupported)
    );
    assert_eq!(k1.step(&w, 0, SegRequest::Genesis { genesis: g1.clone() }).0, SegReply::Created);
    assert_eq!(k2.step(&w, 0, SegRequest::Genesis { genesis: g1.clone() }).0, SegReply::Created);

    let mut tw = TestWriter::new(1, &g1);
    let req = tw.append(vec![logkeeper_testkit::sealed_fixture(false, b"ct1")], Lsn(0));
    assert!(matches!(k1.step(&w, 10, req.clone()).0, SegReply::Accepted { accepted: Lsn(1), .. }));
    // Non-writer refused
    assert_eq!(k1.step(&other, 10, req.clone()).0, SegReply::Refused(SegRefusal::NotWriter));
    // The writer's key under a certificate of another pool or cell is
    // not the writer: Append, Fence and Repair refuse `NotInScope`.
    let mut other_cell = caller(1, "p1");
    other_cell.scope.cell = CellId::new("c2").unwrap();
    for foreign in [caller(1, "p2"), other_cell] {
        let SegRequest::Append { records, seal, .. } = req.clone() else {
            unreachable!()
        };
        for request in [
            req.clone(),
            SegRequest::Fence { segment: g1.id() },
            SegRequest::Repair { segment: g1.id(), at: Lsn(1), records, seals: vec![seal] },
        ] {
            assert_eq!(k2.step(&foreign, 10, request).0, SegReply::Refused(SegRefusal::NotInScope));
        }
    }
    assert_eq!(k2.state(g1.id()).unwrap().accepted, Lsn(0));
    assert!(!k2.state(g1.id()).unwrap().fenced);
    // The same key in the segment's cell and pool is the writer.
    assert!(matches!(k1.step(&w, 10, req.clone()).0, SegReply::Accepted { accepted: Lsn(1), .. }));
    // Trim at u64::MAX refuses Malformed (no saturation) and leaves base unchanged.
    assert_eq!(
        k1.step(
            &w,
            10,
            SegRequest::Trim {
                segment: g1.id(),
                through: Lsn(u64::MAX),
            }
        )
        .0,
        SegReply::Refused(SegRefusal::Malformed)
    );
    assert_eq!(k1.state(g1.id()).unwrap().base, Lsn(1));
    // Forged checkpoint seal refused on append (SignKind::Checkpoint != SignKind::Batch)
    let bad_append = SegRequest::Append {
        segment: g1.id(),
        at: Lsn(2),
        records: vec![logkeeper_testkit::sealed_fixture(false, b"ct2")],
        seal: tw.wrong_kind_seal(Lsn(2), chain_step(&tw.chain, &logkeeper_testkit::sealed_fixture(false, b"ct2"))),
    };
    assert_eq!(k1.step(&w, 10, bad_append).0, SegReply::Refused(SegRefusal::Forged));

    // Fence after silence
    assert!(matches!(
        k1.step(&other, 500, SegRequest::Fence { segment: g1.id() }).0,
        SegReply::Refused(SegRefusal::NotSilent { .. })
    ));
    let SegReply::Fenced(s1) = k1.step_witnessed(&other, 2_000, 10_000, SegRequest::Fence { segment: g1.id() }).0 else {
        panic!("expected fenced");
    };
    let SegReply::Fenced(s2) = k2.step_witnessed(&other, 2_000, 10_000, SegRequest::Fence { segment: g1.id() }).0 else {
        panic!("expected fenced");
    };
    // A repair of k2 (which never got ct1) with ct1's masking bit
    // flipped is refused: the bit must be the sealed bytes' leading byte.
    let SegRequest::Append { records: written, seal: ct1_seal, .. } = req.clone() else {
        unreachable!()
    };
    let repair = |records: Vec<Record>| SegRequest::Repair {
        segment: g1.id(),
        at: Lsn(1),
        records,
        seals: vec![ct1_seal],
    };
    let mut flipped = written[0].clone();
    flipped.masking = !flipped.masking;
    assert_eq!(k2.step(&other, 2_000, repair(vec![flipped])).0, SegReply::Refused(SegRefusal::Malformed));
    // Flipped with its leading byte too, the leaf no longer meets the seal.
    let relabelled = logkeeper_testkit::sealed_fixture(true, &written[0].bytes[1..]);
    assert_eq!(k2.step(&other, 2_000, repair(vec![relabelled])).0, SegReply::Refused(SegRefusal::Forged));
    assert_eq!(k2.state(g1.id()).unwrap().accepted, Lsn(0));
    let SegReply::State(repaired) = k2.step(&other, 2_000, repair(written)).0 else {
        panic!("the genuine repair is accepted");
    };
    assert_eq!((repaired.accepted, repaired.last_masking), (Lsn(1), Lsn(0)));

    let fence = FenceCertificate {
        replies: vec![s1.fence.unwrap(), s2.fence.unwrap()],
    };
    let cp = Checkpoint::sealed(
        &SegmentRef::new(g1.clone()),
        Lsn(1),
        tw.chain,
        root_digest(b"root-1"),
        Lsn(0),
        fence,
    );
    // Successor woken from Predecessor::Checkpoint(cp) accepted
    let g2 = genesis(Predecessor::Checkpoint(Box::new(cp.clone())), 2, 2);
    assert_eq!(k1.step(&other, 2_000, SegRequest::Genesis { genesis: g2 }).0, SegReply::Created);

    // Forged checkpoint predecessor refused
    let mut bad_cp = cp;
    bad_cp.chain[0] ^= 1;
    let g_bad = genesis(Predecessor::Checkpoint(Box::new(bad_cp)), 2, 3);
    assert_eq!(k1.step(&other, 2_000, SegRequest::Genesis { genesis: g_bad }).0, SegReply::Refused(SegRefusal::Forged));

    // Drop fenced segment
    assert!(matches!(k1.step(&other, 2_000, SegRequest::Drop { segment: g1.id() }).0, SegReply::Fenced(_)));
    // Late append refuses Expired
    assert_eq!(k1.step(&w, 2_000, req).0, SegReply::Refused(SegRefusal::Expired));
}

/// SCALE-v1.1 S7: a draining keeper refuses a new segment's genesis
/// `Draining` with no event (definite: nothing created), answers a retried
/// genesis of a segment it already holds `Created`, and keeps serving
/// appends to it; leaving draining takes new segments again.
#[test]
fn a_draining_keeper_refuses_new_segments_and_serves_its_own() {
    let mut k1 = Segments::new(KeeperId(1), "a", 1_000, 16);
    let w = caller(1, "p1");
    let held = genesis(Predecessor::Empty, 1, 1);
    assert_eq!(k1.step(&w, 0, SegRequest::Genesis { genesis: held.clone() }).0, SegReply::Created);
    k1.set_draining(true);
    assert!(k1.draining());
    let fresh = genesis(Predecessor::Empty, 1, 2);
    let (reply, events) = k1.step(&caller(2, "p1"), 0, SegRequest::Genesis { genesis: fresh.clone() });
    assert_eq!(reply, SegReply::Refused(SegRefusal::Draining));
    assert!(events.is_empty(), "a Draining refusal records nothing");
    assert_eq!(k1.live(), 1);
    assert_eq!(k1.step(&w, 0, SegRequest::Genesis { genesis: held.clone() }).0, SegReply::Created);
    let mut tw = TestWriter::new(1, &held);
    let append = tw.append(vec![logkeeper_testkit::sealed_fixture(false, b"ct1")], Lsn(0));
    assert!(matches!(k1.step(&w, 10, append).0, SegReply::Accepted { accepted: Lsn(1), .. }));
    k1.set_draining(false);
    assert_eq!(k1.step(&caller(2, "p1"), 0, SegRequest::Genesis { genesis: fresh }).0, SegReply::Created);
}
