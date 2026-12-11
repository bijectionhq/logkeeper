//! SPEC §7.4: a connection lives no longer than its peer's certificate path.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use logkeeper_contract::{Caller, CellId, KeeperId, PoolId};
use logkeeper_proto::{SegReply, SegRequest};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, SanType, date_time_ymd,
};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle, time::timeout};
use tokio_rustls::rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer},
};
use webpki::KeyUsage;

use super::identity_tests::{Files, ca, ca_pem, keeper, now_ms};
use super::peer::PeerExpiry;
use super::{KeeperAcceptor, StaticDiscovery, connect, serve_connection};
use crate::certificate::{NodeIdentity, validity};
use crate::{SegmentService, Transport, TransportError};

/// Far past any test: 2096.
const FAR_MS: u64 = 4_000_000_000_000;

fn named(params: &mut CertificateParams, name: &str) {
    let mut subject = DistinguishedName::new();
    subject.push(DnType::CommonName, name);
    params.distinguished_name = subject;
}

fn authority(name: &str, not_after: (i32, u8, u8)) -> CertificateParams {
    let mut params = CertificateParams::default();
    named(&mut params, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.not_after = date_time_ymd(not_after.0, not_after.1, not_after.2);
    params
}

/// A certificate for `key` naming node `id` of cell `c` in `pool`, ending at
/// `not_after_ms` (whole seconds).
fn leaf(
    issuer: &Issuer<'_, KeyPair>,
    key: &KeyPair,
    id: u128,
    pool: &str,
    not_after_ms: u64,
) -> Certificate {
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
    params.not_before = date_time_ymd(2020, 1, 1);
    params.not_after = date_time_ymd(1970, 1, 1) + Duration::from_millis(not_after_ms);
    params.signed_by(key, issuer).unwrap()
}

fn identity(
    issuer: &Issuer<'_, KeyPair>,
    roots: &RootCertStore,
    key: &KeyPair,
    id: u128,
    pool: &str,
    not_after_ms: u64,
) -> NodeIdentity {
    NodeIdentity::new(
        vec![leaf(issuer, key, id, pool, not_after_ms).der().clone()],
        PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        roots.clone(),
    )
    .unwrap()
}

/// A certificate end a few seconds ahead, at a whole second.
fn soon_ms() -> u64 {
    (now_ms() / 1_000 + 3) * 1_000
}

#[test]
fn a_connection_lives_by_the_earliest_end_on_its_verified_path() {
    let root_key = KeyPair::generate().unwrap();
    let root_params = authority("root", (4096, 1, 1));
    let root = root_params.self_signed(&root_key).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(root.der().clone()).unwrap();
    let root = Issuer::new(root_params, root_key);

    let middle_key = KeyPair::generate().unwrap();
    let middle_params = authority("intermediate", (2060, 1, 1));
    let middle = middle_params
        .signed_by(&middle_key, &root)
        .unwrap()
        .der()
        .clone();
    let middle_issuer = Issuer::new(middle_params, middle_key);
    let middle_end = validity(&middle).unwrap().not_after_ms;

    let key = KeyPair::generate().unwrap();
    let lasting = leaf(&middle_issuer, &key, 7, "p", FAR_MS).der().clone();
    let now = now_ms();
    let verified = |chain: &[CertificateDer<'_>], at| {
        PeerExpiry::verified(&roots, chain, KeyUsage::client_auth(), at)
    };

    // The intermediate ends first: it bounds the connection.
    let expiry = verified(&[lasting.clone(), middle.clone()], now).unwrap();
    assert_eq!(expiry.valid_through_ms(), middle_end);
    assert!(expiry.valid_through_ms() < validity(&lasting).unwrap().not_after_ms);

    // A certificate presented off the path does not count, even expired.
    let stale_key = KeyPair::generate().unwrap();
    let mut stale_params = authority("stale", (2020, 1, 8));
    stale_params.not_before = date_time_ymd(2020, 1, 1);
    let stale = stale_params.self_signed(&stale_key).unwrap().der().clone();
    let expiry = verified(&[lasting.clone(), stale, middle.clone()], now).unwrap();
    assert_eq!(expiry.valid_through_ms(), middle_end);

    // A leaf ending before its issuer bounds it instead.
    let short_end = 2_000_000_000_000;
    let short = leaf(&middle_issuer, &key, 7, "p", short_end).der().clone();
    let expiry = verified(&[short, middle.clone()], now).unwrap();
    assert_eq!(expiry.valid_through_ms(), short_end);

    // Past the path's end, or without the intermediate, nothing verifies.
    assert!(verified(&[lasting.clone(), middle], middle_end + 1_000).is_err());
    assert!(verified(&[lasting], now).is_err());
    assert!(verified(&[], now).is_err());
}

#[test]
fn a_peer_is_authenticated_through_its_end_inclusive() {
    let expiry = PeerExpiry::through(10_000);
    assert!(expiry.contains(10_000));
    assert!(!expiry.contains(10_001));
    assert_eq!(expiry.remaining(9_000), Some(Duration::from_millis(1_001)));
    assert_eq!(expiry.remaining(10_000), Some(Duration::from_millis(1)));
    assert_eq!(expiry.remaining(10_001), None);
    // A far end never overflows.
    assert!(PeerExpiry::through(u64::MAX).remaining(0).is_some());
}

/// Answers every request `Created`.
struct Answering;

impl SegmentService for Answering {
    fn step(&self, _: &Caller, _: SegRequest) -> io::Result<SegReply> {
        Ok(SegReply::Created)
    }
}

/// How a keeper connection ended: the error kind (`None` when it closed
/// cleanly) and the wall time.
type Ended = (Option<io::ErrorKind>, u64);

/// A keeper on `listener` taking its acceptor per connection, as the
/// keeper's accept loop does. It counts sockets and reports each end.
fn serve(
    listener: TcpListener,
    acceptor: impl Fn() -> KeeperAcceptor + Send + 'static,
    sockets: Arc<AtomicUsize>,
    ended: mpsc::UnboundedSender<Ended>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            sockets.fetch_add(1, Ordering::SeqCst);
            let (acceptor, ended) = (acceptor(), ended.clone());
            tokio::spawn(async move {
                let cell = CellId::new("c").unwrap();
                let result = serve_connection(
                    socket,
                    acceptor,
                    &cell,
                    Arc::new(Answering),
                    &crate::TransportBudget::from_mib(64).unwrap(),
                )
                .await;
                let _ = ended.send((result.err().map(|error| error.kind()), now_ms()));
            });
        }
    })
}

