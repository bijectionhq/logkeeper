use std::io;

use bytes::{Buf, Bytes};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    MAX_FRAME_BYTES, Reply, Request,
    codec::{read_reply_body, read_request_body, write_reply_body, write_request_body},
    layout,
};

const MAGIC: [u8; 4] = *b"LKW1";
const LENGTH_BYTES: usize = 4;
const CHECKSUM_BYTES: usize = 4;
const HEADER_BYTES: usize = LENGTH_BYTES + MAGIC.len();
const OVERHEAD: usize = HEADER_BYTES + CHECKSUM_BYTES;
const MAX_BODY_BYTES: usize = MAX_FRAME_BYTES - OVERHEAD;
const FRAGMENT: u8 = 0xff;
const FRAGMENT_HEADER_BYTES: usize = 1 + 8 + 8 + 4;
const MAX_FRAGMENT_BYTES: usize = MAX_BODY_BYTES - FRAGMENT_HEADER_BYTES;

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) struct Encoder {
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

    pub fn u16(&mut self, value: u16) -> io::Result<()> {
        self.put(&value.to_be_bytes())
    }

    pub fn u32(&mut self, value: u32) -> io::Result<()> {
        self.put(&value.to_be_bytes())
    }

    pub fn u64(&mut self, value: u64) -> io::Result<()> {
        self.reserve(layout::SCALAR_BYTES)?;
        layout::write_scalar(&mut self.bytes, value.to_be_bytes());
        Ok(())
    }

    pub fn u128(&mut self, value: u128) -> io::Result<()> {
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

    pub fn option<T>(
        &mut self,
        value: Option<&T>,
        write: impl FnOnce(&mut Self, &T) -> io::Result<()>,
    ) -> io::Result<()> {
        self.u8(u8::from(value.is_some()))?;
        if let Some(value) = value {
            write(self, value)?;
        }
        Ok(())
    }

    pub fn sequence<T>(
        &mut self,
        values: &[T],
        mut write: impl FnMut(&mut Self, &T) -> io::Result<()>,
    ) -> io::Result<()> {
        self.count(values.len())?;
        for value in values {
            write(self, value)?;
        }
        Ok(())
    }

    pub fn accept_header(&mut self, header: layout::AcceptHeader) -> io::Result<()> {
        self.reserve(layout::ACCEPT_HEADER_BYTES)?;
        layout::write_accept_header(&mut self.bytes, header);
        Ok(())
    }

    pub fn entry(&mut self, tag: u8, body: &[u8]) -> io::Result<()> {
        let size = layout::entry_size(body.len()).ok_or_else(|| invalid("invalid kwire entry"))?;
        self.reserve(size)?;
        if layout::write_entry(&mut self.bytes, tag, body) {
            Ok(())
        } else {
            Err(invalid("invalid kwire entry"))
        }
    }
}

pub(super) struct Decoder {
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

    pub fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_be_bytes(self.fixed()?))
    }

    pub fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.fixed()?))
    }

    pub fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.fixed()?))
    }

    pub fn u128(&mut self) -> io::Result<u128> {
        Ok(u128::from_be_bytes(self.fixed()?))
    }

    pub fn flag(&mut self) -> io::Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("invalid kwire flag")),
        }
    }

    pub fn blob(&mut self) -> io::Result<Bytes> {
        let len = self.u32()? as usize;
        self.take(len)
    }

    pub fn string(&mut self) -> io::Result<String> {
        let bytes = self.blob()?;
        let text = std::str::from_utf8(&bytes).map_err(|_| invalid("invalid kwire UTF-8"))?;
        Ok(text.to_owned())
    }

    pub fn option<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        self.flag()?.then(|| read(self)).transpose()
    }

    pub fn sequence<T>(
        &mut self,
        min_bytes: usize,
        read: impl FnMut(&mut Self) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        let count = self.u32()?;
        self.items(count, min_bytes, read)
    }

    pub fn items<T>(
        &mut self,
        count: u32,
        min_bytes: usize,
        mut read: impl FnMut(&mut Self) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        if count as usize > self.bytes.len() / min_bytes {
            return Err(invalid("kwire count exceeds remaining bytes"));
        }
        let mut items = Vec::new();
        for _ in 0..count {
            items.push(read(self)?);
        }
        Ok(items)
    }

    pub fn accept_header(&mut self) -> io::Result<layout::AcceptHeader> {
        let (header, rest) = layout::read_accept_header(&self.bytes)
            .ok_or_else(|| invalid("invalid kwire Accept header"))?;
        let used = self.bytes.len() - rest.len();
        self.bytes.advance(used);
        Ok(header)
    }

    pub fn entry(&mut self) -> io::Result<(u8, Bytes)> {
        let (tag, body, rest) =
            layout::read_entry(&self.bytes).ok_or_else(|| invalid("invalid kwire entry"))?;
        let body = self.bytes.slice_ref(body);
        let used = self.bytes.len() - rest.len();
        self.bytes.advance(used);
        Ok((tag, body))
    }

    pub fn finish(self) -> io::Result<()> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(invalid("trailing kwire bytes"))
        }
    }
}

