mod witness;

use std::sync::Arc;

use logkeeper_contract::{
    BatchSeal, CellId, Checkpoint, DbId, DbRef, Digest32, FenceCertificate, KeeperId, LOG_FORMAT,
    Lsn, Member, NodeId, PoolId, Predecessor, Record, Scope, SegmentGenesis, SegmentId, SegmentRef,
    Zone, chain_base, chain_step, root_digest,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use logkeeper_testkit::TestIdentities;

use super::{Caller, Segments};
use crate::KeeperIdentity;

/// A test writer: a segment key and the chain it signs.
#[cfg(test)]
pub(crate) struct TestWriter {
    signer: logkeeper_contract::Signer,
    segment: SegmentId,
    chain: Digest32,
    last: Lsn,
    /// HEADS-v1: the last batch's `previous_last` and `previous` (the
    /// empty beacon's `base - 1` and `chain_base` before any batch).
    previous_last: Lsn,
    previous: Digest32,
    plain_root: Digest32,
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
            previous_last: genesis.predecessor_end(),
            previous: chain_base(segment),
            plain_root: logkeeper_contract::EMPTY_PLAIN_ROOT,
        }
    }

    pub(crate) fn seal(
        &self,
        previous_last: Lsn,
        previous: Digest32,
        last: Lsn,
        chain: Digest32,
        commit: Lsn,
    ) -> BatchSeal {
        BatchSeal::sign_batch(&self.signer, self.segment, last, previous_last, previous, chain, logkeeper_testkit::fixture_plain_root(last, previous_last), commit)
    }

    pub(crate) fn wrong_kind_seal(&self, last: Lsn, chain: Digest32) -> BatchSeal {
        use logkeeper_contract::{SignKind, Signature};
        let previous_last = self.last;
        let payload = BatchSeal::payload(self.segment, last, previous_last, &self.chain, &chain, &[0; 32], last);
        BatchSeal {
            last,
            previous_last,
            previous: self.chain,
            chain,
            plain_root: [0; 32],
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
        self.previous_last = self.last;
        self.previous = self.chain;
        for record in &records {
            self.chain = chain_step(&self.chain, record);
            self.last = Lsn(self.last.0 + 1);
        }
        self.plain_root = logkeeper_contract::plain_root(at, records.iter().map(|record| record.plain_commit)).unwrap();
        let seal = BatchSeal::sign_batch(&self.signer, self.segment, self.last, self.previous_last, self.previous, self.chain, self.plain_root, commit);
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
            seal: BatchSeal::sign_batch(&self.signer, self.segment, self.last, self.previous_last, self.previous, self.chain, self.plain_root, commit),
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
        domain: (!PoolId::new(pool).unwrap().is_reserved()).then(|| logkeeper_contract::DomainId::new("domain").unwrap()),
    }
}

