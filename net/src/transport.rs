//! The keeper wire over mutually authenticated TLS (ALPN `logkeeper/kernel/2`).
//!
//! Every node (database node, repairer, keeper) holds one certificate whose
//! URI SANs name it:
//!
//! - `urn:logkeeper:node:<uuid>`
//! - `urn:logkeeper:cell:<cell>` and `urn:logkeeper:pool:<pool>`
//!
//! That triple is the whole identity (IDEAL L7): a certificate names who is
//! speaking, never what it may do. Keepers are the reserved pool `keepers`
//! (`PoolId::KEEPERS`). A `urn:logkeeper:role:` SAN means nothing and is
//! ignored.
//!
//! The keeper derives the request's [`Caller`](logkeeper_contract::Caller)
//! from the authenticated peer certificate alone (`caller`); no message
//! carries an identity as proof.
//! It serves only callers of its own cell ([`serve_connection`]); what a
//! caller may do to a segment follows from the segment's pool
//! (`keeper::in_scope`, behind [`crate::SegmentService`]).
//! `Caller.key` is the SHA-256 of the certificate's SubjectPublicKeyInfo
//! (`Transport::identity_id`), and `Caller.node` is the certificate's node UUID.
//!
//! Clients reach keepers through a [`Discovery`] (`<uuid>.<domain>:5448` in
//! DNS deployments) and check that the answering certificate names the
//! keeper they asked for in the `keepers` pool.

use std::{sync::Arc, time::Duration};

use logkeeper_contract::{IdentitySignature, IdentityVerifier, SignKind, signed_message};
use tokio_rustls::rustls::{
    self, CertificateError, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_cert_signed_by_trust_anchor,
    },
    crypto::{WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
};

use crate::certificate::{Named, named};

mod client;
mod discovery;
mod identity;
mod serve;

pub use client::connect;
pub use discovery::{
    DISCOVERY_ENV, Discovery, DnsDiscovery, KEEPER_PORT, KEEPERS_ENV, StaticDiscovery,
    environment_discovery,
};
pub use identity::ReloadingIdentity;
pub use serve::serve_connection;

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// [`IdentityVerifier`]
/// over the cell's CA: the chain must reach the trust anchors at the
/// signing time, the leaf must be in the `keepers` pool and name the keeper,
/// and the signature must verify under the leaf's key in the scheme given.
#[derive(Clone, Debug)]
pub struct CaIdentityVerifier {
    roots: Arc<RootCertStore>,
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
        let (leaf, intermediates) = signature.chain.split_first()?;
        let leaf = CertificateDer::from(leaf.as_slice());
        let intermediates: Vec<CertificateDer<'_>> = intermediates
            .iter()
            .map(|c| CertificateDer::from(c.as_slice()))
            .collect();
        let algorithms = provider().signature_verification_algorithms;
        let parsed = ParsedCertificate::try_from(&leaf).ok()?;
        let at = UnixTime::since_unix_epoch(Duration::from_millis(at_ms));
        verify_server_cert_signed_by_trust_anchor(&parsed, &self.roots, &intermediates, at, algorithms.all)
            .ok()?;
        let named = named(&leaf).ok()?;
        let end_entity = webpki::EndEntityCert::try_from(&leaf).ok()?;
        let scheme = SignatureScheme::from(signature.scheme);
        let message = signed_message(kind, bytes);
        algorithms
            .mapping
            .iter()
            .filter(|(s, _)| *s == scheme)
            .flat_map(|(_, algs)| algs.iter())
            .any(|alg| {
                end_entity
                    .verify_signature(*alg, &message, &signature.signature)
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
        node: logkeeper_contract::KeeperId,
        cell: &logkeeper_contract::CellId,
        pool: &logkeeper_contract::PoolId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        self.signed(at_ms, kind, bytes, signature).is_some_and(|n| {
            n.node.0 == node.0
                && n.caller.scope.cell == *cell
                && n.caller.scope.pool == *pool
        })
    }
}

/// A keeper's server certificate must chain to the trust anchors and be in
/// the `keepers` pool. Which keeper it names is checked after the handshake
/// against the keeper the client dialed.
#[derive(Debug)]
struct KeeperVerifier {
    roots: Arc<RootCertStore>,
    algorithms: WebPkiSupportedAlgorithms,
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
            Ok(named) if named.is_keeper() => {
                Ok(ServerCertVerified::assertion())
            }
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

#[cfg(test)]
mod identity_tests {
    use logkeeper_contract::{CellId, IdentitySigner, KeeperId, PoolId};
    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
        SanType,
    };
    use tokio_rustls::rustls::pki_types::PrivateKeyDer;

