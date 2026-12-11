//! How long an authenticated connection's peer stays authenticated (SPEC
//! §7.4).
//!
//! A handshake authenticates the peer by a certificate chain that is valid
//! at that moment, but the session would outlive it. Each connection keeps
//! the end of its peer's verified path, a [`PeerExpiry`], and ends there on
//! a timer: the keeper stops deciding the peer's requests, and a node stops
//! sending calls to the keeper. The peer comes back with a renewed
//! certificate, which keeps its key and so its identity.

use std::{io, time::Duration};

use tokio::time::sleep;
use tokio_rustls::rustls::{
    RootCertStore,
    pki_types::{CertificateDer, UnixTime},
};
use webpki::{EndEntityCert, KeyUsage};

use super::crypto::provider;
use crate::certificate::validity;
use crate::lifetime::wall_ms;

/// The last instant, in Unix milliseconds, at which a connection's peer is
/// authenticated: the earliest `notAfter` on its verified path, the leaf
/// and every intermediate the path uses. A trust anchor carries no validity
/// of its own (RFC 5280 §6.1.1).
///
/// It is judged as the process judges its own certificate
/// ([`Validity::contains`](crate::Validity::contains)): by the wall clock,
/// both ends included, with no allowance either way. Clock skew between the
/// peers moves the end by the skew and no further: a peer whose clock runs
/// late is cut off before its own clock says its certificate expired, and
/// its next handshake is refused until its renewal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PeerExpiry {
    valid_through_ms: u64,
}

impl PeerExpiry {
    /// A peer authenticated through `valid_through_ms`.
    #[cfg(test)]
    pub(super) const fn through(valid_through_ms: u64) -> Self {
        Self { valid_through_ms }
    }

    /// The end of the path that authenticates `chain` (leaf first, then the
    /// intermediates the peer presented) under `roots` for `usage` at
    /// `now_ms`. This is the path the handshake's verifier built: the same
    /// chain, anchors, usage and verification, judged at the same moment.
    /// Certificates the peer presented off that path do not count.
    pub(super) fn verified(
        roots: &RootCertStore,
        chain: &[CertificateDer<'_>],
        usage: KeyUsage,
        now_ms: u64,
    ) -> io::Result<Self> {
        let (leaf, intermediates) = chain.split_first().ok_or_else(not_authenticated)?;
        let end_entity = EndEntityCert::try_from(leaf).map_err(|_| not_authenticated())?;
        let path = end_entity
            .verify_for_usage(
                provider().signature_verification_algorithms.all,
                &roots.roots,
                intermediates,
                UnixTime::since_unix_epoch(Duration::from_millis(now_ms)),
                usage,
                None,
                None,
            )
            .map_err(|_| not_authenticated())?;
        let mut valid_through_ms = validity(leaf)?.not_after_ms;
        for intermediate in path.intermediate_certificates() {
            valid_through_ms = valid_through_ms.min(validity(&intermediate.der())?.not_after_ms);
        }
        Ok(Self { valid_through_ms })
    }

    #[cfg(test)]
    pub(super) fn valid_through_ms(&self) -> u64 {
        self.valid_through_ms
    }

    /// Whether the peer is still authenticated at `now_ms`.
    pub(super) fn contains(&self, now_ms: u64) -> bool {
        now_ms <= self.valid_through_ms
    }

    /// How long the peer stays authenticated, judged at `now_ms`: until the
    /// first millisecond past its end. `None` once it has ended.
    pub(super) fn remaining(&self, now_ms: u64) -> Option<Duration> {
        self.contains(now_ms).then(|| {
            Duration::from_millis((self.valid_through_ms - now_ms).saturating_add(1))
        })
    }

    /// Completes once the peer is no longer authenticated. One timer, armed
    /// for the remaining time and checked against the wall clock when it
    /// fires: a wall clock stepped back since re-arms it. Nothing polls.
    pub(super) async fn expired(self) {
        while let Some(remaining) = self.remaining(wall_ms()) {
            sleep(remaining).await;
        }
    }
}

fn not_authenticated() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "the peer certificate chain is not valid now",
    )
}

/// Why a keeper ended a connection at its peer's [`PeerExpiry`].
pub(super) fn peer_expired() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "the peer certificate expired; the peer reconnects with its renewal",
    )
}
