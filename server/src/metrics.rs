//! The keeper's Prometheus exporter (section 12.3): a minimal HTTP/1.1
//! `GET /metrics` server and the text-format helpers.

use std::{
    fmt::Write as _, fs::File, future::Future, io, io::Read as _, net::SocketAddr, path::Path,
    sync::Arc, time::Duration,
};

use logkeeper_keeper::SegmentStore;
use logkeeper_net::{ReloadingIdentity, Standing, Validity};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_CONNECTIONS: usize = 8;
const HTTP_REQUEST_BYTES: usize = 8 * 1024;
const MAX_TOKEN_BYTES: usize = 4096;

pub(crate) fn family(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

pub(crate) fn gauge(out: &mut String, name: &str, help: &str, value: u64) {
    family(out, name, "gauge", help);
    let _ = writeln!(out, "{name} {value}");
}

#[derive(Clone, Copy)]
pub(crate) enum ForwardingLane {
    Source,
    Checkpoint,
    Handoff,
    Catchup,
    Boundary,
    Range,
    Dispatch,
}

const LANES: [(ForwardingLane, &str); 7] = [
    (ForwardingLane::Source, "source"),
    (ForwardingLane::Checkpoint, "checkpoint"),
    (ForwardingLane::Handoff, "handoff"),
    (ForwardingLane::Catchup, "catchup"),
    (ForwardingLane::Boundary, "boundary"),
    (ForwardingLane::Range, "range"),
    (ForwardingLane::Dispatch, "dispatch"),
];

#[derive(Default)]
pub(crate) struct ForwardingMetrics {
    lanes: [std::sync::atomic::AtomicU64; LANES.len()],
    leases: [std::sync::atomic::AtomicU64; 4],
}

impl ForwardingMetrics {
    pub(crate) fn lane_failed(&self, lane: ForwardingLane) {
        self.lanes[lane as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn lease_failed(&self, error: &logkeeper_proto::RegisterError) {
        use logkeeper_proto::RegisterError;
        let index = match error {
            RegisterError::Busy => 0,
            RegisterError::Lost => 1,
            RegisterError::Ambiguous => 2,
            RegisterError::Failed(_) => 3,
        };
        self.leases[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn render(&self, out: &mut String) {
        use std::sync::atomic::Ordering::Relaxed;
        let name = "logkeeper_forwarding_failures_total";
        family(
            out,
            name,
            "counter",
            "Unsuccessful forwarding work by lane.",
        );
        for (lane, label) in LANES {
            let count = self.lanes[lane as usize].load(Relaxed);
            let _ = writeln!(out, "{name}{{lane=\"{label}\"}} {count}");
        }
        let name = "logkeeper_keeper_lease_failures_total";
        family(
            out,
            name,
            "counter",
            "Unsuccessful directory lease renewals by refusal.",
        );
        for (label, count) in ["busy", "lost", "ambiguous", "failed"]
            .into_iter()
            .zip(&self.leases)
        {
            let _ = writeln!(out, "{name}{{reason=\"{label}\"}} {}", count.load(Relaxed));
        }
    }
}

pub(super) struct MetricsListener {
    socket: TcpListener,
    token: Option<Arc<[u8]>>,
}

pub(super) async fn bind(
    address: Option<SocketAddr>,
    token_file: Option<&Path>,
) -> io::Result<Option<MetricsListener>> {
    let Some(address) = address else {
        return Ok(None);
    };
    // IPv6 only, like the segment wire (R128); `[::1]` in deployments.
    let address = crate::config::listen_address("metrics_listen", address)?;
    let token = token_file.map(load_token).transpose()?;
    if !address.ip().is_loopback() && token.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "metrics_listen requires a loopback address or metrics_bearer_token_file",
        ));
    }
    let socket = crate::config::bind_ipv6_only(address)?;
    Ok(Some(MetricsListener { socket, token }))
}

fn load_token(path: &Path) -> io::Result<Arc<[u8]>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_TOKEN_BYTES as u64 + 3)
        .read_to_end(&mut bytes)?;
    let token = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(&bytes);
    if token.len() > MAX_TOKEN_BYTES || !valid_bearer(token) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "metrics_bearer_token_file must contain one nonempty bearer token of at most 4096 bytes",
        ));
    }
    Ok(Arc::from(token))
}

