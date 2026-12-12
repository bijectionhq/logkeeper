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
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::{
    certificate::{invalid, parse_node},
    client::{ConnectionFailure, TransportError},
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
/// or IPv4-mapped address is refused before dialing. When no endpoint
/// answers, report every attempt. An admission refusal is returned only
/// if no attempt started. The next attempt starts early when none remain
/// in flight.
pub(super) async fn dial<T, F>(
    addresses: &[String],
    deadline: Instant,
    connect: impl Fn(SocketAddrV6) -> F,
) -> Result<T, TransportError>
where
    F: Future<Output = Result<T, ConnectionFailure>>,
{
    let mut refusal = None;
    let mut attempted = Vec::new();
    let result = timeout_at(deadline, async {
        let mut ready = VecDeque::new();
        let mut names = FuturesUnordered::new();
        let mut seen = HashSet::new();
        let mut admit =
            |address: SocketAddr, ready: &mut VecDeque<SocketAddrV6>| match member_address(address)
            {
                Ok(member) => {
                    if seen.insert(member) {
                        ready.push_back(member);
                    }
                }
                Err(error) => {
                    refusal.get_or_insert(error);
                }
            };
        for address in addresses {
            if let Ok(socket) = address.parse() {
                admit(socket, &mut ready);
            } else {
                names.push(tokio::net::lookup_host(address.as_str()));
            }
        }

        let mut attempts = FuturesUnordered::new();
        let mut next_attempt = Instant::now();
        loop {
            if !ready.is_empty() && (attempts.is_empty() || Instant::now() >= next_attempt) {
                let address = ready.pop_front().expect("ready address");
                let index = attempted.len();
                attempted.push((address, None));
                let attempt = connect(address);
                attempts.push(async move { (index, attempt.await) });
                next_attempt = Instant::now() + ATTEMPT_DELAY;
                continue;
            }
            let queued = !ready.is_empty();
            tokio::select! {
                Some((index, result)) = attempts.next(), if !attempts.is_empty() => {
                    match result {
                        Ok(opened) => return Some(opened),
                        Err(error) => attempted[index].1 = Some(error),
                    }
                }
                Some(result) = names.next(), if !names.is_empty() => {
                    if let Ok(found) = result {
                        for address in found {
                            admit(address, &mut ready);
                        }
                    }
                }
                () = sleep_until(next_attempt), if queued => {}
                else => return None,
            }
        }
    })
    .await;

    match result {
        Ok(Some(opened)) => Ok(opened),
        _ if !attempted.is_empty() => Err(TransportError::Unreachable {
            attempted: attempted
                .into_iter()
                .map(|(address, outcome)| (address, outcome.unwrap_or(ConnectionFailure::TimedOut)))
                .collect(),
        }),
        Err(_) => Err(TransportError::TimedOut),
        Ok(None) => Err(refusal.map_or(
            TransportError::Unreachable {
                attempted: Vec::new(),
            },
            TransportError::NotMember,
        )),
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

    const DIAL_BUDGET: Duration = Duration::from_secs(5);

    async fn tcp(address: SocketAddrV6) -> Result<TcpStream, ConnectionFailure> {
        TcpStream::connect(address)
            .await
            .map_err(|error| ConnectionFailure::Io(error.kind()))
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
        let socket = dial(&addresses, Instant::now() + DIAL_BUDGET, tcp)
            .await
            .unwrap();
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
        let result = dial(&addresses, started + DIAL_BUDGET, |address| async move {
            if address == silent {
                return std::future::pending().await;
            }
            if address == other_keeper {
                return Err(ConnectionFailure::Protocol("wrong keeper".into()));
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
        let never = |address: SocketAddrV6| -> std::future::Ready<Result<(), ConnectionFailure>> {
            panic!("dialed {address}")
        };
        for (address, refusal) in [
            ("10.0.0.1:5448", MemberAddressError::Ipv4),
            ("127.0.0.1:5448", MemberAddressError::Ipv4),
            ("[::ffff:10.0.0.1]:5448", MemberAddressError::Ipv4Mapped),
        ] {
            assert_eq!(
                dial(&[address.to_owned()], Instant::now() + DIAL_BUDGET, never).await,
                Err(TransportError::NotMember(refusal))
            );
        }

        let dialed = std::sync::Mutex::new(Vec::new());
        let addresses = ["10.0.0.1:5448".to_owned(), "[fd00::1]:5448".to_owned()];
        let result = dial(&addresses, Instant::now() + DIAL_BUDGET, |address| {
            dialed.lock().unwrap().push(address);
            async move { Ok(address) }
        })
        .await;
        assert_eq!(result, Ok("[fd00::1]:5448".parse().unwrap()));
        assert_eq!(
            *dialed.lock().unwrap(),
            vec!["[fd00::1]:5448".parse::<SocketAddrV6>().unwrap()]
        );
    }

    #[tokio::test]
    async fn a_dial_reports_attempted_endpoints_even_when_an_address_is_refused() {
        let ipv6 = "[fd00::1]:5448".parse::<SocketAddrV6>().unwrap();
        let addresses = [
            "10.0.0.1:5448".to_owned(),
            ipv6.to_string(),
            ipv6.to_string(),
        ];
        let failure = ConnectionFailure::Io(io::ErrorKind::ConnectionRefused);
        assert_eq!(
            dial(&addresses, Instant::now() + DIAL_BUDGET, |_| {
                std::future::ready(Err::<(), _>(failure.clone()))
            })
            .await,
            Err(TransportError::Unreachable {
                attempted: vec![(ipv6, failure)]
            })
        );
        assert!(matches!(
            dial(&[], Instant::now() + DIAL_BUDGET, tcp).await,
            Err(TransportError::Unreachable { attempted }) if attempted.is_empty()
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_dial_deadline_reports_the_pending_endpoint() {
        let address = "[fd00::1]:5448".parse::<SocketAddrV6>().unwrap();
        let result = dial(&[address.to_string()], Instant::now() + DIAL_BUDGET, |_| {
            std::future::pending::<Result<(), ConnectionFailure>>()
        })
        .await;
        assert_eq!(
            result,
            Err(TransportError::Unreachable {
                attempted: vec![(address, ConnectionFailure::TimedOut)]
            })
        );
    }
}
