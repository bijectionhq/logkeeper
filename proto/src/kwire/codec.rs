//! Keeper message bodies. Tag 19 is a segment request and 0xac its reply;
//! the rev-3 kernel tags are retired and refused.

use std::io;

use bytes::Bytes;

use super::{
    Reply, Request,
    frame::{Decoder, Encoder, invalid},
};

const SEGMENT_REQUEST: u8 = 19;
const SEGMENT_REPLY: u8 = 0xac;

/// Encode a request that fits in one physical frame.
pub fn encode_request(request: &Request) -> io::Result<Bytes> {
    let mut out = Encoder::frame();
    write_request_body(&mut out, request)?;
    Ok(out.finish_frame())
}

/// A request's logical message body, before it is split into physical
/// frames ([`super::frame::physical_frames`]).
pub fn request_body(request: &Request) -> io::Result<Bytes> {
    let mut out = Encoder::body();
    write_request_body(&mut out, request)?;
    Ok(out.finish_body())
}

fn write_request_body(out: &mut Encoder, request: &Request) -> io::Result<()> {
    let Request::Segment { body } = request;
    out.u8(SEGMENT_REQUEST)?;
    out.blob(body)
}

pub fn decode_request(frame: Bytes) -> io::Result<Request> {
    read_request_body(Decoder::frame(frame)?)
}

/// The request in one complete logical message
/// ([`super::frame::Assembly::Message`]).
pub fn read_request_body(mut input: Decoder) -> io::Result<Request> {
    if input.u8()? != SEGMENT_REQUEST {
        return Err(invalid("unknown kwire request tag"));
    }
    let request = Request::Segment {
        body: input.blob()?,
    };
    input.finish()?;
    Ok(request)
}

/// Encode a reply that fits in one physical frame.
pub fn encode_reply(reply: &Reply) -> io::Result<Bytes> {
    let mut out = Encoder::frame();
    write_reply_body(&mut out, reply)?;
    Ok(out.finish_frame())
}

/// A reply's logical message body, before it is split into physical frames.
pub fn reply_body(reply: &Reply) -> io::Result<Bytes> {
    let mut out = Encoder::body();
    write_reply_body(&mut out, reply)?;
    Ok(out.finish_body())
}

fn write_reply_body(out: &mut Encoder, reply: &Reply) -> io::Result<()> {
    let Reply::Segment { body } = reply;
    out.u8(SEGMENT_REPLY)?;
    out.blob(body)
}

pub fn decode_reply(frame: Bytes) -> io::Result<Reply> {
    read_reply_body(Decoder::frame(frame)?)
}

/// The reply in one complete logical message.
pub fn read_reply_body(mut input: Decoder) -> io::Result<Reply> {
    if input.u8()? != SEGMENT_REPLY {
        return Err(invalid("unknown kwire reply tag"));
    }
    let reply = Reply::Segment {
        body: input.blob()?,
    };
    input.finish()?;
    Ok(reply)
}
