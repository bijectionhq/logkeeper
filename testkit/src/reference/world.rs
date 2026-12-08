use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

use logkeeper_contract::{
    BatchSeal, DbRef, Digest32, HeadRecord, HeadSlot, KeeperId, Lsn, PlainBatch, ReadResult, Record,
    Refusal, SegmentGenesis, SegmentId,
};

use super::fault_state::Hooks;
use crate::{MemorySegmentKeys, TestIdentities, TestIdentity};

pub(super) struct Segment {
    pub(super) genesis: SegmentGenesis,
    /// The segment writer key: its public half is `genesis.segment_key`.
    pub(super) signer: logkeeper_contract::Signer,
    /// Ciphertext records sealed under `K_S`.
    pub(super) records: Vec<Record>,
    /// The sum of `records`' sealed lengths (`Record::len`), kept by
    /// `append_batch` so `MemoryLogWorld::retained_bytes` reads no record.
    pub(super) bytes: u64,
    /// The signed root at each batch end, kept independently of the records.
    pub(super) batch_ends: BTreeMap<Lsn, Digest32>,
    pub(super) fenced: bool,
    /// Lowest retained position (initialized to `genesis.base`; advances on `trim`).
    pub(super) base: Lsn,
    pub(super) last_heard: Instant,
    pub(super) created_at: Instant,
    /// Total AES-256-GCM record encryptions performed under `K_S`.
    pub(super) encryptions: u64,
    /// Dropped by `drop_segment`: a tombstone (fenced, records gone).
    pub(super) dropped: bool,
}

impl Segment {
    pub(super) fn end(&self) -> Lsn {
        Lsn(self.genesis.base.0 - 1 + self.records.len() as u64)
    }

    pub(super) fn chain(&self, id: SegmentId) -> Digest32 {
        logkeeper_contract::chain_fold(logkeeper_contract::chain_base(id), &self.records)
    }

    pub(super) fn chain_at(&self, id: SegmentId, through: Lsn) -> Digest32 {
        if through < self.genesis.base {
            return logkeeper_contract::chain_base(id);
        }
        let count = (through.0 + 1 - self.genesis.base.0) as usize;
        logkeeper_contract::chain_fold(logkeeper_contract::chain_base(id), &self.records[..count.min(self.records.len())])
    }

    /// HEADS-v1 H1: the start of the batch ending at `last`: the batch end
    /// before it, else `base - 1`.
    pub(super) fn previous_last(&self, last: Lsn) -> Lsn {
        self.batch_ends
            .range(..last)
            .next_back()
            .map(|(end, _)| *end)
            .unwrap_or(Lsn(self.genesis.base.0 - 1))
    }

    /// HEADS-v1 H1: the writer's seal of the batch ending at `last` with
    /// `commit`, its span and `previous` from the batch ends.
    pub(super) fn seal_at(&self, id: SegmentId, last: Lsn, commit: Lsn) -> BatchSeal {
        let previous_last = self.previous_last(last);
        BatchSeal::sign_batch(
            &self.signer,
            id,
            last,
            previous_last,
            self.chain_at(id, previous_last),
            self.chain_at(id, last),
            self.batch_ends[&last],
            commit,
        )
    }

    /// HEADS-v1 H8, H9: the end of the batch holding `at`, if one does.
    pub(super) fn end_holding(&self, at: Lsn) -> Option<Lsn> {
        self.batch_ends
            .range(at..)
            .next()
            .map(|(end, _)| *end)
            .filter(|end| self.previous_last(*end) < at)
    }

    pub(super) fn checked_plain_batch(&self, id: SegmentId, last: Lsn) -> ReadResult<PlainBatch> {
        let seal = self.seal_at(id, last, self.end());
        let start = (seal.previous_last.0 + 1 - self.genesis.base.0) as usize;
        let end = (last.0 + 1 - self.genesis.base.0) as usize;
        let commits: Vec<_> = self.records[start..end].iter().map(|record| record.plain_commit).collect();
        if seal.matches_plain_commits(commits.iter().copied()) {
            Ok(PlainBatch { seal, commits })
        } else {
            Err(Refusal::Equivocated { held: None, sent: Box::new(seal) })
        }
    }

