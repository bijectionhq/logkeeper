use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use logkeeper_contract::{AdvanceStream, Caller, CellId, KeeperId, OwnerCheckpoint, OwnerCursor, OwnerReadError, root_digest};
use logkeeper_proto::{OwnerMutation, SegRefusal, SegReply};
use parking_lot::Mutex;

use super::{OwnerJournal, codec};
use crate::store::{durability::sync_directory, format::ensure_dir};

type JournalSlot = Arc<Mutex<Option<OwnerJournal>>>;

/// Open each journal on its first mutation. A cold open or sync in one
/// stream never holds the segment WAL lock or a different stream's lock.
pub(in crate::store) struct OwnerJournals {
    dir: PathBuf,
    cell: Option<CellId>,
    owner: KeeperId,
    journals: Mutex<HashMap<AdvanceStream, JournalSlot>>,
}

impl OwnerJournals {
    pub(in crate::store) fn open(store: &Path, owner: KeeperId, cell: Option<CellId>) -> io::Result<Self> {
        let dir = store.join("advance-owner");
        ensure_dir(&dir)?;
        sync_directory(store)?;
        Ok(Self { dir, cell, owner, journals: Mutex::default() })
    }

    pub(in crate::store) fn receive(
        &self, caller: &Caller, stream: AdvanceStream, mutation: OwnerMutation,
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
        if stream.scope.pool.is_reserved() || !stream.range.valid()
            || matches!(&mutation, OwnerMutation::Replicate(checkpoint) if checkpoint.position.stream != stream)
            || matches!(&mutation, OwnerMutation::Backfill { floor, through, .. } if floor > through)
        {
            return Ok(SegReply::Refused(SegRefusal::Malformed));
        }

        self.with_journal(stream, |journal| apply(journal, mutation))
    }

    pub(in crate::store) fn checkpoint(
        &self, stream: AdvanceStream, after: Option<&OwnerCursor>, now_us: i64,
    ) -> io::Result<Option<OwnerCheckpoint>> {
        if self.cell.as_ref() != Some(&stream.scope.cell) || stream.scope.pool.is_reserved() || !stream.range.valid()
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
        if slot.is_none() {
            let digest = root_digest(&codec::header(&stream, self.owner));
            let name = digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
            *slot = Some(OwnerJournal::open(&self.dir.join(name), stream, self.owner)?);
        }
        operation(slot.as_mut().expect("opened journal"))
    }
}

fn apply(journal: &mut OwnerJournal, mutation: OwnerMutation) -> io::Result<SegReply> {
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
            if journal.replicate_checkpoint(checkpoint)? { ack(seq) } else { busy }
        }
    })
}
