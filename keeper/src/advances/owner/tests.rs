use std::sync::Arc;

use logkeeper_contract::{
    CellId, DbId, DbRef, FeedKey, LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor, Scope,
    SealAdvance, SegmentGenesis, Zone, chain_base,
};

use super::*;
use crate::core::TestWriter;

const A: KeeperId = KeeperId(1);
const B: KeeperId = KeeperId(2);
const X: SourceIncarnation = SourceIncarnation { keeper: A, incarnation: 51 };
const Y: SourceIncarnation = SourceIncarnation { keeper: B, incarnation: 52 };

fn stream() -> AdvanceStream {
    AdvanceStream {
        scope: Scope { cell: CellId::new("c").unwrap(), pool: PoolId::new("p").unwrap() },
        birth: 1, range: FeedKeyRange::default(),
    }
}

fn observation(source: SourceIncarnation, src_seq: u64) -> SourceAdvance {
    observation_at(source, src_seq, b"key", src_seq as i64)
}

fn observation_at(source: SourceIncarnation, src_seq: u64, key: &[u8], at: i64) -> SourceAdvance {
    let stream = stream();
    let genesis = Arc::new(SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: FeedKey::new(key.to_vec()).unwrap(),
        db: DbRef { cell: stream.scope.cell, pool: stream.scope.pool, db: DbId(1) },
        writer: [1; 32],
        writer_node: NodeId(1),
        segment_key: TestWriter::key(2),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: ["a", "b", "c"].into_iter().zip(1..=3).map(|(zone, keeper)| Member {
            keeper: KeeperId(keeper), zone: Zone::new(zone).unwrap(),
        }).collect(),
        masking_base: Lsn(0),
        nonce: 1,
    });
    let segment = genesis.id();
    let end = Lsn(src_seq);
    let seal = TestWriter::new(2, &genesis).seal(Lsn(0), chain_base(segment), end, [3; 32], end);
    SourceAdvance {
        source, src_seq, accepted_at_us: at,
        evidence: SealAdvance {
            sequence: 10 * src_seq,
            segment, db: genesis.db.clone(), feed_key: genesis.feed_key.clone(), seal, genesis,
        },
    }
}

fn owner(id: KeeperId, generation: u128) -> OwnerStream {
    let mut owner = OwnerStream::new(stream(), id, generation);
    assert!(owner.begin_backfill(X, 0, 0));
    assert!(owner.begin_backfill(Y, 0, 0));
    owner
}

fn ingest(owner: &mut OwnerStream, source: SourceIncarnation, src_seq: u64) -> u64 {
    owner.ingest(observation(source, src_seq)).unwrap()
}

fn page(owner: &OwnerStream, cursor: Option<&OwnerCursor>, limit: usize) -> OwnerPage {
    owner.page(cursor, &stream().range, limit).unwrap()
}

fn delivered(page: &OwnerPage) -> Vec<(u64, SourceIncarnation, u64)> {
    page.entries.iter().map(|entry| (entry.seq, entry.advance.source, entry.advance.src_seq)).collect()
}

#[test]
fn replayed_watermarks_are_certified_in_bounded_turns() {
    let mut owner = owner(KeeperId(1), 1);
    let members: Arc<[SourceIncarnation]> = (1..=u128::from(MAX_ADVANCES) + 1)
        .map(|id| SourceIncarnation { keeper: KeeperId(id), incarnation: id })
        .collect();
    for (time, &source) in members.iter().enumerate() {
        assert!(owner.begin_backfill(source, 0, 0));
        assert!(owner.watermark(source, 0, time as i64, 2));
    }

    assert_eq!(owner.complete_view(2, &members), Err(OwnerReadError::Busy));
    assert_eq!(owner.complete_view(2, &members), Ok(0));
    assert!(owner.begin_backfill(members[0], 1, 1));
    assert_eq!(owner.complete_view(2, &members), Err(OwnerReadError::Busy));
    assert!(owner.watermark(members[0], 1, 200, 2));
    assert_eq!(owner.complete_view(2, &members), Ok(1));
}

