use bytes::Bytes;
use logkeeper_contract::{
    BATCH_SEAL_BYTES, BatchSeal, CellId, IdentitySignature, KeeperId, Lsn, Record,
    SegmentGenesis, SegmentId, SignedFenced, SignedWitness,
};

use super::VERSION;
use crate::segment::{MAX_RECORDS, Event, SegRefusal, SegReply, SegRequest, SegState};

/// Most seals one message may carry.
const MAX_SEALS: u32 = MAX_RECORDS;

struct WireReader<'a>(&'a [u8]);

impl<'a> WireReader<'a> {
    fn open(bytes: &'a [u8]) -> Option<Self> {
        match bytes.split_first()? {
            (&VERSION, rest) => Some(Self(rest)),
            _ => None,
        }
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
    fn records(&mut self) -> Option<Vec<Record>> {
        let count = self.u32()?;
        if count > MAX_RECORDS {
            return None;
        }
        (0..count)
            .map(|_| {
                let bytes = self.blob()?;
                Record::sealed(bytes)
            })
            .collect()
    }
    fn state(&mut self) -> Option<SegState> {
        Some(SegState {
            fenced: self.flag()?,
            accepted: self.lsn()?,
            commit: self.lsn()?,
            last_masking: self.lsn()?,
            base: self.lsn()?,
            tip: self.option_seal()?,
            signed: self.option_seal()?,
            fence: match self.u8()? {
                0 => None,
                1 => Some(SignedFenced {
                    keeper: KeeperId(u128::from_be_bytes(self.take(16)?.try_into().ok()?)),
                    accepted: self.lsn()?,
                    chain: self.take(32)?.try_into().ok()?,
                    at_ms: u64::from_be_bytes(self.take(8)?.try_into().ok()?),
                    signature: {
                        let (signature, rest) = IdentitySignature::take(self.0)?;
                        self.0 = rest;
                        signature
                    },
                }),
                _ => return None,
            },
        })
    }
    fn done<T>(self, value: T) -> Option<T> {
        self.0.is_empty().then_some(value)
    }
}

pub fn decode_request(bytes: &[u8]) -> Option<SegRequest> {
    let mut input = WireReader::open(bytes)?;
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
        13 => SegRefusal::Trimmed {
            base: input.lsn()?,
        },
        14 => SegRefusal::Forged,
        15 => SegRefusal::Expired,
        16 => SegRefusal::Unavailable,
        17 => SegRefusal::Draining,
        18 => SegRefusal::Equivocated {
            held: input.option_seal()?,
        },
        _ => return None,
    })
}

pub fn decode_reply(bytes: &[u8]) -> Option<SegReply> {
    let mut input = WireReader::open(bytes)?;
    let reply = match input.u8()? {
        0x81 => SegReply::Created,
        0x82 => SegReply::Accepted {
            accepted: input.lsn()?,
            witnessed_us: input.u64()? as i64,
        },
        0x83 => SegReply::Fenced(input.state()?),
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
                    let bytes = input.blob()?;
                    Some((at, Record::sealed(bytes)?))
                })
                .collect::<Option<Vec<_>>>()?;
            SegReply::Records {
                state,
                chain,
                records,
                seals: input.seals()?,
            }
        }
        0x86 => SegReply::Described {
            genesis: input.genesis()?,
        },
        0x87 => SegReply::Refused(decode_refusal(&mut input)?),
        0x88 => SegReply::Witnessed(SignedWitness {
            keeper: KeeperId(input.u128()?),
            zone: input.text()?,
            at_us: input.u64()? as i64,
            signature: input.signature()?,
        }),
        _ => return None,
    };
    input.done(reply)
}

pub fn decode_event(bytes: &[u8]) -> Option<Event> {
    let mut input = WireReader::open(bytes)?;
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
        _ => return None,
    };
    input.done(event)
}
