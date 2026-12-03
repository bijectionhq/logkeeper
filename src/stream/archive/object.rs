//! Archive object bytes.
//!
//! Every slice and terminal object is
//! `magic(8) | content_len u32 | content | certificate section`, big-endian.
//! The content section is what names commit to (`h = SHA-256(content)`) and
//! what confirmation compares; the certificate section may differ between
//! uploaders (any valid certificate).
//!
//! ```text
//! leaves content   = segment u128 | from u64 | to u64 | leaves u32 (= to - from) × 32 bytes
//!                    (each a record digest over bytes and masking class, CONTRACT §5a)
//!                    | links u32 × (u32 len, history link envelope)          links with at ∈ [from, to)
//! leaves cert      = u32 len, Committed bytes | shares
//! records content  = segment u128 | from u64 | to u64 | records u32 × (at u64, masking u8, u32 len, bytes)
//! records cert     = empty (records are checked against leaves)
//! terminal content = segment u128 | at u64 | links u32 × (u32 len, history link envelope)
//!                    links with at == terminal.at, through the certified one
//! terminal cert    = as leaves cert
//! shares           = u16 count × (keeper u128, round_size u32, index u32,
//!                    path u8 count × 32 bytes, signature 64 bytes)
//! ```
//!
//! Root and hint objects are bare segment-genesis bytes.
//!
//! Version 2 of the leaves and records objects (`LKALEAF2`, `LKARECD2`)
//! binds each record's masking class: a leaf is
//! `attest::record_digest(bytes, masking)`, and a records slice stores the
//! bit (0 or 1; any other value fails to decode) so a reader can recompute
//! the leaf. Version 1 objects are not read.

use crate::stream::Body;
use bytes::{Bytes, BytesMut};
use journal_history::attest::{Certificate, Committed, Leaf, Link as Envelope};
use journal_history::{Digest, KeeperId, Lsn, Share, StreamId};
use sha2::{Digest as _, Sha256};

const LEAVES_MAGIC: &[u8; 8] = b"LKALEAF2";
const RECORDS_MAGIC: &[u8; 8] = b"LKARECD2";
const TERMINAL_MAGIC: &[u8; 8] = b"LKATERM1";

/// Largest object accepted on read, to bound memory on hostile bytes.
pub const MAX_OBJECT_BYTES: usize = 1 << 30;

pub fn sha256(bytes: &[u8]) -> Digest {
    Sha256::digest(bytes).into()
}

/// A decoded leaves slice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LeavesSlice {
    pub segment: StreamId,
    pub from: Lsn,
    pub to: Lsn,
    pub leaves: Vec<Leaf>,
    pub links: Vec<Envelope>,
    pub certificate: Certificate,
}

/// A decoded records slice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordsSlice {
    pub segment: StreamId,
    pub from: Lsn,
    pub to: Lsn,
    pub records: Vec<(Lsn, Body)>,
}

/// A decoded terminal object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalObject {
    pub segment: StreamId,
    pub at: Lsn,
    pub links: Vec<Envelope>,
    pub certificate: Certificate,
}

/// An encoded object and the digest of its content section.
pub struct Encoded {
    pub bytes: Bytes,
    pub content: Digest,
}

// ---------------------------------------------------------------- content

pub fn leaves_content(
    segment: StreamId,
    from: Lsn,
    to: Lsn,
    leaves: &[Leaf],
    links: &[Envelope],
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(36 + leaves.len() * 32);
    put_u128(&mut out, segment.0);
    put_u64(&mut out, from.0);
    put_u64(&mut out, to.0);
    put_u32(&mut out, u32::try_from(leaves.len()).ok()?);
    for leaf in leaves {
        out.extend_from_slice(&leaf.payload_sha256);
    }
    put_links(&mut out, links)?;
    Some(out)
}

