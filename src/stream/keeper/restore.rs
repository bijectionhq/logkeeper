//! Restoring a damaged committed record (section 15). The scrub marks the
//! records it finds damaged; a client lists them with `Damaged` and sends a
//! good copy with `Restore`. The keeper trusts the copy only as far as its own
//! ledger: the copy's leaf must equal the leaf the ledger holds for that
//! position, which pins the bytes under SHA-256. The replacement becomes
//! durable through the next checkpoint, which packs it like a WAL record.

use bytes::Bytes;
use journal_history::Leaf;

use super::{
    Done, Engine, ledger,
    state::{Payload, Record},
};
use crate::stream::{
    timed::{EVIDENCE_BYTES, TimedEvidence},
    wire::*,
};

/// What a `Restore` decided.
pub(super) enum Restoration {
    /// Answer now: a refusal, or `Restored` for a packed record already intact.
    Reply(Reply),
    /// Answer `Restored` once a checkpoint started after the decision is
    /// durable. `rewritten` when the decision replaced the stored bytes.
    Durable { rewritten: bool },
}

/// A `Restore` waiting for its checkpoint.
pub(super) struct Waiting {
    pub done: Done,
    pub rewritten: bool,
}

impl Engine {
    pub(super) fn restore(&mut self, stream: StreamId, at: Lsn, bytes: Bytes) -> Restoration {
        let refuse = |refusal| Restoration::Reply(Reply::Refused(refusal));
        let Some(state) = self.streams.get(&stream) else {
            return refuse(Refusal::NotFound);
        };
        if state.deleted {
            return refuse(Refusal::Deleted);
        }
        if state.departed {
            return refuse(Refusal::Departed);
        }
        let head = state.view.head;
        if at.0 == 0 || at > head {
            return refuse(Refusal::AboveHead { head });
        }
        let Some(record) = state.record(at).cloned() else {
            return refuse(Refusal::BelowFloor {
                floor: state.view.floor,
            });
        };
        let leaf = match self.ledger.leaf(stream, state, at) {
            Ok(Some(leaf)) => leaf,
            Ok(None) => return refuse(Refusal::Gap { head }),
            Err(error) => {
                self.metrics.corrupt(&error);
                return refuse(Refusal::Gap { head });
            }
        };
        if !restores(stream, at, &record, &bytes, &leaf) {
            return refuse(Refusal::Conflict { head });
        }
        let packed = matches!(*record.payload.read(), Payload::Extent { .. });
        let state = self.streams.get_mut(&stream).expect("checked above");
        state.damaged.clear(at);
        if packed && record.read(&mut self.wal.reader).is_ok_and(|stored| stored == bytes) {
            return Restoration::Reply(Reply::Restored);
        }
        // A pending record already holds these bytes, since its leaf is the
        // same; it still waits for the checkpoint that makes it durable.
        if packed {
            *record.payload.write() = Payload::Pending(bytes);
        }
        self.wal.dirty.insert(stream);
        Restoration::Durable { rewritten: packed }
    }

    /// The streams after `cursor` with damaged records, in stream order.
    pub(super) fn damaged(&self, cursor: StreamId, max: u32) -> Reply {
        let mut streams: Vec<_> = self
            .streams
            .iter()
            .filter(|(id, state)| {
                **id > cursor && !state.deleted && !state.departed && state.damaged.len() != 0
            })
            .map(|(id, state)| (*id, state.damaged.positions()))
            .collect();
        streams.sort_unstable_by_key(|(id, _)| *id);
        streams.truncate(max.clamp(1, DAMAGED_MAX) as usize);
        Reply::Damaged { streams }
    }

    /// Mark the committed records at `damaged` of `stream`.
    pub(super) fn mark_damaged(&mut self, stream: StreamId, damaged: &[Lsn]) {
        let Some(state) = self.streams.get_mut(&stream) else {
            return;
        };
        if state.deleted || state.departed {
            return;
        }
        for &at in damaged {
            if at >= state.view.floor && at <= state.view.head {
                state.damaged.mark(at);
            }
        }
    }
}

/// Whether `bytes` are the stored form of the record at `at` whose leaf is
/// `leaf`. Timed evidence must also be canonically encoded, since its leaf
/// carries the digest of the encoding.
fn restores(stream: StreamId, at: Lsn, record: &Record, bytes: &Bytes, leaf: &Leaf) -> bool {
    let canonical = !record.timed
        || bytes
            .get(..EVIDENCE_BYTES)
            .and_then(TimedEvidence::decode)
            .is_some_and(|evidence| evidence.encode()[..] == bytes[..EVIDENCE_BYTES]);
    canonical
        && bytes.len() == record.len()
        && ledger::leaf_from(stream, at, record.epoch, record.timed, bytes.clone())
            .is_ok_and(|derived| derived == *leaf)
}
