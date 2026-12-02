//! The keeper's Prometheus exporter (section 12.3). The WAL round histogram and
//! the counters are shared atomics. The gauges are a snapshot the WAL thread
//! takes between rounds when a scrape asks for one, so the exporter never
//! reads keeper state concurrently with a round.

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write as _,
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use parking_lot::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{Engine, Keeper, scrub::Finding, wal};
use crate::stream::wire::{Refusal, Reply, Request, TransportError};

/// Upper bounds of the WAL round histogram, in nanoseconds (0.5 ms .. 10 s).
const ROUND_BUCKETS_NS: [u64; 14] = [
    500_000,
    1_000_000,
    2_500_000,
    5_000_000,
    10_000_000,
    25_000_000,
    50_000_000,
    100_000_000,
    250_000_000,
    500_000_000,
    1_000_000_000,
    2_500_000_000,
    5_000_000_000,
    10_000_000_000,
];
/// How long a scrape waits for the WAL thread's snapshot before it renders
/// the counters alone.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);
/// One deadline for reading a scrape request and writing its answer.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_CONNECTIONS: usize = 8;
const HTTP_REQUEST_BYTES: usize = 8 * 1024;

/// What the exporter shares with the WAL thread and the request path.
pub(super) struct Metrics {
    /// The data directory, whose file system `disk_*_bytes` describe.
    data: PathBuf,
    round: RoundHistogram,
    before_wal: RoundHistogram,
    requests: Mutex<BTreeMap<(&'static str, &'static str), u64>>,
    corrupt: AtomicU64,
    scrub: ScrubCounters,
    repaired: AtomicU64,
}

/// The scrubber's progress and findings.
#[derive(Default)]
struct ScrubCounters {
    bytes: AtomicU64,
    passes: AtomicU64,
    last_pass: AtomicU64,
    findings: [AtomicU64; Finding::ALL.len()],
}

impl Metrics {
    pub(super) fn new(data: PathBuf) -> Self {
        Self {
            data,
            round: RoundHistogram::default(),
            before_wal: RoundHistogram::default(),
            requests: Mutex::default(),
            corrupt: AtomicU64::new(0),
            scrub: ScrubCounters::default(),
            repaired: AtomicU64::new(0),
        }
    }

    pub(super) fn data(&self) -> &Path {
        &self.data
    }

    /// One WAL round that wrote, from its write through its sync and signature.
    pub(super) fn round(&self, elapsed: Duration) {
        self.round.observe(elapsed);
    }

    /// One mutation, from submission to the keeper queue to its first WAL write.
    pub(super) fn before_wal(&self, elapsed: Duration) {
        self.before_wal.observe(elapsed);
    }

