#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

pub(super) const STREAM: u8 = 0x0a;
pub(super) const APPEND: u8 = 0x2a;
pub(super) const EPOCH: u8 = 0x09;
pub(super) const AT: u8 = 0x11;
pub(super) const ENTRY: u8 = 0x1a;
pub(super) const HEAD: u8 = 0x21;
pub(super) const CHAIN_HEAD: u8 = 0x29;
pub(super) const CERTIFIED: u8 = 0x32;
pub(super) const RECORD: u8 = 0x0a;
pub(super) const REQUEST_PREFIX_BYTES: usize = 19;
pub(super) const LENGTH_BYTES: usize = 4;

#[cfg(verus_keep_ghost)]
verus! {
    pub(super) open spec fn append_prefix(prefix: Seq<u8>) -> bool {
        prefix[0] == 10 && prefix[1] == 16 && prefix[18] == 42
    }

    pub(super) open spec fn length_shape(bytes: Seq<u8>, used: usize) -> bool {
        match used {
            1 => bytes[0] < 128,
            2 => bytes[0] >= 128 && 0 < bytes[1] < 128,
            3 => bytes[0] >= 128 && bytes[1] >= 128 && 0 < bytes[2] < 128,
            4 => bytes[0] >= 128 && bytes[1] >= 128 && bytes[2] >= 128 && 0 < bytes[3] < 128,
            _ => false,
        }
    }

    pub(super) open spec fn length_value(bytes: Seq<u8>, used: int) -> int {
        bytes[0] as int % 128
            + (if used >= 2 { (bytes[1] as int % 128) * 128 } else { 0 })
            + (if used >= 3 { (bytes[2] as int % 128) * 16384 } else { 0 })
            + (if used == 4 { (bytes[3] as int % 128) * 2097152 } else { 0 })
    }

    pub(super) open spec fn little64(bytes: Seq<u8>) -> u64 {
        (bytes[0] as u64) | ((bytes[1] as u64) << 8)
            | ((bytes[2] as u64) << 16) | ((bytes[3] as u64) << 24)
            | ((bytes[4] as u64) << 32) | ((bytes[5] as u64) << 40)
            | ((bytes[6] as u64) << 48) | ((bytes[7] as u64) << 56)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == append_prefix(prefix@),
        out matches Some(stream) ==> stream@ == prefix@.subrange(2, 18),
))]
pub(super) fn append_stream(prefix: &[u8; REQUEST_PREFIX_BYTES]) -> Option<[u8; 16]> {
    if prefix[0] != STREAM || prefix[1] != 16 || prefix[18] != APPEND {
        return None;
    }
    let (_, rest) = prefix.as_slice().split_at(2);
    let (stream, _) = rest.split_at(16);
    let mut id = [0; 16];
    id.copy_from_slice(stream);
    #[cfg(verus_keep_ghost)]
    proof! { assert(id@ =~= prefix@.subrange(2, 18)); };
    Some(id)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (length_shape(bytes@, used)
        && length_value(bytes@, used as int) <= remaining as int),
        out matches Some(len) ==> len as int == length_value(bytes@, used as int),
))]
pub(super) fn length(bytes: [u8; LENGTH_BYTES], used: usize, remaining: usize) -> Option<usize> {
    let [first, second, third, fourth] = bytes;
    let low = (first % 128) as u32;
    let mid = (second % 128) as u32 * 128;
    let high = (third % 128) as u32 * 16384;
    let top = (fourth % 128) as u32 * 2097152;
    let len = match used {
        1 if first < 128 => low,
        2 if first >= 128 && second > 0 && second < 128 => low + mid,
        3 if first >= 128 && second >= 128 && third > 0 && third < 128 => low + mid + high,
        4 if first >= 128 && second >= 128 && third >= 128 && fourth > 0 && fourth < 128 => {
            low + mid + high + top
        }
        _ => return None,
    } as usize;
    if len > remaining {
        return None;
    }
    Some(len)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == little64(bytes@)))]
pub(super) fn fixed64(bytes: [u8; 8]) -> u64 {
    let [a, b, c, d, e, f, g, h] = bytes;
    (a as u64) | ((b as u64) << 8) | ((c as u64) << 16) | ((d as u64) << 24)
        | ((e as u64) << 32) | ((f as u64) << 40) | ((g as u64) << 48) | ((h as u64) << 56)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (declared == remaining)))]
pub(super) fn exact_body(declared: usize, remaining: usize) -> bool {
    declared == remaining
}