fn valid_bearer(token: &[u8]) -> bool {
    let padding = token
        .iter()
        .position(|&byte| byte == b'=')
        .unwrap_or(token.len());
    padding > 0
        && token[..padding]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(byte))
        && token[padding..].iter().all(|&byte| byte == b'=')
}

async fn serve<F, Fut>(listener: MetricsListener, stop: CancellationToken, render: F)
where
    F: Fn() -> Fut + Clone + Send + 'static,
    Fut: Future<Output = String> + Send,
{
    let mut scrapes = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = scrapes.join_next(), if !scrapes.is_empty() => {}
            accepted = listener.socket.accept(), if scrapes.len() < HTTP_CONNECTIONS => {
                let Ok((socket, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let render = render.clone();
                let token = listener.token.clone();
                scrapes.spawn(async move {
                    let _ = scrape(socket, token.as_deref(), render).await;
                });
            }
        }
    }
    scrapes.shutdown().await;
}

async fn scrape<F, Fut>(mut socket: TcpStream, token: Option<&[u8]>, render: F) -> io::Result<()>
where
    F: Fn() -> Fut,
    Fut: Future<Output = String>,
{
    let request = timeout(READ_TIMEOUT, read_headers(&mut socket))
        .await
        .map_err(|_| io::ErrorKind::TimedOut)??;
    if let Some(request) = request {
        timeout(
            RESPONSE_TIMEOUT,
            respond(&mut socket, &request, token, render),
        )
        .await
        .map_err(|_| io::ErrorKind::TimedOut)??;
    }
    Ok(())
}

async fn read_headers(socket: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut headers = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        let read = socket.read(&mut chunk).await?;
        if read == 0 {
            return Ok(None);
        }
        let scan_from = headers.len().saturating_sub(3);
        headers.extend_from_slice(&chunk[..read]);
        if let Some(end) = headers[scan_from..]
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
        {
            let end = scan_from + end;
            if end + 4 > HTTP_REQUEST_BYTES {
                return Ok(None);
            }
            headers.truncate(end);
            return Ok(Some(headers));
        }
        if headers.len() >= HTTP_REQUEST_BYTES {
            return Ok(None);
        }
    }
}

async fn respond<F, Fut>(
    socket: &mut TcpStream,
    request: &[u8],
    token: Option<&[u8]>,
    render: F,
) -> io::Result<()>
where
    F: Fn() -> Fut,
    Fut: Future<Output = String>,
{
    let mut headers = std::str::from_utf8(request)
        .unwrap_or_default()
        .split("\r\n");
    let mut parts = headers.next().unwrap_or_default().split(' ');
    let (method, target, version) = (parts.next(), parts.next(), parts.next());
    let valid = matches!(version, Some("HTTP/1.0" | "HTTP/1.1")) && parts.next().is_none();
    let (status, body, challenge) = match (method, target, valid) {
        (Some("GET" | "HEAD"), Some("/metrics"), true) => {
            if token.is_none_or(|token| authorized(headers, token)) {
                ("200 OK", render().await.into_bytes(), "")
            } else {
                (
                    "401 Unauthorized",
                    b"unauthorized\n".to_vec(),
                    "WWW-Authenticate: Bearer\r\n",
                )
            }
        }
        (Some(_), Some(_), true) => ("404 Not Found", b"not found\n".to_vec(), ""),
        _ => ("400 Bad Request", b"bad request\n".to_vec(), ""),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\n\
         {challenge}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes()).await?;
    if method != Some("HEAD") {
        socket.write_all(&body).await?;
    }
    socket.shutdown().await
}

fn authorized<'a>(headers: impl Iterator<Item = &'a str>, token: &[u8]) -> bool {
    let mut authenticated = false;
    for line in headers {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        if !name.eq_ignore_ascii_case("authorization") {
            continue;
        }
        if authenticated {
            return false;
        }
        let Some((scheme, credentials)) = value.trim_matches([' ', '\t']).split_once(' ') else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("bearer")
            || !bool::from(token.ct_eq(credentials.trim_start_matches(' ').as_bytes()))
        {
            return false;
        }
        authenticated = true;
    }
    authenticated
}

