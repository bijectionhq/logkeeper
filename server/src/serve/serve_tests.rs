//! The keeper's serving loop end to end: TLS, the connection gate and
//! the segment store, through `logkeeper_net`'s client.

use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};

use logkeeper_contract::Zone;
use logkeeper_contract::{CellId, KeeperId, PoolId};
use logkeeper_keeper::SyncMode;
use logkeeper_net::{NodeIdentity, StaticDiscovery, Transport, TransportError, connect};
use logkeeper_proto::{SegReply, SegRequest};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    SanType,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::RootCertStore;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, ServerName};
use tokio_util::sync::CancellationToken;

use crate::Config;

#[test]
fn connection_budget_reserves_memory_for_each_connection() {
    use super::{MIB, connections_for};

    assert_eq!(connections_for(8 * MIB), 1);
    assert_eq!(connections_for(63 * MIB), 3);
    assert_eq!(connections_for(64 * MIB), 4);
    assert_eq!(connections_for(256 * MIB), 16);
}

/// A client's segment calls over a transport: `logkeeper_net::call`,
/// which the client's `TransportPort` wraps. This crate never links the client.
struct TransportPort(Arc<dyn Transport>);

impl TransportPort {
    fn new(transport: Arc<dyn Transport>) -> Self {
        Self(transport)
    }

    async fn call(
        &self,
        keeper: logkeeper_contract::KeeperId,
        request: SegRequest,
    ) -> Result<SegReply, TransportError> {
        logkeeper_net::call(self.0.as_ref(), keeper, &request).await
    }
}

