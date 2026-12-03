//! Byte operations of the keeper frame: fixed fields, and the
//! length and checksum checks that reject a torn or corrupt frame.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some((field, rest)) => N <= bytes@.len()
            && field@ == bytes@.take(N as int) && rest@ == bytes@.skip(N as int),
        None => bytes@.len() < N,
    }
))]
pub(super) fn take<const N: usize>(bytes: &[u8]) -> Option<([u8; N], &[u8])> {
    let (field, rest) = bytes.split_at_checked(N)?;
    let mut value = [0; N];
    value.copy_from_slice(field);
    Some((value, rest))
}

#[cfg_attr(verus_keep_ghost, verus_spec(accepted => ensures
    accepted == (declared as nat == actual as nat)
))]
pub(super) fn length_matches(declared: u32, actual: usize) -> bool {
    declared as usize == actual
}

#[cfg_attr(verus_keep_ghost, verus_spec(accepted => ensures
    accepted == (committed_crc == computed_crc)
))]
pub(super) fn checksum_matches(committed_crc: u32, computed_crc: u32) -> bool {
    committed_crc == computed_crc
}
