//! Round-trip live segment requests, replies and keeper WAL events.
#![no_main]

use libfuzzer_sys::fuzz_target;
use logkeeper_proto::{SignedView, wire};

fuzz_target!(|data: &[u8]| {
    logkeeper_proto::fuzz_lease_decoder(data);
    logkeeper_keeper::fuzz_disk_decoders(data);
    if let Some(view) = SignedView::decode(data) {
        assert_eq!(SignedView::decode(&view.bytes()), Some(view));
    }
    if let Some(request) = wire::decode_request(data) {
        assert_eq!(
            wire::decode_request(&wire::encode_request(&request)),
            Some(request)
        );
    }
    if let Some(reply) = wire::decode_reply(data) {
        assert_eq!(wire::decode_reply(&wire::encode_reply(&reply)), Some(reply));
    }
    if let Some(event) = wire::decode_event(data) {
        assert_eq!(
            wire::decode_event(&wire::encode_event(&event)).as_ref(),
            Some(&event)
        );
    }
});