fn genesis(predecessor: Predecessor, base: u64, writer_seed: u8) -> SegmentGenesis {
    SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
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
                zone: Zone::new(z).unwrap(),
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
    let mut k1 = Segments::new(KeeperIdentity::signed(Zone::new("a").unwrap(), None, id1, ids.clone()), 1_000, 16);
    let mut k2 = Segments::new(KeeperIdentity::signed(Zone::new("b").unwrap(), None, id2, ids.clone()), 1_000, 16);

    let g1 = genesis(Predecessor::Empty, 1, 1);
    let w = caller(1, "p1");
    let other = caller(2, "p1");
    // L8: unknown genesis format is refused FormatUnsupported.
    let mut bad_fmt = g1.clone();
    bad_fmt.format = LOG_FORMAT + 1;
    assert_eq!(
        k1.step(&w, 0, 0, SegRequest::Genesis { genesis: bad_fmt }).0,
        SegReply::Refused(SegRefusal::FormatUnsupported)
    );
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: g1.clone() }).0, SegReply::Created);
    assert_eq!(k2.step(&w, 0, 0, SegRequest::Genesis { genesis: g1.clone() }).0, SegReply::Created);

    let mut tw = TestWriter::new(1, &g1);
    let req = tw.append(vec![logkeeper_testkit::sealed_fixture(false, b"ct1")], Lsn(0));
    assert!(matches!(k1.step(&w, 10, 0, req.clone()).0, SegReply::Accepted { accepted: Lsn(1), .. }));
    // Non-writer refused
    assert_eq!(k1.step(&other, 10, 0, req.clone()).0, SegReply::Refused(SegRefusal::NotWriter));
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
            assert_eq!(k2.step(&foreign, 10, 0, request).0, SegReply::Refused(SegRefusal::NotInScope));
        }
    }
    assert_eq!(k2.state(g1.id()).unwrap().accepted, Lsn(0));
    assert!(!k2.state(g1.id()).unwrap().is_fenced());
    // The same key in the segment's cell and pool is the writer.
    assert!(matches!(k1.step(&w, 10, 0, req.clone()).0, SegReply::Accepted { accepted: Lsn(1), .. }));
    // Trim at u64::MAX refuses Malformed (no saturation) and leaves base unchanged.
    assert_eq!(
        k1.step(
            &w,
            10,
            0,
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
    assert_eq!(k1.step(&w, 10, 0, bad_append).0, SegReply::Refused(SegRefusal::Forged));

    // Fence after silence
    assert!(matches!(
        k1.step(&other, 500, 0, SegRequest::Fence { segment: g1.id() }).0,
        SegReply::Refused(SegRefusal::NotSilent { .. })
    ));
    let SegReply::State(s1) = k1.step(&other, 2_000, 10_000, SegRequest::Fence { segment: g1.id() }).0 else {
        panic!("expected fenced");
    };
    let SegReply::State(s2) = k2.step(&other, 2_000, 10_000, SegRequest::Fence { segment: g1.id() }).0 else {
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
    assert_ne!(chain_step(&ct1_seal.previous, &flipped), ct1_seal.chain);
    assert_eq!(k2.step(&other, 2_000, 0, repair(vec![flipped])).0, SegReply::Refused(SegRefusal::Malformed));
    // Flipped with its leading byte too, the leaf no longer meets the seal.
    let relabelled = logkeeper_testkit::sealed_fixture(true, &written[0].bytes[1..]);
    assert_eq!(k2.step(&other, 2_000, 0, repair(vec![relabelled])).0, SegReply::Refused(SegRefusal::Forged));
    assert_eq!(k2.state(g1.id()).unwrap().accepted, Lsn(0));
    let SegReply::State(repaired) = k2.step(&other, 2_000, 0, repair(written)).0 else {
        panic!("the genuine repair is accepted");
    };
    assert_eq!((repaired.accepted, repaired.last_masking), (Lsn(1), Lsn(0)));

    let fence = FenceCertificate {
        replies: vec![s1.signed_fenced(KeeperId(1)).unwrap(), s2.signed_fenced(KeeperId(2)).unwrap()],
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
    assert_eq!(k1.step(&other, 2_000, 0, SegRequest::Genesis { genesis: g2 }).0, SegReply::Created);

    // Forged checkpoint predecessor refused
    let mut bad_cp = cp;
    bad_cp.chain[0] ^= 1;
    let g_bad = genesis(Predecessor::Checkpoint(Box::new(bad_cp)), 2, 3);
    assert_eq!(k1.step(&other, 2_000, 0, SegRequest::Genesis { genesis: g_bad }).0, SegReply::Refused(SegRefusal::Forged));

    // Drop fenced segment
    assert!(matches!(k1.step(&other, 2_000, 0, SegRequest::Drop { segment: g1.id() }).0, SegReply::State(state) if state.is_fenced()));
    // Late append refuses Expired
    assert_eq!(k1.step(&w, 2_000, 0, req).0, SegReply::Refused(SegRefusal::Expired));
}

/// SCALE-v1.1 S7: a draining keeper refuses a new segment's genesis
/// `Draining` with no event (definite: nothing created), answers a retried
/// genesis of a segment it already holds `Created`, and keeps serving
/// appends to it; leaving draining takes new segments again.
#[test]
fn a_draining_keeper_refuses_new_segments_and_serves_its_own() {
    let mut k1 = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), 1_000, 16);
    let w = caller(1, "p1");
    let held = genesis(Predecessor::Empty, 1, 1);
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: held.clone() }).0, SegReply::Created);
    k1.set_draining(true);
    assert!(k1.draining());
    let fresh = genesis(Predecessor::Empty, 1, 2);
    let (reply, events) = k1.step(&caller(2, "p1"), 0, 0, SegRequest::Genesis { genesis: fresh.clone() });
    assert_eq!(reply, SegReply::Refused(SegRefusal::Draining));
    assert!(events.is_empty(), "a Draining refusal records nothing");
    assert_eq!(k1.live(), 1);
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: held.clone() }).0, SegReply::Created);
    let mut tw = TestWriter::new(1, &held);
    let append = tw.append(vec![logkeeper_testkit::sealed_fixture(false, b"ct1")], Lsn(0));
    assert!(matches!(k1.step(&w, 10, 0, append).0, SegReply::Accepted { accepted: Lsn(1), .. }));
    k1.set_draining(false);
    assert_eq!(k1.step(&caller(2, "p1"), 0, 0, SegRequest::Genesis { genesis: fresh }).0, SegReply::Created);
}

