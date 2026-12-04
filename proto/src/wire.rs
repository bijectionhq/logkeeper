//! Canonical bytes of the segment wire and the segment WAL: requests,
//! replies and events (`IDEAL.md` §0). Big-endian; a genesis is its canonical
//! bytes (`SegmentGenesis::bytes`), a seal its `BatchSeal::put` bytes. Every
//! body starts with [`VERSION`]. Decoding accepts exactly what encoding
//! produces and refuses every older format version.

use bytes::Bytes;
use logkeeper_contract::{
    BATCH_SEAL_BYTES, BatchSeal, CellId, IdentitySignature, KeeperId, Lsn, Record,
    SegmentGenesis, SegmentId, SignedFenced, SignedWitness,
};

use crate::segment::{MAX_RECORDS, Event, SegRefusal, SegReply, SegRequest, SegState};

mod encode;

pub use encode::{encode_event, encode_reply, encode_request};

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

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::{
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
        let rec = logkeeper_testkit::sealed_fixture(false, b"ciphertext");
        let requests = vec![
            SegRequest::Genesis { genesis: g.clone() },
            SegRequest::Append {
                segment: id,
                at: Lsn(1),
                records: vec![rec.clone(), logkeeper_testkit::sealed_fixture(true, b"m")],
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
        let ids = logkeeper_testkit::TestIdentities::new();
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
