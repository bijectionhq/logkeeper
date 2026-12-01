use super::production::{
    append_stream, delimited_size, encode_length, exact_body, length,
    length_fits, scalar_size, wire_length, write_bytes, write_scalar,
};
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

    fn written_length_decodes_its_original_size(len: usize)
        requires length_fits(len),
    {
        let (bytes, count) = encode_length(len).unwrap();
        let read = length(bytes, count, len);
        assert(read == Some(len));
    }

    fn written_record_keeps_its_original_bytes(payload: &[u8])
        requires payload@.len() < 268435456,
    {
        let mut out = Vec::new();
        let written = write_bytes(&mut out, 10, payload);
        assert(written);
        assert(out@.skip(out@.len() as int - payload@.len() as int) =~= payload@);
    }

    fn measured_scalar_size_matches_emission(value: u64) {
        let size = scalar_size(value);
        let mut out = Vec::new();
        write_scalar(&mut out, 9, value);
        assert(out@.len() == size);
    }

    fn measured_record_size_matches_emission(payload: &[u8])
        requires payload@.len() < 268435456,
    {
        let size = delimited_size(payload.len()).unwrap();
        let mut out = Vec::new();
        let written = write_bytes(&mut out, 10, payload);
        assert(written);
        let ghost (bytes, used) = choose|bytes: Seq<u8>, used: usize| bytes.len() == 4
            && wire_length(payload@.len() as usize, bytes, used)
            && out@ == seq![10u8] + bytes.take(used as int) + payload@;
        assert(bytes.take(used as int).len() == used);
        assert(out@.len() == size);
    }
}
