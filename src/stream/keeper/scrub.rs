//! Background scrub of acknowledged data (section 15). A pass checks every
//! packed record against its stored checksum and, where the ledger holds the
//! record's leaf, against that leaf; then every closed WAL segment frame by
//! frame, as replay would. It reports damage and marks the damaged committed
//! records for a client to restore; it changes no data, and replies, voting
//! and availability are as they were.
//!
//! The scrub runs on its own thread at a byte rate. It asks the WAL thread only
//! for metadata a page plan also captures, a bounded chunk at a time, and reads
//! packs through the same pins, so a concurrent checkpoint or deletion leaves it
//! the bytes it pinned or nothing. A file that vanished is not damage.

use std::{
    fmt,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use journal_history::Leaf;
use tokio::sync::{mpsc, oneshot};

use super::{
    Engine, ledger,
    metrics::Metrics,
    state::{ExtentReader, PackedRecord},
    wal::{self, SegmentDamage},
};
use crate::stream::wire::{Lsn, StreamId};

/// Retained positions one request to the WAL thread covers.
const CHUNK_RECORDS: usize = 256;
/// Startup replays and checkpoints first.
const FIRST_PASS_DELAY: Duration = Duration::from_secs(60);
/// The longest the scrub sleeps before it checks whether the keeper stopped.
const STOP_POLL: Duration = Duration::from_millis(250);
/// The scrub sleeps off its byte budget in slices at least this long.
const MIN_SLEEP: Duration = Duration::from_millis(20);

/// The keeper's background scrub. On by default at 32 MiB/s, one pass a day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "stream",
    derive(serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct Scrub {
    pub enabled: bool,
    /// The most bytes a second the scrub reads. Must be positive.
    pub bytes_per_second: u64,
    /// Seconds from the start of one pass to the start of the next. A longer
    /// pass is followed by the next at once.
    pub interval_secs: u64,
}

impl Default for Scrub {
    fn default() -> Self {
        Self {
            enabled: true,
            bytes_per_second: 32 * 1024 * 1024,
            interval_secs: 24 * 60 * 60,
        }
    }
}

/// Where the scrub found damage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Finding {
    /// A packed record differs from its stored checksum, or its pack is short.
    Pack,
    /// A packed record matches its checksum but not its ledger leaf.
    Leaf,
    /// A ledger leaf fails its own checksum.
    Ledger,
    /// A closed WAL segment holds a frame that replay would refuse.
    Wal,
}

impl Finding {
    pub(super) const ALL: [Finding; 4] = [Self::Pack, Self::Leaf, Self::Ledger, Self::Wal];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Pack => "pack",
            Self::Leaf => "leaf",
            Self::Ledger => "ledger",
            Self::Wal => "wal",
        }
    }
}

pub(super) enum Query {
    Streams,
    Records {
        stream: StreamId,
        from: Lsn,
        max: usize,
    },
    /// Mark committed records whose stored bytes are damaged.
    Mark {
        stream: StreamId,
        damaged: Vec<Lsn>,
    },
}

pub(super) enum Answer {
    Streams(Vec<StreamId>),
    /// `None` when nothing is retained at or after the requested position.
    Records(Option<Chunk>),
    Marked,
}

pub(super) struct Chunk {
    records: Vec<PackedRecord>,
    next: Lsn,
    head: Lsn,
    written: Option<u64>,
}

pub(super) type Asks = mpsc::Sender<(Query, oneshot::Sender<Answer>)>;
pub(super) type Asked = mpsc::Receiver<(Query, oneshot::Sender<Answer>)>;

impl Engine {
    /// Answer on the WAL thread, between rounds: metadata, pins and marks only.
    pub(super) fn answer_scrub(&mut self, query: Query) -> Answer {
        let live = |id: &StreamId| {
            self.streams
                .get(id)
                .filter(|state| !state.deleted && !state.departed)
        };
        match query {
            Query::Streams => Answer::Streams(
                self.streams
                    .keys()
                    .filter(|id| live(id).is_some())
                    .copied()
                    .collect(),
            ),
            Query::Records { stream, from, max } => Answer::Records(live(&stream).and_then(
                |state| {
                    let (records, next) = state.packed(from, max)?;
                    Some(Chunk {
                        records,
                        next,
                        head: state.view.head,
                        written: self.ledger.written(stream),
                    })
                },
            )),
            Query::Mark { stream, damaged } => {
                self.mark_damaged(stream, &damaged);
                Answer::Marked
            }
        }
    }
}

/// Where a pass gets its metadata. `None` once the keeper stopped.
pub(super) trait Source {
    fn ask(&mut self, query: Query) -> Option<Answer>;
}

impl Source for Engine {
    fn ask(&mut self, query: Query) -> Option<Answer> {
        Some(self.answer_scrub(query))
    }
}

