use std::collections::BTreeMap;
use std::sync::Arc;

use logkeeper_contract::{AdvanceStream, BATCH_SEAL_BYTES, BatchSeal, KeeperId, SealAdvance, SegmentGenesis};

use crate::{OwnerCheckpoint, OwnerCursor, SourceAdvance, SourceIncarnation};

pub(super) enum Record {
    Backfill { source: SourceIncarnation, floor: u64, through: u64 },
    Accepted { seq: u64, advance: SourceAdvance },
    Watermark { source: SourceIncarnation, through: u64, at_us: i64 },
    Checkpoint { at_us: i64, checkpoint: OwnerCheckpoint },
    Replica(OwnerCheckpoint),
    Prune { now_us: i64, keys: u32 },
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
    out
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
    for (&source, &seq) in &checkpoint.changes {
        put_source(out, source);
        out.extend_from_slice(&seq.to_be_bytes());
    }
}

impl Record {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Backfill { source, floor, through } => {
                out.push(1);
                put_source(&mut out, *source);
                out.extend_from_slice(&floor.to_be_bytes());
                out.extend_from_slice(&through.to_be_bytes());
            }
            Self::Accepted { seq, advance } => {
                out.push(2);
                out.extend_from_slice(&seq.to_be_bytes());
                put_source(&mut out, advance.source);
                out.extend_from_slice(&advance.src_seq.to_be_bytes());
                out.extend_from_slice(&advance.accepted_at_us.to_be_bytes());
                out.extend_from_slice(&advance.evidence.sequence.to_be_bytes());
                advance.evidence.seal.put(&mut out);
                out.extend_from_slice(&advance.evidence.genesis.bytes());
            }
            Self::Watermark { source, through, at_us } => {
                out.push(3);
                put_source(&mut out, *source);
                out.extend_from_slice(&through.to_be_bytes());
                out.extend_from_slice(&at_us.to_be_bytes());
            }
            Self::Checkpoint { at_us, checkpoint } => {
                out.push(4);
                out.extend_from_slice(&at_us.to_be_bytes());
                put_checkpoint(&mut out, checkpoint);
            }
            Self::Replica(checkpoint) => {
                out.push(5);
                put_checkpoint(&mut out, checkpoint);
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
                at_us: i64::from_be_bytes(input.take()?),
            },
            4 => Self::Checkpoint {
                at_us: i64::from_be_bytes(input.take()?),
                checkpoint: input.checkpoint(stream)?,
            },
            5 => Self::Replica(input.checkpoint(stream)?),
            6 => Self::Prune {
                now_us: i64::from_be_bytes(input.take()?),
                keys: u32::from_be_bytes(input.take()?),
            },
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
        let mut changes = BTreeMap::new();
        while !self.0.is_empty() {
            let source = self.source()?;
            if changes.last_key_value().is_some_and(|(&last, _)| last >= source) {
                return None;
            }
            changes.insert(source, self.seq()?);
        }
        Some(OwnerCheckpoint {
            position: OwnerCursor { owner, generation, seq, stream: stream.clone() },
            previous, changes,
        })
    }
}
