//! Logkeeper's transport (CRATE-GRAPH §10): the keeper wire on sockets,
//! certificate identity, mutual TLS and connections.
//!
//! - [`kwire`]: the [`Transport`] trait and reading and writing whole
//!   `logkeeper_proto::kwire` messages on a stream;
//! - [`segment`]: the segment wire over a [`Transport`] ([`segment::call`]),
//!   and the keeper's side of it behind the [`SegmentService`] hook;
//! - feature `tls`: [`certificate`] (a node's [`NodeIdentity`], what a
//!   certificate names) and [`transport`] (TLS client and server
//!   configuration, identity signing, discovery, the client [`connect`] and
//!   the keeper's [`serve_connection`]).
//!
//! It depends on `logkeeper-proto` and the contract, never on the client
//! (`logkeeper`) or the keeper.

#[cfg(feature = "tls")]
pub mod certificate;
pub mod kwire;
pub mod segment;
#[cfg(feature = "tls")]
pub mod transport;

pub use kwire::{Transport, TransportError};
pub use segment::SegmentService;

#[cfg(feature = "tls")]
pub use certificate::{CA_ENV, CallerError, Named, NodeIdentity, caller, named};
#[cfg(feature = "tls")]
pub use transport::{
    CaIdentityVerifier, DISCOVERY_ENV, Discovery, DnsDiscovery, KEEPER_PORT, KEEPERS_ENV,
    ReloadingIdentity, StaticDiscovery, connect, environment_discovery, serve_connection,
};
