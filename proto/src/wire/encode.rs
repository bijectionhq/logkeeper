use logkeeper_contract::{BatchSeal, Lsn, Record, SegmentId};

use super::VERSION;
use crate::segment::{Event, SegRefusal, SegReply, SegRequest, SegState};

struct WireWriter(Vec<u8>);

impl Default for WireWriter {
    fn default() -> Self {
        Self(vec![VERSION])
    }
}

impl WireWriter {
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

pub fn encode_request(request: &SegRequest) -> Vec<u8> {
    let mut out = WireWriter::default();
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

fn encode_refusal(out: &mut WireWriter, refusal: SegRefusal) {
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
        SegRefusal::Draining => out.u8(17),
        SegRefusal::Equivocated { held } => {
            out.u8(18);
            out.option_seal(&held);
        }
    }
}

pub fn encode_reply(reply: &SegReply) -> Vec<u8> {
    let mut out = WireWriter::default();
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

pub fn encode_event(event: &Event) -> Vec<u8> {
    let mut out = WireWriter::default();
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