pub(super) fn start_metrics(
    listener: Option<MetricsListener>,
    segments: &Arc<SegmentStore>,
    identity: &Arc<ReloadingIdentity>,
    forwarding: Arc<ForwardingMetrics>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) {
    if let Some(listener) = listener {
        let segments = Arc::clone(segments);
        let identity = Arc::clone(identity);
        let stop = stop.clone();
        background.spawn(async move {
            serve(listener, stop, move || {
                let segments = Arc::clone(&segments);
                let identity = Arc::clone(&identity);
                let forwarding = forwarding.clone();
                async move {
                    let mut out = render_metrics(&segments);
                    forwarding.render(&mut out);
                    let now_ms = u64::try_from(logkeeper_keeper::wall_us() / 1000).unwrap_or(0);
                    render_certificate(&mut out, identity.validity(), now_ms);
                    out
                }
            })
            .await;
            Ok::<_, io::Error>(())
        });
    }
}

/// Live segments and the witness clock, for the exporter.
fn render_metrics(segments: &SegmentStore) -> String {
    let mut out = String::new();
    gauge(&mut out, "logkeeper_up", "Whether the keeper answers.", 1);
    gauge(
        &mut out,
        "logkeeper_segments_live",
        "Live segments this keeper holds.",
        segments.live() as u64,
    );
    let ahead_us = segments.witness_ahead_us();
    gauge(
        &mut out,
        "logkeeper_witness_ahead_seconds",
        "How far the keeper's last signed witness time is ahead of its wall clock.",
        u64::try_from(ahead_us / 1_000_000).unwrap_or(0),
    );
    gauge(
        &mut out,
        "logkeeper_witness_stuck",
        "Whether the last signed witness time is more than MAX_WITNESS_STEP (10 min) \
         ahead of the wall clock.",
        u64::from(segments.witness_stuck()),
    );
    out
}

/// Where the keeper's certificate stands (SPEC §7.3), for the exporter.
fn render_certificate(out: &mut String, validity: Validity, now_ms: u64) {
    let standing = validity.standing(now_ms);
    gauge(
        out,
        "logkeeper_certificate_remaining_seconds",
        "Seconds until the keeper's certificate expires (0 once expired).",
        validity.remaining_ms(now_ms) / 1000,
    );
    gauge(
        out,
        "logkeeper_certificate_lifetime_seconds",
        "The keeper's certificate's whole lifetime, notBefore to notAfter.",
        validity.lifetime_ms() / 1000,
    );
    gauge(
        out,
        "logkeeper_certificate_expiring",
        "Whether five sixths of the certificate's lifetime have passed without a renewal: \
         renewal keeps failing.",
        u64::from(standing == Standing::Expiring),
    );
    gauge(
        out,
        "logkeeper_certificate_invalid",
        "Whether the certificate is outside its validity window: the keeper refuses every \
         handshake and signs nothing until a renewal is installed.",
        u64::from(standing == Standing::Invalid),
    );
}

