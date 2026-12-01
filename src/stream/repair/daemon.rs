//! `logkeeper repair`: declare lost keepers and repair their idle streams over mTLS
//! (`writer-driven-endgame.md`, section 5.6).

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::SocketAddr,
    num::NonZeroUsize,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use futures::future::join_all;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use super::{DEFAULT_CONCURRENCY, Gauges, Outcome, Repairer, Report, Restorations};
use crate::stream::{
    keeper::metrics,
    proposer::driver::RPC_TIMEOUT,
    transport::{Credentials, TcpTransport, journal_url_entries},
    wire::*,
    writer::Writer,
};

pub const USAGE: &str = "Usage: logkeeper repair --config FILE [--lost UUID]";

/// Repairer configuration (JSON). It has no keys or zones: the keepers come
/// from the named journal URL and the roster from the verified journal. The
/// certificate's client URI must be listed in every keeper's `writers` and
/// `clients`.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub tls: Credentials,
    /// The journal's named entries, spares included.
    pub journal_url: String,
    /// The journal's anchor file. The repairer's writer verifies the roster,
    /// from which it chooses spares, against it.
    pub anchor: std::path::PathBuf,
    /// How long a keeper must stay unreachable before it is declared lost.
    #[serde(default = "default_lane_timeout")]
    pub lane_timeout_secs: u64,
    /// How long a majority of a stream's governing ensemble must report it
    /// idle, with no answering keeper reporting it active, before the
    /// repairer acts on it.
    #[serde(default = "default_idle_after")]
    pub idle_after_secs: u64,
    /// The interval between probes and repair passes.
    #[serde(default = "default_probe")]
    pub probe_secs: u64,
    /// Maximum concurrent listing pages or streams worked on across all lost keepers.
    #[serde(default = "default_concurrency")]
    pub repair_concurrency: NonZeroUsize,
    /// Where to serve `GET /metrics`, when set.
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
}

fn default_lane_timeout() -> u64 {
    5
}

fn default_idle_after() -> u64 {
    60
}

fn default_probe() -> u64 {
    1
}

fn default_concurrency() -> NonZeroUsize {
    DEFAULT_CONCURRENCY
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        if config.lane_timeout_secs == 0
            || config.probe_secs == 0
            || journal_url_entries(&config.journal_url)?.len() < 3
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "repair needs a journal URL naming at least three keepers and nonzero timings",
            ));
        }
        Ok(config)
    }

    /// The transport to the journal URL's keepers, the repairer's writer over
    /// it and the keepers' IDs. Call it within a Tokio runtime.
    pub fn open(&self) -> io::Result<(Arc<TcpTransport>, Writer, Vec<KeeperId>)> {
        let (transport, ids) = TcpTransport::open(&self.journal_url, &self.tls, RPC_TIMEOUT)?;
        let transport = Arc::new(transport);
        let anchor = journal_history::Anchor::read(&mut std::fs::File::open(&self.anchor)?)?;
        let writer = Writer::new(transport.clone(), ids.clone(), anchor)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        Ok((transport, writer, ids))
    }

    fn repairer(&self) -> io::Result<(Arc<TcpTransport>, Repairer, Vec<KeeperId>)> {
        let (transport, writer, ids) = self.open()?;
        let idle_after = Duration::from_secs(self.idle_after_secs);
        let repairer = Repairer::new(transport.clone(), writer, ids.clone(), idle_after)
            .with_concurrency(self.repair_concurrency);
        Ok((transport, repairer, ids))
    }

    /// Repair the streams of an operator-declared lost keeper once.
    pub async fn repair_once(&self, lost: KeeperId) -> io::Result<Report> {
        let (_, repairer, _) = self.repairer()?;
        Ok(repairer.repair(lost, &[]).await)
    }

    /// Probe every keeper, declare a keeper lost after `lane_timeout_secs` without a
    /// reply, and repair its idle streams on every pass until none remain.
    pub async fn run(&self, stop: CancellationToken) -> io::Result<()> {
        let (transport, repairer, ids) = self.repairer()?;
        let exported = Arc::new(Mutex::new(
            Gauges::default().render(&repairer.writer().stats()),
        ));
        let exporter = match self.metrics_listen {
            Some(address) => {
                let listener = tokio::net::TcpListener::bind(address).await?;
                let exported = exported.clone();
                Some(tokio::spawn(metrics::serve(
                    listener,
                    stop.clone(),
                    move || {
                        let text = exported.lock().clone();
                        async move { text }
                    },
                )))
            }
            None => None,
        };
        let lane_timeout = Duration::from_secs(self.lane_timeout_secs);
        let probe = Duration::from_secs(self.probe_secs);
        let start = Instant::now();
        let mut seen: BTreeMap<KeeperId, Instant> = ids.iter().map(|id| (*id, start)).collect();
        let mut unrestored = BTreeSet::new();
        loop {
            let answers = join_all(ids.iter().map(|&id| {
                let transport = &transport;
                async move { (id, reachable(&**transport, id).await) }
            }))
            .await;
            let mut unanswered = Vec::new();
            for (id, answered) in answers {
                if answered {
                    seen.insert(id, Instant::now());
                } else {
                    unanswered.push(id);
                }
            }
            let lost: Vec<_> = seen
                .iter()
                .filter(|(_, at)| at.elapsed() >= lane_timeout)
                .map(|(id, _)| *id)
                .collect();
            let reports = repairer.repair_lost(&lost, &lost).await;
            for (&keeper, report) in lost.iter().zip(&reports) {
                log(keeper, report);
            }
            let restorations = repairer.restore_damaged(&unanswered).await;
            log_restorations(&restorations, &mut unrestored);
            let gauges = Gauges::of(lost.len(), &reports);
            *exported.lock() = gauges.render(&repairer.writer().stats());
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(probe) => {}
            }
        }
        if let Some(exporter) = exporter {
            let _ = exporter.await;
        }
        Ok(())
    }
}