/// HEADS-v1 H2: a keeper that holds its chain at a seal's `previous_last`
/// refuses a different `previous` definitely (`Equivocated`, with its own
/// seal as evidence, nothing stored) on Append, Beacon and Repair; a
/// lagging keeper that does not hold it answers its state (not yet).
#[test]
fn a_keeper_refuses_a_wrong_previous_definitely() {
    let mut k1 = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), 1_000, 16);
    let mut k2 = Segments::new(KeeperIdentity::unsigned(KeeperId(2), Zone::new("b").unwrap(), None), 1_000, 16);
    let w = caller(1, "p1");
    let other = caller(2, "p1");
    let g = genesis(Predecessor::Empty, 1, 1);
    let id = g.id();
    for k in [&mut k1, &mut k2] {
        assert_eq!(k.step(&w, 0, 0, SegRequest::Genesis { genesis: g.clone() }).0, SegReply::Created);
    }
    let signer = logkeeper_contract::Signer::from_seed(&[1; 32]);
    let ct1 = logkeeper_testkit::sealed_fixture(false, b"ct1");
    let ct2 = logkeeper_testkit::sealed_fixture(false, b"ct2");
    let c1 = chain_step(&chain_base(id), &ct1);
    let c2 = chain_step(&c1, &ct2);
    let seal1 = BatchSeal::sign_batch(&signer, id, Lsn(1), Lsn(0), chain_base(id), c1, logkeeper_testkit::fixture_plain_root(Lsn(1), Lsn(0)), Lsn(0));
    let seal2 = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), c1, c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(1));
    let append = |at: u64, record: &Record, seal: BatchSeal| SegRequest::Append {
        segment: id,
        at: Lsn(at),
        records: vec![record.clone()],
        seal,
    };
    assert!(matches!(k1.step(&w, 10, 0, append(1, &ct1, seal1)).0, SegReply::Accepted { accepted: Lsn(1), .. }));

    // Append: the writer key signs batch 2 over another `previous`.
    let forged2 = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), [9; 32], c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(1));
    let (reply, events) = k1.step(&w, 20, 0, append(2, &ct2, forged2));
    assert_eq!(reply, SegReply::Refused(SegRefusal::Equivocated { held: Some(seal1) }));
    assert!(events.is_empty(), "a definite refusal stores nothing");
    assert_eq!(k1.state(id).unwrap().accepted, Lsn(1));
    // The two signed payloads are the evidence: the held seal's chain is
    // not the forged seal's `previous` at the same `previous_last`.
    assert_eq!(seal1.last, forged2.previous_last);
    assert!(seal1.equivocates(&forged2));
    // A seal whose span is not the request's batch is malformed.
    let shifted = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(0), chain_base(id), c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(0)), Lsn(1));
    assert_eq!(k1.step(&w, 20, 0, append(2, &ct2, shifted)).0, SegReply::Refused(SegRefusal::Malformed));
    // The genuine batch 2 is admitted.
    assert!(matches!(k1.step(&w, 30, 0, append(2, &ct2, seal2)).0, SegReply::Accepted { accepted: Lsn(2), .. }));

    // Beacon: another `previous` at a held `previous_last`, or a span
    // overlapping a held batch, is refused with the held seal at `last`.
    let beacon = |seal| SegRequest::Beacon { segment: id, seal };
    assert_eq!(
        k1.step(&w, 40, 0, beacon(forged2)).0,
        SegReply::Refused(SegRefusal::Equivocated { held: Some(seal2) })
    );
    let overlapping = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(0), chain_base(id), c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(0)), Lsn(2));
    assert_eq!(
        k1.step(&w, 40, 0, beacon(overlapping)).0,
        SegReply::Refused(SegRefusal::Equivocated { held: Some(seal2) })
    );
    // An honest beacon (seal 2 re-signed with a higher commit) is noted.
    let resigned = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), c1, c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(2));
    let SegReply::State(state) = k1.step(&w, 50, 0, beacon(resigned)).0 else {
        panic!("an honest beacon is answered with the state");
    };
    assert_eq!(state.commit, Lsn(2));
    // A lagging keeper (k2 holds nothing) cannot check: not yet, no refusal.
    assert!(matches!(k2.step(&w, 50, 0, beacon(forged2)).0, SegReply::State(_)));

    // Repair: k2, fenced, offered both records with the forged seal 2.
    assert!(matches!(
        k2.step(&other, 5_000, 0, SegRequest::Fence { segment: id }).0,
        SegReply::State(state) if state.is_fenced()
    ));
    let repair = |seals: Vec<BatchSeal>| SegRequest::Repair {
        segment: id,
        at: Lsn(1),
        records: vec![ct1.clone(), ct2.clone()],
        seals,
    };
    let (reply, events) = k2.step(&other, 5_000, 0, repair(vec![seal1, forged2]));
    assert!(matches!(reply, SegReply::Refused(SegRefusal::Equivocated { .. })));
    assert!(events.is_empty());
    assert_eq!(k2.state(id).unwrap().accepted, Lsn(0));
    let SegReply::State(state) = k2.step(&other, 5_000, 0, repair(vec![seal1, seal2])).0 else {
        panic!("the genuine repair is accepted");
    };
    assert_eq!(state.accepted, Lsn(2));
    assert_eq!(state.tip, Some(seal2));
}

