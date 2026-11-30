//! Big-endian canonical encodings. Every signed or hashed form is built here,
//! and every decoder refuses trailing bytes and oversized fields.

use crate::{Digest, ProofError};

pub(crate) fn put_u8(out: &mut Vec<u8>, value: u8) {
    out.push(value);
}

pub(crate) fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub(crate) fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub(crate) fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

pub(crate) fn put_u128(out: &mut Vec<u8>, value: u128) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// A byte string with a `u16` length.
pub(crate) fn put_short(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u16(out, bytes.len().try_into().expect("short field fits u16"));
    out.extend_from_slice(bytes);
}

/// A byte string with a `u32` length.
pub(crate) fn put_long(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(out, bytes.len().try_into().expect("long field fits u32"));
    out.extend_from_slice(bytes);
}

/// Most hashes in one Merkle path: a tree of at most 2^64 leaves.
pub(crate) const MAX_PATH: usize = 64;

pub(crate) fn put_path(out: &mut Vec<u8>, path: &[Digest]) {
    put_u8(out, path.len().try_into().expect("path fits u8"));
    for hash in path {
        out.extend_from_slice(hash);
    }
}

/// A cursor over canonical bytes.
pub(crate) struct Take<'a>(&'a [u8]);

impl<'a> Take<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub(crate) fn remaining(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn bytes(&mut self, len: usize) -> Result<&'a [u8], ProofError> {
        if len > self.0.len() {
            return Err(ProofError::Encoding);
        }
        let (head, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(head)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], ProofError> {
        Ok(self.bytes(N)?.try_into().expect("exact length"))
    }

    pub(crate) fn u8(&mut self) -> Result<u8, ProofError> {
        Ok(self.array::<1>()?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, ProofError> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, ProofError> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, ProofError> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    pub(crate) fn u128(&mut self) -> Result<u128, ProofError> {
        Ok(u128::from_be_bytes(self.array()?))
    }

    pub(crate) fn short(&mut self) -> Result<&'a [u8], ProofError> {
        let len = self.u16()?.into();
        self.bytes(len)
    }

    pub(crate) fn long(&mut self) -> Result<&'a [u8], ProofError> {
        let len = self.u32()? as usize;
        self.bytes(len)
    }

    pub(crate) fn path(&mut self) -> Result<Vec<Digest>, ProofError> {
        let len = self.u8()? as usize;
        if len > MAX_PATH {
            return Err(ProofError::Encoding);
        }
        (0..len).map(|_| self.array()).collect()
    }

    /// Requires `prefix` next, such as a domain string.
    pub(crate) fn expect(&mut self, prefix: &[u8]) -> Result<(), ProofError> {
        if self.bytes(prefix.len())? != prefix {
            return Err(ProofError::Encoding);
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<(), ProofError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(ProofError::Encoding)
        }
    }
}
