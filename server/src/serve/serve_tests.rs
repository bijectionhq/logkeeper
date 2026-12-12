//! The keeper's serving loop end to end: TLS, the connection gate and
//! the segment store, through `logkeeper_net`'s client.

use logkeeper_proto::{OwnerReply, OwnerRequest};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use logkeeper_contract::Zone;
use logkeeper_contract::{BoxFuture, CellId, IdentityId, KeeperId, NodeId, PoolId};
use logkeeper_net::{NodeIdentity, StaticDiscovery, Transport, TransportError, connect};
use logkeeper_proto::{OwnerMutation, SegReply, SegRequest, wire};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, SanType,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::RootCertStore;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, ServerName};
use tokio_util::sync::CancellationToken;

use crate::{Config, forwarding::PoolDemand};

fn pool_demand(scope: &logkeeper_contract::Scope) -> Arc<PoolDemand> {
    PoolDemand::new(
        &crate::config::AdvanceDirectoryConfig {
            pools: vec![scope.pool.clone()],
            drift_ms: 0,
        },
        &scope.cell,
    )
    .unwrap()
}

struct LoseForwardReply {
    transport: Arc<dyn Transport>,
    owner: KeeperId,
    first: AtomicBool,
    acknowledged: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Transport for LoseForwardReply {
    fn identity_id(&self) -> IdentityId {
        self.transport.identity_id()
    }

    fn node_id(&self) -> NodeId {
        self.transport.node_id()
    }

    fn call(
        &self,
        keeper: KeeperId,
        body: bytes::Bytes,
    ) -> BoxFuture<'_, Result<bytes::Bytes, TransportError>> {
        Box::pin(async move {
            let forward = matches!(
                wire::decode_request(&body),
                Some(SegRequest::Owner(OwnerRequest::Apply {
                    mutation: OwnerMutation::Forward(_),
                    ..
                }))
            );
            let answer = self.transport.call(keeper, body).await?;
            if keeper == self.owner && forward && self.first.swap(false, Ordering::SeqCst) {
                assert!(matches!(
                    wire::decode_reply(&answer),
                    Some(SegReply::Owner(OwnerReply::Applied { seq: 1 }))
                ));
                self.acknowledged.notify_one();
                self.release.notified().await;
                return Err(TransportError::Unreachable { attempted: Vec::new() });
            }
            Ok(answer)
        })
    }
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
    let issued_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    (issued_ms << 64) | u128::from(suffix)
}

/// A certificate in cell `c` and `pool` (`keepers` for a keeper).
fn keeper(
    issuer: &Issuer<'_, KeyPair>,
    roots: &RootCertStore,
    id: u128,
    pool: &str,
) -> NodeIdentity {
    issue(issuer, roots, id, "c", pool, &[])
}

/// The storage domain every test data-pool certificate names (R88).
const TEST_DOMAIN: &str = "domain";

/// The domain SAN a certificate of `pool` carries by default: the test
/// domain for a data pool, none for a reserved pool (R88).
fn default_domain(pool: &str) -> Option<&'static str> {
    (pool != PoolId::KEEPERS && pool != PoolId::CONTROL).then_some(TEST_DOMAIN)
}

/// A certificate naming `{cell, pool, node}`, the default storage domain of
/// `pool`, and any `extra` URI SANs.
fn issue(
    issuer: &Issuer<'_, KeyPair>,
    roots: &RootCertStore,
    id: u128,
    cell: &str,
    pool: &str,
    extra: &[&str],
) -> NodeIdentity {
    issue_in(issuer, roots, id, cell, default_domain(pool), pool, extra)
}

/// A certificate naming `{cell, pool, node}`, `domain` if any, and any
/// `extra` URI SANs.
fn issue_in(
    issuer: &Issuer<'_, KeyPair>,
    roots: &RootCertStore,
    id: u128,
    cell: &str,
    domain: Option<&str>,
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
    .chain(domain.map(|domain| format!("urn:logkeeper:domain:{domain}")))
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

fn cert_pem(issuer: &Issuer<'_, KeyPair>, id: u128, pool: &str) -> (String, String) {
    cert_pem_with_params(issuer, id, pool, CertificateParams::default())
}

fn cert_pem_with_params(
    issuer: &Issuer<'_, KeyPair>,
    id: u128,
    pool: &str,
    mut params: CertificateParams,
) -> (String, String) {
    let key = KeyPair::generate().unwrap();
    let uuid = uuid::Uuid::from_u128(id);
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{uuid}"),
        "urn:logkeeper:cell:c".into(),
        format!("urn:logkeeper:pool:{pool}"),
    ]
    .into_iter()
    .chain(default_domain(pool).map(|domain| format!("urn:logkeeper:domain:{domain}")))
    .map(|uri| SanType::URI(uri.try_into().unwrap()))
    .collect();
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let certificate = params.signed_by(&key, issuer).unwrap();
    (certificate.pem(), key.serialize_pem())
}

/// A renewal of `cert_pem`'s certificate: re-issued for the same key, from a
/// later `notBefore`, to the same `notAfter`.
fn renew_pem(issuer: &Issuer<'_, KeyPair>, key_pem: &str, id: u128, pool: &str) -> String {
    let key = KeyPair::from_pem(key_pem).unwrap();
    let mut params = CertificateParams::default();
    let uuid = uuid::Uuid::from_u128(id);
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{uuid}"),
        "urn:logkeeper:cell:c".into(),
        format!("urn:logkeeper:pool:{pool}"),
    ]
    .into_iter()
    .chain(default_domain(pool).map(|domain| format!("urn:logkeeper:domain:{domain}")))
    .map(|uri| SanType::URI(uri.try_into().unwrap()))
    .collect();
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
    params.signed_by(&key, issuer).unwrap().pem()
}

