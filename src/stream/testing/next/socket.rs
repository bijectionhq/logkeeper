//! Mutually authenticated loopback connections carrying canonical kernel frames.

use std::{collections::HashMap, io, net::SocketAddr, sync::Arc, time::Duration};

use journal_contract::BoxFuture;
use journal_history::{KeeperId, kernel::IdentityId};
use parking_lot::RwLock;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, ServerConfig,
        crypto::ring,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
        server::WebPkiClientVerifier,
        version::TLS13,
    },
};
use tokio_util::sync::CancellationToken;
use x509_parser::parse_x509_certificate;

use crate::stream::{
    keeper::kernel::IdentityClass,
    kwire::{ALPN, Refusal, Reply, Request, Transport, TransportError, codec},
    proposer::driver::RPC_TIMEOUT,
    testing::pki::kernel_keeper_name,
    transport::{Credentials, client_identity, identity_id, journal_url_entries, keeper_id, leaf},
};

/// Open the named loopback endpoints advertised by a test cluster.
pub fn connect_loopback(
    url: &str,
    credentials: &Credentials,
) -> io::Result<(Arc<dyn Transport>, Vec<KeeperId>)> {
    let entries = journal_url_entries(url)?;
    let routes: Routes = Arc::default();
    let mut keepers = Vec::with_capacity(entries.len());
    for (keeper, address) in entries {
        let address: SocketAddr = address.parse().map_err(io::Error::other)?;
        if !address.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "fixture endpoint is outside loopback",
            ));
        }
        routes.write().insert(keeper, address);
        keepers.push(keeper);
    }
    Ok((Arc::new(Client::open(credentials, routes)?), keepers))
}

pub(super) type Routes = Arc<RwLock<HashMap<KeeperId, SocketAddr>>>;
pub(super) type Roles = Arc<HashMap<String, IdentityClass>>;
pub(super) type Endpoint = Arc<
    dyn Fn(IdentityId, IdentityClass, Request) -> BoxFuture<'static, Result<Reply, TransportError>>
        + Send
        + Sync,
>;

pub(super) struct Client {
    tls: TlsConnector,
    identity: IdentityId,
    routes: Routes,
}

impl Client {
    pub(super) fn open(credentials: &Credentials, routes: Routes) -> io::Result<Self> {
        let chain = certificates(credentials)?;
        let identity = identity_id(&client_identity(leaf(Some(&chain))?)?);
        let mut config = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_protocol_versions(&[&TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(credentials.root_store()?)
            .with_client_auth_cert(chain, credentials.key()?)
            .map_err(io::Error::other)?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        Ok(Self {
            tls: TlsConnector::from(Arc::new(config)),
            identity,
            routes,
        })
    }

    async fn exchange(&self, keeper: KeeperId, request: Request) -> Result<Reply, TransportError> {
        let address = self
            .routes
            .read()
            .get(&keeper)
            .copied()
            .ok_or(TransportError::Unreachable)?;
        let tcp = TcpStream::connect(address)
            .await
            .map_err(|_| TransportError::Unreachable)?;
        tcp.set_nodelay(true).map_err(protocol)?;
        let name = ServerName::try_from(kernel_keeper_name(keeper))
            .map_err(|error| TransportError::Protocol(error.to_string()))?;
        let mut connection = self.tls.connect(name, tcp).await.map_err(protocol)?;
        let session = connection.get_ref().1;
        let peer = leaf(session.peer_certificates()).map_err(protocol)?;
        if session.alpn_protocol() != Some(ALPN) || keeper_id(peer).map_err(protocol)? != keeper {
            return Err(TransportError::Protocol(
                "kernel endpoint identity mismatch".to_owned(),
            ));
        }
        codec::write_request(&mut connection, &request)
            .await
            .map_err(protocol)?;
        codec::read_reply(&mut connection).await.map_err(protocol)
    }
}

impl Transport for Client {
    fn identity_id(&self) -> IdentityId {
        self.identity
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let wait = match &request {
                Request::Read { wait_ms, .. } => Duration::from_millis(u64::from(*wait_ms)),
                _ => Duration::ZERO,
            };
            tokio::time::timeout(RPC_TIMEOUT + wait, self.exchange(keeper, request))
                .await
                .unwrap_or(Err(TransportError::TimedOut))
        })
    }
}

pub(super) fn acceptor(
    keeper: KeeperId,
    credentials: &Credentials,
) -> io::Result<(TlsAcceptor, Vec<u8>)> {
    let chain = certificates(credentials)?;
    let certificate = leaf(Some(&chain))?;
    if keeper_id(certificate)? != keeper {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "TLS certificate names another keeper",
        ));
    }
    let (_, parsed) = parse_x509_certificate(certificate.as_ref()).map_err(io::Error::other)?;
    let public_key = parsed.public_key().subject_public_key.data.to_vec();
    let provider = Arc::new(ring::default_provider());
    let clients = WebPkiClientVerifier::builder_with_provider(
        Arc::new(credentials.root_store()?),
        provider.clone(),
    )
    .build()
    .map_err(io::Error::other)?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(io::Error::other)?
        .with_client_cert_verifier(clients)
        .with_single_cert(chain, credentials.key()?)
        .map_err(io::Error::other)?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.send_tls13_tickets = 0;
    Ok((TlsAcceptor::from(Arc::new(config)), public_key))
}

pub(super) async fn serve(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    roles: Roles,
    endpoint: Endpoint,
    stop: CancellationToken,
) -> io::Result<()> {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Ok(()),
            _ = connections.join_next(), if !connections.is_empty() => {},
            connected = listener.accept() => {
                let (tcp, _) = connected?;
                connections.spawn(respond(tcp, acceptor.clone(), roles.clone(), endpoint.clone()));
            }
        }
    }
}

async fn respond(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    roles: Roles,
    endpoint: Endpoint,
) -> io::Result<()> {
    tcp.set_nodelay(true)?;
    let mut connection = tokio::time::timeout(RPC_TIMEOUT, acceptor.accept(tcp)).await??;
    let tls = connection.get_ref().1;
    if tls.alpn_protocol() != Some(ALPN) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected kernel protocol",
        ));
    }
    let identity = client_identity(leaf(tls.peer_certificates())?)?;
    let request = tokio::time::timeout(RPC_TIMEOUT, codec::read_request(&mut connection)).await??;
    let reply = match roles.get(identity.as_str()) {
        Some(class) => endpoint(identity_id(&identity), *class, request)
            .await
            .map_err(|error| io::Error::other(format!("{error:?}")))?,
        None => Reply::Refused(Refusal::Unauthorized),
    };
    codec::write_reply(&mut connection, &reply).await
}

fn certificates(credentials: &Credentials) -> io::Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_file_iter(&credentials.certificate)
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)
}

fn protocol(error: io::Error) -> TransportError {
    TransportError::Protocol(error.to_string())
}
