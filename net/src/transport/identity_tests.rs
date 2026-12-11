use std::sync::Arc;

use logkeeper_contract::Zone;
use logkeeper_contract::{CellId, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, NodeId, PoolId, SignKind};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, SanType,
    date_time_ymd,
};
use tokio_rustls::rustls::{
    RootCertStore,
    client::danger::ServerCertVerifier,
    pki_types::{PrivateKeyDer, ServerName, UnixTime},
};

use super::{crypto::provider, identity::ReloadingIdentity, verify::KeeperVerifier};
use crate::certificate::NodeIdentity;
use crate::lifetime::Standing;

pub(super) fn ca() -> (Issuer<'static, KeyPair>, RootCertStore) {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let certificate = params.self_signed(&key).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.der().clone()).unwrap();
    (Issuer::new(params, key), roots)
}

/// A certificate in cell `c` and `pool` (`keepers` for a keeper).
pub(super) fn keeper(
    issuer: &Issuer<'_, KeyPair>,
    roots: &RootCertStore,
    id: u128,
    pool: &str,
) -> NodeIdentity {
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
    try_issue(issuer, roots, id, cell, pool, extra).unwrap()
}

fn try_issue(
    issuer: &Issuer<'_, KeyPair>,
    roots: &RootCertStore,
    id: u128,
    cell: &str,
    pool: &str,
    extra: &[&str],
) -> std::io::Result<NodeIdentity> {
    try_issue_in(issuer, roots, id, cell, default_domain(pool), pool, extra)
}

/// A certificate naming exactly `{cell, pool, node}`, the domain SAN
/// `domain` if any, and `extra`.
fn try_issue_in(
    issuer: &Issuer<'_, KeyPair>,
    roots: &RootCertStore,
    id: u128,
    cell: &str,
    domain: Option<String>,
    pool: &str,
    extra: &[&str],
) -> std::io::Result<NodeIdentity> {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    let uuid = uuid::Uuid::from_u128(id);
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{uuid}"),
        format!("urn:logkeeper:cell:{cell}"),
        format!("urn:logkeeper:pool:{pool}"),
    ]
    .into_iter()
    .chain(domain)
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
}

pub(super) fn now_ms() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(now.as_millis()).unwrap()
}

