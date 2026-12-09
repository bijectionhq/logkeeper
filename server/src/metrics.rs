//! The keeper's Prometheus exporter (section 12.3): a minimal HTTP/1.1
//! `GET /metrics` server and the text-format helpers. The kernel keeper and
//! the repairer render their own families through it.

use std::{fmt::Write as _, future::Future, io, net::SocketAddr, sync::Arc, time::Duration};

use logkeeper_keeper::SegmentStore;
use logkeeper_net::{ReloadingIdentity, Standing, Validity};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

/// One deadline for reading a scrape request and writing its answer.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_CONNECTIONS: usize = 8;
const HTTP_REQUEST_BYTES: usize = 8 * 1024;

pub(crate) fn family(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

pub(crate) fn gauge(out: &mut String, name: &str, help: &str, value: u64) {
    family(out, name, "gauge", help);
    let _ = writeln!(out, "{name} {value}");
}

/// Serve `GET /metrics` over plain HTTP/1.1 on `listener` until `stop`, each
/// answer the text `render` produces. The repairer exports through it too.
pub(crate) async fn serve<F, Fut>(listener: TcpListener, stop: CancellationToken, render: F)
where
    F: Fn() -> Fut + Clone + Send + 'static,
    Fut: Future<Output = String> + Send,
{
    let mut scrapes = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = scrapes.join_next(), if !scrapes.is_empty() => {}
            accepted = listener.accept(), if scrapes.len() < HTTP_CONNECTIONS => {
                let Ok((socket, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let render = render.clone();
                scrapes.spawn(async move {
                    let _ = timeout(HTTP_TIMEOUT, scrape(socket, render)).await;
                });
            }
        }
    }
    scrapes.shutdown().await;
}

async fn scrape<F, Fut>(mut socket: TcpStream, render: F) -> io::Result<()>
where
    F: Fn() -> Fut,
    Fut: Future<Output = String>,
{
    let mut request = Vec::new();
    let mut chunk = [0; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = socket.read(&mut chunk).await?;
        if read == 0 || request.len() + read > HTTP_REQUEST_BYTES {
            return Ok(());
        }
        request.extend_from_slice(&chunk[..read]);
    }
    let line = String::from_utf8_lossy(&request);
    let mut parts = line.lines().next().unwrap_or_default().split_whitespace();
    let (method, target, version) = (parts.next(), parts.next(), parts.next());
    let valid = version.is_some_and(|v| v.starts_with("HTTP/1.")) && parts.next().is_none();
    let (status, body) = match (method, target) {
        (Some("GET" | "HEAD"), Some("/metrics")) if valid => {
            ("200 OK", render().await.into_bytes())
        }
        (Some(_), Some(_)) if valid => ("404 Not Found", b"not found\n".to_vec()),
        _ => ("400 Bad Request", b"bad request\n".to_vec()),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes()).await?;
    if method != Some("HEAD") {
        socket.write_all(&body).await?;
    }
    socket.shutdown().await
}

pub(super) async fn start_metrics(
    metrics_listen: Option<SocketAddr>,
    segments: &Arc<SegmentStore>,
    identity: &Arc<ReloadingIdentity>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) -> io::Result<()> {
    if let Some(address) = metrics_listen {
        let listener = TcpListener::bind(address).await?;
        let segments = Arc::clone(segments);
        let identity = Arc::clone(identity);
        let stop = stop.clone();
        background.spawn(async move {
            serve(listener, stop, move || {
                let segments = Arc::clone(&segments);
                let identity = Arc::clone(&identity);
                async move {
                    let mut out = render_metrics(&segments);
                    let now_ms = u64::try_from(logkeeper_keeper::wall_us() / 1000).unwrap_or(0);
                    render_certificate(&mut out, identity.validity(), now_ms);
                    out
                }
            })
            .await;
            Ok::<_, io::Error>(())
        });
    }
    Ok(())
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

    use logkeeper_contract::{Caller, CellId, KeeperId, PoolId};
    use logkeeper_contract::Zone;
    use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings, WallClock};
    use logkeeper_proto::{SegReply, SegRequest};

    use super::render_metrics;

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
            KeeperIdentity::signed(Zone::new("a").unwrap(), Some(cell.clone()), Arc::new(ids.issue(KeeperId(1))), ids.clone()),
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
        let validity = Validity { not_before_ms: 100 * DAY, not_after_ms: 107 * DAY };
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
        assert_eq!(value(&text, "logkeeper_certificate_remaining_seconds"), (6 * DAY / 1000).to_string());
        assert_eq!(value(&text, "logkeeper_certificate_lifetime_seconds"), (7 * DAY / 1000).to_string());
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