#[tokio::test]
async fn authenticated_source_forwarding_is_independent_of_append_and_other_owners() {
    use crate::{AdvanceDelivery, AdvanceForwarder, service::KeeperService};
    use logkeeper_contract::{
        AdvanceStream, BatchSeal, DbId, DbRef, Lsn, Member, OwnerReadError, Predecessor, Scope,
        SegmentGenesis, Signer, chain_base, chain_step, plain_root,
    };
    use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings};

    const SOURCE: KeeperId = KeeperId(10);
    const SLOW: KeeperId = KeeperId(11);
    const OTHER: KeeperId = KeeperId(12);
    const FOREIGN: KeeperId = KeeperId(13);
    const WAIT: Duration = Duration::from_secs(8);
    let dir = tempfile::tempdir().unwrap();
    let (issuer, _, roots) = ca_pem();
    let cell = CellId::new("c").unwrap();
    let settings = |id, zone: &str| {
        StoreSettings::new(
            KeeperIdentity::unsigned(id, Zone::new(zone).unwrap(), Some(cell.clone())),
            100,
        )
    };
    let store =
        Arc::new(SegmentStore::open(&dir.path().join("source"), settings(SOURCE, "a")).unwrap());
    let scope = Scope {
        cell: cell.clone(),
        pool: PoolId::new("p").unwrap(),
    };
    let stream = AdvanceStream {
        scope: scope.clone(),
        birth: 1,
        range: Default::default(),
    };
    let view = logkeeper_proto::ViewSnapshot {
        transitions: Vec::new(),
        members: [SOURCE, SLOW, OTHER]
            .into_iter()
            .map(|keeper| logkeeper_contract::SourceIncarnation {
                keeper,
                incarnation: 1,
            })
            .collect(),
        ranges: vec![logkeeper_proto::RangeId {
            bounds: stream.range.clone(),
            birth: 1,
        }],
    };
    let mut discovery = Vec::new();
    let mut listeners = Vec::new();
    for (id, name, cell_name) in [
        (SOURCE, "a", "c"),
        (SLOW, "b", "c"),
        (OTHER, "c", "c"),
        (FOREIGN, "d", "foreign"),
    ] {
        let listener = TcpListener::bind("[::1]:0").await.unwrap();
        discovery.push((id, listener.local_addr().unwrap().to_string()));
        let identity = issue(&issuer, &roots, id.0, cell_name, PoolId::KEEPERS, &[]);
        let acceptor = identity.acceptor().unwrap();
        let segments = if id == SOURCE {
            store.clone()
        } else {
            Arc::new(SegmentStore::open(&dir.path().join(name), settings(id, name)).unwrap())
        };
        segments.install_owner_view(scope.clone(), 1, &view);
        if id != FOREIGN {
            for source in view
                .members
                .iter()
                .copied()
                .filter(|source| source.keeper != SOURCE)
            {
                let peer = logkeeper_contract::Caller {
                    node: NodeId(source.keeper.0),
                    ..identity.caller().clone()
                };
                for mutation in [
                    OwnerMutation::Backfill {
                        source,
                        floor: 0,
                        through: 0,
                    },
                    OwnerMutation::Watermark {
                        source,
                        through: 0,
                        at_us: 0,
                    },
                ] {
                    assert_eq!(
                        segments
                            .step(
                                &peer,
                                SegRequest::Owner(OwnerRequest::Apply {
                                    stream: stream.clone(),
                                    epoch: 1,
                                    mutation
                                })
                            )
                            .unwrap(),
                        SegReply::Owner(OwnerReply::Applied { seq: 0 })
                    );
                }
            }
        }
        let service = Arc::new(KeeperService { store: segments });
        let served_cell = identity.caller().scope.cell.clone();
        listeners.push(tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (socket, _) = accepted.unwrap();
                        let acceptor = acceptor.clone();
                        let cell = served_cell.clone();
                        let service = service.clone();
                        connections.spawn(async move {
                            let _ = logkeeper_net::serve_connection(socket, acceptor, &cell, service, &logkeeper_net::TransportBudget::from_mib(64).unwrap()).await;
                        });
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        }));
    }
    let discovery = Arc::new(StaticDiscovery::new(discovery));
    let transport = connect(
        keeper(&issuer, &roots, SOURCE.0, PoolId::KEEPERS),
        discovery.clone(),
    );
    let reader = TransportPort::new(connect(keeper(&issuer, &roots, 100, "p"), discovery));
    let gate = Arc::new(LoseForwardReply {
        transport,
        owner: SLOW,
        first: AtomicBool::new(true),
        acknowledged: Default::default(),
        release: Default::default(),
    });
    let writer = keeper(&issuer, &roots, 99, "p");
    let signer = Signer::generate().unwrap();
    let db = DbRef {
        cell,
        pool: PoolId::new("p").unwrap(),
        db: DbId(1),
    };
    let genesis = SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: logkeeper_contract::LOG_FORMAT,
        feed_key: Default::default(),
        db: db.clone(),
        writer: writer.key_digest(),
        writer_node: NodeId(99),
        segment_key: signer.public_key(),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        masking_base: Lsn(0),
        nonce: segment_nonce(1),
        members: [(SOURCE, "a"), (SLOW, "b"), (OTHER, "c")]
            .into_iter()
            .map(|(keeper, zone)| Member {
                keeper,
                zone: Zone::new(zone).unwrap(),
            })
            .collect(),
    };
    let segment = genesis.id();
    assert_eq!(
        store
            .step(writer.caller(), SegRequest::Genesis { genesis })
            .unwrap(),
        SegReply::Created
    );
    let append_store = store.clone();
    let append = Arc::new(move |at: u64, previous| {
        let record = logkeeper_testkit::sealed_fixture(false, b"forward");
        let chain = chain_step(&previous, &record);
        let plain = plain_root(Lsn(at), [record.plain_commit].into_iter()).unwrap();
        let seal = BatchSeal::sign_batch(
            &signer,
            segment,
            Lsn(at),
            Lsn(at - 1),
            previous,
            chain,
            plain,
            Lsn(at - 1),
        );
        assert!(
            matches!(append_store.step(writer.caller(), SegRequest::Append {
            segment, at: Lsn(at), records: vec![record], seal,
        }).unwrap(), SegReply::Accepted { accepted, .. } if accepted == Lsn(at))
        );
        chain
    });
    let chain = append(1, chain_base(segment));
    let origin = store.outbox_origin(&stream.scope).unwrap();
    store
        .install_source_lease(
            stream.scope.clone(),
            logkeeper_proto::KeeperLease {
                member: logkeeper_contract::SourceIncarnation {
                    keeper: SOURCE,
                    incarnation: 1,
                },
                store_generation: origin.incarnation,
                renewed_ms: u64::try_from(logkeeper_keeper::wall_us() / 1_000).unwrap(),
                ttl_ms: 60_000,
                drift_ms: 10,
            },
        )
        .unwrap();
    let cut = store.sample_source_cut(&stream.scope).unwrap();
    let membership = [SLOW, OTHER, FOREIGN, OTHER];
    let forwarder = Arc::new(AdvanceForwarder::new(
        store.clone(),
        Default::default(),
        gate.clone(),
        stream.clone(),
        1,
        &membership,
    ));
    assert_eq!(forwarder.owners(), stream.owners(&membership).as_slice());
    assert_eq!(
        forwarder.forward(SOURCE, &cut).await,
        Err(OwnerReadError::Invalid)
    );
    let waiting = tokio::spawn({
        let forwarder = forwarder.clone();
        let cut = cut.clone();
        async move { forwarder.forward(SLOW, &cut).await }
    });
    tokio::time::timeout(WAIT, gate.acknowledged.notified())
        .await
        .unwrap();
    assert!(!waiting.is_finished());
    let next_append = append.clone();
    let appended = tokio::time::timeout(
        WAIT,
        tokio::task::spawn_blocking(move || next_append(2, chain)),
    )
    .await;
    if appended.is_err() {
        gate.release.notify_one();
    }
    let chain = appended.unwrap().unwrap();
    assert_eq!(
        tokio::time::timeout(WAIT, forwarder.forward(OTHER, &cut))
            .await
            .unwrap(),
        Ok(AdvanceDelivery::WatermarkDelivered)
    );
    gate.release.notify_one();
    assert_eq!(waiting.await.unwrap(), Err(OwnerReadError::Unavailable));
    assert_eq!(
        forwarder.forward(SLOW, &cut).await,
        Ok(AdvanceDelivery::WatermarkDelivered)
    );
    assert_eq!(
        forwarder.forward(FOREIGN, &cut).await,
        Err(OwnerReadError::Invalid)
    );
    let later = store.sample_source_cut(&stream.scope).unwrap();
    assert_eq!(
        forwarder.forward(SLOW, &later).await,
        Ok(AdvanceDelivery::WatermarkDelivered)
    );
    let active = AdvanceForwarder::new(
        store.clone(),
        Default::default(),
        gate.clone(),
        stream.clone(),
        1,
        &[SOURCE, SLOW, OTHER],
    );
    assert_eq!(
        active.forward(SOURCE, &later).await,
        Ok(AdvanceDelivery::WatermarkDelivered)
    );
    let origin = active
        .replicate_checkpoint(SLOW, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((origin.owner, origin.seq), (SOURCE, 0));
    let checkpoint = active
        .replicate_checkpoint(SLOW, Some(&origin))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((checkpoint.owner, checkpoint.seq), (SOURCE, 2));
    assert_eq!(
        active.replicate_checkpoint(SLOW, Some(&checkpoint)).await,
        Ok(None)
    );
    let origin_elsewhere = active
        .replicate_checkpoint(OTHER, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(origin_elsewhere, origin);
    assert_eq!(
        active
            .replicate_checkpoint(OTHER, Some(&origin_elsewhere))
            .await,
        Ok(Some(checkpoint))
    );
    let request = |cursor| {
        SegRequest::Owner(OwnerRequest::Read {
            delivered: None,
            epoch: 1,
            stream: stream.clone(),
            interval: stream.range.clone(),
            cursor,
            limit: 1,
        })
    };
    let SegReply::Owner(OwnerReply::Page(first)) =
        reader.call(SOURCE, request(None)).await.unwrap()
    else {
        panic!("source owner must return the first seal");
    };
    assert_eq!(first.next.owner, SOURCE);
    assert_eq!(first.entries[0].advance.src_seq, 1);
    let SegReply::Owner(OwnerReply::Page(translated)) =
        reader.call(SLOW, request(Some(first.next))).await.unwrap()
    else {
        panic!("replica must translate the issuing owner's cursor");
    };
    assert_eq!(translated.next.owner, SLOW);
    assert_eq!(translated.entries[0], first.entries[0]);
    let SegReply::Owner(OwnerReply::Page(second)) = reader
        .call(SLOW, request(Some(translated.next)))
        .await
        .unwrap()
    else {
        panic!("translated cursor must resume in replica order");
    };
    assert_eq!(second.entries[0].advance.src_seq, 2);
    assert_eq!(second.entries[0].advance.evidence.seal.last, Lsn(2));
    assert_eq!(
        reader
            .call(
                SLOW,
                SegRequest::Owner(OwnerRequest::Tail {
                    stream: stream.clone(),
                    epoch: 1,
                    hold: None
                })
            )
            .await
            .unwrap(),
        SegReply::Owner(OwnerReply::Tail(second.next.clone())),
    );
    let stop = tokio_util::sync::CancellationToken::new();
    let mut tasks = tokio::task::JoinSet::new();
    let routes = crate::forwarding::start(
        store.clone(),
        Default::default(),
        pool_demand(&stream.scope),
        stop.clone(),
        &mut tasks,
    );
    assert!(
        routes
            .publish(crate::forwarding::RoutingUpdate {
                scope: stream.scope.clone(),
                epoch: 1,
                transport_revision: 0,
                transport: gate,
                view,
                predecessor: None,
            })
            .await
    );
    let before = store.sample_source_cut(&stream.scope).unwrap();
    assert!(matches!(
        active.forward(SLOW, &before).await,
        Ok(AdvanceDelivery::WatermarkDelivered)
    ));
    // A held tail read at a replica ends on the forwarded advance, well
    // before its bound.
    let held = SegRequest::Owner(OwnerRequest::Tail {
        stream: stream.clone(),
        epoch: 1,
        hold: Some(logkeeper_proto::OwnerHold::after(&second.next, 20_000)),
    });
    let started = tokio::time::Instant::now();
    let (held, appended) = tokio::join!(
        reader.call(SLOW, held),
        tokio::task::spawn_blocking(move || append(3, chain))
    );
    appended.unwrap();
    assert!(
        matches!(held.unwrap(), SegReply::Owner(OwnerReply::Tail(cursor)) if cursor.seq == 3 && cursor.owner == SLOW)
    );
    assert!(started.elapsed() < WAIT);
    for owner in [SOURCE, SLOW, OTHER] {
        tokio::time::timeout(WAIT, async {
            loop {
                let request = SegRequest::Owner(OwnerRequest::Tail { stream: stream.clone(), epoch: 1, hold: None });
                if matches!(reader.call(owner, request).await.unwrap(), SegReply::Owner(OwnerReply::Tail(cursor)) if cursor.seq == 3) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
    }
    stop.cancel();
    tasks.join_next().await.unwrap().unwrap().unwrap();
    for listener in listeners {
        listener.abort();
    }
}

#[tokio::test]
async fn live_keeper_hot_reloads_tls_and_signing_identity_when_files_change() {
    use logkeeper_contract::{
        DbId, DbRef, KeeperId as ContractKeeperId, LOG_FORMAT, Lsn, Member, NodeId, Predecessor,
        SegmentGenesis,
    };

    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("keeper.pem");
    let key_path = dir.path().join("keeper.key");
    let ca_path = dir.path().join("ca.pem");
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let (issuer, ca_pem_str, roots) = ca_pem();
    let mut renewal_due = CertificateParams::default();
    renewal_due.not_before = rcgen::date_time_ymd(1970, 1, 1);
    renewal_due.not_after = rcgen::date_time_ymd(2040, 1, 1);
    let (cert1, key1) = cert_pem_with_params(&issuer, 10, PoolId::KEEPERS, renewal_due);
    std::fs::write(&ca_path, &ca_pem_str).unwrap();
    std::fs::write(&cert_path, &cert1).unwrap();
    std::fs::write(&key_path, &key1).unwrap();

    let listener = TcpListener::bind("[::1]:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let cfg = Config {
        keeper: uuid::Uuid::from_u128(10),
        listen: addr,
        in_flight_memory_mib: 256,
        metrics_listen: None,
        metrics_bearer_token_file: None,
        data: data_dir,
        zone: Zone::new("z1").unwrap(),
        certificate: cert_path.clone(),
        private_key: key_path.clone(),
        ca: ca_path.clone(),
        quiet_ms: 100,
        capacity: 128,
        draining: false,
        segment_expiry_secs: 3600,
        hints: None,
        advance_directory: None,
        identity_reload_ms: 20,
    };
    let server = tokio::spawn(cfg.serve(listener, stop.clone()));

    let client_id = keeper(&issuer, &roots, 99, "p");
    let discovery = Arc::new(StaticDiscovery::new([(KeeperId(10), addr.to_string())]));
    let transport = connect(client_id.clone(), discovery);
    let port = TransportPort::new(transport);
    let verifier = client_id.identity_verifier();

    let make_genesis = |suffix: u64| SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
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
            Member {
                keeper: ContractKeeperId(10),
                zone: Zone::new("z1").unwrap(),
            },
            Member {
                keeper: ContractKeeperId(11),
                zone: Zone::new("z2").unwrap(),
            },
            Member {
                keeper: ContractKeeperId(12),
                zone: Zone::new("z3").unwrap(),
            },
        ],
        masking_base: Lsn(0),
        nonce: segment_nonce(suffix),
    };

    // 1. Before rotation: create & fence segment 1; capture its signed chain.
    let g1 = make_genesis(1);
    let s1 = g1.id();
    assert!(matches!(
        port.call(ContractKeeperId(10), SegRequest::Genesis { genesis: g1 })
            .await,
        Ok(SegReply::Created)
    ));
    let Ok(SegReply::State(state1)) = port
        .call(ContractKeeperId(10), SegRequest::Fence { segment: s1 })
        .await
    else {
        panic!("expected fenced reply before rotation");
    };
    let first_sig = state1
        .signed_fenced(ContractKeeperId(10))
        .expect("signed fence reply before rotation");
    assert!(first_sig.verifies(s1, &verifier));

    // 2. Renew the keeper's certificate on disk: re-issued for the same key
    //    (SPEC §7.3), as the host's renewer does.
    let cert2 = renew_pem(&issuer, &key1, 10, PoolId::KEEPERS);
    std::fs::write(&cert_path, &cert2).unwrap();

    // Wait for the watcher to pick up the new cert and verify a fresh Fence reply uses it.
    let g2 = make_genesis(2);
    let s2 = g2.id();
    assert!(matches!(
        port.call(ContractKeeperId(10), SegRequest::Genesis { genesis: g2 })
            .await,
        Ok(SegReply::Created)
    ));
    let mut second_sig = None;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let Ok(SegReply::State(state2)) = port
            .call(ContractKeeperId(10), SegRequest::Fence { segment: s2 })
            .await
        else {
            continue;
        };
        if let Some(signed) = state2.signed_fenced(ContractKeeperId(10))
            && signed.signature.chain() != first_sig.signature.chain()
        {
            second_sig = Some(signed);
            break;
        }
    }
    let second_sig =
        second_sig.expect("keeper hot-reloaded its identity and signed with the new chain");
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
    assert_eq!(presented, second_sig.signature.chain());

    stop.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_keeper_serves_its_cell_by_pool_and_refuses_other_cells() {
    use logkeeper_contract::{
        DbId, DbRef, KeeperId as ContractKeeperId, LOG_FORMAT, Lsn, Member, NodeId, Predecessor,
        SegmentGenesis,
    };
    use logkeeper_proto::SegRefusal;

    let dir = tempfile::tempdir().unwrap();
    let (issuer, ca_pem_str, roots) = ca_pem();
    let (cert, key) = cert_pem(&issuer, 10, PoolId::KEEPERS);
    let paths = ["keeper.pem", "keeper.key", "ca.pem"].map(|name| dir.path().join(name));
    for (path, body) in paths.iter().zip([&cert, &key, &ca_pem_str]) {
        std::fs::write(path, body).unwrap();
    }
    let listener = TcpListener::bind("[::1]:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let [certificate, private_key, ca_path] = paths;
    let server = tokio::spawn(
        Config {
            keeper: uuid::Uuid::from_u128(10),
            listen: addr,
            in_flight_memory_mib: 256,
            metrics_listen: None,
            metrics_bearer_token_file: None,
            data: dir.path().join("data"),
            zone: Zone::new("z1").unwrap(),
            certificate,
            private_key,
            ca: ca_path,
            quiet_ms: 100,
            capacity: 128,
            draining: false,
            segment_expiry_secs: 3600,
            hints: None,
            advance_directory: None,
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
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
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
        writer_port
            .call(k10, SegRequest::Genesis { genesis: g })
            .await,
        Ok(SegReply::Created)
    );
    // A reader of the same cell and pool, also without a role SAN.
    let reader = issue(&issuer, &roots, 21, "c", "p", &[]);
    assert!(matches!(
        port(&reader).call(k10, SegRequest::Query { segment }).await,
        Ok(SegReply::State(_))
    ));
    // Same cell, another pool of the same storage domain (R88): reads are
    // domain verbs and admitted; writes stay with the segment's own pool.
    let neighbour = issue(&issuer, &roots, 22, "c", "q", &[]);
    let neighbour_port = port(&neighbour);
    assert!(matches!(
        neighbour_port.call(k10, SegRequest::Query { segment }).await,
        Ok(SegReply::State(_))
    ));
    assert_eq!(
        neighbour_port
            .call(k10, SegRequest::Trim { segment, through: Lsn(0) })
            .await,
        Ok(SegReply::Refused(SegRefusal::NotInScope))
    );
    // A genesis for a database of pool `p` from a node of pool `q`: `Genesis`
    // is an own-pool verb.
    assert_eq!(
        neighbour_port
            .call(k10, SegRequest::Genesis { genesis: genesis(&neighbour, "p", 3) })
            .await,
        Ok(SegReply::Refused(SegRefusal::NotInScope))
    );
    // Same cell, another storage domain: no verb is in scope.
    let stranger = issue_in(&issuer, &roots, 24, "c", Some("other"), "q", &[]);
    assert_eq!(
        port(&stranger)
            .call(k10, SegRequest::Query { segment })
            .await,
        Ok(SegReply::Refused(SegRefusal::NotInScope))
    );
    // A genesis naming another domain than its creator's certificate is
    // refused: a genesis's domain is CA-attested by its creator (R88).
    let mut elsewhere = genesis(&writer, "p", 4);
    elsewhere.domain = logkeeper_contract::DomainId::new("other").unwrap();
    assert_eq!(
        writer_port
            .call(k10, SegRequest::Genesis { genesis: elsewhere })
            .await,
        Ok(SegReply::Refused(SegRefusal::NotInScope))
    );
    // A data-pool certificate without a domain SAN names no caller, so no
    // identity loads from it and no handshake admits it
    // (`logkeeper_net`'s `a_data_pool_certificate_must_name_one_domain`).
    // Another cell: refused before any request, even for its own pool.
    let foreign = issue(&issuer, &roots, 23, "d", "p", &[]);
    assert!(
        port(&foreign)
            .call(k10, SegRequest::Query { segment })
            .await
            .is_err()
    );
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
                .call(
                    k10,
                    SegRequest::Genesis {
                        genesis: genesis(&peer, reserved, 2)
                    }
                )
                .await,
            Ok(SegReply::Refused(SegRefusal::NotInScope))
        );
    }

    stop.cancel();
    server.await.unwrap().unwrap();
}

/// R128: a keeper listening on `[::]` is one IPv6-only socket. A node
/// reaches it over `::1`, and the TLS identity check is the answering
/// certificate's URN SANs, never an IP. Nothing reaches it over IPv4: the
/// socket does not accept `127.0.0.1`, and the dialer refuses an IPv4
/// address with the typed `NotMember` error before dialing.
#[tokio::test]
async fn an_ipv6_keeper_answers_as_itself_and_never_over_ipv4() {
    use logkeeper_contract::{
        DbId, DbRef, KeeperId as ContractKeeperId, LOG_FORMAT, Lsn, Member, NodeId, Predecessor,
        SegmentGenesis,
    };
    use logkeeper_proto::MemberAddressError;

    let dir = tempfile::tempdir().unwrap();
    let (issuer, ca_pem_str, roots) = ca_pem();
    let (cert, key) = cert_pem(&issuer, 10, PoolId::KEEPERS);
    let paths = ["keeper.pem", "keeper.key", "ca.pem"].map(|name| dir.path().join(name));
    for (path, body) in paths.iter().zip([&cert, &key, &ca_pem_str]) {
        std::fs::write(path, body).unwrap();
    }
    let [certificate, private_key, ca_path] = paths;
    let config = Config {
        keeper: uuid::Uuid::from_u128(10),
        listen: "[::]:0".parse().unwrap(),
        in_flight_memory_mib: 256,
        metrics_listen: None,
        metrics_bearer_token_file: None,
        data: dir.path().join("data"),
        zone: Zone::new("z1").unwrap(),
        certificate,
        private_key,
        ca: ca_path,
        quiet_ms: 100,
        capacity: 128,
        draining: false,
        segment_expiry_secs: 3600,
        hints: None,
        advance_directory: None,
        identity_reload_ms: 1000,
    };
    let listener = config.bind().unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = CancellationToken::new();
    let server = tokio::spawn(config.serve(listener, stop.clone()));

    let v6 = format!("[::1]:{port}");
    let writer = issue(&issuer, &roots, 20, "c", "p", &[]);
    let dial = |keeper: u128, address: &str| {
        TransportPort::new(connect(
            writer.clone(),
            Arc::new(StaticDiscovery::new([(
                KeeperId(keeper),
                address.to_owned(),
            )])),
        ))
    };
    let k10 = ContractKeeperId(10);
    let genesis = SegmentGenesis {
        format: LOG_FORMAT,
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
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
        nonce: segment_nonce(1),
    };
    let segment = genesis.id();

    assert_eq!(
        dial(10, &v6)
            .call(k10, SegRequest::Genesis { genesis })
            .await,
        Ok(SegReply::Created)
    );
    assert!(matches!(
        dial(10, &v6).call(k10, SegRequest::Query { segment }).await,
        Ok(SegReply::State(_))
    ));
    // A node that dialed keeper 11 at keeper 10's address refuses the
    // answer: identity is the certificate's node SAN.
    assert!(
        dial(11, &v6)
            .call(ContractKeeperId(11), SegRequest::Query { segment })
            .await
            .is_err()
    );
    // `IPV6_V6ONLY`: the socket takes no IPv4 connection.
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    // The dialer refuses IPv4 and IPv4-mapped addresses before dialing.
    for (address, reason) in [
        (format!("127.0.0.1:{port}"), MemberAddressError::Ipv4),
        (
            format!("[::ffff:127.0.0.1]:{port}"),
            MemberAddressError::Ipv4Mapped,
        ),
    ] {
        assert_eq!(
            dial(10, &address)
                .call(k10, SegRequest::Query { segment })
                .await,
            Err(TransportError::NotMember(reason))
        );
    }

    stop.cancel();
    server.await.unwrap().unwrap();
}

/// R128: the accept loop admits IPv6 peers only; an IPv4-mapped peer (an
/// IPv4 client on an IPv6 socket) or an IPv4 one is closed before TLS with
/// its typed reason.
#[test]
fn the_accept_loop_refuses_ipv4_mapped_and_ipv4_peers() {
    use logkeeper_proto::MemberAddressError;

    assert_eq!(
        super::admit_peer("[::ffff:10.0.1.17]:40000".parse().unwrap()),
        Err(MemberAddressError::Ipv4Mapped)
    );
    assert_eq!(
        super::admit_peer("10.0.1.17:40000".parse().unwrap()),
        Err(MemberAddressError::Ipv4)
    );
    assert_eq!(
        super::admit_peer("[fd00::17]:40000".parse().unwrap()),
        Ok(())
    );
    assert_eq!(super::admit_peer("[::1]:40000".parse().unwrap()), Ok(()));
}

/// R128: a keeper handed an IPv4 listener refuses to serve, with the typed
/// `AddressRefused` error.
#[tokio::test]
async fn a_keeper_refuses_to_serve_an_ipv4_listener() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let error = Config {
        keeper: uuid::Uuid::from_u128(10),
        listen: addr,
        in_flight_memory_mib: 256,
        metrics_listen: None,
        metrics_bearer_token_file: None,
        data: dir.path().join("data"),
        zone: Zone::new("z1").unwrap(),
        certificate: dir.path().join("keeper.pem"),
        private_key: dir.path().join("keeper.key"),
        ca: dir.path().join("ca.pem"),
        quiet_ms: 100,
        capacity: 128,
        draining: false,
        segment_expiry_secs: 3600,
        hints: None,
        advance_directory: None,
        identity_reload_ms: 1000,
    }
    .serve(listener, CancellationToken::new())
    .await
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    let refused = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<crate::AddressRefused>())
        .unwrap();
    assert_eq!(refused.field, "listen");
    assert_eq!(refused.reason, logkeeper_proto::MemberAddressError::Ipv4);
}

