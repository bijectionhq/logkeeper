use logkeeper_contract::{BatchSeal, SegmentId};
use logkeeper_proto::{Event, wire};

use crate::core::Segments;

#[derive(Debug)]
pub(super) enum Change {
    Segment(Event),
    Note { id: SegmentId, seal: BatchSeal },
    Forget { id: SegmentId, issued_ms: u64 },
}

impl Change {
    pub(super) fn id(&self) -> SegmentId {
        match self {
            Self::Segment(Event::Created { genesis }) => genesis.id(),
            Self::Segment(
                Event::Accepted { segment, .. }
                | Event::Fenced { segment }
                | Event::Trimmed { segment, .. }
                | Event::Dropped { segment },
            ) => *segment,
            Self::Note { id, .. } | Self::Forget { id, .. } => *id,
        }
    }

    pub(super) fn apply(self, segments: &mut Segments, now_ms: u64) {
        match self {
            Self::Segment(event) => segments.replay(event, now_ms),
            Self::Note { id, seal } => segments.restore_note(id, &seal),
            Self::Forget { id, issued_ms } => segments.forget(id, issued_ms),
        }
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        match self {
            Self::Segment(event) => wire::encode_event(event),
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
            _ => wire::decode_event(bytes).map(Self::Segment),
        }
    }
}
