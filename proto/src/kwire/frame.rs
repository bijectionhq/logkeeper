//! The keeper frame: one logical message in one physical frame, or split
//! into continuation frames when it is larger than a frame. Every physical
//! frame is `length u32 ‖ "LKW1" ‖ content ‖ crc32 u32`; a continuation's
//! content starts with `0xff ‖ total u64 ‖ offset u64 ‖ message crc32 u32`.
//!
//! Pure bytes: [`physical_frames`] lays a message out, [`frame_len`] and
//! [`Decoder::frame`] check one frame read from a socket, and [`assemble`]
//! reassembles a message. `logkeeper_net::kwire` does the reading and writing.

use std::io;

use bytes::{Buf, Bytes};

use super::{MAX_FRAME_BYTES, layout};

const MAGIC: [u8; 4] = *b"LKW1";
const LENGTH_BYTES: usize = 4;
const CHECKSUM_BYTES: usize = 4;
const HEADER_BYTES: usize = LENGTH_BYTES + MAGIC.len();
const OVERHEAD: usize = HEADER_BYTES + CHECKSUM_BYTES;
const MAX_BODY_BYTES: usize = MAX_FRAME_BYTES - OVERHEAD;
const FRAGMENT: u8 = 0xff;
const FRAGMENT_HEADER_BYTES: usize = 1 + 8 + 8 + 4;
const MAX_FRAGMENT_BYTES: usize = MAX_BODY_BYTES - FRAGMENT_HEADER_BYTES;

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) struct Encoder {
    bytes: Vec<u8>,
    limit: usize,
}

impl Encoder {
    pub fn body() -> Self {
        Self {
            bytes: Vec::new(),
            limit: isize::MAX as usize,
        }
    }

    pub fn frame() -> Self {
        Self {
            bytes: vec![0; HEADER_BYTES],
            limit: MAX_FRAME_BYTES - CHECKSUM_BYTES,
        }
    }

    pub fn finish_body(self) -> Bytes {
        self.bytes.into()
    }

    pub fn finish_frame(mut self) -> Bytes {
        let body = &self.bytes[HEADER_BYTES..];
        let header = physical_header(body.len());
        let crc = physical_checksum(&[], body);
        self.bytes[..HEADER_BYTES].copy_from_slice(&header);
        self.bytes.extend_from_slice(&crc);
        self.bytes.into()
    }

    fn reserve(&mut self, len: usize) -> io::Result<()> {
        if len > self.limit - self.bytes.len() {
            return Err(invalid("kwire message exceeds its size limit"));
        }
        self.bytes.try_reserve(len).map_err(io::Error::other)
    }

    pub fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.reserve(bytes.len())?;
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    pub fn u8(&mut self, value: u8) -> io::Result<()> {
        self.put(&[value])
    }

    pub fn u32(&mut self, value: u32) -> io::Result<()> {
        self.put(&value.to_be_bytes())
    }

    pub fn count(&mut self, count: usize) -> io::Result<()> {
        self.u32(
            count
                .try_into()
                .map_err(|_| invalid("kwire count too large"))?,
        )
    }

    pub fn blob(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.count(bytes.len())?;
        self.put(bytes)
    }

}

/// The content of one physical frame, or of one reassembled logical message,
/// read field by field.
pub struct Decoder {
    bytes: Bytes,
}

impl Decoder {
    pub fn body(bytes: Bytes) -> Self {
        Self { bytes }
    }

    pub fn frame(frame: Bytes) -> io::Result<Self> {
        if frame.len() <= OVERHEAD || frame.len() > MAX_FRAME_BYTES {
            return Err(invalid("invalid kwire frame length"));
        }
        let mut frame = Self { bytes: frame };
        let len = frame.u32()?;
        if !layout::length_matches(len, frame.bytes.len()) {
            return Err(invalid("kwire length does not match the frame"));
        }
        let content_len = len as usize - CHECKSUM_BYTES;
        let content = frame.bytes.split_to(content_len);
        if !layout::checksum_matches(frame.u32()?, crc32fast::hash(&content)) {
            return Err(invalid("kwire checksum mismatch"));
        }
        let mut content = Self { bytes: content };
        if content.fixed::<4>()? != MAGIC {
            return Err(invalid("unknown kwire version"));
        }
        Ok(content)
    }

    pub fn tag(&self) -> io::Result<u8> {
        self.bytes
            .first()
            .copied()
            .ok_or_else(|| invalid("missing kwire tag"))
    }

    pub fn take(&mut self, len: usize) -> io::Result<Bytes> {
        if len > self.bytes.len() {
            return Err(invalid("truncated kwire field"));
        }
        Ok(self.bytes.split_to(len))
    }

    pub fn fixed<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (value, rest) =
            layout::take(&self.bytes).ok_or_else(|| invalid("truncated kwire field"))?;
        let used = self.bytes.len() - rest.len();
        self.bytes.advance(used);
        Ok(value)
    }

    pub fn u8(&mut self) -> io::Result<u8> {
        Ok(self.fixed::<1>()?[0])
    }

    pub fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.fixed()?))
    }

    pub fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.fixed()?))
    }

    pub fn blob(&mut self) -> io::Result<Bytes> {
        let len = self.u32()? as usize;
        self.take(len)
    }

    pub fn finish(self) -> io::Result<()> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(invalid("trailing kwire bytes"))
        }
    }
}

fn physical_header(body_len: usize) -> [u8; HEADER_BYTES] {
    let len = (MAGIC.len() + body_len + CHECKSUM_BYTES) as u32;
    let mut header = [0; HEADER_BYTES];
    header[..LENGTH_BYTES].copy_from_slice(&len.to_be_bytes());
    header[LENGTH_BYTES..].copy_from_slice(&MAGIC);
    header
}

