use std::collections::HashSet;

use logkeeper_contract::{AdvanceCursor, Advances, BatchSeal, Digest32, FeedKeyRange, Lsn, Record, Scope, SegmentId};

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
    fn scope(&mut self, scope: &Scope) {
        self.blob(scope.cell.as_str().as_bytes());
        self.blob(scope.pool.as_str().as_bytes());
    }
    fn range(&mut self, range: &FeedKeyRange) {
        self.blob(range.start.as_bytes());
        self.u8(u8::from(range.end.is_some()));
        if let Some(end) = &range.end {
            self.blob(end.as_bytes());
        }
    }
    fn cursor(&mut self, cursor: &AdvanceCursor) {
        self.u128(cursor.incarnation);
        self.u64(cursor.keeper_seq);
        self.scope(&cursor.scope);
        self.range(&cursor.range);
    }
    fn advances(&mut self, reply: &Advances) {
        self.u32(u32::try_from(reply.pages.len()).expect("interval count"));
        let mut segments = HashSet::new();
        for page in &reply.pages {
            self.cursor(&page.next);
            self.u32(u32::try_from(page.entries.len()).expect("advance count"));
            for entry in &page.entries {
                self.u64(entry.keeper_seq);
                self.segment(entry.segment);
                self.seal(&entry.seal);
                if segments.insert(entry.segment) {
                    self.blob(&entry.genesis.bytes());
                }
                self.blob(&[]); // Reserved entry extension.
            }
            self.blob(&[]); // Reserved page extension.
        }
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
    fn commits(&mut self, commits: &[Digest32]) {
        self.u32(u32::try_from(commits.len()).expect("commitment count"));
        for commit in commits {
            self.0.extend_from_slice(commit);
        }
    }
    fn record(&mut self, record: &Record) {
        self.0.extend_from_slice(&record.plain_commit);
        self.blob(&record.bytes);
    }
    fn records<'a>(&mut self, records: impl ExactSizeIterator<Item = &'a Record>) {
        self.u32(u32::try_from(records.len()).expect("record count"));
        for record in records {
            self.record(record);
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
        SegRequest::PlainBatch { segment, at } => {
            out.u8(13);
            out.segment(*segment);
            out.lsn(*at);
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
        SegRequest::Advances { scope, intervals, limit } => {
            out.u8(12);
            out.scope(scope);
            out.u32(*limit);
            out.u32(u32::try_from(intervals.len()).expect("interval count"));
            for interval in intervals {
                out.range(&interval.range);
                out.u8(u8::from(interval.cursor.is_some()));
                if let Some(cursor) = &interval.cursor {
                    out.cursor(cursor);
                }
            }
            out.blob(&[]); // Reserved request extension.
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
        SegRefusal::PlainRootMismatch { seal } => {
            out.u8(20);
            out.seal(&seal);
        }
        SegRefusal::CursorExpired { interval, floor, incarnation } => {
            out.u8(19);
            out.u32(interval);
            out.u64(floor);
            out.u128(incarnation);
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
            plain_prefix,
        } => {
            out.u8(0x85);
            out.state(state);
            out.0.extend_from_slice(chain);
            out.u32(u32::try_from(records.len()).expect("record count"));
            for (at, record) in records {
                out.lsn(*at);
                out.record(record);
            }
            out.seals(seals);
            out.commits(plain_prefix);
        }
        SegReply::PlainBatch(batch) => {
            out.u8(0x8A);
            out.seal(&batch.seal);
            out.commits(&batch.commits);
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
        SegReply::Advances(page) => {
            out.u8(0x89);
            out.advances(page);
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
        Event::SealNoted { segment, seal } => {
            out.u8(6);
            out.segment(*segment);
            out.seal(seal);
        }
    }
    out.0
}
