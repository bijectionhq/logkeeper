//! Canonical keeper frames. Network frames use a length, version, and CRC.
//! WAL Accept entries use the same body under the WAL's integrity checks.

use crate::stream::Body;
use std::io;

use bytes::Bytes;
use journal_history::{
    KeeperId, LinkIndex, Lsn, StreamId,
    attest::{Certificate, Leaf, RosterEntry, stamp::Stamp},
    kernel::{Ballot, Entry, NodeId},
};

use super::{
    Certified, CertifiedLink, CopyStatus, ListedStream, Record, Refusal, Reply, Request,
    frame::{Decoder, Encoder, invalid},
    layout::{self, ACCEPT_TAG},
    values::*,
};
use crate::stream::keeper::kernel::{KReply, KRequest};

pub use super::frame::{read_reply, read_request, write_reply, write_request};

/// Encode a request that fits in one physical frame.
pub fn encode_request(request: &Request) -> io::Result<Bytes> {
    let mut out = Encoder::frame();
    write_request_body(&mut out, request)?;
    Ok(out.finish_frame())
}

pub(super) fn write_request_body(out: &mut Encoder, request: &Request) -> io::Result<()> {
    match request {
        Request::Kernel {
            stream,
            kernel,
            certified,
        } => {
            write_kernel_request(out, *stream, kernel, certified.as_ref())?;
        }
        Request::Stamp { challenge } => {
            out.u8(8)?;
            out.put(challenge)?;
        }
        Request::List {
            cursor,
            member,
            max,
        } => {
            out.u8(9)?;
            out.option(cursor.as_ref(), |out, cursor| out.u128(cursor.0))?;
            out.u128(member.0)?;
            out.u32(*max)?;
        }
        Request::Enrollment => out.u8(10)?,
        Request::Read {
            stream,
            from,
            max,
            wait_ms,
        } => {
            out.u8(11)?;
            out.u128(stream.0)?;
            out.u64(from.0)?;
            out.u32(*max)?;
            out.u32(*wait_ms)?;
        }
        Request::Chain { stream, from } => {
            out.u8(12)?;
            out.u128(stream.0)?;
            out.u64(from.0)?;
        }
        Request::Leaves { stream, from, max } => {
            out.u8(13)?;
            out.u128(stream.0)?;
            out.u64(from.0)?;
            out.u32(*max)?;
        }
        Request::Path { stream, at, size } => {
            out.u8(14)?;
            out.u128(stream.0)?;
            out.u64(at.0)?;
            out.u64(size.0)?;
        }
        Request::RaiseCreateFloor { to } => {
            out.u8(15)?;
            out.u64(to.0)?;
        }
        Request::Forget { stream } => {
            out.u8(16)?;
            out.u128(stream.0)?;
        }
        Request::Shed { stream, for_ms } => {
            out.u8(17)?;
            out.u128(stream.0)?;
            out.u32(*for_ms)?;
        }
        Request::Create {
            stream,
            genesis,
            supersedes,
        } => {
            out.u8(18)?;
            out.u128(stream.0)?;
            write_genesis(out, genesis)?;
            out.option(supersedes.as_ref(), |out, segment| out.u128(segment.0))?;
        }
        Request::Segment { body } => {
            out.u8(19)?;
            out.blob(body)?;
        }
    }
    Ok(())
}

pub fn decode_request(frame: Bytes) -> io::Result<Request> {
    read_request_body(Decoder::frame(frame)?)
}