/// HEADS-v1 H2, H7: a keeper can refuse a beacon from its records even
/// when no held seal signs the chain at the disputed position.
#[test]
fn beacon_refuses_a_wrong_chain_inside_a_held_batch_without_evidence() {
    let mut k1 = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), 1_000, 16);
    let w = caller(1, "p1");
    let g = genesis(Predecessor::Empty, 1, 1);
    let id = g.id();
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: g }).0, SegReply::Created);
    let signer = logkeeper_contract::Signer::from_seed(&[1; 32]);
    let ct1 = logkeeper_testkit::sealed_fixture(false, b"ct1");
    let ct2 = logkeeper_testkit::sealed_fixture(false, b"ct2");
    let ct3 = logkeeper_testkit::sealed_fixture(false, b"ct3");
    let c1 = chain_step(&chain_base(id), &ct1);
    let c2 = chain_step(&c1, &ct2);
    let c3 = chain_step(&c2, &ct3);
    let seal1 = BatchSeal::sign_batch(&signer, id, Lsn(1), Lsn(0), chain_base(id), c1, logkeeper_testkit::fixture_plain_root(Lsn(1), Lsn(0)), Lsn(0));
    let seal3 = BatchSeal::sign_batch(&signer, id, Lsn(3), Lsn(1), c1, c3, logkeeper_testkit::fixture_plain_root(Lsn(3), Lsn(1)), Lsn(1));
    let first = SegRequest::Append { segment: id, at: Lsn(1), records: vec![ct1], seal: seal1 };
    let second = SegRequest::Append { segment: id, at: Lsn(2), records: vec![ct2, ct3], seal: seal3 };
    assert!(matches!(k1.step(&w, 10, 0, first).0, SegReply::Accepted { accepted: Lsn(1), .. }));
    assert!(matches!(k1.step(&w, 20, 0, second).0, SegReply::Accepted { accepted: Lsn(3), .. }));
    // `(1, 2]`: the right `previous` at 1, another chain at 2.
    let mut wrong_chain = c2;
    wrong_chain[0] ^= 1;
    let s = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), c1, wrong_chain, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(2));
    assert!(s.links_onto(&seal1) && !seal1.equivocates(&s));
    assert!(seal3.equivocates(&s), "the spans overlap");
    let before = k1.state(id).unwrap();
    let (reply, events) = k1.step(&w, 30, 0, SegRequest::Beacon { segment: id, seal: s });
    assert_eq!(reply, SegReply::Refused(SegRefusal::Equivocated { held: None }));
    assert!(events.is_empty());
    assert_eq!(k1.state(id).unwrap(), before);
}