#[tokio::test]
async fn a_node_pool_certificate_neither_serves_nor_passes_as_a_keeper() {
    let dir = tempfile::tempdir().unwrap();
    let (issuer, ca_pem_str, _) = ca_pem();
    // An application pool certificate cannot serve as a keeper.
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{}", uuid::Uuid::from_u128(10)),
        "urn:logkeeper:cell:c".into(),
        "urn:logkeeper:pool:p".into(),
        "urn:logkeeper:domain:domain".into(),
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
    let listener = TcpListener::bind("[::1]:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let refused = Config {
        keeper: uuid::Uuid::from_u128(10),
        listen: addr,
        in_flight_memory_mib: 256,
        metrics_listen: None,
        metrics_bearer_token_file: None,
        data: dir.path().join("data"),
        zone: Zone::new("z1").unwrap(),
        certificate,
        private_key,
        ca: ca_path,
        quiet_ms: 100,
        capacity: 128,
        draining: false,
        segment_expiry_secs: 3600,
        hints: None,
        advance_directory: None,
        identity_reload_ms: 1000,
    }
    .serve(listener, CancellationToken::new())
    .await;
    assert!(refused.is_err());
    // That a client refuses such a server: `logkeeper_net::transport`'s tests.
}

/// The wire round-trip is real, while endpoint disappearance and marker
/// delivery can be controlled independently of the scheduler and the clock.
struct ViewTestTransport {
    caller: logkeeper_contract::Caller,
    endpoints: Arc<
        std::sync::RwLock<std::collections::HashMap<KeeperId, Arc<logkeeper_keeper::SegmentStore>>>,
    >,
    block_markers: Arc<AtomicBool>,
    hold_watermarks: Option<Arc<HoldViewWatermarks>>,
}

