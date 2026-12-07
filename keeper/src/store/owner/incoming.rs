use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use logkeeper_contract::{AdvanceStream, Caller, CellId, Digest32, FeedKeyRange, KeeperId, OwnerCheckpoint, OwnerCursor, OwnerReadError, root_digest};
use logkeeper_proto::{OwnerMutation, SegRefusal, SegReply};
use parking_lot::Mutex;

use super::{OwnerJournal, codec};
use crate::store::{durability::sync_directory, format::ensure_dir};

const MAINTENANCE_BATCH: usize = 16;

#[derive(Default)]
struct Slot {
    journal: Option<OwnerJournal>,
    deadline: Option<i64>,
}

#[derive(Default)]
struct CheckpointDispatch {
    queue: VecDeque<AdvanceStream>,
    pending: HashSet<AdvanceStream>,
}

impl CheckpointDispatch {
    fn push(&mut self, stream: AdvanceStream) {
        if self.pending.insert(stream.clone()) { self.queue.push_back(stream); }
    }

    fn take(&mut self, limit: usize) -> Vec<AdvanceStream> {
        (0..limit).map_while(|_| {
            let stream = self.queue.pop_front()?;
            self.pending.remove(&stream);
            Some(stream)
        }).collect()
    }
}

/// Open each journal on its first mutation. A cold open or sync in one
/// stream never holds the segment WAL lock or a different stream's lock.
pub(in crate::store) struct OwnerJournals {
    dir: PathBuf,
    cell: Option<CellId>,
    owner: KeeperId,
    journals: Mutex<HashMap<AdvanceStream, Arc<Mutex<Slot>>>>,
    deadlines: Mutex<BTreeMap<(i64, Digest32), AdvanceStream>>,
    dispatch: Mutex<CheckpointDispatch>,
}

impl OwnerJournals {
    pub(in crate::store) fn open(store: &Path, owner: KeeperId, cell: Option<CellId>) -> io::Result<Self> {
        let dir = store.join("advance-owner");
        ensure_dir(&dir)?;
        sync_directory(store)?;
        Ok(Self { dir, cell, owner, journals: Mutex::default(), deadlines: Mutex::default(), dispatch: Mutex::default() })
    }

    pub(in crate::store) fn receive(
        &self, caller: &Caller, stream: AdvanceStream, mutation: OwnerMutation, now_us: i64,
    ) -> io::Result<SegReply> {
        let peer = KeeperId(caller.node.0);
        let issuer = match &mutation {
            OwnerMutation::Backfill { source, .. } | OwnerMutation::Watermark { source, .. } => source.keeper,
            OwnerMutation::Forward(advance) => advance.source.keeper,
            OwnerMutation::Replicate(checkpoint) => checkpoint.position.owner,
        };
        if self.cell.as_ref() != Some(&stream.scope.cell) || caller.scope.cell != stream.scope.cell
            || !caller.scope.pool.is_keepers() || issuer != peer
        {
            return Ok(SegReply::Refused(SegRefusal::NotInScope));
        }
        if !stream.valid()
            || matches!(&mutation, OwnerMutation::Replicate(checkpoint) if checkpoint.position.stream != stream)
            || matches!(&mutation, OwnerMutation::Backfill { floor, through, .. } if floor > through)
        {
            return Ok(SegReply::Refused(SegRefusal::Malformed));
        }

        self.with_journal(stream, |journal| apply(journal, mutation, now_us))
    }

    pub(in crate::store) fn page(
        &self, caller: &Caller, stream: AdvanceStream, cursor: Option<&OwnerCursor>,
        interval: &FeedKeyRange, limit: usize,
    ) -> io::Result<SegReply> {
        if let Some(refusal) = self.authorize_read(caller, &stream) {
            return Ok(SegReply::Refused(refusal));
        }
        self.with_journal(stream, |journal| {
            let page = journal.state.ready_for_reads().and_then(|()| journal.page(cursor, interval, limit));
            Ok(match page {
                Ok(page) => SegReply::OwnerPage(page),
                Err(OwnerReadError::CursorExpired { floor }) => SegReply::Refused(SegRefusal::CursorExpired { floor }),
                Err(OwnerReadError::Invalid) => SegReply::Refused(SegRefusal::Malformed),
                Err(_) => SegReply::Refused(SegRefusal::Unavailable),
            })
        })
    }

    pub(in crate::store) fn position(&self, caller: &Caller, stream: AdvanceStream) -> io::Result<SegReply> {
        if let Some(refusal) = self.authorize_read(caller, &stream) {
            return Ok(SegReply::Refused(refusal));
        }
        self.with_journal(stream, |journal| Ok(match journal.writable().map_err(|_| OwnerReadError::Busy)
            .and_then(|()| journal.state.position()) {
            Ok(cursor) => SegReply::AdvancePosition(cursor),
            Err(_) => SegReply::Refused(SegRefusal::Unavailable),
        }))
    }

