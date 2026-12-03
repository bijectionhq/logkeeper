//! An RFC 6962 compact range: the roots of the perfect subtrees covering a
//! tree's leaves, left to right. Lets a reader verify a segment's slices in
//! order without holding every leaf (AR3 `frontier_root`).

use journal_history::Digest;
use journal_history::attest::merkle::{Hasher, Parent, Sha256Tree};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Frontier {
    size: u64,
    nodes: Vec<Digest>,
}

impl Frontier {
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Appends one leaf hash (`Leaf::hash`).
    pub fn push(&mut self, leaf: Digest) {
        let mut node = leaf;
        let mut size = self.size;
        while size & 1 == 1 {
            let left = self.nodes.pop().expect("an odd size has a left sibling");
            node = Sha256Tree::parent(left, node);
            size >>= 1;
        }
        self.nodes.push(node);
        self.size += 1;
    }

    /// The tree root over every pushed leaf.
    pub fn root(&self) -> Digest {
        let mut nodes = self.nodes.iter().rev();
        match nodes.next() {
            None => Sha256Tree::empty(),
            Some(&last) => nodes.fold(last, |right, &left| Sha256Tree::parent(left, right)),
        }
    }
}
