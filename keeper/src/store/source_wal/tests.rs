use logkeeper_contract::{CellId, KeeperId, PoolId, Scope};

use super::*;

#[test]
fn committed_head_limits_replay_across_source_pages() {
    let dir = tempfile::tempdir().unwrap();
    let stream = AdvanceStream {
        scope: Scope { cell: CellId::new("c1").unwrap(), pool: PoolId::new("p1").unwrap() },
        range: Default::default(),
    };
    let mut failed = false;
    let mut wal = StreamWal {
        dir: dir.path(),
        digest: stream_digest(&stream),
        origin: OutboxPosition { source: KeeperId(9), incarnation: 42, stream, offset: 0 },
        failed: &mut failed,
        read_outbox: &|_, _| unreachable!("this test writes the source WAL directly"),
    };
    let offsets: Vec<_> = (1..PAGE).map(|seq| seq * 2).collect();
    wal.write_offsets(0, 0, &offsets).unwrap();
    let mut head = Head { high: PAGE - 1, offset: (PAGE - 1) * 2, ..Head::default() };
    wal.save_head(&head).unwrap();

    // Both pages survive a crash before the new head rename.
    wal.write_offsets(head.high, 0, &[PAGE * 2, PAGE * 2 + 1]).unwrap();
    let reopened = wal.head().unwrap();
    assert_eq!(reopened.high, PAGE - 1);
    assert_eq!(wal.offset(reopened.high).unwrap(), (PAGE - 1) * 2);

    wal.write_offsets(reopened.high, 0, &[PAGE * 2, PAGE * 2 + 1]).unwrap();
    head.high = PAGE + 1;
    head.offset = PAGE * 2 + 1;
    wal.save_head(&head).unwrap();
    assert_eq!(wal.offsets(PAGE - 1, head.high).unwrap(), [(PAGE - 1) * 2, PAGE * 2, PAGE * 2 + 1]);

    wal.origin.offset = PAGE * 2;
    wal.advance_floor(&mut head).unwrap();
    wal.reclaim(&mut head).unwrap();
    assert_eq!(wal.head().unwrap().floor, PAGE);
    assert!(!dir.path().join(wal.page_name(0)).exists());
    assert_eq!(wal.offset(PAGE + 1).unwrap(), PAGE * 2 + 1);

    std::fs::write(dir.path().join(wal.head_name()), b"LKSRC000").unwrap();
    let error = wal.head().err().expect("old source WAL format must be refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("unsupported source WAL format"));
}
