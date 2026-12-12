//! Explicit keeper addresses, and the order a node dials them in.

use std::{
    collections::HashMap,
    io,
    net::{IpAddr, SocketAddr},
};

use logkeeper_contract::{BoxFuture, KeeperId};
use tokio::net::TcpStream;

use crate::certificate::{invalid, parse_node};

/// The port every keeper serves the kernel wire on.
pub const KEEPER_PORT: u16 = 5448;

/// An IP address family. A node dials a keeper's addresses of its preferred
/// family first ([`Discovery::prefer`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Family {
    #[default]
    Ipv4,
    Ipv6,
}

impl Family {
    /// The family `ip` is reached over. An IPv4-mapped IPv6 address
    /// (`::ffff:a.b.c.d`) is IPv4.
    pub fn of(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(_) => Self::Ipv4,
            IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some() => Self::Ipv4,
            IpAddr::V6(_) => Self::Ipv6,
        }
    }

    /// The default preference of a node: the family of its own configured
    /// address if it has one, else IPv4.
    pub fn preferred_by(own: Option<IpAddr>) -> Self {
        own.map_or(Self::Ipv4, Self::of)
    }
}

/// Where a keeper listens. Discovery is not trusted: the answering
/// certificate must name the keeper asked for, whichever address answered.
pub trait Discovery: Send + Sync {
    /// Every `host:port` `keeper` serves at (IPv4, IPv6 or a host name),
    /// at least one, in any order.
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<Vec<String>>>;

    /// The family this node dials first; it falls back to the other
    /// family's addresses when every preferred one fails to connect.
    fn prefer(&self) -> Family;
}

/// A fixed keeper list, for tests and small deployments.
#[derive(Clone, Debug, Default)]
pub struct StaticDiscovery {
    keepers: HashMap<KeeperId, Vec<String>>,
    prefer: Family,
}

impl StaticDiscovery {
    /// A keeper listed more than once is reachable at each of its
    /// addresses. Dials IPv4 first ([`Self::preferring`]).
    pub fn new(keepers: impl IntoIterator<Item = (KeeperId, String)>) -> Self {
        let mut map: HashMap<KeeperId, Vec<String>> = HashMap::new();
        for (keeper, address) in keepers {
            let addresses = map.entry(keeper).or_default();
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        Self {
            keepers: map,
            prefer: Family::default(),
        }
    }

    /// The same list, dialing `prefer` first.
    pub fn preferring(mut self, prefer: Family) -> Self {
        self.prefer = prefer;
        self
    }

    /// Parse `<uuid>@<host:port>[|<host:port>...],...`: each keeper once,
    /// with every address it serves at.
    pub fn parse(list: &str) -> io::Result<Self> {
        let mut keepers = HashMap::new();
        for entry in list.split(',').filter(|entry| !entry.is_empty()) {
            let (id, addresses) = entry
                .split_once('@')
                .ok_or_else(|| invalid("keeper entries are <uuid>@<host:port>[|<host:port>...]"))?;
            let id = KeeperId(parse_node(id).map_err(io::Error::from)?.0);
            let addresses: Vec<String> = addresses.split('|').map(str::to_owned).collect();
            if addresses.iter().any(String::is_empty)
                || (1..addresses.len()).any(|i| addresses[..i].contains(&addresses[i]))
                || keepers.insert(id, addresses).is_some()
            {
                return Err(invalid("empty or duplicate keeper entry"));
            }
        }
        Ok(Self {
            keepers,
            prefer: Family::default(),
        })
    }
}

impl Discovery for StaticDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<Vec<String>>> {
        let addresses = self.keepers.get(&keeper).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "keeper not in the static list")
        });
        Box::pin(async move { addresses })
    }

    fn prefer(&self) -> Family {
        self.prefer
    }
}

/// The order a node tries `addresses` in: each once, those of `prefer`
/// first, each family in the order given.
pub(super) fn dial_order(addresses: Vec<SocketAddr>, prefer: Family) -> Vec<SocketAddr> {
    let mut ordered: Vec<SocketAddr> = Vec::with_capacity(addresses.len());
    for address in addresses {
        if !ordered.contains(&address) {
            ordered.push(address);
        }
    }
    ordered.sort_by_key(|address| Family::of(address.ip()) != prefer);
    ordered
}