async fn witness(
    transport: &Arc<dyn Transport>,
    keeper: KeeperId,
) -> Result<SegReply, TransportError> {
    let request = SegRequest::Witness {
        cell: CellId::new("c").unwrap(),
        nonce: [1; 32],
    };
    timeout(
        Duration::from_secs(5),
        crate::call(transport.as_ref(), keeper, &request),
    )
    .await
    .unwrap()
}

/// SPEC §7.4, the keeper's side: at the end of a node's certificate the
/// keeper ends its connection and refuses it a new one. A node whose
/// certificate lasts keeps its connection. Renewed for the same key, the
/// node reconnects under the same identity.
#[tokio::test]
async fn a_node_is_disconnected_at_its_certificates_end_and_reconnects_with_its_renewal() {
    let (issuer, roots) = ca();
    let id = KeeperId(1);
    let acceptor = keeper(&issuer, &roots, 1, PoolId::KEEPERS)
        .acceptor()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let discovery = Arc::new(StaticDiscovery::new([(
        id,
        listener.local_addr().unwrap().to_string(),
    )]));
    let sockets = Arc::new(AtomicUsize::new(0));
    let (ends, mut ended) = mpsc::unbounded_channel();
    let server = serve(
        listener,
        move || acceptor.clone(),
        Arc::clone(&sockets),
        ends,
    );

    let key = KeyPair::generate().unwrap();
    let not_after_ms = soon_ms();
    let expiring = connect(
        identity(&issuer, &roots, &key, 7, "p", not_after_ms),
        discovery.clone(),
    );
    let lasting = connect(keeper(&issuer, &roots, 8, "p"), discovery);
    assert_eq!(witness(&expiring, id).await, Ok(SegReply::Created));
    assert_eq!(witness(&lasting, id).await, Ok(SegReply::Created));
    assert_eq!(sockets.load(Ordering::SeqCst), 2);

    // The keeper ends the expiring node's connection at its certificate's
    // end, on its timer, and says why.
    let (kind, at) = timeout(Duration::from_secs(10), ended.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kind, Some(io::ErrorKind::PermissionDenied));
    assert!(at > not_after_ms, "not before the certificate's end");
    assert!(
        at < not_after_ms + 2_000,
        "at the certificate's end, not later"
    );

    // A peer certificate valid for longer keeps its connection.
    assert_eq!(witness(&lasting, id).await, Ok(SegReply::Created));
    assert_eq!(sockets.load(Ordering::SeqCst), 2);
    assert!(ended.try_recv().is_err());

    // Expired, the node is refused: it presents no certificate.
    assert!(witness(&expiring, id).await.is_err());

    // Renewed for the same key, it reconnects under the same identity.
    let before = (expiring.identity_id(), expiring.node_id());
    expiring
        .renew(identity(&issuer, &roots, &key, 7, "p", FAR_MS))
        .unwrap();
    assert_eq!((expiring.identity_id(), expiring.node_id()), before);
    assert_eq!(witness(&expiring, id).await, Ok(SegReply::Created));
    assert_eq!(witness(&lasting, id).await, Ok(SegReply::Created));
    server.abort();
}

