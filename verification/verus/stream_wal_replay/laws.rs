use super::production::{copy_chunk_prefix, fragment_end, next_record_at, replay_routes};
use vstd::prelude::*;

verus! {
    proof fn successive_write_fragments_cover_the_exact_entry(
        entry: Seq<u8>, covered: Seq<u8>, offset: int, end: int,
    )
        requires 0 <= offset < end <= entry.len(), covered == entry.take(offset),
        ensures covered + entry.subrange(offset, end) == entry.take(end),
    {
        assert(covered + entry.subrange(offset, end) =~= entry.take(end));
    }

    fn a_split_read_copies_each_prefix_once(left: &[u8], right: &[u8], wanted: usize)
        requires left@.len() < wanted <= left@.len() + right@.len(),
    {
        let mut output = Vec::new();
        let first = copy_chunk_prefix(&mut output, left, wanted);
        assert(first == left@.len() && output@ == left@);
        let second = copy_chunk_prefix(&mut output, right, wanted - first);
        assert(second == wanted - first);
        assert(output@ =~= (left@ + right@).take(wanted as int));
    }

    fn write_fragments_advance_to_the_last_byte() {
        let first = fragment_end(0, 17, 7);
        let middle = fragment_end(7, 17, 7);
        let last = fragment_end(14, 17, 7);
        let finished = fragment_end(17, 17, 7);
        assert(first == Some(7) && middle == Some(14) && last == Some(17) && finished.is_none());
    }

    fn decoded_stream_and_position_must_match_the_replay_target() {
        let own = replay_routes(8, 8, false, false);
        let foreign = replay_routes(8, 9, false, false);
        let foreign_identity = replay_routes(8, 8, true, false);
        let contiguous = next_record_at(12, 13);
        let later = next_record_at(12, 14);
        let terminal = next_record_at(u64::MAX - 1, u64::MAX);
        assert(own && !foreign && !foreign_identity && contiguous && !later && !terminal);
    }
}


verus! {
    fn replay_segment_invariant(pending: bool, flags: u8) {
        let kind = super::production::data_fragment(flags);
        let last = matches!(kind, Some(super::production::Fragment::Last));
        let complete = super::production::entry_complete(pending, last);
        assert(complete <==> pending && flags == 2);
    }

    fn recover_is_life_fold(initially_gone: bool, lost: &[bool]) -> (gone: bool)
        ensures gone == (initially_gone || exists|i: int| 0 <= i < lost@.len() && lost@[i]),
    {
        let mut gone = initially_gone;
        let mut i = 0;
        while i < lost.len()
            invariant
                i <= lost@.len(),
                gone == (initially_gone || exists|j: int| 0 <= j < i && lost@[j]),
            decreases lost@.len() - i,
        {
            gone = super::production::gone_after(gone, lost[i]);
            i += 1;
        }
        gone
    }
}