struct HoldViewWatermarks {
    owner: KeeperId,
    released: AtomicBool,
    attempts: tokio::sync::mpsc::UnboundedSender<NodeId>,
    catchups: tokio::sync::mpsc::UnboundedSender<(KeeperId, u128)>,
}

impl Transport for ViewTestTransport {
    fn identity_id(&self) -> IdentityId {
        self.caller.key
    }
    fn node_id(&self) -> NodeId {
        self.caller.node
    }

    fn call(
        &self,
        keeper: KeeperId,
        body: bytes::Bytes,
    ) -> BoxFuture<'_, Result<bytes::Bytes, TransportError>> {
        Box::pin(async move {
            let request = wire::decode_request(&body)
                .ok_or_else(|| TransportError::Protocol("test request".into()))?;
            if self.block_markers.load(Ordering::Acquire)
                && matches!(&request, SegRequest::Owner(OwnerRequest::Apply {
                stream, mutation: OwnerMutation::Boundary(marker), ..
            }) if stream != &marker.predecessor)
            {
                return Err(TransportError::Unreachable { attempted: Vec::new() });
            }
            if let Some(hold) = &self.hold_watermarks
                && keeper == hold.owner
                && !hold.released.load(Ordering::Acquire)
                && matches!(
                    &request,
                    SegRequest::Owner(OwnerRequest::Apply {
                        epoch: 2,
                        mutation: OwnerMutation::Watermark { .. },
                        ..
                    })
                )
            {
                let _ = hold.attempts.send(self.caller.node);
                return Err(TransportError::Unreachable { attempted: Vec::new() });
            }
            if let Some(hold) = &self.hold_watermarks
                && self.caller.node.0 == hold.owner.0
                && let SegRequest::Owner(OwnerRequest::Apply {
                    mutation: OwnerMutation::Catchup { generation },
                    ..
                }) = &request
            {
                let _ = hold.catchups.send((keeper, *generation));
            }
            let store = self
                .endpoints
                .read()
                .unwrap()
                .get(&keeper)
                .cloned()
                .ok_or(TransportError::Unreachable { attempted: Vec::new() })?;
            let caller = self.caller.clone();
            let reply = tokio::task::spawn_blocking(move || store.step(&caller, request))
                .await
                .unwrap()
                .map_err(|error| TransportError::Protocol(error.to_string()))?;
            Ok(wire::encode_reply(&reply).into())
        })
    }
}

