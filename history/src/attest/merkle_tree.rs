//! Produce a Merkle root and the leaf-first path for a present leaf.

use super::fold::Parent;
use super::layout::split;

#[cfg(verus_keep_ghost)]
use super::{fold::spec_inclusion_root, layout::split_width};
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

type Digest = [u8; 32];

#[cfg(verus_keep_ghost)]
verus! {

pub(crate) open spec fn spec_root(
    node: spec_fn(Digest, Digest) -> Digest, leaves: Seq<Digest>,
) -> Digest
    decreases leaves.len(),
{
    if leaves.len() <= 1 {
        leaves[0]
    } else {
        let mid = split_width(leaves.len()) as int;
        let left = leaves.take(mid);
        let right = leaves.skip(mid);
        if left.len() >= leaves.len() || right.len() >= leaves.len() {
            leaves[0]
        } else {
            node(spec_root(node, left), spec_root(node, right))
        }
    }
}

proof fn extend_path(
    node: spec_fn(Digest, Digest) -> Digest,
    index: nat, size: nat, leaf: Digest,
    path: Seq<Digest>, root: Digest, rest: Seq<Digest>, suffix: Seq<Digest>,
)
    requires spec_inclusion_root(node, index, size, leaf, path) == Some((root, rest)),
    ensures spec_inclusion_root(node, index, size, leaf, path + suffix)
        == Some((root, rest + suffix)),
    decreases size,
{
    reveal_with_fuel(spec_inclusion_root, 1);
    if size > 1 {
        let mid = split_width(size);
        let (child_index, child_size) = if index < mid {
            (index, mid)
        } else {
            ((index - mid) as nat, (size - mid) as nat)
        };
        match spec_inclusion_root(node, child_index, child_size, leaf, path) {
            Some((child, tail)) => {
                assert(tail.len() > 0);
                extend_path(node, child_index, child_size, leaf, path, child, tail, suffix);
                assert((tail + suffix)[0] == tail[0]);
                assert((tail + suffix).skip(1) =~= tail.skip(1) + suffix);
            },
            None => { assert(false); },
        }
    }
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires !leaves.is_empty()
    ensures out == spec_root(|l, r| H::node(l, r), leaves@)
    decreases leaves.len()
))]
pub(crate) fn nonempty_root<H: Parent>(leaves: &[Digest]) -> Digest {
    #[cfg(verus_keep_ghost)]
    proof! { reveal_with_fuel(spec_root, 1); }
    if leaves.len() == 1 {
        return leaves[0];
    }
    let mid = split(leaves.len() as u64) as usize;
    let (left, right) = leaves.split_at_checked(mid).unwrap();
    H::parent(nonempty_root::<H>(left), nonempty_root::<H>(right))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires index < leaves.len()
    ensures spec_inclusion_root(
        |l, r| H::node(l, r), index as nat, leaves@.len(), leaves@[index as int], out@
    ) == Some((spec_root(|l, r| H::node(l, r), leaves@), Seq::<Digest>::empty()))
    decreases leaves.len()
))]
pub(crate) fn produced_path<H: Parent>(leaves: &[Digest], index: usize) -> Vec<Digest> {
    #[cfg(verus_keep_ghost)]
    proof! {
        reveal_with_fuel(spec_inclusion_root, 1);
        reveal_with_fuel(spec_root, 1);
    }
    if leaves.len() == 1 {
        return Vec::new();
    }
    let mid = split(leaves.len() as u64) as usize;
    let (left, right) = leaves.split_at_checked(mid).unwrap();
    let (child, child_index, sibling) = if index < mid {
        (left, index, right)
    } else {
        (right, index - mid, left)
    };
    let mut path = produced_path::<H>(child, child_index);
    let sibling_root = nonempty_root::<H>(sibling);
    #[cfg(verus_keep_ghost)]
    let original = verus_exec_expr!(Ghost(path@));
    path.push(sibling_root);
    #[cfg(verus_keep_ghost)]
    proof! {
        let node: spec_fn(Digest, Digest) -> Digest = |l, r| H::node(l, r);
        assert(child@[child_index as int] == leaves@[index as int]);
        let child_root = spec_root(node, child@);
        let empty = Seq::<Digest>::empty();
        assert(path@ =~= original@ + seq![sibling_root]);
        extend_path(node, child_index as nat, child@.len(), leaves@[index as int],
            original@, child_root, empty, seq![sibling_root]);
        assert(empty + seq![sibling_root] =~= seq![sibling_root]);
        assert(seq![sibling_root].skip(1) =~= empty);
    }
    path
}
