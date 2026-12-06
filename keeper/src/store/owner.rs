mod codec;
mod incoming;

pub(super) use incoming::OwnerJournals;

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::Path;

use logkeeper_contract::{
    AdvanceStream, FeedKeyRange, KeeperId, OwnerCheckpoint, OwnerCursor, OwnerPage, OwnerReadError, SourceAdvance,
    SourceIncarnation,
};
use crate::OwnerStream;

use super::durability;
use super::format::{Frame, corrupt, ensure_dir, frame, open_append, publish, read_frame, required_frame};
use codec::Record;

const MAGIC: &[u8; 8] = b"LKAOWN02";
const WAL_NAME: &str = "owner.wal";
const PRUNE_KEYS: u32 = 128;

/// A single stream's owner WAL. Opening it does not enumerate other streams.
/// The owner's data sync is independent of the segment group's WAL.
pub struct OwnerJournal {
    state: OwnerStream,
    last_checkpoint: u64,
    wal: File,
    _lock: File,
    failed: bool,
}

impl OwnerJournal {
    pub fn open(dir: &Path, stream: AdvanceStream, owner: KeeperId) -> io::Result<Self> {
        Self::open_with_sync(dir, stream, owner, durability::sync_data)
    }

    fn open_with_sync(
        dir: &Path, stream: AdvanceStream, owner: KeeperId, sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<Self> {
        if !stream.range.valid() || stream.scope.pool.is_reserved() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid owner advance stream"));
        }
        ensure_dir(dir)?;
        let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(dir.join("owner.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let path = dir.join(WAL_NAME);
        let header = codec::header(&stream, owner);
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut generation = [0; 16];
                getrandom::fill(&mut generation).map_err(|error| io::Error::other(error.to_string()))?;
                publish(dir, WAL_NAME, |file| {
                    file.write_all(MAGIC)?;
                    let mut body = generation.to_vec();
                    body.extend_from_slice(&header);
                    frame(file, &body)
                })?;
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
        let (generation, found) = body.split_at_checked(16).ok_or_else(|| corrupt("missing owner generation"))?;
        if found != header.as_slice() {
            return Err(corrupt("owner WAL belongs to another stream or keeper"));
        }
        let generation = u128::from_be_bytes(generation.try_into().expect("fixed generation width"));
        let mut state = OwnerStream::new(stream.clone(), owner, generation);
        let mut last_checkpoint = 0;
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
                    let record = Record::decode(&body, &stream).ok_or_else(|| corrupt("invalid owner WAL record"))?;
                    if !replay(&mut state, &mut last_checkpoint, record) {
                        return Err(corrupt("owner WAL record refused during replay"));
                    }
                    has_tail = true;
                }
            }
        }
        if has_tail {
            sync(&file)?;
        }
        Ok(Self {
            state, last_checkpoint, wal: open_append(&path)?, _lock: lock, failed: false,
        })
    }

    pub fn begin_backfill(&mut self, source: SourceIncarnation, floor: u64, through: u64) -> io::Result<bool> {
        self.writable()?;
        let known = self.state.source_high(source).is_some();
        let admitted = self.state.begin_backfill(source, floor, through);
        if admitted && !known {
            self.persist(Record::Backfill { source, floor, through })?;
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

    pub fn watermark(&mut self, source: SourceIncarnation, through: u64, at_us: i64) -> io::Result<bool> {
        self.writable()?;
        let previous = self.state.watermark_time(source);
        let admitted = self.state.watermark(source, through, at_us);
        if admitted && previous.is_none_or(|before| before < at_us) {
            self.persist(Record::Watermark { source, through, at_us })?;
        }
        Ok(admitted)
    }

    pub fn checkpoint_due(&self, now_us: i64) -> bool {
        !self.failed && self.state.checkpoint_due(now_us)
    }

    pub fn checkpoint(&mut self, now_us: i64) -> io::Result<OwnerCheckpoint> {
        self.writable()?;
        let checkpoint = self.state.checkpoint(now_us);
        if checkpoint.position.seq > self.last_checkpoint {
            self.persist(Record::Checkpoint { at_us: now_us, checkpoint: checkpoint.clone() })?;
            self.last_checkpoint = checkpoint.position.seq;
        }
        Ok(checkpoint)
    }

    pub fn replicate_checkpoint(&mut self, checkpoint: OwnerCheckpoint) -> io::Result<bool> {
        self.writable()?;
        let known = self.state.has_checkpoint(&checkpoint.position);
        let admitted = self.state.replicate_checkpoint(checkpoint.clone());
        if admitted && !known {
            self.persist(Record::Replica(checkpoint))?;
        }
        Ok(admitted)
    }

    pub fn page(
        &self, cursor: Option<&OwnerCursor>, interval: &FeedKeyRange, limit: usize,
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
            self.persist(Record::Prune { now_us, keys: PRUNE_KEYS })?;
        }
        Ok(changed)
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

    fn persist_with(&mut self, record: Record, sync: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
        let result = frame(&mut self.wal, &record.encode()).and_then(|()| sync(&self.wal));
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}

fn replay(state: &mut OwnerStream, last_checkpoint: &mut u64, record: Record) -> bool {
    match record {
        Record::Backfill { source, floor, through } => state.begin_backfill(source, floor, through),
        Record::Accepted { seq, advance } => {
            state.high().checked_add(1) == Some(seq) && state.ingest(advance) == Ok(seq)
        }
        Record::Watermark { source, through, at_us } => state.watermark(source, through, at_us),
        Record::Checkpoint { at_us, checkpoint } => {
            if checkpoint.position.seq <= *last_checkpoint || state.checkpoint(at_us) != checkpoint {
                return false;
            }
            *last_checkpoint = checkpoint.position.seq;
            true
        }
        Record::Replica(checkpoint) => state.replicate_checkpoint(checkpoint),
        Record::Prune { now_us, keys } => state.prune(now_us, keys as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::{CellId, PoolId, Scope};

    fn stream() -> AdvanceStream {
        AdvanceStream {
            scope: Scope { cell: CellId::new("c1").unwrap(), pool: PoolId::new("p1").unwrap() },
            range: FeedKeyRange::default(),
        }
    }

    #[test]
    fn old_format_and_wrong_stream_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        std::fs::write(path.join(WAL_NAME), b"LKAOWN01").unwrap();
        assert_eq!(OwnerJournal::open(path, stream(), KeeperId(1)).err().unwrap().kind(), io::ErrorKind::InvalidData);
        std::fs::remove_file(path.join(WAL_NAME)).unwrap();
        drop(OwnerJournal::open(path, stream(), KeeperId(1)).unwrap());
        assert_eq!(OwnerJournal::open(path, stream(), KeeperId(2)).err().unwrap().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn owner_wal_sync_failure_withholds_staged_state_until_synced_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let source = SourceIncarnation { keeper: KeeperId(1), incarnation: 47 };
        let mut journal = OwnerJournal::open(path, stream(), KeeperId(1)).unwrap();
        let origin = journal.page(None, &stream().range, 1).unwrap().next;
        assert!(journal.state.begin_backfill(source, 0, 0));
        assert!(journal.persist_with(Record::Backfill { source, floor: 0, through: 0 }, |_| {
            Err(io::Error::other("injected owner sync failure"))
        }).is_err());
        assert_eq!(journal.page(Some(&origin), &stream().range, 1), Err(OwnerReadError::Busy));
        assert!(journal.watermark(source, 0, 1).is_err());
        drop(journal);
        assert!(OwnerJournal::open_with_sync(path, stream(), KeeperId(1), |_| {
            Err(io::Error::other("injected recovery sync failure"))
        }).is_err());

        let mut journal = OwnerJournal::open(path, stream(), KeeperId(1)).unwrap();
        assert!(journal.watermark(source, 0, 1).unwrap());
        let page = journal.page(Some(&origin), &stream().range, 1).unwrap();
        assert_eq!(page.next, origin);
        assert_eq!(page.complete_through, Some(1));
    }
}