pub fn records_content(
    segment: StreamId,
    from: Lsn,
    to: Lsn,
    records: &[(Lsn, Body)],
) -> Option<Vec<u8>> {
    let size: usize = records.iter().map(|(_, record)| 13 + record.len()).sum();
    let mut out = Vec::with_capacity(36 + size);
    put_u128(&mut out, segment.0);
    put_u64(&mut out, from.0);
    put_u64(&mut out, to.0);
    put_u32(&mut out, u32::try_from(records.len()).ok()?);
    for (at, record) in records {
        put_u64(&mut out, at.0);
        out.push(u8::from(record.masking));
        put_u32(&mut out, u32::try_from(record.len()).ok()?);
        out.extend_from_slice(&record.bytes);
    }
    Some(out)
}

pub fn terminal_content(segment: StreamId, at: Lsn, links: &[Envelope]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    put_u128(&mut out, segment.0);
    put_u64(&mut out, at.0);
    put_links(&mut out, links)?;
    Some(out)
}

fn put_links(out: &mut Vec<u8>, links: &[Envelope]) -> Option<()> {
    put_u32(out, u32::try_from(links.len()).ok()?);
    for link in links {
        let bytes = link.bytes().ok()?;
        put_u32(out, u32::try_from(bytes.len()).ok()?);
        out.extend_from_slice(&bytes);
    }
    Some(())
}

// ---------------------------------------------------------------- objects

fn frame(magic: &[u8; 8], content: &[u8], certificate: Option<&Certificate>) -> Option<Encoded> {
    let mut out = BytesMut::with_capacity(12 + content.len() + 256);
    out.extend_from_slice(magic);
    out.extend_from_slice(&u32::try_from(content.len()).ok()?.to_be_bytes());
    out.extend_from_slice(content);
    if let Some(certificate) = certificate {
        let mut tail = Vec::new();
        put_certificate(&mut tail, certificate)?;
        out.extend_from_slice(&tail);
    }
    Some(Encoded {
        bytes: out.freeze(),
        content: sha256(content),
    })
}

pub fn encode_leaves(content: &[u8], certificate: &Certificate) -> Option<Encoded> {
    frame(LEAVES_MAGIC, content, Some(certificate))
}

pub fn encode_records(content: &[u8]) -> Option<Encoded> {
    frame(RECORDS_MAGIC, content, None)
}

pub fn encode_terminal(content: &[u8], certificate: &Certificate) -> Option<Encoded> {
    frame(TERMINAL_MAGIC, content, Some(certificate))
}

/// Splits an object into `(content, certificate section)` after checking
/// its magic. The caller compares `sha256(content)` with the name's tag.
pub fn split<'a>(magic: &[u8; 8], bytes: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    if bytes.len() > MAX_OBJECT_BYTES {
        return None;
    }
    let rest = bytes.strip_prefix(magic.as_slice())?;
    let (len, rest) = rest.split_first_chunk::<4>()?;
    let len = u32::from_be_bytes(*len) as usize;
    (rest.len() >= len).then(|| rest.split_at(len))
}

pub fn decode_leaves(bytes: &[u8]) -> Option<(LeavesSlice, Digest)> {
    let (content, tail) = split(LEAVES_MAGIC, bytes)?;
    let mut input = Input(content);
    let segment = StreamId(input.u128()?);
    let from = Lsn(input.u64()?);
    let to = Lsn(input.u64()?);
    let count = input.u32()? as usize;
    if count as u64 != to.0.checked_sub(from.0)? {
        return None;
    }
    let mut leaves = Vec::with_capacity(count.min(input.0.len() / 32));
    for _ in 0..count {
        leaves.push(Leaf {
            payload_sha256: input.array()?,
        });
    }
    let links = take_links(&mut input)?;
    input.finish()?;
    let mut tail = Input(tail);
    let certificate = take_certificate(&mut tail)?;
    tail.finish()?;
    Some((
        LeavesSlice {
            segment,
            from,
            to,
            leaves,
            links,
            certificate,
        },
        sha256(content),
    ))
}

