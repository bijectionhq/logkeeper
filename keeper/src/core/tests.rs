use std::sync::Arc;

use logkeeper_contract::{
    BatchSeal, CellId, Checkpoint, DbId, DbRef, Digest32, FenceCertificate, KeeperId, LOG_FORMAT,
    Lsn, Member, NodeId, PoolId, Predecessor, Record, Scope, SegmentGenesis, SegmentId, SegmentRef,
    chain_base, chain_step, root_digest,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use logkeeper_testkit::TestIdentities;

use super::{Caller, MAX_WITNESS_STEP, Segments};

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

#[test]
fn a_witness_is_signed_for_the_keepers_own_cell_only_and_touches_nothing() {
    let ids = Arc::new(TestIdentities::new());
    let c1 = CellId::new("c1").unwrap();
    let witness = |cell: &CellId, nonce: u8| SegRequest::Witness {
        cell: cell.clone(),
        nonce: [nonce; 32],
    };
    // A keeper that knows no cell, or has no identity, answers nothing.
    let mut bare = Segments::new(KeeperId(1), "a", 1_000, 16).with_identity(Arc::new(ids.issue(KeeperId(1))));
    assert_eq!(
        bare.step_witnessed(&caller(1, "p1"), 0, 5, witness(&c1, 1)).0,
        SegReply::Refused(SegRefusal::NotInScope)
    );
    let mut anonymous = Segments::new(KeeperId(1), "a", 1_000, 16).with_cell(c1.clone());
    assert_eq!(
        anonymous.step_witnessed(&caller(1, "p1"), 0, 5, witness(&c1, 1)).0,
        SegReply::Refused(SegRefusal::NotFound)
    );

    let mut k = Segments::new(KeeperId(1), "a", 1_000, 16)
        .with_identity(Arc::new(ids.issue(KeeperId(1))))
        .with_cell(c1.clone());
    let (reply, events) = k.step_witnessed(&caller(1, "control"), 0, 1_234_567, witness(&c1, 1));
    assert!(events.is_empty());
    let SegReply::Witnessed(answer) = reply else {
        panic!("expected a witness, got {reply:?}");
    };
    assert_eq!((answer.keeper, answer.zone.as_str(), answer.at_us), (KeeperId(1), "a", 1_234_567));
    assert!(answer.verifies(&c1, &[1; 32], ids.as_ref()));
    assert!(!answer.verifies(&c1, &[2; 32], ids.as_ref()));
    assert!(k.list().is_empty());

    // A caller of another cell, or naming another cell, is refused.
    let c2 = CellId::new("c2").unwrap();
    let mut foreign = caller(1, "p1");
    foreign.scope.cell = c2.clone();
    for (who, cell) in [(&foreign, &c2), (&foreign, &c1), (&caller(1, "p1"), &c2)] {
        assert_eq!(
            k.step_witnessed(who, 0, 5, witness(cell, 1)),
            (SegReply::Refused(SegRefusal::NotInScope), Vec::new())
        );
    }
}

/// The signed witness time is monotone per keeper: a clock that goes
/// backwards signs the last value; one that jumps more than
/// `MAX_WITNESS_STEP` past it (beyond the monotonic time elapsed)
/// refuses `Unavailable`; the restored last value bounds a restart.
#[test]
fn witness_time_never_goes_backwards_and_refuses_a_wild_jump() {
    let ids = Arc::new(TestIdentities::new());
    let c1 = CellId::new("c1").unwrap();
    let keeper = || {
        Segments::new(KeeperId(1), "a", 1_000, 16)
            .with_identity(Arc::new(ids.issue(KeeperId(1))))
            .with_cell(c1.clone())
    };
    let step_us = i64::try_from(MAX_WITNESS_STEP.as_micros()).unwrap();
    let ask = |k: &mut Segments, now_ms: u64, wall_us: i64| {
        let request = SegRequest::Witness {
            cell: c1.clone(),
            nonce: [1; 32],
        };
        match k.step_witnessed(&caller(1, "control"), now_ms, wall_us, request) {
            (SegReply::Witnessed(answer), events) => {
                assert!(events.is_empty());
                Ok(answer.at_us)
            }
            (SegReply::Refused(refusal), _) => Err(refusal),
            (other, _) => panic!("unexpected {other:?}"),
        }
    };
    let base = 1_800_000_000_000_000;
    let mut k = keeper();
    assert_eq!(ask(&mut k, 0, base), Ok(base));
    // A clock that went backwards signs the last value.
    assert_eq!(ask(&mut k, 1, base - 60_000_000), Ok(base));
    assert_eq!(k.witness_last(), Some(base));
    // Forward within the step bound signs the clock.
    assert_eq!(ask(&mut k, 2, base + step_us), Ok(base + step_us));
    // A jump beyond it refuses and changes nothing.
    let wild = base + step_us + 2 * step_us;
    assert_eq!(ask(&mut k, 3, wild), Err(SegRefusal::Unavailable));
    assert_eq!(k.witness_last(), Some(base + step_us));
    // Monotonic time elapsed widens the bound: an idle keeper is not stuck.
    let idle_ms = u64::try_from(2 * step_us / 1000).unwrap();
    assert_eq!(ask(&mut k, 3 + idle_ms, wild), Ok(wild));

    // A restart restores the last signed time: a clock behind it signs it.
    let mut restarted = keeper().with_witness_last(k.witness_last());
    assert_eq!(ask(&mut restarted, 0, base), Ok(wild));
    // The bound then applies from the restarted keeper's first signature.
    assert_eq!(
        ask(&mut restarted, 1, wild + 2 * step_us),
        Err(SegRefusal::Unavailable)
    );
}
