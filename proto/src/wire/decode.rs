use crate::OwnerHold;
use crate::OwnerMutation;
use crate::{OwnerRefusal, OwnerReply, OwnerRequest};
use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    sync::Arc,
};

use bytes::Bytes;
use logkeeper_contract::{
    AdvanceReplayChange, AdvanceReplayPage, AdvanceReplayPoint, AdvanceRouting, AdvanceStream,
    AdvanceVector, BATCH_SEAL_BYTES, BatchSeal, CellId, DbId, FeedKey, FeedKeyRange,
    IdentitySignature, KeeperId, Lsn, MAX_ADVANCES, MAX_FEED_KEY_BYTES, OwnerAdvance,
    OwnerCheckpoint, OwnerCursor, OwnerPage, OwnerRoute, PlainBatch, PoolId, RangeTraffic, Record,
    Scope, SealAdvance, SegmentGenesis, SegmentId, SignedFenced, SignedWitness, SourceAdvance,
    SourceIncarnation, SourceMarker, Zone,
};

use super::{STORE_VERSION, VERSION};
use crate::segment::{Event, Fencing, MAX_RECORDS, SegRefusal, SegReply, SegRequest, SegState};

/// Most seals one message may carry.
const MAX_SEALS: u32 = MAX_RECORDS;

struct WireReader<'a>(&'a [u8]);

