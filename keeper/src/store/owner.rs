mod codec;
mod domains;
mod holds;
mod incoming;
mod traffic;
mod views;

pub use holds::{AdvanceWake, MAX_HELD_ADVANCES};
pub(super) use incoming::OwnerJournals;
pub use incoming::{Held, OwnerCatchup, OwnerFeedDemand};

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use crate::OwnerStream;
use logkeeper_contract::{
    AdvanceStream, FeedKeyRange, KeeperId, OwnerCheckpoint, OwnerCursor, OwnerPage, OwnerReadError,
    SourceAdvance, SourceIncarnation, SourceMarker,
};

use super::durability;
use super::format::{
    Frame, corrupt, ensure_dir, frame, open_append, publish, read_frame, required_frame,
};
use codec::Record;

const MAGIC: &[u8; 8] = &super::format::store_magic(b"LKAOWN:");
const WAL_NAME: &str = "owner.wal";
const PRUNE_KEYS: u32 = 128;
const MIN_COMPACTION_TAIL: u64 = 1 << 20;

/// A single stream's owner WAL. Opening it does not enumerate other streams.
/// The owner's data sync is independent of the segment group's WAL.
pub struct OwnerJournal {
    state: OwnerStream,
    dir: PathBuf,
    binding: Vec<u8>,
    image_bytes: u64,
    tail_bytes: u64,
    wal: File,
    _lock: File,
    failed: bool,
}

impl OwnerJournal {
    pub fn open(dir: &Path, stream: AdvanceStream, owner: KeeperId) -> io::Result<Self> {
        Self::open_with_sync(dir, stream, owner, durability::sync_data)
    }