#[test]
fn identity_signatures_verify_only_for_the_named_keeper_under_the_cells_ca() {
    let (issuer, roots) = ca();
    let one = keeper(&issuer, &roots, 1, PoolId::KEEPERS);
    let verifier = one.identity_verifier();
    let k1 = logkeeper_contract::KeeperId(1);
    let k2 = logkeeper_contract::KeeperId(2);
    assert_eq!(one.node(), NodeId(k1.0));
    let signature = one.sign(SignKind::Fenced, b"m").unwrap();
    let now = now_ms();
    assert!(verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &signature));
    assert!(!verifier.verify_identity(k2, now, SignKind::Fenced, b"m", &signature));
    assert!(!verifier.verify_identity(k1, now, SignKind::Attestation, b"m", &signature));
    assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"n", &signature));
    let mut wire = Vec::new();
    signature.put(&mut wire);
    *wire.last_mut().unwrap() ^= 1;
    let (tampered, rest) = IdentitySignature::take(&wire).unwrap();
    assert!(rest.is_empty());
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
        CellId, DbId, DbRef, FenceCertificate, KeeperId, LOG_FORMAT, Lsn, Member, NodeId, PoolId,
        Predecessor, SegmentGenesis, SegmentRef, SignedFenced, chain_base,
    };
    let (issuer, roots) = ca();
    let (one, two) = (
        keeper(&issuer, &roots, 1, PoolId::KEEPERS),
        keeper(&issuer, &roots, 2, PoolId::KEEPERS),
    );
    let verifier = one.identity_verifier();
    let segment = SegmentRef::new(SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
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
    assert_ne!(
        old.replies[0].signature.chain(),
        fresh.replies[0].signature.chain()
    );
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

pub(super) fn ca_pem() -> (Issuer<'static, KeyPair>, String, RootCertStore) {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let certificate = params.self_signed(&key).unwrap();
    let pem = certificate.pem();
    let mut roots = RootCertStore::empty();
    roots.add(certificate.der().clone()).unwrap();
    (Issuer::new(params, key), pem, roots)
}

fn cert_pem(issuer: &Issuer<'_, KeyPair>, id: u128, pool: &str) -> (String, String) {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    let uuid = uuid::Uuid::from_u128(id);
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{uuid}"),
        "urn:logkeeper:cell:c".into(),
        format!("urn:logkeeper:pool:{pool}"),
    ]
    .into_iter()
    .chain(default_domain(pool))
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

    // A renewal under a new key is a new identity: refused.
    let (other_cert, other_key) = cert_pem(&issuer, 1, PoolId::KEEPERS);
    std::fs::write(&cert_path, &other_cert).unwrap();
    std::fs::write(&key_path, &other_key).unwrap();
    assert!(reloading.reload().is_err());
    assert_eq!(
        reloading.sign(SignKind::Fenced, b"kept").unwrap().chain(),
        sig1.chain()
    );

    // A renewal re-issued for the same key swaps cleanly.
    let key = KeyPair::from_pem(&key1).unwrap();
    let cert2 = leaf_pem(
        &issuer,
        &key,
        1,
        PoolId::KEEPERS,
        (2020, 1, 1),
        (4096, 1, 1),
    );
    std::fs::write(&cert_path, &cert2).unwrap();
    std::fs::write(&key_path, &key1).unwrap();
    assert!(reloading.reload().unwrap());
    let sig2 = reloading.sign(SignKind::Fenced, b"after").unwrap();
    assert_ne!(sig1.chain(), sig2.chain());
    // Both old and new signatures verify against the cell CA.
    assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"before", &sig1));
    assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"after", &sig2));

    // Corrupt / partial PEM on disk is refused and keeps sig2's active identity.
    std::fs::write(&cert_path, "-----BEGIN CERTIFICATE-----\ntruncated").unwrap();
    assert!(reloading.reload().is_err());
    let sig_still = reloading.sign(SignKind::Fenced, b"still").unwrap();
    assert_eq!(sig_still.chain(), sig2.chain());

    // Wrong node UUID or wrong pool are refused, keeping sig2's identity.
    for (bad_id, bad_pool) in [(2, PoolId::KEEPERS), (1, "p")] {
        let (bad_cert, bad_key) = cert_pem(&issuer, bad_id, bad_pool);
        std::fs::write(&cert_path, &bad_cert).unwrap();
        std::fs::write(&key_path, &bad_key).unwrap();
        assert!(reloading.reload().is_err());
        assert_eq!(
            reloading
                .sign(SignKind::Fenced, b"unchanged")
                .unwrap()
                .chain(),
            sig2.chain()
        );
    }
}

#[test]
fn identity_is_cell_pool_and_node() {
    let (issuer, roots) = ca();
    let plain = issue(&issuer, &roots, 7, "c", "p", &[]);
    assert_eq!(plain.node(), logkeeper_contract::NodeId(7));
    assert_eq!(plain.caller().scope.cell.as_str(), "c");
    assert_eq!(plain.caller().scope.pool.as_str(), "p");
    assert!(!plain.named.is_keeper());
    assert!(try_issue(&issuer, &roots, 7, "c", "p", &["urn:logkeeper:role:keeper"]).is_err());
    let keeper = issue(&issuer, &roots, 8, "c", PoolId::KEEPERS, &[]);
    assert!(keeper.named.is_keeper());
    assert!(keeper.acceptor().is_ok());
}

