use crate::{
    Epoch, Identity, JournalError, Lsn, MAX_APPEND_RECORDS, Page, Result, StreamId,
    reference::Limits,
};
use bytes::Bytes;
use std::collections::{HashMap, VecDeque};

#[derive(Debug)]
pub(crate) enum Mutation {
    Create,
    Seal {
        epoch: Epoch,
        identity: Identity,
    },
    /// After [`State::decide`], only the records the batch adds, from `at`.
    Append {
        epoch: Epoch,
        identity: Identity,
        at: Lsn,
        records: Vec<Bytes>,
    },
    Trim {
        epoch: Epoch,
        identity: Identity,
        through: Lsn,
    },
    Delete,
}

impl Mutation {
    pub(crate) fn wakes_readers(&self) -> bool {
        matches!(self, Self::Append { .. } | Self::Trim { .. } | Self::Delete)
    }
}

pub(crate) struct State {
    streams: HashMap<StreamId, Stream>,
    limits: Limits,
}

enum Stream {
    Live(Live),
    Deleted,
}

pub(crate) struct Live {
    sealed: Option<(Epoch, Identity)>,
    pub(crate) floor: Lsn,
    pub(crate) head: Lsn,
    records: VecDeque<(Epoch, Bytes)>,
    bytes: u64,
}

pub(crate) struct Decision {
    pub(crate) position: Lsn,
    pub(crate) changed: bool,
}

impl State {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            streams: HashMap::new(),
            limits,
        }
    }

    pub(crate) fn live(&self, stream: StreamId) -> Result<&Live> {
        match self.streams.get(&stream) {
            Some(Stream::Live(live)) => Ok(live),
            Some(Stream::Deleted) => Err(JournalError::Deleted),
            None => Err(JournalError::NotFound),
        }
    }

    /// Decides `mutation` without applying it. An append that overlaps
    /// retained records becomes the suffix it adds.
    pub(crate) fn decide(&self, stream: StreamId, mutation: &mut Mutation) -> Result<Decision> {
        if matches!(mutation, Mutation::Create) {
            return match self.live(stream) {
                Ok(live) => Ok(Decision {
                    position: live.head,
                    changed: false,
                }),
                Err(JournalError::NotFound) => Ok(Decision {
                    position: Lsn(0),
                    changed: true,
                }),
                Err(error) => Err(error),
            };
        }

        if let Mutation::Append {
            epoch,
            identity,
            at,
            records,
        } = mutation
        {
            return self
                .live(stream)?
                .decide_append(*epoch, identity, at, records, self.limits);
        }
        let live = self.live(stream)?;
        let head = live.head;
        let changed = match &*mutation {
            Mutation::Create => unreachable!(),
            Mutation::Seal { epoch, identity } => match live.sealed.as_ref() {
                Some((current, owner)) if current == epoch && owner == identity => false,
                Some((current, _)) if epoch <= current => {
                    return Err(JournalError::Fenced { current: *current });
                }
                _ => true,
            },
            Mutation::Append { .. } => unreachable!(),
            Mutation::Trim {
                epoch,
                identity,
                through,
            } => {
                live.check_seal(*epoch, identity)?;
                if *through > head {
                    return Err(live.conflict());
                }
                if through.0 == u64::MAX {
                    return Err(JournalError::Unavailable);
                }
                *through >= live.floor
            }
            Mutation::Delete => true,
        };
        Ok(Decision {
            position: head,
            changed,
        })
    }

    // Apply only decisions that changed state, after any required durable write.
    pub(crate) fn apply(&mut self, stream: StreamId, mutation: Mutation) {
        match mutation {
            Mutation::Create => {
                self.streams.insert(
                    stream,
                    Stream::Live(Live {
                        sealed: None,
                        floor: Lsn(1),
                        head: Lsn(0),
                        records: VecDeque::new(),
                        bytes: 0,
                    }),
                );
            }
            Mutation::Delete => {
                self.streams.insert(stream, Stream::Deleted);
            }
            mutation => {
                let Some(Stream::Live(live)) = self.streams.get_mut(&stream) else {
                    unreachable!();
                };
                match mutation {
                    Mutation::Seal { epoch, identity } => live.sealed = Some((epoch, identity)),
                    Mutation::Append { epoch, records, .. } => {
                        for record in records {
                            live.bytes += record.len() as u64;
                            live.records.push_back((epoch, record));
                            live.head = Lsn(live.head.0 + 1);
                        }
                    }
                    Mutation::Trim { through, .. } => {
                        let count = (through.0 - live.floor.0 + 1) as usize;
                        for (_, record) in live.records.drain(..count) {
                            live.bytes -= record.len() as u64;
                        }
                        live.floor = Lsn(through.0 + 1);
                    }
                    Mutation::Create | Mutation::Delete => unreachable!(),
                }
            }
        }
    }
}