    fn open_with_sync(
        dir: &Path,
        stream: AdvanceStream,
        owner: KeeperId,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<Self> {
        if !stream.valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid owner advance stream",
            ));
        }
        ensure_dir(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("owner.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let path = dir.join(WAL_NAME);
        let header = codec::header(&stream, owner);
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut generation = [0; 16];
                getrandom::fill(&mut generation)
                    .map_err(|error| io::Error::other(error.to_string()))?;
                let mut binding = generation.to_vec();
                binding.extend_from_slice(&header);
                let state =
                    OwnerStream::new(stream.clone(), owner, u128::from_be_bytes(generation));
                publish(dir, WAL_NAME, |file| write_image(file, &binding, &state))?;
                OpenOptions::new().read(true).write(true).open(&path)?
            }
            Err(error) => return Err(error),
        };
        let mut input = BufReader::new(&file);
        let mut magic = [0; MAGIC.len()];
        match input.read_exact(&mut magic) {
            Ok(()) if magic == *MAGIC => {}
            Ok(()) => return Err(corrupt("unsupported owner advance WAL format")),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(corrupt("incomplete owner advance WAL header"));
            }
            Err(error) => return Err(error),
        }
        let body = required_frame(&mut input)?;
        let (generation, found) = body
            .split_at_checked(16)
            .ok_or_else(|| corrupt("missing owner generation"))?;
        if found != header.as_slice() {
            return Err(corrupt("owner WAL belongs to another stream or keeper"));
        }
        let generation =
            u128::from_be_bytes(generation.try_into().expect("fixed generation width"));
        let mut state = OwnerStream::new(stream.clone(), owner, generation);
        read_image(&mut input, &mut state, &stream)?;
        let image_bytes = input.stream_position()?;
        let mut has_tail = false;
        loop {
            let start = input.stream_position()?;
            match read_frame(&mut input)? {
                Frame::Eof => break,
                Frame::Torn => {
                    file.set_len(start)?;
                    has_tail = true;
                    break;
                }
                Frame::Complete(body) => {
                    let record = Record::decode(&body, &stream)
                        .ok_or_else(|| corrupt("invalid owner WAL record"))?;
                    if !replay(&mut state, record) {
                        return Err(corrupt("owner WAL record refused during replay"));
                    }
                    has_tail = true;
                }
            }
        }
        if has_tail {
            sync(&file)?;
        }
        let tail_bytes = file.metadata()?.len().saturating_sub(image_bytes);
        durability::sync_directory(dir)?;
        Ok(Self {
            state,
            dir: dir.to_owned(),
            binding: body,
            image_bytes,
            tail_bytes,
            wal: open_append(&path)?,
            _lock: lock,
            failed: false,
        })
    }

    pub fn begin_backfill(
        &mut self,
        source: SourceIncarnation,
        floor: u64,
        through: u64,
    ) -> io::Result<bool> {
        self.writable()?;
        let previous = self.state.source_high(source);
        let admitted = self.state.begin_backfill(source, floor, through);
        if admitted && previous.is_none_or(|high| high < floor) {
            self.persist(Record::Backfill {
                source,
                floor,
                through,
            })?;
        }
        Ok(admitted)
    }

    pub fn ingest(&mut self, advance: SourceAdvance) -> io::Result<Result<u64, OwnerReadError>> {
        self.writable()?;
        let high = self.state.high();
        let decision = self.state.ingest(advance.clone());
        if let Ok(&seq) = decision.as_ref()
            && seq > high
        {
            self.persist(Record::Accepted { seq, advance })?;
        }
        Ok(decision)
    }

    pub fn watermark(
        &mut self,
        source: SourceIncarnation,
        through: u64,
        at_us: i64,
        view: u64,
    ) -> io::Result<bool> {
        self.writable()?;
        let previous = self.state.watermark_status(source);
        let admitted = self.state.watermark(source, through, at_us, view);
        if admitted && previous.is_none_or(|before| before < (view, at_us)) {
            self.persist(Record::Watermark {
                source,
                through,
                at_us,
                view,
            })?;
        }
        Ok(admitted)
    }

    fn mark(
        &mut self,
        marker: SourceMarker,
        routed_at: u64,
    ) -> io::Result<Result<bool, OwnerReadError>> {
        self.writable()?;
        let marked = self.state.mark(marker.clone(), routed_at);
        if marked == Ok(true) {
            self.persist(Record::Marker { marker, routed_at })?;
        }
        Ok(marked)
    }

    fn close(&mut self, at_us: i64, cursors: Vec<OwnerCursor>) -> io::Result<bool> {
        self.writable()?;
        if self.state.close(at_us, cursors.clone()) {
            self.persist(Record::Closed { at_us, cursors })?;
            return Ok(true);
        }
        Ok(self.state.closed().is_some())
    }

    pub fn checkpoint_due(&self, now_us: i64) -> bool {
        !self.failed && self.state.checkpoint_due(now_us)
    }

    pub fn checkpoint(&mut self, now_us: i64) -> io::Result<OwnerCheckpoint> {
        self.writable()?;
        let before = self.state.last_checkpoint();
        let checkpoint = self.state.checkpoint(now_us);
        if checkpoint.position.seq > before {
            self.persist(Record::Checkpoint {
                at_us: now_us,
                checkpoint: checkpoint.clone(),
            })?;
        }
        Ok(checkpoint)
    }

    fn next_checkpoint(
        &mut self,
        after: Option<&OwnerCursor>,
        now_us: i64,
    ) -> io::Result<Option<OwnerCheckpoint>> {
        self.writable()?;
        if self.checkpoint_due(now_us) {
            self.checkpoint(now_us)?;
        }
        Ok(self.state.next_checkpoint(after))
    }

    pub fn replicate_checkpoint(
        &mut self,
        checkpoint: OwnerCheckpoint,
        now_us: i64,
    ) -> io::Result<bool> {
        self.writable()?;
        let known = self.state.has_checkpoint(&checkpoint.position);
        let admitted = self.state.replicate_checkpoint(checkpoint.clone(), now_us);
        if admitted && !known {
            self.persist(Record::Replica {
                at_us: now_us,
                checkpoint,
            })?;
        }
        Ok(admitted)
    }

    fn record_checkpoint_floor(&mut self, position: &OwnerCursor, floor: u64) -> io::Result<()> {
        self.writable()?;
        let owner = position.owner;
        let generation = position.generation;
        if self
            .state
            .record_checkpoint_floor((owner, generation), floor)
        {
            self.persist(Record::CheckpointFloor {
                owner,
                generation,
                floor,
            })?;
        }
        Ok(())
    }

    pub fn page(
        &self,
        cursor: Option<&OwnerCursor>,
        interval: &FeedKeyRange,
        limit: usize,
    ) -> Result<OwnerPage, OwnerReadError> {
        if self.failed {
            return Err(OwnerReadError::Busy);
        }
        self.state.page(cursor, interval, limit)
    }

    /// Expire a bounded set of due keys and commit the resulting floor changes.
    pub fn prune(&mut self, now_us: i64) -> io::Result<bool> {
        self.writable()?;
        let changed = self.state.prune(now_us, PRUNE_KEYS as usize);
        if changed {
            self.persist(Record::Prune {
                now_us,
                keys: PRUNE_KEYS,
            })?;
        }
        if self.compaction_due() {
            self.compact()?;
        }
        Ok(changed)
    }

    fn maintain(&mut self, now_us: i64, prune: bool) -> io::Result<()> {
        if self.checkpoint_due(now_us) {
            self.checkpoint(now_us)?;
        }
        if prune {
            self.prune(now_us)?;
        } else if self.compaction_due() {
            self.compact()?;
        }
        Ok(())
    }

    fn compaction_due(&self) -> bool {
        self.tail_bytes >= self.image_bytes.max(MIN_COMPACTION_TAIL)
    }

    fn maintenance_due(&self, keep_until: i64) -> Option<i64> {
        if self.failed {
            return None;
        }
        if self.compaction_due() {
            Some(i64::MIN)
        } else {
            self.state.next_maintenance(keep_until)
        }
    }

    fn compact(&mut self) -> io::Result<()> {
        self.writable()?;
        let replacement = publish(&self.dir, WAL_NAME, |file| {
            write_image(file, &self.binding, &self.state)
        })
        .and_then(|()| open_append(&self.dir.join(WAL_NAME)))
        .and_then(|file| Ok((file.metadata()?.len(), file)));
        match replacement {
            Ok((length, replacement)) => {
                self.wal = replacement;
                self.image_bytes = length;
                self.tail_bytes = 0;
                Ok(())
            }
            Err(error) => {
                // A failed directory sync can leave the replacement installed.
                // Fence off every later write through the old descriptor.
                self.failed = true;
                Err(error)
            }
        }
    }

    fn writable(&self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("owner WAL failed, reopen required"));
        }
        Ok(())
    }

    fn persist(&mut self, record: Record) -> io::Result<()> {
        self.persist_with(record, durability::sync_data)
    }

    fn persist_with(
        &mut self,
        record: Record,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<()> {
        let body = record.encode();
        let result = frame(&mut self.wal, &body).and_then(|()| sync(&self.wal));
        if result.is_err() {
            self.failed = true;
        } else {
            self.tail_bytes = self.tail_bytes.saturating_add(body.len() as u64 + 8);
        }
        result
    }
}

