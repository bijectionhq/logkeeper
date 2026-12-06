//! Keeper storage. Segment mutations are group committed in a segmented WAL.
//! Queries read only the published, durable state. The independent witness file
//! carries the last signed time across a restart.

mod advance_checkpoint;
mod change;
mod checkpoint;
mod commit;
pub mod durability;
mod format;
mod owner;
mod source_wal;
mod wal;
mod witness;

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use logkeeper_contract::{AdvanceStream, Caller, CellId, OwnerCheckpoint, OwnerCursor, Scope, SourceIncarnation};
#[cfg(test)]
use logkeeper_contract::KeeperId;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use parking_lot::Mutex;

use crate::core::Segments;
use crate::advances::{OutboxPosition, OutboxRead};
use crate::advances::AdvanceFeed;
use crate::{KeeperIdentity, WitnessSigner};

use self::change::Published;
use self::commit::{CommitHooks, Committer, elapsed_ms};
use self::owner::OwnerJournals;
use self::source_wal::SourceWals;
use self::wal::Wal;
use self::witness::{read_witness, write_witness};

pub use self::commit::WallClock;
pub use self::owner::OwnerJournal;
pub use self::source_wal::{SourceBackfill, SourceCut, SourcePage, SourcePosition, SourceWatermark};

/// What a keeper's store is configured with.
#[derive(Clone, Debug)]
pub struct StoreSettings {
    pub identity: KeeperIdentity,
    pub quiet_ms: u64,
    pub capacity: usize,
    pub expiry_ms: u64,
}

impl StoreSettings {
    pub fn new(identity: KeeperIdentity, quiet_ms: u64) -> Self {
        Self { identity, quiet_ms, capacity: 1 << 20, expiry_ms: crate::core::DEFAULT_EXPIRY_MS }
    }
}

struct WitnessState {
    signer: WitnessSigner,
    durable_at: Option<i64>,
}

/// One keeper's segments, durable in the WAL and its incremental checkpoints.
pub struct SegmentStore {
    dir: std::path::PathBuf,
    commit: Committer,
    source_wals: SourceWals,
    owner_journals: OwnerJournals,
    // Retain the directory lock until the commit worker has stopped.
    _lock: File,
    witness: Mutex<WitnessState>,
    started_at: Instant,
    clock: WallClock,
    witness_stuck: AtomicBool,
}

impl SegmentStore {
    /// Opens (or creates) the store and replays its checkpoint and WAL tail.
    pub fn open(dir: &Path, settings: StoreSettings) -> io::Result<Self> {
        Self::open_with_clock(dir, settings, Arc::new(wall_us))
    }

    /// [`SegmentStore::open`] with a caller-supplied wall clock.
    pub fn open_with_clock(
        dir: &Path,
        settings: StoreSettings,
        clock: WallClock,
    ) -> io::Result<Self> {
        Self::open_inner(dir, settings, clock, CommitHooks::default())
    }

