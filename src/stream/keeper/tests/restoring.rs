use std::fs;

use super::{
    scrubbing::{flip, sample, scrub_pass},
    *,
};
use crate::stream::keeper::state::Payload;

fn restore(stream: StreamId, at: u64, record: &'static [u8]) -> Request {
    Request::Restore {
        stream,
        at: Lsn(at),
        record: Bytes::from_static(record),
    }
}

fn damaged() -> Request {
    Request::Damaged {
        cursor: StreamId(0),
        max: DAMAGED_MAX,
    }
}

fn listed(streams: &[(StreamId, &[u64])]) -> Reply {
    Reply::Damaged {
        streams: streams
            .iter()
            .map(|(stream, positions)| (*stream, positions.iter().copied().map(Lsn).collect()))
            .collect(),
    }
}

fn exposition(test: &Harness) -> String {
    test.engine.metrics.render(Some(&test.engine.gauges()))
}

/// The pack and offset that hold the record at `at`, or `None` while it is pending.
fn location(test: &Harness, stream: StreamId, at: u64) -> Option<(u64, u64)> {
    match &*test.engine.streams[&stream].record(Lsn(at)).unwrap().payload.read() {
        Payload::Extent { extent, offset, .. } => Some((extent.sequence, *offset)),
        Payload::Pending(_) => None,
    }
}

/// Three committed records of A, packed, with the second damaged on disk and
/// marked by a scrub pass.
fn damaged_second_record() -> Harness {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"first", b"second", b"third"], 3),
        append(*B, 1, 1, &[b"bystander"], 1),
    ]);
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    assert!(test.engine.ledger.written(*A).is_some_and(|written| written >= 3));
    assert_eq!(test.send(damaged()), listed(&[]));
    flip(&pack_files(test.dir.path()).pop().unwrap(), b"second");
    assert_eq!(scrub_pass(&mut test).findings, 1);
    assert_eq!(test.send(damaged()), listed(&[(*A, &[2])]));
    assert_eq!(sample(&exposition(&test), "logkeeper_damaged_records"), 1);
    test
}

#[test]
fn a_damaged_record_restored_from_a_good_copy_reads_back_and_survives_restart() {
    let mut test = damaged_second_record();
    let damaged_at = location(&test, *A, 2);

    assert_eq!(test.send(restore(*A, 2, b"second")), Reply::Restored);
    let restored_at = location(&test, *A, 2);
    assert!(restored_at.is_some(), "the checkpoint packed the restored copy");
    assert_ne!(restored_at, damaged_at);
    assert_eq!(test.send(damaged()), listed(&[]));
    let text = exposition(&test);
    assert_eq!(sample(&text, "logkeeper_repaired_records_total"), 1);
    assert_eq!(sample(&text, "logkeeper_damaged_records"), 0);
    let all = page(1, 3, &[(1, b"first"), (2, b"second"), (3, b"third")]);
    assert_eq!(test.send(read(*A, 1)), all);
    assert_eq!(scrub_pass(&mut test).findings, 0);

    let Harness { engine, dir } = test;
    drop(engine);
    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert_eq!(test.send(read(*A, 1)), all);
    assert_eq!(test.send(read(*B, 1)), page(1, 1, &[(1, b"bystander")]));
    assert_eq!(scrub_pass(&mut test).findings, 0);
    assert_eq!(test.send(damaged()), listed(&[]));
}

#[test]
fn restore_with_bytes_whose_leaf_differs_is_refused_and_changes_nothing() {
    let mut test = damaged_second_record();
    let damaged_at = location(&test, *A, 2);
    for wrong in [&b"secone"[..], b"third", b"second!", b""] {
        let request = Request::Restore {
            stream: *A,
            at: Lsn(2),
            record: Bytes::from_static(wrong),
        };
        assert_eq!(
            test.send(request),
            Reply::Refused(Refusal::Conflict { head: Lsn(3) }),
            "{wrong:?}"
        );
    }
    assert!(!test.engine.wal.rotating());
    assert!(test.engine.wal.dirty.is_empty());
    assert_eq!(location(&test, *A, 2), damaged_at);
    assert_eq!(test.send(damaged()), listed(&[(*A, &[2])]));
    assert_eq!(sample(&exposition(&test), "logkeeper_repaired_records_total"), 0);
    assert_eq!(scrub_pass(&mut test).findings, 1);
}