    /// Count one keeper call: each request of an envelope separately.
    pub(super) fn requests(&self, kinds: &[&'static str], result: Result<&Reply, &TransportError>) {
        let mut requests = self.requests.lock();
        match result {
            Ok(Reply::Envelope(replies)) if replies.len() == kinds.len() => {
                for (&kind, reply) in kinds.iter().zip(replies) {
                    *requests.entry((kind, outcome(&Ok(reply)))).or_default() += 1;
                }
            }
            _ => {
                let outcome = outcome(&result);
                for &kind in kinds {
                    *requests.entry((kind, outcome)).or_default() += 1;
                }
            }
        }
    }

    /// Count `error` if a checksum or a structural check failed.
    pub(super) fn corrupt(&self, error: &io::Error) {
        if error.kind() == io::ErrorKind::InvalidData {
            self.corrupt.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Bytes the scrubber has read and checked.
    pub(super) fn scrubbed(&self, bytes: u64) {
        self.scrub.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// One completed scrub pass, stamped with the wall clock.
    pub(super) fn scrub_pass(&self) {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        self.scrub.last_pass.store(now, Ordering::Relaxed);
        self.scrub.passes.fetch_add(1, Ordering::Relaxed);
    }

    /// Damage the scrubber found: it also counts as corruption.
    pub(super) fn scrub_finding(&self, finding: Finding) {
        self.corrupt.fetch_add(1, Ordering::Relaxed);
        self.scrub.findings[finding as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// One damaged record rewritten durably from a restored copy.
    pub(super) fn repaired(&self) {
        self.repaired.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn render(&self, gauges: Option<&Gauges>) -> String {
        let mut out = String::new();
        self.round.render(
            &mut out,
            "logkeeper_wal_round_seconds",
            "WAL rounds that wrote, from the write through the sync and the round signature.",
        );
        self.before_wal.render(&mut out, "logkeeper_mutation_before_wal_seconds",
            "Mutations from submission to the keeper queue until just before writing their first WAL fragment.");
        family(
            &mut out,
            "logkeeper_requests_total",
            "counter",
            "Keeper requests by kind and outcome; an envelope counts each request.",
        );
        for ((kind, outcome), count) in self.requests.lock().iter() {
            let _ = writeln!(
                out,
                "logkeeper_requests_total{{kind=\"{kind}\",outcome=\"{outcome}\"}} {count}"
            );
        }
        family(
            &mut out,
            "logkeeper_corrupt_total",
            "counter",
            "Checksum or structure failures found reading the keeper's own files.",
        );
        let _ = writeln!(
            out,
            "logkeeper_corrupt_total {}",
            self.corrupt.load(Ordering::Relaxed)
        );
        self.scrub.render(&mut out);
        family(
            &mut out,
            "logkeeper_repaired_records_total",
            "counter",
            "Damaged committed records rewritten durably from a copy whose leaf matched the ledger.",
        );
        let _ = writeln!(
            out,
            "logkeeper_repaired_records_total {}",
            self.repaired.load(Ordering::Relaxed)
        );
        // A failed statvfs leaves the disk families out, which the disk
        // alerts read as absent rather than as an empty volume.
        if let (Ok(free), Ok(total)) = (
            fs2::available_space(&self.data),
            fs2::total_space(&self.data),
        ) {
            gauge(
                &mut out,
                "logkeeper_disk_free_bytes",
                "Bytes available to the keeper on its data volume.",
                free,
            );
            gauge(
                &mut out,
                "logkeeper_disk_total_bytes",
                "Size of the keeper's data volume.",
                total,
            );
        }
        if let Some(gauges) = gauges {
            gauges.render(&mut out);
        }
        out
    }
}

impl ScrubCounters {
    fn render(&self, out: &mut String) {
        family(
            out,
            "logkeeper_scrub_findings_total",
            "counter",
            "Damage the background scrub found in acknowledged data, by kind; each also counts in logkeeper_corrupt_total.",
        );
        for finding in Finding::ALL {
            let _ = writeln!(
                out,
                "logkeeper_scrub_findings_total{{kind=\"{}\"}} {}",
                finding.label(),
                self.findings[finding as usize].load(Ordering::Relaxed)
            );
        }
        family(
            out,
            "logkeeper_scrub_bytes_total",
            "counter",
            "Bytes of packed records, ledger leaves and closed WAL segments the background scrub checked.",
        );
        let _ = writeln!(
            out,
            "logkeeper_scrub_bytes_total {}",
            self.bytes.load(Ordering::Relaxed)
        );
        family(
            out,
            "logkeeper_scrub_passes_total",
            "counter",
            "Completed background scrub passes.",
        );
        let _ = writeln!(
            out,
            "logkeeper_scrub_passes_total {}",
            self.passes.load(Ordering::Relaxed)
        );
        gauge(
            out,
            "logkeeper_scrub_last_pass_timestamp_seconds",
            "Unix time the last background scrub pass completed; 0 before the first.",
            self.last_pass.load(Ordering::Relaxed),
        );
    }
}

/// The request kind label, or one per request of a well-formed envelope.
pub(super) fn kinds(request: &Request) -> Vec<&'static str> {
    match request {
        Request::Envelope(requests)
            if !requests.is_empty()
                && !requests
                    .iter()
                    .any(|r| {
                        matches!(
                            r,
                            Request::Envelope(_)
                                | Request::StageOriginal { .. }
                                | Request::SampleClock { .. }
                        )
                    }) =>
        {
            requests.iter().map(kind).collect()
        }
        request => vec![kind(request)],
    }
}

fn kind(request: &Request) -> &'static str {
    match request {
        Request::Create { .. } => "create",
        Request::Join { .. } => "join",
        Request::Seal { .. } => "seal",
        Request::Prepare { .. } => "prepare",
        Request::Sync { .. } => "sync",
        Request::Append { .. } => "append",
        Request::Trim { .. } => "trim",
        Request::MarkReplay { .. } => "mark_replay",
        Request::Check { .. } => "check",
        Request::HeadShare { .. } => "head_share",
        Request::FinishPublication { .. } => "finish_publication",
        Request::Recover { .. } => "recover",
        Request::Read { .. } => "read",
        Request::Chain { .. } => "chain",
        Request::Leaves { .. } => "leaves",
        Request::Path { .. } => "path",
        Request::Consistency { .. } => "consistency",
        Request::StageOriginal { .. } => "stage_original",
        Request::SampleClock { .. } => "sample_clock",
        Request::List { .. } => "list",
        Request::Discard { .. } => "discard",
        Request::Damaged { .. } => "damaged",
        Request::Restore { .. } => "restore",
        Request::Enrollment => "enrollment",
        Request::Envelope(_) => "envelope",
    }
}

fn outcome(result: &Result<&Reply, &TransportError>) -> &'static str {
    match result {
        Ok(Reply::Refused(refusal)) => match refusal {
            Refusal::Fenced { .. } => "fenced",
            Refusal::NotSynced => "not_synced",
            Refusal::Gap { .. } => "gap",
            Refusal::Conflict { .. } => "conflict",
            Refusal::BelowFloor { .. } => "below_floor",
            Refusal::AboveHead { .. } => "above_head",
            Refusal::Full { .. } => "full",
            Refusal::TooLarge { .. } => "too_large",
            Refusal::NotFound => "not_found",
            Refusal::Deleted => "deleted",
            Refusal::Unauthorized => "unauthorized",
            Refusal::Stale { .. } => "stale",
            Refusal::Departed => "departed",
            Refusal::Busy => "busy",
        },
        Ok(_) => "ok",
        Err(TransportError::TimedOut) => "timed_out",
        Err(TransportError::Unreachable) => "unreachable",
        Err(TransportError::Protocol(_)) => "protocol",
    }
}

/// Lock-free histogram of WAL round durations, exported in seconds.
struct RoundHistogram {
    buckets: [AtomicU64; ROUND_BUCKETS_NS.len() + 1],
    sum_ns: AtomicU64,
}

impl Default for RoundHistogram {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            sum_ns: AtomicU64::new(0),
        }
    }
}

impl RoundHistogram {
    fn observe(&self, elapsed: Duration) {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let bucket = ROUND_BUCKETS_NS.partition_point(|bound| *bound < nanos);
        self.sum_ns.fetch_add(nanos, Ordering::Relaxed);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
    }

    fn render(&self, out: &mut String, name: &str, help: &str) {
        family(out, name, "histogram", help);
        let mut count = 0;
        for (bound, bucket) in ROUND_BUCKETS_NS.iter().zip(&self.buckets) {
            count += bucket.load(Ordering::Relaxed);
            let le = *bound as f64 / 1e9;
            let _ = writeln!(out, "{name}_bucket{{le=\"{le}\"}} {count}");
        }
        count += self.buckets[ROUND_BUCKETS_NS.len()].load(Ordering::Relaxed);
        let sum = self.sum_ns.load(Ordering::Relaxed) as f64 / 1e9;
        let _ = writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {count}");
        let _ = writeln!(out, "{name}_sum {sum:.9}");
        let _ = writeln!(out, "{name}_count {count}");
    }
}

/// The role of this keeper's copy of a stream.
#[derive(Clone, Copy)]
enum Role {
    Member,
    Learner,
    Departed,
    Deleted,
    /// A survivor copy reclaimed by `logkeeper keeper forget` (section 9).
    Lost,
}

const ROLES: [(Role, &str); 5] = [
    (Role::Member, "member"),
    (Role::Learner, "learner"),
    (Role::Departed, "departed"),
    (Role::Deleted, "deleted"),
    (Role::Lost, "lost"),
];

/// The keeper-state gauges, taken by the WAL thread between rounds.
pub(super) struct Gauges {
    uncheckpointed: u64,
    payload_reads: usize,
    payload_read_bytes: usize,
    streams: [u64; ROLES.len()],
    quota_used_ratio_max: f64,
    ledger_incomplete: u64,
    certified_lag_max: u64,
    quarantined: u64,
    damaged: u64,
    /// Newest, referenced and unreferenced history keys.
    keys: [u64; 3],
}

impl Engine {
    pub(super) fn gauges(&self) -> Gauges {
        let mut streams = [0; ROLES.len()];
        let mut used_max = 0;
        let mut ledger_incomplete = 0;
        let mut certified_lag_max = 0;
        let mut damaged = 0;
        let mut named = HashSet::new();
        for (&id, state) in &self.streams {
            let role = if state.deleted {
                Role::Deleted
            } else if state.lost(self.keeper) {
                Role::Lost
            } else if state.departed {
                Role::Departed
            } else if state.learner(self.keeper) {
                Role::Learner
            } else {
                Role::Member
            };
            streams[role as usize] += 1;
            if matches!(role, Role::Deleted | Role::Departed | Role::Lost) {
                continue;
            }
            used_max = used_max.max(state.bytes);
            damaged += state.damaged.len() as u64;
            ledger_incomplete += u64::from(self.ledger.known_incomplete(id, state));
            let certified = match state.view.certified.as_ref().map(|c| &c.statement) {
                Some(journal_history::Statement::Head(head)) => head.size,
                _ => 0,
            };
            certified_lag_max = certified_lag_max.max(state.view.head.0.saturating_sub(certified));
            if let Some(member) = state
                .chain
                .as_ref()
                .and_then(|chain| chain.member(chain.tail(), self.keeper))
            {
                named.insert(member.key);
            }
        }
        let (older, _newest) = self
            .history
            .public()
            .split_at(self.history.public().len() - 1);
        let referenced = older.iter().filter(|key| named.contains(*key)).count() as u64;
        let (payload_reads, payload_read_bytes) = self.reads.outstanding();
        Gauges {
            uncheckpointed: self.wal.uncheckpointed,
            payload_reads,
            payload_read_bytes,
            streams,
            quota_used_ratio_max: used_max as f64 / self.limits.stream_quota_bytes as f64,
            ledger_incomplete,
            certified_lag_max,
            quarantined: self.wal.quarantined.len() as u64,
            damaged,
            keys: [1, referenced, older.len() as u64 - referenced],
        }
    }
}

impl Gauges {
    fn render(&self, out: &mut String) {
        gauge(
            out,
            "logkeeper_payload_reads_outstanding",
            "Ordinary Read and Recover payload slots held by planning, read work or reply buffers.",
            self.payload_reads as u64,
        );
        gauge(
            out,
            "logkeeper_payload_read_charged_bytes",
            "Bytes charged to outstanding ordinary Read and Recover payload replies.",
            self.payload_read_bytes as u64,
        );
        gauge(
            out,
            "logkeeper_wal_uncheckpointed_bytes",
            "WAL bytes written since the last checkpoint.",
            self.uncheckpointed,
        );
        gauge(
            out,
            "logkeeper_wal_uncheckpointed_limit_bytes",
            "Uncheckpointed WAL bytes at which the keeper refuses new mutations.",
            wal::MAX_WAL_SUFFIX_BYTES,
        );
        family(
            out,
            "logkeeper_streams",
            "gauge",
            "Streams this keeper holds, by the role of its copy.",
        );
        for ((_, role), count) in ROLES.iter().zip(self.streams) {
            let _ = writeln!(out, "logkeeper_streams{{role=\"{role}\"}} {count}");
        }
        family(
            out,
            "logkeeper_stream_quota_used_ratio_max",
            "gauge",
            "The largest retained size of a live stream copy over the stream quota.",
        );
        let _ = writeln!(
            out,
            "logkeeper_stream_quota_used_ratio_max {}",
            self.quota_used_ratio_max
        );
        gauge(
            out,
            "logkeeper_ledger_incomplete_streams",
            "Live streams whose loaded ledger lacks leaves below the floor.",
            self.ledger_incomplete,
        );
        gauge(
            out,
            "logkeeper_certified_lag_records_max",
            "The largest head minus stored certified size over live streams.",
            self.certified_lag_max,
        );
        gauge(
            out,
            "logkeeper_quarantined_streams",
            "Streams this keeper lost to a damaged WAL frame and answers NotFound for.",
            self.quarantined,
        );
        gauge(
            out,
            "logkeeper_damaged_records",
            "Committed records the scrub found damaged that no client has restored yet.",
            self.damaged,
        );
        family(
            out,
            "logkeeper_history_keys",
            "gauge",
            "History keys: the newest, and older ones a live chain does or does not name.",
        );
        for (state, count) in ["newest", "referenced", "unreferenced"]
            .iter()
            .zip(self.keys)
        {
            let _ = writeln!(out, "logkeeper_history_keys{{state=\"{state}\"}} {count}");
        }
    }
}

fn family(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

pub(crate) fn render_destroyed_history_keys(out: &mut String, destroyed: usize) {
    gauge(
        out,
        "logkeeper_history_keys_destroyed",
        "Configured history key files whose retirement completed durably.",
        destroyed as u64,
    );
}

fn gauge(out: &mut String, name: &str, help: &str, value: u64) {
    family(out, name, "gauge", help);
    let _ = writeln!(out, "{name} {value}");
}

impl Keeper {
    /// The Prometheus text exposition of this keeper. Without an answer from
    /// the WAL thread (stopped, or a round outlasting the timeout) it carries
    /// the counters and disk gauges alone.
    pub async fn metrics(&self) -> String {
        let (reply, snapshot) = oneshot::channel();
        let gauges = match self.scrapes.send(reply).await {
            Ok(()) => timeout(SNAPSHOT_TIMEOUT, snapshot)
                .await
                .ok()
                .and_then(Result::ok),
            Err(_) => None,
        };
        self.metrics.render(gauges.as_ref())
    }

    /// Serve `GET /metrics` over plain HTTP/1.1 on `listener` until `stop`.
    /// The exporter is auxiliary: a failed accept or a broken scrape never
    /// stops the keeper.
    pub async fn serve_metrics(self, listener: TcpListener, stop: CancellationToken) {
        serve(listener, stop, move || {
            let keeper = self.clone();
            async move { keeper.metrics().await }
        })
        .await
    }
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

#[cfg(test)]
mod tests;
