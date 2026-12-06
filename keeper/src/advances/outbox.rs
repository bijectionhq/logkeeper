use std::io;

use logkeeper_contract::{AdvanceStream, KeeperId, MAX_ADVANCES, SealAdvance};

use super::{AdvanceFeed, RetainedAdvance};

/// A position in one keeper's retained WAL observations for a stream range.
/// Offsets are scoped WAL order and can be sparse inside the range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxPosition {
    pub source: KeeperId,
    pub incarnation: u128,
    pub stream: AdvanceStream,
    pub offset: u64,
}

/// An original, signed observation that passed the keeper's WAL sync.
#[derive(Debug, PartialEq, Eq)]
pub struct OutboxAdvance {
    pub accepted_at_us: i64,
    pub evidence: SealAdvance,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OutboxRead {
    Page { entries: Vec<OutboxAdvance>, next: OutboxPosition },
    /// There is no complete retained prefix from the requested position.
    Gap { floor: OutboxPosition },
}

pub(crate) struct OutboxSelection(Selection);

enum Selection {
    Page { entries: Vec<RetainedAdvance>, next: OutboxPosition },
    Gap { floor: OutboxPosition },
}

impl OutboxSelection {
    pub(crate) fn load(self) -> io::Result<OutboxRead> {
        match self.0 {
            Selection::Gap { floor } => Ok(OutboxRead::Gap { floor }),
            Selection::Page { entries, next } => {
                let entries = entries.into_iter().map(|entry| {
                    let accepted_at_us = entry.meta.accepted_at_us;
                    Ok(OutboxAdvance { accepted_at_us, evidence: entry.load()? })
                }).collect::<io::Result<_>>()?;
                Ok(OutboxRead::Page { entries, next })
            }
        }
    }
}

impl AdvanceFeed {
    pub(crate) fn select_outbox(
        &self, source: KeeperId, stream: &AdvanceStream, after: Option<&OutboxPosition>, limit: usize,
    ) -> io::Result<OutboxSelection> {
        if !stream.range.valid() || stream.scope.pool.is_reserved()
            || after.is_some_and(|position| position.stream != *stream || position.source != source)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid advance outbox range or source"));
        }

        let state = self.scopes.get(&stream.scope);
        let floor = state.map_or(0, |state| state.floor(&stream.range));
        let high = state.map_or(0, |state| state.high);
        let offset = after.map_or(0, |position| position.offset);
        let position = |offset| OutboxPosition {
            source, incarnation: self.generation, stream: stream.clone(), offset,
        };
        if offset < floor || offset > high
            || after.is_some_and(|position| position.incarnation != self.generation)
        {
            return Ok(OutboxSelection(Selection::Gap { floor: position(floor) }));
        }

        let entries = state.map_or_else(|| Ok(Vec::new()), |state| {
            state.select(&stream.range, offset, limit.min(MAX_ADVANCES as usize))
        })?;
        let next = entries.last().map_or(if limit == 0 { offset } else { high }, |entry| entry.meta.sequence);
        Ok(OutboxSelection(Selection::Page { entries, next: position(next) }))
    }
}
