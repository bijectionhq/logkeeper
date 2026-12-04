//! The keeper process's serving loop (SPEC r4 §2): its [`Config`], the
//! segment store it opens, the identity reload, hint and metrics tasks, and
//! the accept loop that hands each connection to
//! `logkeeper_net::serve_connection` with the store as its
//! [`SegmentService`] ([`KeeperService`]).
//!
//! TLS, certificates and connections are `logkeeper-net`'s; the state
//! machine and its store are `logkeeper-keeper`'s.

use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use logkeeper_contract::next::Caller;
use logkeeper_contract::next::log::KeeperId;
use logkeeper_contract::next::log::identity::{IdentitySigner, IdentityVerifier};
use logkeeper_keeper::{SegmentStore, StoreSettings};
use logkeeper_net::{ReloadingIdentity, SegmentService, serve_connection};
use logkeeper_proto::{SegReply, SegRequest};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{hints, metrics};

pub use logkeeper_keeper::SyncMode;

/// Connections one keeper serves at once.
const CONNECTIONS: usize = 4096;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn display_error(error: impl std::fmt::Display) -> io::Error {
    invalid(error.to_string())
}

fn default_identity_reload_ms() -> u64 {
    1000
}

/// A keeper's store as the connection's [`SegmentService`]: it decides each
/// segment-wire request with the store, which persists it before the reply.
#[derive(Clone)]
pub struct KeeperService(pub Arc<SegmentStore>);

impl SegmentService for KeeperService {
    fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        self.0.step(caller, request)
    }
}

/// A keeper process's configuration (SPEC r4 §2): the keeper serves the
/// segment wire from a durable [`SegmentStore`] under `<data>/segments`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Must match the certificate's `urn:logkeeper:node` UUID.
    pub keeper: uuid::Uuid,
    pub listen: SocketAddr,
    /// Prometheus text at `/metrics` over plain HTTP, normally loopback.
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
    /// The data mount: the segment WAL.
    pub data: PathBuf,
    /// This keeper's zone. Geneses must name it under this zone (Q6(d)).
    pub zone: String,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
    #[serde(default)]
    pub sync_mode: SyncMode,
    /// `q`: writer silence before a non-writer fence is admitted. A cell
    /// constant; writers use the same value (`NodeConfig::quiet_ms`).
    pub quiet_ms: u64,
    /// Most live segments held (`Full` beyond).
    #[serde(default = "default_capacity")]
    pub capacity: usize,
    /// Keeper expiry: an empty segment with no append for this long is dropped
    /// to a tombstone. Hours; at least 60 × `q`.
    #[serde(default = "default_expiry_secs")]
    pub segment_expiry_secs: u64,
    /// Advertise this keeper under `keeper/<cell>/` (liveness hints only).
    #[serde(default)]
    pub hints: Option<HintConfig>,
    /// How often to check `certificate`, `private_key`, and `ca` for hot reload
    /// (default 1000 ms, `IDEAL.md` §0.3 item 2).
    #[serde(default = "default_identity_reload_ms")]
    pub identity_reload_ms: u64,
}

/// Where and how a keeper advertises itself.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HintConfig {
    /// The cell this keeper serves.
    pub cell: String,
    /// The cell's bucket, `s3://<bucket>`.
    pub bucket: Option<String>,
    /// A loopback keeper may publish to the cell's local register directory.
    pub directory: Option<PathBuf>,
    /// The hosted `host:port`. A file hint uses the actual loopback listener.
    pub advertise: Option<String>,
    /// How long a hint stays live; it is republished every third of it.
    #[serde(default = "default_hint_ttl_secs")]
    pub ttl_secs: u64,
}

fn default_hint_ttl_secs() -> u64 {
    30
}

fn default_expiry_secs() -> u64 {
    logkeeper_keeper::DEFAULT_EXPIRY_MS / 1000
}