/// HEADS-v1 H1 (RTDB P29): base -> A@1, A -> B@2, then B@2 re-signed with
/// `previous = base`. A keeper holding B@2 refuses it definitely, as a
/// Beacon or as a duplicate Append, with the original B@2 as evidence
/// (`law::reseal_admission`; the two seals equivocate), and stores nothing.
/// An honest re-signature (same `previous_last` and `previous`, a higher
/// commit) is admitted.
#[test]
fn a_reseal_with_another_previous_is_equivocation() {
    let mut k1 = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), 1_000, 16);
    let w = caller(1, "p1");
    let g = genesis(Predecessor::Empty, 1, 1);
    let id = g.id();
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: g.clone() }).0, SegReply::Created);
    let signer = logkeeper_contract::Signer::from_seed(&[1; 32]);
    let ct1 = logkeeper_testkit::sealed_fixture(false, b"ct1");
    let ct2 = logkeeper_testkit::sealed_fixture(false, b"ct2");
    let base = chain_base(id);
    let c1 = chain_step(&base, &ct1);
    let c2 = chain_step(&c1, &ct2);
    let a = BatchSeal::sign_batch(&signer, id, Lsn(1), Lsn(0), base, c1, logkeeper_testkit::fixture_plain_root(Lsn(1), Lsn(0)), Lsn(0));
    let b = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), c1, c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(1));
    let append = |at: u64, records: Vec<Record>, seal: BatchSeal| SegRequest::Append {
        segment: id,
        at: Lsn(at),
        records,
        seal,
    };
    let beacon = |seal| SegRequest::Beacon { segment: id, seal };
    assert!(matches!(
        k1.step(&w, 10, 0, append(1, vec![ct1.clone()], a)).0,
        SegReply::Accepted { accepted: Lsn(1), .. }
    ));
    assert!(matches!(
        k1.step(&w, 20, 0, append(2, vec![ct2.clone()], b)).0,
        SegReply::Accepted { accepted: Lsn(2), .. }
    ));

    // B@2 re-signed over the base: `(0, 2]` with `previous = base`. Its
    // `previous` is right at 0 and its chain right at 2, so only the held
    // seal at 2 shows the lie.
    let over_base = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(0), base, c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(0)), Lsn(2));
    assert!(!over_base.reseals(&b) && over_base.equivocates(&b));
    let before = k1.state(id).unwrap();
    let (reply, events) = k1.step(&w, 30, 0, beacon(over_base));
    assert_eq!(reply, SegReply::Refused(SegRefusal::Equivocated { held: Some(b) }));
    assert!(events.is_empty());
    let (reply, events) = k1.step(&w, 30, 0, append(1, vec![ct1.clone(), ct2.clone()], over_base));
    assert_eq!(reply, SegReply::Refused(SegRefusal::Equivocated { held: Some(b) }));
    assert!(events.is_empty());
    // `previous_last` kept, `previous = base`: refused with B@2 too.
    let other_previous = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), base, c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(2));
    assert_eq!(
        k1.step(&w, 30, 0, beacon(other_previous)).0,
        SegReply::Refused(SegRefusal::Equivocated { held: Some(b) })
    );
    assert_eq!(
        k1.step(&w, 30, 0, append(2, vec![ct2.clone()], other_previous)).0,
        SegReply::Refused(SegRefusal::Equivocated { held: Some(b) })
    );
    assert_eq!(k1.state(id).unwrap(), before, "a definite refusal changes nothing");

    // An honest re-signature of B@2 is admitted, as a Beacon and as a
    // duplicate Append.
    let honest = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), c1, c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(2));
    assert!(honest.reseals(&b));
    let SegReply::State(state) = k1.step(&w, 40, 0, beacon(honest)).0 else {
        panic!("an honest re-signature is answered with the state");
    };
    assert_eq!(state.commit, Lsn(2));
    assert!(matches!(
        k1.step(&w, 40, 0, append(2, vec![ct2], honest)).0,
        SegReply::Accepted { accepted: Lsn(2), .. }
    ));
}

