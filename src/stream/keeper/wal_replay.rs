#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

pub(super) const START: u8 = 1;
pub(super) const END: u8 = 2;
const WHOLE: u8 = 3;

pub(super) enum Fragment {
    Middle,
    First,
    Last,
    Whole,
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures match out {
        Some(Fragment::Middle) => flags == 0,
        Some(Fragment::First) => flags == 1,
        Some(Fragment::Last) => flags == 2,
        Some(Fragment::Whole) => flags == 3,
        None => flags > 3,
    },
))]
pub(super) fn data_fragment(flags: u8) -> Option<Fragment> {
    match flags {
        0 => Some(Fragment::Middle),
        START => Some(Fragment::First),
        END => Some(Fragment::Last),
        WHOLE => Some(Fragment::Whole),
        _ => None,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if available <= requested { available } else { requested },
))]
pub(super) fn chunk_size(available: usize, requested: usize) -> usize {
    available.min(requested)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (offset < total && room > 0),
        out matches Some(end) ==> offset < end <= total
            && end - offset == if total - offset <= room { total - offset } else { room as int },
))]
pub(super) fn fragment_end(offset: usize, total: usize, room: usize) -> Option<usize> {
    if offset >= total || room == 0 {
        return None;
    }
    Some(offset + chunk_size(total - offset, room))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out == if chunk@.len() <= limit { chunk@.len() } else { limit as nat },
        final(output)@ == old(output)@ + chunk@.take(out as int),
))]
pub(super) fn copy_chunk_prefix(output: &mut Vec<u8>, chunk: &[u8], limit: usize) -> usize {
    let count = chunk_size(chunk.len(), limit);
    let (prefix, _) = chunk.split_at(count);
    output.extend_from_slice(prefix);
    count
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (frame_stream == request_stream && has_identity == is_seal),
))]
pub(super) fn replay_routes(
    frame_stream: u128, request_stream: u128, has_identity: bool, is_seal: bool,
) -> bool {
    frame_stream == request_stream && has_identity == is_seal
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (tail as int + 1 == at as int && at < 18446744073709551615),
))]
pub(super) fn next_record_at(tail: u64, at: u64) -> bool {
    tail.checked_add(1) == Some(at) && at != u64::MAX
}