impl Live {
    /// Decides a batch append. The batch becomes the suffix it adds beyond
    /// the retained overlap, which must match exactly.
    fn decide_append(
        &self,
        epoch: Epoch,
        identity: &Identity,
        at: &mut Lsn,
        records: &mut Vec<Bytes>,
        limits: Limits,
    ) -> Result<Decision> {
        self.check_seal(epoch, identity)?;
        if records.is_empty() {
            return Err(self.conflict());
        }
        if *at < self.floor {
            return Err(JournalError::Trimmed { floor: self.floor });
        }
        if at.0 > self.head.0.saturating_add(1) {
            return Err(self.conflict());
        }
        let max = limits.max_record_bytes;
        if records.iter().any(|record| record.len() > max) {
            return Err(JournalError::TooLarge { max });
        }
        if records.len() > MAX_APPEND_RECORDS {
            return Err(JournalError::TooLarge {
                max: MAX_APPEND_RECORDS,
            });
        }
        let bytes: u64 = records.iter().map(|record| record.len() as u64).sum();
        if bytes > limits.max_append_bytes as u64 {
            return Err(JournalError::TooLarge {
                max: limits.max_append_bytes,
            });
        }
        let Some(last) = at.0.checked_add(records.len() as u64 - 1) else {
            return Err(self.conflict());
        };
        // The retained overlap must be this batch, under this epoch.
        let retained = (self.head.0 + 1 - at.0).min(records.len() as u64) as usize;
        let offset = (at.0 - self.floor.0) as usize;
        for (index, record) in records[..retained].iter().enumerate() {
            let (record_epoch, committed) = &self.records[offset + index];
            if *record_epoch != epoch || committed != record {
                return Err(self.conflict());
            }
        }
        records.drain(..retained);
        *at = Lsn(at.0 + retained as u64);
        let added: u64 = records.iter().map(|record| record.len() as u64).sum();
        if added > limits.stream_quota_bytes - self.bytes {
            return Err(JournalError::Full { floor: self.floor });
        }
        Ok(Decision {
            position: Lsn(last),
            changed: !records.is_empty(),
        })
    }
    fn check_seal(&self, epoch: Epoch, identity: &Identity) -> Result<()> {
        if self
            .sealed
            .as_ref()
            .is_some_and(|(current, owner)| *current == epoch && owner == identity)
        {
            return Ok(());
        }
        Err(JournalError::Fenced {
            current: self.sealed.as_ref().map_or(Epoch(0), |(epoch, _)| *epoch),
        })
    }

    fn conflict(&self) -> JournalError {
        JournalError::Conflict { head: self.head }
    }

    pub(crate) fn page(&self, from: Lsn, max: usize) -> Page {
        let records = if from > self.head {
            Vec::new()
        } else {
            let offset = (from.0 - self.floor.0) as usize;
            self.records
                .iter()
                .skip(offset)
                .take(max)
                .enumerate()
                .map(|(index, (_, payload))| (Lsn(from.0 + index as u64), payload.clone()))
                .collect()
        };
        Page {
            floor: self.floor,
            records,
            head: self.head,
        }
    }
}
