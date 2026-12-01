//! Write a canonical Append into its final keeper WAL buffer.

use std::io;

use prost::Message;

use super::{
    EntryFrame,
    append_wire::{
        APPEND, AT, CERTIFIED, CHAIN_HEAD, ENTRY, EPOCH, HEAD, RECORD, STREAM, exact_body,
        write_bytes, write_header, write_scalar,
    },
    invalid, request,
};

pub(super) fn write(out: &mut Vec<u8>, stream: &[u8], append: &request::Append) -> io::Result<()> {
    if stream.len() != 16 {
        return Err(invalid("invalid WAL append stream length"));
    }
    checked_bytes(out, STREAM, stream)?;
    let len = append.encoded_len();
    let start = start_field(out, APPEND, len)?;
    write_scalar(out, EPOCH, append.epoch);
    write_scalar(out, AT, append.at);
    for entry in &append.entries {
        write_entry(out, entry)?;
    }
    write_scalar(out, HEAD, append.head);
    write_scalar(out, CHAIN_HEAD, append.chain_head);
    if let Some(certified) = &append.certified {
        write_message(out, CERTIFIED, certified)?;
    }
    finish_field(out, start, len)
}

fn write_entry(out: &mut Vec<u8>, entry: &EntryFrame) -> io::Result<()> {
    if entry.records.is_empty() {
        return write_message(out, ENTRY, entry);
    }
    let len = entry.encoded_len();
    let start = start_field(out, ENTRY, len)?;
    for record in &entry.records {
        checked_bytes(out, RECORD, record)?;
    }
    finish_field(out, start, len)
}

fn write_message(out: &mut Vec<u8>, key: u8, message: &impl Message) -> io::Result<()> {
    let len = message.encoded_len();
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
