//! Canonical bytes of the segment wire and the segment WAL: requests,
//! replies and events (`IDEAL.md` §0). Big-endian; a genesis is its canonical
//! bytes (`SegmentGenesis::bytes`), a seal its `BatchSeal::put` bytes. Every
//! body starts with [`VERSION`]. Decoding accepts exactly what encoding
//! produces and refuses every older format version.

use bytes::Bytes;
use logkeeper_contract::next::log::{
    BATCH_SEAL_BYTES, BatchSeal, CellId, IdentitySignature, KeeperId, Lsn, Record,
    SegmentGenesis, SegmentId, SignedFenced, SignedWitness,
};

use super::keeper::{Event, SegRefusal, SegReply, SegRequest, SegState};

/// Most records one message may carry.
pub const MAX_RECORDS: u32 = 65_536;

/// The first byte of every segment wire body and WAL event. Matched exactly:
/// every other value is refused. Versions `0xF2..=0xFF` were used in turn up
/// to IDEAL §0 (`0xFF`); the byte now counts down. `0xF1` carried a record as
/// its sealed bytes alone (`masking u8 ‖ nonce ‖ ct ‖ tag`, the masking bit
/// derived from the leading byte, not encoded apart); `0xF0` adds the
/// segment-free `Witness` request and its `Witnessed` reply; `0xEF` adds the
/// `Unavailable` refusal (a keeper clock that jumped past its last witness).
pub const VERSION: u8 = 0xEF;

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
            self.blob(&record.bytes);
        }
    }
    fn state(&mut self, s: &SegState) {
        self.u8(u8::from(s.fenced));
        self.lsn(s.accepted);
        self.lsn(s.commit);
        self.lsn(s.last_masking);
        self.lsn(s.base);
        self.option_seal(&s.tip);
        self.option_seal(&s.signed);
        match &s.fence {
            None => self.u8(0),
            Some(fence) => {
                self.u8(1);
                self.0.extend_from_slice(&fence.keeper.0.to_be_bytes());
                self.lsn(fence.accepted);
                self.0.extend_from_slice(&fence.chain);
                self.0.extend_from_slice(&fence.at_ms.to_be_bytes());
                fence.signature.put(&mut self.0);
            }
        }
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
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
        SegRequest::Witness { cell, nonce } => {
            out.u8(11);
            out.blob(cell.as_str().as_bytes());
            out.0.extend_from_slice(nonce);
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
        11 => SegRequest::Witness {
            cell: CellId::new(input.text()?)?,
            nonce: input.digest()?,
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
        SegRefusal::Trimmed { base } => {
            out.u8(13);
            out.lsn(base);
        }
        SegRefusal::Forged => out.u8(14),
        SegRefusal::Expired => out.u8(15),
        SegRefusal::Unavailable => out.u8(16),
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
            base: input.lsn()?,
        },
        14 => SegRefusal::Forged,
        15 => SegRefusal::Expired,
        16 => SegRefusal::Unavailable,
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
        SegReply::Witnessed(witness) => {
            out.u8(0x88);
            out.u128(witness.keeper.0);
            out.blob(witness.zone.as_bytes());
            out.u64(witness.at_us as u64);
            witness.signature.put(&mut out.0);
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
    use logkeeper_contract::next::log::{
        CellId, DbId, DbRef, FenceCertificate, KeeperId, LOG_FORMAT, Member, NodeId, PoolId,
        Predecessor, Signature,
    };

    fn genesis() -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c1").unwrap(),
                pool: PoolId::new("p1").unwrap(),
                db: DbId(9),
            },
            writer: [1; 32],
            writer_node: NodeId(2),
            segment_key: [3; 32],
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: ["a", "b", "c"]
                .into_iter()
                .zip(1u128..)
                .map(|(z, k)| Member {
                    keeper: KeeperId(k),
                    zone: z.to_owned(),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce: 42,
        }
    }

    fn seal(last: u64) -> BatchSeal {
        BatchSeal {
            last: Lsn(last),
            chain: [last as u8; 32],
            commit: Lsn(last),
            signature: Signature([0xAB; 64]),
        }
    }

    #[test]
    fn every_request_reply_and_event_round_trips_and_refuses_older_versions() {
        let g = genesis();
        let id = g.id();
        let rec = crate::stream::log::sealed_fixture(false, b"ciphertext");
        let requests = vec![
            SegRequest::Genesis { genesis: g.clone() },
            SegRequest::Append {
                segment: id,
                at: Lsn(1),
                records: vec![rec.clone(), crate::stream::log::sealed_fixture(true, b"m")],
                seal: seal(2),
            },
            SegRequest::Beacon {
                segment: id,
                seal: seal(2),
            },
            SegRequest::Fence { segment: id },
            SegRequest::Repair {
                segment: id,
                at: Lsn(1),
                records: vec![rec.clone()],
                seals: vec![seal(1)],
            },
            SegRequest::Query { segment: id },
            SegRequest::Read {
                segment: id,
                from: Lsn(1),
                max: 64,
            },
            SegRequest::Describe { segment: id },
            SegRequest::Trim {
                segment: id,
                through: Lsn(2),
            },
            SegRequest::Drop { segment: id },
        ];
        for req in requests {
            let bytes = encode_request(&req);
            assert_eq!(bytes[0], VERSION);
            assert_eq!(decode_request(&bytes), Some(req));
            for older in [0xFE, 0xFF] {
                let mut old = bytes.clone();
                old[0] = older;
                assert_eq!(decode_request(&old), None, "old {older:#x} version refused");
            }
            assert_eq!(decode_request(&bytes[..bytes.len() - 1]), None);
        }
        // A record is its sealed bytes alone: the masking bit is the leading
        // byte, and a byte other than 0 or 1 does not decode.
        let bad = SegRequest::Repair {
            segment: id,
            at: Lsn(1),
            records: vec![Record {
                bytes: Bytes::from_static(b"\x02x"),
                masking: false,
            }],
            seals: vec![seal(1)],
        };
        assert_eq!(decode_request(&encode_request(&bad)), None);

        let state = SegState {
            fenced: true,
            accepted: Lsn(2),
            commit: Lsn(2),
            last_masking: Lsn(2),
            base: Lsn(1),
            tip: Some(seal(2)),
            signed: Some(seal(2)),
            fence: Some(SignedFenced {
                keeper: KeeperId(1),
                accepted: Lsn(2),
                chain: [5; 32],
                at_ms: 1234,
                signature: IdentitySignature {
                    chain: vec![vec![1, 2, 3]],
                    scheme: 0x0807,
                    signature: vec![4, 5, 6],
                },
            }),
        };
        let replies = vec![
            SegReply::Created,
            SegReply::Accepted {
                accepted: Lsn(2),
                witnessed_us: 99,
            },
            SegReply::Fenced(state.clone()),
            SegReply::State(state.clone()),
            SegReply::Records {
                state,
                chain: [7; 32],
                records: vec![(Lsn(1), rec.clone())],
                seals: vec![seal(1)],
            },
            SegReply::Described { genesis: g.clone() },
            SegReply::Refused(SegRefusal::Fenced),
            SegReply::Refused(SegRefusal::NotSilent { remaining_ms: 500 }),
            SegReply::Refused(SegRefusal::Gap { accepted: Lsn(1) }),
            SegReply::Refused(SegRefusal::Conflict { at: Lsn(1) }),
            SegReply::Refused(SegRefusal::Trimmed { base: Lsn(2) }),
            SegReply::Refused(SegRefusal::Forged),
            SegReply::Refused(SegRefusal::Expired),
            SegReply::Refused(SegRefusal::Unavailable),
        ];
        for rep in replies {
            let bytes = encode_reply(&rep);
            assert_eq!(decode_reply(&bytes), Some(rep));
            let mut old = bytes.clone();
            old[0] = 0xFE;
            assert_eq!(decode_reply(&old), None);
        }

        let events = vec![
            Event::Created { genesis: g },
            Event::Accepted {
                segment: id,
                at: Lsn(1),
                records: vec![rec],
                seals: vec![seal(1)],
                witnessed_us: 42,
            },
            Event::Fenced { segment: id },
            Event::Trimmed {
                segment: id,
                through: Lsn(1),
            },
            Event::Dropped { segment: id },
        ];
        for ev in events {
            let bytes = encode_event(&ev);
            assert_eq!(decode_event(&bytes), Some(ev));
            let mut old = bytes.clone();
            old[0] = 0xFE;
            assert_eq!(decode_event(&old), None);
        }

        // FenceCertificate smoke check for import usage
        let _ = FenceCertificate { replies: vec![] };
    }

    #[test]
    fn witness_requests_and_replies_round_trip() {
        let request = SegRequest::Witness {
            cell: CellId::new("c1").unwrap(),
            nonce: [9; 32],
        };
        assert_eq!(decode_request(&encode_request(&request)), Some(request));
        let ids = logkeeper_contract::next::log::identity::TestIdentities::new();
        let reply = SegReply::Witnessed(
            SignedWitness::sign(&ids.issue(KeeperId(4)), &CellId::new("c1").unwrap(), "z", -5, &[9; 32])
                .unwrap(),
        );
        let bytes = encode_reply(&reply);
        assert_eq!(decode_reply(&bytes), Some(reply));
        let mut old = bytes.clone();
        old[0] = 0xF0;
        assert_eq!(decode_reply(&old), None);
    }
}