/// SPEC §7.4, the node's side: the keeper renews in place, and its
/// established connection carries on under the old certificate. At that
/// certificate's end the node leaves the connection, and its next call
/// dials the keeper's renewal.
#[tokio::test]
async fn a_node_leaves_a_keepers_connection_at_the_keepers_certificate_end_and_dials_its_renewal() {
    let (issuer, ca, roots) = ca_pem();
    let id = KeeperId(1);
    let key = KeyPair::generate().unwrap();
    let not_after_ms = soon_ms();
    let files = Files::new(
        &ca,
        &leaf(&issuer, &key, 1, PoolId::KEEPERS, not_after_ms).pem(),
        &key,
    );
    let reloading = Arc::new(files.load());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let discovery = Arc::new(StaticDiscovery::new([(
        id,
        listener.local_addr().unwrap().to_string(),
    )]));
    let sockets = Arc::new(AtomicUsize::new(0));
    let (ends, mut ended) = mpsc::unbounded_channel();
    let server = serve(
        listener,
        {
            let reloading = Arc::clone(&reloading);
            move || reloading.acceptor().unwrap()
        },
        Arc::clone(&sockets),
        ends,
    );

    let node = connect(keeper(&issuer, &roots, 7, "p"), discovery);
    assert_eq!(witness(&node, id).await, Ok(SegReply::Created));

    // The keeper renews for the same key; the connection carries on.
    files.write(&leaf(&issuer, &key, 1, PoolId::KEEPERS, FAR_MS).pem(), &key);
    assert!(reloading.reload().unwrap());
    assert_eq!(witness(&node, id).await, Ok(SegReply::Created));
    assert_eq!(sockets.load(Ordering::SeqCst), 1);

    // At the old certificate's end the node leaves the connection: nothing
    // is in flight, so it closes, and cleanly.
    let (kind, at) = timeout(Duration::from_secs(10), ended.recv())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        kind,
        Some(io::ErrorKind::PermissionDenied),
        "the node left it; the keeper did not cut it"
    );
    assert!(at > not_after_ms, "not before the keeper certificate's end");
    assert!(
        at < not_after_ms + 2_000,
        "at the keeper certificate's end, not later"
    );

    // The next call dials the renewal.
    assert_eq!(witness(&node, id).await, Ok(SegReply::Created));
    assert_eq!(sockets.load(Ordering::SeqCst), 2);
    server.abort();
}

/// The storage domain SAN a test certificate of `pool` names: one for a data
/// pool, none for a reserved pool (R88).
fn default_domain(pool: &str) -> Option<String> {
    (pool != "keepers" && pool != "control").then(|| "urn:logkeeper:domain:domain".to_owned())
}