/// A keeper answers a Check for an absent stream with a refusal, which proves it is up.
async fn reachable(transport: &TcpTransport, keeper: KeeperId) -> bool {
    let check = Request::Check {
        stream: StreamId(0),
        epoch: Epoch(0),
    };
    matches!(
        tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, check)).await,
        Ok(Ok(_))
    )
}

/// Print what a pass did. A stream left alone because it is active would
/// repeat on every probe, so it stays silent until it is idle.
fn log(lost: KeeperId, report: &Report) {
    let quiet = |outcome: &Outcome| matches!(outcome, Outcome::Active);
    let lost = uuid::Uuid::from_u128(lost.0);
    for keeper in &report.incomplete_listings {
        let keeper = uuid::Uuid::from_u128(keeper.0);
        eprintln!("repair listing incomplete lost={lost} keeper={keeper}");
    }
    for (stream, outcome) in &report.outcomes {
        let stream = uuid::Uuid::from_u128(stream.0);
        match outcome {
            Outcome::Reconfigured { epoch } => {
                println!("reconfigured stream={stream} lost={lost} epoch={}", epoch.0)
            }
            Outcome::Discarded => println!("discarded stale copies stream={stream} lost={lost}"),
            Outcome::Active => {}
            Outcome::Degraded => eprintln!("no spare stream={stream} lost={lost}"),
            Outcome::Lost => eprintln!("stream lost stream={stream} lost={lost}"),
            Outcome::Failed(reason) => {
                eprintln!("repair failed stream={stream} lost={lost}: {reason}")
            }
        }
    }
    if report.outcomes.iter().any(|(_, outcome)| !quiet(outcome)) {
        println!(
            "repair pass lost={lost} listed={} discarded={} pending={}",
            report.listed,
            report.discarded,
            report.pending()
        );
    }
}

/// Print restored records, and each record that stays damaged once until it
/// is restored or no longer listed.
fn log_restorations(report: &Restorations, unrestored: &mut BTreeSet<(KeeperId, StreamId, Lsn)>) {
    if report.restored != 0 {
        println!("restored damaged records count={}", report.restored);
    }
    let current: BTreeSet<_> = report
        .unrestored
        .iter()
        .map(|(keeper, stream, at, _)| (*keeper, *stream, *at))
        .collect();
    for (keeper, stream, at, why) in &report.unrestored {
        if !unrestored.contains(&(*keeper, *stream, *at)) {
            let keeper = uuid::Uuid::from_u128(keeper.0);
            let stream = uuid::Uuid::from_u128(stream.0);
            eprintln!("damaged record not restored keeper={keeper} stream={stream} lsn={}: {why}", at.0);
        }
    }
    *unrestored = current;
}

/// Run one checked pass with `--lost`, or probe and repair until `stop`.
pub async fn command(args: &[String], stop: CancellationToken) -> io::Result<()> {
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let (file, lost) = match args {
        [flag, file] if flag == "--config" => (file, None),
        [flag, file, lost_flag, lost] if flag == "--config" && lost_flag == "--lost" => {
            let lost = uuid::Uuid::parse_str(lost).map_err(|_| usage())?;
            (file, Some(KeeperId(lost.as_u128())))
        }
        _ => return Err(usage()),
    };
    let config = Config::read(Path::new(file))?;
    let Some(lost) = lost else {
        return config.run(stop).await;
    };
    let report = config.repair_once(lost).await?;
    log(lost, &report);
    if !report.incomplete_listings.is_empty() {
        return Err(io::Error::other(format!(
            "repair discovery incomplete on {} keepers",
            report.incomplete_listings.len()
        )));
    }
    if report.pending() > 0 {
        return Err(io::Error::other(format!(
            "{} streams still name the lost keeper",
            report.pending()
        )));
    }
    Ok(())
}