pub(super) fn read_request_body(mut input: Decoder) -> io::Result<Request> {
    let tag = input.tag()?;
    if (1..=6).contains(&tag) {
        let (stream, kernel, certified) = read_kernel_request(&mut input)?;
        input.finish()?;
        return Ok(Request::Kernel {
            stream,
            kernel,
            certified,
        });
    }
    let request = match input.u8()? {
        8 => Request::Stamp {
            challenge: input.fixed()?,
        },
        9 => Request::List {
            cursor: input.option(|input| Ok(StreamId(input.u128()?)))?,
            member: KeeperId(input.u128()?),
            max: input.u32()?,
        },
        10 => Request::Enrollment,
        11 => Request::Read {
            stream: StreamId(input.u128()?),
            from: Lsn(input.u64()?),
            max: input.u32()?,
            wait_ms: input.u32()?,
        },
        12 => Request::Chain {
            stream: StreamId(input.u128()?),
            from: LinkIndex(input.u64()?),
        },
        13 => Request::Leaves {
            stream: StreamId(input.u128()?),
            from: Lsn(input.u64()?),
            max: input.u32()?,
        },
        14 => Request::Path {
            stream: StreamId(input.u128()?),
            at: Lsn(input.u64()?),
            size: Lsn(input.u64()?),
        },
        15 => Request::RaiseCreateFloor {
            to: Lsn(input.u64()?),
        },
        16 => Request::Forget {
            stream: StreamId(input.u128()?),
        },
        17 => Request::Shed {
            stream: StreamId(input.u128()?),
            for_ms: input.u32()?,
        },
        18 => Request::Create {
            stream: StreamId(input.u128()?),
            genesis: read_genesis(&mut input)?,
            supersedes: input.option(|input| Ok(StreamId(input.u128()?)))?,
        },
        19 => Request::Segment {
            body: input.blob()?,
        },
        _ => return Err(invalid("unknown kwire request tag")),
    };
    input.finish()?;
    Ok(request)
}

/// Encode a kernel request body for a WAL entry. The WAL supplies integrity framing.
pub fn encode_wal_request(
    stream: StreamId,
    kernel: &KRequest<Body>,
    certified: Option<&Certified>,
) -> io::Result<Bytes> {
    let mut out = Encoder::body();
    write_kernel_request(&mut out, stream, kernel, certified)?;
    Ok(out.finish_body())
}

/// Decode a whole kernel request from an integrity-checked WAL entry.
pub fn decode_wal_request(
    stream: StreamId,
    body: Bytes,
) -> io::Result<(KRequest<Body>, Option<Certified>)> {
    let mut input = Decoder::body(body);
    let (decoded_stream, kernel, certified) = read_kernel_request(&mut input)?;
    input.finish()?;
    if decoded_stream != stream {
        return Err(invalid("kwire request stream differs from WAL entry"));
    }
    Ok((kernel, certified))
}

fn write_kernel_request(
    out: &mut Encoder,
    stream: StreamId,
    kernel: &KRequest<Body>,
    certified: Option<&Certified>,
) -> io::Result<()> {
    let tag = match kernel {
        KRequest::Join { .. } => 1,
        KRequest::Promise { .. } => 2,
        KRequest::Accept { .. } => return write_accept(out, stream, kernel, certified),
        KRequest::Fetch { .. } => 4,
        KRequest::Trim { .. } => 5,
        KRequest::Observe { .. } => 6,
    };
    if certified.is_some() {
        return Err(invalid("kwire certification requires Accept"));
    }
    out.u8(tag)?;
    out.u128(stream.0)?;
    match kernel {
        KRequest::Join { genesis } => write_genesis(out, genesis),
        KRequest::Promise { b } => write_ballot(out, b),
        KRequest::Fetch { b, from, max } => {
            write_ballot(out, b)?;
            out.u64(*from)?;
            out.u64(*max)
        }
        KRequest::Trim { b, through } => {
            write_ballot(out, b)?;
            out.u64(through.0)
        }
        KRequest::Observe { b, after_link } => {
            out.option(b.as_ref(), write_ballot)?;
            out.u64(after_link.0)
        }
        KRequest::Accept { .. } => unreachable!("Accept is written above"),
    }
}

fn read_kernel_request(
    input: &mut Decoder,
) -> io::Result<(StreamId, KRequest<Body>, Option<Certified>)> {
    if input.tag()? == ACCEPT_TAG {
        return read_accept(input);
    }
    let tag = input.u8()?;
    let stream = StreamId(input.u128()?);
    let request = match tag {
        1 => KRequest::Join {
            genesis: read_genesis(input)?,
        },
        2 => KRequest::Promise {
            b: read_ballot(input)?,
        },
        4 => KRequest::Fetch {
            b: read_ballot(input)?,
            from: input.u64()?,
            max: input.u64()?,
        },
        5 => KRequest::Trim {
            b: read_ballot(input)?,
            through: Lsn(input.u64()?),
        },
        6 => KRequest::Observe {
            b: input.option(read_ballot)?,
            after_link: LinkIndex(input.u64()?),
        },
        _ => return Err(invalid("unknown kwire kernel request tag")),
    };
    Ok((stream, request, None))
}