#[test]
fn handoff_uses_greatest_checkpoint_and_minimum_position_in_receiving_order() {
    let mut a = owner(A, 7);
    let mut b = owner(B, 8);
    assert!(b.replicate_checkpoint(a.checkpoint(0), 0));
    ingest(&mut a, X, 1);
    ingest(&mut a, X, 2);
    let checkpoint = a.checkpoint(1);
    assert_eq!(checkpoint.changes, BTreeMap::from([(X, 2)]));
    assert!(b.replicate_checkpoint(checkpoint, 0));
    ingest(&mut a, Y, 1);
    let saved = page(&a, None, 3).next;
    ingest(&mut a, Y, 2);
    assert!(b.replicate_checkpoint(a.checkpoint(2), 0));

    ingest(&mut b, Y, 1);
    ingest(&mut b, X, 1);
    ingest(&mut b, X, 2);
    ingest(&mut b, X, 3);
    ingest(&mut b, Y, 2);
    let switched = page(&b, Some(&saved), 2);
    // Y1 is from A's incomplete checkpoint interval and may be repeated.
    // X1 and X2 must be filtered while filling the translated page.
    assert_eq!(delivered(&switched), [(1, Y, 1), (4, X, 3)]);
    assert_eq!(switched.next, OwnerCursor { seq: 4, generation: 8, owner: B, stream: stream() });
    assert_eq!(delivered(&page(&b, Some(&switched.next), 2)), [(5, Y, 2)]);
}

#[test]
fn handoff_returns_a_plain_cursor_even_when_a_delivered_entry_is_later_in_b() {
    let mut a = owner(A, 7);
    let mut b = owner(B, 8);
    assert!(b.replicate_checkpoint(a.checkpoint(0), 0));
    ingest(&mut a, X, 1);
    ingest(&mut a, Y, 1);
    let checkpoint = a.checkpoint(1);
    let saved = checkpoint.position.clone();
    assert!(b.replicate_checkpoint(checkpoint, 0));
    ingest(&mut b, X, 1);
    ingest(&mut b, X, 2);
    ingest(&mut b, Y, 1);
    let switched = page(&b, Some(&saved), 1);
    assert_eq!(delivered(&switched), [(2, X, 2)]);
    assert_eq!(delivered(&page(&b, Some(&switched.next), 1)), [(3, Y, 1)]);
}

#[test]
fn translate_vector_with_limit_zero_is_empty() {
    let mut b = owner(B, 8);
    ingest(&mut b, X, 1);
    ingest(&mut b, Y, 1);
    let (entries, pos) = b.translate_vector(&AdvanceVector::new(), &stream().range, 0).unwrap();
    assert!(entries.is_empty());
    assert_eq!(pos, 0);
}