    pub(super) fn append_batch(&mut self, records: impl ExactSizeIterator<Item = Record>) {
        let at = Lsn(self.end().0 + 1);
        let start = self.records.len();
        self.records.extend(records);
        self.bytes += self.records[start..].iter().map(|record| record.len() as u64).sum::<u64>();
        let root = logkeeper_contract::plain_root(at, self.records[start..].iter().map(|r| r.plain_commit))
            .expect("bounded batch");
        self.batch_ends.insert(self.end(), root);
    }

    pub(super) fn last_masking(&self, through: Lsn) -> Lsn {
        self.records
            .iter()
            .enumerate()
            .rev()
            .map(|(i, r)| (Lsn(self.genesis.base.0 + i as u64), r))
            .find(|(at, r)| r.masking && *at <= through)
            .map_or(self.genesis.masking_base, |(at, _)| at)
    }
}

/// The shared state behind every handle.
pub struct MemoryLogWorld {
    pub(super) advances: crate::advance_feeds::AdvanceFeeds,
    pub(super) heads: HashMap<DbRef, HeadSlot>,
    pub(super) segments: HashMap<SegmentId, Segment>,
    pub(super) ends: HashMap<SegmentId, Lsn>,
    pub(super) quiet: Duration,
    pub(super) segment_lifetime: Duration,
    pub(super) max_segment_records: u64,
    pub(super) nonce: u128,
    pub(super) identities: Arc<TestIdentities>,
    pub(super) signers: HashMap<KeeperId, TestIdentity>,
    pub(super) segment_keys: Arc<MemorySegmentKeys>,
    /// The test fault models (`faults.rs`); empty unless a test set one.
    pub(super) hooks: Hooks,
}

impl MemoryLogWorld {
    pub(super) fn head_record(&self, db: &DbRef) -> ReadResult<Option<&HeadRecord>> {
        match self.heads.get(db) {
            Some(HeadSlot::Head(record)) => Ok(Some(record)),
            Some(HeadSlot::RetiredUnborn(receipt)) => Err(Refusal::RetiredUnborn { receipt: Box::new(receipt.clone()) }),
            None => Ok(None),
        }
    }

    pub(super) fn check_split_open(&self, db: &DbRef) -> ReadResult<()> {
        if let Some(record) = self.head_record(db)?
            && record.head.end_kind() == Some(logkeeper_law::EndKind::Split)
        {
            return Err(Refusal::Ended {
                current: Box::new(record.clone().into()),
            });
        }
        Ok(())
    }

    pub fn identities(&self) -> Arc<TestIdentities> {
        self.identities.clone()
    }

    pub fn segment_keys(&self) -> Arc<MemorySegmentKeys> {
        self.segment_keys.clone()
    }

    pub fn set_segment_lifetime(&mut self, lifetime: Duration) {
        self.segment_lifetime = lifetime;
    }

    pub fn set_max_segment_records(&mut self, max_records: u64) {
        self.max_segment_records = max_records;
    }

    /// The bytes `db`'s log holds: the sealed record bytes (`masking u8 ‖
    /// nonce ‖ ct ‖ tag`, `Record::len`) of every segment of `db` not yet
    /// dropped by `Maintenance::drop_segment`. The open (Hot, unsealed)
    /// segment counts with every record appended to it so far, so the sum
    /// grows with each append, and falls by exactly a segment's bytes when
    /// that segment is dropped. A `trim` does not lower it: the reference
    /// keeps a trimmed prefix's records until the segment is dropped.
    /// Read-only and cheap: a sum of per-segment counters kept on append,
    /// with no record read. The world is the reference's keepers, so these
    /// are the bytes they hold, not a file size.
    pub fn retained_bytes(&self, db: &DbRef) -> u64 {
        self.segments
            .values()
            .filter(|segment| !segment.dropped && segment.genesis.db == *db)
            .map(|segment| segment.bytes)
            .sum()
    }
}

#[cfg(test)]
mod tests;
