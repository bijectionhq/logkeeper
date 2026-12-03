//! Big-endian canonical decoding shared outside `attest`. Every decoder
//! refuses trailing bytes and oversized fields.

use crate::ProofError;

/// Most hashes in one Merkle path: a tree of at most 2^64 leaves.
pub(crate) const MAX_PATH: usize = 64;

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

    pub(crate) fn u128(&mut self) -> Result<u128, ProofError> {
        Ok(u128::from_be_bytes(self.array()?))
    }
}