impl<'a> WireReader<'a> {
    fn open(bytes: &'a [u8], version: u8) -> Option<Self> {
        let (&found, rest) = bytes.split_first()?;
        (found == version).then_some(Self(rest))
    }
    fn seal(&mut self) -> Option<BatchSeal> {
        BatchSeal::decode(self.take(BATCH_SEAL_BYTES)?)
    }
    fn seals(&mut self) -> Option<Vec<BatchSeal>> {
        let count = self.u32()?;
        if count > MAX_SEALS {
            return None;
        }
        (0..count).map(|_| self.seal()).collect()
    }
    fn option_seal(&mut self) -> Option<Option<BatchSeal>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.seal()?)),
            _ => None,
        }
    }
    fn digest(&mut self) -> Option<[u8; 32]> {
        self.take(32)?.try_into().ok()
    }
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.take(16)?.try_into().ok()?))
    }
    fn scope(&mut self) -> Option<Scope> {
        Some(Scope {
            cell: CellId::new(self.text()?)?,
            pool: PoolId::new(self.text()?)?,
        })
    }
    fn feed_key(&mut self) -> Option<FeedKey> {
        let len = self.u32()? as usize;
        if len > MAX_FEED_KEY_BYTES {
            return None;
        }
        FeedKey::new(Bytes::copy_from_slice(self.take(len)?))
    }
    fn range(&mut self) -> Option<FeedKeyRange> {
        Some(FeedKeyRange {
            start: self.feed_key()?,
            end: if self.flag()? {
                Some(self.feed_key()?)
            } else {
                None
            },
        })
    }
    fn cursor(&mut self) -> Option<OwnerCursor> {
        Some(OwnerCursor {
            stream: self.stream()?,
            owner: KeeperId(self.u128()?),
            generation: self.u128()?,
            seq: self.u64()?,
        })
    }
    fn stream(&mut self) -> Option<AdvanceStream> {
        let stream = AdvanceStream {
            scope: self.scope()?,
            range: self.range()?,
            birth: self.u64()?,
        };
        (stream.birth != 0).then_some(stream)
    }
    fn incarnation(&mut self) -> Option<SourceIncarnation> {
        Some(SourceIncarnation {
            keeper: KeeperId(self.u128()?),
            incarnation: self.u128()?,
        })
    }
    fn replay_point(&mut self) -> Option<AdvanceReplayPoint> {
        let point = AdvanceReplayPoint {
            source: self.incarnation()?,
            sequence: self.u64()?,
        };
        (point.sequence != 0).then_some(point)
    }
    fn vector(&mut self) -> Option<AdvanceVector> {
        let mut vector = AdvanceVector::new();
        for _ in 0..self.u32()? {
            let point = self.replay_point()?;
            if vector
                .last_key_value()
                .is_some_and(|(&last, _)| last >= point.source)
            {
                return None;
            }
            vector.insert(point.source, point.sequence);
        }
        Some(vector)
    }
    fn optional_position(&mut self) -> Option<Option<u64>> {
        if self.flag()? {
            Some(Some(self.u64()?))
        } else {
            Some(None)
        }
    }
    fn owner_checkpoint(&mut self) -> Option<OwnerCheckpoint> {
        let position = self.cursor()?;
        let previous = if self.flag()? {
            Some(self.u64()?)
        } else {
            None
        };
        let mut changes = BTreeMap::new();
        for _ in 0..self.u32()? {
            let source = self.incarnation()?;
            if changes
                .last_key_value()
                .is_some_and(|(&last, _)| last >= source)
            {
                return None;
            }
            changes.insert(source, self.u64()?);
        }
        Some(OwnerCheckpoint {
            position,
            previous,
            changes,
        })
    }
    fn source_advance(&mut self) -> Option<SourceAdvance> {
        let source = self.incarnation()?;
        let src_seq = self.u64()?;
        let accepted_at_us = self.u64()? as i64;
        let sequence = self.u64()?;
        let segment = self.segment()?;
        let seal = self.seal()?;
        let genesis = Arc::new(self.genesis()?);
        let evidence = SealAdvance {
            sequence,
            segment,
            db: genesis.db.clone(),
            feed_key: genesis.feed_key.clone(),
            seal,
            genesis,
        };
        Some(SourceAdvance {
            source,
            src_seq,
            accepted_at_us,
            evidence,
        })
    }
    fn extension(&mut self) -> Option<()> {
        // Reserved in v1. A future version can interpret this length-delimited field.
        (self.u32()? == 0).then_some(())
    }
    fn owner_page(&mut self) -> Option<OwnerPage> {
        let next = self.cursor()?;
        let complete_through = if self.flag()? {
            Some(self.u64()? as i64)
        } else {
            None
        };
        let count = self.u32()?;
        if count > MAX_ADVANCES {
            return None;
        }
        let mut segments = HashMap::<SegmentId, Arc<SegmentGenesis>>::new();
        let mut entries = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let seq = self.u64()?;
            let source = self.incarnation()?;
            let src_seq = self.u64()?;
            let accepted_at_us = self.u64()? as i64;
            let sequence = self.u64()?;
            let segment = self.segment()?;
            let seal = self.seal()?;
            let genesis = match segments.entry(segment) {
                Entry::Occupied(entry) => Arc::clone(entry.get()),
                Entry::Vacant(entry) => Arc::clone(entry.insert(Arc::new(self.genesis()?))),
            };
            self.extension()?;
            let evidence = SealAdvance {
                sequence,
                segment,
                db: genesis.db.clone(),
                feed_key: genesis.feed_key.clone(),
                seal,
                genesis,
            };
            let advance = SourceAdvance {
                source,
                src_seq,
                accepted_at_us,
                evidence,
            };
            entries.push(OwnerAdvance { seq, advance });
        }
        let successors = self.starts()?;
        self.extension()?;
        Some(OwnerPage {
            entries,
            next,
            complete_through,
            successors,
        })
    }
    fn starts(&mut self) -> Option<Vec<OwnerCursor>> {
        let count = self.u8()?;
        if count > 2 {
            return None;
        }
        (0..count)
            .map(|_| {
                let cursor = self.cursor()?;
                (cursor.seq == 0).then_some(cursor)
            })
            .collect()
    }
    fn lsn(&mut self) -> Option<Lsn> {
        Some(Lsn(self.u64()?))
    }
    fn segment(&mut self) -> Option<SegmentId> {
        Some(SegmentId(self.u128()?))
    }
    fn blob(&mut self) -> Option<Bytes> {
        let len = self.u32()? as usize;
        Some(Bytes::copy_from_slice(self.take(len)?))
    }
    fn genesis(&mut self) -> Option<SegmentGenesis> {
        SegmentGenesis::decode(&self.blob()?)
    }
    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.blob()?.to_vec()).ok()
    }
    fn signature(&mut self) -> Option<IdentitySignature> {
        let (signature, rest) = IdentitySignature::take(self.0)?;
        self.0 = rest;
        Some(signature)
    }
    fn commits(&mut self) -> Option<Vec<[u8; 32]>> {
        let count = self.u32()? as usize;
        if count > logkeeper_contract::MAX_APPEND_RECORDS {
            return None;
        }
        (0..count).map(|_| self.digest()).collect()
    }
    fn record(&mut self) -> Option<Record> {
        let commit = self.digest()?;
        Record::sealed(self.blob()?, commit)
    }
    fn records(&mut self) -> Option<Vec<Record>> {
        let count = self.u32()?;
        if count > MAX_RECORDS {
            return None;
        }
        (0..count).map(|_| self.record()).collect()
    }
    fn state(&mut self) -> Option<SegState> {
        Some(SegState {
            accepted: self.lsn()?,
            commit: self.lsn()?,
            last_masking: self.lsn()?,
            base: self.lsn()?,
            tip: self.option_seal()?,
            signed: self.option_seal()?,
            fencing: match self.u8()? {
                0 => Fencing::Open,
                1 => Fencing::Fenced(None),
                2 => Fencing::Fenced(Some(SignedFenced {
                    keeper: KeeperId(u128::from_be_bytes(self.take(16)?.try_into().ok()?)),
                    accepted: self.lsn()?,
                    chain: self.take(32)?.try_into().ok()?,
                    at_ms: u64::from_be_bytes(self.take(8)?.try_into().ok()?),
                    signature: {
                        let (signature, rest) = IdentitySignature::take(self.0)?;
                        self.0 = rest;
                        signature
                    },
                })),
                _ => return None,
            },
        })
    }
    fn done<T>(self, value: T) -> Option<T> {
        self.0.is_empty().then_some(value)
    }
}