/// R88 test 2 (certificates): a data-pool certificate names exactly one
/// storage domain and a reserved pool's names none; any other certificate
/// yields no caller, so no identity loads from it and no handshake admits it.
#[test]
fn a_data_pool_certificate_must_name_one_domain() {
    let (issuer, roots) = ca();
    let domain = |name: &str| Some(format!("urn:logkeeper:domain:{name}"));
    let node = try_issue_in(&issuer, &roots, 7, "c", domain("d1"), "p", &[]).unwrap();
    assert_eq!(node.caller().domain, logkeeper_contract::DomainId::new("d1"));
    assert!(node.caller().in_domain(&logkeeper_contract::DomainId::new("d1").unwrap()));
    assert!(!node.caller().in_domain(&logkeeper_contract::DomainId::new("d2").unwrap()));
    // A data pool without a domain, with two, or with a domain that is not
    // one path segment.
    assert!(try_issue_in(&issuer, &roots, 7, "c", None, "p", &[]).is_err());
    assert!(
        try_issue_in(&issuer, &roots, 7, "c", domain("d1"), "p", &["urn:logkeeper:domain:d2"])
            .is_err()
    );
    assert!(try_issue_in(&issuer, &roots, 7, "c", domain(".."), "p", &[]).is_err());
    assert!(try_issue_in(&issuer, &roots, 7, "c", domain("a/b"), "p", &[]).is_err());
    // A keeper or control certificate names no domain.
    let keeper = try_issue_in(&issuer, &roots, 8, "c", None, PoolId::KEEPERS, &[]).unwrap();
    assert_eq!(keeper.caller().domain, None);
    for reserved in [PoolId::KEEPERS, PoolId::CONTROL] {
        assert!(try_issue_in(&issuer, &roots, 8, "c", domain("d1"), reserved, &[]).is_err());
    }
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
    let node = NodeId(5);
    let now = now_ms();
    let attest = |identity: &NodeIdentity| identity.sign(SignKind::Attestation, b"a").unwrap();
    let in_p = attest(&keeper(&issuer, &roots, 5, "p"));
    assert!(verifier.verify_node(node, &c, &p, now, SignKind::Attestation, b"a", &in_p));
    assert!(!verifier.verify_node(node, &c, &q, now, SignKind::Attestation, b"a", &in_p));
    let other_cell = CellId::new("d").unwrap();
    assert!(!verifier.verify_node(
        node,
        &other_cell,
        &p,
        now,
        SignKind::Attestation,
        b"a",
        &in_p
    ));
    // A keeper's certificate attests for no database of another pool.
    let by_keeper = attest(&keeper(&issuer, &roots, 5, PoolId::KEEPERS));
    assert!(!verifier.verify_node(node, &c, &p, now, SignKind::Attestation, b"a", &by_keeper));
    assert!(verifier.verify_node(
        node,
        &c,
        &keepers,
        now,
        SignKind::Attestation,
        b"a",
        &by_keeper
    ));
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
    use logkeeper_contract::Caller;
    use logkeeper_proto::{SegReply, SegRequest};
    use std::{
        io,
        sync::{
            Condvar, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };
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
                let (_guard, expired) = self
                    .wake
                    .wait_timeout_while(
                        self.released.lock().unwrap(),
                        Duration::from_secs(10),
                        |released| !*released,
                    )
                    .unwrap();
                assert!(!expired.timed_out());
            }
            Ok(SegReply::Created)
        }
    }

    let (issuer, roots) = ca();
    let id = logkeeper_contract::KeeperId(1);
    let acceptor = keeper(&issuer, &roots, 1, PoolId::KEEPERS)
        .acceptor()
        .unwrap();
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
                            serve_connection(socket, acceptor, &CellId::new("c").unwrap(), service, &crate::TransportBudget::from_mib(64).unwrap()).await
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
    timeout(deadline, service.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let reply = timeout(deadline, crate::call(transport.as_ref(), id, &witness(1)))
        .await
        .unwrap();
    assert_eq!(reply, Ok(SegReply::Created));
    assert_eq!(sockets.load(Ordering::Relaxed), 1);

    for _ in 0..24 {
        block_call();
    }
    timeout(deadline, service.entered.acquire_many(24))
        .await
        .unwrap()
        .unwrap()
        .forget();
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
    use logkeeper_contract::Caller;
    use logkeeper_proto::{SegReply, SegRequest};
    use std::io;
    use tokio::net::{TcpListener, TcpStream};

    struct Unused;
    impl crate::SegmentService for Unused {
        fn step(&self, _: &Caller, _: SegRequest) -> io::Result<SegReply> {
            panic!("a retired ALPN cannot dispatch a segment request");
        }
    }

    let (issuer, roots) = ca();
    let acceptor = keeper(&issuer, &roots, 1, PoolId::KEEPERS)
        .acceptor()
        .unwrap();
    let connector = keeper(&issuer, &roots, 7, "p").connector().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        super::serve_connection(
            socket,
            acceptor,
            &CellId::new("c").unwrap(),
            Arc::new(Unused),
            &crate::TransportBudget::from_mib(64).unwrap(),
        )
        .await
    });
    let socket = TcpStream::connect(address).await.unwrap();
    let legacy = connector.with_alpn(vec![b"logkeeper/kernel/2".to_vec()]);
    assert!(
        legacy
            .connect(ServerName::try_from("logkeeper").unwrap(), socket)
            .await
            .is_err()
    );
    assert!(server.await.unwrap().is_err());
}