#[tokio::test]
async fn idle_sources_retry_a_fresh_watermark_after_a_view_change() {
    use std::{
        collections::{HashMap, HashSet},
        sync::{RwLock, atomic::AtomicI64},
    };

    use logkeeper_contract::{AdvanceStream, Caller, Scope, SourceIncarnation};
    use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings};
    use logkeeper_proto::{KeeperLease, RangeId, SegRefusal, ViewSnapshot};

    const WATERMARK_INTERVAL: Duration = Duration::from_secs(1);
    let root = tempfile::tempdir().unwrap();
    let scope = Scope {
        cell: CellId::new("c").unwrap(),
        pool: PoolId::new("p").unwrap(),
    };
    let stream = AdvanceStream {
        scope: scope.clone(),
        birth: 1,
        range: Default::default(),
    };
    let member = |id: u128, epoch: u64| SourceIncarnation {
        keeper: KeeperId(id),
        incarnation: (u128::from(epoch) << 64) | id,
    };
    let members = [member(1, 1), member(2, 1), member(3, 2)];
    let owner = members[0].keeper;
    let time = logkeeper_keeper::wall_us();
    let clock = Arc::new(AtomicI64::new(time));
    let (attempts, mut attempted) = tokio::sync::mpsc::unbounded_channel();
    let (catchups, mut caught_up) = tokio::sync::mpsc::unbounded_channel();
    let hold = Arc::new(HoldViewWatermarks {
        owner,
        released: AtomicBool::new(false),
        attempts,
        catchups,
    });
    let endpoints = Arc::new(RwLock::new(HashMap::new()));
    let caller = |id, pool| Caller {
        key: [7; 32],
        node: NodeId(id),
        scope: Scope {
            pool,
            cell: scope.cell.clone(),
        },
        domain: None,
    };
    let transport = |caller| -> Arc<dyn Transport> {
        Arc::new(ViewTestTransport {
            caller,
            endpoints: endpoints.clone(),
            block_markers: Arc::default(),
            hold_watermarks: Some(hold.clone()),
        })
    };
    let reader = TransportPort::new(transport(caller(90, scope.pool.clone())));
    let ready = |view| {
        let reader = &reader;
        let stream = &stream;
        async move {
            loop {
                match reader
                    .call(
                        owner,
                        SegRequest::Owner(OwnerRequest::Read {
                            delivered: None,
                            stream: stream.clone(),
                            epoch: view,
                            cursor: None,
                            interval: stream.range.clone(),
                            limit: 1,
                        }),
                    )
                    .await
                    .unwrap()
                {
                    SegReply::Owner(OwnerReply::Page(page)) => {
                        assert!(page.entries.is_empty());
                        return page.complete_through.unwrap();
                    }
                    SegReply::Refused(SegRefusal::Busy) => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    other => panic!("unexpected idle owner response {other:?}"),
                }
            }
        }
    };
    let stop = CancellationToken::new();
    let mut tasks = tokio::task::JoinSet::new();
    let mut sources = Vec::new();
    for member in members {
        let keeper = member.keeper;
        let settings = StoreSettings::new(
            KeeperIdentity::unsigned(keeper, Zone::new("z").unwrap(), Some(scope.cell.clone())),
            100,
        );
        let clock = clock.clone();
        let store = Arc::new(
            SegmentStore::open_with_clock(
                &root.path().join(keeper.0.to_string()),
                settings,
                Arc::new(move || clock.load(Ordering::Acquire)),
            )
            .unwrap(),
        );
        store
            .install_source_lease(
                scope.clone(),
                KeeperLease {
                    member,
                    store_generation: store.outbox_origin(&scope).unwrap().incarnation,
                    renewed_ms: u64::try_from(time / 1_000).unwrap(),
                    ttl_ms: 60_000,
                    drift_ms: 1,
                },
            )
            .unwrap();
        endpoints.write().unwrap().insert(keeper, store.clone());
        let routes = crate::forwarding::start(
            store.clone(),
            Default::default(),
            pool_demand(&scope),
            stop.clone(),
            &mut tasks,
        );
        sources.push((
            store,
            routes,
            transport(caller(keeper.0, PoolId::new(PoolId::KEEPERS).unwrap())),
        ));
    }

    let initial = ViewSnapshot {
        members: members[..2].to_vec(),
        transitions: Vec::new(),
        ranges: vec![RangeId {
            birth: stream.birth,
            bounds: stream.range.clone(),
        }],
    };
    let publish = async |epoch, view: &ViewSnapshot, predecessor: Option<(u64, ViewSnapshot)>| {
        for (store, _, _) in &sources[..view.members.len()] {
            store.install_owner_view(scope.clone(), epoch, view);
        }
        for (_, routes, transport) in &sources[..view.members.len()] {
            assert!(routes.publish(crate::forwarding::RoutingUpdate {
                scope: scope.clone(),
                epoch,
                transport_revision: 0,
                transport: transport.clone(),
                view: view.clone(),
                predecessor: predecessor.clone(),
            }).await);
        }
    };
    publish(1, &initial, None::<(u64, ViewSnapshot)>).await;
    assert_eq!(
        tokio::time::timeout(WATERMARK_INTERVAL, ready(1))
            .await
            .unwrap(),
        time
    );
    let after = ViewSnapshot {
        members: members.to_vec(),
        ..initial.clone()
    };
    publish(2, &after, Some((1, initial))).await;
    tokio::time::timeout(WATERMARK_INTERVAL, async {
        let mut sources = HashSet::new();
        while sources.len() < members.len() {
            sources.insert(attempted.recv().await.unwrap());
        }
    })
    .await
    .expect("every idle source tried to certify the new view");

    let renewed_time = time + 1_000_000;
    clock.store(renewed_time, Ordering::Release);
    hold.released.store(true, Ordering::Release);
    assert_eq!(
        tokio::time::timeout(WATERMARK_INTERVAL, ready(2))
            .await
            .unwrap(),
        renewed_time
    );

    // Replace only the owner. The other sources have already certified this
    // view and receive neither a directory update nor any new appends.
    let clock_for_owner = clock.clone();
    let settings = StoreSettings::new(
        KeeperIdentity::unsigned(owner, Zone::new("z").unwrap(), Some(scope.cell.clone())),
        100,
    );
    let cold = Arc::new(
        SegmentStore::open_with_clock(
            &root.path().join("cold-owner"),
            settings,
            Arc::new(move || clock_for_owner.load(Ordering::Acquire)),
        )
        .unwrap(),
    );
    cold.install_source_lease(
        scope.clone(),
        KeeperLease {
            member: members[0],
            store_generation: cold.outbox_origin(&scope).unwrap().incarnation,
            renewed_ms: u64::try_from(time / 1_000).unwrap(),
            ttl_ms: 60_000,
            drift_ms: 1,
        },
    )
    .unwrap();
    cold.install_owner_view(scope.clone(), 2, &after);
    let keeper_caller = caller(owner.0, PoolId::new(PoolId::KEEPERS).unwrap());
    let SegReply::Owner(OwnerReply::Tail(origin)) = cold
        .step(
            &keeper_caller,
            SegRequest::Owner(OwnerRequest::Apply {
                stream: stream.clone(),
                epoch: 2,
                mutation: OwnerMutation::Origin,
            }),
        )
        .unwrap()
    else {
        panic!("cold journal origin");
    };
    endpoints.write().unwrap().insert(owner, cold.clone());
    let routes = crate::forwarding::start(
        cold.clone(),
        Default::default(),
        pool_demand(&scope),
        stop.clone(),
        &mut tasks,
    );
    assert!(
        routes
            .publish(crate::forwarding::RoutingUpdate {
                scope: scope.clone(),
                epoch: 2,
                transport_revision: 0,
                transport: transport(keeper_caller),
                view: after,
                predecessor: None,
            })
            .await
    );
    assert_eq!(
        cold.step(
            &caller(90, scope.pool.clone()),
            SegRequest::Owner(OwnerRequest::Tail {
                stream: stream.clone(),
                epoch: 2,
                hold: None,
            })
        )
        .unwrap(),
        SegReply::Refused(SegRefusal::Busy)
    );
    tokio::time::timeout(Duration::from_secs(8), async {
        while caught_up.recv().await.unwrap() != (members[1].keeper, origin.generation) {}
    })
    .await
    .expect("cold owner asked a parked remote source to redeliver");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(8), ready(2))
            .await
            .unwrap(),
        renewed_time
    );

    stop.cancel();
    while let Some(done) = tasks.join_next().await {
        done.unwrap().unwrap();
    }
}

