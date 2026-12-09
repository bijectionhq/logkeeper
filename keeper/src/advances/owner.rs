//! Owner ordering and hand-off for one routed advance stream.

mod checkpoints;
mod replay;
pub(crate) use replay::ReplayRecord;
use replay::ReplayIndex;
mod retention;
mod snapshot;
mod watermarks;

pub(crate) use snapshot::{OwnerImage, OwnerImageHead};

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;

use logkeeper_contract::{
    AdvanceReplayChange, AdvanceReplayPage, AdvanceReplayPoint, AdvanceVector, AdvanceStream, FeedKeyRange, KeeperId, MAX_ADVANCES, OwnerAdvance, OwnerCheckpoint, OwnerCursor,
    OwnerPage, OwnerReadError, SourceAdvance, SourceIncarnation, SourceMarker,
};

use super::index::RangeIndex;
use super::shard::{AdvanceMeta, SHARD_BYTES};
use checkpoints::Checkpoints;
use retention::{OwnerRetention, Removed};
use watermarks::ViewWatermarks;

#[derive(Default)]
struct Source {
    backfill_floor: u64,
    backfill_through: u64,
    high: u64,
    retired_floor: u64,
    watermark: Option<i64>,
    view: u64,
    previous_views: BTreeMap<u64, i64>,
    positions: BTreeMap<u64, u64>,
    index: RangeIndex,
}

impl Source {
    fn ready(&self) -> bool {
        self.high >= self.backfill_through
    }
}

/// Replayable state of a single owner and generation. Store callers must make
/// each mutation durable before publishing this state or acknowledging it.
pub struct OwnerStream {
    origin: OwnerCursor,
    high: u64,
    retired_floor: u64,
    entries: BTreeMap<u64, OwnerAdvance>,
    index: RangeIndex,
    retention: OwnerRetention,
    replay: ReplayIndex,
    sources: BTreeMap<SourceIncarnation, Source>,
    pending_backfills: usize,
    watermarks: BTreeSet<(Option<i64>, SourceIncarnation)>,
    view_watermarks: BTreeMap<u64, ViewWatermarks>,
    checkpoints: Checkpoints,
    boundaries: BTreeMap<AdvanceStream, BTreeMap<SourceIncarnation, Boundary>>,
    closure_check: Option<(u64, usize)>,
    closed: Option<Closed>,
}

struct Boundary {
    marker: SourceMarker,
    routed_at: u64,
}

#[derive(Clone, Debug)]
pub(super) struct Closed {
    pub(super) at_us: i64,
    pub(super) cursors: Vec<OwnerCursor>,

}

impl OwnerStream {
    pub fn new(stream: AdvanceStream, owner: KeeperId, generation: u128) -> Self {
        let origin = OwnerCursor { stream, generation, owner, seq: 0 };
        Self {
            checkpoints: Checkpoints::new(origin.clone()),
            boundaries: BTreeMap::new(),
            closure_check: None,
            closed: None,
            origin,
            high: 0,
            retired_floor: 0,
            entries: BTreeMap::new(),
            index: RangeIndex::default(),
            retention: OwnerRetention::default(),
            replay: ReplayIndex::default(),
            sources: BTreeMap::new(),
            pending_backfills: 0,
            watermarks: BTreeSet::new(),
            view_watermarks: BTreeMap::new(),
        }
    }

    pub(crate) fn high(&self) -> u64 {
        self.high
    }

    pub(crate) fn source_high(&self, source: SourceIncarnation) -> Option<u64> {
        self.sources.get(&source).map(|state| state.high)
    }

    pub(crate) fn watermark_status(&self, source: SourceIncarnation) -> Option<(u64, i64)> {
        let state = self.sources.get(&source)?;
        Some((state.view, state.watermark?))
    }

    pub(crate) fn bind_view_members(&mut self, view: u64, members: &Arc<[SourceIncarnation]>) {
        if let Some(marks) = self.view_watermarks.get_mut(&view) {
            marks.bind(members);
        }
    }

