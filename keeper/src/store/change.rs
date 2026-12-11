use std::collections::HashMap;
use std::sync::Arc;

use logkeeper_contract::{BatchSeal, Scope, SegmentGenesis, SegmentId};
use logkeeper_proto::{Event, SegRefusal, seal_verifies, wire};

use crate::advances::{AdvanceFeed, ShardKey, advance_seal, scope_of};
use crate::core::Segments;

const SEGMENT: u8 = 0;
const LEGACY_NOTE_OR_SEGMENT: u8 = 1;
const FORGET: u8 = 2;
const ADVANCE: u8 = 3;
const NOTE: u8 = 4;

/// Segment slots and their feed share one durable publication boundary.
pub(super) struct Published {
    pub(super) segments: Segments,
    pub(super) advances: AdvanceFeed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Replay {
    All,
    SlotCovered,
}

#[derive(Debug)]
pub(super) enum Change {
    Segment(Event),
    /// An advancing event and its genesis, committed in the same WAL frame.
    /// The event carries the signed seal, even if its slot image is newer
    /// than the manifest or now holds only a tombstone.
    Advance { event: Event, genesis: Arc<SegmentGenesis>, sequence: u64, at_us: i64 },
    Note { id: SegmentId, seal: BatchSeal },
    Forget { id: SegmentId, issued_ms: u64 },
}

impl Change {
    pub(super) fn from_event(
        event: Event, segments: &Segments, high: &mut HashMap<Scope, u64>, at_us: i64,
    ) -> Self {
        if let Some((_, genesis, _)) = segments.event_advance(&event) {
            let sequence = high.entry(scope_of(&genesis)).or_default();
            *sequence = sequence.checked_add(1).expect("advance sequence exhausted");
            Self::Advance { event, genesis, sequence: *sequence, at_us }
        } else {
            Self::Segment(event)
        }
    }

    pub(super) fn advance_shard(&self) -> Option<ShardKey> {
        match self {
            Self::Advance { genesis, .. } => Some((scope_of(genesis), genesis.feed_key.clone())),
            _ => None,
        }
    }

    pub(super) fn id(&self) -> SegmentId {
        match self {
            Self::Segment(event) | Self::Advance { event, .. } => match event {
                Event::Created { genesis } => genesis.id(),
                Event::Accepted { segment, .. }
                | Event::Fenced { segment }
                | Event::Trimmed { segment, .. }
                | Event::Dropped { segment }
                | Event::SealNoted { segment, .. } => *segment,
            },
            Self::Note { id, .. } | Self::Forget { id, .. } => *id,
        }
    }

