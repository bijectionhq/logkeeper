//! Configuration read by the keeper process.

use logkeeper_contract::{PoolId, Zone};
use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use tokio::net::{TcpListener, TcpSocket};

fn display_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn default_identity_reload_ms() -> u64 {
    1000
}

/// A keeper process's configuration (SPEC §2): the keeper serves the
/// segment wire from a durable [`logkeeper_keeper::SegmentStore`] under `<data>/segments`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Must match the certificate's `urn:logkeeper:node` UUID.
    pub keeper: uuid::Uuid,
    /// The segment wire's listener. The unspecified IPv6 address, `[::]:p`,
    /// binds one dual-stack socket (`IPV6_V6ONLY` off) that serves IPv4 and
    /// IPv6; `0.0.0.0:p` serves IPv4 only.
    pub listen: SocketAddr,
    /// Further listeners of the same wire, for a host where one socket
    /// cannot serve both families: for example `listen: "0.0.0.0:5448"` and
    /// `extra_listen: ["[::]:5448"]`. A `[::]:p` listener beside an IPv4
    /// listener on the same port serves IPv6 only (`IPV6_V6ONLY` on).
    #[serde(default)]
    pub extra_listen: Vec<SocketAddr>,
    /// Total space for admitted request and reply bodies in MiB.
    #[serde(default = "default_in_flight_memory_mib")]
    pub in_flight_memory_mib: u64,
    /// Prometheus text at `/metrics` over plain HTTP. Omit to disable.
    /// A non-loopback address requires `metrics_bearer_token_file`.
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
    /// File containing the bearer token required by GET and HEAD scrapes.
    #[serde(default)]
    pub metrics_bearer_token_file: Option<PathBuf>,
    /// The data mount: the segment WAL.
    pub data: PathBuf,
    /// This keeper's zone. Geneses must name it under this zone (Q6(d)).
    pub zone: Zone,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
    /// `q`: writer silence before a non-writer fence is admitted. A cell
    /// constant; writers use the same value (`LogConfig::quiet`).
    pub quiet_ms: u64,
    /// Most live segments held (`Full` beyond).
    #[serde(default = "default_capacity")]
    pub capacity: usize,
    /// Start draining (SPEC §2.3). A draining keeper refuses every new
    /// segment's genesis (`SegRefusal::Draining`), advertises `Draining` in
    /// its hint so placement skips it, and keeps serving the segments it
    /// holds until they roll away. `SIGUSR1` enters draining at run time
    /// (`docs/operator-guide.md`).
    #[serde(default)]
    pub draining: bool,
    /// Keeper expiry: an empty segment with no append for this long is dropped
    /// to a tombstone. Hours; at least 60 × `q`.
    #[serde(default = "default_expiry_secs")]
    pub segment_expiry_secs: u64,
    /// Advertise this keeper in its leaf `hint/<cell>/<zone>/b<p>/` of its
    /// zone's bucket trie (SPEC §2.3, Liveness Hints). The
    /// trie splits itself; there is no bucket count to configure.
    #[serde(default)]
    pub hints: Option<HintConfig>,
    /// A Logkeeper-owned directory for the configured pools.
    #[serde(default)]
    pub advance_directory: Option<AdvanceDirectoryConfig>,
    /// Retry interval for a pending certificate renewal (default 1000 ms).
    /// The first check is scheduled at the certificate renewal point.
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
    /// Every hosted `host:port` the keeper is reachable at, a list (one
    /// entry per family on a dual-stack host, e.g. `["10.0.1.17:5448",
    /// "[fd00::17]:5448"]`); required with `bucket`. A file hint advertises
    /// its actual loopback listeners and takes none.
    #[serde(default)]
    pub advertise: Vec<String>,
    /// How long a hint stays live; it is republished every third of it.
    #[serde(default = "default_hint_ttl_secs")]
    pub ttl_secs: u64,
}

/// Application pools and the clock bound for the directory in the hint store.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdvanceDirectoryConfig {
    pub pools: Vec<PoolId>,
    pub drift_ms: u64,
}

fn default_in_flight_memory_mib() -> u64 {
    256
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

    /// Binds the segment wire's listeners: `listen`, then each of
    /// `extra_listen` ([`bind_listener`]). An unspecified IPv6 listener is
    /// dual-stack unless an IPv4 listener takes its port. Call within the
    /// Tokio runtime.
    pub fn bind(&self) -> io::Result<Vec<TcpListener>> {
        let all: Vec<SocketAddr> = std::iter::once(self.listen)
            .chain(self.extra_listen.iter().copied())
            .collect();
        all.iter()
            .map(|address| {
                let ipv4_beside = all
                    .iter()
                    .any(|other| other.is_ipv4() && other.port() == address.port());
                bind_listener(*address, !ipv4_beside)
            })
            .collect()
    }
}