fn physical_checksum(prefix: &[u8], body: &[u8]) -> [u8; CHECKSUM_BYTES] {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&MAGIC);
    crc.update(prefix);
    crc.update(body);
    crc.finalize().to_be_bytes()
}

/// One physical frame of a message, as the four byte runs written in order:
/// the header, a continuation's fragment header (empty for a whole message),
/// the payload, and the checksum.
pub struct PhysicalFrame<'a> {
    header: [u8; HEADER_BYTES],
    fragment: [u8; FRAGMENT_HEADER_BYTES],
    fragment_len: usize,
    payload: &'a [u8],
    crc: [u8; CHECKSUM_BYTES],
}

impl<'a> PhysicalFrame<'a> {
    fn new(prefix: &[u8], payload: &'a [u8]) -> Self {
        let mut fragment = [0; FRAGMENT_HEADER_BYTES];
        fragment[..prefix.len()].copy_from_slice(prefix);
        Self {
            header: physical_header(prefix.len() + payload.len()),
            fragment,
            fragment_len: prefix.len(),
            payload,
            crc: physical_checksum(prefix, payload),
        }
    }

    /// The frame's bytes, in the order they go on the wire.
    pub fn parts(&self) -> [&[u8]; 4] {
        [
            &self.header,
            &self.fragment[..self.fragment_len],
            self.payload,
            &self.crc,
        ]
    }
}

/// Lay out one logical message without changing its canonical body
/// encoding: one physical frame when it fits, else continuation frames.
pub fn physical_frames(body: &[u8]) -> Vec<PhysicalFrame<'_>> {
    if body.len() <= MAX_BODY_BYTES {
        return vec![PhysicalFrame::new(&[], body)];
    }
    let total = (body.len() as u64).to_be_bytes();
    let checksum = crc32fast::hash(body).to_be_bytes();
    let mut offset = 0usize;
    body.chunks(MAX_FRAGMENT_BYTES)
        .map(|chunk| {
            let mut header = [FRAGMENT; FRAGMENT_HEADER_BYTES];
            header[1..9].copy_from_slice(&total);
            header[9..17].copy_from_slice(&(offset as u64).to_be_bytes());
            header[17..].copy_from_slice(&checksum);
            offset += chunk.len();
            PhysicalFrame::new(&header, chunk)
        })
        .collect()
}

/// The whole length of a physical frame whose leading length field is
/// `len`, the field included; an error for a length no frame may have. The
/// reader then reads the rest and checks it with [`Decoder::frame`].
pub fn frame_len(len: u32) -> io::Result<usize> {
    let len = len as usize;
    if len <= OVERHEAD - LENGTH_BYTES || len > MAX_FRAME_BYTES - LENGTH_BYTES {
        return Err(invalid("invalid kwire frame length"));
    }
    Ok(len + LENGTH_BYTES)
}

/// Where reassembling a logical message stands after a physical frame.
pub enum Assembly {
    /// A complete message that passed every integrity check.
    Message(Decoder),
    /// More continuation frames are due; give the next to
    /// [`Reassembly::push`].
    Partial(Reassembly),
}

/// A logical message being reassembled from continuation frames.
pub struct Reassembly {
    total: usize,
    checksum: u32,
    body: Vec<u8>,
    crc: crc32fast::Hasher,
}

/// Start a message at its first physical frame. Returns a message only once
/// it has passed all integrity checks.
pub fn assemble(first: Decoder) -> io::Result<Assembly> {
    if first.tag()? != FRAGMENT {
        return Ok(Assembly::Message(first));
    }
    let fragment = Fragment::decode(first)?;
    let total = fragment.total;
    if total <= MAX_BODY_BYTES || total > isize::MAX as usize {
        return Err(invalid("invalid kwire fragmented message length"));
    }
    Reassembly {
        total,
        checksum: fragment.checksum,
        body: Vec::new(),
        crc: crc32fast::Hasher::new(),
    }
    .accept(fragment)
}

impl Reassembly {
    /// The next physical frame of the message.
    pub fn push(self, frame: Decoder) -> io::Result<Assembly> {
        let fragment = Fragment::decode(frame)?;
        self.accept(fragment)
    }

    fn accept(mut self, fragment: Fragment) -> io::Result<Assembly> {
        let remaining = self.total - self.body.len();
        if fragment.total != self.total
            || fragment.checksum != self.checksum
            || fragment.offset != self.body.len()
            || fragment.payload.len() != remaining.min(MAX_FRAGMENT_BYTES)
        {
            return Err(invalid("invalid kwire fragment sequence"));
        }
        self.body
            .try_reserve(fragment.payload.len())
            .map_err(io::Error::other)?;
        self.crc.update(&fragment.payload);
        self.body.extend_from_slice(&fragment.payload);

        if self.body.len() == self.total {
            if !layout::checksum_matches(self.checksum, self.crc.finalize()) {
                return Err(invalid("kwire fragmented message checksum mismatch"));
            }
            return Ok(Assembly::Message(Decoder::body(self.body.into())));
        }
        Ok(Assembly::Partial(self))
    }
}

struct Fragment {
    total: usize,
    offset: usize,
    checksum: u32,
    payload: Bytes,
}

impl Fragment {
    fn decode(mut input: Decoder) -> io::Result<Self> {
        if input.u8()? != FRAGMENT {
            return Err(invalid("expected a kwire continuation frame"));
        }
        let total = usize::try_from(input.u64()?)
            .map_err(|_| invalid("kwire fragmented message length is too large"))?;
        let offset = usize::try_from(input.u64()?)
            .map_err(|_| invalid("kwire fragment offset is too large"))?;
        let checksum = input.u32()?;
        Ok(Self {
            total,
            offset,
            checksum,
            payload: input.bytes,
        })
    }
}