/// HEADS-v1 H1 (PROOF-TASKS `HEADS-H8-reseal-keeps-previous`): a duplicate
/// Append of a held batch, with the original `previous_last` and `previous`
/// but a valid signature over another `chain`, is refused with the held
/// seal as evidence before any other check, as Beacon; nothing is noted.
/// An honest duplicate is still `Accepted` and can advance the commit.
#[test]
fn a_duplicate_append_with_another_chain_is_equivocation() {
    let mut k1 = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), 1_000, 16);
    let w = caller(1, "p1");
    let g = genesis(Predecessor::Empty, 1, 1);
    let id = g.id();
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: g.clone() }).0, SegReply::Created);
    let signer = logkeeper_contract::Signer::from_seed(&[1; 32]);
    let ct1 = logkeeper_testkit::sealed_fixture(false, b"ct1");
    let ct2 = logkeeper_testkit::sealed_fixture(false, b"ct2");
    let base = chain_base(id);
    let c1 = chain_step(&base, &ct1);
    let c2 = chain_step(&c1, &ct2);
    let a = BatchSeal::sign_batch(&signer, id, Lsn(1), Lsn(0), base, c1, logkeeper_testkit::fixture_plain_root(Lsn(1), Lsn(0)), Lsn(0));
    let b = BatchSeal::sign_batch(&signer, id, Lsn(2), Lsn(1), c1, c2, logkeeper_testkit::fixture_plain_root(Lsn(2), Lsn(1)), Lsn(1));
    let append = |at: u64, records: Vec<Record>, seal: BatchSeal| SegRequest::Append {
        segment: id,
        at: Lsn(at),
        records,
        seal,
    };
    assert!(matches!(
        k1.step(&w, 10, 0, append(1, vec![ct1], a)).0,
        SegReply::Accepted { accepted: Lsn(1), .. }
    ));
    assert!(matches!(
        k1.step(&w, 20, 0, append(2, vec![ct2.clone()], b)).0,
        SegReply::Accepted { accepted: Lsn(2), .. }
    ));

    let mut wrong_chain = b.chain;
    wrong_chain[0] ^= 1;
    let other_chain = BatchSeal::sign_batch(
        &signer, id, b.last, b.previous_last, b.previous, wrong_chain, b.plain_root, Lsn(2),
    );
    assert!(!other_chain.reseals(&b) && other_chain.equivocates(&b));
    let before = k1.state(id).unwrap();
    let (reply, events) = k1.step(&w, 30, 0, append(2, vec![ct2.clone()], other_chain));
    assert_eq!(reply, SegReply::Refused(SegRefusal::Equivocated { held: Some(b) }));
    assert!(events.is_empty(), "a definite refusal stores nothing");
    assert_eq!(k1.state(id).unwrap(), before, "a definite refusal changes nothing");

    let honest = BatchSeal::sign_batch(&signer, id, b.last, b.previous_last, b.previous, b.chain, b.plain_root, Lsn(2));
    assert!(matches!(
        k1.step(&w, 40, 0, append(2, vec![ct2], honest)).0,
        SegReply::Accepted { accepted: Lsn(2), .. }
    ));
    let after = k1.state(id).unwrap();
    assert_eq!(after.commit, Lsn(2));
    assert_eq!(after.signed, Some(honest));
}

