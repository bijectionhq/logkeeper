//! The keeper transport's message types and standalone frame codec. Over
//! mutually authenticated TLS, HTTP/2 carries the segment-wire bodies
//! ([`crate::wire`], SPEC r4 §2).
//!
//! No message carries the caller's identity as proof. The keeper takes the
//! caller (key digest, cell, pool, node) from the authenticated mTLS peer.
//!
//! The codec encodes and decodes one frame. [`assemble`] also reads
//! messages split across continuation frames.

use bytes::Bytes;

mod codec;
mod frame;
mod layout;

pub use codec::{decode_reply, decode_request, encode_reply, encode_request, read_request_body};
pub use frame::{Assembly, Decoder, Reassembly, assemble, frame_len};

#[cfg(test)]
mod tests;

/// TLS protocol for the keeper wire: the wire's version.
pub const ALPN: &[u8] = b"logkeeper/kernel/3";

/// Maximum size of a physical frame, including its envelope.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// One request of the segment wire (SPEC r4 §2), in [`crate::wire`]
    /// bytes. Admitted by the segment rules, from the peer's key and
    /// `{cell, pool}`.
    Segment { body: Bytes },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reply {
    /// The answer to `Segment`, in [`crate::wire`] bytes.
    Segment { body: Bytes },
}
