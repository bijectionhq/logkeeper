use std::{fs, path::Path};

use super::*;
use crate::stream::keeper::{
    scrub::{self, Pacer},
    state::Payload,
};

pub(super) fn scrub_pass(test: &mut Harness) -> scrub::Pass {
    let metrics = Arc::clone(&test.engine.metrics);
    scrub::pass(&mut test.engine, test.dir.path(), &metrics, &mut Pacer::unpaced())
}

pub(super) fn exposition(test: &Harness) -> String {
    test.engine.metrics.render(None)
}

pub(super) fn sample(text: &str, series: &str) -> u64 {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("no sample {series} in\n{text}"))
        .parse()
        .unwrap()
}

/// Flip one bit of the first occurrence of `needle` in the file at `path`.
pub(super) fn flip(path: &Path, needle: &[u8]) -> Vec<u8> {
    let mut bytes = fs::read(path).unwrap();
    let at = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap_or_else(|| panic!("{} holds no {needle:?}", path.display()));
    bytes[at] ^= 1;
    fs::write(path, &bytes).unwrap();
    bytes[at..at + needle.len()].to_vec()
}

#[test]
fn scrub_of_a_clean_keeper_finds_nothing_and_reports_progress() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"first", b"second"], 2),
        append(*B, 1, 1, &[b"other"], 1),
    ]);
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    test.send(append(*A, 1, 3, &[b"pending"], 3));
    test.engine.wal.roll_segment().unwrap();
    assert!(test.engine.ledger.written(*A).is_some_and(|written| written >= 2));

    let pass = scrub_pass(&mut test);
    assert!(pass.complete);
    assert_eq!(pass.findings, 0);
    assert!(pass.bytes >= b"firstsecondother".len() as u64, "{pass:?}");
    let text = exposition(&test);
    assert_eq!(sample(&text, "logkeeper_corrupt_total"), 0);
    for kind in ["pack", "leaf", "ledger", "wal"] {
        assert_eq!(
            sample(&text, &format!("logkeeper_scrub_findings_total{{kind=\"{kind}\"}}")),
            0
        );
    }
    assert_eq!(sample(&text, "logkeeper_scrub_bytes_total"), pass.bytes);
    assert_eq!(sample(&text, "logkeeper_scrub_passes_total"), 1);
    assert!(sample(&text, "logkeeper_scrub_last_pass_timestamp_seconds") > 0);

    let again = scrub_pass(&mut test);
    assert_eq!(again.bytes, pass.bytes);
    assert_eq!(sample(&exposition(&test), "logkeeper_scrub_bytes_total"), 2 * pass.bytes);
    assert_eq!(sample(&exposition(&test), "logkeeper_scrub_passes_total"), 2);
}

#[test]
fn scrub_reports_a_damaged_packed_record_and_the_keeper_serves_the_rest() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    test.batch([
        append(*A, 1, 1, &[b"first", b"second", b"third"], 3),
        append(*B, 1, 1, &[b"bystander"], 1),
    ]);
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    flip(&pack_files(test.dir.path()).pop().unwrap(), b"second");

    let pass = scrub_pass(&mut test);
    assert!(pass.complete);
    assert_eq!(pass.findings, 1);
    let text = exposition(&test);
    assert_eq!(sample(&text, "logkeeper_scrub_findings_total{kind=\"pack\"}"), 1);
    assert_eq!(sample(&text, "logkeeper_scrub_findings_total{kind=\"leaf\"}"), 0);
    assert_eq!(sample(&text, "logkeeper_corrupt_total"), 1);
    assert_eq!(sample(&text, "logkeeper_scrub_passes_total"), 1);

    assert_eq!(test.send(read(*A, 3)), page(1, 3, &[(3, b"third")]));
    assert_eq!(test.send(read(*B, 1)), page(1, 1, &[(1, b"bystander")]));
}

/// A closed segment holding one record of A, followed by a newer segment.
fn closed_segment_of_a() -> (Harness, std::path::PathBuf) {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"in-the-wal"], 1));
    let closed = test.segment();
    test.engine.wal.roll_segment().unwrap();
    test.send(append(*A, 1, 2, &[b"in-the-next"], 2));
    (test, closed)
}

fn one_wal_finding(test: &mut Harness) {
    let pass = scrub_pass(test);
    assert!(pass.complete);
    assert_eq!(pass.findings, 1);
    let text = exposition(test);
    assert_eq!(sample(&text, "logkeeper_scrub_findings_total{kind=\"wal\"}"), 1);
    assert_eq!(sample(&text, "logkeeper_corrupt_total"), 1);
}