fn default_capacity() -> usize {
    1 << 20
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_slice(&std::fs::read(path)?).map_err(display_error)
    }

    /// Open the segment store (ciphertext only, zero keys) and serve the
    /// segment wire on `listener` until `stop`, hot-reloading the identity
    /// whenever its certificate, private key, or CA files change on disk.
    pub async fn serve(self, listener: TcpListener, stop: CancellationToken) -> io::Result<()> {
        self.sync_mode.install();
        let reloading = Arc::new(ReloadingIdentity::load(
            self.certificate.clone(),
            self.private_key.clone(),
            self.ca.clone(),
        )?);
        let identity = reloading.current();
        let id = KeeperId(self.keeper.as_u128());
        if identity.node() != id || !identity.is_keeper() {
            return Err(invalid("configured keeper does not match its certificate"));
        }
        let cell = identity.caller().scope.cell.clone();
        if let Some(hints) = &self.hints
            && hints.cell != cell.as_str()
        {
            return Err(invalid("hints.cell must equal the certificate's cell"));
        }
        if self.zone.is_empty() || self.zone.len() > usize::from(u8::MAX) {
            return Err(invalid("a keeper zone is 1 to 255 bytes"));
        }
        let _ = reloading.acceptor()?;
        let keeper = logkeeper_contract::next::log::KeeperId(id.0);
        let segments = Arc::new(SegmentStore::open(
            &self.data.join("segments"),
            StoreSettings {
                keeper,
                zone: self.zone.clone(),
                quiet_ms: self.quiet_ms,
                capacity: self.capacity,
                expiry_ms: self.segment_expiry_secs.saturating_mul(1000),
                identity: Some(Arc::clone(&reloading) as Arc<dyn IdentitySigner>),
                verifier: Some(Arc::clone(&reloading) as Arc<dyn IdentityVerifier>),
                cell: Some(cell.clone()),
            },
        )?);

        let mut background = JoinSet::new();
        {
            let reloading = Arc::clone(&reloading);
            let stop = stop.clone();
            let period = Duration::from_millis(self.identity_reload_ms.max(10));
            background.spawn(async move {
                loop {
                    tokio::select! {
                        () = stop.cancelled() => return Ok::<_, io::Error>(()),
                        () = tokio::time::sleep(period) => {
                            let _ = reloading.reload();
                        }
                    }
                }
            });
        }
        if let Some(hints) = self.hints.clone() {
            use hints::{Advertiser, HintState, S3Hints};
            let (store, address) = match (&hints.bucket, &hints.directory, hints.advertise) {
                (Some(bucket), None, Some(address)) => {
                    let bucket = bucket.strip_prefix("s3://")
                        .filter(|bucket| !bucket.is_empty() && !bucket.contains('/'))
                        .ok_or_else(|| invalid("hints.bucket must be s3://<bucket>"))?;
                    (Some(S3Hints::from_env(bucket.to_owned()).await), address)
                }
                (None, Some(directory), None) => {
                    let address = listener.local_addr()?;
                    if !directory.is_absolute() || !address.ip().is_loopback() {
                        return Err(invalid("hints.directory requires an absolute path and a loopback listener"));
                    }
                    (None, address.to_string())
                }
                _ => return Err(invalid("a keeper hint requires either a bucket and advertise address or a file directory")),
            };
            let directory = hints.directory;
            let advertiser = Advertiser {
                cell: hints.cell,
                keeper,
                zone: self.zone.clone(),
                address,
                state: HintState::Serving,
                ttl_ms: hints.ttl_secs.max(3).saturating_mul(1000),
                capacity: self.capacity,
            };
            let segments = Arc::clone(&segments);
            let stop = stop.clone();
            background.spawn(async move {
                let period = Duration::from_millis(advertiser.ttl_ms / 3);
                loop {
                    let now_ms = u64::try_from(logkeeper_keeper::wall_us() / 1000).unwrap_or(0);
                    if let Some(directory) = &directory {
                        let hint = advertiser.hint(&segments, now_ms);
                        let directory = directory.clone();
                        let cell = advertiser.cell.clone();
                        tokio::task::spawn_blocking(move || {
                            hints::publish_local(&directory, &cell, &hint)
                        }).await.map_err(io::Error::other)??;
                    } else if let Some(store) = &store {
                        let _ = advertiser.round(store, &segments, now_ms).await;
                    }
                    tokio::select! {
                        () = stop.cancelled() => return Ok::<_, io::Error>(()),
                        () = tokio::time::sleep(period) => {}
                    }
                }
            });
        }
        if let Some(address) = self.metrics_listen {
            let listener = TcpListener::bind(address).await?;
            let segments = Arc::clone(&segments);
            let stop = stop.clone();
            background.spawn(async move {
                metrics::serve(listener, stop, move || {
                    let segments = Arc::clone(&segments);
                    async move { render_metrics(&segments) }
                })
                .await;
                Ok::<_, io::Error>(())
            });
        }

        let mut connections = JoinSet::new();
        let result = loop {
            tokio::select! {
                () = stop.cancelled() => break Ok(()),
                Some(done) = background.join_next(), if !background.is_empty() => {
                    match done {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => break Err(error),
                        Err(error) => break Err(io::Error::other(error)),
                    }
                }
                _ = connections.join_next(), if !connections.is_empty() => {}
                accepted = listener.accept(), if connections.len() < CONNECTIONS => {
                    let Ok((socket, _)) = accepted else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let Ok(acceptor) = reloading.acceptor() else {
                        continue;
                    };
                    let service = Arc::new(KeeperService(Arc::clone(&segments))) as Arc<dyn SegmentService>;
                    let cell = cell.clone();
                    connections.spawn(async move {
                        let _ = serve_connection(socket, acceptor, &cell, service).await;
                    });
                }
            }
        };
        connections.shutdown().await;
        background.shutdown().await;
        result
    }
}