pub(super) struct Remote(pub Asks);

impl Source for Remote {
    fn ask(&mut self, query: Query) -> Option<Answer> {
        let (answer, answered) = oneshot::channel();
        self.0.blocking_send((query, answer)).ok()?;
        answered.blocking_recv().ok()
    }
}

/// Spends the byte budget as sleep, and notices a stopped keeper.
pub(super) struct Pacer {
    seconds_per_byte: f64,
    owed: f64,
    stopped: Box<dyn Fn() -> bool + Send>,
}

impl Pacer {
    #[cfg(any(test, feature = "testing"))]
    pub(super) fn unpaced() -> Self {
        Self {
            seconds_per_byte: 0.0,
            owed: 0.0,
            stopped: Box::new(|| false),
        }
    }

    /// Account for `bytes` read; false once the keeper stopped.
    fn charge(&mut self, bytes: u64) -> bool {
        self.owed += bytes as f64 * self.seconds_per_byte;
        if self.owed >= MIN_SLEEP.as_secs_f64() {
            let owed = Duration::from_secs_f64(std::mem::take(&mut self.owed));
            return self.sleep(owed);
        }
        !(self.stopped)()
    }

    /// Sleep for `duration`; false once the keeper stopped.
    fn sleep(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        loop {
            if (self.stopped)() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            thread::sleep((deadline - now).min(STOP_POLL));
        }
    }
}

/// What one pass checked and found.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Pass {
    pub bytes: u64,
    pub findings: u64,
    /// False when the keeper stopped during the pass.
    pub complete: bool,
}

/// Check every packed record, its leaf and every closed WAL segment once.
pub(super) fn pass(
    source: &mut impl Source,
    data: &Path,
    metrics: &Metrics,
    pacer: &mut Pacer,
) -> Pass {
    let mut scan = Scan {
        data,
        metrics,
        pacer,
        pass: Pass::default(),
        damaged_frontier: None,
        damaged: Vec::new(),
    };
    let complete = scan.streams(source).is_some() && scan.segments().is_some();
    if complete {
        metrics.scrub_pass();
    }
    Pass {
        complete,
        ..scan.pass
    }
}

/// Start the scrub thread for the keeper whose WAL thread answers `asks`. It
/// stops with that thread.
pub(super) fn spawn(asks: Asks, metrics: Arc<Metrics>, config: Scrub) -> io::Result<()> {
    if !config.enabled {
        return Ok(());
    }
    if config.bytes_per_second == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scrub bytes_per_second must be positive",
        ));
    }
    let interval = Duration::from_secs(config.interval_secs);
    let closed = asks.clone();
    let mut pacer = Pacer {
        seconds_per_byte: 1.0 / config.bytes_per_second as f64,
        owed: 0.0,
        stopped: Box::new(move || closed.is_closed()),
    };
    let data: PathBuf = metrics.data().to_owned();
    thread::Builder::new()
        .name("stream-keeper-scrub".into())
        .spawn(move || {
            let mut source = Remote(asks);
            if !pacer.sleep(FIRST_PASS_DELAY) {
                return;
            }
            loop {
                let started = Instant::now();
                if !pass(&mut source, &data, &metrics, &mut pacer).complete {
                    return;
                }
                if !pacer.sleep(interval.saturating_sub(started.elapsed())) {
                    return;
                }
            }
        })?;
    Ok(())
}

/// Damage rather than a file that went away or an unrelated I/O failure. `EIO` is how a latent
/// sector error under acknowledged data usually surfaces.
fn damaged(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
    ) || error.raw_os_error() == Some(libc::EIO)
}

fn uuid(id: StreamId) -> uuid::Uuid {
    uuid::Uuid::from_u128(id.0)
}

struct Scan<'a> {
    data: &'a Path,
    metrics: &'a Metrics,
    pacer: &'a mut Pacer,
    pass: Pass,
    damaged_frontier: Option<StreamId>,
    /// The current chunk's damaged records.
    damaged: Vec<Lsn>,
}

