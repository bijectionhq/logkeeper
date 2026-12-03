//! Canonical bytes of the segment wire and the segment WAL: requests,
//! replies and events. Big-endian; a genesis is its canonical bytes
//! (`SegmentGenesis::bytes`), a seal its `BatchSeal::put` bytes. Every
//! body starts with [`VERSION`]. Decoding accepts exactly what encoding
//! produces.

use bytes::Bytes;
use journal_contract::next::log::{
    BATCH_SEAL_BYTES, BatchSeal, Lsn, Record, SegmentGenesis, SegmentId,
};

use super::keeper::{Event, SegRefusal, SegReply, SegRequest, SegState};

/// Most records one message may carry.
pub const MAX_RECORDS: u32 = 65_536;

/// The first byte of every segment wire body and WAL event: 0xF2 for the
/// signed-batch format (phase 2 step 0). Phase 1 bodies began with their
/// tag (below 0x80 for requests and events, 0x81..=0x87 for replies) and
/// are refused.
pub const VERSION: u8 = 0xF2;

/// Most seals one message may carry.
const MAX_SEALS: u32 = MAX_RECORDS;

struct Out(Vec<u8>);

impl Default for Out {
    fn default() -> Self {
        Self(vec![VERSION])
    }
}

impl Out {
    fn seal(&mut self, seal: &BatchSeal) {
        seal.put(&mut self.0);
    }
    fn seals(&mut self, seals: &[BatchSeal]) {
        self.u32(u32::try_from(seals.len()).expect("seal count"));
        for seal in seals {
            self.seal(seal);
        }
    }
    fn option_seal(&mut self, seal: &Option<BatchSeal>) {
        match seal {
            None => self.u8(0),
            Some(seal) => {
                self.u8(1);
                self.seal(seal);
            }
        }
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u128(&mut self, v: u128) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn lsn(&mut self, v: Lsn) {
        self.u64(v.0);
    }
    fn segment(&mut self, v: SegmentId) {
        self.u128(v.0);
    }
    fn blob(&mut self, bytes: &[u8]) {
        self.u32(u32::try_from(bytes.len()).expect("blob below 4 GiB"));
        self.0.extend_from_slice(bytes);
    }
    fn records<'a>(&mut self, records: impl ExactSizeIterator<Item = &'a Record>) {
        self.u32(u32::try_from(records.len()).expect("record count"));
        for record in records {
            self.u8(u8::from(record.masking));
            self.blob(&record.bytes);
        }
    }
    fn state(&mut self, s: &SegState) {
        self.u8(u8::from(s.fenced));
        self.lsn(s.accepted);
        self.lsn(s.commit);
        self.lsn(s.last_masking);
        self.lsn(s.floor);
        self.option_seal(&s.tip);
        self.option_seal(&s.signed);
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    /// Strips the version byte.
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
    fn records(&mut self) -> Option<Vec<Record>> {
        let count = self.u32()?;
        if count > MAX_RECORDS {
            return None;
        }
        (0..count)
            .map(|_| {
                let masking = self.flag()?;
                Some(Record {
                    bytes: self.blob()?,
                    masking,
                })
            })
            .collect()
    }
    fn state(&mut self) -> Option<SegState> {
        Some(SegState {
            fenced: self.flag()?,
            accepted: self.lsn()?,
            commit: self.lsn()?,
            last_masking: self.lsn()?,
            floor: self.lsn()?,
            tip: self.option_seal()?,
            signed: self.option_seal()?,
        })
    }
    fn done<T>(self, value: T) -> Option<T> {
        self.0.is_empty().then_some(value)
    }
}

pub fn encode_request(request: &SegRequest) -> Vec<u8> {
    let mut out = Out::default();
    match request {
        SegRequest::Genesis { genesis } => {
            out.u8(1);
            out.blob(&genesis.bytes());
        }
        SegRequest::Append {
            segment,
            at,
            records,
            seal,
        } => {
            out.u8(2);
            out.segment(*segment);
            out.lsn(*at);
            out.seal(seal);
            out.records(records.iter());
        }
        SegRequest::Beacon { segment, seal } => {
            out.u8(3);
            out.segment(*segment);
            out.seal(seal);
        }
        SegRequest::Fence { segment } => {
            out.u8(4);
            out.segment(*segment);
        }
        SegRequest::Repair {
            segment,
            at,
            records,
            seals,
        } => {
            out.u8(5);
            out.segment(*segment);
            out.lsn(*at);
            out.records(records.iter());
            out.seals(seals);
        }
        SegRequest::Query { segment } => {
            out.u8(6);
            out.segment(*segment);
        }
        SegRequest::Read { segment, from, max } => {
            out.u8(7);
            out.segment(*segment);
            out.lsn(*from);
            out.u32(*max);
        }
        SegRequest::Describe { segment } => {
            out.u8(8);
            out.segment(*segment);
        }
        SegRequest::Trim { segment, through } => {
            out.u8(9);
            out.segment(*segment);
            out.lsn(*through);
        }
        SegRequest::Drop { segment } => {
            out.u8(10);
            out.segment(*segment);
        }
    }
    out.0
}

pub fn decode_request(bytes: &[u8]) -> Option<SegRequest> {
    let mut input = In::open(bytes)?;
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
        _ => return None,
    };
    input.done(request)
}

