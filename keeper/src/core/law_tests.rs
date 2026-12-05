//! The keeper laws K2 to K7 (`law/src/segment.rs`, `verification/formal-inventory.md`)
//! checked over random runs of the shipped step function: a writer that
//! appends (some batches never reach this keeper), retries with other bytes
//! or masking bits, beacons and trims; outsiders that append, fence,
//! repair (genuine, forged, or with a masking bit flipped) and drop; time
//! that passes and expires. After
//! every step the keeper's state is checked against a model of what it
//! may hold, and the persisted events replay to the same state.

mod fixtures;

use logkeeper_contract::Zone;
use logkeeper_contract::{BatchSeal, KeeperId, Lsn, Record};
use logkeeper_proto::{Event, SegRefusal, SegReply, SegRequest, SegState};

use super::{Segments, TestWriter};
use crate::KeeperIdentity;
use fixtures::{EXPIRY, Gen, QUIET, caller, genesis, tamper};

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
    let mut keeper = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), QUIET, 16)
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
        0,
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
        let (reply, events) = keeper.step(&caller(who), now, 0, request);
        log.extend(events);
        let after = keeper.state(id).unwrap();

        // K6(c): a tombstone is permanent, and reports what it kept.
        if dropped {
            assert!(
                after.is_fenced() && scalars(&after) == scalars(&before),
                "tombstone moved"
            );
            if let SegReply::State(answer) = &reply {
                assert!(answer.is_fenced());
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
            assert!(before.accepted.0 == base - 1 || before.is_fenced());
            if before.is_fenced() {
                drops.asked += 1;
            } else {
                drops.expired += 1;
            }
            // K4, K7 across the drop: the tombstone's query answer reports
            // no scalar below the live segment's.
            assert_eq!(after.accepted, before.accepted);
            let answer = keeper
                .step(&caller(2), now, 0, SegRequest::Query { segment: id })
                .0;
            let SegReply::State(answer) = answer else {
                panic!("a tombstone answers Fenced, got {answer:?}");
            };
            assert!(answer.is_fenced());
            assert_eq!(answer, after);
            for (b, a) in scalars(&before).iter().zip(scalars(&after)) {
                assert!(a >= *b, "dropping lowered {before:?} to {after:?}");
            }
            before = after;
            continue;
        }

        // K2: fenced is monotone; once fenced, only repair moves accepted.
        assert!(!before.is_fenced() || after.is_fenced(), "unfenced");
        if before.is_fenced() && after.accepted != before.accepted {
            assert!(is_repair, "accepted moved on a fenced segment by {reply:?}");
        }
        if !before.is_fenced() && after.accepted != before.accepted {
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
                0,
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
    let mut restarted = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), QUIET, 16)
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
        restarted.replay(event, 0).expect("valid replay event");
    }
    let (a, b) = (restarted.state(id).unwrap(), keeper.state(id).unwrap());
    let shape = |s: &SegState| (s.is_fenced(), s.accepted, s.last_masking, s.base);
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