/// A certificate for `key` naming keeper or node `id` in cell `c` and
/// `pool`, valid from `not_before` to `not_after` (year, month, day).
fn leaf_pem(
    issuer: &Issuer<'_, KeyPair>,
    key: &KeyPair,
    id: u128,
    pool: &str,
    not_before: (i32, u8, u8),
    not_after: (i32, u8, u8),
) -> String {
    let mut params = CertificateParams::default();
    let uuid = uuid::Uuid::from_u128(id);
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{uuid}"),
        "urn:logkeeper:cell:c".into(),
        format!("urn:logkeeper:pool:{pool}"),
    ]
    .into_iter()
    .chain(default_domain(pool))
    .map(|uri| SanType::URI(uri.try_into().unwrap()))
    .collect();
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    params.not_before = date_time_ymd(not_before.0, not_before.1, not_before.2);
    params.not_after = date_time_ymd(not_after.0, not_after.1, not_after.2);
    params.signed_by(key, issuer).unwrap().pem()
}

/// 2020-01-01T00:00:00Z in Unix milliseconds.
const JAN_2020_MS: u64 = 1_577_836_800_000;
const DAY_MS: u64 = 86_400_000;

pub(super) struct Files {
    _dir: tempfile::TempDir,
    cert: std::path::PathBuf,
    key: std::path::PathBuf,
    ca: std::path::PathBuf,
}

impl Files {
    pub(super) fn new(ca: &str, cert: &str, key: &KeyPair) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let files = Self {
            cert: dir.path().join("cert.pem"),
            key: dir.path().join("key.pem"),
            ca: dir.path().join("ca.pem"),
            _dir: dir,
        };
        std::fs::write(&files.ca, ca).unwrap();
        files.write(cert, key);
        files
    }

    pub(super) fn write(&self, cert: &str, key: &KeyPair) {
        std::fs::write(&self.cert, cert).unwrap();
        std::fs::write(&self.key, key.serialize_pem()).unwrap();
    }

    pub(super) fn load(&self) -> ReloadingIdentity {
        ReloadingIdentity::load(self.cert.clone(), self.key.clone(), self.ca.clone()).unwrap()
    }
}

async fn echo<T>(tls: &mut T, value: u8)
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tls.write_all(&[value]).await.unwrap();
    tls.flush().await.unwrap();
    let mut byte = [0; 1];
    tls.read_exact(&mut byte).await.unwrap();
    assert_eq!(byte, [value]);
}

/// A keeper that accepts with `reloading`'s acceptor, taken per connection
/// as the keeper's accept loop does, and echoes bytes back.
fn echo_keeper(
    listener: tokio::net::TcpListener,
    reloading: Arc<ReloadingIdentity>,
) -> tokio::task::JoinHandle<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let acceptor = reloading.acceptor().unwrap();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.tls.accept(socket).await else {
                    return;
                };
                let mut byte = [0; 1];
                while tls.read_exact(&mut byte).await.is_ok() {
                    if tls.write_all(&byte).await.is_err() || tls.flush().await.is_err() {
                        return;
                    }
                }
            });
        }
    })
}