fn encode_refusal(out: &mut Out, refusal: SegRefusal) {
    match refusal {
        SegRefusal::Fenced => out.u8(1),
        SegRefusal::NotWriter => out.u8(2),
        SegRefusal::NotSilent { remaining_ms } => {
            out.u8(3);
            out.u64(remaining_ms);
        }
        SegRefusal::NotInScope => out.u8(4),
        SegRefusal::NotMember => out.u8(5),
        SegRefusal::Malformed => out.u8(6),
        SegRefusal::FormatUnsupported => out.u8(7),
        SegRefusal::Gap { accepted } => {
            out.u8(8);
            out.lsn(accepted);
        }
        SegRefusal::Conflict { at } => {
            out.u8(9);
            out.lsn(at);
        }
        SegRefusal::NotFenced => out.u8(10),
        SegRefusal::Full => out.u8(11),
        SegRefusal::NotFound => out.u8(12),
        SegRefusal::Trimmed { floor } => {
            out.u8(13);
            out.lsn(floor);
        }
        SegRefusal::Forged => out.u8(14),
        SegRefusal::Expired => out.u8(15),
    }
}

fn decode_refusal(input: &mut In<'_>) -> Option<SegRefusal> {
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
            floor: input.lsn()?,
        },
        14 => SegRefusal::Forged,
        15 => SegRefusal::Expired,
        _ => return None,
    })
}

pub fn encode_reply(reply: &SegReply) -> Vec<u8> {
    let mut out = Out::default();
    match reply {
        SegReply::Created => out.u8(0x81),
        SegReply::Accepted {
            accepted,
            witnessed_us,
        } => {
            out.u8(0x82);
            out.lsn(*accepted);
            out.u64(*witnessed_us as u64);
        }
        SegReply::Fenced(state) => {
            out.u8(0x83);
            out.state(state);
        }
        SegReply::State(state) => {
            out.u8(0x84);
            out.state(state);
        }
        SegReply::Records {
            state,
            chain,
            records,
            seals,
        } => {
            out.u8(0x85);
            out.state(state);
            out.0.extend_from_slice(chain);
            out.u32(u32::try_from(records.len()).expect("record count"));
            for (at, record) in records {
                out.lsn(*at);
                out.u8(u8::from(record.masking));
                out.blob(&record.bytes);
            }
            out.seals(seals);
        }
        SegReply::Described { genesis } => {
            out.u8(0x86);
            out.blob(&genesis.bytes());
        }
        SegReply::Refused(refusal) => {
            out.u8(0x87);
            encode_refusal(&mut out, *refusal);
        }
    }
    out.0
}

pub fn decode_reply(bytes: &[u8]) -> Option<SegReply> {
    let mut input = In::open(bytes)?;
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
                    let masking = input.flag()?;
                    Some((
                        at,
                        Record {
                            bytes: input.blob()?,
                            masking,
                        },
                    ))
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
        _ => return None,
    };
    input.done(reply)
}

