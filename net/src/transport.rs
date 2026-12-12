//! The keeper wire over mutually authenticated TLS (ALPN `logkeeper/kernel/3`).
//!
//! Every node (database node, repairer, keeper) holds one certificate whose
//! URI SANs name it:
//!
//! - `urn:logkeeper:node:<uuid>`
//! - `urn:logkeeper:cell:<cell>` and `urn:logkeeper:pool:<pool>`
//! - `urn:logkeeper:domain:<domain>`: exactly one on a data-pool node's
//!   certificate, none on a keeper's or control's (R88). A certificate that
//!   breaks this rule yields no caller, so its handshake is refused.
//!
//! That is the whole identity (IDEAL L7): a certificate names who is
//! speaking, never what it may do. Keepers are the reserved pool `keepers`
//! (`PoolId::KEEPERS`).
//!
//! The keeper derives the request's [`Caller`](logkeeper_contract::Caller)
//! from the authenticated peer certificate alone (`caller`); no message
//! carries an identity as proof.
//! It serves only callers of its own cell ([`serve_connection`]); what a
//! caller may do to a segment follows from the segment's pool and storage
//! domain (`keeper::in_scope`, behind [`crate::SegmentService`]).
//! `Caller.key` is the SHA-256 of the certificate's SubjectPublicKeyInfo
//! (`Transport::identity_id`), and `Caller.node` is the certificate's node UUID.
//!
//! A configuration presents its certificate through a resolver that checks
//! the certificate's validity at every handshake, and a renewal installs the
//! new certificate into it in place (SPEC §7.3).
//!
//! A connection lives no longer than its peer's certificate: each side
//! keeps the end of the peer's verified path and leaves the connection there
//! on a timer (SPEC §7.4). The keeper decides nothing more for the peer and
//! answers what it had not decided; a node sends no new call on it and dials
//! again, reaching the keeper's renewal.
//!
//! Clients reach keepers through a [`Discovery`] (`<uuid>.<domain>:5448` in
//! DNS deployments, AAAA only), which gives every IPv6 address a keeper
//! serves at. Member networking is IPv6 only (R128): the dialer refuses an
//! IPv4 or IPv4-mapped address (`logkeeper_proto::member_address`) and tries
//! the others in order. A failed race reports
//! [`crate::TransportError::Unreachable`] with the endpoints attempted.
//! [`crate::TransportError::NotMember`] is reserved for an address refusal
//! before any attempt.
//! Whichever address answers, the client checks that the answering
//! certificate names the keeper it asked for in the `keepers` pool:
//! identity is the URI SANs, never an address.

mod budget;
mod client;
mod crypto;
mod discovery;
mod identity;
#[cfg(test)]
mod identity_tests;
mod peer;
#[cfg(test)]
mod peer_tests;
mod pool;
mod resolver;
mod serve;
mod verify;

pub use budget::TransportBudget;
pub use client::connect;
pub use discovery::{Discovery, KEEPER_PORT, StaticDiscovery};
pub use identity::ReloadingIdentity;
pub use serve::{KeeperAcceptor, serve_connection};
pub use verify::CaIdentityVerifier;

const _: () = {
    let hold = logkeeper_contract::MAX_ADVANCE_HOLD_MS as u128;
    assert!(hold < client::CALL_TIMEOUT.as_millis());
    assert!(client::CALL_TIMEOUT.as_millis() < serve::STREAM_TIMEOUT.as_millis());
};
