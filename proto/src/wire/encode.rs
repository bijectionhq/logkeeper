use crate::OwnerMutation;
use crate::{OwnerRefusal, OwnerReply, OwnerRequest};
use std::collections::HashSet;

use logkeeper_contract::{
    AdvanceReplayPoint, AdvanceStream, AdvanceVector, BATCH_SEAL_BYTES, BatchSeal, Digest32,
    FeedKeyRange, Lsn, OwnerCheckpoint, OwnerCursor, OwnerPage, Record, Scope, SegmentId,
    SourceIncarnation,
};

use super::{STORE_VERSION, VERSION};
use crate::segment::{Event, Fencing, SegRefusal, SegReply, SegRequest, SegState};

enum WireWriter {
    Bytes(Vec<u8>),
    Count(usize),
}

impl Default for WireWriter {
    fn default() -> Self {
        Self::Bytes(vec![VERSION])
    }
}

impl WireWriter {
    fn finish(self) -> Vec<u8> {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Count(_) => unreachable!("a counting writer has no bytes"),
        }
    }

    fn put(&mut self, bytes: &[u8]) {
        match self {
            Self::Bytes(out) => out.extend_from_slice(bytes),
            Self::Count(len) => *len += bytes.len(),
        }
    }

    fn put_encoded(&mut self, encode: impl FnOnce(&mut Vec<u8>)) {
        match self {
            Self::Bytes(out) => encode(out),
            Self::Count(len) => {
                let mut field = Vec::new();
                encode(&mut field);
                *len += field.len();
            }
        }
    }

    fn seal(&mut self, seal: &BatchSeal) {
        match self {
            Self::Bytes(out) => seal.put(out),
            Self::Count(len) => *len += BATCH_SEAL_BYTES,
        }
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
        self.put(&[v]);
    }
    fn u32(&mut self, v: u32) {
        self.put(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.put(&v.to_be_bytes());
    }
    fn u128(&mut self, v: u128) {
        self.put(&v.to_be_bytes());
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
    fn cursor(&mut self, cursor: &OwnerCursor) {
        self.stream(&cursor.stream);
        self.u128(cursor.owner.0);
        self.u128(cursor.generation);
        self.u64(cursor.seq);
    }
    fn stream(&mut self, stream: &AdvanceStream) {
        self.scope(&stream.scope);
        self.range(&stream.range);
        self.u64(stream.birth);
    }
    fn incarnation(&mut self, source: SourceIncarnation) {
        self.u128(source.keeper.0);
        self.u128(source.incarnation);
    }
    fn optional_position(&mut self, sequence: Option<u64>) {
        self.u8(u8::from(sequence.is_some()));
        if let Some(sequence) = sequence {
            self.u64(sequence);
        }
    }
    fn replay_point(&mut self, point: AdvanceReplayPoint) {
        self.incarnation(point.source);
        self.u64(point.sequence);
    }
    fn vector(&mut self, vector: &AdvanceVector) {
        self.u32(u32::try_from(vector.len()).expect("source count"));
        for (&source, &sequence) in vector {
            self.replay_point(AdvanceReplayPoint { source, sequence });
        }
    }
    fn owner_checkpoint(&mut self, checkpoint: &OwnerCheckpoint) {
        self.cursor(&checkpoint.position);
        self.u8(u8::from(checkpoint.previous.is_some()));
        if let Some(previous) = checkpoint.previous {
            self.u64(previous);
        }
        self.u32(u32::try_from(checkpoint.changes.len()).expect("source count"));
        for (&source, &seq) in &checkpoint.changes {
            self.incarnation(source);
            self.u64(seq);
        }
    }
    fn owner_page(&mut self, page: &OwnerPage) {
        self.cursor(&page.next);
        self.u8(u8::from(page.complete_through.is_some()));
        if let Some(at_us) = page.complete_through {
            self.put(&at_us.to_be_bytes());
        }
        self.u32(u32::try_from(page.entries.len()).expect("advance count"));
        let mut segments = HashSet::new();
        for entry in &page.entries {
            let advance = &entry.advance;
            self.u64(entry.seq);
            self.incarnation(advance.source);
            self.u64(advance.src_seq);
            self.put(&advance.accepted_at_us.to_be_bytes());
            self.u64(advance.evidence.sequence);
            self.segment(advance.evidence.segment);
            self.seal(&advance.evidence.seal);
            if segments.insert(advance.evidence.segment) {
                self.blob(&advance.evidence.genesis.bytes());
            }
            self.blob(&[]); // Reserved entry extension.
        }
        self.starts(&page.successors);
        self.blob(&[]); // Reserved page extension.
    }
    fn starts(&mut self, cursors: &[OwnerCursor]) {
        self.u8(u8::try_from(cursors.len()).expect("validated successor count"));
        for cursor in cursors {
            self.cursor(cursor);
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
        self.put(bytes);
    }
    fn commits(&mut self, commits: &[Digest32]) {
        self.u32(u32::try_from(commits.len()).expect("commitment count"));
        for commit in commits {
            self.put(commit);
        }
    }
    fn record(&mut self, record: &Record) {
        self.put(&record.plain_commit);
        self.blob(&record.bytes);
    }
    fn records<'a>(&mut self, records: impl ExactSizeIterator<Item = &'a Record>) {
        self.u32(u32::try_from(records.len()).expect("record count"));
        for record in records {
            self.record(record);
        }
    }
    fn state(&mut self, s: &SegState) {
        self.lsn(s.accepted);
        self.lsn(s.commit);
        self.lsn(s.last_masking);
        self.lsn(s.base);
        self.option_seal(&s.tip);
        self.option_seal(&s.signed);
        match &s.fencing {
            Fencing::Open => self.u8(0),
            Fencing::Fenced(None) => self.u8(1),
            Fencing::Fenced(Some(fence)) => {
                self.u8(2);
                self.put(&fence.keeper.0.to_be_bytes());
                self.lsn(fence.accepted);
                self.put(&fence.chain);
                self.put(&fence.at_ms.to_be_bytes());
                self.put_encoded(|out| fence.signature.put(out));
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
            out.put(nonce);
        }
        SegRequest::Owner(owner) => encode_owner_request(&mut out, owner),
    }
    out.finish()
}

fn encode_owner_request(out: &mut WireWriter, request: &OwnerRequest) {
    match request {
        OwnerRequest::Read {
            stream,
            epoch,
            cursor,
            delivered,
            interval,
            limit,
        } => {
            out.u8(15);
            out.stream(stream);
            out.u64(*epoch);
            out.u8(u8::from(cursor.is_some()));
            if let Some(cursor) = cursor {
                out.cursor(cursor);
            }
            out.range(interval);
            out.u32(*limit);
            out.u8(u8::from(delivered.is_some()));
            if let Some(vector) = delivered {
                out.vector(vector);
            }
        }
        OwnerRequest::Routes {
            scope,
            interval,
            held,
        } => {
            out.u8(17);
            out.scope(scope);
            out.range(interval);
            out.u32(u32::try_from(held.len()).expect("held range count"));
            for stream in held {
                out.stream(stream);
            }
        }
        OwnerRequest::ReplayCursor { cursor } => {
            out.u8(18);
            out.cursor(cursor);
        }
        OwnerRequest::Replay {
            stream,
            epoch,
            interval,
            after,
            through,
            point,
            limit,
        } => {
            out.u8(19);
            out.stream(stream);
            out.u64(*epoch);
            out.range(interval);
            out.vector(after);
            out.vector(through);
            out.u8(u8::from(point.is_some()));
            if let Some(point) = point {
                out.replay_point(*point);
            }
            out.u32(*limit);
        }
        OwnerRequest::Tail {
            stream,
            epoch,
            hold,
        } => {
            out.u8(16);
            out.stream(stream);
            out.u64(*epoch);
            out.u8(u8::from(hold.is_some()));
            if let Some(hold) = hold {
                out.u128(hold.generation);
                out.u64(hold.seq);
                out.u32(hold.bound_ms);
            }
        }
        OwnerRequest::Apply {
            stream,
            epoch,
            mutation,
        } => {
            out.u8(14);
            out.stream(stream);
            out.u64(*epoch);
            match mutation {
                OwnerMutation::Backfill {
                    source,
                    floor,
                    through,
                } => {
                    out.u8(1);
                    out.incarnation(*source);
                    out.u64(*floor);
                    out.u64(*through);
                }
                OwnerMutation::Forward(advance) => {
                    out.u8(2);
                    out.incarnation(advance.source);
                    out.u64(advance.src_seq);
                    out.put(&advance.accepted_at_us.to_be_bytes());
                    out.u64(advance.evidence.sequence);
                    out.segment(advance.evidence.segment);
                    out.seal(&advance.evidence.seal);
                    out.blob(&advance.evidence.genesis.bytes());
                }
                OwnerMutation::Watermark {
                    source,
                    through,
                    at_us,
                } => {
                    out.u8(3);
                    out.incarnation(*source);
                    out.u64(*through);
                    out.put(&at_us.to_be_bytes());
                }
                OwnerMutation::Replicate {
                    checkpoint,
                    retired_before,
                } => {
                    out.u8(4);
                    out.owner_checkpoint(checkpoint);
                    out.optional_position(*retired_before);
                }
                OwnerMutation::Boundary(marker) => {
                    out.u8(6);
                    out.stream(&marker.predecessor);
                    out.incarnation(marker.source);
                    out.u64(marker.sequence);
                    out.u64(marker.view);
                }
                OwnerMutation::Starts {
                    transition,
                    cursors,
                } => {
                    out.u8(7);
                    out.u64(*transition);
                    out.starts(cursors);
                }
                OwnerMutation::Origin => out.u8(8),
                OwnerMutation::Load => out.u8(9),
                OwnerMutation::Catchup { generation } => {
                    out.u8(10);
                    out.u128(*generation);
                }
                OwnerMutation::Relay {
                    predecessor,
                    checkpoint,
                    retired_before,
                } => {
                    out.u8(5);
                    out.u64(*predecessor);
                    out.owner_checkpoint(checkpoint);
                    out.optional_position(*retired_before);
                }
            }
        }
    }
}

fn encode_refusal(out: &mut WireWriter, refusal: &SegRefusal) {
    match refusal {
        SegRefusal::Fenced => out.u8(1),
        SegRefusal::NotWriter => out.u8(2),
        SegRefusal::NotSilent { remaining_ms } => {
            out.u8(3);
            out.u64(*remaining_ms);
        }
        SegRefusal::NotInScope => out.u8(4),
        SegRefusal::NotMember => out.u8(5),
        SegRefusal::Malformed => out.u8(6),
        SegRefusal::FormatUnsupported => out.u8(7),
        SegRefusal::Gap { accepted } => {
            out.u8(8);
            out.lsn(*accepted);
        }
        SegRefusal::Conflict { at } => {
            out.u8(9);
            out.lsn(*at);
        }
        SegRefusal::NotFenced => out.u8(10),
        SegRefusal::Full => out.u8(11),
        SegRefusal::NotFound => out.u8(12),
        SegRefusal::Trimmed { base } => {
            out.u8(13);
            out.lsn(*base);
        }
        SegRefusal::Forged => out.u8(14),
        SegRefusal::Expired => out.u8(15),
        SegRefusal::ClockAhead => out.u8(16),
        SegRefusal::Busy => out.u8(22),
        SegRefusal::PeerExpired => out.u8(23),
        SegRefusal::Stopping => out.u8(24),
        SegRefusal::Draining => out.u8(17),
        SegRefusal::Equivocated { held } => {
            out.u8(18);
            out.option_seal(held);
        }
        SegRefusal::PlainRootMismatch { seal } => {
            out.u8(20);
            out.seal(seal);
        }
        SegRefusal::Owner(OwnerRefusal::CursorExpired { floor }) => {
            out.u8(21);
            out.cursor(floor);
        }
    }
}

pub fn encode_reply(reply: &SegReply) -> Vec<u8> {
    let mut out = WireWriter::default();
    write_reply(&mut out, reply);
    out.finish()
}

/// Encode only once the caller reserves the exact wire length.
pub fn encode_reply_reserved<T>(
    reply: &SegReply,
    reserve: impl FnOnce(usize) -> Option<T>,
) -> Option<(Vec<u8>, T)> {
    let mut counter = WireWriter::Count(1);
    write_reply(&mut counter, reply);
    let WireWriter::Count(len) = counter else {
        unreachable!("reply size uses the counting writer");
    };
    let reservation = reserve(len)?;
    let mut out = WireWriter::Bytes(Vec::with_capacity(len));
    out.u8(VERSION);
    write_reply(&mut out, reply);
    Some((out.finish(), reservation))
}

fn write_reply(out: &mut WireWriter, reply: &SegReply) {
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
            out.put(chain);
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
            encode_refusal(out, refusal);
        }
        SegReply::Witnessed(witness) => {
            out.u8(0x88);
            out.u128(witness.keeper.0);
            out.blob(witness.zone.as_str().as_bytes());
            out.u64(witness.at_us as u64);
            out.put_encoded(|out| witness.signature.put(out));
        }
        SegReply::Owner(owner) => encode_owner_reply(out, owner),
    }
}