#[tokio::test]
async fn directory_workers_cover_acceptors_through_join_crash_split_and_merge() {
    use logkeeper_contract::{
        AdvanceStream, BatchSeal, Caller, DbId, DbRef, FeedKey, FeedKeyRange, Lsn, Member,
        OwnerCursor, OwnerPage, Predecessor, Scope, SegmentGenesis, Signer, SourceIncarnation,
        chain_base, chain_step, plain_root,
    };
    use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings};
    use logkeeper_proto::{KeeperLease, RangeChange, RangeId, SegRefusal, ViewSnapshot};
    use std::{
        collections::{BTreeSet, HashMap},
        sync::RwLock,
    };

    type Workers = HashMap<
        KeeperId,
        (
            Arc<SegmentStore>,
            CancellationToken,
            crate::forwarding::RoutingPublisher,
            Arc<dyn Transport>,
        ),
    >;
    const WAIT: Duration = Duration::from_secs(8);
    let root = tempfile::tempdir().unwrap();
    let scope = Scope {
        cell: CellId::new("c").unwrap(),
        pool: PoolId::new("p").unwrap(),
    };
    let parent = AdvanceStream {
        scope: scope.clone(),
        birth: 1,
        range: FeedKeyRange::default(),
    };
    let member = |keeper: KeeperId, view: u64| SourceIncarnation {
        keeper,
        incarnation: (u128::from(view) << 64) | keeper.0,
    };
    let initial: Vec<_> = (10..14).map(|id| member(KeeperId(id), 1_u64)).collect();
    let joined = member(KeeperId(14), 2_u64);
    let ids = |members: &[SourceIncarnation]| {
        members
            .iter()
            .map(|member| member.keeper)
            .collect::<Vec<_>>()
    };
    let issued = parent.owners(&ids(&initial))[0];
    let backup = parent.owners(&ids(&initial))[1];
    let non_owner = initial
        .iter()
        .find(|source| !parent.owners(&ids(&initial)).contains(&source.keeper))
        .unwrap()
        .keeper;
    let zone = |keeper: KeeperId| Zone::new(&format!("z{}", keeper.0)).unwrap();
    let endpoints = Arc::new(RwLock::new(HashMap::new()));
    let block_markers = Arc::new(AtomicBool::new(false));
    let caller = |node: u128, pool: PoolId| Caller {
        key: [7; 32],
        node: NodeId(node),
        scope: Scope {
            pool,
            cell: scope.cell.clone(),
        },
        domain: None,
    };
    let transport = |caller| -> Arc<dyn Transport> {
        Arc::new(ViewTestTransport {
            caller,
            endpoints: endpoints.clone(),
            block_markers: block_markers.clone(),
            hold_watermarks: None,
        })
    };
    let reader = TransportPort::new(transport(caller(90, scope.pool.clone())));
    let writer = Caller {
        domain: Some(logkeeper_contract::DomainId::new("domain").unwrap()),
        ..caller(91, scope.pool.clone())
    };
    let mut tasks = tokio::task::JoinSet::new();
    let mut workers = Workers::new();
    for source in initial.iter().copied().chain([joined]) {
        let keeper = source.keeper;
        let settings = StoreSettings::new(
            KeeperIdentity::unsigned(keeper, zone(keeper), Some(scope.cell.clone())),
            100,
        );
        let store = Arc::new(
            SegmentStore::open(&root.path().join(keeper.0.to_string()), settings).unwrap(),
        );
        let origin = store.outbox_origin(&scope).unwrap();
        store
            .install_source_lease(
                scope.clone(),
                KeeperLease {
                    member: source,
                    store_generation: origin.incarnation,
                    renewed_ms: u64::try_from(logkeeper_keeper::wall_us() / 1_000).unwrap(),
                    ttl_ms: 60_000,
                    drift_ms: 5,
                },
            )
            .unwrap();
        endpoints.write().unwrap().insert(keeper, store.clone());
        let stop = CancellationToken::new();
        let routes = crate::forwarding::start(
            store.clone(),
            Default::default(),
            pool_demand(&scope),
            stop.clone(),
            &mut tasks,
        );
        workers.insert(
            keeper,
            (
                store,
                stop,
                routes,
                transport(caller(keeper.0, PoolId::new(PoolId::KEEPERS).unwrap())),
            ),
        );
    }

    let install = |view: u64, snapshot: &ViewSnapshot, workers: &Workers| {
        for source in &snapshot.members {
            let (store, _, _, _) = &workers[&source.keeper];
            for change in snapshot
                .transitions
                .iter()
                .filter(|change| change.view == view)
            {
                store
                    .apply_source_transition(&change.scoped(&scope), *source)
                    .unwrap();
            }
            store.install_owner_view(scope.clone(), view, snapshot);
        }
    };
    let publish = async |view,
                   snapshot: &ViewSnapshot,
                   predecessor: Option<(u64, ViewSnapshot)>,
                   workers: &Workers| {
        for source in &snapshot.members {
            let (_, _, routes, transport) = &workers[&source.keeper];
            assert!(routes.publish(crate::forwarding::RoutingUpdate {
                scope: scope.clone(),
                epoch: view,
                transport_revision: 0,
                transport: transport.clone(),
                view: snapshot.clone(),
                predecessor: predecessor.clone(),
            }).await);
        }
    };
    let range = |stream: &AdvanceStream| RangeId {
        birth: stream.birth,
        bounds: stream.range.clone(),
    };
    let before = ViewSnapshot {
        members: initial,
        ranges: vec![range(&parent)],
        transitions: Vec::new(),
    };
    install(1, &before, &workers);
    publish(1, &before, None, &workers).await;

    let signer = Signer::generate().unwrap();
    let genesis = SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: logkeeper_contract::LOG_FORMAT,
        feed_key: FeedKey::new(b"a".to_vec()).unwrap(),
        db: DbRef {
            cell: scope.cell.clone(),
            pool: scope.pool.clone(),
            db: DbId(1),
        },
        writer: writer.key,
        writer_node: writer.node,
        segment_key: signer.public_key(),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        masking_base: Lsn(0),
        nonce: segment_nonce(1),
        members: [issued, backup, non_owner]
            .into_iter()
            .map(|keeper| Member {
                keeper,
                zone: zone(keeper),
            })
            .collect(),
    };
    for keeper in [issued, backup, non_owner] {
        assert_eq!(
            workers[&keeper]
                .0
                .step(
                    &writer,
                    SegRequest::Genesis {
                        genesis: genesis.clone()
                    }
                )
                .unwrap(),
            SegReply::Created
        );
    }
    let segment = genesis.id();
    let append = |at, previous, targets: &[KeeperId]| {
        let record = logkeeper_testkit::sealed_fixture(false, b"view mutation");
        let chain = chain_step(&previous, &record);
        let plain = plain_root(Lsn(at), [record.plain_commit].into_iter()).unwrap();
        let seal = BatchSeal::sign_batch(
            &signer,
            segment,
            Lsn(at),
            Lsn(at - 1),
            previous,
            chain,
            plain,
            Lsn(at - 1),
        );
        for keeper in targets {
            let store = endpoints.read().unwrap()[keeper].clone();
            assert!(
                matches!(store.step(&writer, SegRequest::Append { segment, at: Lsn(at), records: vec![record.clone()], seal }).unwrap(),
                SegReply::Accepted { accepted, .. } if accepted == Lsn(at))
            );
        }
        chain
    };
    let read = |view, stream: &AdvanceStream, cursor, limit| {
        SegRequest::Owner(OwnerRequest::Read {
            delivered: None,
            stream: stream.clone(),
            epoch: view,
            cursor,
            interval: stream.range.clone(),
            limit,
        })
    };
    #[track_caller]
    fn page(
        reader: &TransportPort,
        owner: KeeperId,
        request: SegRequest,
        until: impl Fn(&OwnerPage) -> bool,
    ) -> impl Future<Output = OwnerPage> {
        let caller = std::panic::Location::caller();
        async move {
            tokio::time::timeout(WAIT, async {
                loop {
                    match reader.call(owner, request.clone()).await.unwrap() {
                        SegReply::Owner(OwnerReply::Page(page)) if until(&page) => return page,
                        SegReply::Owner(OwnerReply::Page(_)) | SegReply::Refused(SegRefusal::Busy) => {}
                        other => panic!("unexpected pool feed reply from {owner:?} at {caller}: {other:?}"),
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("owner {owner:?} did not advance at {caller} for {request:?}"))
        }
    }
    let ends = |page: &OwnerPage| {
        page.entries
            .iter()
            .map(|entry| entry.advance.evidence.seal.last.0)
            .collect::<BTreeSet<_>>()
    };
    let chain = append(1, chain_base(segment), &[issued, backup, non_owner]);
    let first = page(&reader, issued, read(1, &parent, None, 10), |page| {
        page.entries.len() == 3
    })
    .await;
    assert_eq!(
        first
            .entries
            .iter()
            .map(|entry| entry.advance.source.keeper)
            .collect::<BTreeSet<_>>(),
        [issued, backup, non_owner].into(),
        "every WAL acceptor forwarded, including the non-owner"
    );
    let saved = page(&reader, issued, read(1, &parent, None, 1), |_| true)
        .await
        .next;
    page(
        &reader,
        backup,
        read(1, &parent, Some(saved.clone()), 10),
        |page| !page.entries.is_empty(),
    )
    .await;

    let mut after_join = before.clone();
    after_join.members.push(joined);
    install(2, &after_join, &workers);
    let join_owner = parent.owners(&ids(&after_join.members))[0];
    assert_eq!(
        reader
            .call(join_owner, read(2, &parent, Some(saved.clone()), 10))
            .await
            .unwrap(),
        SegReply::Refused(SegRefusal::Busy),
        "a missing member cannot certify a new view"
    );
    publish(2, &after_join, Some((1, before.clone())), &workers).await;
    let ready = page(
        &reader,
        join_owner,
        read(2, &parent, Some(saved.clone()), 10),
        |page| page.complete_through.is_some(),
    )
    .await;
    assert_eq!(ends(&ready), [1].into());

    let (_, stop, _, _) = workers.remove(&issued).unwrap();
    stop.cancel();
    endpoints.write().unwrap().remove(&issued);
    assert!(matches!(
        reader
            .call(issued, read(2, &parent, Some(saved.clone()), 10))
            .await,
        Err(TransportError::Unreachable { attempted }) if attempted.is_empty()
    ));
    let mut after_leave = after_join.clone();
    after_leave.members.retain(|source| source.keeper != issued);
    install(3, &after_leave, &workers);
    publish(3, &after_leave, Some((2, after_join)), &workers).await;
    let chain = append(2, chain, &[backup, non_owner]);
    let owner = parent.owners(&ids(&after_leave.members))[0];
    let continued = page(&reader, owner, read(3, &parent, Some(saved), 10), |page| {
        page.entries.iter().filter(|entry| entry.advance.evidence.seal.last == Lsn(2)).count() == 2
    })
    .await;
    assert_eq!(continued.next.owner, owner);
    let leaf_cursor = continued.next;

    let point = FeedKey::new(b"m".to_vec()).unwrap();
    let left = AdvanceStream {
        birth: 4,
        range: FeedKeyRange {
            start: parent.range.start.clone(),
            end: Some(point.clone()),
        },
        ..parent.clone()
    };
    let right = AdvanceStream {
        birth: 4,
        range: FeedKeyRange {
            start: point,
            end: None,
        },
        ..parent.clone()
    };
    let mut split = after_leave.clone();
    split.ranges = vec![range(&left), range(&right)];
    split.transitions.push(RangeChange {
        view: 4,
        before: vec![range(&parent)],
        after: split.ranges.clone(),
    });
    block_markers.store(true, Ordering::Release);
    install(4, &split, &workers);
    publish(4, &split, Some((3, after_leave)), &workers).await;
    let chain = append(3, chain, &[backup, non_owner]);
    let left_owner = left.owners(&ids(&split.members))[0];
    assert_eq!(
        reader
            .call(left_owner, read(4, &left, None, 10))
            .await
            .unwrap(),
        SegReply::Refused(SegRefusal::Busy)
    );
    block_markers.store(false, Ordering::Release);
    let terminal = page(
        &reader,
        owner,
        read(4, &parent, Some(leaf_cursor), 10),
        |page| !page.successors.is_empty(),
    )
    .await;
    assert!(
        terminal.entries.is_empty(),
        "the post-cut append must not reach the predecessor"
    );
    assert_eq!(
        terminal
            .successors
            .iter()
            .map(|cursor| &cursor.stream)
            .collect::<Vec<_>>(),
        vec![&left, &right]
    );
    let mut origins = terminal.successors.into_iter();
    let left_origin = origins.next().unwrap();
    let right_origin = origins.next().unwrap();
    let resumed = page(
        &reader,
        left_owner,
        read(4, &left, Some(left_origin), 10),
        |page| page.entries.iter().filter(|entry| entry.advance.evidence.seal.last == Lsn(3)).count() == 2,
    )
    .await;
    assert_eq!(ends(&resumed), [3].into());

    let merged = AdvanceStream { birth: 5, ..parent };
    let mut merge = split.clone();
    merge.ranges = vec![range(&merged)];
    merge.transitions.push(RangeChange {
        view: 5,
        before: split.ranges.clone(),
        after: merge.ranges.clone(),
    });
    install(5, &merge, &workers);
    publish(5, &merge, Some((4, split)), &workers).await;
    append(4, chain, &[backup, non_owner]);
    let terminal_of = |saved: OwnerCursor| {
        let old_owner = saved.owner;
        let request = read(5, &saved.stream.clone(), Some(saved), 10);
        page(&reader, old_owner, request, |page| {
            !page.successors.is_empty()
        })
    };
    let (left_terminal, right_terminal) =
        tokio::join!(terminal_of(resumed.next), terminal_of(right_origin));
    assert!(left_terminal.entries.is_empty() && right_terminal.entries.is_empty());
    assert_eq!(left_terminal.successors[0].stream, merged);
    assert_eq!(right_terminal.successors[0].stream, merged);
    let start = left_terminal.successors.into_iter().next().unwrap();
    let page = page(
        &reader,
        start.owner,
        read(5, &merged, Some(start), 10),
        |page| !page.entries.is_empty(),
    )
    .await;
    assert_eq!(ends(&page), [4].into());
    for (_, stop, _, _) in workers.values() {
        stop.cancel();
    }
    while let Some(done) = tasks.join_next().await {
        done.unwrap().unwrap();
    }
}

#[tokio::test]
async fn graceful_directory_drain_waits_for_every_owner_acknowledgement() {
    use logkeeper_contract::{Caller, Scope, SourceIncarnation};
    use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings};
    use logkeeper_proto::{KeeperLease, RangeId, ViewSnapshot};
    use std::{collections::HashMap, sync::RwLock};

    let root = tempfile::tempdir().unwrap();
    let scope = Scope {
        cell: CellId::new("c").unwrap(),
        pool: PoolId::new("p").unwrap(),
    };
    let source = SourceIncarnation {
        keeper: KeeperId(1),
        incarnation: 1,
    };
    let replica = SourceIncarnation {
        keeper: KeeperId(2),
        incarnation: 1,
    };
    let open = |keeper: KeeperId| {
        let settings = StoreSettings::new(
            KeeperIdentity::unsigned(keeper, Zone::new("z").unwrap(), Some(scope.cell.clone())),
            100,
        );
        Arc::new(SegmentStore::open(&root.path().join(keeper.0.to_string()), settings).unwrap())
    };
    let local = open(source.keeper);
    let remote = open(replica.keeper);
    let now = u64::try_from(logkeeper_keeper::wall_us() / 1_000).unwrap();
    local
        .install_source_lease(
            scope.clone(),
            KeeperLease {
                member: source,
                store_generation: local.outbox_origin(&scope).unwrap().incarnation,
                renewed_ms: now,
                ttl_ms: 60_000,
                drift_ms: 1,
            },
        )
        .unwrap();
    let view = ViewSnapshot {
        members: vec![source, replica],
        transitions: Vec::new(),
        ranges: vec![RangeId {
            birth: 1,
            bounds: Default::default(),
        }],
    };
    for store in [&local, &remote] {
        store.install_owner_view(scope.clone(), 1, &view);
    }
    assert!(local.drain_source_cut(&scope).unwrap().is_none());
    local.set_draining(true);
    let cut = local.drain_source_cut(&scope).unwrap().unwrap();
    let endpoints = Arc::new(RwLock::new(HashMap::from([(source.keeper, local.clone())])));
    let transport = Arc::new(ViewTestTransport {
        caller: Caller {
            key: [7; 32],
            node: NodeId(source.keeper.0),
            scope: Scope {
                cell: scope.cell.clone(),
                pool: PoolId::new(PoolId::KEEPERS).unwrap(),
            },
            domain: None,
        },
        endpoints: endpoints.clone(),
        block_markers: Arc::default(),
        hold_watermarks: None,
    });
    let stop = CancellationToken::new();
    let mut tasks = tokio::task::JoinSet::new();
    let routes = crate::forwarding::start(
        local,
        Default::default(),
        pool_demand(&scope),
        stop.clone(),
        &mut tasks,
    );
    assert!(
        routes
            .publish(crate::forwarding::RoutingUpdate {
                scope: scope.clone(),
                epoch: 1,
                transport_revision: 0,
                transport,
                view,
                predecessor: None,
            })
            .await
    );
    let mut drained = routes.drain(scope.clone(), 1, cut).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut drained)
            .await
            .is_err(),
        "missing owner acknowledged a drain",
    );
    endpoints.write().unwrap().insert(replica.keeper, remote);
    tokio::time::timeout(Duration::from_secs(8), &mut drained)
        .await
        .unwrap()
        .unwrap();
    stop.cancel();
    tasks.join_next().await.unwrap().unwrap().unwrap();
}
