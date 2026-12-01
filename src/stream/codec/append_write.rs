//! Write a canonical Append into its final keeper WAL buffer.

use std::io;

use bytes::Bytes;
use prost::Message;

use super::{
    Entry, EntryFrame, MAX_FRAME_BYTES, Request,
    append_wire::{
        APPEND, AT, CERTIFIED, CHAIN_HEAD, ENTRY, EPOCH, HEAD, RECORD, STREAM,
        delimited_size, exact_body, scalar_size, write_bytes, write_header, write_scalar,
    },
    encode_certified, encode_entry, encode_request_after, encode_u128, invalid,
};

enum EntryBody<'a> {
    Records(&'a [Bytes]),
    Opaque(EntryFrame),
}

pub(in crate::stream) fn encode(
    request: &Request,
    prefix: impl FnOnce(usize) -> io::Result<Vec<u8>>,
) -> io::Result<Bytes> {
    let Request::Append { stream, epoch, at, entries, head, chain_head, certified } = request else {
        return encode_request_after(request, prefix);
    };
    let mut len = scalar_size(epoch.0) + scalar_size(at.0) + scalar_size(head.0)
        + scalar_size(chain_head.0);
    let mut prepared = Vec::with_capacity(entries.len());
    for entry in entries {
        let (body, size) = prepare_entry(entry)?;
        len = add_field(len, size)?;
        prepared.push((body, size));
    }
    let certificate = encode_certified(certified);
    if let Some(certificate) = &certificate {
        len = add_field(len, certificate.encoded_len())?;
    }
    let size = add_field(add_field(0, 16)?, len)?;
    let mut out = prefix(size)?;
    let request_start = out.len();
    checked_bytes(&mut out, STREAM, &encode_u128(stream.0))?;
    let start = start_field(&mut out, APPEND, len)?;
    write_scalar(&mut out, EPOCH, epoch.0);
    write_scalar(&mut out, AT, at.0);
    for (entry, size) in prepared {
        write_entry(&mut out, entry, size)?;
    }
    write_scalar(&mut out, HEAD, head.0);
    write_scalar(&mut out, CHAIN_HEAD, chain_head.0);
    if let Some(certificate) = &certificate {
        write_message(&mut out, CERTIFIED, certificate, certificate.encoded_len())?;
    }
    finish_field(&out, start, len)?;
    finish_field(&out, request_start, size)?;
    Ok(Bytes::from(out))
}

fn prepare_entry(entry: &Entry) -> io::Result<(EntryBody<'_>, usize)> {
    if let Entry::Records(records) = entry {
        let size = records.iter().try_fold(0, |len, record| add_field(len, record.len()))?;
        Ok((EntryBody::Records(records), size))
    } else {
        let frame = encode_entry(entry);
        let size = frame.encoded_len();
        Ok((EntryBody::Opaque(frame), size))
    }
}

fn write_entry(out: &mut Vec<u8>, entry: EntryBody<'_>, len: usize) -> io::Result<()> {
    match entry {
        EntryBody::Records(records) => {
            let start = start_field(out, ENTRY, len)?;
            for record in records {
                checked_bytes(out, RECORD, record)?;
            }
            finish_field(out, start, len)
        }
        EntryBody::Opaque(frame) => write_message(out, ENTRY, &frame, len),
    }
}

fn add_field(total: usize, len: usize) -> io::Result<usize> {
    delimited_size(len)
        .and_then(|size| total.checked_add(size))
        .filter(|&size| size <= MAX_FRAME_BYTES)
        .ok_or_else(|| invalid("keeper message too large"))
}

fn write_message(out: &mut Vec<u8>, key: u8, message: &impl Message, len: usize) -> io::Result<()> {
    let start = start_field(out, key, len)?;
    message.encode(out).map_err(io::Error::other)?;
    finish_field(out, start, len)
}

fn checked_bytes(out: &mut Vec<u8>, key: u8, bytes: &[u8]) -> io::Result<()> {
    write_bytes(out, key, bytes)
        .then_some(())
        .ok_or_else(|| invalid("oversized WAL append field"))
}

fn start_field(out: &mut Vec<u8>, key: u8, len: usize) -> io::Result<usize> {
    write_header(out, key, len)
        .then_some(out.len())
        .ok_or_else(|| invalid("oversized WAL append field"))
}

fn finish_field(out: &[u8], start: usize, len: usize) -> io::Result<()> {
    exact_body(len, out.len() - start)
        .then_some(())
        .ok_or_else(|| invalid("WAL append length differs from its body"))
}