    fn open_inner(
        dir: &Path,
        settings: StoreSettings,
        clock: WallClock,
        hooks: CommitHooks,
    ) -> io::Result<Self> {
        format::ensure_dir(dir)?;
        let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(dir.join("keeper.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let segments = Segments::new(settings.identity.clone(), settings.quiet_ms, settings.capacity)
            .with_expiry(settings.expiry_ms)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let durable_at = read_witness(dir)?;
        let owner_journals = OwnerJournals::open(dir, settings.identity.keeper(), settings.identity.cell().cloned())?;
        let witness = Mutex::new(WitnessState {
            signer: WitnessSigner::new(settings.identity, durable_at),
            durable_at,
        });
        let mut published = Published { segments, advances: AdvanceFeed::unloaded() };
        let wal = Wal::open(dir, &mut published)?;
        published.advances.prune(clock(), usize::MAX);
        let source_wals = SourceWals::open(dir)?;
        let commit = Committer::start(published, wal, Arc::clone(&clock), hooks)?;
        let store = Self {
            dir: dir.to_path_buf(),
            commit,
            source_wals,
            owner_journals,
            _lock: lock,
            witness,
            started_at: Instant::now(),
            clock,
            witness_stuck: AtomicBool::new(false),
        };
        store.witness_ahead_us();
        Ok(store)
    }

    /// Decides a request and replies after any changes it depends on are durable.
    pub fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        match request {
            SegRequest::Witness { cell, nonce } => self.witness(caller, &cell, &nonce),
            SegRequest::OwnerAdvance { stream, mutation } => self.owner_journals.receive(caller, stream, mutation, (self.clock)()),
            SegRequest::ReadAdvances { stream, cursor, interval, limit } => {
                self.owner_journals.page(caller, stream, cursor.as_ref(), &interval, limit as usize)
            }
            SegRequest::AdvancePosition { stream } => self.owner_journals.position(caller, stream),
            SegRequest::Query { .. } | SegRequest::Read { .. } | SegRequest::Describe { .. } | SegRequest::PlainBatch { .. }
            => {
                Ok(self.commit.read(caller, request))
            }
            _ => self.commit.decide(caller, request),
        }
    }

    /// Read a bounded range of durable source observations for forwarding.
    /// Retry an I/O error with the same position, including when a checkpoint
    /// is reclaimed between selection and loading. A gap carries the floor
    /// separately so the forwarder can report the missing prefix.
    pub fn advance_outbox(
        &self, stream: &AdvanceStream, after: Option<&OutboxPosition>, limit: usize,
    ) -> io::Result<OutboxRead> {
        self.commit.advance_outbox(stream, after, limit)
    }

    /// Read source-numbered observations, assigning the next batch from the
    /// synced segment WAL when the cursor reaches this stream's durable tail.
    /// The assignment and its replay position are durable before this returns.
    pub fn source_advances(
        &self, stream: &AdvanceStream, after: Option<&SourcePosition>, limit: usize,
    ) -> io::Result<SourcePage> {
        self.source_wals.read(stream, after, limit, &|position, count| self.advance_outbox(stream, position, count))
    }

    /// Sample a fixed WAL target before draining a stream. The same cut
    /// can cover several streams within this scope.
    pub fn sample_source_cut(&self, scope: &Scope) -> io::Result<SourceCut> {
        let stream = AdvanceStream { scope: scope.clone(), range: Default::default() };
        let position = match self.advance_outbox(&stream, None, 0)? {
            OutboxRead::Page { next, .. } => next,
            OutboxRead::Gap { floor } => floor,
        };
        let (offset, at_us) = self.commit.source_cut(scope)?;
        Ok(SourceCut {
            source: SourceIncarnation { keeper: position.source, incarnation: position.incarnation },
            scope: scope.clone(), offset, at_us,
        })
    }

    /// Certify the sampled time through a forwarded stream tail. While the
    /// tail is behind, drain and retry against the same cut.
    pub fn source_watermark(&self, through: &SourcePosition, cut: &SourceCut) -> io::Result<Option<SourceWatermark>> {
        let stream = &through.stream;
        if cut.scope != stream.scope || cut.source != through.source {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "source cut belongs to another scope or incarnation"));
        }
        self.source_wals.watermark(
            through, cut.offset, cut.at_us, &|position, count| self.advance_outbox(stream, position, count),
        )
    }

    /// Number at most one page toward a fixed cut. When it is covered, read
    /// the durable retained floor and watermark for the owner's backfill.
    pub fn prepare_source_backfill(&self, stream: &AdvanceStream, cut: &SourceCut) -> io::Result<Option<SourceBackfill>> {
        if cut.scope != stream.scope {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "source cut belongs to another scope"));
        }
        self.source_wals.prepare_backfill(stream, cut, &|position, count| self.advance_outbox(stream, position, count))
    }

    /// Sync a due local checkpoint, then seek the next link in the issuer's
    /// chain. A new owner replica starts at the first full checkpoint.
    pub fn next_owner_checkpoint(
        &self, stream: AdvanceStream, after: Option<&OwnerCursor>,
    ) -> io::Result<Option<OwnerCheckpoint>> {
        self.owner_journals.checkpoint(stream, after, (self.clock)())
    }

    /// Prune and compact a bounded number of due owner journals. This work
    /// runs outside the segment WAL worker and skips journals without work.
    pub fn maintain_owner_advances(&self) -> io::Result<()> {
        self.owner_journals.maintain((self.clock)())
    }

    fn witness(&self, caller: &Caller, cell: &CellId, nonce: &[u8; 32]) -> io::Result<SegReply> {
        let wall = (self.clock)();
        // Witness files serialize only with other witnesses, independently of
        // WAL decisions, writes and publication.
        let mut state = self.witness.lock();
        let before = state.signer.last();
        let reply = state.signer.witness(caller, cell, nonce, elapsed_ms(self.started_at), wall);
        match &reply {
            SegReply::Witnessed(signed) => {
                if state.durable_at != Some(signed.at_us) {
                    write_witness(&self.dir, signed.at_us)?;
                    state.durable_at = Some(signed.at_us);
                }
                self.note_witness_ahead(signed.at_us, wall);
            }
            SegReply::Refused(SegRefusal::Unavailable) => eprintln!(
                "logkeeper keeper: refusing to sign a witness: wall clock {wall} µs jumped more \
                 than {:?} past the last signed time {before:?} µs",
                crate::core::MAX_WITNESS_STEP,
            ),
            _ => {}
        }
        Ok(reply)
    }

    /// Live segments held.
    pub fn live(&self) -> usize {
        self.commit.live()
    }

    /// SCALE-v1.1 S7: enters (or leaves) draining. While draining the
    /// keeper refuses a new segment's genesis `SegRefusal::Draining` and
    /// serves the segments it holds; its hint advertises `Draining`. Not
    /// persisted: configuration or a signal sets it after a restart.
    pub fn set_draining(&self, draining: bool) {
        self.commit.set_draining(draining);
    }

    pub fn draining(&self) -> bool {
        self.commit.draining()
    }

    /// How far the last signed witness time is ahead of the wall clock now,
    /// in µs (0 if it is not ahead or none was signed). Logs an incident when
    /// it becomes more than `MAX_WITNESS_STEP` ahead, and when it recovers.
    pub fn witness_ahead_us(&self) -> i64 {
        let last = self.witness.lock().durable_at;
        match last {
            Some(last) => self.note_witness_ahead(last, (self.clock)()),
            None => 0,
        }
    }

    /// Whether the last signed witness time was last seen more than
    /// `MAX_WITNESS_STEP` ahead of the wall clock.
    pub fn witness_stuck(&self) -> bool {
        self.witness_stuck.load(Ordering::SeqCst)
    }

    fn note_witness_ahead(&self, last: i64, wall: i64) -> i64 {
        let ahead = last.saturating_sub(wall).max(0);
        let step = i64::try_from(crate::core::MAX_WITNESS_STEP.as_micros()).unwrap_or(i64::MAX);
        let stuck = ahead > step;
        if self.witness_stuck.swap(stuck, Ordering::SeqCst) != stuck {
            if stuck {
                eprintln!(
                    "logkeeper keeper: INCIDENT: the last signed witness time {last} µs is \
                     {ahead} µs ahead of the wall clock {wall} µs (more than {:?}); this keeper \
                     signs that time until its clock catches up, and witnesses drop its answers \
                     while it is a minority. Check the host clock",
                    crate::core::MAX_WITNESS_STEP,
                );
            } else {
                eprintln!(
                    "logkeeper keeper: resolved: the last signed witness time {last} µs is no \
                     longer more than {:?} ahead of the wall clock {wall} µs",
                    crate::core::MAX_WITNESS_STEP,
                );
            }
        }
        ahead
    }
}

pub fn wall_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests;
