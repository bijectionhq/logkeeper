//! The mutual-TLS implementation of the keeper transport.

use std::{collections::HashMap, io, sync::Arc, time::Duration};

use logkeeper_contract::{BoxFuture, Caller, IdentityId, KeeperId, NodeId};
use logkeeper_proto::kwire::{ALPN, Reply, Request};
use parking_lot::{Mutex, RwLock};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{TlsConnector, client::TlsStream, rustls::pki_types::ServerName};

use super::discovery::Discovery;
use crate::certificate::{NodeIdentity, named};
use crate::client::{Transport, TransportError};
use crate::kwire::{read_reply, write_request};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_PER_KEEPER: usize = 8;

type Channel = TlsStream<TcpStream>;

/// Kernel-wire calls from this node to any keeper. The certificate chain
/// is swappable in place (`Transport::renew`, SPEC P6).
pub fn connect(identity: NodeIdentity, discovery: Arc<dyn Discovery>) -> Arc<dyn Transport> {
    Arc::new(Client {
        tls: RwLock::new(ClientTls {
            connector: identity.connector().map_err(|error| error.to_string()),
            generation: 0,
        }),
        caller: identity.caller().clone(),
        discovery,
        idle: Mutex::new(HashMap::new()),
    })
}

/// The chain new connections present, and which renewal it came from.
struct ClientTls {
    /// A broken local certificate fails every call, not construction.
    connector: Result<TlsConnector, String>,
    /// Bumped by every renewal. A channel opened under an older
    /// generation finishes its call and is then closed, never pooled.
    generation: u64,
}

struct Client {
    tls: RwLock<ClientTls>,
    /// What every keeper derives from this node's certificate. Fixed for
    /// the process: `key` is every ballot's identity and `node` every
    /// ballot's node, so a renewal must name the same caller.
    caller: Caller,
    discovery: Arc<dyn Discovery>,
    idle: Mutex<HashMap<KeeperId, Vec<(u64, Channel)>>>,
}

impl Client {
    async fn open(&self, keeper: KeeperId) -> Result<(u64, Channel), TransportError> {
        let (connector, generation) = {
            let tls = self.tls.read();
            let connector = tls
                .connector
                .clone()
                .map_err(TransportError::Protocol)?;
            (connector, tls.generation)
        };
        let address = self
            .discovery
            .locate(keeper)
            .await
            .map_err(|_| TransportError::Unreachable)?;
        let channel = timeout(CONNECT_TIMEOUT, async {
            let socket = TcpStream::connect(address).await?;
            socket.set_nodelay(true)?;
            // The verifier checks the keeper's URI identity; SNI is unused.
            let name = ServerName::try_from("logkeeper").expect("valid placeholder name");
            connector.connect(name, socket).await
        })
        .await
        .map_err(|_| TransportError::TimedOut)?
        .map_err(|_| TransportError::Unreachable)?;
        let (_, session) = channel.get_ref();
        if session.alpn_protocol() != Some(ALPN) {
            return Err(TransportError::Protocol("keeper ALPN mismatch".into()));
        }
        let answered = session
            .peer_certificates()
            .and_then(|chain| chain.first())
            .and_then(|leaf| named(leaf).ok());
        match answered {
            Some(named) if named.node == keeper && named.is_keeper() => {
                Ok((generation, channel))
            }
            _ => Err(TransportError::Protocol(
                "the answering certificate names another keeper".into(),
            )),
        }
    }

    fn generation(&self) -> u64 {
        self.tls.read().generation
    }

    /// A pooled channel opened under the current chain. Channels of an
    /// older chain are dropped here, which closes them.
    fn take_idle(&self, keeper: KeeperId) -> Option<(u64, Channel)> {
        let current = self.generation();
        let mut idle = self.idle.lock();
        let channels = idle.get_mut(&keeper)?;
        while let Some((generation, channel)) = channels.pop() {
            if generation == current {
                return Some((generation, channel));
            }
        }
        None
    }

    /// Pools a channel after its call, unless a renewal superseded the
    /// chain it was opened with: that channel has drained and closes.
    fn put_idle(&self, keeper: KeeperId, generation: u64, channel: Channel) {
        if generation != self.generation() {
            return;
        }
        let mut idle = self.idle.lock();
        let channels = idle.entry(keeper).or_default();
        if channels.len() < IDLE_PER_KEEPER {
            channels.push((generation, channel));
        }
    }

    /// SPEC P6: install a renewed chain over the same key. Calls in flight
    /// finish on their connections, which then close; every connection
    /// opened afterwards presents the new chain. Active segments and
    /// sessions are untouched, because the caller keepers derive (key
    /// digest, node, scope) is the same.
    fn renew_identity(&self, identity: NodeIdentity) -> io::Result<()> {
        let renewed = identity.caller();
        if renewed.key != self.caller.key {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a renewal keeps the key: the key digest is every ballot's identity",
            ));
        }
        if *renewed != self.caller {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a renewal names the same node, cell and pool",
            ));
        }
        // Build before swapping: a bad chain leaves the current one in use.
        let connector = identity.connector()?;
        {
            let mut tls = self.tls.write();
            tls.connector = Ok(connector);
            tls.generation = tls.generation.wrapping_add(1);
        }
        // Idle channels of the old chain close now.
        self.idle.lock().clear();
        Ok(())
    }

    async fn exchange(channel: &mut Channel, request: &Request) -> io::Result<Reply> {
        write_request(channel, request).await?;
        read_reply(channel).await
    }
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

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            // A pooled connection may have been closed by the keeper; retry
            // once on a fresh one. Kernel requests are safe to repeat.
            if let Some((generation, mut channel)) = self.take_idle(keeper)
                && let Ok(Ok(reply)) =
                    timeout(CALL_TIMEOUT, Self::exchange(&mut channel, &request)).await
                {
                    self.put_idle(keeper, generation, channel);
                    return Ok(reply);
                }
            let (generation, mut channel) = self.open(keeper).await?;
            match timeout(CALL_TIMEOUT, Self::exchange(&mut channel, &request)).await {
                Err(_) => Err(TransportError::TimedOut),
                Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                    Err(TransportError::Protocol(error.to_string()))
                }
                Ok(Err(_)) => Err(TransportError::Unreachable),
                Ok(Ok(reply)) => {
                    self.put_idle(keeper, generation, channel);
                    Ok(reply)
                }
            }
        })
    }
}
