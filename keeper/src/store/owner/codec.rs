use std::collections::BTreeMap;
use std::sync::Arc;

use logkeeper_contract::{
    AdvanceReplayChange, AdvanceReplayPoint, DbId, Lsn, SegmentId, AdvanceStream, BATCH_SEAL_BYTES, FeedKeyRange, BatchSeal, FeedKey, KeeperId, OwnerAdvance, OwnerCheckpoint, OwnerCursor, SealAdvance,
    SegmentGenesis, SourceAdvance, SourceIncarnation, SourceMarker,
};

use crate::advances::{OwnerImage, OwnerImageHead, ReplayRecord};

pub(super) enum Record {
    Marker { marker: SourceMarker, routed_at: u64 },
    Closed { at_us: i64, cursors: Vec<OwnerCursor> },
    Backfill { source: SourceIncarnation, floor: u64, through: u64 },
    Accepted { seq: u64, advance: SourceAdvance },
    Watermark { source: SourceIncarnation, through: u64, at_us: i64, view: u64 },
    Checkpoint { at_us: i64, checkpoint: OwnerCheckpoint },
    Replica { at_us: i64, checkpoint: OwnerCheckpoint },
    Prune { now_us: i64, keys: u32 },
    CheckpointFloor { owner: KeeperId, generation: u128, floor: u64 },
}

pub(super) fn header(stream: &AdvanceStream, owner: KeeperId) -> Vec<u8> {
    let mut out = owner.0.to_be_bytes().to_vec();
    put_short(&mut out, stream.scope.cell.as_str().as_bytes());
    put_short(&mut out, stream.scope.pool.as_str().as_bytes());
    put_short(&mut out, stream.range.start.as_bytes());
    out.push(u8::from(stream.range.end.is_some()));
    if let Some(end) = &stream.range.end {
        put_short(&mut out, end.as_bytes());
    }
    out.extend_from_slice(&stream.birth.to_be_bytes());
    out
}

fn put_stream(out: &mut Vec<u8>, stream: &AdvanceStream) {
    put_short(out, stream.range.start.as_bytes());
    out.push(u8::from(stream.range.end.is_some()));
    if let Some(end) = &stream.range.end {
        put_short(out, end.as_bytes());
    }
    out.extend_from_slice(&stream.birth.to_be_bytes());
}

fn put_marker(out: &mut Vec<u8>, marker: &SourceMarker) {
    put_stream(out, &marker.predecessor);
    put_source(out, marker.source);
    out.extend_from_slice(&marker.sequence.to_be_bytes());
    out.extend_from_slice(&marker.view.to_be_bytes());
}

fn put_closure(out: &mut Vec<u8>, at_us: i64, cursors: &[OwnerCursor]) {
    out.extend_from_slice(&at_us.to_be_bytes());
    out.push(cursors.len() as u8);
    for cursor in cursors {
        put_stream(out, &cursor.stream);
        out.extend_from_slice(&cursor.owner.0.to_be_bytes());
        out.extend_from_slice(&cursor.generation.to_be_bytes());
    }
}

fn put_short(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(u8::try_from(bytes.len()).expect("validated stream endpoint or scope name"));
    out.extend_from_slice(bytes);
}

fn put_source(out: &mut Vec<u8>, source: SourceIncarnation) {
    out.extend_from_slice(&source.keeper.0.to_be_bytes());
    out.extend_from_slice(&source.incarnation.to_be_bytes());
}

fn put_checkpoint(out: &mut Vec<u8>, checkpoint: &OwnerCheckpoint) {
    out.extend_from_slice(&checkpoint.position.owner.0.to_be_bytes());
    out.extend_from_slice(&checkpoint.position.generation.to_be_bytes());
    out.extend_from_slice(&checkpoint.position.seq.to_be_bytes());
    out.push(u8::from(checkpoint.previous.is_some()));
    if let Some(previous) = checkpoint.previous {
        out.extend_from_slice(&previous.to_be_bytes());
    }
    put_marks(out, &checkpoint.changes);
}

fn put_marks(out: &mut Vec<u8>, marks: &BTreeMap<SourceIncarnation, u64>) {
    for (&source, &seq) in marks {
        put_source(out, source);
        out.extend_from_slice(&seq.to_be_bytes());
    }
}

fn put_advance(out: &mut Vec<u8>, advance: &SourceAdvance) {
    put_source(out, advance.source);
    out.extend_from_slice(&advance.src_seq.to_be_bytes());
    out.extend_from_slice(&advance.accepted_at_us.to_be_bytes());
    out.extend_from_slice(&advance.evidence.sequence.to_be_bytes());
    advance.evidence.seal.put(out);
    out.extend_from_slice(&advance.evidence.genesis.bytes());
}