fn write_accept(
    out: &mut Encoder,
    stream: StreamId,
    kernel: &KRequest<Body>,
    certified: Option<&Certified>,
) -> io::Result<()> {
    let KRequest::Accept {
        b,
        start,
        entries,
        cut,
        floor,
    } = kernel
    else {
        return Err(invalid("WAL Accept body requires a kernel Accept"));
    };
    let count =
        u32::try_from(entries.len()).map_err(|_| invalid("too many kwire Accept entries"))?;
    out.accept_header(layout::AcceptHeader {
        stream: stream.0.to_be_bytes(),
        epoch: b.epoch.to_be_bytes(),
        identity: b.identity,
        node: b.node.0.to_be_bytes(),
        proposal: b.proposal.to_be_bytes(),
        tenure: tenure_tag(b.tenure),
        start: start.to_be_bytes(),
        cut: cut.to_be_bytes(),
        floor: floor.0.to_be_bytes(),
        count: count.to_be_bytes(),
    })?;
    for entry in entries {
        write_entry(out, entry)?;
    }
    out.option(certified, write_certified)
}

fn read_accept(input: &mut Decoder) -> io::Result<(StreamId, KRequest<Body>, Option<Certified>)> {
    let header = input.accept_header()?;
    let b = Ballot {
        epoch: u64::from_be_bytes(header.epoch),
        identity: header.identity,
        node: NodeId(u128::from_be_bytes(header.node)),
        proposal: u128::from_be_bytes(header.proposal),
        tenure: tenure(header.tenure)?,
    };
    let entries = input.items(
        u32::from_be_bytes(header.count),
        layout::ENTRY_HEADER_BYTES,
        read_entry,
    )?;
    let certified = input.option(read_certified)?;
    Ok((
        StreamId(u128::from_be_bytes(header.stream)),
        KRequest::Accept {
            b,
            start: u64::from_be_bytes(header.start),
            entries,
            cut: u64::from_be_bytes(header.cut),
            floor: Lsn(u64::from_be_bytes(header.floor)),
        },
        certified,
    ))
}

fn write_entry(out: &mut Encoder, entry: &Entry<Record<Body>>) -> io::Result<()> {
    match entry {
        Entry::Record(Record::Payload(payload)) => {
            let tag = if payload.masking {
                layout::MASKING_PAYLOAD_TAG
            } else {
                layout::PAYLOAD_TAG
            };
            out.entry(tag, &payload.bytes)
        }
        Entry::Record(Record::Leaf(leaf)) => out.entry(layout::LEAF_TAG, leaf),
        Entry::Link(link) => {
            let mut field = Encoder::body();
            write_link(&mut field, link)?;
            out.entry(layout::LINK_TAG, &field.finish_body())
        }
    }
}

fn read_entry(input: &mut Decoder) -> io::Result<Entry<Record<Body>>> {
    let (tag, body) = input.entry()?;
    Ok(match tag {
        layout::PAYLOAD_TAG => Entry::Record(Record::Payload(Body::plain(body))),
        layout::MASKING_PAYLOAD_TAG => Entry::Record(Record::Payload(Body::masking(body))),
        layout::LEAF_TAG => {
            let digest = body
                .as_ref()
                .try_into()
                .map_err(|_| invalid("invalid kwire leaf"))?;
            Entry::Record(Record::Leaf(digest))
        }
        layout::LINK_TAG => {
            let mut field = Decoder::body(body);
            let link = read_link(&mut field)?;
            field.finish()?;
            Entry::Link(link)
        }
        _ => return Err(invalid("invalid kwire entry tag")),
    })
}

/// Encode a reply that fits in one physical frame.
pub fn encode_reply(reply: &Reply) -> io::Result<Bytes> {
    let mut out = Encoder::frame();
    write_reply_body(&mut out, reply)?;
    Ok(out.finish_frame())
}