    pub(crate) fn complete_view(&mut self, view: u64, members: &Arc<[SourceIncarnation]>) -> Result<i64, OwnerReadError> {
        let marks = self.view_watermarks.get_mut(&view).ok_or(OwnerReadError::Busy)?;
        if !marks.bind(members) {
            return Err(OwnerReadError::Busy);
        }
        marks.complete().ok_or(OwnerReadError::Busy)
    }

    pub(crate) fn origin(&self) -> OwnerCursor { self.origin.clone() }

    pub(crate) fn mark(&mut self, marker: SourceMarker, routed_at: u64) -> Result<bool, OwnerReadError> {
        if marker.sequence == 0 || marker.view <= marker.predecessor.birth
            || routed_at < marker.view || marker.predecessor.scope != self.origin.stream.scope
        {
            return Err(OwnerReadError::Invalid);
        }
        let marks = self.boundaries.entry(marker.predecessor.clone()).or_default();
        if let Some(previous) = marks.get_mut(&marker.source) {
            if previous.marker != marker { return Err(OwnerReadError::Invalid); }
            if previous.routed_at >= routed_at { return Ok(false); }
            previous.routed_at = routed_at;
            return Ok(true);
        }
        if marker.predecessor == self.origin.stream {
            let state = self.sources.get_mut(&marker.source).ok_or(OwnerReadError::Busy)?;
            if !state.ready() || state.high.checked_add(1) != Some(marker.sequence) {
                return Err(OwnerReadError::Busy);
            }
            self.high = self.high.checked_add(1).ok_or(OwnerReadError::Invalid)?;
            state.high = marker.sequence;
            self.checkpoints.note(marker.source, marker.sequence);
            self.replay.record(ReplayRecord {
                owner_seq: self.high,
                point: AdvanceReplayPoint { source: marker.source, sequence: marker.sequence },
                gap_after: None,
                change: None,
            });
        }
        marks.insert(marker.source, Boundary { marker, routed_at });
        Ok(true)
    }

    pub(crate) fn has_markers(&self, source: SourceIncarnation, predecessors: &[AdvanceStream]) -> bool {
        predecessors.iter().all(|range| self.boundaries.get(range).is_some_and(|marks| marks.contains_key(&source)))
    }

    pub(crate) fn has_predecessor_marks(&mut self, view: u64, transition: u64, members: &[SourceIncarnation], limit: usize) -> bool {
        // Durable markers are monotone. Retry at the first unverified member
        // while the signed membership epoch remains unchanged.
        let (checked_view, next) = self.closure_check.get_or_insert((view, 0));
        if *checked_view != view {
            (*checked_view, *next) = (view, 0);
        }
        let marks = self.boundaries.get(&self.origin.stream);
        for member in members[*next..].iter().take(limit) {
            if member.incarnation >> 64 <= u128::from(transition)
                && !marks.and_then(|marks| marks.get(member)).is_some_and(|mark| mark.marker.view == transition)
            {
                return false;
            }
            *next += 1;
        }
        *next == members.len()
    }

    pub(crate) fn closed(&self) -> Option<(i64, &[OwnerCursor])> {
        self.closed.as_ref().map(|closed| (closed.at_us, closed.cursors.as_slice()))
    }

    pub(crate) fn close(&mut self, at_us: i64, cursors: Vec<OwnerCursor>) -> bool {
        if self.closed.is_some() || !(1..=2).contains(&cursors.len()) || cursors.iter().any(|cursor| {
            cursor.stream.scope != self.origin.stream.scope || cursor.stream.birth <= self.origin.stream.birth || cursor.seq != 0
        }) {
            return false;
        }
        self.closed = Some(Closed { at_us, cursors });
        true
    }

    pub(crate) fn release_views_before(&mut self, oldest: u64, batch: usize) {
        for _ in 0..batch {
            let Some((&view, _)) = self.view_watermarks.first_key_value().filter(|(view, _)| **view < oldest) else { break };
            let marks = self.view_watermarks.get_mut(&view).expect("old view");
            let Some((_, source)) = marks.pop_first() else { break };
            self.sources.get_mut(&source).expect("marked source").previous_views.remove(&view);
            if marks.is_empty() { self.view_watermarks.remove(&view); }
        }
    }

    pub(crate) fn has_checkpoint(&self, cursor: &OwnerCursor) -> bool {
        self.checkpoints.contains(cursor)
    }

