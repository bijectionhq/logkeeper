//! Logkeeper's transport (CRATE-GRAPH §10): the keeper wire on sockets,
//! certificate identity, mutual TLS and connections. The modules are
//! private; this root is the API.
//!
//! - [`Transport`]: the client side of the keeper wire, and how a call fails
//!   ([`TransportError`]);
//! - the segment wire over a [`Transport`] ([`call`]), and the keeper's side
//!   of it ([`answer_segment`]) behind the [`SegmentService`] hook;
//! - feature `tls`: a node's certificate identity ([`NodeIdentity`], what a
//!   certificate names: [`Named`], [`caller`], [`named`]), TLS client and
//!   server configuration, identity signing ([`ReloadingIdentity`],
//!   [`CaIdentityVerifier`]), keeper discovery ([`Discovery`]), the client
//!   [`connect`] and the keeper's [`serve_connection`] with its
//!   [`KeeperAcceptor`];
//! - a certificate's lifetime ([`Validity`]) and where it stands in it
//!   ([`Standing`]): the renewal policy (SPEC §7.3).
//!
//! Reading and writing segment bodies on HTTP/2 streams is
//! crate-private. It depends on `logkeeper-proto` and the contract, never on
//! the client (`logkeeper`) or the keeper.

#[cfg(feature = "tls")]
mod certificate;
mod client;
#[cfg(feature = "tls")]
mod kwire;
mod lifetime;
mod port;
#[cfg(feature = "s3")]
mod s3_objects;
mod segment;
#[cfg(feature = "tls")]
mod transport;

pub use client::{ConnectionFailure, Transport, TransportError};
pub use lifetime::{EXPIRING_AT, RENEW_AT, RENEW_JITTER, Standing, Validity};
pub use port::{KeeperPort, PortError};
pub use segment::{Hold, SegmentService, answer_segment, call};

#[cfg(feature = "tls")]
pub use certificate::{CallerError, Named, NodeIdentity, caller, named};
#[cfg(feature = "tls")]
pub use transport::{
    CaIdentityVerifier, Discovery, KEEPER_PORT, KeeperAcceptor, ReloadingIdentity,
    StaticDiscovery, TransportBudget, connect, serve_connection,
};

/// The HTTP transport an embedding process passes to Logkeeper's AWS clients.
#[cfg(feature = "s3")]
pub use aws_sdk_s3::config::SharedHttpClient;
#[cfg(feature = "s3")]
pub use s3_objects::{Continuation, ListError, ListedObject, Page, S3Objects, list_page};
