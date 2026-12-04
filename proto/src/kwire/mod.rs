//! The keeper wire's frames: framed messages that `logkeeper-net` carries over
//! mutually authenticated TLS (`docs/endgame/IMPLEMENTATION.md` §3). Every
//! request and reply carries one segment-wire body ([`crate::wire`], SPEC r4
//! §2).
//!
//! No message carries the caller's identity as proof. The keeper takes the
//! caller (key digest, cell, pool, node) from the authenticated mTLS peer.
//!
//! Pure bytes: [`codec`] encodes and decodes one message; [`frame`] splits a
//! large message into physical frames and reassembles them. Reading and
//! writing them on a socket is `logkeeper_net::kwire`'s.

use bytes::Bytes;

pub mod codec;
pub mod frame;
mod layout;

#[cfg(test)]
mod tests;

/// TLS protocol for the keeper wire: the wire's version.
pub const ALPN: &[u8] = b"logkeeper/kernel/2";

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