/// Binds one listener at `address`. With `dual_stack`, the unspecified IPv6
/// address binds a dual-stack socket: `IPV6_V6ONLY` is turned off, so IPv4
/// peers arrive as IPv4-mapped addresses on the same socket. Without it, or
/// at any other address, the socket serves its own family only. Like
/// `TcpListener::bind`, a Unix socket reuses the address.
fn bind_listener(address: SocketAddr, dual_stack: bool) -> io::Result<TcpListener> {
    let socket = match address {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(v6) => {
            let socket = TcpSocket::new_v6()?;
            socket2::SockRef::from(&socket)
                .set_only_v6(!(dual_stack && v6.ip().is_unspecified()))?;
            socket
        }
    };
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    socket.listen(1024)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    use super::*;

    /// One byte over `listener` from a client at `to`: the connection
    /// arrives on this socket.
    async fn reaches(listener: &TcpListener, to: SocketAddr) -> bool {
        let Ok(mut client) = TcpStream::connect(to).await else {
            return false;
        };
        client.write_all(b"x").await.unwrap();
        let (mut accepted, _) = listener.accept().await.unwrap();
        let mut byte = [0];
        accepted.read_exact(&mut byte).await.unwrap();
        byte == *b"x"
    }

    /// `[::]:0` binds one socket serving `127.0.0.1` and `::1` alike. A
    /// host without IPv6 skips.
    #[tokio::test]
    async fn an_unspecified_ipv6_listen_serves_both_families() {
        let listener = match bind_listener(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)), true) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("skipped: this host cannot bind [::]: {error}");
                return;
            }
        };
        assert!(!socket2::SockRef::from(&listener).only_v6().unwrap());
        let port = listener.local_addr().unwrap().port();
        assert!(reaches(&listener, SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await);
        if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_ok() {
            assert!(reaches(&listener, SocketAddr::from((Ipv6Addr::LOCALHOST, port))).await);
        } else {
            eprintln!("skipped the ::1 half: this host has no IPv6 loopback");
        }
    }

    /// `0.0.0.0` and `127.0.0.1` listeners keep serving IPv4 only, and
    /// `extra_listen` adds listeners after `listen`.
    #[tokio::test]
    async fn ipv4_and_extra_listeners_bind_as_configured() {
        let listener = bind_listener(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)), true).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(listener.local_addr().unwrap().is_ipv4());
        assert!(reaches(&listener, SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await);

        let config: Config = serde_json::from_value(serde_json::json!({
            "keeper": "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            "listen": "127.0.0.1:0",
            "extra_listen": ["127.0.0.1:0"],
            "data": "/data",
            "zone": "z",
            "certificate": "/c",
            "private_key": "/k",
            "ca": "/ca",
            "quiet_ms": 100,
        }))
        .unwrap();
        let listeners = config.bind().unwrap();
        assert_eq!(listeners.len(), 2);
        for listener in &listeners {
            let address = listener.local_addr().unwrap();
            assert_eq!(address.ip(), IpAddr::from(Ipv4Addr::LOCALHOST));
            assert!(reaches(listener, address).await);
        }
    }

    /// Where one socket cannot serve both families: `0.0.0.0:p` and an
    /// extra `[::]:p` bind side by side, the IPv6 one serving `::1` and the
    /// IPv4 one `127.0.0.1`. A host without IPv6 skips.
    #[tokio::test]
    async fn an_extra_ipv6_listener_binds_beside_an_ipv4_one_on_its_port() {
        if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_err() {
            eprintln!("skipped: this host has no IPv6 loopback");
            return;
        }
        let port = {
            let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            probe.local_addr().unwrap().port()
        };
        let config: Config = serde_json::from_value(serde_json::json!({
            "keeper": "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            "listen": format!("0.0.0.0:{port}"),
            "extra_listen": [format!("[::]:{port}")],
            "data": "/data",
            "zone": "z",
            "certificate": "/c",
            "private_key": "/k",
            "ca": "/ca",
            "quiet_ms": 100,
        }))
        .unwrap();
        let listeners = config.bind().unwrap();
        assert!(socket2::SockRef::from(&listeners[1]).only_v6().unwrap());
        assert!(reaches(&listeners[0], SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await);
        assert!(reaches(&listeners[1], SocketAddr::from((Ipv6Addr::LOCALHOST, port))).await);
    }

    /// `hints.advertise` is a list, one entry per address; a single string
    /// is refused.
    #[test]
    fn advertise_is_a_list_of_addresses() {
        let hints = |advertise: serde_json::Value| {
            serde_json::from_value::<HintConfig>(serde_json::json!({
                "cell": "c",
                "bucket": "s3://b",
                "advertise": advertise,
            }))
        };
        let both = hints(serde_json::json!(["10.0.1.17:5448", "[fd00::17]:5448"])).unwrap();
        assert_eq!(both.advertise, ["10.0.1.17:5448", "[fd00::17]:5448"]);
        assert!(hints(serde_json::json!("10.0.1.17:5448")).is_err());
    }
}
