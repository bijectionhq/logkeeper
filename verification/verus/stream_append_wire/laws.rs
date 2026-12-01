use super::production::{append_stream, exact_body, length};
use vstd::prelude::*;

verus! {
    fn canonical_lengths_stay_within_their_same_enclosing_field() {
        let empty = length([0, 0, 0, 0], 1, 0);
        let large = length([130, 1, 0, 0], 2, 130);
        let short = length([130, 1, 0, 0], 2, 129);
        let overlong = length([130, 0, 0, 0], 2, 130);
        let unterminated = length([128, 128, 128, 128], 4, u32::MAX as usize);
        assert(empty == Some(0) && large == Some(130));
        assert(short.is_none() && overlong.is_none() && unterminated.is_none());
        let exact = exact_body(130, 130);
        let trailing = exact_body(130, 131);
        assert(exact && !trailing);
    }

    fn append_prefix_preserves_the_full_stream_id() {
        let prefix = [10, 16, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 42];
        let stream = append_stream(&prefix).unwrap();
        assert(stream@ =~= seq![1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        let other = [10, 16, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 34];
        let wrong_kind = append_stream(&other);
        assert(wrong_kind.is_none());
    }
}
