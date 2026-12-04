//! Logkeeper's wire (CRATE-GRAPH §10): what a writer and a keeper say to each
//! other, and the bytes that carry it. The modules `segment` and `hint` are
//! private and re-exported here; the two codecs are deliberate namespaces,
//! because their functions share names (`encode_request` is a segment-wire
//! body in [`wire`] and a keeper frame in [`kwire`]):
//!
//! - the segment-wire vocabulary: [`SegRequest`], [`SegReply`],
//!   [`SegRefusal`], [`SegState`], [`Event`], [`seal_verifies`];
//! - the keeper hint record keepers publish and clients list: [`KeeperHint`],
//!   [`HintState`], [`hint_key`], [`hint_prefix`];
//! - [`wire`]: the segment wire's canonical bytes, also the keeper WAL's
//!   event bytes;
//! - [`kwire`]: the keeper frame that carries one segment-wire body, its
//!   codec and frame layer, and its version (`ALPN`, the frame magic).
//!
//! Pure encode and decode over the contract's vocabulary: no tokio, no async
//! and no I/O. `logkeeper-net` reads and writes these frames on sockets.

mod hint;
pub mod kwire;
mod segment;
pub mod wire;

pub use hint::{HintState, KeeperHint, hint_key, hint_prefix};
pub use segment::{
    Event, MAX_RECORDS, SegRefusal, SegReply, SegRequest, SegState, seal_verifies,
};