/// Live segments and the witness clock, for the exporter.
fn render_metrics(segments: &SegmentStore) -> String {
    let mut out = String::new();
    metrics::gauge(&mut out, "logkeeper_up", "Whether the keeper answers.", 1);
    metrics::gauge(
        &mut out,
        "logkeeper_segments_live",
        "Live segments this keeper holds.",
        segments.live() as u64,
    );
    let ahead_us = segments.witness_ahead_us();
    metrics::gauge(
        &mut out,
        "logkeeper_witness_ahead_seconds",
        "How far the keeper's last signed witness time is ahead of its wall clock.",
        u64::try_from(ahead_us / 1_000_000).unwrap_or(0),
    );
    metrics::gauge(
        &mut out,
        "logkeeper_witness_stuck",
        "Whether the last signed witness time is more than MAX_WITNESS_STEP (10 min) \
         ahead of the wall clock.",
        u64::from(segments.witness_stuck()),
    );
    out
}

#[cfg(test)]
mod serve_tests {
    //! The keeper's serving loop end to end: TLS, the connection gate and
    //! the segment store, through `logkeeper_net`'s client.

    use logkeeper_contract::next::log::{CellId, PoolId};
    use logkeeper_net::StaticDiscovery;
    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
        SanType,
    };
    use tokio::net::TcpStream;
    use tokio_rustls::rustls::RootCertStore;
    use tokio_rustls::rustls::pki_types::{PrivateKeyDer, ServerName};

    use super::*;
    use logkeeper_net::{NodeIdentity, Transport, TransportError, connect, segment};

    /// A client's segment calls over a transport: `logkeeper_net::segment::call`,
    /// which the client's `TransportPort` wraps. This crate never links the client.
    struct TransportPort(Arc<dyn Transport>);

    impl TransportPort {
        fn new(transport: Arc<dyn Transport>) -> Self {
            Self(transport)
        }

        async fn call(
            &self,
            keeper: logkeeper_contract::next::log::KeeperId,
            request: SegRequest,
        ) -> Result<SegReply, TransportError> {
            segment::call(self.0.as_ref(), keeper, &request).await
        }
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
        use logkeeper_contract::next::log::{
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
            zone: "z1".into(),
            certificate: cert_path.clone(),
            private_key: key_path.clone(),
            ca: ca_path.clone(),
            sync_mode: SyncMode::Full,
            quiet_ms: 100,
            capacity: 128,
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

        let make_genesis = |nonce: u128| SegmentGenesis {
            format: LOG_FORMAT,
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
                Member { keeper: ContractKeeperId(10), zone: "z1".into() },
                Member { keeper: ContractKeeperId(11), zone: "z2".into() },
                Member { keeper: ContractKeeperId(12), zone: "z3".into() },
            ],
            masking_base: Lsn(0),
            nonce,
        };

        // 1. Before rotation: create & fence segment 1; capture its signed chain.
        let g1 = make_genesis(1);
        let s1 = g1.id();
        assert!(matches!(
            port.call(ContractKeeperId(10), SegRequest::Genesis { genesis: g1 }).await,
            Ok(SegReply::Created)
        ));
        let Ok(SegReply::Fenced(state1)) =
            port.call(ContractKeeperId(10), SegRequest::Fence { segment: s1 }).await
        else {
            panic!("expected fenced reply before rotation");
        };
        let first_sig = state1.fence.expect("signed fence reply before rotation");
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
            let Ok(SegReply::Fenced(state2)) =
                port.call(ContractKeeperId(10), SegRequest::Fence { segment: s2 }).await
            else {
                continue;
            };
            if let Some(signed) = state2.fence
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
            Ok(SegReply::State(s)) if s.fenced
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
        use logkeeper_contract::next::log::{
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
                zone: "z1".into(),
                certificate,
                private_key,
                ca: ca_path,
                sync_mode: SyncMode::Full,
                quiet_ms: 100,
                capacity: 128,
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
        let genesis = |writer: &NodeIdentity, pool: &str, nonce: u128| SegmentGenesis {
            format: LOG_FORMAT,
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
                    zone: format!("z{}", k - 9),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce,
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
            zone: "z1".into(),
            certificate,
            private_key,
            ca: ca_path,
            sync_mode: SyncMode::Full,
            quiet_ms: 100,
            capacity: 128,
            segment_expiry_secs: 3600,
            hints: None,
            identity_reload_ms: 1000,
        }
        .serve(listener, CancellationToken::new())
        .await;
        assert!(refused.is_err());
        // That a client refuses such a server: `logkeeper_net::transport`'s tests.
    }
}

