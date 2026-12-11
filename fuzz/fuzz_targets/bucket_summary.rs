//! Round-trip split markers and leaf summaries, including their nested hints.
#![no_main]

use libfuzzer_sys::fuzz_target;
use logkeeper_proto::BucketSummary;

fuzz_target!(|data: &[u8]| {
    if let Some(mut summary) = BucketSummary::decode(data) {
        let encoded = summary.bytes().unwrap();
        // Decoding accepts leaf members in wire order. Encoding writes them
        // in keeper order, preserving the relative order of equal keeper IDs.
        if let BucketSummary::Leaf(members) = &mut summary {
            members.hints.sort_by_key(|hint| hint.keeper.0);
        }
        assert_eq!(BucketSummary::decode(&encoded), Some(summary));
    }
});