pub(super) fn write_reply_body(out: &mut Encoder, reply: &Reply) -> io::Result<()> {
    match reply {
        Reply::Kernel { kernel, shares } => {
            write_kernel_reply(out, kernel)?;
            out.sequence(shares, write_certificate)?;
        }
        Reply::Stamp(stamp) => {
            out.u8(0xa0)?;
            out.blob(&stamp.bytes())?;
        }
        Reply::Listed(streams) => {
            out.u8(0xa1)?;
            out.sequence(streams, write_listing)?;
        }
        Reply::Enrollment { entry, possession } => {
            out.u8(0xa2)?;
            write_member(out, &entry.member)?;
            out.blob(entry.zone.as_bytes())?;
            out.option(entry.attestation.as_ref(), write_digest)?;
            out.put(possession)?;
        }
        Reply::Records {
            floor,
            records,
            head,
            ended,
        } => {
            out.u8(0xa3)?;
            out.u64(floor.0)?;
            out.u64(head.0)?;
            out.u8(u8::from(*ended))?;
            out.sequence(records, |out, (at, payload)| {
                out.u64(at.0)?;
                out.blob(payload)
            })?;
        }
        Reply::Chain {
            genesis,
            links,
            certified,
        } => {
            out.u8(0xa4)?;
            write_genesis(out, genesis)?;
            out.sequence(links, write_certified_link)?;
            out.option(certified.as_ref(), write_certificate)?;
        }
        Reply::Leaves { leaves } => {
            out.u8(0xa5)?;
            out.sequence(leaves, write_leaf)?;
        }
        Reply::Path { leaf, path } => {
            out.u8(0xa6)?;
            write_leaf(out, leaf)?;
            out.sequence(path, write_digest)?;
        }
        Reply::Refused(refusal) => {
            out.u8(0xa7)?;
            write_refusal(out, *refusal)?;
        }
        Reply::Floor { create_floor } => {
            out.u8(0xa8)?;
            out.u64(create_floor.0)?;
        }
        Reply::Forgot {
            leaves_through,
            segment,
        } => {
            out.u8(0xa9)?;
            out.u64(leaves_through.0)?;
            out.u8(u8::from(*segment))?;
        }
        Reply::Shedding { for_ms } => {
            out.u8(0xaa)?;
            out.u32(*for_ms)?;
        }
        Reply::Rooted { genesis } => {
            out.u8(0xab)?;
            write_genesis(out, genesis)?;
        }
        Reply::Segment { body } => {
            out.u8(0xac)?;
            out.blob(body)?;
        }
    }
    Ok(())
}

pub fn decode_reply(frame: Bytes) -> io::Result<Reply> {
    read_reply_body(Decoder::frame(frame)?)
}

pub(super) fn read_reply_body(mut input: Decoder) -> io::Result<Reply> {
    let reply = match input.u8()? {
        tag @ 0x80..=0x90 => Reply::Kernel {
            kernel: read_kernel_reply(tag, &mut input)?,
            shares: input.sequence(4, read_certificate)?,
        },
        0xa0 => {
            Reply::Stamp(Stamp::decode(&input.blob()?).map_err(|_| invalid("invalid kwire stamp"))?)
        }
        0xa1 => Reply::Listed(input.sequence(21, read_listing)?),
        0xa2 => Reply::Enrollment {
            entry: RosterEntry {
                member: read_member(&mut input)?,
                zone: input.string()?,
                attestation: input.option(Decoder::fixed)?,
            },
            possession: input.fixed()?,
        },
        0xa3 => Reply::Records {
            floor: Lsn(input.u64()?),
            head: Lsn(input.u64()?),
            ended: input.flag()?,
            records: input.sequence(12, |input| Ok((Lsn(input.u64()?), input.blob()?)))?,
        },
        0xa4 => Reply::Chain {
            genesis: read_genesis(&mut input)?,
            links: input.sequence(4, read_certified_link)?,
            certified: input.option(read_certificate)?,
        },
        0xa5 => Reply::Leaves {
            leaves: input.sequence(32, read_leaf)?,
        },
        0xa6 => Reply::Path {
            leaf: read_leaf(&mut input)?,
            path: input.sequence(32, Decoder::fixed)?,
        },
        0xa7 => Reply::Refused(read_refusal(&mut input)?),
        0xa8 => Reply::Floor {
            create_floor: Lsn(input.u64()?),
        },
        0xa9 => Reply::Forgot {
            leaves_through: Lsn(input.u64()?),
            segment: input.flag()?,
        },
        0xaa => Reply::Shedding {
            for_ms: input.u32()?,
        },
        0xab => Reply::Rooted {
            genesis: read_genesis(&mut input)?,
        },
        0xac => Reply::Segment {
            body: input.blob()?,
        },
        _ => return Err(invalid("unknown kwire reply tag")),
    };
    input.finish()?;
    Ok(reply)
}