fn encode_owner_reply(out: &mut WireWriter, request: &OwnerReply) {
    match request {
        OwnerReply::Page(page) => {
            out.u8(0x8C);
            out.owner_page(page);
        }
        OwnerReply::Routes(routing) => {
            out.u8(0x8F);
            out.u64(routing.view);
            out.u32(u32::try_from(routing.routes.len()).expect("owner route count"));
            for route in &routing.routes {
                out.stream(&route.stream);
                out.u8(u8::from(route.active));
                out.u8(u8::try_from(route.owners.len()).expect("owner replica count"));
                for owner in &route.owners {
                    out.u128(owner.0);
                }
            }
        }
        OwnerReply::Load(load) => {
            out.u8(0x8E);
            out.u8(u8::from(load.hot_key.is_some()));
            if let Some(key) = &load.hot_key {
                out.blob(key.as_bytes());
            }
            out.u8(u8::from(load.cool));
            out.u8(u8::from(load.reconsider_at_us.is_some()));
            if let Some(at) = load.reconsider_at_us {
                out.put(&at.to_be_bytes());
            }
        }
        OwnerReply::ReplayCursor(vector) => {
            out.u8(0x90);
            out.vector(vector);
        }
        OwnerReply::ReplayPage(page) => {
            out.u8(0x91);
            out.u8(u8::from(page.more));
            out.u32(u32::try_from(page.changes.len()).expect("advance replay count"));
            for change in &page.changes {
                out.replay_point(change.point);
                out.blob(change.feed_key.as_bytes());
                out.u128(change.db.0);
                out.segment(change.segment);
                out.lsn(change.committed);
            }
        }
        OwnerReply::Tail(cursor) => {
            out.u8(0x8D);
            out.cursor(cursor);
        }
        OwnerReply::Elapsed => out.u8(0x92),
        OwnerReply::Applied { seq } => {
            out.u8(0x8B);
            out.u64(*seq);
        }
    }
}

pub fn encode_event(event: &Event) -> Vec<u8> {
    let mut out = WireWriter::Bytes(vec![STORE_VERSION]);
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
    out.finish()
}