pub fn decode_request(bytes: &[u8]) -> Option<SegRequest> {
    let mut input = WireReader::open(bytes, VERSION)?;
    let request = match input.u8()? {
        1 => SegRequest::Genesis {
            genesis: input.genesis()?,
        },
        2 => SegRequest::Append {
            segment: input.segment()?,
            at: input.lsn()?,
            seal: input.seal()?,
            records: input.records()?,
        },
        3 => SegRequest::Beacon {
            segment: input.segment()?,
            seal: input.seal()?,
        },
        4 => SegRequest::Fence {
            segment: input.segment()?,
        },
        5 => SegRequest::Repair {
            segment: input.segment()?,
            at: input.lsn()?,
            records: input.records()?,
            seals: input.seals()?,
        },
        6 => SegRequest::Query {
            segment: input.segment()?,
        },
        7 => SegRequest::Read {
            segment: input.segment()?,
            from: input.lsn()?,
            max: input.u32()?,
        },
        13 => SegRequest::PlainBatch {
            segment: input.segment()?,
            at: input.lsn()?,
        },
        8 => SegRequest::Describe {
            segment: input.segment()?,
        },
        9 => SegRequest::Trim {
            segment: input.segment()?,
            through: input.lsn()?,
        },
        10 => SegRequest::Drop {
            segment: input.segment()?,
        },
        11 => SegRequest::Witness {
            cell: CellId::new(input.text()?)?,
            nonce: input.digest()?,
        },
        15 => {
            let stream = input.stream()?;
            let view = input.u64()?;
            let cursor = if input.flag()? {
                Some(input.cursor()?)
            } else {
                None
            };
            let interval = input.range()?;
            let limit = input.u32()?;
            let delivered = if input.flag()? {
                Some(input.vector()?)
            } else {
                None
            };
            if delivered.is_some() && cursor.is_none() {
                return None;
            }
            SegRequest::Owner(OwnerRequest::Read {
                stream,
                epoch: view,
                cursor,
                delivered,
                interval,
                limit,
            })
        }
        17 => {
            let scope = input.scope()?;
            let interval = input.range()?;
            let count = input.u32()? as usize;
            if count > input.0.len() / 21 {
                return None;
            }
            let held = (0..count).map(|_| input.stream()).collect::<Option<_>>()?;
            SegRequest::Owner(OwnerRequest::Routes {
                scope,
                interval,
                held,
            })
        }
        18 => SegRequest::Owner(OwnerRequest::ReplayCursor {
            cursor: input.cursor()?,
        }),
        19 => SegRequest::Owner(OwnerRequest::Replay {
            stream: input.stream()?,
            epoch: input.u64()?,
            interval: input.range()?,
            after: input.vector()?,
            through: input.vector()?,
            point: if input.flag()? {
                Some(input.replay_point()?)
            } else {
                None
            },
            limit: input.u32()?,
        }),
        16 => SegRequest::Owner(OwnerRequest::Tail {
            stream: input.stream()?,
            epoch: input.u64()?,
            hold: if input.flag()? {
                Some(OwnerHold {
                    generation: input.u128()?,
                    seq: input.u64()?,
                    bound_ms: input.u32()?,
                })
            } else {
                None
            },
        }),
        14 => SegRequest::Owner(OwnerRequest::Apply {
            stream: input.stream()?,
            epoch: input.u64()?,
            mutation: match input.u8()? {
                1 => OwnerMutation::Backfill {
                    source: input.incarnation()?,
                    floor: input.u64()?,
                    through: input.u64()?,
                },
                2 => OwnerMutation::Forward(input.source_advance()?),
                3 => OwnerMutation::Watermark {
                    source: input.incarnation()?,
                    through: input.u64()?,
                    at_us: input.u64()? as i64,
                },
                4 => OwnerMutation::Replicate {
                    checkpoint: input.owner_checkpoint()?,
                    retired_before: input.optional_position()?,
                },
                5 => OwnerMutation::Relay {
                    predecessor: input.u64()?,
                    checkpoint: input.owner_checkpoint()?,
                    retired_before: input.optional_position()?,
                },
                6 => OwnerMutation::Boundary(SourceMarker {
                    predecessor: input.stream()?,
                    source: input.incarnation()?,
                    sequence: input.u64()?,
                    view: input.u64()?,
                }),
                7 => OwnerMutation::Starts {
                    transition: input.u64()?,
                    cursors: input.starts()?,
                },
                8 => OwnerMutation::Origin,
                9 => OwnerMutation::Load,
                10 => OwnerMutation::Catchup {
                    generation: input.u128()?,
                },
                _ => return None,
            },
        }),
        _ => return None,
    };
    input.done(request)
}

