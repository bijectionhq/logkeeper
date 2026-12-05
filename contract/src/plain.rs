//! Position-bound commitments to caller-supplied plaintext evidence.

use sha2::{Digest, Sha256};

use crate::segment::{BatchSeal, Digest32, Lsn, MAX_APPEND_RECORDS, SegmentHeader};

/// SHA-256 of `logkeeper/plain-empty/v1\0`, used for an empty batch.
pub const EMPTY_PLAIN_ROOT: Digest32 = [
    0x13, 0xef, 0x1a, 0xe7, 0xd1, 0x40, 0xae, 0xda, 0x90, 0xa0, 0xd4, 0x7f, 0xb2, 0x33, 0xb6, 0xcb,
    0xc7, 0xc3, 0x2a, 0xba, 0x52, 0xd7, 0xca, 0x85, 0x3a, 0x4d, 0x9d, 0x5b, 0xdf, 0x9f, 0x67, 0x9b,
];

fn leaf(at: Lsn, commit: &Digest32) -> Digest32 {
    let mut hash = Sha256::new();
    hash.update(b"logkeeper/plain-leaf/v1\0");
    hash.update(at.0.to_be_bytes());
    hash.update(commit);
    hash.finalize().into()
}

fn node(left: &Digest32, right: &Digest32) -> Digest32 {
    let mut hash = Sha256::new();
    hash.update(b"logkeeper/plain-node/v1\0");
    hash.update(left);
    hash.update(right);
    hash.finalize().into()
}

// RFC 6962: for n > 1, split at the largest power of two strictly below n.
fn split(size: usize) -> usize {
    size.next_power_of_two() / 2
}

fn root(leaves: &[Digest32]) -> Digest32 {
    match leaves {
        [] => EMPTY_PLAIN_ROOT,
        [only] => *only,
        _ => {
            let (left, right) = leaves.split_at(split(leaves.len()));
            node(&root(left), &root(right))
        }
    }
}

fn leaves(first: Lsn, commits: impl ExactSizeIterator<Item = Digest32>) -> Option<Vec<Digest32>> {
    let len = commits.len();
    if len > MAX_APPEND_RECORDS || (len > 0 && first.0.checked_add((len - 1) as u64).is_none()) {
        return None;
    }
    Some(
        commits
            .enumerate()
            .map(|(i, commit)| leaf(Lsn(first.0 + i as u64), &commit))
            .collect(),
    )
}

/// Merkle root of the ordered commitments starting at `first`. Empty input
/// yields [`EMPTY_PLAIN_ROOT`]. Returns `None` if the batch is too large
/// or its last position overflows.
pub fn plain_root(
    first: Lsn,
    commits: impl ExactSizeIterator<Item = Digest32>,
) -> Option<Digest32> {
    Some(root(&leaves(first, commits)?))
}

/// A zero-based batch index and the sibling hashes from leaf to root.
/// The signed batch span determines the tree size and sibling directions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlainCommitmentPath {
    pub index: u64,
    pub siblings: Vec<Digest32>,
}

fn collect_path(leaves: &[Digest32], index: usize, siblings: &mut Vec<Digest32>) {
    if leaves.len() == 1 {
        return;
    }
    let cut = split(leaves.len());
    let (left, right) = leaves.split_at(cut);
    if index < cut {
        collect_path(left, index, siblings);
        siblings.push(root(right));
    } else {
        collect_path(right, index - cut, siblings);
        siblings.push(root(left));
    }
}

fn fold_path(
    size: usize,
    index: usize,
    hash: Digest32,
    siblings: &mut impl Iterator<Item = Digest32>,
) -> Option<Digest32> {
    if size == 1 {
        return Some(hash);
    }
    let cut = split(size);
    if index < cut {
        let left = fold_path(cut, index, hash, siblings)?;
        Some(node(&left, &siblings.next()?))
    } else {
        let right = fold_path(size - cut, index - cut, hash, siblings)?;
        Some(node(&siblings.next()?, &right))
    }
}

/// A signed batch and its ordered opaque commitments. A holder can produce
/// paths without the ciphertext, plaintext, or encryption key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlainBatch {
    pub seal: BatchSeal,
    pub commits: Vec<Digest32>,
}

impl PlainBatch {
    /// Builds the path for `at` when the commitments match the seal.
    pub fn path(&self, at: Lsn) -> Option<PlainCommitmentPath> {
        let index = self.seal.plain_index(at)?;
        let first = Lsn(self.seal.previous_last.0 + 1);
        let leaves = leaves(first, self.commits.iter().copied())?;
        if leaves.len() != self.seal.plain_count()? || root(&leaves) != self.seal.plain_root {
            return None;
        }
        let mut siblings = Vec::new();
        collect_path(&leaves, index, &mut siblings);
        Some(PlainCommitmentPath {
            index: index as u64,
            siblings,
        })
    }
}

impl BatchSeal {
    pub(crate) fn plain_count(&self) -> Option<usize> {
        let count = self.last.0.checked_sub(self.previous_last.0)?;
        (count <= MAX_APPEND_RECORDS as u64).then_some(count as usize)
    }

    fn plain_index(&self, at: Lsn) -> Option<usize> {
        let index = at.0.checked_sub(self.previous_last.0.checked_add(1)?)?;
        (index < self.plain_count()? as u64).then_some(index as usize)
    }

    /// Checks the ordered commitment vector against the signed batch span
    /// and root. Callers verify the seal's signature separately.
    pub fn matches_plain_commits(&self, commits: impl ExactSizeIterator<Item = Digest32>) -> bool {
        if self.plain_count() != Some(commits.len()) {
            return false;
        }
        if commits.len() == 0 {
            return self.plain_root == EMPTY_PLAIN_ROOT;
        }
        plain_root(Lsn(self.previous_last.0 + 1), commits) == Some(self.plain_root)
    }

    /// Verifies the commitment at `at` and the batch signature under
    /// `genesis.segment_key`. The caller supplies the authorized genesis and
    /// checks that its plaintext evidence opens `commit`. No `K_S` is needed.
    pub fn verifies_plain_commitment(
        &self,
        genesis: &SegmentHeader,
        at: Lsn,
        commit: &Digest32,
        path: &PlainCommitmentPath,
    ) -> bool {
        let Some(index) = self.plain_index(at) else {
            return false;
        };
        if path.index != index as u64
            || !genesis.well_formed()
            || !self.span_valid(genesis.base)
            || !self.verifies_batch(genesis)
        {
            return false;
        }
        let mut siblings = path.siblings.iter().copied();
        fold_path(
            self.plain_count().expect("checked by plain_index"),
            index,
            leaf(at, commit),
            &mut siblings,
        ) == Some(self.plain_root)
            && siblings.next().is_none()
    }
}
