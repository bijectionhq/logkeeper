use std::sync::Arc;

use logkeeper_contract::{BatchSeal, SegmentGenesis, SegmentId};
use logkeeper_proto::{Event, SegRefusal, seal_verifies, wire};

use crate::advances::{AdvanceFeed, advance_seal};
use crate::core::Segments;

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
    Advance { event: Event, genesis: Arc<SegmentGenesis> },
    Note { id: SegmentId, seal: BatchSeal },
    Forget { id: SegmentId, issued_ms: u64 },
}

impl Change {
    pub(super) fn from_event(event: Event, segments: &Segments) -> Self {
        match segments.event_advance(&event) {
            Some((_, genesis, _)) => Self::Advance { event, genesis },
            None => Self::Segment(event),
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

    pub(super) fn apply(self, state: &mut Published, now_ms: u64, replay: Replay) -> Result<(), SegRefusal> {
        let Published { segments, advances } = state;
        let apply_slot = replay == Replay::All;
        if !apply_slot
            && let Self::Segment(event) | Self::Advance { event, .. } = &self
        {
            check_covered_frame(event)?;
        }
        match self {
            Self::Advance { event, genesis } => {
                let (segment, seal) = advance_seal(&event).expect("advance event payload");
                if apply_slot {
                    segments.replay(event, now_ms)?;
                } else if !seal_verifies(&genesis, segment, &seal) {
                    return Err(SegRefusal::Forged);
                }
                advances.record(segment, genesis, seal);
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
            Self::Segment(event) => wire::encode_event(event),
            Self::Advance { event, genesis } => {
                let event = wire::encode_event(event);
                let mut bytes = vec![3];
                bytes.extend_from_slice(&u32::try_from(event.len()).expect("event length").to_be_bytes());
                bytes.extend_from_slice(&event);
                bytes.extend_from_slice(&genesis.bytes());
                bytes
            }
            Self::Note { id, seal } => {
                let mut bytes = vec![1];
                bytes.extend_from_slice(&id.0.to_be_bytes());
                seal.put(&mut bytes);
                bytes
            }
            Self::Forget { id, issued_ms } => {
                let mut bytes = vec![2];
                bytes.extend_from_slice(&id.0.to_be_bytes());
                bytes.extend_from_slice(&issued_ms.to_be_bytes());
                bytes
            }
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        let (&kind, body) = bytes.split_first()?;
        match kind {
            1 | 2 => {
                let (id, rest) = body.split_at_checked(16)?;
                let id = SegmentId(u128::from_be_bytes(id.try_into().ok()?));
                if kind == 1 {
                    Some(Self::Note { id, seal: BatchSeal::decode(rest)? })
                } else {
                    Some(Self::Forget { id, issued_ms: u64::from_be_bytes(rest.try_into().ok()?) })
                }
            }
            3 => {
                let (len, rest) = body.split_at_checked(4)?;
                let (event, genesis) = rest.split_at_checked(u32::from_be_bytes(len.try_into().ok()?) as usize)?;
                let event = wire::decode_event(event)?;
                let (segment, _) = advance_seal(&event)?;
                let genesis = SegmentGenesis::decode(genesis)?;
                (genesis.id() == segment && genesis.well_formed())
                    .then(|| Self::Advance { event, genesis: Arc::new(genesis) })
            }
            _ => wire::decode_event(bytes)
                .filter(|event| !matches!(event, Event::SealNoted { .. }))
                .map(Self::Segment),
        }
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
