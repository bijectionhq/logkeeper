//! Numeric checks shared by the segmented WAL and the checkpoint index.
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (len as int <= max as int && 8 + len as int <= remaining as int)
))]
pub(super) fn frame_body_fits(remaining: u64, len: u32, max: usize) -> bool {
    len as usize <= max && remaining >= 8 && u64::from(len) <= remaining - 8
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (expected == actual)))]
pub(super) fn checksum_matches(expected: u32, actual: u32) -> bool {
    expected == actual
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if len as int <= u32::MAX { Some(len as u32) } else { None }
))]
pub(super) fn stored_length(len: usize) -> Option<u32> {
    u32::try_from(len).ok()
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (start as int + bytes as int <= limit),
        out matches Some(end) ==> end as int == start as int + bytes as int,
))]
pub(super) fn round_end(start: u64, bytes: usize, limit: u64) -> Option<u64> {
    let end = start.checked_add(bytes as u64)?;
    if end > limit {
        return None;
    }
    Some(end)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (end <= length && (newest || end == length)),
))]
pub(super) fn replayable_prefix(length: u64, end: u64, newest: bool) -> bool {
    end <= length && (newest || end == length)
}
