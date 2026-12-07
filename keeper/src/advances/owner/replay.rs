use std::{collections::{BTreeMap, BTreeSet, VecDeque}, ops::Bound::{Excluded, Unbounded}};

use logkeeper_contract::{
    AdvanceReplayChange, AdvanceReplayPage, AdvanceReplayPoint, AdvanceVector, DbId, FeedKey, FeedKeyRange,
    OwnerReadError, SegmentId, SourceIncarnation,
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

type Writer = (DbId, SegmentId);

#[derive(Default)]
struct FirstOccurrences(BTreeMap<(u64, u32), RangeIndex>);

impl FirstOccurrences {
    fn blocks(mut start: u64, end: u64) -> impl Iterator<Item = (u64, u32)> {
        std::iter::from_fn(move || {
            if start == end { return None; }
            let width = start.trailing_zeros().min((end - start).ilog2());
            let block = (start, width);
            start += 1 << width;
            Some(block)
        })
    }

    fn insert(&mut self, key: &FeedKey, previous: u64, sequence: u64) {
        for block in Self::blocks(previous, sequence) {
            self.0.entry(block).or_default().insert(key, sequence);
        }
    }

    fn remove(&mut self, key: &FeedKey, previous: u64, sequence: u64) {
        for block in Self::blocks(previous, sequence) {
            let index = self.0.get_mut(&block).expect("indexed occurrence");
            index.remove(key, sequence);
            if index.is_empty() { self.0.remove(&block); }
        }
    }

    // Each event is the first for its writer at cuts in [previous, sequence).
    // Only the blocks containing the original exclusive cut can contribute a writer.
    fn select(&self, range: &FeedKeyRange, lower: u64, seek: u64, upper: u64, limit: usize) -> BTreeSet<u64> {
        let mut positions = BTreeSet::new();
        for width in 0..u64::BITS {
            let Some(index) = self.0.get(&((lower >> width) << width, width)) else { continue };
            for sequence in index.first(range, seek, limit) {
                if sequence > upper { break; }
                positions.insert(sequence);
                if positions.len() > limit { positions.pop_last(); }
            }
        }
        positions
    }
}

#[derive(Default)]
struct SourceHistory {
    retired: u64,
    positions: BTreeMap<u64, u64>,
    changes: BTreeMap<u64, (u64, AdvanceReplayChange)>,
    writers: BTreeMap<Writer, BTreeSet<u64>>,
    gaps: BTreeMap<u64, u64>,
    first: FirstOccurrences,
}

#[derive(Default)]
pub(super) struct ReplayIndex {
    pub(super) floor: u64,
    records: VecDeque<ReplayRecord>,
    sources: BTreeMap<SourceIncarnation, SourceHistory>,
}

impl ReplayIndex {
    pub(super) fn valid_size(floor: u64, high: u64) -> bool {
        high.checked_sub(floor).is_some_and(|count| count <= CAPACITY as u64)
    }

    pub(super) fn record(&mut self, record: ReplayRecord) {
        assert!(self.restore_record(record));
        if self.records.len() > CAPACITY {
            let removed = self.records.pop_front().expect("replay entry");
            let source = self.sources.get_mut(&removed.point.source).expect("recorded source");
            self.floor = removed.owner_seq;
            source.retired = removed.point.sequence;
            source.positions.remove(&removed.owner_seq);
            source.gaps.remove(&removed.point.sequence);
            if let Some((previous, change)) = source.changes.remove(&removed.point.sequence) {
                let key = (change.db, change.segment);
                let writer = source.writers.get_mut(&key).expect("indexed writer");
                writer.remove(&removed.point.sequence);
                if writer.is_empty() { source.writers.remove(&key); }
                source.first.remove(&change.feed_key, previous, removed.point.sequence);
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
        let last = source.positions.last_key_value().map_or(source.retired, |(_, &seq)| seq);
        if last >= record.point.sequence {
            return false;
        }
        // Chained: a gap covers every earlier position of its source, so a span below the first gap
        // above a lower bound never crosses a gap. A restored image cannot weaken this.
        if record.gap_after.is_some_and(|after| after < last) {
            return false;
        }
        source.positions.insert(record.owner_seq, record.point.sequence);
        if let Some(after) = record.gap_after {
            source.gaps.insert(record.point.sequence, after);
        }
        if let Some(change) = &record.change {
            let writer = source.writers.entry((change.db, change.segment)).or_default();
            let previous = writer.last().copied().unwrap_or(source.retired);
            writer.insert(record.point.sequence);
            source.first.insert(&change.feed_key, previous, record.point.sequence);
            source.changes.insert(record.point.sequence, (previous, change.clone()));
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
            for seq in history.first.select(interval, lower, seek, upper, limit + 1 - changes.len()) {
                if changes.len() == limit {
                    return Ok(AdvanceReplayPage { changes, more: true });
                }
                let (_, first) = &history.changes[&seq];
                let latest = history.writers[&(first.db, first.segment)].range(..=upper)
                    .next_back().expect("selected writer");
                let mut change = history.changes[latest].1.clone();
                change.point = first.point;
                changes.push(change);
            }
        }
        Ok(AdvanceReplayPage { changes, more: false })
    }
}