fn decode_refusal(input: &mut WireReader<'_>) -> Option<SegRefusal> {
    Some(match input.u8()? {
        1 => SegRefusal::Fenced,
        2 => SegRefusal::NotWriter,
        3 => SegRefusal::NotSilent {
            remaining_ms: input.u64()?,
        },
        4 => SegRefusal::NotInScope,
        5 => SegRefusal::NotMember,
        6 => SegRefusal::Malformed,
        7 => SegRefusal::FormatUnsupported,
        8 => SegRefusal::Gap {
            accepted: input.lsn()?,
        },
        9 => SegRefusal::Conflict { at: input.lsn()? },
        10 => SegRefusal::NotFenced,
        11 => SegRefusal::Full,
        12 => SegRefusal::NotFound,
        13 => SegRefusal::Trimmed { base: input.lsn()? },
        14 => SegRefusal::Forged,
        15 => SegRefusal::Expired,
        16 => SegRefusal::ClockAhead,
        17 => SegRefusal::Draining,
        18 => SegRefusal::Equivocated {
            held: input.option_seal()?,
        },
        20 => SegRefusal::PlainRootMismatch {
            seal: input.seal()?,
        },
        21 => SegRefusal::Owner(OwnerRefusal::CursorExpired {
            floor: input.cursor()?,
        }),
        22 => SegRefusal::Busy,
        23 => SegRefusal::PeerExpired,
        24 => SegRefusal::Stopping,
        _ => return None,
    })
}