#[cfg(test)]
mod metrics_tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use logkeeper_contract::next::log::{CellId, KeeperId, PoolId};

    use super::*;
    use logkeeper_keeper::WallClock;

    /// A keeper whose persisted last witness time is more than
    /// `MAX_WITNESS_STEP` ahead of its wall clock (its clock went back an
    /// hour across a restart) exports how far ahead and that it is stuck;
    /// once the clock catches up both clear.
    #[test]
    fn the_exporter_shows_a_last_witness_time_ahead_of_the_clock() {
        let dir = tempfile::tempdir().unwrap();
        let ids = Arc::new(logkeeper_testkit::TestIdentities::new());
        let cell = CellId::new("c1").unwrap();
        let mut settings = StoreSettings::new(KeeperId(1), "a", 1_000);
        settings.identity = Some(Arc::new(ids.issue(KeeperId(1))));
        settings.cell = Some(cell.clone());
        let signed = 1_800_000_000_000_000;
        let wall = Arc::new(AtomicI64::new(signed));
        let clock: WallClock = {
            let wall = Arc::clone(&wall);
            Arc::new(move || wall.load(Ordering::SeqCst))
        };
        let caller = Caller {
            key: [1; 32],
            node: logkeeper_contract::next::NodeId(1),
            scope: logkeeper_contract::next::Scope {
                cell: cell.clone(),
                pool: PoolId::new("control").unwrap(),
            },
        };
        let witness = |store: &SegmentStore| {
            let request = SegRequest::Witness {
                cell: cell.clone(),
                nonce: [3; 32],
            };
            match store.step(&caller, request).unwrap() {
                SegReply::Witnessed(answer) => answer.at_us,
                other => panic!("expected a witness, got {other:?}"),
            }
        };
        let line = |text: &str, name: &str| {
            text.lines()
                .find(|l| l.starts_with(&format!("{name} ")))
                .map(str::to_owned)
        };

        let store = SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock))
            .unwrap();
        assert_eq!(witness(&store), signed);
        let text = render_metrics(&store);
        assert_eq!(
            line(&text, "logkeeper_witness_ahead_seconds").unwrap(),
            "logkeeper_witness_ahead_seconds 0"
        );
        assert_eq!(
            line(&text, "logkeeper_witness_stuck").unwrap(),
            "logkeeper_witness_stuck 0"
        );
        drop(store);

        // The clock is an hour behind the persisted last signed time.
        wall.store(signed - 3_600_000_000, Ordering::SeqCst);
        let store = SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock))
            .unwrap();
        assert!(store.witness_stuck());
        assert_eq!(store.witness_ahead_us(), 3_600_000_000);
        let text = render_metrics(&store);
        assert_eq!(
            line(&text, "logkeeper_witness_ahead_seconds").unwrap(),
            "logkeeper_witness_ahead_seconds 3600"
        );
        assert_eq!(
            line(&text, "logkeeper_witness_stuck").unwrap(),
            "logkeeper_witness_stuck 1"
        );
        // It keeps signing that last time.
        assert_eq!(witness(&store), signed);
        assert!(store.witness_stuck());

        // Five minutes ahead is within the step: not stuck.
        wall.store(signed - 300_000_000, Ordering::SeqCst);
        let text = render_metrics(&store);
        assert_eq!(
            line(&text, "logkeeper_witness_ahead_seconds").unwrap(),
            "logkeeper_witness_ahead_seconds 300"
        );
        assert_eq!(
            line(&text, "logkeeper_witness_stuck").unwrap(),
            "logkeeper_witness_stuck 0"
        );
    }
}