/// SPEC §7.3: a renewal re-issued for the same key is installed in place.
/// The next handshake presents it; a connection established before carries
/// on under the certificate its handshake presented, without a restart.
#[tokio::test]
async fn a_renewal_is_presented_on_new_handshakes_while_an_established_connection_survives() {
    use tokio::net::{TcpListener, TcpStream};

    let (issuer, ca, roots) = ca_pem();
    let key = KeyPair::generate().unwrap();
    let first = leaf_pem(
        &issuer,
        &key,
        1,
        PoolId::KEEPERS,
        (2020, 1, 1),
        (3000, 1, 1),
    );
    let files = Files::new(&ca, &first, &key);
    let reloading = Arc::new(files.load());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = echo_keeper(listener, Arc::clone(&reloading));

    let connector = keeper(&issuer, &roots, 7, "p").connector().unwrap();
    let dial = || {
        let connector = connector.clone();
        async move {
            let socket = TcpStream::connect(address).await.unwrap();
            connector
                .connect(ServerName::try_from("logkeeper").unwrap(), socket)
                .await
                .unwrap()
        }
    };
    let presented = |tls: &tokio_rustls::client::TlsStream<TcpStream>| {
        tls.get_ref().1.peer_certificates().unwrap()[0].clone()
    };

    let mut established = dial().await;
    echo(&mut established, 1).await;
    let before = presented(&established);
    let first_validity = reloading.validity();

    let renewed = leaf_pem(
        &issuer,
        &key,
        1,
        PoolId::KEEPERS,
        (2020, 1, 1),
        (3001, 1, 1),
    );
    files.write(&renewed, &key);
    assert!(reloading.reload().unwrap());
    assert!(reloading.validity().not_after_ms > first_validity.not_after_ms);

    // The established connection is untouched by the renewal.
    echo(&mut established, 2).await;
    assert_eq!(presented(&established), before);

    // A new handshake presents the renewed certificate.
    let mut fresh = dial().await;
    echo(&mut fresh, 3).await;
    assert_ne!(presented(&fresh), before);
    assert_eq!(
        crate::certificate::validity(&presented(&fresh)).unwrap(),
        reloading.validity()
    );
    echo(&mut established, 4).await;
    server.abort();
}

/// SPEC §7.3: a certificate outside its validity window is never presented
/// and never signed with. A renewal that is not valid now, is under another
/// key, or ends before the current certificate is refused; a valid renewal
/// for the same key restores both without a restart.
#[tokio::test]
async fn an_expired_certificate_is_neither_presented_nor_signed_with_until_renewed() {
    use tokio::net::{TcpListener, TcpStream};

    let (issuer, ca, roots) = ca_pem();
    let key = KeyPair::generate().unwrap();
    let expired = leaf_pem(
        &issuer,
        &key,
        1,
        PoolId::KEEPERS,
        (2020, 1, 1),
        (2020, 1, 8),
    );
    let files = Files::new(&ca, &expired, &key);
    // It loads: the keeper starts, and waits for its renewal.
    let reloading = Arc::new(files.load());
    assert_eq!(reloading.validity().standing(now_ms()), Standing::Invalid);
    assert!(reloading.sign(SignKind::Fenced, b"m").is_err());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = echo_keeper(listener, Arc::clone(&reloading));
    let connector = keeper(&issuer, &roots, 7, "p").connector().unwrap();
    let dial = || {
        let connector = connector.clone();
        async move {
            let socket = TcpStream::connect(address).await.unwrap();
            connector
                .connect(ServerName::try_from("logkeeper").unwrap(), socket)
                .await
        }
    };
    assert!(
        dial().await.is_err(),
        "an expired certificate aborts the handshake"
    );

    // Not yet valid: refused.
    let early = leaf_pem(
        &issuer,
        &key,
        1,
        PoolId::KEEPERS,
        (2999, 1, 1),
        (3000, 1, 1),
    );
    files.write(&early, &key);
    assert!(reloading.reload().is_err());
    // Another key: refused.
    let other = KeyPair::generate().unwrap();
    let foreign = leaf_pem(
        &issuer,
        &other,
        1,
        PoolId::KEEPERS,
        (2020, 1, 1),
        (3000, 1, 1),
    );
    files.write(&foreign, &other);
    assert!(reloading.reload().is_err());
    assert_eq!(reloading.validity().standing(now_ms()), Standing::Invalid);
    assert!(dial().await.is_err());

    // Re-issued for the same key: presented and signed with again.
    let renewed = leaf_pem(
        &issuer,
        &key,
        1,
        PoolId::KEEPERS,
        (2020, 1, 1),
        (3000, 1, 1),
    );
    files.write(&renewed, &key);
    assert!(reloading.reload().unwrap());
    assert_eq!(reloading.validity().standing(now_ms()), Standing::Valid);
    let signature = reloading.sign(SignKind::Fenced, b"m").unwrap();
    assert!(reloading.verify_identity(KeeperId(1), now_ms(), SignKind::Fenced, b"m", &signature));
    let mut tls = dial().await.unwrap();
    echo(&mut tls, 5).await;

    // A renewal never ends before the current certificate.
    let shorter = leaf_pem(
        &issuer,
        &key,
        1,
        PoolId::KEEPERS,
        (2020, 1, 1),
        (2999, 1, 1),
    );
    files.write(&shorter, &key);
    assert!(reloading.reload().is_err());
    assert_eq!(
        reloading.sign(SignKind::Fenced, b"n").unwrap().chain(),
        signature.chain()
    );
    server.abort();
}