    /// Register the source's retained prefix and the high water read at
    /// the beginning of backfill. Repeating the same registration is safe.
    pub fn begin_backfill(&mut self, source: SourceIncarnation, floor: u64, through: u64) -> bool {
        if floor > through { return false; }
        if let Some(state) = self.sources.get_mut(&source) {
            if floor <= state.high {
                return (state.backfill_floor, state.backfill_through) == (floor, through);
            }
            if self.boundaries.get(&self.origin.stream).is_some_and(|marks| marks.contains_key(&source)) {
                return false;
            }
            // The authenticated source lost its prefix after our last ACK.
            // Preserve a gap at a fresh owner position before accepting its suffix.
            let Some(gap) = self.high.checked_add(1) else { return false; };
            if !state.ready() { self.pending_backfills -= 1; }
            let mut views = std::mem::take(&mut state.previous_views);
            if let Some(time) = state.watermark { views.insert(state.view, time); }
            for (view, time) in views {
                if let Some(marks) = self.view_watermarks.get_mut(&view) {
                    marks.remove(&(time, source));
                    if marks.is_empty() { self.view_watermarks.remove(&view); }
                }
            }
            self.watermarks.remove(&(state.watermark, source));
            let previous_high = state.high;
            state.backfill_floor = floor;
            state.backfill_through = through;
            state.high = floor;
            state.retired_floor = state.retired_floor.max(floor);
            state.watermark = None;
            state.view = 0;
            self.high = gap;
            self.retired_floor = gap;
            self.checkpoints.note(source, floor);
            self.replay.record(ReplayRecord {
                owner_seq: gap,
                point: AdvanceReplayPoint { source, sequence: floor },
                gap_after: Some(previous_high),
                change: None,
            });
        } else {
            if floor != 0 {
                let Some(gap) = self.high.checked_add(1) else { return false; };
                self.high = gap;
                self.retired_floor = gap;
                self.checkpoints.note(source, floor);
                self.replay.record(ReplayRecord {
                    owner_seq: gap,
                    point: AdvanceReplayPoint { source, sequence: floor },
                    gap_after: Some(0),
                    change: None,
                });
            }
            self.sources.insert(source, Source {
                backfill_floor: floor, backfill_through: through, high: floor, retired_floor: floor, ..Source::default()
            });
        }
        if floor < through { self.pending_backfills += 1; }
        self.watermarks.insert((None, source));
        true
    }

    /// Preserve source numbering. A retry of the same forwarded evidence
    /// returns its original owner position. A missing predecessor is Busy.
    pub fn ingest(&mut self, advance: SourceAdvance) -> Result<u64, OwnerReadError> {
        let source = self.sources.get_mut(&advance.source).ok_or(OwnerReadError::Busy)?;
        if let Some(&seq) = source.positions.get(&advance.src_seq) {
            let before = &self.entries[&seq].advance;
            return if before == &advance { Ok(seq) } else { Err(OwnerReadError::Invalid) };
        }
        if self.boundaries.get(&self.origin.stream).is_some_and(|marks| marks.contains_key(&advance.source)) {
            return Err(OwnerReadError::Invalid);
        }
        if source.high.checked_add(1) != Some(advance.src_seq) {
            return Err(OwnerReadError::Busy);
        }
        if source.watermark.is_some_and(|time| advance.accepted_at_us < time)
            || !self.origin.stream.range.contains(&advance.evidence.feed_key)
            || !advance.evidence.verifies(advance.source.keeper, &self.origin.stream.scope)
        {
            return Err(OwnerReadError::Invalid);
        }

        let seq = self.high.checked_add(1).ok_or(OwnerReadError::Invalid)?;
        let was_ready = source.ready();
        source.high = advance.src_seq;
        if !was_ready && source.ready() {
            self.pending_backfills -= 1;
        }
        self.checkpoints.note(advance.source, advance.src_seq);
        let key = advance.evidence.feed_key.clone();
        let at = advance.accepted_at_us;
        let meta = AdvanceMeta::new(&advance.evidence, at, at);
        let point = AdvanceReplayPoint { source: advance.source, sequence: advance.src_seq };
        let evidence = &advance.evidence;
        let committed = evidence.seal.commit.min(evidence.seal.last);
        let change = (committed >= evidence.genesis.base).then(|| AdvanceReplayChange {
            point, db: evidence.db.db, feed_key: key.clone(), segment: evidence.segment, committed,
        });
        self.replay.record(ReplayRecord { owner_seq: seq, point, gap_after: None, change });
        self.index_entry(seq, advance);
        self.high = seq;
        let removed = self.retention.record(key, seq, at, meta.charge, SHARD_BYTES);
        self.discard(removed);
        Ok(seq)
    }

