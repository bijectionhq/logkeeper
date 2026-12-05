use std::sync::Arc;

use logkeeper_contract::Zone;
use logkeeper_contract::{CellId, IdentitySigner, IdentityVerifier, KeeperId, PoolId, SignKind};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, SanType,
};
use tokio_rustls::rustls::{
    RootCertStore,
    client::danger::ServerCertVerifier,
    pki_types::{PrivateKeyDer, ServerName, UnixTime},
};

use super::{identity::ReloadingIdentity, provider, verify::KeeperVerifier};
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
        feed_key: logkeeper_contract::FeedKey::default(),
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
                zone: Zone::new(format!("z{k}")).unwrap(),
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

#[tokio::test]
async fn the_node_reuses_one_tls_connection_and_opens_at_most_two_under_load() {
    use std::{
        io,
        sync::{Condvar, Mutex, atomic::{AtomicUsize, Ordering}},
        time::Duration,
    };
    use logkeeper_contract::Caller;
    use logkeeper_proto::{SegReply, SegRequest};
    use tokio::{net::TcpListener, sync::Semaphore, task::JoinSet, time::timeout};

    use super::{StaticDiscovery, connect, serve_connection};
    use crate::SegmentService;

    struct Service {
        entered: Semaphore,
        released: Mutex<bool>,
        wake: Condvar,
    }

    impl SegmentService for Service {
        fn step(&self, _: &Caller, request: SegRequest) -> io::Result<SegReply> {
            if let SegRequest::Witness { nonce, .. } = request
                && nonce == [0; 32]
            {
                self.entered.add_permits(1);
                let (_guard, expired) = self.wake.wait_timeout_while(
                    self.released.lock().unwrap(), Duration::from_secs(10), |released| !*released,
                ).unwrap();
                assert!(!expired.timed_out());
            }
            Ok(SegReply::Created)
        }
    }

    let (issuer, roots) = ca();
    let id = logkeeper_contract::KeeperId(1);
    let acceptor = keeper(&issuer, &roots, 1, PoolId::KEEPERS).acceptor().unwrap();
    let node = keeper(&issuer, &roots, 7, "p");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let transport = connect(node, Arc::new(StaticDiscovery::new([(id, address)])));
    let sockets = Arc::new(AtomicUsize::new(0));
    let service = Arc::new(Service {
        entered: Semaphore::new(0),
        released: Mutex::new(false),
        wake: Condvar::new(),
    });
    let server = tokio::spawn({
        let sockets = sockets.clone();
        let service = service.clone();
        async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (socket, _) = accepted.unwrap();
                        sockets.fetch_add(1, Ordering::Relaxed);
                        let acceptor = acceptor.clone();
                        let service = service.clone();
                        connections.spawn(async move {
                            serve_connection(socket, acceptor, &CellId::new("c").unwrap(), service).await
                        });
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        }
    });
    let witness = |value| SegRequest::Witness {
        cell: CellId::new("c").unwrap(),
        nonce: [value; 32],
    };
    let mut calls = JoinSet::new();
    let mut block_call = || {
        let transport = transport.clone();
        let request = witness(0);
        calls.spawn(async move { crate::call(transport.as_ref(), id, &request).await });
    };
    let deadline = Duration::from_secs(4);
    block_call();
    timeout(deadline, service.entered.acquire()).await.unwrap().unwrap().forget();
    let reply = timeout(deadline, crate::call(transport.as_ref(), id, &witness(1))).await.unwrap();
    assert_eq!(reply, Ok(SegReply::Created));
    assert_eq!(sockets.load(Ordering::Relaxed), 1);

    for _ in 0..24 {
        block_call();
    }
    timeout(deadline, service.entered.acquire_many(24)).await.unwrap().unwrap().forget();
    assert_eq!(sockets.load(Ordering::Relaxed), 2);

    *service.released.lock().unwrap() = true;
    service.wake.notify_all();
    while let Some(call) = calls.join_next().await {
        assert_eq!(call.unwrap(), Ok(SegReply::Created));
    }
    server.abort();
}

#[tokio::test]
async fn the_keeper_refuses_the_previous_transport_format() {
    use std::io;
    use logkeeper_contract::Caller;
    use logkeeper_proto::{SegReply, SegRequest};
    use tokio::net::{TcpListener, TcpStream};

    struct Unused;
    impl crate::SegmentService for Unused {
        fn step(&self, _: &Caller, _: SegRequest) -> io::Result<SegReply> {
            panic!("a retired ALPN cannot dispatch a segment request");
        }
    }

    let (issuer, roots) = ca();
    let acceptor = keeper(&issuer, &roots, 1, PoolId::KEEPERS).acceptor().unwrap();
    let connector = keeper(&issuer, &roots, 7, "p").connector().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        super::serve_connection(socket, acceptor, &CellId::new("c").unwrap(), Arc::new(Unused)).await
    });
    let socket = TcpStream::connect(address).await.unwrap();
    let legacy = connector.with_alpn(vec![b"logkeeper/kernel/2".to_vec()]);
    assert!(legacy.connect(ServerName::try_from("logkeeper").unwrap(), socket).await.is_err());
    assert!(server.await.unwrap().is_err());
}