#[cfg(test)]
mod metrics_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };

    use logkeeper_contract::Zone;
    use logkeeper_contract::{Caller, CellId, KeeperId, PoolId};
    use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings, WallClock};
    use logkeeper_proto::{SegReply, SegRequest};

    use super::{bind, render_metrics, serve};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn a_bearer_token_protects_get_and_head() {
        let all_interfaces = "[::]:0".parse().unwrap();
        assert!(bind(Some(all_interfaces), None).await.is_err());
        // IPv4 is refused even with a token (R128).
        let dir = tempfile::tempdir().unwrap();
        let ipv4_token = dir.path().join("ipv4-token");
        std::fs::write(&ipv4_token, b"example.token\n").unwrap();
        for ipv4 in ["127.0.0.1:0", "0.0.0.0:0"] {
            let error = bind(Some(ipv4.parse().unwrap()), Some(&ipv4_token))
                .await
                .err()
                .unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        }

        let token_file = dir.path().join("token");
        std::fs::write(&token_file, b"example.token\n").unwrap();
        let listener = bind(Some("[::1]:0".parse().unwrap()), Some(&token_file))
            .await
            .unwrap()
            .unwrap();
        let address = listener.socket.local_addr().unwrap();
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve(listener, stop.clone(), || async {
            "sample 1\n".to_owned()
        }));
        for (request, status, has_sample) in [
            ("GET /metrics HTTP/1.1\r\n\r\n", "401 Unauthorized", false),
            (
                "HEAD /metrics HTTP/1.1\r\nAuthorization: Bearer wrong\r\n\r\n",
                "401 Unauthorized",
                false,
            ),
            (
                "GET /metrics HTTP/1.1\r\nauthorization: bearer example.token\r\n\r\n",
                "200 OK",
                true,
            ),
            (
                "HEAD /metrics HTTP/1.1\r\nAuthorization: Bearer example.token\r\n\r\n",
                "200 OK",
                false,
            ),
            (
                "GET /metrics HTTP/1.1\r\nAuthorization: Bearer example.token\r\nAuthorization: Bearer example.token\r\n\r\n",
                "401 Unauthorized",
                false,
            ),
        ] {
            let mut socket = TcpStream::connect(address).await.unwrap();
            socket.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).await.unwrap();
            assert!(response.starts_with(&format!("HTTP/1.1 {status}\r\n")));
            assert_eq!(response.ends_with("sample 1\n"), has_sample);
            assert_eq!(
                response.contains("WWW-Authenticate: Bearer"),
                status.starts_with("401")
            );
        }
        stop.cancel();
        task.await.unwrap();
    }

    /// A keeper whose persisted last witness time is more than
    /// `MAX_WITNESS_STEP` ahead of its wall clock (its clock went back an
    /// hour across a restart) exports how far ahead and that it is stuck;
    /// once the clock catches up both clear.
    #[test]
    fn the_exporter_shows_a_last_witness_time_ahead_of_the_clock() {
        let dir = tempfile::tempdir().unwrap();
        let ids = Arc::new(logkeeper_testkit::TestIdentities::new());
        let cell = CellId::new("c1").unwrap();
        let settings = StoreSettings::new(
            KeeperIdentity::signed(
                Zone::new("a").unwrap(),
                Some(cell.clone()),
                Arc::new(ids.issue(KeeperId(1))),
                ids.clone(),
            ),
            1_000,
        );
        let signed = 1_800_000_000_000_000;
        let wall = Arc::new(AtomicI64::new(signed));
        let clock: WallClock = {
            let wall = Arc::clone(&wall);
            Arc::new(move || wall.load(Ordering::SeqCst))
        };
        let caller = Caller {
            key: [1; 32],
            node: logkeeper_contract::NodeId(1),
            scope: logkeeper_contract::Scope {
                cell: cell.clone(),
                pool: PoolId::new("control").unwrap(),
            },
            domain: None,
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

    /// SPEC §7.3: the exporter shows the certificate's remaining lifetime,
    /// whether renewal keeps failing past five sixths of it, and whether it
    /// is outside its window.
    #[test]
    fn the_exporter_shows_where_the_certificate_stands() {
        use logkeeper_net::Validity;

        use super::render_certificate;

        const DAY: u64 = 86_400_000;
        let validity = Validity {
            not_before_ms: 100 * DAY,
            not_after_ms: 107 * DAY,
        };
        let render = |now_ms| {
            let mut out = String::new();
            render_certificate(&mut out, validity, now_ms);
            out
        };
        let value = |text: &str, name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(&format!("{name} ")).map(str::to_owned))
                .unwrap()
        };

        // A day in: valid, six days left of seven.
        let text = render(101 * DAY);
        assert_eq!(
            value(&text, "logkeeper_certificate_remaining_seconds"),
            (6 * DAY / 1000).to_string()
        );
        assert_eq!(
            value(&text, "logkeeper_certificate_lifetime_seconds"),
            (7 * DAY / 1000).to_string()
        );
        assert_eq!(value(&text, "logkeeper_certificate_expiring"), "0");
        assert_eq!(value(&text, "logkeeper_certificate_invalid"), "0");

        // Past two thirds, renewal is due but nothing is raised yet.
        let text = render(validity.renew_at_ms());
        assert_eq!(value(&text, "logkeeper_certificate_expiring"), "0");

        // Past five sixths without a renewal: expiring.
        let text = render(validity.expiring_at_ms());
        assert_eq!(value(&text, "logkeeper_certificate_expiring"), "1");
        assert_eq!(value(&text, "logkeeper_certificate_invalid"), "0");
        assert_eq!(
            value(&text, "logkeeper_certificate_remaining_seconds"),
            ((validity.not_after_ms - validity.expiring_at_ms()) / 1000).to_string()
        );

        // Expired: invalid, nothing left.
        let text = render(validity.not_after_ms + 1);
        assert_eq!(value(&text, "logkeeper_certificate_expiring"), "0");
        assert_eq!(value(&text, "logkeeper_certificate_invalid"), "1");
        assert_eq!(value(&text, "logkeeper_certificate_remaining_seconds"), "0");
    }
}