    fn index_entry(&mut self, seq: u64, advance: SourceAdvance) {
        let source = self.sources.get_mut(&advance.source).expect("registered source");
        let key = &advance.evidence.feed_key;
        source.positions.insert(advance.src_seq, seq);
        source.index.insert(key, seq);
        self.index.insert(key, seq);
        self.entries.insert(seq, OwnerAdvance { seq, advance });
    }

    /// Advance the source's promise that all observations accepted before
    /// the supplied timestamp are covered by its prefix through the given sequence.
    pub fn watermark(&mut self, source: SourceIncarnation, through: u64, at_us: i64, view: u64) -> bool {
        let Some(state) = self.sources.get_mut(&source) else { return false };
        if !state.ready() || through != state.high || view == 0 || view < state.view {
            return false;
        }
        if let Some(before) = state.watermark {
            if view == state.view && at_us <= before { return true; }
            if at_us < before { return false; }
            if view == state.view {
                let previous = self.view_watermarks.get_mut(&state.view).expect("indexed source watermark");
                previous.remove(&(before, source));
            } else if self.view_watermarks.get(&state.view).is_some_and(|marks| marks.contains(&(before, source))) {
                state.previous_views.insert(state.view, before);
            }

        }
        self.watermarks.remove(&(state.watermark, source));
        state.watermark = Some(at_us);
        state.view = view;
        self.watermarks.insert((state.watermark, source));
        self.view_watermarks.entry(view).or_default().insert((at_us, source));
        true
    }

    pub fn checkpoint_due(&self, now_us: i64) -> bool {
        self.checkpoints.next_record_at(self.high()).is_some_and(|at| at <= now_us)
    }

    pub fn checkpoint(&mut self, now_us: i64) -> OwnerCheckpoint {
        let marks = self.sources.iter().filter_map(|(&source, state)| {
            (state.high > state.backfill_floor || (state.backfill_floor != 0 && state.retired_floor >= state.backfill_floor))
                .then_some((source, state.high))
        });
        self.checkpoints.record(self.high, now_us, marks)
    }

    pub(crate) fn next_checkpoint(&self, after: Option<&OwnerCursor>) -> Option<OwnerCheckpoint> {
        self.checkpoints.next_local(after)
    }

    pub(crate) fn next_carried_checkpoint(&self, after: Option<&OwnerCursor>) -> Option<OwnerCheckpoint> {
        self.checkpoints.next_carried(after)
    }

    pub fn replicate_checkpoint(&mut self, checkpoint: OwnerCheckpoint, now_us: i64) -> bool {
        let from = &checkpoint.position;
        if (from.owner, from.generation) == (self.origin.owner, self.origin.generation) {
            return self.checkpoints.equals(&checkpoint);
        }
        self.checkpoints.replicate(checkpoint, now_us)
    }

    pub(crate) fn checkpoint_floor(&self, cursor: &OwnerCursor) -> Option<u64> {
        self.checkpoints.retired_before(cursor)
    }

    pub(crate) fn record_checkpoint_floor(&mut self, issuer: (KeeperId, u128), floor: u64) -> bool {
        self.checkpoints.record_floor(issuer, floor)
    }

    pub(crate) fn ready_for_reads(&self) -> Result<(), OwnerReadError> {
        if self.sources.is_empty() || self.pending_backfills != 0 {
            return Err(OwnerReadError::Busy);
        }
        Ok(())
    }

    pub fn position(&self) -> Result<OwnerCursor, OwnerReadError> {
        self.ready_for_reads()?;
        Ok(self.tail())
    }