fn write_image(file: &mut File, binding: &[u8], state: &OwnerStream) -> io::Result<()> {
    let mut out = BufWriter::new(file);
    out.write_all(MAGIC)?;
    frame(&mut out, binding)?;
    frame(&mut out, &codec::encode_image_head(&state.image_head()))?;
    state.write_image(|record| frame(&mut out, &codec::encode_image(&record)))?;
    frame(&mut out, &[0])?;
    out.flush()
}

fn read_image(
    input: &mut impl Read,
    state: &mut OwnerStream,
    stream: &AdvanceStream,
) -> io::Result<()> {
    let head = codec::decode_image_head(&required_frame(input)?)
        .ok_or_else(|| corrupt("invalid owner snapshot head"))?;
    if !state.read_image_head(&head) {
        return Err(corrupt("invalid owner snapshot floor"));
    }
    loop {
        let body = required_frame(input)?;
        if body == [0] {
            break;
        }
        let record = codec::decode_image(&body, stream)
            .ok_or_else(|| corrupt("invalid owner snapshot record"))?;
        if !state.read_image(record) {
            return Err(corrupt("owner snapshot record refused"));
        }
    }
    if !state.finish_image(head) {
        return Err(corrupt("invalid owner snapshot checkpoint"));
    }
    Ok(())
}