#[test]
fn restore_of_an_uncommitted_absent_or_trimmed_position_is_refused() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"one", b"two", b"three"], 2));
    test.engine.wal.rotate(&test.engine.streams).unwrap();

    let above = Reply::Refused(Refusal::AboveHead { head: Lsn(2) });
    assert_eq!(test.send(restore(*A, 3, b"three")), above);
    assert_eq!(test.send(restore(*A, 4, b"three")), above);
    assert_eq!(test.send(restore(*A, 0, b"")), above);
    assert_eq!(
        test.send(restore(*B, 1, b"one")),
        Reply::Refused(Refusal::NotFound)
    );
    assert_eq!(
        test.send(trim(*A, 1, 1)),
        Reply::Trimmed {
            floor: Lsn(2),
            bookmark: None
        }
    );
    assert_eq!(
        test.send(restore(*A, 1, b"one")),
        Reply::Refused(Refusal::BelowFloor { floor: Lsn(2) })
    );

    // An intact packed record needs no checkpoint.
    let packed = location(&test, *A, 2);
    assert!(packed.is_some());
    assert_eq!(test.send(restore(*A, 2, b"two")), Reply::Restored);
    assert!(!test.engine.wal.rotating());
    assert_eq!(location(&test, *A, 2), packed);
    assert_eq!(sample(&exposition(&test), "logkeeper_repaired_records_total"), 0);
}

/// A crash after the restored copy is packed and before the index names it
/// leaves the damaged copy authoritative, and the next scrub marks it again.
#[test]
fn a_crash_before_the_restoring_checkpoint_publishes_keeps_the_damaged_copy() {
    let mut test = damaged_second_record();
    let packs = pack_files(test.dir.path()).len();
    let (gate, wait) = std::sync::mpsc::channel();
    test.engine.wal.rotation_gate = Some(wait);
    let (restoring, mut result) = work(&CLIENT, restore(*A, 2, b"second"));
    test.engine.process(VecDeque::from([restoring])).unwrap();
    assert!(test.engine.wal.rotating());
    assert!(result.try_recv().is_err(), "the reply waits for the checkpoint");
    // The manifest cannot be replaced: the checkpoint fails after writing
    // the pack and the row log.
    let manifest = test.dir.path().join("INDEX.tmp");
    fs::create_dir_all(manifest.join("held")).unwrap();
    drop(gate);
    assert!(test.engine.drain_checkpoints().is_err());
    assert_eq!(pack_files(test.dir.path()).len(), packs + 1, "the copy was packed");
    let Harness { engine, dir } = test;
    drop(engine);
    assert!(result.try_recv().is_err(), "no reply for an undurable restore");

    fs::remove_dir_all(&manifest).unwrap();
    let engine = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow)).unwrap();
    let mut test = Harness { engine, dir };
    assert_eq!(test.send(damaged()), listed(&[]));
    assert_eq!(scrub_pass(&mut test).findings, 1);
    assert_eq!(test.send(damaged()), listed(&[(*A, &[2])]));

    assert_eq!(test.send(restore(*A, 2, b"second")), Reply::Restored);
    assert_eq!(
        test.send(read(*A, 1)),
        page(1, 3, &[(1, b"first"), (2, b"second"), (3, b"third")])
    );
}

#[test]
fn a_quarantined_stream_is_neither_listed_nor_restored() {
    let mut test = damaged_second_record();
    test.batch([append(*B, 1, 2, &[b"bystander-in-the-wal"], 2)]);
    let segment = test.segment();
    flip(&segment, b"bystander-in-the-wal");
    let mut test = reopen(test).expect("a damaged frame body quarantines its stream");
    assert_eq!(test.engine.wal.quarantined, HashSet::from([*B]));
    scrub_pass(&mut test);
    assert_eq!(test.send(damaged()), listed(&[(*A, &[2])]));
    let after_quarantined = Request::Damaged {
        cursor: *B,
        max: DAMAGED_MAX,
    };
    let rest = if *A > *B { listed(&[(*A, &[2])]) } else { listed(&[]) };
    assert_eq!(test.send(after_quarantined), rest, "a cursor naming a quarantined stream still pages");
    assert_eq!(test.send(restore(*B, 1, b"bystander")), Reply::Refused(Refusal::NotFound));
}