    pub(crate) fn tail(&self) -> OwnerCursor { OwnerCursor { seq: self.high, ..self.origin.clone() } }

    /// This journal's generation: every cursor it issues carries it.
    pub(crate) fn generation(&self) -> u128 { self.origin.generation }

    pub(crate) fn replay_vector(&self, cursor: &OwnerCursor) -> Result<AdvanceVector, OwnerReadError> {
        if cursor.stream != self.origin.stream || cursor.owner != self.origin.owner
            || cursor.generation != self.origin.generation || cursor.seq > self.high
        {
            return Err(OwnerReadError::Invalid);
        }
        if cursor.seq == 0 { return Ok(AdvanceVector::new()); }
        if cursor.seq < self.replay.floor {
            return Err(self.replay_expired());
        }
        Ok(self.replay.vector(cursor.seq))
    }

    pub(crate) fn replay_page(
        &self, interval: &FeedKeyRange, after: &AdvanceVector, through: &AdvanceVector,
        point: Option<AdvanceReplayPoint>, limit: usize,
    ) -> Result<AdvanceReplayPage, OwnerReadError> {
        if !interval.valid() || !self.origin.stream.range.covers(interval) || limit == 0 {
            return Err(OwnerReadError::Invalid);
        }
        for (&source, &upper) in through {
            let lower = after.get(&source).copied().unwrap_or(0);
            if upper <= lower { continue; }
            let state = self.sources.get(&source).ok_or(OwnerReadError::Busy)?;
            if upper > state.high {
                return Err(OwnerReadError::Busy);
            }
        }
        self.replay.page(interval, after, through, point, limit.min(MAX_ADVANCES as usize))
            .map_err(|_| self.replay_expired())
    }

    fn replay_expired(&self) -> OwnerReadError {
        OwnerReadError::CursorExpired { floor: OwnerCursor { seq: self.replay.floor, ..self.origin.clone() } }
    }

    pub fn page(
        &self, cursor: Option<&OwnerCursor>, interval: &FeedKeyRange, limit: usize,
    ) -> Result<OwnerPage, OwnerReadError> {
        if self.pending_backfills != 0 { return Err(OwnerReadError::Busy); }
        let complete = self.watermarks.first().and_then(|&(time, _)| time);
        self.read_page(cursor, None, interval, limit, complete)
    }

    pub(crate) fn read_page(
        &self, cursor: Option<&OwnerCursor>, delivered: Option<&AdvanceVector>, interval: &FeedKeyRange, limit: usize,
        complete_through: Option<i64>,
    ) -> Result<OwnerPage, OwnerReadError> {
        if !interval.valid() || !self.origin.stream.range.covers(interval)
            || cursor.is_some_and(|cursor| cursor.stream.scope != self.origin.stream.scope
                || !cursor.stream.range.covers(&self.origin.stream.range))
        {
            return Err(OwnerReadError::Invalid);
        }
        if cursor.is_some_and(|cursor| cursor.stream != self.origin.stream) {
            return Err(OwnerReadError::Busy);
        }

        let limit = limit.min(MAX_ADVANCES as usize);
        let from = cursor.unwrap_or(&self.origin);
        let local = (from.owner, from.generation) == (self.origin.owner, self.origin.generation);
        if local && from.seq > self.high || delivered.is_some() && cursor.is_none() {
            return Err(OwnerReadError::Invalid);
        }
        let (entries, pos) = if let Some(vector) = delivered {
            self.translate_vector(vector, interval, limit)?
        } else if local {
            if from.seq < self.floor(interval) {
                return Err(self.expired(interval));
            }
            let entries = if limit == 0 { Vec::new() } else {
                self.index.first(interval, from.seq, limit).into_iter()
                    .map(|seq| self.entries[&seq].clone()).collect()
            };
            (entries, from.seq)
        } else {
            self.translate(from, interval, limit)?
        };
        let seq = entries.last().map_or(if limit == 0 { pos } else { self.high }, |entry| entry.seq);
        let next = OwnerCursor { seq, ..self.origin.clone() };
        Ok(OwnerPage { entries, next, complete_through, successors: Vec::new() })
    }

