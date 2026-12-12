//! The mutual-TLS implementation of the keeper transport.

use std::{io, net::SocketAddrV6, pin::pin, sync::Arc, time::Duration};

use bytes::Bytes;
use logkeeper_contract::{BoxFuture, Caller, IdentityId, KeeperId, NodeId};
use tokio::{
    net::TcpStream,
    sync::watch,
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{RootCertStore, pki_types::ServerName},
};
use webpki::KeyUsage;

use super::{
    discovery::{Discovery, dial},
    peer::PeerExpiry,
    pool::{Lease, Pools},
};
use crate::certificate::{NodeIdentity, named};
use crate::client::{ConnectionFailure, Transport, TransportError};
use crate::kwire::{ALPN, HEADER_LIMIT, SEGMENT_URI, body_len, receive_body, send_body};
use crate::lifetime::wall_ms;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(30);

type Channel = TlsStream<TcpStream>;

/// An open keeper connection: its request handle, its driver, and how long
/// the keeper that answered stays authenticated.
type Opened = (
    h2::client::SendRequest<Bytes>,
    h2::client::Connection<Channel>,
    PeerExpiry,
);

/// Kernel-wire calls from this node to any keeper. The certificate chain
/// is swappable in place (`Transport::renew`, SPEC P6).
///
/// A connection serves calls while the keeper's certificate path is valid
/// (SPEC §7.4). At its end the node sends no new call on it: calls in flight
/// get their replies, and the next call dials again and meets the keeper's
/// renewal.
pub fn connect(identity: NodeIdentity, discovery: Arc<dyn Discovery>) -> Arc<dyn Transport> {
    Arc::new(Client {
        tls: watch::Sender::new(ClientTls {
            connector: identity.connector().map_err(|error| error.to_string()),
            roots: Arc::clone(&identity.roots),
            generation: 0,
        }),
        caller: identity.caller().clone(),
        discovery,
        pools: Arc::default(),
    })
}

#[derive(Clone)]
struct ClientTls {
    connector: Result<TlsConnector, String>,
    /// The trust anchors the connector verifies keepers under.
    roots: Arc<RootCertStore>,
    generation: u64,
}

struct Client {
    tls: watch::Sender<ClientTls>,
    caller: Caller,
    discovery: Arc<dyn Discovery>,
    pools: Arc<Pools>,
}

impl Client {
    async fn open(&self, keeper: KeeperId, tls: ClientTls) -> Result<Opened, TransportError> {
        let connector = tls
            .connector
            .as_ref()
            .map_err(|error| TransportError::Protocol(error.clone()))?;
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let addresses = timeout_at(deadline, self.discovery.locate(keeper))
            .await
            .map_err(|_| TransportError::TimedOut)?
            .map_err(|_| TransportError::Unreachable {
                attempted: Vec::new(),
            })?;
        dial(&addresses, deadline, |address| {
            self.open_address(keeper, address, connector, &tls.roots)
        })
        .await
    }

    async fn open_address(
        &self,
        keeper: KeeperId,
        address: SocketAddrV6,
        connector: &TlsConnector,
        roots: &RootCertStore,
    ) -> Result<Opened, ConnectionFailure> {
        let socket = TcpStream::connect(address)
            .await
            .map_err(|error| ConnectionFailure::Io(error.kind()))?;
        socket
            .set_nodelay(true)
            .map_err(|error| ConnectionFailure::Io(error.kind()))?;
        // The verifier checks the keeper URI identity, never an address or IP
        // SAN (R128: every dialed address is IPv6).
        let name = ServerName::try_from("logkeeper").expect("valid placeholder name");
        let channel = connector
            .connect(name, socket)
            .await
            .map_err(|error| ConnectionFailure::Io(error.kind()))?;
        let (_, session) = channel.get_ref();
        if session.alpn_protocol() != Some(ALPN) {
            return Err(ConnectionFailure::Protocol("keeper ALPN mismatch".into()));
        }
        let chain = session.peer_certificates().unwrap_or_default();
        let answered = chain.first().and_then(|leaf| named(leaf).ok());
        if !answered.is_some_and(|named| {
            named.node.0 == keeper.0
                && named.is_keeper()
                && named.caller.scope.cell == self.caller.scope.cell
        }) {
            return Err(ConnectionFailure::Protocol(
                "the answering certificate names another keeper or cell".into(),
            ));
        }
        let peer = PeerExpiry::verified(roots, chain, KeyUsage::server_auth(), wall_ms())
            .map_err(|error| ConnectionFailure::Protocol(error.to_string()))?;
        let (sender, connection) = h2::client::Builder::new()
            .enable_push(false)
            .max_header_list_size(HEADER_LIMIT)
            .handshake(channel)
            .await
            .map_err(|error| ConnectionFailure::Http2(error.to_string()))?;
        Ok((sender, connection, peer))
    }

