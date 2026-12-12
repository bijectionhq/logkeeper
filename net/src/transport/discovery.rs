//! Explicit keeper addresses, and how a node dials them.
//!
//! Member networking is IPv6 only (R128): every address is checked by
//! `logkeeper_proto::member_address` before it is dialed, and an IPv4 or
//! IPv4-mapped address never is.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    io,
    net::{SocketAddr, SocketAddrV6},
    time::Duration,
};

use futures::{StreamExt, stream::FuturesUnordered};
use logkeeper_contract::{BoxFuture, KeeperId};
use logkeeper_proto::member_address;
use tokio::time::{Instant, sleep_until};

use crate::{
    certificate::{invalid, parse_node},
    client::TransportError,
};

const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// The port every keeper serves the kernel wire on.
pub const KEEPER_PORT: u16 = 5448;

/// Where a keeper listens. Discovery is not trusted: the answering
/// certificate must name the keeper asked for, whichever address answered.
pub trait Discovery: Send + Sync {
    /// Every `host:port` `keeper` serves at, at least one, tried in order:
    /// literal `[v6]:port` endpoints, or host names resolved to their IPv6
    /// addresses. An IPv4 address is never dialed.
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<Vec<String>>>;
}

/// A fixed keeper list, for tests and small deployments.
#[derive(Clone, Debug, Default)]
pub struct StaticDiscovery {
    keepers: HashMap<KeeperId, Vec<String>>,
}

impl StaticDiscovery {
    /// A keeper listed more than once is reachable at each of its
    /// addresses, in the order listed.
    pub fn new(keepers: impl IntoIterator<Item = (KeeperId, String)>) -> Self {
        let mut map: HashMap<KeeperId, Vec<String>> = HashMap::new();
        for (keeper, address) in keepers {
            let addresses = map.entry(keeper).or_default();
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        Self { keepers: map }
    }

    /// Parse `<uuid>@<host:port>[|<host:port>...],...`: each keeper once,
    /// with every address it serves at. A literal IPv4 or IPv4-mapped
    /// address is refused (`InvalidInput`, a
    /// `logkeeper_proto::MemberAddressError`).
    pub fn parse(list: &str) -> io::Result<Self> {
        let mut keepers = HashMap::new();
        for entry in list.split(',').filter(|entry| !entry.is_empty()) {
            let (id, addresses) = entry.split_once('@').ok_or_else(|| {
                invalid("keeper entries are <uuid>@<host:port>[|<host:port>...]")
            })?;
            let id = KeeperId(parse_node(id).map_err(io::Error::from)?.0);
            let addresses: Vec<String> = addresses.split('|').map(str::to_owned).collect();
            for address in &addresses {
                if let Ok(literal) = address.parse::<SocketAddr>() {
                    member_address(literal)
                        .map_err(|refusal| io::Error::new(io::ErrorKind::InvalidInput, refusal))?;
                }
            }
            if addresses.iter().any(String::is_empty)
                || (1..addresses.len()).any(|i| addresses[..i].contains(&addresses[i]))
                || keepers.insert(id, addresses).is_some()
            {
                return Err(invalid("empty or duplicate keeper entry"));
            }
        }
        Ok(Self { keepers })
    }
}

impl Discovery for StaticDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<Vec<String>>> {
        let addresses = self.keepers.get(&keeper).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "keeper not in the static list")
        });
        Box::pin(async move { addresses })
    }
}

