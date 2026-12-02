//! Replay Merkle paths using an arbitrary binary node hash.

use super::layout::{consistency_left, inclusion_left, split};

#[cfg(verus_keep_ghost)]
use super::layout::split_width;
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

type Digest = [u8; 32];

#[cfg(not(verus_keep_ghost))]
pub trait Parent {
    fn parent(left: Digest, right: Digest) -> Digest;
}

#[cfg(verus_keep_ghost)]
verus! {

pub trait Parent {
    spec fn node(left: Digest, right: Digest) -> Digest;

    fn parent(left: Digest, right: Digest) -> (out: Digest)
        ensures out == Self::node(left, right);
}

pub(crate) open spec fn spec_inclusion_root(
    node: spec_fn(Digest, Digest) -> Digest,
    index: nat, size: nat, leaf: Digest, path: Seq<Digest>,
) -> Option<(Digest, Seq<Digest>)>
    decreases size,
{
    if size <= 1 {
        Some((leaf, path))
    } else {
        let mid = split_width(size);
        if mid == 0 || mid >= size || ((size - split_width(size)) as nat) >= size {
            None
        } else {
            let descended = if index < mid {
                spec_inclusion_root(node, index, mid, leaf, path)
            } else {
                spec_inclusion_root(node, (index - mid) as nat, (size - mid) as nat, leaf, path)
            };
            match descended {
                Some((child, rest)) => {
                    if rest.len() == 0 {
                        None
                    } else {
                        let root = if index < mid { node(child, rest[0]) } else { node(rest[0], child) };
                        Some((root, rest.skip(1)))
                    }
                },
                None => None,
            }
        }
    }
}

pub(crate) open spec fn spec_consistency_roots(
    node: spec_fn(Digest, Digest) -> Digest,
    earlier: nat, size: nat, known: Option<Digest>, path: Seq<Digest>,
) -> Option<((Digest, Digest), Seq<Digest>)>
    decreases size,
{
    if earlier == size {
        match known {
            Some(root) => Some(((root, root), path)),
            None => if path.len() == 0 { None } else { Some(((path[0], path[0]), path.skip(1))) },
        }
    } else {
        let mid = split_width(size);
        if mid == 0 || mid >= size || ((size - split_width(size)) as nat) >= size {
            None
        } else if earlier <= mid {
            match spec_consistency_roots(node, earlier, mid, known, path) {
                Some(((first, left), rest)) => if rest.len() == 0 {
                    None
                } else {
                    Some(((first, node(left, rest[0])), rest.skip(1)))
                },
                None => None,
            }
        } else {
            match spec_consistency_roots(node, (earlier - mid) as nat, (size - mid) as nat, None, path) {
                Some(((before, after), rest)) => if rest.len() == 0 {
                    None
                } else {
                    Some(((node(rest[0], before), node(rest[0], after)), rest.skip(1)))
                },
                None => None,
            }
        }
    }
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires 0 < size, index < size
    ensures
        match out {
            Some((hash, rest)) => spec_inclusion_root(|l, r| H::node(l, r), index as nat, size as nat, leaf, path@) == Some((hash, rest@)),
            None => spec_inclusion_root(|l, r| H::node(l, r), index as nat, size as nat, leaf, path@).is_none(),
        }
    decreases size
))]
pub(crate) fn inclusion_root<H: Parent>(
    index: u64,
    size: u64,
    leaf: Digest,
    path: &[Digest],
) -> Option<(Digest, &[Digest])> {
    #[cfg(verus_keep_ghost)]
    proof! { reveal_with_fuel(spec_inclusion_root, 1); }
    if size == 1 {
        return Some((leaf, path));
    }
    let mid = split(size);
    if inclusion_left(index, mid) {
        let (left, rest) = inclusion_root::<H>(index, mid, leaf, path)?;
        let (right, suffix) = rest.split_at_checked(1)?;
        Some((H::parent(left, right[0]), suffix))
    } else {
        let (right, rest) = inclusion_root::<H>(index - mid, size - mid, leaf, path)?;
        let (left, suffix) = rest.split_at_checked(1)?;
        Some((H::parent(left[0], right), suffix))
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires 0 < earlier <= size
    ensures
        match out {
            Some((roots, rest)) => spec_consistency_roots(|l, r| H::node(l, r), earlier as nat, size as nat, known, path@) == Some((roots, rest@)),
            None => spec_consistency_roots(|l, r| H::node(l, r), earlier as nat, size as nat, known, path@).is_none(),
        }
    decreases size
))]
pub(crate) fn consistency_roots<H: Parent>(
    earlier: u64,
    size: u64,
    known: Option<Digest>,
    path: &[Digest],
) -> Option<((Digest, Digest), &[Digest])> {
    #[cfg(verus_keep_ghost)]
    proof! { reveal_with_fuel(spec_consistency_roots, 1); }
    if earlier == size {
        if let Some(root) = known {
            return Some(((root, root), path));
        }
        let (root, suffix) = path.split_at_checked(1)?;
        return Some(((root[0], root[0]), suffix));
    }
    let mid = split(size);
    if consistency_left(earlier, mid) {
        let ((first, left), rest) = consistency_roots::<H>(earlier, mid, known, path)?;
        let (right, suffix) = rest.split_at_checked(1)?;
        Some(((first, H::parent(left, right[0])), suffix))
    } else {
        let ((before, after), rest) =
            consistency_roots::<H>(earlier - mid, size - mid, None, path)?;
        let (left, suffix) = rest.split_at_checked(1)?;
        Some((
            (H::parent(left[0], before), H::parent(left[0], after)),
            suffix,
        ))
    }
}
