use std::io;

use bytes::{Buf, Bytes};

use super::MAX_FRAME_BYTES;
use super::layout;

const MAGIC: [u8; 4] = *b"LKW1";
const LENGTH_BYTES: usize = 4;
const CHECKSUM_BYTES: usize = 4;
pub(super) const OVERHEAD: usize = LENGTH_BYTES + MAGIC.len() + CHECKSUM_BYTES;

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
            limit: MAX_FRAME_BYTES - OVERHEAD,
        }
    }

    pub fn frame() -> Self {
        let mut bytes = vec![0; LENGTH_BYTES];
        bytes.extend_from_slice(&MAGIC);
        Self {
            bytes,
            limit: MAX_FRAME_BYTES - CHECKSUM_BYTES,
        }
    }

    pub fn finish_body(self) -> Bytes {
        self.bytes.into()
    }

    pub fn finish_frame(mut self) -> Bytes {
        let crc = crc32fast::hash(&self.bytes[LENGTH_BYTES..]);
        self.bytes.extend_from_slice(&crc.to_be_bytes());
        let len = (self.bytes.len() - LENGTH_BYTES) as u32;
        self.bytes[..LENGTH_BYTES].copy_from_slice(&len.to_be_bytes());
        self.bytes.into()
    }

    fn reserve(&self, len: usize) -> io::Result<()> {
        if len <= self.limit - self.bytes.len() {
            Ok(())
        } else {
            Err(invalid("kwire frame too large"))
        }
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

    pub fn u64(&mut self, value: u64) -> io::Result<()> {
        self.put(&value.to_be_bytes())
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
        self.reserve(layout::ENTRY_HEADER_BYTES.saturating_add(body.len()))?;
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
    pub fn body(bytes: Bytes) -> io::Result<Self> {
        if bytes.len() > MAX_FRAME_BYTES - OVERHEAD {
            return Err(invalid("kwire body too large"));
        }
        Ok(Self { bytes })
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
