//! The keeper laws K2 to K7 (`law/src/segment.rs`, `verification/formal-inventory.md`)
//! checked over random runs of the shipped step function: a writer that
//! appends (some batches never reach this keeper), retries with other bytes
//! or masking bits, beacons and trims; outsiders that append, fence,
//! repair (genuine, forged, or with a masking bit flipped) and drop; time
//! that passes and expires. After
//! every step the keeper's state is checked against a model of what it
//! may hold, and the persisted events replay to the same state.

use logkeeper_contract::next::log::{
    BatchSeal, CellId, Checkpoint, DbId, DbRef, KeeperId, LOG_FORMAT, Lsn, Member, NodeId, PoolId,
    Predecessor, Record, SegmentGenesis, SegmentRef, Signer, chain_base, root_digest,
};

use super::keeper::{Caller, Segments, TestWriter};
use logkeeper_proto::{Event, SegRefusal, SegReply, SegRequest, SegState};

struct Gen(u64);

impl Gen {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

const QUIET: u64 = 100;
const EXPIRY: u64 = QUIET * 60;

fn caller(key: u8) -> Caller {
    Caller {
        key: [key; 32],
        node: logkeeper_contract::next::NodeId(1),
        scope: logkeeper_contract::next::Scope {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
        },
    }
}

fn root_at(through: u64, masking_base: u64) -> Predecessor {
    if through == 0 {
        return Predecessor::Empty;
    }
    let prev_signer = Signer::from_seed(&[7; 32]);
    let prev_genesis = SegmentGenesis {
        format: LOG_FORMAT,
        db: DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(1),
        },
        writer: [7; 32],
        writer_node: NodeId(7),
        segment_key: prev_signer.public_key(),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: ["a", "b", "c"]
            .iter()
            .zip(1..)
            .map(|(zone, k)| Member {
                keeper: KeeperId(k),
                zone: (*zone).to_owned(),
            })
            .collect(),
        masking_base: Lsn(0),
        nonce: 7,
    };
    let prev_ref = SegmentRef::new(prev_genesis);
    let chain = chain_base(prev_ref.id);
    let seal = BatchSeal::sign_batch(&prev_signer, prev_ref.id, Lsn(through), chain, Lsn(through));
    let cp = Checkpoint::committed(
        &prev_ref,
        Lsn(through),
        chain,
        root_digest(b"root"),
        Lsn(masking_base),
        seal,
    );
    Predecessor::Checkpoint(Box::new(cp))
}

fn genesis(base: u64, masking_base: u64, nonce: u128) -> SegmentGenesis {
    SegmentGenesis {
        format: LOG_FORMAT,
        db: DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(1),
        },
        writer: [1; 32],
        writer_node: NodeId(1),
        segment_key: TestWriter::key(1),
        base: Lsn(base),
        predecessor: root_at(base - 1, masking_base),
        members: ["a", "b", "c"]
            .iter()
            .zip(1..)
            .map(|(zone, k)| Member {
                keeper: KeeperId(k),
                zone: (*zone).to_owned(),
            })
            .collect(),
        masking_base: Lsn(masking_base),
        nonce,
    }
}

/// What the writer wrote: every record and the seal of every batch.
struct Written {
    records: Vec<Record>,
    seals: Vec<BatchSeal>,
}

impl Written {
    fn at(&self, base: u64, position: u64) -> &Record {
        &self.records[(position - base) as usize]
    }
}

/// `record` changed the way a malicious caller might: its masking bit
/// flipped alone (the bit then disagrees with the sealed bytes' leading
/// byte), flipped together with that byte (the leaf no longer meets the
/// writer's seal), or other bytes.
fn tamper(g: &mut Gen, record: &Record) -> Record {
    let mut record = record.clone();
    match g.below(3) {
        0 => record.masking = !record.masking,
        1 => {
            let mut bytes = record.bytes.to_vec();
            bytes[0] ^= 1;
            record = Record::sealed(bytes).expect("a 0 or 1 leading byte");
        }
        _ => record = logkeeper_testkit::sealed_fixture(record.masking, b"forged"),
    }
    record
}

/// One random run against one keeper. Returns how many steps changed
/// `accepted`, so the caller can tell the runs exercised something.
/// The scalars a keeper reports for a segment.
fn scalars(s: &SegState) -> [Lsn; 4] {
    [s.accepted, s.commit, s.last_masking, s.base]
}

#[derive(Default)]
struct Drops {
    expired: usize,
    asked: usize,
}

