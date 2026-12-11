//! The TLS crypto provider every transport module builds its configuration
//! and verifiers from. It lives in its own module so the transport's children
//! name it without naming the transport itself (crate-graph R8b, zero module
//! cycles).

use std::sync::Arc;

use tokio_rustls::rustls::crypto::{CryptoProvider, ring};

pub(super) fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}