    fn authorize_read(&self, caller: &Caller, stream: &AdvanceStream) -> Option<SegRefusal> {
        if self.cell.as_ref() != Some(&stream.scope.cell) || caller.scope != stream.scope
            || stream.scope.pool.is_reserved()
        {
            return Some(SegRefusal::NotInScope);
        }
        (!stream.range.valid()).then_some(SegRefusal::Malformed)
    }

    pub(in crate::store) fn checkpoint(
        &self, stream: AdvanceStream, after: Option<&OwnerCursor>, now_us: i64,
    ) -> io::Result<Option<OwnerCheckpoint>> {
        if self.cell.as_ref() != Some(&stream.scope.cell) || !stream.valid()
            || after.is_some_and(|cursor| cursor.stream != stream || cursor.owner != self.owner)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "checkpoint cursor belongs to another stream or owner"));
        }
        self.with_journal(stream, |journal| journal.next_checkpoint(after, now_us))
    }

    fn with_journal<T>(
        &self, stream: AdvanceStream, operation: impl FnOnce(&mut OwnerJournal) -> io::Result<T>,
    ) -> io::Result<T> {
        let slot = Arc::clone(self.journals.lock().entry(stream.clone()).or_default());
        let mut slot = slot.lock();
        let digest = root_digest(&codec::header(&stream, self.owner));
        if slot.journal.as_ref().is_some_and(|journal| journal.failed) {
            slot.journal = None;
        }
        if slot.journal.is_none() {
            let name = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
            slot.journal = Some(OwnerJournal::open(&self.dir.join(name), stream.clone(), self.owner)?);
        }
        let journal = slot.journal.as_mut().expect("opened journal");
        let before = journal.state.last_checkpoint();
        let outcome = operation(journal);
        if outcome.is_ok() && journal.state.last_checkpoint() > before {
            self.dispatch.lock().push(stream.clone());
        }
        self.reschedule(&mut slot, &stream, digest);
        outcome
    }

    pub(in crate::store) fn maintain(&self, now_us: i64) -> io::Result<()> {
        let mut outcome = Ok(());
        for _ in 0..MAINTENANCE_BATCH {
            let next = {
                let mut deadlines = self.deadlines.lock();
                deadlines.first_key_value().is_some_and(|((at, _), _)| *at <= now_us)
                    .then(|| deadlines.pop_first().expect("due journal"))
            };
            let Some(((at, digest), stream)) = next else { break };
            let slot = Arc::clone(&self.journals.lock()[&stream]);
            let mut slot = slot.lock();
            if slot.deadline != Some(at) {
                continue;
            }
            self.deadlines.lock().remove(&(at, digest));
            slot.deadline = None;
            let journal = slot.journal.as_mut().expect("scheduled journal");
            let before = journal.state.last_checkpoint();
            let result = journal.maintain(now_us);
            if result.is_ok() && journal.state.last_checkpoint() > before {
                self.dispatch.lock().push(stream.clone());
            }
            self.reschedule(&mut slot, &stream, digest);
            if let Err(error) = result && outcome.is_ok() {
                outcome = Err(error);
            }
        }
        outcome
    }

    pub(in crate::store) fn take_dispatch(&self, limit: usize) -> Vec<AdvanceStream> {
        self.dispatch.lock().take(limit)
    }

    fn reschedule(&self, slot: &mut Slot, stream: &AdvanceStream, digest: Digest32) {
        let next = slot.journal.as_ref().and_then(OwnerJournal::maintenance_due);
        if slot.deadline == next {
            return;
        }
        let mut deadlines = self.deadlines.lock();
        if let Some(before) = slot.deadline {
            deadlines.remove(&(before, digest));
        }
        if let Some(at) = next {
            deadlines.insert((at, digest), stream.clone());
        }
        slot.deadline = next;
    }
}

fn apply(journal: &mut OwnerJournal, mutation: OwnerMutation, now_us: i64) -> io::Result<SegReply> {
    let ack = |seq| SegReply::OwnerAdvanced { seq };
    let busy = SegReply::Refused(SegRefusal::Unavailable);
    Ok(match mutation {
        OwnerMutation::Backfill { source, floor, through } => {
            journal.writable()?;
            if let Some(high) = journal.state.source_high(source) {
                if high >= floor { ack(high) } else { busy }
            } else if journal.begin_backfill(source, floor, through)? {
                ack(floor)
            } else {
                busy
            }
        }
        OwnerMutation::Forward(advance) => match journal.ingest(advance)? {
            Ok(seq) => ack(seq),
            Err(OwnerReadError::Invalid) => SegReply::Refused(SegRefusal::Malformed),
            Err(_) => busy,
        },
        OwnerMutation::Watermark { source, through, at_us } => {
            if journal.watermark(source, through, at_us)? { ack(through) } else { busy }
        }
        OwnerMutation::Replicate(checkpoint) => {
            let seq = checkpoint.position.seq;
            if journal.replicate_checkpoint(checkpoint, now_us)? { ack(seq) } else { busy }
        }
    })
}