/// SPEC §7.3: a fence reply is verified by the keeper it names and the
/// chain it carries, judged at its signed time, never by a key the verifier
/// remembers. Replies signed before and after a same-key renewal both
/// verify, the earlier one even after its certificate expired; a reply
/// claiming a time outside the certificate that signed it does not.
#[test]
fn fence_replies_verify_across_a_same_key_renewal() {
    use logkeeper_contract::{Lsn, SegmentId, SignedFenced};

    let (issuer, ca, _) = ca_pem();
    let key = KeyPair::generate().unwrap();
    let identity = |not_before, not_after| {
        let cert = leaf_pem(&issuer, &key, 1, PoolId::KEEPERS, not_before, not_after);
        NodeIdentity::from_pem_bytes(
            cert.as_bytes(),
            key.serialize_pem().as_bytes(),
            ca.as_bytes(),
        )
        .unwrap()
    };
    let old = identity((2020, 1, 1), (2020, 1, 8));
    let renewed = identity((2020, 1, 6), (3000, 1, 1));
    assert_eq!(old.key_digest(), renewed.key_digest());
    let verifier = renewed.identity_verifier();
    let (segment, chain) = (SegmentId(9), [4; 32]);

    let in_old_window = JAN_2020_MS + 2 * DAY_MS;
    let before = SignedFenced::sign(&old, segment, Lsn(3), chain, in_old_window).unwrap();
    let after = SignedFenced::sign(&renewed, segment, Lsn(3), chain, now_ms()).unwrap();
    assert_ne!(before.signature.chain(), after.signature.chain());
    assert_eq!(before.keeper, after.keeper);
    assert!(before.verifies(segment, &verifier));
    assert!(after.verifies(segment, &verifier));
    // In the overlap both certificates stand.
    let overlap = JAN_2020_MS + 6 * DAY_MS;
    assert!(
        SignedFenced::sign(&old, segment, Lsn(3), chain, overlap)
            .unwrap()
            .verifies(segment, &verifier)
    );
    assert!(
        SignedFenced::sign(&renewed, segment, Lsn(3), chain, overlap)
            .unwrap()
            .verifies(segment, &verifier)
    );

    // Claiming a time past the old certificate's end does not verify.
    let late = SignedFenced::sign(&old, segment, Lsn(3), chain, now_ms()).unwrap();
    assert!(!late.verifies(segment, &verifier));
}

/// The storage domain SAN a test certificate of `pool` names: one for a data
/// pool, none for a reserved pool (R88).
fn default_domain(pool: &str) -> Option<String> {
    (pool != "keepers" && pool != "control").then(|| "urn:logkeeper:domain:domain".to_owned())
}