#[test]
fn scrub_reports_a_damaged_frame_body_in_a_closed_wal_segment() {
    let (mut test, closed) = closed_segment_of_a();
    flip(&closed, b"in-the-wal");

    one_wal_finding(&mut test);

    let mut test = reopen(test).expect("a damaged frame body quarantines its stream");
    assert_eq!(test.engine.wal.quarantined, HashSet::from([*A]));
    assert_eq!(test.send(read(*A, 1)), Reply::Refused(Refusal::NotFound));
}

#[test]
fn scrub_reports_a_damaged_frame_header_in_a_closed_wal_segment() {
    let (mut test, closed) = closed_segment_of_a();
    let mut bytes = fs::read(&closed).unwrap();
    bytes[wal_bytes::FRAME_HEADER_BYTES] ^= 1;
    fs::write(&closed, &bytes).unwrap();

    one_wal_finding(&mut test);

    let error = reopen(test).err().expect("the frame with a damaged header was replayed");
    assert_eq!(error.to_string(), "damaged frame in durable keeper WAL");
}

#[test]
fn scrub_reports_a_closed_wal_segment_that_disagrees_with_its_durable_end() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"in-the-wal"], 1));
    let closed = test.segment();
    test.engine.wal.roll_segment().unwrap();
    test.send(append(*A, 1, 2, &[b"in-the-next"], 2));
    let length = std::fs::metadata(&closed).unwrap().len();
    std::fs::OpenOptions::new().write(true).open(&closed).unwrap().set_len(length - 1).unwrap();

    let pass = scrub_pass(&mut test);
    assert!(pass.complete);
    assert_eq!(pass.findings, 1);
    assert_eq!(sample(&exposition(&test), "logkeeper_scrub_findings_total{kind=\"wal\"}"), 1);

    let Harness { engine, dir } = test;
    drop(engine);
    let error = Engine::open_test(dir.path(), MEMBERS[0], Limits::default(), Arc::new(Allow))
        .err()
        .expect("the shortened segment was replayed");
    assert_eq!(error.to_string(), "keeper WAL segment length differs from its durable end");
}

/// Damage that keeps the record's checksum consistent, as if bytes and
/// checksum rotted together, shows only against the ledger leaf.
#[test]
fn scrub_reports_a_packed_record_that_matches_its_checksum_but_not_its_leaf() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"alpha", b"omega"], 2));
    test.engine.wal.rotate(&test.engine.streams).unwrap();
    assert!(test.engine.ledger.written(*A).is_some_and(|written| written >= 2));
    let damaged = flip(&pack_files(test.dir.path()).pop().unwrap(), b"omega");
    let record = test.engine.streams[&*A].record(Lsn(2)).unwrap().clone();
    match &mut *record.payload.write() {
        Payload::Extent { crc, .. } => *crc = crc32fast::hash(&damaged),
        Payload::Pending(_) => panic!("the checkpoint packed the record"),
    }

    let pass = scrub_pass(&mut test);
    assert!(pass.complete);
    assert_eq!(pass.findings, 1);
    let text = exposition(&test);
    assert_eq!(sample(&text, "logkeeper_scrub_findings_total{kind=\"leaf\"}"), 1);
    assert_eq!(sample(&text, "logkeeper_scrub_findings_total{kind=\"pack\"}"), 0);
    assert_eq!(sample(&text, "logkeeper_corrupt_total"), 1);
}

#[cfg(feature = "stream")]
#[test]
fn scrub_config_is_on_by_default_and_can_be_disabled() {
    let default: Scrub = serde_json::from_str("{}").unwrap();
    assert_eq!(default, Scrub::default());
    assert!(default.enabled);
    assert_eq!(default.bytes_per_second, 32 * 1024 * 1024);
    assert_eq!(default.interval_secs, 24 * 60 * 60);
    let off: Scrub = serde_json::from_str(r#"{"enabled": false}"#).unwrap();
    assert!(!off.enabled);
    assert!(serde_json::from_str::<Scrub>(r#"{"rate": 1}"#).is_err());
}

#[test]
fn scrub_refuses_a_zero_byte_rate() {
    let dir = tempdir().unwrap();
    let keeper = Keeper::open(dir.path(), MEMBERS[0], Limits::default(), test_history(MEMBERS[0])).unwrap();
    let zero = Scrub {
        bytes_per_second: 0,
        ..Scrub::default()
    };
    let error = keeper.start_scrub(zero).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    keeper
        .start_scrub(Scrub {
            enabled: false,
            ..zero
        })
        .unwrap();
}