fn replay(state: &mut OwnerStream, record: Record) -> bool {
    match record {
        Record::Marker { marker, routed_at } => state.mark(marker, routed_at) == Ok(true),
        Record::Closed { at_us, cursors } => state.close(at_us, cursors),
        Record::Backfill {
            source,
            floor,
            through,
        } => state.begin_backfill(source, floor, through),
        Record::Accepted { seq, advance } => {
            state.high().checked_add(1) == Some(seq) && state.ingest(advance) == Ok(seq)
        }
        Record::Watermark {
            source,
            through,
            at_us,
            view,
        } => state.watermark(source, through, at_us, view),
        Record::Checkpoint { at_us, checkpoint } => {
            checkpoint.position.seq > state.last_checkpoint()
                && state.checkpoint(at_us) == checkpoint
        }
        Record::Replica { at_us, checkpoint } => state.replicate_checkpoint(checkpoint, at_us),
        Record::CheckpointFloor {
            owner,
            generation,
            floor,
        } => state.record_checkpoint_floor((owner, generation), floor),
        Record::Prune { now_us, keys } => state.prune(now_us, keys as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use logkeeper_contract::{
        CellId, DbId, DbRef, FeedKey, LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor, Scope,
        SealAdvance, SegmentGenesis, Zone, chain_base,
    };

    use crate::core::TestWriter;

    mod domains;
    mod held;
    mod ranges;

    fn stream() -> AdvanceStream {
        AdvanceStream {
            scope: Scope {
                cell: CellId::new("c1").unwrap(),
                pool: PoolId::new("p1").unwrap(),
            },
            birth: 1,
            range: FeedKeyRange::default(),
        }
    }

    #[test]
    fn old_format_and_wrong_stream_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        for old in [
            b"LKAOWN01",
            b"LKAOWN02",
            b"LKAOWN03",
            b"LKAOWN04",
            b"LKAOWN05",
            b"LKAOWN06",
            b"LKAOWN07",
            b"LKAOWN08",
            b"LKAOWN09",
        ] {
            std::fs::write(path.join(WAL_NAME), old).unwrap();
            let error = OwnerJournal::open(path, stream(), KeeperId(1))
                .err()
                .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(
                error
                    .to_string()
                    .contains("unsupported owner advance WAL format")
            );
        }
        std::fs::remove_file(path.join(WAL_NAME)).unwrap();
        drop(OwnerJournal::open(path, stream(), KeeperId(1)).unwrap());
        assert_eq!(
            OwnerJournal::open(path, stream(), KeeperId(2))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn owner_wal_sync_failure_withholds_staged_state_until_synced_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let source = SourceIncarnation {
            keeper: KeeperId(1),
            incarnation: 47,
        };
        let mut journal = OwnerJournal::open(path, stream(), KeeperId(1)).unwrap();
        let origin = journal.page(None, &stream().range, 1).unwrap().next;
        assert!(journal.state.begin_backfill(source, 0, 0));
        assert!(
            journal
                .persist_with(
                    Record::Backfill {
                        source,
                        floor: 0,
                        through: 0
                    },
                    |_| { Err(io::Error::other("injected owner sync failure")) }
                )
                .is_err()
        );
        assert_eq!(
            journal.page(Some(&origin), &stream().range, 1),
            Err(OwnerReadError::Busy)
        );
        assert!(journal.watermark(source, 0, 1, 1).is_err());
        drop(journal);
        assert!(
            OwnerJournal::open_with_sync(path, stream(), KeeperId(1), |_| {
                Err(io::Error::other("injected recovery sync failure"))
            })
            .is_err()
        );

        let mut journal = OwnerJournal::open(path, stream(), KeeperId(1)).unwrap();
        assert!(journal.watermark(source, 0, 1, 1).unwrap());
        let page = journal.page(Some(&origin), &stream().range, 1).unwrap();
        assert_eq!(page.next, origin);
        assert_eq!(page.complete_through, Some(1));
    }

    fn observation(source: SourceIncarnation, src_seq: u64, key: &[u8], at: i64) -> SourceAdvance {
        let scope = stream().scope;
        let genesis = Arc::new(SegmentGenesis {
            domain: logkeeper_contract::DomainId::new("domain").unwrap(),
            format: LOG_FORMAT,
            feed_key: FeedKey::new(key.to_vec()).unwrap(),
            db: DbRef {
                cell: scope.cell,
                pool: scope.pool,
                db: DbId(1),
            },
            writer: [1; 32],
            writer_node: NodeId(1),
            segment_key: TestWriter::key(2),
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            masking_base: Lsn(0),
            nonce: 1,
            members: ["a", "b", "c"]
                .into_iter()
                .zip(1..=3)
                .map(|(zone, keeper)| Member {
                    keeper: KeeperId(keeper),
                    zone: Zone::new(zone).unwrap(),
                })
                .collect(),
        });
        let segment = genesis.id();
        let end = Lsn(src_seq);
        let seal =
            TestWriter::new(2, &genesis).seal(Lsn(0), chain_base(segment), end, [3; 32], end);
        SourceAdvance {
            source,
            src_seq,
            accepted_at_us: at,
            evidence: SealAdvance {
                sequence: src_seq,
                segment,
                db: genesis.db.clone(),
                feed_key: genesis.feed_key.clone(),
                seal,
                genesis,
            },
        }
    }

    #[test]
    fn replay_covers_an_expired_interval_after_compaction_and_restart() {
        let directory = tempfile::tempdir().unwrap();
        let range = stream().range;
        let source = SourceIncarnation {
            keeper: KeeperId(1),
            incarnation: 47,
        };
        let open = || OwnerJournal::open(directory.path(), stream(), KeeperId(2)).unwrap();
        let mut journal = open();
        assert!(journal.begin_backfill(source, 0, 0).unwrap());
        let origin = journal.state.tail();
        journal
            .ingest(observation(source, 1, b"a", 1))
            .unwrap()
            .unwrap();
        journal
            .ingest(observation(source, 2, b"z", 2))
            .unwrap()
            .unwrap();
        let tail = journal.state.tail();
        assert!(journal.prune(100_000_000).unwrap());
        assert!(matches!(
            journal.page(Some(&origin), &range, 1),
            Err(OwnerReadError::CursorExpired { .. })
        ));
        journal.compact().unwrap();
        drop(journal);

        let journal = open();
        let after = journal.state.replay_vector(&origin).unwrap();
        let through = journal.state.replay_vector(&tail).unwrap();
        assert_eq!(through, [(source, 2)].into());
        let interval = FeedKeyRange {
            start: range.start,
            end: FeedKey::new(b"b".to_vec()),
        };
        let page = journal
            .state
            .replay_page(&interval, &after, &through, None, 4)
            .unwrap();
        assert!(!page.more);
        assert_eq!(page.changes.len(), 1);
        assert_eq!(page.changes[0].feed_key.as_bytes(), b"a");
    }

    #[test]
    fn retained_view_watermarks_survive_newer_backfill_and_owner_compaction() {
        let directory = tempfile::tempdir().unwrap();
        let stream = stream();
        let source = SourceIncarnation {
            keeper: KeeperId(1),
            incarnation: 47,
        };
        let members = Arc::from([source]);
        let open = || OwnerJournal::open(directory.path(), stream.clone(), KeeperId(2)).unwrap();
        let mut journal = open();
        assert!(journal.begin_backfill(source, 0, 0).unwrap());
        assert!(journal.watermark(source, 0, 10, 1).unwrap());
        assert!(journal.watermark(source, 0, 19, 2).unwrap());
        assert_eq!(journal.state.complete_view(1, &members), Ok(10));
        assert_eq!(journal.state.complete_view(2, &members), Ok(19));
        journal.compact().unwrap();
        drop(journal);

        let mut journal = open();
        assert_eq!(journal.state.complete_view(1, &members), Ok(10));
        assert_eq!(journal.state.complete_view(2, &members), Ok(19));
        journal.state.release_views_before(2, 1);
        assert_eq!(
            journal.state.complete_view(1, &members),
            Err(OwnerReadError::Busy)
        );
        assert_eq!(journal.state.complete_view(2, &members), Ok(19));
        assert!(journal.begin_backfill(source, 2, 2).unwrap());
        assert_eq!(
            journal.state.complete_view(2, &members),
            Err(OwnerReadError::Busy)
        );
    }

    #[test]
    fn an_unrelated_watermark_cannot_cover_a_missing_incarnation() {
        let directory = tempfile::tempdir().unwrap();
        let live = SourceIncarnation {
            keeper: KeeperId(1),
            incarnation: 48,
        };
        let old = SourceIncarnation {
            incarnation: 47,
            ..live
        };
        let peer = SourceIncarnation {
            keeper: KeeperId(2),
            incarnation: 59,
        };
        let members = Arc::from([live, peer]);
        let mut journal = OwnerJournal::open(directory.path(), stream(), peer.keeper).unwrap();
        for (source, time) in [(old, 1), (peer, 20)] {
            assert!(journal.begin_backfill(source, 0, 0).unwrap());
            assert!(journal.watermark(source, 0, time, 2).unwrap());
        }
        assert_eq!(
            journal.state.complete_view(2, &members),
            Err(OwnerReadError::Busy)
        );

        assert!(journal.begin_backfill(live, 0, 0).unwrap());
        assert!(journal.watermark(live, 0, 30, 2).unwrap());
        assert_eq!(journal.state.complete_view(2, &members), Ok(20));
        assert!(journal.watermark(peer, 0, 35, 2).unwrap());
        assert_eq!(journal.state.complete_view(2, &members), Ok(30));
    }

    #[test]
    fn expired_checkpoint_runs_stay_retired_through_replay_and_compaction() {
        let directory = tempfile::tempdir().unwrap();
        let stream = stream();
        let owner = KeeperId(2);
        let source = SourceIncarnation {
            keeper: KeeperId(1),
            incarnation: 47,
        };
        let open = || OwnerJournal::open(directory.path(), stream.clone(), owner).unwrap();
        let mut journal = open();
        assert!(journal.begin_backfill(source, 0, 0).unwrap());
        assert_eq!(
            journal.ingest(observation(source, 1, b"a", 1)).unwrap(),
            Ok(1)
        );

        let old = OwnerCursor {
            stream: stream.clone(),
            owner: KeeperId(1),
            generation: 7,
            seq: 1,
        };
        let first = OwnerCheckpoint {
            position: old.clone(),
            previous: None,
            changes: Default::default(),
        };
        let newer = OwnerCursor {
            seq: 5,
            ..old.clone()
        };
        let full = OwnerCheckpoint {
            position: newer.clone(),
            previous: None,
            changes: [(source, 1)].into(),
        };
        assert_eq!(
            journal.page(Some(&old), &stream.range, 1),
            Err(OwnerReadError::Busy)
        );
        assert!(journal.replicate_checkpoint(first.clone(), 0).unwrap());
        assert!(journal.replicate_checkpoint(full, 20_000_000).unwrap());

        journal.maintain(10, true).unwrap();
        assert_eq!(journal.state.last_checkpoint(), 1);
        assert!(journal.page(Some(&old), &stream.range, 1).is_ok());
        journal.maintain(79_999_999, true).unwrap();
        assert!(journal.state.has_checkpoint(&old));
        journal.maintain(80_000_000, true).unwrap();
        drop(journal);

        let mut journal = open();
        assert!(matches!(
            journal.page(Some(&old), &stream.range, 1),
            Err(OwnerReadError::CursorExpired { .. })
        ));
        assert!(
            journal
                .page(Some(&newer), &stream.range, 1)
                .unwrap()
                .entries
                .is_empty()
        );
        assert!(!journal.replicate_checkpoint(first, 80_000_001).unwrap());
        journal.compact().unwrap();
        drop(journal);
        let journal = open();
        assert!(!journal.state.has_checkpoint(&old));
        assert!(journal.state.has_checkpoint(&newer));
        assert_eq!(journal.state.last_checkpoint(), 1);
    }

    #[test]
    fn compact_owner_journal_preserves_sparse_entries_and_checkpoint_deltas() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let stream = stream();
        let owner = KeeperId(2);
        let x = SourceIncarnation {
            keeper: KeeperId(1),
            incarnation: 47,
        };
        let y = SourceIncarnation {
            keeper: owner,
            incarnation: 51,
        };
        let mut journal = OwnerJournal::open(path, stream.clone(), owner).unwrap();
        let origin = journal.page(None, &stream.range, 0).unwrap().next;
        assert!(journal.begin_backfill(x, 0, 0).unwrap());
        assert!(journal.begin_backfill(y, 0, 0).unwrap());
        for seq in 1..=16 {
            assert_eq!(
                journal.ingest(observation(x, seq, b"a", 1)).unwrap(),
                Ok(seq)
            );
        }
        assert_eq!(journal.ingest(observation(y, 1, b"b", 3)).unwrap(), Ok(17));
        let local = journal.checkpoint(3).unwrap();
        let next_x = observation(x, 17, b"a", 200);
        assert_eq!(journal.ingest(next_x.clone()).unwrap(), Ok(18));
        assert!(journal.watermark(x, 17, 200, 1).unwrap());
        assert!(journal.watermark(y, 1, 150, 1).unwrap());

        let foreign = OwnerCursor {
            owner: KeeperId(1),
            generation: 1,
            seq: 25,
            ..origin.clone()
        };
        assert!(
            journal
                .replicate_checkpoint(
                    OwnerCheckpoint {
                        position: foreign.clone(),
                        previous: None,
                        changes: [(x, 16), (y, 1)].into(),
                    },
                    12
                )
                .unwrap()
        );
        assert!(journal.prune(60_000_001).unwrap());
        let before = journal.wal.metadata().unwrap().len();
        journal.compact().unwrap();
        assert!(journal.wal.metadata().unwrap().len() < before);
        drop(journal);

        let mut journal = OwnerJournal::open(path, stream.clone(), owner).unwrap();
        let key = |bytes: &'static [u8]| FeedKey::new(bytes::Bytes::from_static(bytes)).unwrap();
        let left = FeedKeyRange {
            start: key(b"a"),
            end: Some(key(b"b")),
        };
        let right = FeedKeyRange {
            start: key(b"b"),
            end: None,
        };
        let Err(OwnerReadError::CursorExpired { floor }) = journal.page(Some(&origin), &left, 1)
        else {
            panic!("expected a persisted live interval floor");
        };
        assert_eq!(floor.seq, 16);
        let switched = journal.page(Some(&foreign), &stream.range, 1).unwrap();
        assert_eq!(switched.entries[0].advance, next_x);
        assert_eq!(
            switched.next,
            OwnerCursor {
                seq: 18,
                ..origin.clone()
            }
        );
        assert_eq!(switched.complete_through, Some(150));
        assert_eq!(
            journal.page(Some(&origin), &right, 1).unwrap().entries[0].seq,
            17
        );
        assert_eq!(journal.ingest(next_x).unwrap(), Ok(18));
        assert!(!journal.checkpoint_due(1_000_002));
        assert!(journal.checkpoint_due(1_000_003));
        let after = journal.checkpoint(1_000_003).unwrap();
        assert_eq!(after.previous, Some(local.position.seq));
        assert_eq!(after.changes, std::collections::BTreeMap::from([(x, 17)]));
        let latest = journal
            .next_checkpoint(Some(&local.position), 1_000_004)
            .unwrap()
            .unwrap();
        assert_eq!(latest, after);
        assert_eq!(
            journal
                .next_checkpoint(Some(&latest.position), 1_000_004)
                .unwrap(),
            None
        );
        let lost_generation = OwnerCursor {
            generation: latest.position.generation ^ 1,
            ..latest.position
        };
        assert_eq!(
            journal
                .next_checkpoint(Some(&lost_generation), 1_000_004)
                .unwrap()
                .unwrap()
                .position,
            origin
        );
        assert!(journal.prune(60_000_200).unwrap());
        journal.compact().unwrap();
        drop(journal);

        let mut journal = OwnerJournal::open(path, stream.clone(), owner).unwrap();
        assert_eq!(
            journal.page(Some(&origin), &right, 1),
            Err(OwnerReadError::CursorExpired {
                floor: switched.next
            })
        );
        assert_eq!(
            journal
                .ingest(observation(x, 18, b"a", 60_000_201))
                .unwrap(),
            Ok(19)
        );
    }

    #[test]
    fn checkpoint_floor_on_a_failed_handle_refuses_and_records_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let stream = stream();
        let open = || OwnerJournal::open(directory.path(), stream.clone(), KeeperId(2)).unwrap();
        let position = OwnerCursor {
            stream: stream.clone(),
            owner: KeeperId(1),
            generation: 7,
            seq: 5,
        };
        let full = OwnerCheckpoint {
            position: position.clone(),
            previous: None,
            changes: Default::default(),
        };
        let mut journal = open();
        assert!(journal.replicate_checkpoint(full, 0).unwrap());
        journal.failed = true;
        let error = journal.record_checkpoint_floor(&position, 5).err().unwrap();
        assert!(error.to_string().contains("reopen required"));
        assert_eq!(journal.state.checkpoint_floor(&position), None);
        drop(journal);

        let mut journal = open();
        assert_eq!(journal.state.checkpoint_floor(&position), None);
        journal.record_checkpoint_floor(&position, 5).unwrap();
        assert_eq!(journal.state.checkpoint_floor(&position), Some(5));
        drop(journal);
        assert_eq!(open().state.checkpoint_floor(&position), Some(5));
    }

    #[test]
    fn failed_owner_image_publication_fences_the_handle_and_keeps_the_old_tail() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let stream = stream();
        let owner = KeeperId(1);
        let source = SourceIncarnation {
            keeper: owner,
            incarnation: 47,
        };
        let mut journal = OwnerJournal::open(path, stream.clone(), owner).unwrap();
        assert!(journal.begin_backfill(source, 0, 0).unwrap());
        assert!(journal.watermark(source, 0, 19, 1).unwrap());
        std::fs::create_dir(path.join("owner.wal.tmp")).unwrap();
        assert!(journal.compact().is_err());
        assert_eq!(
            journal.page(None, &stream.range, 0),
            Err(OwnerReadError::Busy)
        );
        assert!(journal.watermark(source, 0, 20, 1).is_err());
        drop(journal);

        let journal = OwnerJournal::open(path, stream.clone(), owner).unwrap();
        assert_eq!(
            journal
                .page(None, &stream.range, 0)
                .unwrap()
                .complete_through,
            Some(19)
        );
        let cut = journal.image_bytes;
        drop(journal);
        OpenOptions::new()
            .write(true)
            .open(path.join(WAL_NAME))
            .unwrap()
            .set_len(cut - 1)
            .unwrap();
        assert_eq!(
            OwnerJournal::open(path, stream, owner)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[cfg(fuzzing)]
pub(super) fn fuzz_codec(bytes: &[u8], stream: &AdvanceStream) {
    let _ = codec::decode_image_head(bytes);
    let _ = codec::decode_image(bytes, stream);
    let _ = codec::Record::decode(bytes, stream);
}
