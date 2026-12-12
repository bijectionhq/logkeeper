//! Round-trip keeper hint v9 (IPv6 endpoints only), including hints with omitted trailers.
#![no_main]

use libfuzzer_sys::fuzz_target;
use logkeeper_proto::KeeperHint;

fuzz_target!(|data: &[u8]| {
    if let Some(hint) = KeeperHint::decode(data) {
        assert_eq!(KeeperHint::decode(&hint.bytes().unwrap()), Some(hint));
    }
});