fn write_kernel_reply(out: &mut Encoder, kernel: &KReply<Body>) -> io::Result<()> {
    match kernel {
        KReply::Joined => out.u8(0x80),
        KReply::Promised {
            synced,
            len,
            cut,
            floor,
            last_masking,
        } => {
            out.u8(0x81)?;
            out.option(synced.as_ref(), write_ballot)?;
            out.u64(*len)?;
            out.u64(*cut)?;
            out.u64(floor.0)?;
            out.u64(last_masking.0)
        }
        KReply::Accepted { len } => {
            out.u8(0x82)?;
            out.u64(*len)
        }
        KReply::Entries { from, entries } => {
            out.u8(0x83)?;
            out.u64(*from)?;
            out.sequence(entries, write_entry)
        }
        KReply::Trimmed { floor } => {
            out.u8(0x84)?;
            out.u64(floor.0)
        }
        KReply::Observed {
            len,
            cut,
            floor,
            promised,
            synced,
            ended,
            retained_bytes,
            idle_ms,
            holder_node,
            released,
            released_to,
            overloaded,
            last_masking,
            links,
            committed_links,
        } => {
            out.u8(0x85)?;
            out.u64(*len)?;
            out.u64(*cut)?;
            out.u64(floor.0)?;
            out.option(promised.as_ref(), write_ballot)?;
            out.option(synced.as_ref(), write_ballot)?;
            out.u8(u8::from(*ended))?;
            out.u64(*retained_bytes)?;
            out.u64(*idle_ms)?;
            out.option(holder_node.as_ref(), write_node)?;
            out.u8(u8::from(*released))?;
            out.option(released_to.as_ref(), write_node)?;
            out.u8(u8::from(*overloaded))?;
            out.u64(last_masking.0)?;
            out.sequence(links, write_link)?;
            out.u64(*committed_links)
        }
        KReply::Fenced { promised } => {
            out.u8(0x86)?;
            out.option(promised.as_ref(), write_ballot)
        }
        KReply::Active {
            quiet_ms,
            holder_node,
        } => {
            out.u8(0x87)?;
            out.u64(*quiet_ms)?;
            out.option(holder_node.as_ref(), write_node)
        }
        KReply::Unauthorized => out.u8(0x88),
        KReply::NotMember => out.u8(0x89),
        KReply::Expired => out.u8(0x8a),
        KReply::Gone => out.u8(0x8b),
        KReply::Conflict { cut } => {
            out.u8(0x8c)?;
            out.u64(*cut)
        }
        KReply::InvalidLink => out.u8(0x8d),
        KReply::Ended { size } => {
            out.u8(0x8e)?;
            out.u64(size.0)
        }
        KReply::Busy => out.u8(0x8f),
        KReply::QuietFloor { q_cell_ms } => {
            out.u8(0x90)?;
            out.u64(*q_cell_ms)
        }
    }
}

fn read_kernel_reply(tag: u8, input: &mut Decoder) -> io::Result<KReply<Body>> {
    Ok(match tag {
        0x80 => KReply::Joined,
        0x81 => KReply::Promised {
            synced: input.option(read_ballot)?,
            len: input.u64()?,
            cut: input.u64()?,
            floor: Lsn(input.u64()?),
            last_masking: Lsn(input.u64()?),
        },
        0x82 => KReply::Accepted { len: input.u64()? },
        0x83 => KReply::Entries {
            from: input.u64()?,
            entries: input.sequence(layout::ENTRY_HEADER_BYTES, read_entry)?,
        },
        0x84 => KReply::Trimmed {
            floor: Lsn(input.u64()?),
        },
        0x85 => KReply::Observed {
            len: input.u64()?,
            cut: input.u64()?,
            floor: Lsn(input.u64()?),
            promised: input.option(read_ballot)?,
            synced: input.option(read_ballot)?,
            ended: input.flag()?,
            retained_bytes: input.u64()?,
            idle_ms: input.u64()?,
            holder_node: input.option(read_node)?,
            released: input.flag()?,
            released_to: input.option(read_node)?,
            overloaded: input.flag()?,
            last_masking: Lsn(input.u64()?),
            links: input.sequence(LINK_MIN_BYTES, read_link)?,
            committed_links: input.u64()?,
        },
        0x86 => KReply::Fenced {
            promised: input.option(read_ballot)?,
        },
        0x87 => KReply::Active {
            quiet_ms: input.u64()?,
            holder_node: input.option(read_node)?,
        },
        0x88 => KReply::Unauthorized,
        0x89 => KReply::NotMember,
        0x8a => KReply::Expired,
        0x8b => KReply::Gone,
        0x8c => KReply::Conflict { cut: input.u64()? },
        0x8d => KReply::InvalidLink,
        0x8e => KReply::Ended {
            size: Lsn(input.u64()?),
        },
        0x8f => KReply::Busy,
        0x90 => KReply::QuietFloor {
            q_cell_ms: input.u64()?,
        },
        _ => return Err(invalid("unknown kwire kernel reply tag")),
    })
}