/// Write a complete request, using continuation frames for a large message.
pub async fn write_request(
    stream: &mut (impl AsyncWrite + Unpin),
    request: &Request,
) -> io::Result<()> {
    let mut out = Encoder::body();
    write_request_body(&mut out, request)?;
    write_message(stream, out.finish_body()).await
}

/// Read one logical request before allowing the caller to dispatch it.
pub async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Request> {
    read_request_body(read_message(stream).await?)
}

/// Write a complete reply, using continuation frames for a large message.
pub async fn write_reply(stream: &mut (impl AsyncWrite + Unpin), reply: &Reply) -> io::Result<()> {
    let mut out = Encoder::body();
    write_reply_body(&mut out, reply)?;
    write_message(stream, out.finish_body()).await
}

/// Read one logical reply, including any continuation frames.
pub async fn read_reply(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Reply> {
    read_reply_body(read_message(stream).await?)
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

/// Write one logical message without changing its canonical body encoding.
async fn write_message(stream: &mut (impl AsyncWrite + Unpin), body: Bytes) -> io::Result<()> {
    if body.len() <= MAX_BODY_BYTES {
        write_physical_frame(stream, &[], &body).await?;
    } else {
        let total = (body.len() as u64).to_be_bytes();
        let checksum = crc32fast::hash(&body).to_be_bytes();
        let mut offset = 0usize;
        for chunk in body.chunks(MAX_FRAGMENT_BYTES) {
            let mut header = [FRAGMENT; FRAGMENT_HEADER_BYTES];
            header[1..9].copy_from_slice(&total);
            header[9..17].copy_from_slice(&(offset as u64).to_be_bytes());
            header[17..].copy_from_slice(&checksum);
            write_physical_frame(stream, &header, chunk).await?;
            offset += chunk.len();
        }
    }
    stream.flush().await
}

async fn write_physical_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    prefix: &[u8],
    body: &[u8],
) -> io::Result<()> {
    let header = physical_header(prefix.len() + body.len());
    let crc = physical_checksum(prefix, body);
    stream.write_all(&header).await?;
    stream.write_all(prefix).await?;
    stream.write_all(body).await?;
    stream.write_all(&crc).await
}

/// Return only after a complete logical message has passed all integrity checks.
async fn read_message(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Decoder> {
    let first = read_physical_frame(stream).await?;
    if first.tag()? != FRAGMENT {
        return Ok(first);
    }
    let mut fragment = Fragment::decode(first)?;
    let total = fragment.total;
    let checksum = fragment.checksum;
    if total <= MAX_BODY_BYTES || total > isize::MAX as usize {
        return Err(invalid("invalid kwire fragmented message length"));
    }

    let mut body = Vec::new();
    let mut crc = crc32fast::Hasher::new();
    loop {
        let remaining = total - body.len();
        if fragment.total != total
            || fragment.checksum != checksum
            || fragment.offset != body.len()
            || fragment.payload.len() != remaining.min(MAX_FRAGMENT_BYTES)
        {
            return Err(invalid("invalid kwire fragment sequence"));
        }
        body.try_reserve(fragment.payload.len())
            .map_err(io::Error::other)?;
        crc.update(&fragment.payload);
        body.extend_from_slice(&fragment.payload);

        if body.len() == total {
            if !layout::checksum_matches(checksum, crc.finalize()) {
                return Err(invalid("kwire fragmented message checksum mismatch"));
            }
            return Ok(Decoder::body(body.into()));
        }
        fragment = Fragment::decode(read_physical_frame(stream).await?)?;
    }
}

async fn read_physical_frame(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Decoder> {
    let len = stream.read_u32().await? as usize;
    if len <= OVERHEAD - LENGTH_BYTES || len > MAX_FRAME_BYTES - LENGTH_BYTES {
        return Err(invalid("invalid kwire frame length"));
    }

    let mut frame = vec![0; len + LENGTH_BYTES];
    frame[..LENGTH_BYTES].copy_from_slice(&(len as u32).to_be_bytes());
    stream.read_exact(&mut frame[LENGTH_BYTES..]).await?;
    Decoder::frame(frame.into())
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