pub fn decode_reply(bytes: &[u8]) -> Option<SegReply> {
    let mut input = WireReader::open(bytes, VERSION)?;
    let reply = match input.u8()? {
        0x81 => SegReply::Created,
        0x82 => SegReply::Accepted {
            accepted: input.lsn()?,
            witnessed_us: input.u64()? as i64,
        },
        0x84 => SegReply::State(input.state()?),
        0x85 => {
            let state = input.state()?;
            let chain = input.digest()?;
            let count = input.u32()?;
            if count > MAX_RECORDS {
                return None;
            }
            let records = (0..count)
                .map(|_| {
                    let at = input.lsn()?;
                    Some((at, input.record()?))
                })
                .collect::<Option<Vec<_>>>()?;
            SegReply::Records {
                state,
                chain,
                records,
                seals: input.seals()?,
                plain_prefix: input.commits()?,
            }
        }
        0x86 => SegReply::Described {
            genesis: input.genesis()?,
        },
        0x87 => SegReply::Refused(decode_refusal(&mut input)?),
        0x88 => SegReply::Witnessed(SignedWitness {
            keeper: KeeperId(input.u128()?),
            zone: Zone::new(input.text()?)?,
            at_us: input.u64()? as i64,
            signature: input.signature()?,
        }),
        0x8C => SegReply::Owner(OwnerReply::Page(input.owner_page()?)),
        0x8F => {
            let view = input.u64()?;
            let count = input.u32()? as usize;
            if count > input.0.len() / 23 {
                return None;
            }
            let mut routes = Vec::with_capacity(count);
            for _ in 0..count {
                let stream = input.stream()?;
                let active = input.flag()?;
                let owners = input.u8()?;
                if !(1..=3).contains(&owners) {
                    return None;
                }
                let owners = (0..owners)
                    .map(|_| input.u128().map(KeeperId))
                    .collect::<Option<_>>()?;
                routes.push(OwnerRoute {
                    stream,
                    active,
                    owners,
                });
            }
            SegReply::Owner(OwnerReply::Routes(AdvanceRouting { view, routes }))
        }
        0x8E => SegReply::Owner(OwnerReply::Load(RangeTraffic {
            hot_key: if input.flag()? {
                Some(input.feed_key()?)
            } else {
                None
            },
            cool: input.flag()?,
            reconsider_at_us: if input.flag()? {
                Some(input.u64()? as i64)
            } else {
                None
            },
        })),
        0x90 => SegReply::Owner(OwnerReply::ReplayCursor(input.vector()?)),
        0x91 => {
            let more = input.flag()?;
            let count = input.u32()?;
            if count > MAX_ADVANCES {
                return None;
            }
            let changes = (0..count)
                .map(|_| {
                    Some(AdvanceReplayChange {
                        point: input.replay_point()?,
                        feed_key: input.feed_key()?,
                        db: DbId(input.u128()?),
                        segment: SegmentId(input.u128()?),
                        committed: Lsn(input.u64()?),
                    })
                })
                .collect::<Option<_>>()?;
            SegReply::Owner(OwnerReply::ReplayPage(AdvanceReplayPage { changes, more }))
        }
        0x8D => SegReply::Owner(OwnerReply::Tail(input.cursor()?)),
        0x92 => SegReply::Owner(OwnerReply::Elapsed),
        0x8A => SegReply::PlainBatch(PlainBatch {
            seal: input.seal()?,
            commits: input.commits()?,
        }),
        0x8B => SegReply::Owner(OwnerReply::Applied { seq: input.u64()? }),
        _ => return None,
    };
    input.done(reply)
}

pub fn decode_event(bytes: &[u8]) -> Option<Event> {
    let mut input = WireReader::open(bytes, STORE_VERSION)?;
    let event = match input.u8()? {
        1 => Event::Created {
            genesis: input.genesis()?,
        },
        2 => Event::Accepted {
            segment: input.segment()?,
            at: input.lsn()?,
            records: input.records()?,
            seals: input.seals()?,
            witnessed_us: input.u64()? as i64,
        },
        3 => Event::Fenced {
            segment: input.segment()?,
        },
        4 => Event::Trimmed {
            segment: input.segment()?,
            through: input.lsn()?,
        },
        5 => Event::Dropped {
            segment: input.segment()?,
        },
        6 => Event::SealNoted {
            segment: input.segment()?,
            seal: input.seal()?,
        },
        _ => return None,
    };
    input.done(event)
}