#[test]
fn plaintext_root_mismatch_refuses_append_repair_replay_and_serving() {
    let g = genesis(Predecessor::Empty, 1, 1);
    let id = g.id();
    let w = caller(1, "p1");
    let mut keeper = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), 1_000, 16);
    keeper.step(&w, 0, 0, SegRequest::Genesis { genesis: g.clone() });
    let mut writer = TestWriter::new(1, &g);
    let genuine = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"ct")], Lsn(0),
    );
    let SegRequest::Append { mut records, seal, .. } = genuine.clone() else {
        unreachable!();
    };
    records[0].plain_commit[0] ^= 1;
    let (reply, events) = keeper.step(&w, 1, 0, SegRequest::Append {
        segment: id, at: Lsn(1), records: records.clone(), seal,
    });
    assert_eq!(reply, SegReply::Refused(SegRefusal::Equivocated { held: None }));
    assert!(events.is_empty());
    assert_eq!(keeper.state(id).unwrap().accepted, Lsn(0));
    let event = logkeeper_proto::Event::Accepted {
        segment: id, at: Lsn(1), records: records.clone(), seals: vec![seal], witnessed_us: 0,
    };
    assert_eq!(keeper.replay(event, 1), Err(SegRefusal::PlainRootMismatch { seal }));
    assert_eq!(keeper.state(id).unwrap().accepted, Lsn(0));

    keeper.step(&w, 2, 0, SegRequest::Fence { segment: id });
    let (reply, events) = keeper.step(&w, 3, 0, SegRequest::Repair {
        segment: id, at: Lsn(1), records, seals: vec![seal],
    });
    assert_eq!(reply, SegReply::Refused(SegRefusal::PlainRootMismatch { seal }));
    assert!(events.is_empty());

    let mut keeper = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), 1_000, 16);
    keeper.step(&w, 0, 0, SegRequest::Genesis { genesis: g });
    assert!(matches!(keeper.step(&w, 1, 0, genuine).0, SegReply::Accepted { .. }));
    let Some(super::Slot::Live(live)) = keeper.slots.get_mut(&id) else {
        panic!("live slot");
    };
    live.records[0].plain_commit[0] ^= 1;
    for request in [
        SegRequest::Read { segment: id, from: Lsn(1), max: 1 },
        SegRequest::PlainBatch { segment: id, at: Lsn(1) },
    ] {
        assert_eq!(keeper.step(&w, 4, 0, request).0, SegReply::Refused(SegRefusal::PlainRootMismatch { seal }));
    }
}

