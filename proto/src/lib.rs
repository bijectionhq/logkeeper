//! Logkeeper's wire (CRATE-GRAPH §10): what a writer and a keeper say to each
//! other, and the bytes that carry it.
//!
//! - the segment-wire vocabulary ([`SegRequest`], [`SegReply`],
//!   [`SegRefusal`], [`SegState`], [`Event`]), re-exported from [`segment`];
//! - [`wire`]: their canonical bytes, also the keeper WAL's event bytes;
//! - [`kwire`]: the keeper frame that carries one segment-wire body, and its
//!   version (`ALPN`, the frame magic);
//! - [`hint`]: the keeper hint record keepers publish and clients list.
//!
//! Pure encode and decode over the contract's vocabulary: no tokio, no async
//! and no I/O. `logkeeper-net` reads and writes these frames on sockets.

pub mod hint;
pub mod kwire;
pub mod segment;
pub mod wire;

pub use segment::{
    Event, MAX_RECORDS, SegRefusal, SegReply, SegRequest, SegState, seal_verifies,
};
