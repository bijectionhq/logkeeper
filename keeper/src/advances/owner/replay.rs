use std::{collections::{BTreeMap, VecDeque}, ops::Bound::{Excluded, Unbounded}};

use logkeeper_contract::{
    AdvanceReplayChange, AdvanceReplayPage, AdvanceReplayPoint, AdvanceVector, FeedKeyRange, OwnerReadError,
    SourceIncarnation,
};

use super::RangeIndex;

// Retain compact selections independently of the live feed's evidence and time limit.
const CAPACITY: usize = 131_072;

#[derive(Clone)]
pub(crate) struct ReplayRecord {
    pub(crate) owner_seq: u64,
    pub(crate) point: AdvanceReplayPoint,
    pub(crate) gap_after: Option<u64>,
    pub(crate) change: Option<AdvanceReplayChange>,
}

#[derive(Default)]
struct SourceHistory {
    retired: u64,
    positions: BTreeMap<u64, u64>,
    changes: BTreeMap<u64, AdvanceReplayChange>,
    gaps: BTreeMap<u64, u64>,
    keys: RangeIndex,
}

#[derive(Default)]
pub(super) struct ReplayIndex {
    pub(super) floor: u64,
    records: VecDeque<ReplayRecord>,
    sources: BTreeMap<SourceIncarnation, SourceHistory>,
}

impl ReplayIndex {
    pub(super) fn record(&mut self, record: ReplayRecord) {
        assert!(self.restore_record(record));
        if self.records.len() > CAPACITY {
            let removed = self.records.pop_front().expect("replay entry");
            let source = self.sources.get_mut(&removed.point.source).expect("recorded source");
            self.floor = removed.owner_seq;
            source.retired = removed.point.sequence;
            source.positions.remove(&removed.owner_seq);
            source.gaps.remove(&removed.point.sequence);
            if let Some(change) = source.changes.remove(&removed.point.sequence) {
                source.keys.remove(&change.feed_key, removed.point.sequence);
            }
        }
    }

    pub(super) fn restore_record(&mut self, record: ReplayRecord) -> bool {
        let last = self.records.back().map_or(self.floor, |record| record.owner_seq);
        if last.checked_add(1) != Some(record.owner_seq) || record.point.sequence == 0
            || record.gap_after.is_some_and(|after| after >= record.point.sequence || record.change.is_some())
        {
            return false;
        }
        let source = self.sources.entry(record.point.source).or_default();
        if source.positions.last_key_value().map_or(source.retired, |(_, &seq)| seq) >= record.point.sequence {
            return false;
        }
        source.positions.insert(record.owner_seq, record.point.sequence);
        if let Some(after) = record.gap_after {
            source.gaps.insert(record.point.sequence, after);
        }
        if let Some(change) = &record.change {
            source.keys.insert(&change.feed_key, record.point.sequence);
            source.changes.insert(record.point.sequence, change.clone());
        }
        self.records.push_back(record);
        true
    }

    pub(super) fn restore_floor(&mut self, source: SourceIncarnation, seq: u64) -> bool {
        if seq == 0 || self.sources.contains_key(&source) {
            return false;
        }
        self.sources.insert(source, SourceHistory { retired: seq, ..Default::default() });
        true
    }

    pub(super) fn retired(&self) -> impl Iterator<Item = (SourceIncarnation, u64)> + '_ {
        self.sources.iter().filter_map(|(&source, history)| (history.retired != 0).then_some((source, history.retired)))
    }

    pub(super) fn records(&self) -> impl Iterator<Item = &ReplayRecord> {
        self.records.iter()
    }

    pub(super) fn vector(&self, seq: u64) -> AdvanceVector {
        self.sources.iter().filter_map(|(&source, history)| {
            let sequence = history.positions.range(..=seq).next_back().map_or(history.retired, |(_, &seq)| seq);
            (sequence != 0).then_some((source, sequence))
        }).collect()
    }

    pub(super) fn page(
        &self, interval: &FeedKeyRange, after: &AdvanceVector, through: &AdvanceVector,
        point: Option<AdvanceReplayPoint>, limit: usize,
    ) -> Result<AdvanceReplayPage, OwnerReadError> {
        let mut changes = Vec::new();
        for (&source, &upper) in through {
            let lower = after.get(&source).copied().unwrap_or(0);
            let Some(history) = self.sources.get(&source) else { continue };
            if upper > lower && (lower < history.retired
                || history.gaps.range((Excluded(lower), Unbounded)).next().is_some_and(|(_, &from)| upper > from))
            {
                // Check the whole pinned span again on every page.
                return Err(OwnerReadError::Invalid);
            }
        }
        for (&source, &upper) in through {
            let lower = after.get(&source).copied().unwrap_or(0);
            if upper <= lower || point.is_some_and(|point| point.source > source) { continue; }
            let Some(history) = self.sources.get(&source) else { continue };
            let seek = point.filter(|point| point.source == source).map_or(lower, |point| point.sequence.max(lower));
            for seq in history.keys.first(interval, seek, limit + 1 - changes.len()) {
                if seq > upper { break; }
                if changes.len() == limit {
                    return Ok(AdvanceReplayPage { changes, more: true });
                }
                changes.push(history.changes[&seq].clone());
            }
        }
        Ok(AdvanceReplayPage { changes, more: false })
    }
}
