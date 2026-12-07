use std::{collections::BTreeMap, io};

use logkeeper_contract::{FeedKey, KeeperId, OwnerAdvance, OwnerCheckpoint, OwnerCursor, SourceMarker};

use super::{ReplayIndex, ReplayRecord, AdvanceMeta, Boundary, OwnerStream, SHARD_BYTES, Source, SourceIncarnation, retention::ShardFloor};

pub(crate) struct OwnerImageHead {
    pub(crate) high: u64,
    pub(crate) replay_floor: u64,
    pub(crate) retired_floor: u64,
    pub(crate) checkpoint_at_us: Option<i64>,
}

pub(crate) enum OwnerImage {
    ReplayFloor { id: SourceIncarnation, sequence: u64 },
    ReplayRecord(ReplayRecord),
    PriorWatermark { source: SourceIncarnation, view: u64, at_us: i64 },
    Marker { marker: SourceMarker, routed_at: u64 },
    Closed { at_us: i64, cursors: Vec<OwnerCursor> },
    Source {
        id: SourceIncarnation,
        backfill_floor: u64,
        backfill_through: u64,
        high: u64,
        retired_floor: u64,
        watermark: Option<i64>,
        view: u64,
    },
    Shard {
        key: FeedKey,
        last_at: i64,
        owner_floor: u64,
        source_floors: BTreeMap<SourceIncarnation, u64>,
    },
    Entry { retained_at: i64, entry: OwnerAdvance },
    Checkpoint { retained_at: i64, checkpoint: OwnerCheckpoint },
    CheckpointFloor { owner: KeeperId, generation: u128, floor: u64 },
}

impl OwnerStream {
    pub(crate) fn last_checkpoint(&self) -> u64 {
        self.checkpoints.local_seq()
    }

    pub(crate) fn image_head(&self) -> OwnerImageHead {
        OwnerImageHead {
            high: self.high,
            replay_floor: self.replay.floor,
            retired_floor: self.retired_floor,
            checkpoint_at_us: self.checkpoints.saved_at(),
        }
    }

    pub(crate) fn write_image(&self, mut write: impl FnMut(OwnerImage) -> io::Result<()>) -> io::Result<()> {
        for (&id, source) in &self.sources {
            write(OwnerImage::Source {
                id, backfill_floor: source.backfill_floor, backfill_through: source.backfill_through,
                high: source.high, retired_floor: source.retired_floor, watermark: source.watermark, view: source.view,
            })?;
        }
        for (&source, state) in &self.sources {
            for (&view, &at_us) in &state.previous_views {
                write(OwnerImage::PriorWatermark { source, view, at_us })?;
            }
        }
        for markers in self.boundaries.values() {
            for marker in markers.values() {
                write(OwnerImage::Marker { marker: marker.marker.clone(), routed_at: marker.routed_at })?;
            }
        }
        if let Some(closed) = &self.closed {
            write(OwnerImage::Closed { at_us: closed.at_us, cursors: closed.cursors.clone() })?;
        }
        for (key, shard) in self.retention.shards() {
            write(OwnerImage::Shard {
                key: key.clone(), last_at: shard.last_at, owner_floor: shard.floor.owner,
                source_floors: shard.floor.sources.clone(),
            })?;
            for &(seq, retained_at, _) in &shard.entries {
                write(OwnerImage::Entry { retained_at, entry: self.entries[&seq].clone() })?;
            }
        }
        for (id, sequence) in self.replay.retired() {
            write(OwnerImage::ReplayFloor { id, sequence })?;
        }
        for record in self.replay.records() {
            write(OwnerImage::ReplayRecord(record.clone()))?;
        }
        for (retained_at, checkpoint) in self.checkpoints.records() {
            write(OwnerImage::Checkpoint { retained_at, checkpoint: checkpoint.clone() })?;
        }
        for (owner, generation, floor) in self.checkpoints.retired_floors() {
            write(OwnerImage::CheckpointFloor { owner, generation, floor })?;
        }
        Ok(())
    }

    pub(crate) fn read_image_head(&mut self, head: &OwnerImageHead) -> bool {
        if head.retired_floor > head.high || !ReplayIndex::valid_size(head.replay_floor, head.high) {
            return false;
        }
        self.checkpoints.start_image();
        self.high = head.high;
        self.replay.floor = head.replay_floor;
        self.retired_floor = head.retired_floor;
        true
    }