fn put_checkpoint_floor(out: &mut Vec<u8>, owner: KeeperId, generation: u128, floor: u64) {
    out.extend_from_slice(&owner.0.to_be_bytes());
    out.extend_from_slice(&generation.to_be_bytes());
    out.extend_from_slice(&floor.to_be_bytes());
}

fn put_time(out: &mut Vec<u8>, time: Option<i64>) {
    out.push(u8::from(time.is_some()));
    if let Some(time) = time {
        out.extend_from_slice(&time.to_be_bytes());
    }
}

pub(super) fn encode_image_head(head: &OwnerImageHead) -> Vec<u8> {
    let mut out = head.high.to_be_bytes().to_vec();
    out.extend_from_slice(&head.retired_floor.to_be_bytes());
    put_time(&mut out, head.checkpoint_at_us);
    out.extend_from_slice(&head.replay_floor.to_be_bytes());
    out
}

pub(super) fn decode_image_head(bytes: &[u8]) -> Option<OwnerImageHead> {
    let mut input = Reader(bytes);
    let head = OwnerImageHead {
        high: input.seq()?, retired_floor: input.seq()?, checkpoint_at_us: input.optional_time()?, replay_floor: input.seq()?,
    };
    input.0.is_empty().then_some(head)
}

pub(super) fn encode_image(image: &OwnerImage) -> Vec<u8> {
    let mut out = Vec::new();
    match image {
        OwnerImage::ReplayFloor { id, sequence } => {
            out.push(9);
            put_source(&mut out, *id);
            out.extend_from_slice(&sequence.to_be_bytes());
        }
        OwnerImage::ReplayRecord(record) => {
            out.push(10);
            out.extend_from_slice(&record.owner_seq.to_be_bytes());
            put_source(&mut out, record.point.source);
            out.extend_from_slice(&record.point.sequence.to_be_bytes());
            if let Some(after) = record.gap_after {
                out.push(1);
                out.extend_from_slice(&after.to_be_bytes());
            } else if let Some(change) = &record.change {
                out.push(2);
                put_short(&mut out, change.feed_key.as_bytes());
                out.extend_from_slice(&change.db.0.to_be_bytes());
                out.extend_from_slice(&change.segment.0.to_be_bytes());
                out.extend_from_slice(&change.committed.0.to_be_bytes());
            } else {
                out.push(0);
            }
        }
        OwnerImage::PriorWatermark { source, view, at_us } => {
            out.push(8);
            put_source(&mut out, *source);
            out.extend_from_slice(&view.to_be_bytes());
            out.extend_from_slice(&at_us.to_be_bytes());
        }

        OwnerImage::Marker { marker, routed_at } => {
            out.push(6);
            put_marker(&mut out, marker);
            out.extend_from_slice(&routed_at.to_be_bytes());
        }
        OwnerImage::Closed { at_us, cursors } => {
            out.push(7);
            put_closure(&mut out, *at_us, cursors);
        }

        OwnerImage::Source { id, backfill_floor, backfill_through, high, retired_floor, watermark, view } => {
            out.push(1);
            put_source(&mut out, *id);
            for seq in [backfill_floor, backfill_through, high, retired_floor] {
                out.extend_from_slice(&seq.to_be_bytes());
            }
            put_time(&mut out, *watermark);
            out.extend_from_slice(&view.to_be_bytes());
        }
        OwnerImage::Shard { key, last_at, owner_floor, source_floors } => {
            out.push(2);
            put_short(&mut out, key.as_bytes());
            out.extend_from_slice(&last_at.to_be_bytes());
            out.extend_from_slice(&owner_floor.to_be_bytes());
            put_marks(&mut out, source_floors);
        }
        OwnerImage::Entry { retained_at, entry } => {
            out.push(3);
            out.extend_from_slice(&retained_at.to_be_bytes());
            out.extend_from_slice(&entry.seq.to_be_bytes());
            put_advance(&mut out, &entry.advance);
        }
        OwnerImage::CheckpointFloor { owner, generation, floor } => {
            out.push(5);
            put_checkpoint_floor(&mut out, *owner, *generation, *floor);
        }
        OwnerImage::Checkpoint { retained_at, checkpoint } => {
            out.push(4);
            out.extend_from_slice(&retained_at.to_be_bytes());
            put_checkpoint(&mut out, checkpoint);
        }
    }
    out
}

