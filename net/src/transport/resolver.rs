//! The certificate a TLS configuration presents: chosen at every handshake,
//! never outside its validity window, and swappable in place (SPEC §7.3).
//!
//! A [`LeafResolver`] is both the server's and the client's certificate
//! resolver. Installing a renewed leaf changes what the next handshake
//! presents; connections already established keep their session, because a
//! certificate is only presented in the handshake.

use std::{fmt, sync::Arc};

use parking_lot::RwLock;
use tokio_rustls::rustls::{
    SignatureScheme,
    client::ResolvesClientCert,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};

use crate::lifetime::{Validity, wall_ms};

/// A certificate chain with its signing key, and the leaf's validity.
pub(crate) struct Leaf {
    pub(crate) key: Arc<CertifiedKey>,
    pub(crate) validity: Validity,
}

pub(crate) struct LeafResolver {
    leaf: RwLock<Arc<Leaf>>,
}

impl LeafResolver {
    pub(crate) fn new(leaf: Leaf) -> Self {
        Self {
            leaf: RwLock::new(Arc::new(leaf)),
        }
    }

    /// Present `leaf` from the next handshake on.
    pub(crate) fn install(&self, leaf: Leaf) {
        *self.leaf.write() = Arc::new(leaf);
    }

    /// The leaf to present at `now_ms`: none outside its validity window,
    /// which aborts a server handshake and leaves a client unauthenticated.
    pub(crate) fn presentable(&self, now_ms: u64) -> Option<Arc<CertifiedKey>> {
        let leaf = Arc::clone(&self.leaf.read());
        leaf.validity
            .contains(now_ms)
            .then(|| Arc::clone(&leaf.key))
    }
}

impl fmt::Debug for LeafResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LeafResolver")
            .field("validity", &self.leaf.read().validity)
            .finish_non_exhaustive()
    }
}

impl ResolvesServerCert for LeafResolver {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.presentable(wall_ms())
    }
}

impl ResolvesClientCert for LeafResolver {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        self.presentable(wall_ms())
    }

    fn has_certs(&self) -> bool {
        true
    }
}