pub fn decode_records(bytes: &[u8]) -> Option<(RecordsSlice, Digest)> {
    let (content, tail) = split(RECORDS_MAGIC, bytes)?;
    if !tail.is_empty() {
        return None;
    }
    let mut input = Input(content);
    let segment = StreamId(input.u128()?);
    let from = Lsn(input.u64()?);
    let to = Lsn(input.u64()?);
    let count = input.u32()? as usize;
    let mut records = Vec::with_capacity(count.min(input.0.len() / 13));
    for _ in 0..count {
        let at = Lsn(input.u64()?);
        let masking = match input.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let len = input.u32()? as usize;
        let bytes = Bytes::copy_from_slice(input.take(len)?);
        records.push((at, Body { bytes, masking }));
    }
    input.finish()?;
    // Records are contiguous, strictly inside (from, to], and end at `to`.
    let contiguous = records
        .windows(2)
        .all(|pair| pair[1].0.0 == pair[0].0.0 + 1);
    let inside = records
        .first()
        .is_none_or(|(first, _)| first.0 > from.0)
        && records.last().is_none_or(|(last, _)| *last == to);
    (from < to && contiguous && inside).then(|| {
        (
            RecordsSlice {
                segment,
                from,
                to,
                records,
            },
            sha256(content),
        )
    })
}

pub fn decode_terminal(bytes: &[u8]) -> Option<(TerminalObject, Digest)> {
    let (content, tail) = split(TERMINAL_MAGIC, bytes)?;
    let mut input = Input(content);
    let segment = StreamId(input.u128()?);
    let at = Lsn(input.u64()?);
    let links = take_links(&mut input)?;
    input.finish()?;
    let mut tail = Input(tail);
    let certificate = take_certificate(&mut tail)?;
    tail.finish()?;
    Some((
        TerminalObject {
            segment,
            at,
            links,
            certificate,
        },
        sha256(content),
    ))
}

fn take_links(input: &mut Input<'_>) -> Option<Vec<Envelope>> {
    let count = input.u32()? as usize;
    let mut links = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let len = input.u32()? as usize;
        links.push(Envelope::decode(input.take(len)?).ok()?);
    }
    Some(links)
}

// ---------------------------------------------------------------- certificates

fn put_certificate(out: &mut Vec<u8>, certificate: &Certificate) -> Option<()> {
    let statement = certificate.statement.bytes();
    put_u32(out, u32::try_from(statement.len()).ok()?);
    out.extend_from_slice(&statement);
    out.extend_from_slice(&u16::try_from(certificate.shares.len()).ok()?.to_be_bytes());
    for share in &certificate.shares {
        put_u128(out, share.keeper.0);
        put_u32(out, share.round_size);
        put_u32(out, share.index);
        out.push(u8::try_from(share.path.len()).ok()?);
        for node in &share.path {
            out.extend_from_slice(node);
        }
        out.extend_from_slice(&share.signature);
    }
    Some(())
}

fn take_certificate(input: &mut Input<'_>) -> Option<Certificate> {
    let len = input.u32()? as usize;
    let statement = Committed::decode(input.take(len)?).ok()?;
    let count = u16::from_be_bytes(input.array()?) as usize;
    let mut shares = Vec::with_capacity(count);
    for _ in 0..count {
        let keeper = KeeperId(input.u128()?);
        let round_size = input.u32()?;
        let index = input.u32()?;
        let nodes = input.u8()? as usize;
        let mut path = Vec::with_capacity(nodes);
        for _ in 0..nodes {
            path.push(input.array()?);
        }
        let signature = input.array()?;
        shares.push(Share {
            keeper,
            round_size,
            index,
            path,
            signature,
        });
    }
    Some(Certificate { statement, shares })
}

// ---------------------------------------------------------------- primitives

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u128(out: &mut Vec<u8>, value: u128) {
    out.extend_from_slice(&value.to_be_bytes());
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        if self.0.len() < len {
            return None;
        }
        let (head, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.array()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.array()?))
    }

    fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.array()?))
    }

    fn finish(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}