pub fn encode_event(event: &Event) -> Vec<u8> {
    let mut out = Out::default();
    match event {
        Event::Created { genesis } => {
            out.u8(1);
            out.blob(&genesis.bytes());
        }
        Event::Accepted {
            segment,
            at,
            records,
            seals,
            witnessed_us,
        } => {
            out.u8(2);
            out.segment(*segment);
            out.lsn(*at);
            out.records(records.iter());
            out.seals(seals);
            out.u64(*witnessed_us as u64);
        }
        Event::Fenced { segment } => {
            out.u8(3);
            out.segment(*segment);
        }
        Event::Trimmed { segment, through } => {
            out.u8(4);
            out.segment(*segment);
            out.lsn(*through);
        }
        Event::Dropped { segment } => {
            out.u8(5);
            out.segment(*segment);
        }
    }
    out.0
}

pub fn decode_event(bytes: &[u8]) -> Option<Event> {
    let mut input = In::open(bytes)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use journal_contract::next::log::{
        CellId, DbId, DbRef, KeeperId, LOG_FORMAT, Member, NodeId, PoolId, Predecessor, Signature,
    };

    fn seal(last: u64) -> BatchSeal {
        BatchSeal {
            last: Lsn(last),
            chain: [8; 32],
            commit: Lsn(last - 1),
            signature: Signature([9; 64]),
        }
    }

    fn genesis() -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(3),
            },
            writer: [4; 32],
            writer_node: NodeId(5),
            segment_key: [7; 32],
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: ["a", "b", "c"]
                .iter()
                .zip(1..)
                .map(|(z, k)| Member {
                    keeper: KeeperId(k),
                    zone: (*z).to_owned(),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce: 6,
        }
    }

    #[test]
    fn every_message_round_trips() {
        let s = SegmentId(9);
        let records = vec![
            Record::plain(Bytes::from_static(b"a")),
            Record::masking(Bytes::from_static(b"")),
        ];
        let state = SegState {
            fenced: true,
            accepted: Lsn(4),
            commit: Lsn(3),
            last_masking: Lsn(2),
            floor: Lsn(1),
            tip: Some(seal(4)),
            signed: None,
        };
        for request in [
            SegRequest::Genesis { genesis: genesis() },
            SegRequest::Append {
                segment: s,
                at: Lsn(1),
                records: records.clone(),
                seal: seal(2),
            },
            SegRequest::Beacon {
                segment: s,
                seal: seal(7),
            },
            SegRequest::Fence { segment: s },
            SegRequest::Repair {
                segment: s,
                at: Lsn(2),
                records: records.clone(),
                seals: vec![seal(2), seal(3)],
            },
            SegRequest::Query { segment: s },
            SegRequest::Read {
                segment: s,
                from: Lsn(1),
                max: 9,
            },
            SegRequest::Describe { segment: s },
            SegRequest::Trim {
                segment: s,
                through: Lsn(1),
            },
            SegRequest::Drop { segment: s },
        ] {
            assert_eq!(decode_request(&encode_request(&request)), Some(request));
        }
        for reply in [
            SegReply::Created,
            SegReply::Accepted {
                accepted: Lsn(3),
                witnessed_us: -5,
            },
            SegReply::Fenced(state),
            SegReply::State(state),
            SegReply::Records {
                state,
                chain: [3; 32],
                records: vec![(Lsn(1), records[0].clone())],
                seals: vec![seal(1)],
            },
            SegReply::Refused(SegRefusal::Forged),
            SegReply::Refused(SegRefusal::Expired),
            SegReply::Described { genesis: genesis() },
            SegReply::Refused(SegRefusal::NotSilent { remaining_ms: 5 }),
            SegReply::Refused(SegRefusal::Trimmed { floor: Lsn(2) }),
        ] {
            assert_eq!(decode_reply(&encode_reply(&reply)), Some(reply));
        }
        for event in [
            Event::Created { genesis: genesis() },
            Event::Accepted {
                segment: s,
                at: Lsn(1),
                records,
                seals: vec![seal(2)],
                witnessed_us: 1_700_000_000_000_000,
            },
            Event::Fenced { segment: s },
            Event::Trimmed {
                segment: s,
                through: Lsn(1),
            },
            Event::Dropped { segment: s },
        ] {
            assert_eq!(decode_event(&encode_event(&event)), Some(event));
        }
        assert_eq!(decode_request(&[VERSION, 2, 0]), None);
        // A phase-1 body (no version byte) is refused.
        let mut old = encode_request(&SegRequest::Fence { segment: s });
        old.remove(0);
        assert_eq!(decode_request(&old), None);
    }
}