/// R88 tests 1, 3 and 4 (keeper): a node of another pool of the genesis's
/// storage domain reads, fences, repairs and drops, but never creates,
/// appends, beacons or trims; another domain does nothing; the writer key
/// counts only in its own pool; a genesis's domain must be its creator's;
/// a cross-pool fence waits out the writer's silence and then shuts the
/// writer out.
#[test]
fn another_pool_of_the_domain_reads_fences_and_drops_but_never_writes() {
    let ids = Arc::new(TestIdentities::new());
    let id1 = Arc::new(ids.issue(KeeperId(1)));
    let mut k1 = Segments::new(KeeperIdentity::signed(Zone::new("a").unwrap(), None, id1, ids.clone()), 1_000, 16);
    let not_in_scope = SegReply::Refused(SegRefusal::NotInScope);

    let g1 = genesis(Predecessor::Empty, 1, 1);
    let segment = g1.id();
    let w = caller(1, "p1");
    let neighbour = caller(2, "p2");
    let mut stranger = caller(3, "p2");
    stranger.domain = logkeeper_contract::DomainId::new("other");
    let mut stranger_same_pool = caller(4, "p1");
    stranger_same_pool.domain = logkeeper_contract::DomainId::new("other");

    // Test 3: a genesis whose domain is not its creator's is refused, as is
    // a genesis for pool `p1` from a node of pool `p2`.
    let mut elsewhere = g1.clone();
    elsewhere.domain = logkeeper_contract::DomainId::new("other").unwrap();
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: elsewhere }).0, not_in_scope);
    assert_eq!(k1.step(&neighbour, 0, 0, SegRequest::Genesis { genesis: g1.clone() }).0, not_in_scope);
    assert_eq!(k1.step(&w, 0, 0, SegRequest::Genesis { genesis: g1.clone() }).0, SegReply::Created);

    let mut tw = TestWriter::new(1, &g1);
    let first = tw.append(vec![logkeeper_testkit::sealed_fixture(false, b"ct1")], Lsn(0));
    assert!(matches!(k1.step(&w, 10, 0, first.clone()).0, SegReply::Accepted { accepted: Lsn(1), .. }));

    // Test 1: reads are domain verbs.
    let reads = [
        SegRequest::Query { segment },
        SegRequest::Read { segment, from: Lsn(1), max: 8 },
        SegRequest::Describe { segment },
        SegRequest::PlainBatch { segment, at: Lsn(1) },
    ];
    for request in reads.clone() {
        assert_ne!(k1.step(&neighbour, 20, 0, request.clone()).0, not_in_scope, "{request:?}");
        // Test 2: another storage domain, in another pool or the same one.
        assert_eq!(k1.step(&stranger, 20, 0, request.clone()).0, not_in_scope, "{request:?}");
        assert_eq!(k1.step(&stranger_same_pool, 20, 0, request.clone()).0, not_in_scope, "{request:?}");
    }
    // Writes stay with the genesis's pool: `Append`, `Beacon` (the seal
    // carrier) and prefix `Trim` are `NotInScope`, not `NotWriter`.
    for request in [first.clone(), tw.beacon(Lsn(1)), SegRequest::Trim { segment, through: Lsn(0) }] {
        assert_eq!(k1.step(&neighbour, 20, 0, request.clone()).0, not_in_scope, "{request:?}");
    }
    // Test 3: the writer's key under its other-pool certificate is not the
    // writer, for writes and reads alike.
    let writer_elsewhere = caller(1, "p2");
    let second = tw.append(vec![logkeeper_testkit::sealed_fixture(false, b"ct2")], Lsn(1));
    assert_eq!(k1.step(&writer_elsewhere, 20, 0, second.clone()).0, not_in_scope);
    assert_eq!(k1.step(&writer_elsewhere, 20, 0, SegRequest::Query { segment }).0, not_in_scope);

    // Test 4: a cross-pool non-writer fence waits `quiet_ms` of the
    // writer's silence...
    assert!(matches!(
        k1.step(&neighbour, 500, 0, SegRequest::Fence { segment }).0,
        SegReply::Refused(SegRefusal::NotSilent { .. })
    ));
    assert_eq!(k1.step(&stranger, 2_000, 10_000, SegRequest::Fence { segment }).0, not_in_scope);
    assert!(!k1.state(segment).unwrap().is_fenced());
    // ...then fences, and the old writer's next append is `Fenced`.
    let SegReply::State(fenced) = k1.step(&neighbour, 2_000, 10_000, SegRequest::Fence { segment }).0 else {
        panic!("a domain fence after silence fences");
    };
    assert!(fenced.is_fenced());
    assert_eq!(k1.step(&w, 2_001, 10_000, second).0, SegReply::Refused(SegRefusal::Fenced));
    // Repair is a domain verb; another domain's repair is refused.
    let SegRequest::Append { records, seal, .. } = first else { unreachable!() };
    let repair = SegRequest::Repair { segment, at: Lsn(1), records, seals: vec![seal] };
    assert_ne!(k1.step(&neighbour, 2_002, 10_000, repair.clone()).0, not_in_scope);
    assert_eq!(k1.step(&stranger, 2_002, 10_000, repair).0, not_in_scope);
    // Drop is a domain verb: refused from another domain, admitted from a
    // neighbour pool.
    assert_eq!(k1.step(&stranger, 2_003, 10_000, SegRequest::Drop { segment }).0, not_in_scope);
    assert_ne!(k1.step(&neighbour, 2_003, 10_000, SegRequest::Drop { segment }).0, not_in_scope);
}

/// R88 test 2 (keeper): a reserved pool's certificate (`keepers`,
/// `control`) and a caller of another cell have no standing on any segment,
/// whatever the verb.
#[test]
fn reserved_pools_and_other_cells_have_no_segment_standing() {
    let ids = Arc::new(TestIdentities::new());
    let id1 = Arc::new(ids.issue(KeeperId(1)));
    let mut k1 = Segments::new(KeeperIdentity::signed(Zone::new("a").unwrap(), None, id1, ids.clone()), 1_000, 16);
    let not_in_scope = SegReply::Refused(SegRefusal::NotInScope);
    let g1 = genesis(Predecessor::Empty, 1, 1);
    let segment = g1.id();
    assert_eq!(k1.step(&caller(1, "p1"), 0, 0, SegRequest::Genesis { genesis: g1 }).0, SegReply::Created);
    let mut other_cell = caller(5, "p1");
    other_cell.scope.cell = CellId::new("c2").unwrap();
    for who in [caller(6, PoolId::KEEPERS), caller(7, PoolId::CONTROL), other_cell] {
        for request in [
            SegRequest::Query { segment },
            SegRequest::Describe { segment },
            SegRequest::Fence { segment },
            SegRequest::Drop { segment },
            SegRequest::Trim { segment, through: Lsn(0) },
        ] {
            assert_eq!(k1.step(&who, 5_000, 10_000, request.clone()).0, not_in_scope, "{who:?} {request:?}");
        }
    }
}
