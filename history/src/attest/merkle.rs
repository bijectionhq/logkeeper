//! RFC 6962 tree proofs over the hash algorithm supplied by the verifier.
use sha2::{Digest as _, Sha256};

use crate::{Digest, ProofError};

#[path = "merkle_layout.rs"]
mod layout;

#[path = "merkle_fold.rs"]
mod fold;
#[path = "merkle_tree.rs"]
mod tree;

pub use fold::Parent;

pub trait Hasher: Parent {
    fn hash(bytes: &[u8]) -> Digest;
    fn empty() -> Digest;
    fn leaf(bytes: &[u8]) -> Digest;
}

pub struct Sha256Tree;

impl Hasher for Sha256Tree {
    fn hash(bytes: &[u8]) -> Digest {
        Sha256::digest(bytes).into()
    }

    fn empty() -> Digest {
        crate::merkle::empty_root()
    }

    fn leaf(bytes: &[u8]) -> Digest {
        crate::merkle::leaf_hash(bytes)
    }
}

impl Parent for Sha256Tree {
    fn parent(left: Digest, right: Digest) -> Digest {
        let mut hash = Sha256::new();
        hash.update([1]);
        hash.update(left);
        hash.update(right);
        hash.finalize().into()
    }
}

pub fn root<H: Hasher>(hashes: &[Digest]) -> Digest {
    if hashes.is_empty() {
        H::empty()
    } else {
        tree::nonempty_root::<H>(hashes)
    }
}

/// The leaf-first sibling path of a zero-based leaf index.
pub fn path<H: Hasher>(hashes: &[Digest], index: usize) -> Option<Vec<Digest>> {
    (index < hashes.len()).then(|| tree::produced_path::<H>(hashes, index))
}

pub fn root_from_path<H: Hasher>(
    at: u64,
    leaf: Digest,
    size: u64,
    path: &[Digest],
) -> Result<Digest, ProofError> {
    if at == 0 || at > size {
        return Err(ProofError::Position);
    }
    let (root, rest) =
        fold::inclusion_root::<H>(at - 1, size, leaf, path).ok_or(ProofError::Path)?;
    if !layout::path_consumed(rest.len() as u64) {
        return Err(ProofError::Path);
    }
    Ok(root)
}

/// Checks the leaf-first consistency proof for two tree roots.
pub fn verify_consistency<H: Hasher>(
    earlier: u64,
    later: u64,
    first: Digest,
    last: Digest,
    path: &[Digest],
) -> Result<(), ProofError> {
    if earlier > later {
        return Err(ProofError::Position);
    }
    if earlier == 0 {
        return if first == H::empty() && layout::path_consumed(path.len() as u64) {
            Ok(())
        } else {
            Err(ProofError::Path)
        };
    }

    let (roots, rest) =
        fold::consistency_roots::<H>(earlier, later, Some(first), path).ok_or(ProofError::Path)?;
    if roots != (first, last) || !layout::path_consumed(rest.len() as u64) {
        return Err(ProofError::Path);
    }
    Ok(())
}
