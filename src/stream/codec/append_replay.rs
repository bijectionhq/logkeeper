//! Decode the canonical Append shape written to the keeper's WAL.

use std::io;

use bytes::Buf;
use prost::Message;

use super::{
    CertifiedFrame, Entry, EntryFrame, Epoch, LinkIndex, Lsn, MAX_FRAME_BYTES, Request, StreamId,
    append_wire::{self, AT, CERTIFIED, CHAIN_HEAD, ENTRY, EPOCH, HEAD, LENGTH_BYTES, RECORD, REQUEST_PREFIX_BYTES},
    decode_certified, decode_entry, decode_request_buf, decode_u128, invalid,
};

pub(in crate::stream) fn decode(mut body: impl Buf) -> io::Result<Request> {
    if body.remaining() > MAX_FRAME_BYTES {
        return Err(invalid("invalid keeper message length"));
    }
    if body.remaining() < REQUEST_PREFIX_BYTES {
        return decode_other(body);
    }
    let mut prefix = [0; REQUEST_PREFIX_BYTES];
    body.copy_to_slice(&mut prefix);
    match append_wire::append_stream(&prefix) {
        Some(stream) => decode_append(StreamId(decode_u128(stream)), body),
        None => decode_other(prefix.as_slice().chain(body)),
    }
}

fn decode_other(body: impl Buf) -> io::Result<Request> {
    let request = decode_request_buf(body)?;
    if matches!(request, Request::Append { .. }) {
        return Err(invalid("noncanonical WAL append prefix"));
    }
    Ok(request)
}

fn decode_append(stream: StreamId, mut body: impl Buf) -> io::Result<Request> {
    let len = length(&mut body)?;
    if !append_wire::exact_body(len, body.remaining()) {
        return Err(invalid("WAL append length differs from its body"));
    }
    let epoch = Epoch(scalar(&mut body, EPOCH)?);
    let at = Lsn(scalar(&mut body, AT)?);
    let mut entries = Vec::new();
    while take_key(&mut body, ENTRY) {
        let len = length(&mut body)?;
        entries.push(decode_entry_body((&mut body).take(len))?);
    }
    let head = Lsn(scalar(&mut body, HEAD)?);
    let chain_head = LinkIndex(scalar(&mut body, CHAIN_HEAD)?);
    let certified = if take_key(&mut body, CERTIFIED) {
        let len = length(&mut body)?;
        let frame = CertifiedFrame::decode((&mut body).take(len)).map_err(io::Error::other)?;
        decode_certified(Some(frame))?
    } else {
        None
    };
    if body.has_remaining() {
        return Err(invalid("unexpected field in WAL append"));
    }
    Ok(Request::Append { stream, epoch, at, entries, head, chain_head, certified })
}

fn decode_entry_body(mut body: impl Buf) -> io::Result<Entry> {
    if peek(&body) != Some(RECORD) {
        let frame = EntryFrame::decode(body).map_err(io::Error::other)?;
        if !frame.records.is_empty() {
            return Err(invalid("noncanonical WAL record run"));
        }
        return decode_entry(frame);
    }
    let mut records = Vec::new();
    while take_key(&mut body, RECORD) {
        let len = length(&mut body)?;
        records.push(body.copy_to_bytes(len));
    }
    if body.has_remaining() {
        return Err(invalid("unexpected field in WAL record run"));
    }
    Ok(Entry::Records(records))
}

fn peek(body: &impl Buf) -> Option<u8> {
    body.chunk().first().copied()
}

fn take_key(body: &mut impl Buf, key: u8) -> bool {
    if peek(body) != Some(key) {
        return false;
    }
    body.advance(1);
    true
}

fn scalar(body: &mut impl Buf, key: u8) -> io::Result<u64> {
    if !take_key(body, key) {
        return Ok(0);
    }
    let mut word = [0; 8];
    if body.remaining() < word.len() {
        return Err(invalid("short fixed64 in WAL append"));
    }
    body.copy_to_slice(&mut word);
    Ok(append_wire::fixed64(word))
}

fn length(body: &mut impl Buf) -> io::Result<usize> {
    let mut header = [0; LENGTH_BYTES];
    for index in 0..LENGTH_BYTES {
        let byte = body.try_get_u8().map_err(|_| invalid("short length in WAL append"))?;
        header[index] = byte;
        if byte < 128 {
            return append_wire::length(header, index + 1, body.remaining())
                .ok_or_else(|| invalid("invalid length in WAL append"));
        }
    }
    Err(invalid("oversized length in WAL append"))
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use super::*;
    use crate::stream::codec::{encode_request, encode_wal_request_after};

    #[test]
    fn wal_append_preserves_fields_and_records_across_every_split() {
        let request = Request::Append {
            stream: StreamId(0x0123456789abcdef_f0e1d2c3b4a59687),
            epoch: Epoch(0x0100000000000203),
            at: Lsn(0x0400000000000506),
            entries: vec![
                Entry::Records(vec![Bytes::new(), Bytes::from(vec![0xff; 140])]),
                Entry::Records(vec![Bytes::from_static(b"\0third\xff")]),
            ],
            head: Lsn(0x0700000000000809),
            chain_head: LinkIndex(0x1000000000001112),
            certified: None,
        };
        let body = encode_request(&request).unwrap();
        let wal_body = encode_wal_request_after(&request, |len| Ok(Vec::with_capacity(len))).unwrap();
        assert_eq!(wal_body, body);
        assert_eq!(decode(body.clone()).unwrap(), request);
        for split in 0..=body.len() {
            let fragments = body.slice(..split).chain(body.slice(split..));
            assert_eq!(decode(fragments).unwrap(), request, "split at {split}");
        }
        let mut trailing = body.to_vec();
        trailing.push(0);
        assert!(decode(Bytes::from(trailing)).is_err());
    }

    #[test]
    fn empty_wal_publication_keeps_default_scalars() {
        let request = Request::Append {
            stream: StreamId(7),
            epoch: Epoch(5),
            at: Lsn(8),
            entries: Vec::new(),
            head: Lsn(0),
            chain_head: LinkIndex(0),
            certified: None,
        };
        assert_eq!(decode(encode_request(&request).unwrap()).unwrap(), request);
    }
}