/// Connects to the first of a keeper's `addresses` that accepts: every
/// address of the `prefer` family, then the others (each `host:port`
/// resolved, a host name possibly to both families). The error is the
/// last attempt's.
pub(super) async fn dial(addresses: &[String], prefer: Family) -> io::Result<TcpStream> {
    let mut last = None;
    let mut resolved = Vec::new();
    for address in addresses {
        match tokio::net::lookup_host(address.as_str()).await {
            Ok(found) => resolved.extend(found),
            Err(error) => last = Some(error),
        }
    }
    for address in dial_order(resolved, prefer) {
        match TcpStream::connect(address).await {
            Ok(socket) => return Ok(socket),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "the keeper has no address")
    }))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use tokio::net::TcpListener;

    use super::*;

    fn at(address: &str) -> SocketAddr {
        address.parse().unwrap()
    }

    #[test]
    fn the_preferred_family_is_dialed_first_in_the_given_order() {
        let given = vec![
            at("[fd00::1]:1"),
            at("10.0.0.1:1"),
            at("[fd00::2]:1"),
            at("10.0.0.2:1"),
            at("10.0.0.1:1"),
        ];
        assert_eq!(
            dial_order(given.clone(), Family::Ipv4),
            vec![
                at("10.0.0.1:1"),
                at("10.0.0.2:1"),
                at("[fd00::1]:1"),
                at("[fd00::2]:1")
            ]
        );
        assert_eq!(
            dial_order(given, Family::Ipv6),
            vec![
                at("[fd00::1]:1"),
                at("[fd00::2]:1"),
                at("10.0.0.1:1"),
                at("10.0.0.2:1")
            ]
        );
        // An IPv4-mapped IPv6 address is IPv4.
        assert_eq!(
            Family::of(at("[::ffff:10.0.0.1]:1").ip()),
            Family::Ipv4
        );
        assert_eq!(Family::preferred_by(None), Family::Ipv4);
        assert_eq!(
            Family::preferred_by(Some(at("[fd00::1]:1").ip())),
            Family::Ipv6
        );
        assert_eq!(
            Family::preferred_by(Some(at("10.0.0.1:1").ip())),
            Family::Ipv4
        );
    }

    #[test]
    fn a_static_list_keeps_every_address_of_a_keeper() {
        let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        let parsed =
            StaticDiscovery::parse(&format!("{id}@10.0.0.1:5448|[fd00::1]:5448")).unwrap();
        let keeper = KeeperId(uuid::Uuid::parse_str(id).unwrap().as_u128());
        assert_eq!(
            parsed.keepers[&keeper],
            vec!["10.0.0.1:5448".to_owned(), "[fd00::1]:5448".to_owned()]
        );
        assert_eq!(parsed.prefer(), Family::Ipv4);
        assert!(StaticDiscovery::parse(&format!("{id}@a:1|a:1")).is_err());
        assert!(StaticDiscovery::parse(&format!("{id}@a:1|")).is_err());
        assert!(StaticDiscovery::parse(&format!("{id}@a:1,{id}@b:1")).is_err());
        let built = StaticDiscovery::new([
            (keeper, "a:1".to_owned()),
            (keeper, "b:1".to_owned()),
            (keeper, "a:1".to_owned()),
        ])
        .preferring(Family::Ipv6);
        assert_eq!(built.keepers[&keeper], vec!["a:1".to_owned(), "b:1".to_owned()]);
        assert_eq!(built.prefer(), Family::Ipv6);
    }

    /// A port of `ip` nothing listens on: bound, then released.
    async fn closed_port(ip: IpAddr) -> SocketAddr {
        let listener = TcpListener::bind(SocketAddr::new(ip, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        address
    }

    /// Whether this host can listen on `::1`; the IPv6 dial tests skip
    /// without it.
    async fn ipv6_loopback() -> bool {
        TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_ok()
    }

    /// For each preference: the preferred family's address answers first
    /// when it accepts; when it refuses, the other family's answers.
    #[tokio::test]
    async fn a_node_dials_its_preferred_family_and_falls_back_to_the_other() {
        if !ipv6_loopback().await {
            eprintln!("skipped: this host has no IPv6 loopback");
            return;
        }
        let v4 = IpAddr::from([127, 0, 0, 1]);
        let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        for (prefer, preferred, other) in [(Family::Ipv4, v4, v6), (Family::Ipv6, v6, v4)] {
            // Both accept: the preferred family answers.
            let first = TcpListener::bind(SocketAddr::new(preferred, 0)).await.unwrap();
            let second = TcpListener::bind(SocketAddr::new(other, 0)).await.unwrap();
            let addresses = vec![
                second.local_addr().unwrap().to_string(),
                first.local_addr().unwrap().to_string(),
            ];
            let socket = dial(&addresses, prefer).await.unwrap();
            assert_eq!(Family::of(socket.peer_addr().unwrap().ip()), prefer);
            let (_accepted, from) = first.accept().await.unwrap();
            assert_eq!(from, socket.local_addr().unwrap());

            // The preferred family refuses: the other answers.
            let refused = closed_port(preferred).await;
            let addresses = vec![
                refused.to_string(),
                second.local_addr().unwrap().to_string(),
            ];
            let socket = dial(&addresses, prefer).await.unwrap();
            assert_eq!(socket.peer_addr().unwrap(), second.local_addr().unwrap());
            let (_accepted, from) = second.accept().await.unwrap();
            assert_eq!(from, socket.local_addr().unwrap());
        }
    }

    /// With every address refusing, the dial fails with the last error; an
    /// empty set is `NotFound`.
    #[tokio::test]
    async fn a_dial_fails_when_no_address_accepts() {
        let refused = closed_port(IpAddr::from([127, 0, 0, 1])).await;
        assert!(dial(&[refused.to_string()], Family::Ipv6).await.is_err());
        assert_eq!(
            dial(&[], Family::Ipv4).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