    async fn channel(&self, keeper: KeeperId, len: usize) -> Result<Lease, TransportError> {
        let pool = self.pools.get(keeper);
        let generation = self.tls.borrow().generation;
        let opening = match pool.select(generation, wall_ms(), len) {
            Some((lease, false)) => return Ok(lease),
            Some((lease, true)) => match pool.opening.try_lock() {
                Ok(opening) => opening,
                Err(_) => return Ok(lease),
            },
            None => pool.opening.lock().await,
        };

        // Take the certificate snapshot after acquiring the dial gate.
        let mut renewals = self.tls.subscribe();
        let tls = renewals.borrow_and_update().clone();
        let generation = tls.generation;
        let fallback = match pool.select(generation, wall_ms(), len) {
            Some((lease, false)) => return Ok(lease),
            Some((lease, true)) => Some(lease),
            None => None,
        };
        let (sender, connection, peer) = match (self.open(keeper, tls).await, fallback) {
            (Ok(channel), _) => channel,
            (Err(_), Some(lease)) => return Ok(lease),
            (Err(error), None) => return Err(error),
        };
        let lease = pool.install(generation, peer, sender, wall_ms(), len);
        let weak = Arc::downgrade(&lease.session);
        let driver_pool = self.pools.get(keeper);
        drop(opening);
        tokio::spawn(async move {
            let mut connection = pin!(connection);
            // The connection retires when this node renews its certificate,
            // or when the keeper's certificate path ends (SPEC §7.4).
            let retired = async {
                tokio::select! {
                    _ = renewals.changed() => {}
                    () = peer.expired() => {}
                }
            };
            tokio::select! {
                _ = &mut connection => {}
                () = retired => {
                    // No new call takes it. A lease keeps the sender alive
                    // until its call drains, then the connection closes.
                    driver_pool.remove(&weak);
                    let _ = connection.await;
                }
            }
            driver_pool.remove(&weak);
        });
        Ok(lease)
    }

    fn renew_identity(&self, identity: NodeIdentity) -> io::Result<()> {
        if *identity.caller() != self.caller {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a renewal keeps the key and names the same node, cell and pool",
            ));
        }
        let connector = identity.connector()?;
        self.tls.send_modify(|tls| {
            tls.connector = Ok(connector);
            tls.roots = Arc::clone(&identity.roots);
            tls.generation = tls.generation.wrapping_add(1);
        });
        Ok(())
    }

    async fn call_segment(&self, keeper: KeeperId, body: Bytes) -> Result<Bytes, TransportError> {
        let lease = self.channel(keeper, body.len()).await?;
        match exchange(&lease, body.clone()).await {
            Err(error) if error.connection_lost() => {
                self.pools
                    .get(keeper)
                    .remove(&Arc::downgrade(&lease.session));
                drop(lease);
                let lease = self.channel(keeper, body.len()).await?;
                exchange(&lease, body).await.map_err(StreamError::transport)
            }
            result => result.map_err(StreamError::transport),
        }
    }
}

enum StreamError {
    H2(h2::Error),
    Protocol(io::Error),
}

impl StreamError {
    fn h2(&self) -> Option<&h2::Error> {
        match self {
            Self::H2(error) => Some(error),
            Self::Protocol(error) => error.get_ref()?.downcast_ref(),
        }
    }

    fn connection_lost(&self) -> bool {
        self.h2()
            .is_some_and(|error| error.is_io() || error.is_go_away())
    }

    fn transport(self) -> TransportError {
        if self.h2().is_some() {
            return TransportError::Unreachable {
                attempted: Vec::new(),
            };
        }
        match self {
            Self::Protocol(error) => TransportError::Protocol(error.to_string()),
            Self::H2(_) => unreachable!("HTTP/2 errors were handled above"),
        }
    }
}

async fn exchange(lease: &Lease, body: Bytes) -> Result<Bytes, StreamError> {
    let len = u32::try_from(body.len())
        .map_err(|_| StreamError::Protocol(crate::kwire::invalid("invalid keeper request size")))?;
    let request = http::Request::post(SEGMENT_URI)
        .header(http::header::CONTENT_LENGTH, len)
        .body(())
        .expect("static keeper request headers");
    let mut sender = lease
        .session
        .sender
        .clone()
        .ready()
        .await
        .map_err(StreamError::H2)?;
    let (response, mut send) = sender
        .send_request(request, body.is_empty())
        .map_err(StreamError::H2)?;
    if let Err(error) = send_body(&mut send, body).await {
        drop(send);
        return Err(StreamError::H2(response.await.err().unwrap_or(error)));
    }
    let response = response.await.map_err(StreamError::H2)?;
    if response.status() != http::StatusCode::OK {
        return Err(StreamError::Protocol(crate::kwire::invalid(
            "invalid keeper response status",
        )));
    }
    let len = body_len(response.headers()).map_err(StreamError::Protocol)?;
    let body = receive_body(response.into_body(), len)
        .await
        .map_err(StreamError::Protocol)?;
    Ok(body.into())
}

impl Transport for Client {
    fn identity_id(&self) -> IdentityId {
        self.caller.key
    }

    fn node_id(&self) -> NodeId {
        self.caller.node
    }

    fn renew(&self, identity: NodeIdentity) -> io::Result<()> {
        self.renew_identity(identity)
    }

    fn call(&self, keeper: KeeperId, body: Bytes) -> BoxFuture<'_, Result<Bytes, TransportError>> {
        Box::pin(async move {
            timeout(CALL_TIMEOUT, self.call_segment(keeper, body))
                .await
                .map_err(|_| TransportError::TimedOut)?
        })
    }
}
