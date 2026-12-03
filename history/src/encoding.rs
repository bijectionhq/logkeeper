//! Canonical decoding limits shared outside `attest`.

/// Most hashes in one Merkle path: a tree of at most 2^64 leaves.
pub(crate) const MAX_PATH: usize = 64;
