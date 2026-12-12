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

/// The required first byte of every segment request and reply.
/// The current wire carries signed seals, equivocation evidence, the
/// storage domain in each genesis and routed owner-feed operations.
pub const VERSION: u8 = 0xDB;

/// The persisted event version, also recorded in segment WAL and checkpoint headers.
pub const STORE_VERSION: u8 = 2;