#[test]
fn translate_vector_keeps_limit_distinct_entries_when_a_position_is_in_two_sources() {
    let mut b = owner(B, 8);
    assert_eq!(ingest(&mut b, Y, 1), 1);
    assert_eq!(ingest(&mut b, X, 1), 2);
    assert_eq!(ingest(&mut b, X, 2), 3);
    assert_eq!(ingest(&mut b, X, 3), 4);
    // Each source's index holds disjoint positions, so duplicate X's position 2 under Y directly.
    let key = FeedKey::new(b"key".to_vec()).unwrap();
    assert!(b.sources.get_mut(&Y).expect("registered source").index.insert(&key, 2));
    // X (keeper A) is merged before Y. X yields {2, 3, 4}; Y then yields 1 (evicting 4) and 2, a no-op insert that must not evict 3.
    let (entries, pos) = b.translate_vector(&AdvanceVector::new(), &stream().range, 3).unwrap();
    assert_eq!(entries.iter().map(|entry| entry.seq).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(pos, 0);
}

#[test]
fn gaps_hold_back_backfill_and_watermarks_and_retries_keep_the_owner_position() {
    let mut b = owner(B, 8);
    let new_x = SourceIncarnation { incarnation: 99, ..X };
    assert!(b.begin_backfill(new_x, 1, 3));
    assert_eq!(b.page(None, &stream().range, 1), Err(OwnerReadError::Busy));
    assert_eq!(b.ingest(observation(new_x, 3)), Err(OwnerReadError::Busy));
    assert!(!b.watermark(new_x, 3, 10, 1));
    assert_eq!(ingest(&mut b, new_x, 2), 2);
    assert_eq!(ingest(&mut b, new_x, 2), 2);
    assert_eq!(ingest(&mut b, new_x, 3), 3);
    assert_eq!(b.ingest(observation(X, 3)), Err(OwnerReadError::Busy));
    assert!(b.watermark(new_x, 3, 10, 1));
    assert!(b.watermark(X, 0, 5, 1));
    let Err(OwnerReadError::CursorExpired { floor }) = b.page(None, &stream().range, 2) else {
        panic!("initial backfill gap must name an owner floor");
    };
    assert_eq!(page(&b, Some(&floor), 2).complete_through, None);
    assert!(b.watermark(Y, 0, 8, 1));
    assert_eq!(page(&b, Some(&floor), 2).complete_through, Some(5));
    assert_eq!(b.ingest(observation(X, 1)), Err(OwnerReadError::Invalid));

    let mut a = owner(A, 7);
    let origin = a.checkpoint(0);
    let cursor = origin.position.clone();
    assert!(b.replicate_checkpoint(origin, 0));
    assert!(matches!(b.page(Some(&cursor), &stream().range, 2), Err(OwnerReadError::CursorExpired { .. })));
}

#[test]
fn unchanged_sources_are_omitted_from_deltas_and_full_vectors_restart_the_chain() {
    let mut a = owner(A, 7);
    let mut b = owner(B, 8);
    let origin = a.checkpoint(0);
    assert!(b.replicate_checkpoint(origin, 0));
    ingest(&mut a, Y, 1);
    for seq in 1..=65 {
        ingest(&mut a, X, seq);
        let at = seq as i64 * 1_000_000;
        assert!(a.checkpoint_due(at));
        let checkpoint = a.checkpoint(at);
        let want = BTreeMap::from([(X, seq), (Y, 1)]);
        assert_eq!(checkpoint.changes, if seq == 1 || seq == 65 { want.clone() } else {
            BTreeMap::from([(X, seq)])
        });
        assert_eq!(checkpoint.previous.is_none(), seq == 65);
        assert!(b.replicate_checkpoint(checkpoint.clone(), 0));
        assert!(b.replicate_checkpoint(checkpoint.clone(), 0));
        assert_eq!(b.checkpoints.at(&checkpoint.position), Ok(Some(want)));
        assert!(!a.checkpoint_due(at));
    }
}

#[test]
fn missing_history_is_busy_and_another_owner_can_translate() {
    let mut a = owner(A, 7);
    let mut b = owner(B, 8);
    let c = owner(KeeperId(3), 9);
    let origin = a.checkpoint(0);
    assert_eq!(page(&c, Some(&origin.position), 1).next.owner, KeeperId(3));
    assert!(b.replicate_checkpoint(origin, 0));
    ingest(&mut a, X, 1);
    let checkpoint = a.checkpoint(1);
    let cursor = checkpoint.position.clone();
    assert!(b.replicate_checkpoint(checkpoint, 1));
    assert_eq!(c.page(Some(&cursor), &stream().range, 1), Err(OwnerReadError::Busy));
    assert_eq!(page(&b, Some(&cursor), 1).next.owner, B);
}

#[test]
fn owner_floors_are_exact_for_live_keys_and_survive_reclamation() {
    let mut b = owner(B, 8);
    let key = |k: &[u8]| FeedKey::new(k.to_vec()).unwrap();
    let left = FeedKeyRange { start: key(b"a"), end: Some(key(b"b")) };
    let right = FeedKeyRange { start: key(b"b"), end: Some(key(b"c")) };
    let empty = FeedKeyRange { start: key(b"c"), end: None };
    let origin = b.page(None, &empty, 0).unwrap().next;
    assert_eq!(b.ingest(observation_at(X, 1, b"a", 1)), Ok(1));
    assert_eq!(b.ingest(observation_at(Y, 1, b"b", 2)), Ok(2));
    assert_eq!(b.ingest(observation_at(X, 2, b"a", 200)), Ok(3));
    assert!(b.prune(60_000_001, 128));
    let Err(OwnerReadError::CursorExpired { floor }) = b.page(Some(&origin), &left, 1) else {
        panic!("discarded entry in the left interval");
    };
    assert_eq!(floor.seq, 1);
    assert_eq!(delivered(&b.page(Some(&floor), &left, 1).unwrap()), [(3, X, 2)]);
    assert_eq!(delivered(&b.page(Some(&origin), &right, 1).unwrap()), [(2, Y, 1)]);
    let caught_up = b.page(Some(&origin), &empty, 1).unwrap().next;
    assert_eq!(caught_up.seq, 3);

    assert!(b.prune(60_000_002, 128));
    let Err(OwnerReadError::CursorExpired { floor }) = b.page(Some(&origin), &empty, 1) else {
        panic!("a reclaimed key advances the stream retirement floor");
    };
    assert_eq!(floor.seq, 2);
    assert_eq!(b.page(Some(&caught_up), &empty, 1).unwrap().next, caught_up);
    assert_eq!(b.ingest(observation_at(Y, 2, b"b", 60_000_003)), Ok(4));
    assert_eq!(delivered(&b.page(Some(&floor), &right, 1).unwrap()), [(4, Y, 2)]);
}

#[test]
fn translated_floor_checks_the_affected_interval_and_each_source() {
    let mut a = owner(A, 7);
    let mut b = owner(B, 8);
    let checkpoint = a.checkpoint(0);
    let origin = checkpoint.position.clone();
    assert!(b.replicate_checkpoint(checkpoint, 0));
    assert_eq!(b.ingest(observation_at(X, 1, b"a", 1)), Ok(1));
    assert_eq!(b.ingest(observation_at(X, 2, b"a", 200)), Ok(2));
    assert_eq!(b.ingest(observation_at(Y, 1, b"b", 200)), Ok(3));
    assert!(b.prune(60_000_001, 128));
    let right = FeedKeyRange { start: FeedKey::new(b"b".to_vec()).unwrap(), end: None };
    assert!(matches!(b.page(Some(&origin), &stream().range, 1), Err(OwnerReadError::CursorExpired { .. })));
    assert_eq!(delivered(&b.page(Some(&origin), &right, 1).unwrap()), [(3, Y, 1)]);
}

#[test]
fn a_later_full_checkpoint_does_not_expire_an_older_cursor_during_handoff() {
    let mut b = owner(B, 8);
    let old = OwnerCursor { stream: stream(), owner: A, generation: 7, seq: 1 };
    let later = OwnerCursor { seq: 5, ..old.clone() };
    assert!(b.replicate_checkpoint(OwnerCheckpoint { position: later, previous: None, changes: Default::default() }, 1));
    assert_eq!(b.page(Some(&old), &stream().range, 1), Err(OwnerReadError::Busy));
    assert!(b.replicate_checkpoint(OwnerCheckpoint { position: old.clone(), previous: None, changes: Default::default() }, 2));
    assert!(b.page(Some(&old), &stream().range, 1).is_ok());
}

#[test]
fn a_lost_source_prefix_leaves_an_explicit_owner_floor_after_backfill() {
    let mut b = owner(B, 8);
    ingest(&mut b, X, 1);
    let old = page(&b, None, 1).next;
    assert!(b.begin_backfill(X, 4, 5));
    assert_eq!(b.page(Some(&old), &stream().range, 1), Err(OwnerReadError::Busy));
    ingest(&mut b, X, 5);
    assert!(b.watermark(X, 5, 10, 2));
    let Err(OwnerReadError::CursorExpired { floor }) = b.page(Some(&old), &stream().range, 1) else {
        panic!("a lost source prefix must name an owner floor");
    };
    assert_eq!(floor.seq, old.seq + 1);
    assert_eq!(page(&b, Some(&floor), 1).entries[0].advance.src_seq, 5);
}

#[test]
fn replay_uses_source_offsets_across_owner_order_and_membership() {
    let mut a = owner(A, 7);
    ingest(&mut a, X, 1);
    let held = a.replay_vector(&a.tail()).unwrap();
    ingest(&mut a, Y, 1);
    ingest(&mut a, X, 2);
    let floor = a.replay_vector(&a.tail()).unwrap();

    let mut b = owner(B, 8);
    let replacement = SourceIncarnation { incarnation: 99, ..X };
    assert!(b.begin_backfill(replacement, 0, 0));
    ingest(&mut b, replacement, 1);
    ingest(&mut b, Y, 1);
    ingest(&mut b, X, 1);
    ingest(&mut b, X, 2);
    ingest(&mut b, X, 3);
    b.prune(100_000_000, 32);

    assert!(matches!(b.page(None, &stream().range, 1), Err(OwnerReadError::CursorExpired { .. })));
    let first = b.replay_page(&stream().range, &held, &floor, None, 1).unwrap();
    assert!(first.more);
    assert_eq!(first.changes[0].point, AdvanceReplayPoint { source: X, sequence: 2 });
    let second = b.replay_page(&stream().range, &held, &floor, Some(first.changes[0].point), 1).unwrap();
    assert!(!second.more);
    assert_eq!(second.changes[0].point, AdvanceReplayPoint { source: Y, sequence: 1 });
}

#[test]
fn a_source_backfill_gap_cannot_prove_an_empty_replay() {
    let mut b = owner(B, 8);
    ingest(&mut b, X, 1);
    let held = b.replay_vector(&b.tail()).unwrap();
    assert!(b.begin_backfill(X, 4, 4));
    let floor = b.replay_vector(&b.tail()).unwrap();
    assert!(matches!(b.replay_page(&stream().range, &held, &floor, None, 1), Err(OwnerReadError::CursorExpired { .. })));
    assert!(b.replay_page(&stream().range, &floor, &floor, None, 1).unwrap().changes.is_empty());
}


#[test]
fn replay_resume_skips_the_repaired_floor_across_owner_reordering() {
    let mut a = owner(A, 7);
    ingest(&mut a, X, 1);
    ingest(&mut a, X, 2);
    ingest(&mut a, Y, 1);
    let expired = a.tail();
    let repaired = a.replay_vector(&expired).unwrap();

    let mut b = owner(B, 8);
    ingest(&mut b, Y, 1);
    ingest(&mut b, Y, 2);
    ingest(&mut b, X, 1);
    ingest(&mut b, X, 2);
    ingest(&mut b, X, 3);

    let one = b.read_page(Some(&expired), Some(&repaired), &stream().range, 1, None).unwrap();
    assert_eq!(delivered(&one), [(2, Y, 2)]);
    let mut held = repaired;
    for (source, sequence) in b.replay_vector(&one.next).unwrap() {
        held.entry(source).and_modify(|before| *before = (*before).max(sequence)).or_insert(sequence);
    }
    let two = b.read_page(Some(&one.next), Some(&held), &stream().range, 1, None).unwrap();
    assert_eq!(delivered(&two), [(5, X, 3)]);
}


#[test]
fn replay_pages_each_writer_once_per_source_through_its_latest_cut() {
    let mut a = owner(A, 7);
    ingest(&mut a, X, 1);
    let held = a.replay_vector(&a.tail()).unwrap();
    ingest(&mut a, X, 2);
    a.ingest(observation_at(X, 3, b"other", 3)).unwrap();
    ingest(&mut a, X, 4);
    let floor = a.replay_vector(&a.tail()).unwrap();
    ingest(&mut a, X, 5);

    let page = a.replay_page(&stream().range, &held, &floor, None, 1).unwrap();
    assert!(page.more);
    assert_eq!(page.changes[0].point.sequence, 2);
    assert_eq!(page.changes[0].committed, Lsn(4));
    let page = a.replay_page(&stream().range, &held, &floor, Some(page.changes[0].point), 1).unwrap();
    assert!(!page.more);
    assert_eq!(page.changes[0].point.sequence, 3);
    assert_eq!(page.changes[0].committed, Lsn(3));
}

fn gap_record(owner_seq: u64, source: SourceIncarnation, sequence: u64, gap_after: u64) -> replay::ReplayRecord {
    replay::ReplayRecord { owner_seq, point: AdvanceReplayPoint { source, sequence }, gap_after: Some(gap_after), change: None }
}

fn position_record(owner_seq: u64, source: SourceIncarnation, sequence: u64) -> replay::ReplayRecord {
    replay::ReplayRecord { owner_seq, point: AdvanceReplayPoint { source, sequence }, gap_after: None, change: None }
}

#[test]
fn a_restored_gap_behind_an_earlier_position_of_its_source_is_refused() {
    let mut index = replay::ReplayIndex::default();
    assert!(index.restore_record(position_record(1, X, 5)));
    assert!(!index.restore_record(gap_record(2, X, 9, 3)), "gap_after 3 is behind restored position 5");
}

#[test]
fn a_fresh_source_restores_its_first_gap_from_zero() {
    let mut index = replay::ReplayIndex::default();
    assert!(index.restore_record(gap_record(1, X, 4, 0)));
    assert!(index.restore_record(position_record(2, X, 5)));
}

#[test]
fn a_chained_gap_image_round_trips() {
    let mut index = replay::ReplayIndex::default();
    assert!(index.restore_record(position_record(1, X, 2)));
    assert!(index.restore_record(gap_record(2, X, 7, 2)));
    assert!(index.restore_record(position_record(3, X, 8)));
    assert!(index.restore_record(gap_record(4, X, 12, 8)));
    let restored: Vec<_> = index.records().map(|record| (record.owner_seq, record.point.sequence, record.gap_after)).collect();
    assert_eq!(restored, vec![(1, 2, None), (2, 7, Some(2)), (3, 8, None), (4, 12, Some(8))]);
}