pub(super) fn decode_image(bytes: &[u8], stream: &AdvanceStream) -> Option<OwnerImage> {
    let mut input = Reader(bytes);
    let image = match input.take::<1>()?[0] {
        1 => OwnerImage::Source {
            id: input.source()?, backfill_floor: input.seq()?, backfill_through: input.seq()?,
            high: input.seq()?, retired_floor: input.seq()?, watermark: input.optional_time()?, view: input.seq()?,
        },
        2 => OwnerImage::Shard {
            key: input.key()?, last_at: i64::from_be_bytes(input.take()?), owner_floor: input.seq()?,
            source_floors: input.marks()?,
        },
        3 => OwnerImage::Entry {
            retained_at: i64::from_be_bytes(input.take()?),
            entry: OwnerAdvance { seq: input.seq()?, advance: input.advance()? },
        },
        5 => OwnerImage::CheckpointFloor { owner: KeeperId(u128::from_be_bytes(input.take()?)), generation: u128::from_be_bytes(input.take()?), floor: input.seq()? },
        4 => OwnerImage::Checkpoint { retained_at: i64::from_be_bytes(input.take()?), checkpoint: input.checkpoint(stream)? },
        6 => OwnerImage::Marker { marker: input.marker(stream)?, routed_at: input.seq()? },
        7 => {
            let (at_us, cursors) = input.closure(stream)?;
            OwnerImage::Closed { at_us, cursors }
        }
        9 => OwnerImage::ReplayFloor { id: input.source()?, sequence: input.seq()? },
        10 => {
            let owner_seq = input.seq()?;
            let point = AdvanceReplayPoint { source: input.source()?, sequence: input.seq()? };
            let (gap_after, change) = match input.take::<1>()?[0] {
                0 => (None, None),
                1 => (Some(input.seq()?), None),
                2 => (None, Some(AdvanceReplayChange {
                    point, feed_key: input.key()?, db: DbId(u128::from_be_bytes(input.take()?)),
                    segment: SegmentId(u128::from_be_bytes(input.take()?)), committed: Lsn(input.seq()?),
                })),
                _ => return None,
            };
            OwnerImage::ReplayRecord(ReplayRecord { owner_seq, point, gap_after, change })
        }
        8 => OwnerImage::PriorWatermark { source: input.source()?, view: input.seq()?, at_us: i64::from_be_bytes(input.take()?) },
        _ => return None,
    };
    input.0.is_empty().then_some(image)
}

impl Record {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Marker { marker, routed_at } => {
                out.push(8);
                put_marker(&mut out, marker);
                out.extend_from_slice(&routed_at.to_be_bytes());
            }
            Self::Closed { at_us, cursors } => {
                out.push(9);
                put_closure(&mut out, *at_us, cursors);
            }