    pub(super) fn apply(
        self, state: &mut Published, now_ms: u64, replay: Replay, advance_covered: bool,
    ) -> Result<(), SegRefusal> {
        let Published { segments, advances } = state;
        let apply_slot = replay == Replay::All;
        if !apply_slot
            && let Self::Segment(event) | Self::Advance { event, .. } = &self
        {
            check_covered_frame(event)?;
        }
        match self {
            Self::Advance { event, genesis, sequence, at_us } => {
                let (segment, seal) = advance_seal(&event).expect("advance event payload");
                if apply_slot {
                    segments.replay(event, now_ms)?;
                } else if !seal_verifies(&genesis, segment, &seal) {
                    return Err(SegRefusal::Forged);
                }
                if !advance_covered && !advances.record_at(sequence, segment, genesis, seal, at_us) {
                    return Err(SegRefusal::Malformed);
                }
            }
            Self::Segment(event) if apply_slot => segments.replay(event, now_ms)?,
            Self::Note { id, seal } if apply_slot => segments.restore_note(id, &seal)?,
            Self::Forget { id, issued_ms } if apply_slot => segments.forget(id, issued_ms),
            // The global floor outlives slot images already reflecting the removal.
            Self::Forget { issued_ms, .. } => segments.restore_genesis_floor(issued_ms),
            _ => {}
        }
        Ok(())
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        match self {
            Self::Segment(event) => {
                let mut bytes = vec![SEGMENT];
                bytes.extend(wire::encode_event(event));
                bytes
            }
            Self::Advance { event, genesis, sequence, at_us } => {
                let event = wire::encode_event(event);
                let mut bytes = vec![ADVANCE];
                bytes.extend_from_slice(&sequence.to_be_bytes());
                bytes.extend_from_slice(&at_us.to_be_bytes());
                bytes.extend_from_slice(&u32::try_from(event.len()).expect("event length").to_be_bytes());
                bytes.extend_from_slice(&event);
                bytes.extend_from_slice(&genesis.bytes());
                bytes
            }
            Self::Note { id, seal } => {
                let mut bytes = vec![NOTE];
                bytes.extend_from_slice(&id.0.to_be_bytes());
                seal.put(&mut bytes);
                bytes
            }
            Self::Forget { id, issued_ms } => {
                let mut bytes = vec![FORGET];
                bytes.extend_from_slice(&id.0.to_be_bytes());
                bytes.extend_from_slice(&issued_ms.to_be_bytes());
                bytes
            }
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        let (&kind, body) = bytes.split_first()?;
        match kind {
            SEGMENT => Self::decode_segment(body),
            NOTE => Self::decode_note(body),
            LEGACY_NOTE_OR_SEGMENT => {
                // Earlier writers used one byte for both the event codec
                // version and the Note discriminator. Read an old frame
                // only when exactly one complete interpretation is valid.
                match (Self::decode_segment(bytes), Self::decode_note(body)) {
                    (Some(event), None) => Some(event),
                    (None, Some(note)) => Some(note),
                    _ => None,
                }
            }
            FORGET => {
                let (id, rest) = body.split_at_checked(16)?;
                let id = SegmentId(u128::from_be_bytes(id.try_into().ok()?));
                Some(Self::Forget { id, issued_ms: u64::from_be_bytes(rest.try_into().ok()?) })
            }
            ADVANCE => {
                let (fixed, rest) = body.split_at_checked(20)?;
                let sequence = u64::from_be_bytes(fixed[..8].try_into().ok()?);
                let at_us = i64::from_be_bytes(fixed[8..16].try_into().ok()?);
                let len = &fixed[16..];
                let (event, genesis) = rest.split_at_checked(u32::from_be_bytes(len.try_into().ok()?) as usize)?;
                let event = wire::decode_event(event)?;
                let (segment, _) = advance_seal(&event)?;
                let genesis = SegmentGenesis::decode(genesis)?;
                (sequence != 0 && genesis.id() == segment && genesis.well_formed()).then(|| {
                    Self::Advance { event, genesis: Arc::new(genesis), sequence, at_us }
                })
            }
            _ => None,
        }
    }

    fn decode_segment(bytes: &[u8]) -> Option<Self> {
        wire::decode_event(bytes)
            .filter(|event| !matches!(event, Event::SealNoted { .. }))
            .map(Self::Segment)
    }

    fn decode_note(body: &[u8]) -> Option<Self> {
        let (id, rest) = body.split_first_chunk::<16>()?;
        Some(Self::Note { id: SegmentId(u128::from_be_bytes(*id)), seal: BatchSeal::decode(rest)? })
    }
}

// A slot image can be ahead of the global WAL cut. Those frames still
// replay for the advance feed, so check every complete batch in the frame
// before publishing an advance. The slot image checks its own full spans.
fn check_covered_frame(event: &Event) -> Result<(), SegRefusal> {
    let Event::Accepted { at, records, seals, .. } = event else {
        return Ok(());
    };
    for seal in seals {
        let start = seal.previous_last.0.checked_add(1)
            .and_then(|first| first.checked_sub(at.0))
            .and_then(|offset| usize::try_from(offset).ok());
        let end = seal.last.0.checked_sub(at.0)
            .and_then(|offset| usize::try_from(offset).ok());
        if let (Some(start), Some(end)) = (start, end)
            && let Some(batch) = records.get(start..=end)
            && !seal.matches_plain_commits(batch.iter().map(|record| record.plain_commit))
        {
            return Err(SegRefusal::PlainRootMismatch { seal: *seal });
        }
    }
    Ok(())
}
