//! Configuration read by the keeper process.

use logkeeper_contract::{PoolId, Zone};
use logkeeper_proto::{MemberAddressError, member_address, member_endpoint};
use std::{
    fmt, io,
    net::{SocketAddr, SocketAddrV6},
    path::{Path, PathBuf},
};

use tokio::net::{TcpListener, TcpSocket};

fn display_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// A configured address refused because member networking is IPv6 only
/// (R128). It is the inner error of the `InvalidInput` [`io::Error`] that
/// [`Config::read`], [`Config::validate`], [`Config::bind`] and
/// [`Config::serve`] return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressRefused {
    /// The configuration field: `listen`, `metrics_listen` or
    /// `hints.advertise`.
    pub field: &'static str,
    /// The address as configured.
    pub address: String,
    pub reason: MemberAddressError,
}

impl fmt::Display for AddressRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.field, self.address, self.reason)
    }
}

impl std::error::Error for AddressRefused {}

impl AddressRefused {
    pub(crate) fn error(
        field: &'static str,
        address: impl fmt::Display,
        reason: MemberAddressError,
    ) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            Self {
                field,
                address: address.to_string(),
                reason,
            },
        )
    }
}

/// `address` as the IPv6 listener of `field`.
pub(crate) fn listen_address(
    field: &'static str,
    address: SocketAddr,
) -> io::Result<SocketAddrV6> {
    member_address(address).map_err(|reason| AddressRefused::error(field, address, reason))
}

/// Binds an IPv6-only listener (`IPV6_V6ONLY` on, so no IPv4 peer can
/// arrive as an IPv4-mapped address). Like `TcpListener::bind`, a Unix
/// socket reuses the address. Call within the Tokio runtime.
pub(crate) fn bind_ipv6_only(address: SocketAddrV6) -> io::Result<TcpListener> {
    let socket = TcpSocket::new_v6()?;
    socket2::SockRef::from(&socket).set_only_v6(true)?;
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(SocketAddr::V6(address))?;
    socket.listen(1024)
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
    /// The segment wire's listener: an IPv6 socket address (`[::]:5448` in
    /// hosted deployments), bound IPv6-only (`IPV6_V6ONLY` on). Member
    /// networking is IPv6 only (R128): an IPv4 address, `0.0.0.0` included,
    /// or an IPv4-mapped one is refused ([`AddressRefused`]).
    pub listen: SocketAddr,
    /// Total space for admitted request and reply bodies in MiB.
    #[serde(default = "default_in_flight_memory_mib")]
    pub in_flight_memory_mib: u64,
    /// Prometheus text at `/metrics` over plain HTTP. Omit to disable.
    /// An IPv6 address (`[::1]:9448` in hosted deployments), bound
    /// IPv6-only; IPv4 is refused like `listen`'s. A non-loopback address
    /// requires `metrics_bearer_token_file`.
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
    /// Every IPv6 endpoint the keeper is reachable at, a list of 1 to 16
    /// literal `[v6]:port` entries (e.g. `["[fd00::17]:5448"]`); required
    /// with `bucket`. An IPv4 or IPv4-mapped address, a host name, the
    /// unspecified address or port 0 is refused ([`AddressRefused`]; R128).
    /// A file hint advertises its `::1` listener and takes none.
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
    /// Reads and [validates](Self::validate) a configuration.
    pub fn read(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path)?).map_err(display_error)?;
        config.validate()?;
        Ok(config)
    }

    /// Refuses every member address that is not IPv6 (R128): `listen`,
    /// `metrics_listen` and each of `hints.advertise` (which must also be
    /// literal, dialable endpoints). The error is `InvalidInput` with an
    /// [`AddressRefused`] inside.
    pub fn validate(&self) -> io::Result<()> {
        listen_address("listen", self.listen)?;
        if let Some(metrics) = self.metrics_listen {
            listen_address("metrics_listen", metrics)?;
        }
        if let Some(hints) = &self.hints {
            hints.advertised()?;
        }
        Ok(())
    }

    /// Binds the segment wire's listener at `listen`, IPv6-only
    /// (`IPV6_V6ONLY` on); an IPv4 or IPv4-mapped `listen` is refused
    /// ([`AddressRefused`]). Call within the Tokio runtime.
    pub fn bind(&self) -> io::Result<TcpListener> {
        bind_ipv6_only(listen_address("listen", self.listen)?)
    }
}