fn run(seed: u64, drops: &mut Drops) -> usize {
    let mut g = Gen::new(seed);
    let base = 1 + g.below(5);
    let masking_base = g.below(base);
    let g0 = genesis(base, masking_base, u128::from(seed));
    let id = g0.id();
    let mut keeper = Segments::new(KeeperId(1), "a", QUIET, 16)
        .with_expiry(EXPIRY)
        .unwrap();
    let mut writer = TestWriter::new(1, &g0);
    let mut written = Written {
        records: Vec::new(),
        seals: Vec::new(),
    };
    let mut log = Vec::new();
    let mut now = 0;
    let (reply, events) = keeper.step(
        &caller(1),
        now,
        SegRequest::Genesis {
            genesis: g0.clone(),
        },
    );
    assert_eq!(reply, SegReply::Created);
    log.extend(events);

    let mut before = keeper.state(id).unwrap();
    let mut dropped = false;
    let mut moved = 0;
    // The lowest retained position `base` the highest trim asked for allows (K6a).
    let mut retained_base = base;
    for step in 0..120 {
        now += g.below(QUIET * 3);
        if g.one_in(40) {
            now += EXPIRY;
        }
        let request = match g.below(12) {
            // The writer's next batch; one in four never reaches this keeper.
            0..=3 => {
                let n = 1 + g.below(3) as usize;
                let records: Vec<Record> = (0..n)
                    .map(|i| {
                        let body = format!("{seed}/{step}/{i}");
                        logkeeper_testkit::sealed_fixture(g.one_in(3), body.as_bytes())
                    })
                    .collect();
                written.records.extend(records.iter().cloned());
                let commit = Lsn(base - 1 + g.below(written.records.len() as u64 + 1));
                let request = writer.append(records, commit);
                if let SegRequest::Append { seal, .. } = &request {
                    written.seals.push(*seal);
                }
                if g.one_in(4) {
                    continue;
                }
                request
            }
            // A retry of a held position with other bytes or a flipped bit.
            4 if !written.records.is_empty() => {
                let at = base + g.below(written.records.len() as u64);
                let record = tamper(&mut g, written.at(base, at));
                let seal = *written.seals.iter().find(|s| s.last.0 >= at).unwrap();
                SegRequest::Append {
                    segment: id,
                    at: Lsn(at),
                    records: vec![record],
                    seal,
                }
            }
            5 => SegRequest::Fence { segment: id },
            // Repair of everything the writer wrote past this keeper,
            // sometimes with one record forged.
            6 => {
                let state = keeper.state(id).unwrap();
                let from = state.accepted.0 + 1;
                let end = base - 1 + written.records.len() as u64;
                if from > end {
                    continue;
                }
                let mut records: Vec<Record> =
                    (from..=end).map(|p| written.at(base, p).clone()).collect();
                if g.one_in(3) {
                    let i = g.below(records.len() as u64) as usize;
                    records[i] = tamper(&mut g, &records[i]);
                }
                SegRequest::Repair {
                    segment: id,
                    at: Lsn(from),
                    records,
                    seals: written.seals.clone(),
                }
            }
            7 => SegRequest::Trim {
                segment: id,
                through: Lsn(g.below(base + written.records.len() as u64 + 2)),
            },
            8 => match written.seals.last() {
                Some(seal) => SegRequest::Beacon {
                    segment: id,
                    seal: *seal,
                },
                None => continue,
            },
            9 if g.one_in(4) => SegRequest::Drop { segment: id },
            10 => SegRequest::Genesis {
                genesis: g0.clone(),
            },
            _ => SegRequest::Query { segment: id },
        };
        let who = if g.one_in(5) { 2 } else { 1 };
        let kind = std::mem::discriminant(&request);
        let is_repair = matches!(request, SegRequest::Repair { .. });
        let trim = match &request {
            SegRequest::Trim { through, .. } if who == 1 => Some(through.0),
            _ => None,
        };
        let (reply, events) = keeper.step(&caller(who), now, request);
        log.extend(events);
        let after = keeper.state(id).unwrap();

        // K6(c): a tombstone is permanent, and reports what it kept.
        if dropped {
            assert!(
                after.fenced && scalars(&after) == scalars(&before),
                "tombstone moved"
            );
            if let SegReply::Fenced(answer) = &reply {
                assert_eq!(scalars(answer), scalars(&before));
            }
            if kind
                == std::mem::discriminant(&SegRequest::Genesis {
                    genesis: g0.clone(),
                })
            {
                assert_eq!(reply, SegReply::Refused(SegRefusal::Fenced));
            }
            continue;
        }
        if keeper.genesis_of(id).is_none() {
            // Dropped now (by `Drop` after a fence, or by expiry).
            dropped = true;
            // K6(b): expiry only takes an empty segment; drop only a fenced one.
            assert!(before.accepted.0 == base - 1 || before.fenced);
            if before.fenced {
                drops.asked += 1;
            } else {
                drops.expired += 1;
            }
            // K4, K7 across the drop: the tombstone's query answer reports
            // no scalar below the live segment's.
            assert_eq!(after.accepted, before.accepted);
            let answer = keeper
                .step(&caller(2), now, SegRequest::Query { segment: id })
                .0;
            let SegReply::Fenced(answer) = answer else {
                panic!("a tombstone answers Fenced, got {answer:?}");
            };
            assert_eq!(answer, after);
            for (b, a) in scalars(&before).iter().zip(scalars(&after)) {
                assert!(a >= *b, "dropping lowered {before:?} to {after:?}");
            }
            before = after;
            continue;
        }

        // K2: fenced is monotone; once fenced, only repair moves accepted.
        assert!(!before.fenced || after.fenced, "unfenced");
        if before.fenced && after.accepted != before.accepted {
            assert!(is_repair, "accepted moved on a fenced segment by {reply:?}");
        }
        if !before.fenced && after.accepted != before.accepted {
            assert!(
                !is_repair && who == 1,
                "only the writer's append moves an unfenced segment"
            );
        }
        assert!(after.accepted >= before.accepted);
        if after.accepted != before.accepted {
            moved += 1;
            // K1, K5: a stored batch ends at a writer seal of these records.
            let tip = after.tip.expect("a stored batch keeps its seal");
            assert_eq!(tip.last, after.accepted);
            assert!(written.seals.contains(&tip));
        }

        // K3: every held position holds what the writer wrote there.
        let read = keeper
            .step(
                &caller(1),
                now,
                SegRequest::Read {
                    segment: id,
                    from: after.base,
                    max: 1 << 16,
                },
            )
            .0;
        let SegReply::Records { records, .. } = read else {
            panic!("expected records, got {read:?}");
        };
        let expected_len = after.accepted.0.saturating_add(1).saturating_sub(after.base.0);
        assert_eq!(records.len() as u64, expected_len);
        for (at, record) in &records {
            assert_eq!(record, written.at(base, at.0), "position {at:?} changed");
        }

        // K4: the highest masking position at or below accepted, or the base.
        let expect = (base..=after.accepted.0)
            .rev()
            .find(|p| written.at(base, *p).masking)
            .unwrap_or(masking_base);
        assert_eq!(after.last_masking.0, expect);
        assert!(after.last_masking >= before.last_masking);

        // K6(a): trim never advances `base` past `min(through, accepted) + 1`.
        if let Some(through) = trim {
            retained_base = retained_base.max(through.min(before.accepted.0).saturating_add(1));
        }
        assert_eq!(after.base.0, retained_base, "base");

        // K7: commit_seen is monotone.
        assert!(after.commit >= before.commit);

        before = after;
    }

    // Replay restores what the run left (commit is volatile).
    let mut restarted = Segments::new(KeeperId(1), "a", QUIET, 16)
        .with_expiry(EXPIRY)
        .unwrap();
    // K7 after a restart: at least the max commit over replayed seals.
    let replayed_commit = log
        .iter()
        .filter_map(|event| match event {
            Event::Accepted { seals, .. } => seals.iter().map(|s| s.commit).max(),
            _ => None,
        })
        .max();
    for event in log {
        restarted.replay(event, 0);
    }
    let (a, b) = (restarted.state(id).unwrap(), keeper.state(id).unwrap());
    let shape = |s: &SegState| (s.fenced, s.accepted, s.last_masking, s.base);
    assert_eq!(shape(&a), shape(&b));
    if let Some(commit) = replayed_commit {
        assert!(a.commit >= commit, "restarted below a replayed seal");
    }
    assert!(a.commit <= b.commit, "replay invented a commit");
    moved
}

#[test]
fn keeper_laws_hold_over_random_runs() {
    let mut drops = Drops::default();
    let moved: usize = (0..300).map(|seed| run(seed, &mut drops)).sum();
    assert!(moved > 600, "the runs stored too little: {moved}");
    assert!(
        drops.expired > 5 && drops.asked > 5,
        "too few drops: {} by expiry, {} asked",
        drops.expired,
        drops.asked
    );
}