            Self::Backfill { source, floor, through } => {
                out.push(1);
                put_source(&mut out, *source);
                out.extend_from_slice(&floor.to_be_bytes());
                out.extend_from_slice(&through.to_be_bytes());
            }
            Self::Accepted { seq, advance } => {
                out.push(2);
                out.extend_from_slice(&seq.to_be_bytes());
                put_advance(&mut out, advance);
            }
            Self::Watermark { source, through, at_us, view } => {
                out.push(3);
                put_source(&mut out, *source);
                out.extend_from_slice(&through.to_be_bytes());
                out.extend_from_slice(&at_us.to_be_bytes());
                out.extend_from_slice(&view.to_be_bytes());
            }
            Self::Checkpoint { at_us, checkpoint } => {
                out.push(4);
                out.extend_from_slice(&at_us.to_be_bytes());
                put_checkpoint(&mut out, checkpoint);
            }
            Self::Replica { at_us, checkpoint } => {
                out.push(5);
                out.extend_from_slice(&at_us.to_be_bytes());
                put_checkpoint(&mut out, checkpoint);
            }
            Self::CheckpointFloor { owner, generation, floor } => {
                out.push(7);
                put_checkpoint_floor(&mut out, *owner, *generation, *floor);
            }
            Self::Prune { now_us, keys } => {
                out.push(6);
                out.extend_from_slice(&now_us.to_be_bytes());
                out.extend_from_slice(&keys.to_be_bytes());
            }
        }
        out
    }

    pub(super) fn decode(bytes: &[u8], stream: &AdvanceStream) -> Option<Self> {
        let mut input = Reader(bytes);
        let record = match input.take::<1>()?[0] {
            1 => Self::Backfill {
                source: input.source()?,
                floor: input.seq()?,
                through: input.seq()?,
            },
            2 => Self::Accepted { seq: input.seq()?, advance: input.advance()? },
            3 => Self::Watermark {
                source: input.source()?,
                through: input.seq()?,
                at_us: i64::from_be_bytes(input.take()?), view: input.seq()?,
            },
            4 => Self::Checkpoint {
                at_us: i64::from_be_bytes(input.take()?),
                checkpoint: input.checkpoint(stream)?,
            },
            5 => Self::Replica { at_us: i64::from_be_bytes(input.take()?), checkpoint: input.checkpoint(stream)? },
            7 => Self::CheckpointFloor { owner: KeeperId(u128::from_be_bytes(input.take()?)), generation: u128::from_be_bytes(input.take()?), floor: input.seq()? },
            6 => Self::Prune {
                now_us: i64::from_be_bytes(input.take()?),
                keys: u32::from_be_bytes(input.take()?),
            },
            8 => Self::Marker { marker: input.marker(stream)?, routed_at: input.seq()? },
            9 => {
                let (at_us, cursors) = input.closure(stream)?;
                Self::Closed { at_us, cursors }
            }
            _ => return None,
        };
        input.0.is_empty().then_some(record)
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (found, rest) = self.0.split_at_checked(N)?;
        self.0 = rest;
        found.try_into().ok()
    }

    fn seq(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take()?))
    }

    fn optional_time(&mut self) -> Option<Option<i64>> {
        match self.take::<1>()?[0] {
            0 => Some(None),
            1 => Some(Some(i64::from_be_bytes(self.take()?))),
            _ => None,
        }
    }

    fn range_stream(&mut self, base: &AdvanceStream) -> Option<AdvanceStream> {
        let start = self.key()?;
        let end = match self.take::<1>()?[0] { 0 => None, 1 => Some(self.key()?), _ => return None };
        let birth = self.seq()?;
        let stream = AdvanceStream { scope: base.scope.clone(), range: FeedKeyRange { start, end }, birth };
        stream.valid().then_some(stream)
    }

    fn marker(&mut self, base: &AdvanceStream) -> Option<SourceMarker> {
        Some(SourceMarker { predecessor: self.range_stream(base)?, source: self.source()?, sequence: self.seq()?, view: self.seq()? })
    }

    fn closure(&mut self, base: &AdvanceStream) -> Option<(i64, Vec<OwnerCursor>)> {
        let at_us = i64::from_be_bytes(self.take()?);
        let count = self.take::<1>()?[0];
        if !(1..=2).contains(&count) { return None; }
        let cursors = (0..count).map(|_| Some(OwnerCursor {
            stream: self.range_stream(base)?,
            owner: KeeperId(u128::from_be_bytes(self.take()?)),
            generation: u128::from_be_bytes(self.take()?),
            seq: 0,
        })).collect::<Option<_>>()?;
        Some((at_us, cursors))
    }

    fn key(&mut self) -> Option<FeedKey> {
        let len = usize::from(self.take::<1>()?[0]);
        let (bytes, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        FeedKey::new(bytes.to_vec())
    }

    fn marks(&mut self) -> Option<BTreeMap<SourceIncarnation, u64>> {
        let mut marks = BTreeMap::new();
        while !self.0.is_empty() {
            let source = self.source()?;
            if marks.last_key_value().is_some_and(|(&last, _)| last >= source) {
                return None;
            }
            marks.insert(source, self.seq()?);
        }
        Some(marks)
    }

    fn source(&mut self) -> Option<SourceIncarnation> {
        Some(SourceIncarnation {
            keeper: KeeperId(u128::from_be_bytes(self.take()?)),
            incarnation: u128::from_be_bytes(self.take()?),
        })
    }

    fn advance(&mut self) -> Option<SourceAdvance> {
        let source = self.source()?;
        let src_seq = self.seq()?;
        let accepted_at_us = i64::from_be_bytes(self.take()?);
        let sequence = self.seq()?;
        let seal = BatchSeal::decode(&self.take::<BATCH_SEAL_BYTES>()?)?;
        let genesis = Arc::new(SegmentGenesis::decode(std::mem::take(&mut self.0))?);
        Some(SourceAdvance {
            source, src_seq, accepted_at_us,
            evidence: SealAdvance {
                sequence, segment: genesis.id(), db: genesis.db.clone(), feed_key: genesis.feed_key.clone(),
                seal, genesis,
            },
        })
    }

    fn checkpoint(&mut self, stream: &AdvanceStream) -> Option<OwnerCheckpoint> {
        let owner = KeeperId(u128::from_be_bytes(self.take()?));
        let generation = u128::from_be_bytes(self.take()?);
        let seq = self.seq()?;
        let previous = match self.take::<1>()?[0] {
            0 => None,
            1 => Some(self.seq()?),
            _ => return None,
        };
        let changes = self.marks()?;
        Some(OwnerCheckpoint {
            position: OwnerCursor { owner, generation, seq, stream: stream.clone() },
            previous, changes,
        })
    }
}