    use super::*;
    use crate::certificate::NodeIdentity;

    fn ca() -> (Issuer<'static, KeyPair>, RootCertStore) {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.der().clone()).unwrap();
        (Issuer::new(params, key), roots)
    }

    /// A certificate in cell `c` and `pool` (`keepers` for a keeper).
    fn keeper(issuer: &Issuer<'_, KeyPair>, roots: &RootCertStore, id: u128, pool: &str) -> NodeIdentity {
        issue(issuer, roots, id, "c", pool, &[])
    }

    /// A certificate naming `{cell, pool, node}` and any `extra` URI SANs.
    fn issue(
        issuer: &Issuer<'_, KeyPair>,
        roots: &RootCertStore,
        id: u128,
        cell: &str,
        pool: &str,
        extra: &[&str],
    ) -> NodeIdentity {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        let uuid = uuid::Uuid::from_u128(id);
        params.subject_alt_names = [
            format!("urn:logkeeper:node:{uuid}"),
            format!("urn:logkeeper:cell:{cell}"),
            format!("urn:logkeeper:pool:{pool}"),
        ]
        .into_iter()
        .chain(extra.iter().map(|uri| (*uri).to_owned()))
        .map(|uri| SanType::URI(uri.try_into().unwrap()))
        .collect();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let certificate = params.signed_by(&key, issuer).unwrap();
        NodeIdentity::new(
            vec![certificate.der().clone()],
            PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            roots.clone(),
        )
        .unwrap()
    }

    fn now_ms() -> u64 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        u64::try_from(now.as_millis()).unwrap()
    }

