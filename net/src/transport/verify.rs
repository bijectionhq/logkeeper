//! Verification of signed identities and keeper TLS certificates.

use std::{sync::Arc, time::Duration};

use logkeeper_contract::{IdentitySignature, IdentityVerifier, SignKind, signed_bytes};
use tokio_rustls::rustls::{
    self, CertificateError, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_cert_signed_by_trust_anchor,
    },
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
};

use super::crypto::provider;
use crate::certificate::{Named, named};

/// [`IdentityVerifier`]
/// over the cell's CA: the chain must reach the trust anchors at the
/// signing time, the leaf must be in the `keepers` pool and name the keeper,
/// and the signature must verify under the leaf's key in the scheme given.
#[derive(Clone, Debug)]
pub struct CaIdentityVerifier {
    pub(super) roots: Arc<RootCertStore>,
}

impl CaIdentityVerifier {
    pub fn new(roots: RootCertStore) -> Self {
        Self {
            roots: Arc::new(roots),
        }
    }
}

impl CaIdentityVerifier {
    /// What the leaf names, if its chain reaches the trust anchors at
    /// `at_ms` and `signature` verifies under it over `context ‖ message`.
    fn signed(
        &self,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> Option<Named> {
        let (leaf, intermediates) = signature.chain().split_first()?;
        let leaf = CertificateDer::from(leaf.as_slice());
        let intermediates: Vec<CertificateDer<'_>> = intermediates
            .iter()
            .map(|c| CertificateDer::from(c.as_slice()))
            .collect();
        let algorithms = provider().signature_verification_algorithms;
        let parsed = ParsedCertificate::try_from(&leaf).ok()?;
        let at = UnixTime::since_unix_epoch(Duration::from_millis(at_ms));
        verify_server_cert_signed_by_trust_anchor(
            &parsed,
            &self.roots,
            &intermediates,
            at,
            algorithms.all,
        )
        .ok()?;
        let named = named(&leaf).ok()?;
        let end_entity = webpki::EndEntityCert::try_from(&leaf).ok()?;
        let scheme = SignatureScheme::from(signature.scheme);
        let message = signed_bytes(kind, bytes);
        algorithms
            .mapping
            .iter()
            .filter(|(s, _)| *s == scheme)
            .flat_map(|(_, algs)| algs.iter())
            .any(|alg| {
                end_entity
                    .verify_signature(*alg, &message, signature.signature())
                    .is_ok()
            })
            .then_some(named)
    }
}

impl IdentityVerifier for CaIdentityVerifier {
    fn verify_identity(
        &self,
        keeper: logkeeper_contract::KeeperId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        self.signed(at_ms, kind, bytes, signature)
            .is_some_and(|n| n.node.0 == keeper.0 && n.is_keeper())
    }

    fn verify_node(
        &self,
        node: logkeeper_contract::NodeId,
        cell: &logkeeper_contract::CellId,
        pool: &logkeeper_contract::PoolId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        self.signed(at_ms, kind, bytes, signature).is_some_and(|n| {
            n.node == node && n.caller.scope.cell == *cell && n.caller.scope.pool == *pool
        })
    }
}

/// A keeper's server certificate must chain to the trust anchors and be in
/// the `keepers` pool. Which keeper it names is checked after the handshake
/// against the keeper the client dialed.
#[derive(Debug)]
pub(super) struct KeeperVerifier {
    pub(super) roots: Arc<RootCertStore>,
    pub(super) algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for KeeperVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let certificate = ParsedCertificate::try_from(end_entity)?;
        verify_server_cert_signed_by_trust_anchor(
            &certificate,
            &self.roots,
            intermediates,
            now,
            self.algorithms.all,
        )?;
        match named(end_entity) {
            Ok(named) if named.is_keeper() => Ok(ServerCertVerified::assertion()),
            _ => Err(CertificateError::NotValidForName.into()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}