impl Scan<'_> {
    /// Count `bytes` checked; `None` once the keeper stopped.
    fn checked(&mut self, bytes: u64) -> Option<()> {
        self.pass.bytes += bytes;
        self.metrics.scrubbed(bytes);
        self.pacer.charge(bytes).then_some(())
    }

    fn found(&mut self, finding: Finding, what: fmt::Arguments<'_>) {
        self.pass.findings += 1;
        self.metrics.scrub_finding(finding);
        eprintln!("stream keeper scrub found {} damage: {what}", finding.label());
    }

    fn streams(&mut self, source: &mut impl Source) -> Option<()> {
        let Answer::Streams(ids) = source.ask(Query::Streams)? else {
            unreachable!("a stream list answers a stream query")
        };
        for id in ids {
            let mut from = Lsn(0);
            loop {
                let query = Query::Records {
                    stream: id,
                    from,
                    max: CHUNK_RECORDS,
                };
                let Answer::Records(chunk) = source.ask(query)? else {
                    unreachable!("records answer a record query")
                };
                let Some(chunk) = chunk else { break };
                self.chunk(id, &chunk)?;
                if !self.damaged.is_empty() {
                    let damaged = std::mem::take(&mut self.damaged);
                    source.ask(Query::Mark { stream: id, damaged })?;
                }
                from = chunk.next;
            }
        }
        Some(())
    }

    fn chunk(&mut self, id: StreamId, chunk: &Chunk) -> Option<()> {
        let leaves = self.leaves(id, chunk)?;
        let mut reader = ExtentReader::default();
        for record in &chunk.records {
            match record.read(&mut reader) {
                Ok(bytes) => {
                    let stored = leaves
                        .iter()
                        .find(|(at, _)| *at == record.at.0)
                        .and_then(|(_, leaf)| leaf.as_ref());
                    if let Some(stored) = stored {
                        let derived =
                            ledger::leaf_from(id, record.at, record.epoch, record.timed, bytes);
                        if derived.as_ref().ok() != Some(stored) {
                            self.damaged.push(record.at);
                            self.found(
                                Finding::Leaf,
                                format_args!(
                                    "stream {} LSN {} in {} differs from its ledger leaf",
                                    uuid(id),
                                    record.at.0,
                                    record.path().display()
                                ),
                            );
                        }
                    }
                }
                Err(error) if damaged(&error) => {
                    self.damaged.push(record.at);
                    self.found(
                        Finding::Pack,
                        format_args!(
                            "stream {} LSN {} in {}: {error}",
                            uuid(id),
                            record.at.0,
                            record.path().display()
                        ),
                    )
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => eprintln!(
                    "stream keeper scrub skipped stream {} LSN {}: {error}",
                    uuid(id),
                    record.at.0
                ),
            }
            self.checked(u64::from(record.len()))?;
        }
        Some(())
    }

    /// The stored leaves of the chunk's committed records. Reports leaves that
    /// fail their own checksum.
    fn leaves(&mut self, id: StreamId, chunk: &Chunk) -> Option<Vec<(u64, Option<Leaf>)>> {
        let (Some(first), Some(last)) = (chunk.records.first(), chunk.records.last()) else {
            return Some(Vec::new());
        };
        let through = last.at.min(chunk.head);
        let stored = ledger::stored_leaves(self.data, id, first.at.0, through.0, chunk.written);
        let leaves = match stored {
            Ok(leaves) => leaves,
            Err(error) if damaged(&error) => {
                // Once per stream, not once per chunk.
                if self.damaged_frontier != Some(id) {
                    self.damaged_frontier = Some(id);
                    self.found(
                        Finding::Ledger,
                        format_args!("stream {} ledger frontier: {error}", uuid(id)),
                    );
                }
                Vec::new()
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                eprintln!("stream keeper scrub skipped stream {} leaves: {error}", uuid(id));
                Vec::new()
            }
        };
        for (at, leaf) in &leaves {
            if leaf.is_none() {
                self.found(
                    Finding::Ledger,
                    format_args!("stream {} ledger leaf at LSN {at}", uuid(id)),
                );
            }
        }
        self.checked((leaves.len() * ledger::RECORD_BYTES) as u64)?;
        Some(leaves)
    }

    fn segments(&mut self) -> Option<()> {
        let paths = match wal::closed_segments(self.data) {
            Ok(paths) => paths,
            Err(error) => {
                eprintln!("stream keeper scrub skipped the WAL: {error}");
                return Some(());
            }
        };
        for path in paths {
            let mut stopped = false;
            let result = wal::first_damaged_frame(&path, |bytes| {
                stopped = self.checked(bytes).is_none();
                !stopped
            });
            if stopped {
                return None;
            }
            match result {
                Ok(None) => {}
                Ok(Some(SegmentDamage::Refused(offset))) => self.found(
                    Finding::Wal,
                    format_args!(
                        "segment {} frame at byte {offset} does not decode; the keeper would refuse to open",
                        path.display()
                    ),
                ),
                Ok(Some(SegmentDamage::Quarantined { offset, stream })) => self.found(
                    Finding::Wal,
                    format_args!(
                        "segment {} frame at byte {offset} of stream {} is damaged; a restart would quarantine the stream",
                        path.display(),
                        uuid(stream)
                    ),
                ),
                Err(error) if damaged(&error) => self.found(
                    Finding::Wal,
                    format_args!("segment {}: {error}", path.display()),
                ),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => eprintln!(
                    "stream keeper scrub skipped segment {}: {error}",
                    path.display()
                ),
            }
        }
        Some(())
    }
}
