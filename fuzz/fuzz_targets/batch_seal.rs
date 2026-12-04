//! Round-trip a standalone batch seal and exercise seal helpers on decoded pairs.
#![no_main]

use std::hint::black_box;

use libfuzzer_sys::fuzz_target;
use logkeeper_contract::{BATCH_SEAL_BYTES, BatchSeal, Lsn};

fn round_trip(bytes: &[u8]) -> Option<BatchSeal> {
    let seal = BatchSeal::decode(bytes)?;
    let mut encoded = Vec::with_capacity(BATCH_SEAL_BYTES);
    seal.put(&mut encoded);
    assert_eq!(BatchSeal::decode(&encoded), Some(seal));
    Some(seal)
}

fn check_helpers(seal: &BatchSeal, other: &BatchSeal) {
    for at in [
        Lsn(0),
        Lsn(1),
        seal.previous_last,
        Lsn(seal.previous_last.0.saturating_add(1)),
        seal.last,
        seal.commit,
        other.last,
        Lsn(u64::MAX),
    ] {
        black_box(seal.span_valid(at));
        black_box(seal.holds(at));
    }
    black_box(seal.links_onto(other));
    black_box(seal.equivocates(other));
}

fuzz_target!(|data: &[u8]| {
    if let Some(seal) = round_trip(data) {
        check_helpers(&seal, &seal);
    }
    // Two concatenated encodings let the binary helpers see independently
    // mutated seals. Check both operand orders.
    if let Some((first, second)) = data.split_at_checked(BATCH_SEAL_BYTES)
        && let Some(second) = round_trip(second)
        && let Some(first) = round_trip(first)
    {
        check_helpers(&first, &second);
        check_helpers(&second, &first);
    }
});