    #[test]
    fn identity_signatures_verify_only_for_the_named_keeper_under_the_cells_ca() {
        let (issuer, roots) = ca();
        let one = keeper(&issuer, &roots, 1, PoolId::KEEPERS);
        let verifier = one.identity_verifier();
        let k1 = logkeeper_contract::KeeperId(1);
        let k2 = logkeeper_contract::KeeperId(2);
        assert_eq!(IdentitySigner::keeper(&one), k1);
        let signature = one.sign(SignKind::Fenced, b"m").unwrap();
        let now = now_ms();
        assert!(verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &signature));
        assert!(!verifier.verify_identity(k2, now, SignKind::Fenced, b"m", &signature));
        assert!(!verifier.verify_identity(k1, now, SignKind::Attestation, b"m", &signature));
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"n", &signature));
        let mut tampered = signature.clone();
        let last = tampered.signature.len() - 1;
        tampered.signature[last] ^= 1;
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &tampered));
        // Another CA's keeper, or a certificate outside the `keepers` pool, does not count.
        let (other_issuer, other_roots) = ca();
        let stranger = keeper(&other_issuer, &other_roots, 1, PoolId::KEEPERS);
        let foreign = stranger.sign(SignKind::Fenced, b"m").unwrap();
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &foreign));
        let node = keeper(&issuer, &roots, 1, "p");
        let by_node = node.sign(SignKind::Fenced, b"m").unwrap();
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &by_node));
    }

    #[test]
    fn a_fence_certificate_survives_the_keepers_certificate_renewal() {
        use logkeeper_contract::{
            CellId, DbId, DbRef, FenceCertificate, KeeperId, LOG_FORMAT, Lsn, Member, NodeId,
            PoolId, Predecessor, SegmentGenesis, SegmentRef, SignedFenced, chain_base,
        };
        let (issuer, roots) = ca();
        let (one, two) = (keeper(&issuer, &roots, 1, PoolId::KEEPERS), keeper(&issuer, &roots, 2, PoolId::KEEPERS));
        let verifier = one.identity_verifier();
        let segment = SegmentRef::new(SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(1),
            },
            writer: [1; 32],
            writer_node: NodeId(1),
            segment_key: [2; 32],
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: (1..=3)
                .map(|k| Member {
                    keeper: KeeperId(k),
                    zone: format!("z{k}"),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce: 1,
        });
        let at = now_ms();
        let base = chain_base(segment.id);
        let sign = |identity: &NodeIdentity, at_ms| {
            SignedFenced::sign(identity, segment.id, Lsn(0), base, at_ms).unwrap()
        };
        let old = FenceCertificate {
            replies: vec![sign(&one, at), sign(&two, at)],
        };
        assert_eq!(old.check(&segment, &verifier), Ok((Lsn(0), base, true)));
        // Keeper 1 renews: a new certificate under a new key.
        let renewed = keeper(&issuer, &roots, 1, PoolId::KEEPERS);
        let fresh = FenceCertificate {
            replies: vec![sign(&renewed, at + 1), sign(&two, at + 1)],
        };
        assert_ne!(old.replies[0].signature.chain, fresh.replies[0].signature.chain);
        assert_eq!(fresh.check(&segment, &verifier), Ok((Lsn(0), base, true)));
        assert_eq!(old.check(&segment, &verifier), Ok((Lsn(0), base, true)));
        // Judged at its signed time: before the certificate existed, the
        // chain does not verify.
        let early = FenceCertificate {
            replies: vec![sign(&one, 1_000), sign(&two, at)],
        };
        assert!(early.check(&segment, &verifier).is_err());
        // A node certificate (pool `p`, not `keepers`), or another CA's
        // keeper, signs no fence reply.
        let node = keeper(&issuer, &roots, 1, "p");
        let (other_issuer, other_roots) = ca();
        let stranger = keeper(&other_issuer, &other_roots, 1, PoolId::KEEPERS);
        for impostor in [node, stranger] {
            let forged = FenceCertificate {
                replies: vec![sign(&impostor, at), sign(&two, at)],
            };
            assert!(forged.check(&segment, &verifier).is_err());
        }
    }

    fn ca_pem() -> (Issuer<'static, KeyPair>, String, RootCertStore) {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let pem = certificate.pem();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.der().clone()).unwrap();
        (Issuer::new(params, key), pem, roots)
    }

    fn cert_pem(
        issuer: &Issuer<'_, KeyPair>,
        id: u128,
        pool: &str,
    ) -> (String, String) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        let uuid = uuid::Uuid::from_u128(id);
        params.subject_alt_names = [
            format!("urn:logkeeper:node:{uuid}"),
            "urn:logkeeper:cell:c".into(),
            format!("urn:logkeeper:pool:{pool}"),
        ]
        .into_iter()
        .map(|uri| SanType::URI(uri.try_into().unwrap()))
        .collect();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let certificate = params.signed_by(&key, issuer).unwrap();
        (certificate.pem(), key.serialize_pem())
    }

    #[test]
    fn reloading_identity_swaps_on_file_change_and_rejects_corrupt_or_mismatched() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        let ca_path = dir.path().join("ca.pem");

        let (issuer, ca_pem_str, _) = ca_pem();
        let (cert1, key1) = cert_pem(&issuer, 1, PoolId::KEEPERS);
        std::fs::write(&ca_path, &ca_pem_str).unwrap();
        std::fs::write(&cert_path, &cert1).unwrap();
        std::fs::write(&key_path, &key1).unwrap();

        let reloading =
            ReloadingIdentity::load(cert_path.clone(), key_path.clone(), ca_path.clone()).unwrap();
        let k1 = logkeeper_contract::KeeperId(1);
        let sig1 = reloading.sign(SignKind::Fenced, b"before").unwrap();
        assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"before", &sig1));
        assert!(!reloading.reload().unwrap());

        // Renewed cert + new key for the same keeper swaps cleanly.
        let (cert2, key2) = cert_pem(&issuer, 1, PoolId::KEEPERS);
        std::fs::write(&cert_path, &cert2).unwrap();
        std::fs::write(&key_path, &key2).unwrap();
        assert!(reloading.reload().unwrap());
        let sig2 = reloading.sign(SignKind::Fenced, b"after").unwrap();
        assert_ne!(sig1.chain, sig2.chain);
        // Both old and new signatures verify against the cell CA.
        assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"before", &sig1));
        assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"after", &sig2));

        // Corrupt / partial PEM on disk is refused and keeps sig2's active identity.
        std::fs::write(&cert_path, "-----BEGIN CERTIFICATE-----\ntruncated").unwrap();
        assert!(reloading.reload().is_err());
        let sig_still = reloading.sign(SignKind::Fenced, b"still").unwrap();
        assert_eq!(sig_still.chain, sig2.chain);

        // Wrong node UUID or wrong pool are refused, keeping sig2's identity.
        for (bad_id, bad_pool) in [(2, PoolId::KEEPERS), (1, "p")] {
            let (bad_cert, bad_key) = cert_pem(&issuer, bad_id, bad_pool);
            std::fs::write(&cert_path, &bad_cert).unwrap();
            std::fs::write(&key_path, &bad_key).unwrap();
            assert!(reloading.reload().is_err());
            assert_eq!(
                reloading.sign(SignKind::Fenced, b"unchanged").unwrap().chain,
                sig2.chain
            );
        }
    }

    #[test]
    fn identity_is_cell_pool_node_and_a_role_san_is_ignored() {
        let (issuer, roots) = ca();
        let plain = issue(&issuer, &roots, 7, "c", "p", &[]);
        assert_eq!(plain.node(), KeeperId(7));
        assert_eq!(plain.caller().scope.cell.as_str(), "c");
        assert_eq!(plain.caller().scope.pool.as_str(), "p");
        assert!(!plain.named.is_keeper());
        // A leftover role SAN changes nothing: it neither grants keeper
        // standing nor is required.
        let claims = issue(&issuer, &roots, 7, "c", "p", &["urn:logkeeper:role:keeper"]);
        assert_eq!(claims.caller().scope, plain.caller().scope);
        assert_eq!(claims.node(), plain.node());
        assert!(!claims.named.is_keeper());
        assert!(claims.acceptor().is_err());
        let keeper = issue(&issuer, &roots, 8, "c", PoolId::KEEPERS, &["urn:logkeeper:role:node"]);
        assert!(keeper.named.is_keeper());
        assert!(keeper.acceptor().is_ok());
    }

    #[test]
    fn node_attestations_verify_only_from_the_databases_pool() {
        let (issuer, roots) = ca();
        let verifier = keeper(&issuer, &roots, 1, PoolId::KEEPERS).identity_verifier();
        let (c, p, q) = (
            CellId::new("c").unwrap(),
            PoolId::new("p").unwrap(),
            PoolId::new("q").unwrap(),
        );
        let keepers = PoolId::new(PoolId::KEEPERS).unwrap();
        let node = logkeeper_contract::KeeperId(5);
        let now = now_ms();
        let attest = |identity: &NodeIdentity| identity.sign(SignKind::Attestation, b"a").unwrap();
        let in_p = attest(&keeper(&issuer, &roots, 5, "p"));
        assert!(verifier.verify_node(node, &c, &p, now, SignKind::Attestation, b"a", &in_p));
        assert!(!verifier.verify_node(node, &c, &q, now, SignKind::Attestation, b"a", &in_p));
        let other_cell = CellId::new("d").unwrap();
        assert!(!verifier.verify_node(node, &other_cell, &p, now, SignKind::Attestation, b"a", &in_p));
        // A keeper's certificate attests for no database of another pool.
        let by_keeper = attest(&keeper(&issuer, &roots, 5, PoolId::KEEPERS));
        assert!(!verifier.verify_node(node, &c, &p, now, SignKind::Attestation, b"a", &by_keeper));
        assert!(verifier.verify_node(node, &c, &keepers, now, SignKind::Attestation, b"a", &by_keeper));
    }

    #[test]
    fn a_client_refuses_a_node_pool_server_certificate() {
        let (issuer, roots) = ca();
        // A node certificate (pool `p`) never passes as a keeper.
        let node = keeper(&issuer, &roots, 10, "p");
        let verifier = KeeperVerifier {
            roots: Arc::new(roots),
            algorithms: provider().signature_verification_algorithms,
        };
        let name = ServerName::try_from("logkeeper").unwrap();
        let leaf = node.chain[0].clone();
        assert!(
            verifier
                .verify_server_cert(&leaf, &[], &name, &[], UnixTime::now())
                .is_err()
        );
    }
}
