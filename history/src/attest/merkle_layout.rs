#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(verus_keep_ghost)]
verus! {

pub(crate) open spec fn is_pow2(k: u64) -> bool {
    k > 0 && k & ((k - 1) as u64) == 0
}

pub(crate) open spec fn floor_power(n: nat) -> nat
    decreases n,
{
    if n <= 1 { 1 } else { 2 * floor_power(n / 2) }
}

pub(crate) open spec fn split_width(size: nat) -> nat {
    floor_power((size - 1) as nat)
}

pub(crate) open spec fn spec_split(size: nat) -> nat {
    split_width(size)
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires n > 0
    ensures is_pow2(out), 1 <= out <= n, (n as int) < 2 * (out as int),
        out as nat == floor_power(n as nat)
    decreases n
))]
fn power_at_most(n: u64) -> u64 {
    if n == 1 {
        #[cfg(verus_keep_ghost)]
        proof! { assert(1u64 & 0u64 == 0) by (bit_vector); }
        return 1;
    }
    let half = power_at_most(n / 2);
    #[cfg(verus_keep_ghost)]
    proof! {
        let doubled = (half << 1) as u64;
        assert(doubled == ((half * 2) as u64)) by (bit_vector);
        assert(half as int * 2 <= u64::MAX);
        assert(doubled & ((doubled - 1) as u64) == 0) by (bit_vector)
            requires doubled == half << 1, half > 0, half <= u64::MAX / 2,
                half & ((half - 1) as u64) == 0;
    }
    half * 2
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires size > 1
    ensures is_pow2(out), out > 0, out < size, size as int <= 2 * out as int,
        out as nat == spec_split(size as nat),
))]
pub(crate) fn split(size: u64) -> u64 {
    power_at_most(size - 1)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (index < split)))]
pub(crate) fn inclusion_left(index: u64, split: u64) -> bool {
    index < split
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (earlier <= split)))]
pub(crate) fn consistency_left(earlier: u64, split: u64) -> bool {
    earlier <= split
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (unused == 0)))]
pub(crate) fn path_consumed(unused: u64) -> bool {
    unused == 0
}