fn segment_nonce(suffix: u64) -> u128 {
    let issued_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    (issued_ms << 64) | u128::from(suffix)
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

#[tokio::test]
async fn live_keeper_hot_reloads_tls_and_signing_identity_when_files_change() {
    use logkeeper_contract::{
        DbId, DbRef, KeeperId as ContractKeeperId, LOG_FORMAT, Lsn, Member, NodeId,
        Predecessor, SegmentGenesis,
    };

    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("keeper.pem");
    let key_path = dir.path().join("keeper.key");
    let ca_path = dir.path().join("ca.pem");
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let (issuer, ca_pem_str, roots) = ca_pem();
    let (cert1, key1) = cert_pem(&issuer, 10, PoolId::KEEPERS);
    std::fs::write(&ca_path, &ca_pem_str).unwrap();
    std::fs::write(&cert_path, &cert1).unwrap();
    std::fs::write(&key_path, &key1).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let cfg = Config {
        keeper: uuid::Uuid::from_u128(10),
        listen: addr,
        metrics_listen: None,
        data: data_dir,
        zone: Zone::new("z1").unwrap(),
        certificate: cert_path.clone(),
        private_key: key_path.clone(),
        ca: ca_path.clone(),
        sync_mode: SyncMode::Full,
        quiet_ms: 100,
        capacity: 128,
        draining: false,
        segment_expiry_secs: 3600,
        hints: None,
        identity_reload_ms: 20,
    };
    let server = tokio::spawn(cfg.serve(listener, stop.clone()));

    let client_id = keeper(&issuer, &roots, 99, "p");
    let discovery = Arc::new(StaticDiscovery::new([(
        KeeperId(10),
        addr.to_string(),
    )]));
    let transport = connect(client_id.clone(), discovery);
    let port = TransportPort::new(transport);
    let verifier = client_id.identity_verifier();

    let make_genesis = |suffix: u64| SegmentGenesis {
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(1),
        },
        writer: client_id.key_digest(),
        writer_node: NodeId(99),
        segment_key: [3; 32],
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: vec![
            Member { keeper: ContractKeeperId(10), zone: Zone::new("z1").unwrap() },
            Member { keeper: ContractKeeperId(11), zone: Zone::new("z2").unwrap() },
            Member { keeper: ContractKeeperId(12), zone: Zone::new("z3").unwrap() },
        ],
        masking_base: Lsn(0),
        nonce: segment_nonce(suffix),
    };

    // 1. Before rotation: create & fence segment 1; capture its signed chain.
    let g1 = make_genesis(1);
    let s1 = g1.id();
    assert!(matches!(
        port.call(ContractKeeperId(10), SegRequest::Genesis { genesis: g1 }).await,
        Ok(SegReply::Created)
    ));
    let Ok(SegReply::State(state1)) =
        port.call(ContractKeeperId(10), SegRequest::Fence { segment: s1 }).await
    else {
        panic!("expected fenced reply before rotation");
    };
    let first_sig = state1.signed_fenced(ContractKeeperId(10)).expect("signed fence reply before rotation");
    assert!(first_sig.verifies(s1, &verifier));

    // 2. Rotate keeper cert & key on disk (brand-new keypair for the same keeper UUID).
    let (cert2, key2) = cert_pem(&issuer, 10, PoolId::KEEPERS);
    std::fs::write(&cert_path, &cert2).unwrap();
    std::fs::write(&key_path, &key2).unwrap();

    // Wait for the watcher to pick up the new cert and verify a fresh Fence reply uses it.
    let g2 = make_genesis(2);
    let s2 = g2.id();
    assert!(matches!(
        port.call(ContractKeeperId(10), SegRequest::Genesis { genesis: g2 }).await,
        Ok(SegReply::Created)
    ));
    let mut second_sig = None;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let Ok(SegReply::State(state2)) =
            port.call(ContractKeeperId(10), SegRequest::Fence { segment: s2 }).await
        else {
            continue;
        };
        if let Some(signed) = state2.signed_fenced(ContractKeeperId(10))
            && signed.signature.chain != first_sig.signature.chain
        {
            second_sig = Some(signed);
            break;
        }
    }
    let second_sig = second_sig.expect("keeper hot-reloaded its identity and signed with the new chain");
    assert!(second_sig.verifies(s2, &verifier));
    // The pre-rotation fence signature still verifies.
    assert!(first_sig.verifies(s1, &verifier));

    // 3. A brand-new mTLS client connects after rotation and succeeds against the reloaded acceptor.
    let fresh_client = connect(
        client_id.clone(),
        Arc::new(StaticDiscovery::new([(KeeperId(10), addr.to_string())])),
    );
    let fresh_port = TransportPort::new(fresh_client);
    assert!(matches!(
        fresh_port
            .call(ContractKeeperId(10), SegRequest::Query { segment: s2 })
            .await,
        Ok(SegReply::State(s)) if s.is_fenced()
    ));
    // Also verify the reloaded TLS acceptor actually serves `cert2` on a fresh handshake.
    let connector = client_id.connector().unwrap();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let name = ServerName::try_from("logkeeper").unwrap();
    let tls = connector.connect(name, tcp).await.unwrap();
    let presented = tls
        .get_ref()
        .1
        .peer_certificates()
        .unwrap()
        .iter()
        .map(|c| c.as_ref().to_vec())
        .collect::<Vec<_>>();
    assert_eq!(presented, second_sig.signature.chain);

    stop.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_keeper_serves_its_cell_by_pool_and_refuses_other_cells() {
    use logkeeper_proto::SegRefusal;
    use logkeeper_contract::{
        DbId, DbRef, KeeperId as ContractKeeperId, LOG_FORMAT, Lsn, Member, NodeId,
        Predecessor, SegmentGenesis,
    };

    let dir = tempfile::tempdir().unwrap();
    let (issuer, ca_pem_str, roots) = ca_pem();
    let (cert, key) = cert_pem(&issuer, 10, PoolId::KEEPERS);
    let paths = ["keeper.pem", "keeper.key", "ca.pem"].map(|name| dir.path().join(name));
    for (path, body) in paths.iter().zip([&cert, &key, &ca_pem_str]) {
        std::fs::write(path, body).unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let [certificate, private_key, ca_path] = paths;
    let server = tokio::spawn(
        Config {
            keeper: uuid::Uuid::from_u128(10),
            listen: addr,
            metrics_listen: None,
            data: dir.path().join("data"),
            zone: Zone::new("z1").unwrap(),
            certificate,
            private_key,
            ca: ca_path,
            sync_mode: SyncMode::Full,
            quiet_ms: 100,
            capacity: 128,
            draining: false,
            segment_expiry_secs: 3600,
            hints: None,
            identity_reload_ms: 1000,
        }
        .serve(listener, stop.clone()),
    );
    let port = |identity: &NodeIdentity| {
        TransportPort::new(connect(
            identity.clone(),
            Arc::new(StaticDiscovery::new([(KeeperId(10), addr.to_string())])),
        ))
    };
    let genesis = |writer: &NodeIdentity, pool: &str, suffix: u64| SegmentGenesis {
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new(pool).unwrap(),
            db: DbId(1),
        },
        writer: writer.key_digest(),
        writer_node: NodeId(writer.node().0),
        segment_key: [3; 32],
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: (10..=12)
            .map(|k| Member {
                keeper: ContractKeeperId(k),
                zone: Zone::new(format!("z{}", k - 9)).unwrap(),
            })
            .collect(),
        masking_base: Lsn(0),
        nonce: segment_nonce(suffix),
    };
    let k10 = ContractKeeperId(10);

    // A node certificate with no role SAN: writer and reader in its cell.
    let writer = issue(&issuer, &roots, 20, "c", "p", &[]);
    let writer_port = port(&writer);
    let g = genesis(&writer, "p", 1);
    let segment = g.id();
    assert_eq!(
        writer_port.call(k10, SegRequest::Genesis { genesis: g }).await,
        Ok(SegReply::Created)
    );
    // A reader of the same cell and pool, also without a role SAN.
    let reader = issue(&issuer, &roots, 21, "c", "p", &[]);
    assert!(matches!(
        port(&reader).call(k10, SegRequest::Query { segment }).await,
        Ok(SegReply::State(_))
    ));
    // Same cell, another pool: the segment's pool decides.
    let stranger = issue(&issuer, &roots, 22, "c", "q", &[]);
    assert_eq!(
        port(&stranger).call(k10, SegRequest::Query { segment }).await,
        Ok(SegReply::Refused(SegRefusal::NotInScope))
    );
    // Another cell: refused before any request, even for its own pool.
    let foreign = issue(&issuer, &roots, 23, "d", "p", &[]);
    assert!(port(&foreign).call(k10, SegRequest::Query { segment }).await.is_err());
    // Another keeper (pool `keepers`) gets no data-plane standing, and
    // no database lives in a reserved pool.
    let peer = issue(&issuer, &roots, 11, "c", PoolId::KEEPERS, &[]);
    let peer_port = port(&peer);
    assert_eq!(
        peer_port.call(k10, SegRequest::Query { segment }).await,
        Ok(SegReply::Refused(SegRefusal::NotInScope))
    );
    for reserved in [PoolId::KEEPERS, PoolId::CONTROL] {
        assert_eq!(
            peer_port
                .call(k10, SegRequest::Genesis { genesis: genesis(&peer, reserved, 2) })
                .await,
            Ok(SegReply::Refused(SegRefusal::NotInScope))
        );
    }

    stop.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_node_pool_certificate_neither_serves_nor_passes_as_a_keeper() {
    let dir = tempfile::tempdir().unwrap();
    let (issuer, ca_pem_str, _) = ca_pem();
    // Even with a `role:keeper` SAN, pool `p` is not a keeper.
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{}", uuid::Uuid::from_u128(10)),
        "urn:logkeeper:cell:c".into(),
        "urn:logkeeper:pool:p".into(),
        "urn:logkeeper:role:keeper".into(),
    ]
    .into_iter()
    .map(|uri| SanType::URI(uri.try_into().unwrap()))
    .collect();
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let certificate = params.signed_by(&key, &issuer).unwrap();
    let paths = ["node.pem", "node.key", "ca.pem"].map(|name| dir.path().join(name));
    for (path, body) in paths
        .iter()
        .zip([certificate.pem(), key.serialize_pem(), ca_pem_str])
    {
        std::fs::write(path, body).unwrap();
    }
    let [certificate, private_key, ca_path] = paths;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let refused = Config {
        keeper: uuid::Uuid::from_u128(10),
        listen: addr,
        metrics_listen: None,
        data: dir.path().join("data"),
        zone: Zone::new("z1").unwrap(),
        certificate,
        private_key,
        ca: ca_path,
        sync_mode: SyncMode::Full,
        quiet_ms: 100,
        capacity: 128,
        draining: false,
        segment_expiry_secs: 3600,
        hints: None,
        identity_reload_ms: 1000,
    }
    .serve(listener, CancellationToken::new())
    .await;
    assert!(refused.is_err());
    // That a client refuses such a server: `logkeeper_net::transport`'s tests.
}