impl HintConfig {
    /// `advertise` as canonical IPv6 endpoint text, each entry checked by
    /// `logkeeper_proto::member_endpoint` (R128).
    pub(crate) fn advertised(&self) -> io::Result<Vec<String>> {
        self.advertise
            .iter()
            .map(|entry| {
                member_endpoint(entry)
                    .map(|endpoint| endpoint.to_string())
                    .map_err(|reason| AddressRefused::error("hints.advertise", entry, reason))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    use super::*;

    /// A minimal configuration with `fields` set on top.
    fn config(fields: serde_json::Value) -> Config {
        let mut json = serde_json::json!({
            "keeper": "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            "listen": "[::1]:0",
            "data": "/data",
            "zone": "z",
            "certificate": "/c",
            "private_key": "/k",
            "ca": "/ca",
            "quiet_ms": 100,
        });
        for (key, value) in fields.as_object().unwrap() {
            json[key] = value.clone();
        }
        serde_json::from_value(json).unwrap()
    }

    /// The [`AddressRefused`] inside a refusal.
    fn refused(error: &io::Error) -> &AddressRefused {
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<AddressRefused>())
            .expect("an AddressRefused")
    }

    /// R128: an IPv4 `listen`, `0.0.0.0` included, or an IPv4-mapped one is
    /// refused at validation and at bind with the typed error.
    #[tokio::test]
    async fn an_ipv4_listen_is_refused() {
        for (listen, reason) in [
            ("0.0.0.0:5448", MemberAddressError::Ipv4),
            ("127.0.0.1:0", MemberAddressError::Ipv4),
            ("[::ffff:127.0.0.1]:0", MemberAddressError::Ipv4Mapped),
        ] {
            let config = config(serde_json::json!({ "listen": listen }));
            for error in [config.validate().unwrap_err(), config.bind().unwrap_err()] {
                assert_eq!(
                    refused(&error),
                    &AddressRefused {
                        field: "listen",
                        address: listen.to_owned(),
                        reason,
                    }
                );
            }
        }
    }

    /// An IPv6 `listen` binds one IPv6-only socket (`IPV6_V6ONLY` on) that
    /// serves `::1`; `[::]` binds IPv6-only too.
    #[tokio::test]
    async fn an_ipv6_listen_binds_ipv6_only() {
        let listener = config(serde_json::json!({})).bind().unwrap();
        assert!(socket2::SockRef::from(&listener).only_v6().unwrap());
        let address = listener.local_addr().unwrap();
        assert_eq!(address.ip(), Ipv6Addr::LOCALHOST);
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(b"x").await.unwrap();
        let (mut accepted, _) = listener.accept().await.unwrap();
        let mut byte = [0];
        accepted.read_exact(&mut byte).await.unwrap();
        assert_eq!(byte, *b"x");

        let any = config(serde_json::json!({ "listen": "[::]:0" }))
            .bind()
            .unwrap();
        assert!(socket2::SockRef::from(&any).only_v6().unwrap());
    }

    /// `metrics_listen` is IPv6 like `listen`.
    #[test]
    fn an_ipv4_metrics_listen_is_refused() {
        assert!(
            config(serde_json::json!({ "metrics_listen": "[::1]:9448" }))
                .validate()
                .is_ok()
        );
        for metrics in ["127.0.0.1:9448", "0.0.0.0:9448"] {
            let error = config(serde_json::json!({ "metrics_listen": metrics }))
                .validate()
                .unwrap_err();
            assert_eq!(refused(&error).field, "metrics_listen");
            assert_eq!(refused(&error).reason, MemberAddressError::Ipv4);
        }
    }

    /// `hints.advertise` is a list of IPv6 endpoints, kept as canonical
    /// text; a single string is refused at parsing, and an IPv4,
    /// IPv4-mapped, host-name or unspecified entry fails validation.
    #[test]
    fn advertise_is_a_list_of_ipv6_endpoints() {
        let hints = |advertise: serde_json::Value| {
            serde_json::from_value::<HintConfig>(serde_json::json!({
                "cell": "c",
                "bucket": "s3://b",
                "advertise": advertise,
            }))
        };
        let two = hints(serde_json::json!(["[fd00::17]:5448", "[FD00::18]:5448"])).unwrap();
        assert_eq!(
            two.advertised().unwrap(),
            ["[fd00::17]:5448", "[fd00::18]:5448"]
        );
        assert!(hints(serde_json::json!("[fd00::17]:5448")).is_err());
        for (entry, reason) in [
            ("10.0.1.17:5448", MemberAddressError::Ipv4),
            ("[::ffff:10.0.1.17]:5448", MemberAddressError::Ipv4Mapped),
            ("keeper-a:5448", MemberAddressError::NotLiteral),
            ("[::]:5448", MemberAddressError::NotEndpoint),
        ] {
            let error = config(serde_json::json!({
                "hints": { "cell": "c", "bucket": "s3://b", "advertise": ["[fd00::17]:5448", entry] },
            }))
            .validate()
            .unwrap_err();
            assert_eq!(
                refused(&error),
                &AddressRefused {
                    field: "hints.advertise",
                    address: entry.to_owned(),
                    reason,
                }
            );
        }
    }
}