/// Race complete connection attempts over a keeper's member addresses, in
/// the order given; known addresses can start while names resolve. An IPv4
/// or IPv4-mapped address, given or resolved, is refused and never dialed
/// (`TransportError::NotMember` when nothing else was tried). The next
/// attempt starts early when none remain in flight.
pub(super) async fn dial<T, F>(
    addresses: &[String],
    connect: impl Fn(SocketAddrV6) -> F,
) -> Result<T, TransportError>
where
    F: Future<Output = Result<T, TransportError>>,
{
    let mut ready = VecDeque::new();
    let mut names = FuturesUnordered::new();
    let mut seen = HashSet::new();
    let mut failure = TransportError::Unreachable;
    let mut admit = |address: SocketAddr,
                     ready: &mut VecDeque<SocketAddrV6>,
                     failure: &mut TransportError| {
        match member_address(address) {
            Ok(member) => {
                if seen.insert(member) {
                    ready.push_back(member);
                }
            }
            Err(refusal) => {
                if *failure == TransportError::Unreachable {
                    *failure = TransportError::NotMember(refusal);
                }
            }
        }
    };
    for address in addresses {
        if let Ok(socket) = address.parse() {
            admit(socket, &mut ready, &mut failure);
        } else {
            names.push(tokio::net::lookup_host(address.as_str()));
        }
    }

    let mut attempts = FuturesUnordered::new();
    let mut next_attempt = Instant::now();
    loop {
        if !ready.is_empty() && (attempts.is_empty() || Instant::now() >= next_attempt) {
            let address = ready.pop_front().expect("ready address");
            attempts.push(connect(address));
            next_attempt = Instant::now() + ATTEMPT_DELAY;
            continue;
        }
        let queued = !ready.is_empty();
        tokio::select! {
            Some(result) = attempts.next(), if !attempts.is_empty() => {
                match result {
                    Ok(opened) => return Ok(opened),
                    Err(TransportError::Unreachable) => {}
                    Err(error) => failure = error,
                }
            }
            Some(result) = names.next(), if !names.is_empty() => {
                if let Ok(found) = result {
                    for address in found {
                        admit(address, &mut ready, &mut failure);
                    }
                }
            }
            () = sleep_until(next_attempt), if queued => {}
            else => return Err(failure),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use logkeeper_proto::MemberAddressError;
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    #[test]
    fn a_static_list_keeps_every_address_of_a_keeper() {
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        let parsed =
            StaticDiscovery::parse(&format!("{id}@[fd00::1]:5448|[fd00::2]:5448")).unwrap();
        let keeper = KeeperId(uuid::Uuid::parse_str(id).unwrap().as_u128());
        assert_eq!(
            parsed.keepers[&keeper],
            vec!["[fd00::1]:5448".to_owned(), "[fd00::2]:5448".to_owned()]
        );
        assert!(StaticDiscovery::parse(&format!("{id}@a:1|a:1")).is_err());
        assert!(StaticDiscovery::parse(&format!("{id}@a:1|")).is_err());
        assert!(StaticDiscovery::parse(&format!("{id}@a:1,{id}@b:1")).is_err());
        let built = StaticDiscovery::new([
            (keeper, "a:1".to_owned()),
            (keeper, "b:1".to_owned()),
            (keeper, "a:1".to_owned()),
        ]);
        assert_eq!(
            built.keepers[&keeper],
            vec!["a:1".to_owned(), "b:1".to_owned()]
        );
    }

    /// R128: a static list naming a literal IPv4 or IPv4-mapped address is
    /// refused with the typed member-address error.
    #[test]
    fn a_static_list_refuses_ipv4_addresses() {
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        for (address, refusal) in [
            ("10.0.0.1:5448", MemberAddressError::Ipv4),
            ("[::ffff:10.0.0.1]:5448", MemberAddressError::Ipv4Mapped),
        ] {
            let error = StaticDiscovery::parse(&format!("{id}@[fd00::1]:5448|{address}"))
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(
                error
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<MemberAddressError>()),
                Some(&refusal)
            );
        }
    }

    async fn tcp(address: SocketAddrV6) -> Result<TcpStream, TransportError> {
        TcpStream::connect(address)
            .await
            .map_err(|_| TransportError::Unreachable)
    }

    /// A port of `::1` nothing listens on: bound, then released.
    async fn closed_port() -> SocketAddr {
        let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        address
    }

    /// The first address that accepts answers; a refusing one before it
    /// does not block it.
    #[tokio::test]
    async fn a_node_dials_a_keepers_ipv6_addresses_in_order() {
        let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
        let open = listener.local_addr().unwrap();
        let addresses = vec![closed_port().await.to_string(), open.to_string()];
        let socket = dial(&addresses, tcp).await.unwrap();
        assert_eq!(socket.peer_addr().unwrap(), open);
        let (_accepted, from) = listener.accept().await.unwrap();
        assert_eq!(from, socket.local_addr().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_attempt_and_an_identity_refusal_do_not_block_other_addresses() {
        let silent = "[::1]:1".parse::<SocketAddrV6>().unwrap();
        let other_keeper = "[::1]:2".parse::<SocketAddrV6>().unwrap();
        let requested_keeper = "[::1]:3".parse::<SocketAddrV6>().unwrap();
        let addresses = [silent, other_keeper, requested_keeper].map(|at| at.to_string());
        let started = Instant::now();
        let result = dial(&addresses, |address| async move {
            if address == silent {
                return std::future::pending().await;
            }
            if address == other_keeper {
                return Err(TransportError::Protocol("wrong keeper".into()));
            }
            tokio::time::sleep(ATTEMPT_DELAY).await;
            Ok(address)
        })
        .await
        .unwrap();
        assert_eq!(result, requested_keeper);
        // `silent` at 0, `other_keeper` at one delay (refused at once), the
        // requested keeper at two, answering one delay later.
        assert_eq!(started.elapsed(), ATTEMPT_DELAY * 3);
    }

    /// R128: an IPv4 or IPv4-mapped address is never dialed. Alone, the
    /// dial fails with the typed `NotMember` refusal; beside an IPv6
    /// address, only the IPv6 one is dialed.
    #[tokio::test]
    async fn an_ipv4_address_is_refused_and_never_dialed() {
        let never = |address: SocketAddrV6| -> std::future::Ready<Result<(), TransportError>> {
            panic!("dialed {address}")
        };
        for (address, refusal) in [
            ("10.0.0.1:5448", MemberAddressError::Ipv4),
            ("127.0.0.1:5448", MemberAddressError::Ipv4),
            ("[::ffff:10.0.0.1]:5448", MemberAddressError::Ipv4Mapped),
        ] {
            assert_eq!(
                dial(&[address.to_owned()], never).await,
                Err(TransportError::NotMember(refusal))
            );
        }

        let dialed = std::sync::Mutex::new(Vec::new());
        let addresses = ["10.0.0.1:5448".to_owned(), "[fd00::1]:5448".to_owned()];
        let result = dial(&addresses, |address| {
            dialed.lock().unwrap().push(address);
            async move { Ok::<_, TransportError>(address) }
        })
        .await;
        assert_eq!(result, Ok("[fd00::1]:5448".parse().unwrap()));
        assert_eq!(
            *dialed.lock().unwrap(),
            vec!["[fd00::1]:5448".parse::<SocketAddrV6>().unwrap()]
        );
    }

    /// With every address refusing or an empty set, no keeper is reachable.
    #[tokio::test]
    async fn a_dial_fails_when_no_address_accepts() {
        let refused = closed_port().await;
        assert_eq!(
            dial(&[refused.to_string()], tcp).await.unwrap_err(),
            TransportError::Unreachable
        );
        assert!(matches!(
            dial(&[], tcp).await,
            Err(TransportError::Unreachable)
        ));
    }
}
