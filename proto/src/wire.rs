//! Canonical bytes of the segment wire and the segment WAL: requests,
//! replies and events (`IDEAL.md` §0). Big-endian; a genesis is its canonical
//! bytes (`SegmentGenesis::bytes`), a seal its `BatchSeal::put` bytes. Requests
//! and replies start with [`VERSION`]. Persisted events start with
//! [`STORE_VERSION`]. Each decoder refuses every other version.

mod decode;
mod encode;

pub use decode::{decode_event, decode_reply, decode_request};
pub use encode::{encode_event, encode_reply, encode_reply_reserved, encode_request};

#[cfg(test)]
mod tests;

/// The first byte of every segment wire body. Matched exactly:
/// every other value is refused. Versions `0xF2..=0xFF` were used in turn up
/// to IDEAL §0 (`0xFF`); the byte now counts down. `0xF1` carried a record as
/// its sealed bytes alone (`masking u8 ‖ nonce ‖ ct ‖ tag`, the masking bit
/// derived from the leading byte, not encoded apart); `0xF0` adds the
/// segment-free `Witness` request and its `Witnessed` reply; `0xEF` adds
/// the witness clock-jump refusal
/// (a keeper clock that jumped past its last witness); `0xEE` (HEADS-v1)
/// carries the 152-byte seal (`previous_last`, `previous`) and adds
/// [`SegRefusal::Equivocated`](crate::SegRefusal::Equivocated).
/// `0xED` adds pool advances, cursor retirement and the durable seal note.
/// `0xE9` admits log format 20.
/// `0xE7` carries a scoped resume cursor in an advance refusal.
/// `0xE6` adds authenticated owner advance mutations and acknowledgement.
/// `0xE5` replaces keeper-local polling with owner pages and a stream tail.
/// `0xE4` adds the birth view to the identity of an advance range.
/// `0xE3` binds owner reads and mutations to a pool view.
/// `0xE2` adds range markers and terminal successor cursors.
/// `0xE1` adds authenticated directory interval lookup.
/// `0xE0` adds source-vector positions and retained owner advance replay.
/// `0xDF` resumes an owner feed from the exact source vector.
/// `0xDE` adds the held advance-position read (an optional hold after the
/// view) and its `AdvanceElapsed` reply (`0x92`).
/// `0xDD` adds owner catchup and admits log format 21.
/// `0xDC` distinguishes clock jumps, busy decisions, expired peers and shutdown.
/// `0xDB` admits log format 22 (the storage domain in the genesis, R88).
pub const VERSION: u8 = 0xDB;

/// The persisted event version, also recorded in segment WAL and checkpoint headers.
pub const STORE_VERSION: u8 = 2;
