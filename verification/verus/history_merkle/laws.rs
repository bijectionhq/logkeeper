use super::fold::{Parent, inclusion_root};
use super::layout::*;
use super::tree::{nonempty_root, produced_path};
use vstd::prelude::*;

verus! {

fn split_is_largest_power_below(size: u64)
    requires size > 1,
{
    let k = split(size);
    assert(is_pow2(k) && k > 0 && k < size && size as int <= 2 * k as int);
}

fn inclusion_root_uses_the_ordered_child(index: u64, size: u64)
    requires size > 1, index < size,
{
    let mid = split(size);
    let left = inclusion_left(index, mid);
    assert(left ==> index < mid);
    proof {
        let offset = index as int - mid as int;
        let remaining = size as int - mid as int;
        assert(!left ==> (0 <= offset && offset < remaining));
    }
}

fn consistency_roots_use_the_correct_split(earlier: u64, size: u64)
    requires 0 < earlier < size,
{
    let mid = split(size);
    let left = consistency_left(earlier, mid);
    assert(left ==> earlier <= mid);
    proof {
        let offset = earlier as int - mid as int;
        let remaining = size as int - mid as int;
        assert(!left ==> (0 < offset && offset < remaining));
    }
}

fn a_path_is_consumed_exactly(unused: u64) {
    let accepted = path_consumed(unused);
    assert(accepted == (unused == 0));
}

fn a_produced_path_verifies<H: Parent>(leaves: &[[u8; 32]], index: usize)
    requires index < leaves.len(),
{
    let root = nonempty_root::<H>(leaves);
    let path = produced_path::<H>(leaves, index);
    let replayed = inclusion_root::<H>(index as u64, leaves.len() as u64, leaves[index], path.as_slice());
    assert(replayed matches Some((computed, tail)) && computed == root && tail@.len() == 0);
}

}