    fn translate(
        &self, from: &OwnerCursor, interval: &FeedKeyRange, limit: usize,
    ) -> Result<(Vec<OwnerAdvance>, u64), OwnerReadError> {
        let vector = if from.seq == 0 && self.origin.stream.birth > 1 {
            // The first position is the empty prefix for every generation.
            BTreeMap::new()
        } else {
            self.checkpoints.at(from)?.ok_or_else(|| self.expired(interval))?
        };
        self.translate_vector(&vector, interval, limit)
    }

    fn translate_vector(
        &self, vector: &AdvanceVector, interval: &FeedKeyRange, limit: usize,
    ) -> Result<(Vec<OwnerAdvance>, u64), OwnerReadError> {
        let mut starts = Vec::new();
        let mut expired = false;
        for (&source, state) in &self.sources {
            let delivered = vector.get(&source).copied().unwrap_or(0);
            if delivered < state.backfill_floor && state.watermark.is_none() {
                return Err(OwnerReadError::Busy);
            }
            expired |= delivered < state.backfill_floor.max(state.retired_floor).max(state.index.floor(interval));
            if let Some((_, &seq)) = state.positions.range((Excluded(delivered), Unbounded)).next() {
                starts.push((&state.index, seq));
            }
        }
        if expired {
            return Err(self.expired(interval));
        }
        let Some(first) = starts.iter().map(|&(_, seq)| seq).min() else {
            return Ok((Vec::new(), self.high));
        };
        if limit == 0 {
            return Ok((Vec::new(), first - 1));
        }
        // A position handed over by two sources never evicts a held one: the greatest is
        // popped only after an insert actually grew the set past `limit`.
        let mut positions = BTreeSet::new();
        for (index, seq) in starts {
            for position in index.first(interval, first.max(seq) - 1, limit) {
                if positions.len() == limit && positions.last().is_some_and(|&last| position >= last) {
                    break;
                }
                if positions.insert(position) && positions.len() > limit {
                    positions.pop_last();
                }
            }
        }
        let entries = positions.into_iter().map(|seq| self.entries[&seq].clone()).collect();
        Ok((entries, first - 1))
    }

    fn floor(&self, interval: &FeedKeyRange) -> u64 {
        self.retired_floor.max(self.index.floor(interval))
    }

    fn expired(&self, interval: &FeedKeyRange) -> OwnerReadError {
        let floor = OwnerCursor { seq: self.floor(interval), ..self.origin.clone() };
        OwnerReadError::CursorExpired { floor }
    }

    /// Limit a maintenance turn to the requested number of due keys.
    pub(crate) fn prune(&mut self, now_us: i64, keys: usize) -> bool {
        let mut changed = false;
        for _ in 0..keys {
            let Some(removed) = self.retention.expire(now_us) else { break };
            self.discard(removed);
            changed = true;
        }
        self.checkpoints.prune(now_us, keys) || changed
    }

    pub(crate) fn next_maintenance(&self, keep_until: i64) -> Option<i64> {
        [
            self.retention.next_deadline().map(|deadline| deadline.max(keep_until)),
            self.checkpoints.next_expiry().map(|deadline| deadline.max(keep_until)),
            self.checkpoints.next_record_at(self.high()),
        ].into_iter().flatten().min()
    }

    fn discard(&mut self, removed: Removed) {
        let Removed { key, positions, retired } = removed;
        for seq in positions {
            let advance = self.entries.remove(&seq).expect("retained owner position").advance;
            self.index.remove(&key, seq);
            self.index.set_floor(&key, seq);
            let source = self.sources.get_mut(&advance.source).expect("retained source");
            source.positions.remove(&advance.src_seq);
            source.index.remove(&key, seq);
            source.index.set_floor(&key, advance.src_seq);
            self.retention.note_floor(&key, seq, advance.source, advance.src_seq);
        }
        if retired {
            let floor = self.retention.reclaim(&key);
            self.retired_floor = self.retired_floor.max(floor.owner);
            self.index.set_floor(&key, 0);
            for (id, seq) in floor.sources {
                let source = self.sources.get_mut(&id).expect("retired source");
                source.retired_floor = source.retired_floor.max(seq);
                source.index.set_floor(&key, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests;
