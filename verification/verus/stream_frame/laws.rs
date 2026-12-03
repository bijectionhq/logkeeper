use super::layout::*;
use vstd::prelude::*;

verus! {

fn take_splits_exactly(bytes: &[u8]) {
    match take::<4>(bytes) {
        Some((field, rest)) => {
            assert(field@ + rest@ =~= bytes@);
        }
        None => assert(bytes@.len() < 4),
    }
}

fn reject_torn_or_corrupt_frame(declared: u32, actual: usize, stored: u32, computed: u32)
    requires declared as nat != actual as nat || stored != computed,
{
    let length_ok = length_matches(declared, actual);
    let crc_ok = checksum_matches(stored, computed);
    assert(!(length_ok && crc_ok));
}

}
