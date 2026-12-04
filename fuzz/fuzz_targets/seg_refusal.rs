//! Round-trip segment refusals through the versioned reply codec.
#![no_main]

use libfuzzer_sys::fuzz_target;
use logkeeper_proto::{SegReply, wire};

fuzz_target!(|data: &[u8]| {
    if let Some(reply @ SegReply::Refused(_)) = wire::decode_reply(data) {
        assert_eq!(wire::decode_reply(&wire::encode_reply(&reply)), Some(reply));
    }
});