fn write_leaf(out: &mut Encoder, leaf: &Leaf) -> io::Result<()> {
    write_digest(out, &leaf.payload_sha256)
}

fn read_leaf(input: &mut Decoder) -> io::Result<Leaf> {
    Ok(Leaf {
        payload_sha256: input.fixed()?,
    })
}

fn write_certificate(out: &mut Encoder, certificate: &Certificate) -> io::Result<()> {
    let bytes = certificate
        .bytes()
        .map_err(|_| invalid("invalid kwire certificate"))?;
    out.blob(&bytes)
}

fn read_certificate(input: &mut Decoder) -> io::Result<Certificate> {
    Certificate::decode(&input.blob()?).map_err(|_| invalid("invalid kwire certificate"))
}

fn write_certified_link(out: &mut Encoder, link: &CertifiedLink) -> io::Result<()> {
    let bytes = link
        .bytes()
        .map_err(|_| invalid("invalid kwire certified link"))?;
    out.blob(&bytes)
}

fn read_certified_link(input: &mut Decoder) -> io::Result<CertifiedLink> {
    CertifiedLink::decode(&input.blob()?).map_err(|_| invalid("invalid kwire certified link"))
}

fn write_certified(out: &mut Encoder, certified: &Certified) -> io::Result<()> {
    write_certificate(out, &certified.head)?;
    out.sequence(&certified.links, write_certified_link)
}

fn read_certified(input: &mut Decoder) -> io::Result<Certified> {
    Ok(Certified {
        head: read_certificate(input)?,
        links: input.sequence(4, read_certified_link)?,
    })
}

fn write_listing(out: &mut Encoder, listing: &ListedStream) -> io::Result<()> {
    out.u128(listing.stream.0)?;
    out.u8(match listing.status {
        CopyStatus::Live => 0,
        CopyStatus::Gone => 2,
    })?;
    out.sequence(&listing.ensemble, |out, keeper| out.u128(keeper.0))
}

fn read_listing(input: &mut Decoder) -> io::Result<ListedStream> {
    Ok(ListedStream {
        stream: StreamId(input.u128()?),
        status: match input.u8()? {
            0 => CopyStatus::Live,
            2 => CopyStatus::Gone,
            _ => return Err(invalid("invalid kwire copy status")),
        },
        ensemble: input.sequence(16, |input| Ok(KeeperId(input.u128()?)))?,
    })
}

fn write_refusal(out: &mut Encoder, refusal: Refusal) -> io::Result<()> {
    match refusal {
        Refusal::NotFound => out.u8(0),
        Refusal::Unauthorized => out.u8(1),
        Refusal::Busy => out.u8(2),
        Refusal::Trimmed { floor } => {
            out.u8(3)?;
            out.u64(floor.0)
        }
        Refusal::AboveHead { head } => {
            out.u8(4)?;
            out.u64(head.0)
        }
    }
}

fn read_refusal(input: &mut Decoder) -> io::Result<Refusal> {
    Ok(match input.u8()? {
        0 => Refusal::NotFound,
        1 => Refusal::Unauthorized,
        2 => Refusal::Busy,
        3 => Refusal::Trimmed {
            floor: Lsn(input.u64()?),
        },
        4 => Refusal::AboveHead {
            head: Lsn(input.u64()?),
        },
        _ => return Err(invalid("invalid kwire refusal")),
    })
}