    pub(crate) fn read_image(&mut self, record: OwnerImage) -> bool {
        match record {
            OwnerImage::ReplayFloor { id, sequence } => {
                self.replay.floor != 0 && self.source_high(id).is_some_and(|high| sequence <= high)
                    && self.replay.restore_floor(id, sequence)
            }
            OwnerImage::ReplayRecord(record) => {
                record.owner_seq <= self.high
                    && self.source_high(record.point.source).is_some_and(|high| record.point.sequence <= high)
                    && record.change.as_ref().is_none_or(|change| self.origin.stream.range.contains(&change.feed_key))
                    && self.replay.restore_record(record)
            }
            OwnerImage::PriorWatermark { source, view, at_us } => {
                let Some(state) = self.sources.get_mut(&source) else { return false };
                if view == 0 || view >= state.view || state.watermark.is_none_or(|latest| latest < at_us)
                    || state.previous_views.insert(view, at_us).is_some()
                {
                    return false;
                }
                self.view_watermarks.entry(view).or_default().insert((at_us, source))
            }
            OwnerImage::Marker { marker, routed_at } => {
                if marker.sequence == 0 || marker.predecessor.scope != self.origin.stream.scope
                    || marker.view <= marker.predecessor.birth || routed_at < marker.view
                {
                    return false;
                }
                if marker.predecessor == self.origin.stream {
                    if self.source_high(marker.source) != Some(marker.sequence) { return false; }
                }
                self.boundaries.entry(marker.predecessor.clone()).or_default()
                    .insert(marker.source, Boundary { marker, routed_at }).is_none()
            }
            OwnerImage::Closed { at_us, cursors } => self.close(at_us, cursors),
            OwnerImage::Source { id, backfill_floor, backfill_through, high, retired_floor, watermark, view } => {
                if self.sources.contains_key(&id) || backfill_floor > backfill_through
                    || backfill_floor > high || retired_floor > high
                    || (high < backfill_through && watermark.is_some()) || (view == 0) != watermark.is_none()
                {
                    return false;
                }
                self.sources.insert(id, Source {
                    backfill_floor, backfill_through, high, retired_floor, watermark, view, ..Source::default()
                });
                self.watermarks.insert((watermark, id));
                if let Some(time) = watermark { self.view_watermarks.entry(view).or_default().insert((time, id)); }
                if high < backfill_through {
                    self.pending_backfills += 1;
                }
                true
            }
            OwnerImage::Shard { key, last_at, owner_floor, source_floors } => {
                if !self.origin.stream.range.contains(&key) || owner_floor > self.high
                    || source_floors.iter().any(|(id, &floor)| {
                        floor == 0 || self.sources.get(id).is_none_or(|source| floor > source.high)
                    })
                {
                    return false;
                }
                self.index.set_floor(&key, owner_floor);
                for (id, &floor) in &source_floors {
                    self.sources.get_mut(id).expect("validated source").index.set_floor(&key, floor);
                }
                self.retention.restore_shard(key, last_at, ShardFloor { owner: owner_floor, sources: source_floors })
            }
            OwnerImage::Entry { retained_at, entry: OwnerAdvance { seq, advance } } => {
                let Some(source) = self.sources.get(&advance.source) else { return false };
                let key = &advance.evidence.feed_key;
                if seq == 0 || seq > self.high || self.entries.contains_key(&seq)
                    || (advance.src_seq <= source.backfill_floor && advance.src_seq > source.retired_floor)
                    || advance.src_seq > source.high
                    || source.positions.contains_key(&advance.src_seq)
                    || retained_at < advance.accepted_at_us
                    || !advance.evidence.verifies(advance.source.keeper, &self.origin.stream.scope)
                {
                    return false;
                }
                let charge = AdvanceMeta::new(&advance.evidence, advance.accepted_at_us, retained_at).charge;
                if !self.retention.restore_entry(key, seq, retained_at, charge, SHARD_BYTES) {
                    return false;
                }
                self.index_entry(seq, advance);
                true
            }
            OwnerImage::CheckpointFloor { owner, generation, floor } => self.record_checkpoint_floor((owner, generation), floor),
            OwnerImage::Checkpoint { retained_at, checkpoint } => {
                let p = &checkpoint.position;
                let local = (p.owner, p.generation) == (self.origin.owner, self.origin.generation);
                (!local || p.seq <= self.high) && self.checkpoints.replicate(checkpoint, retained_at)
            }
        }
    }

    pub(crate) fn finish_image(&mut self, head: OwnerImageHead) -> bool {
        if self.replay.records().last().map_or(self.replay.floor, |record| record.owner_seq) != head.high {
            return false;
        }
        let marks = self.sources.iter().filter_map(|(&id, source)| {
            (source.high > source.backfill_floor || (source.backfill_floor != 0 && source.retired_floor >= source.backfill_floor))
                .then_some((id, source.high))
        }).collect();
        self.checkpoints.restore_clock_and_changes(head.checkpoint_at_us, marks)
    }
}
