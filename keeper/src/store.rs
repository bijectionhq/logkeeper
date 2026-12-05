//! Keeper storage. Segment mutations are group committed in a segmented WAL.
//! Queries read only the published, durable state. The independent witness file
//! carries the last signed time across a restart.

mod advance_checkpoint;
mod change;
mod checkpoint;
mod commit;
pub mod durability;
mod format;
mod wal;
mod witness;

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use logkeeper_contract::{Caller, CellId, IdentitySigner, IdentityVerifier, KeeperId};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use parking_lot::Mutex;

use crate::core::{AdvanceFeed, Segments};

use self::commit::{Committer, SyncHook, elapsed_ms};
use self::wal::Wal;
use self::witness::{read_witness, write_witness};

pub use self::commit::WallClock;

/// What a keeper's store is configured with.
#[derive(Clone)]
pub struct StoreSettings {
    pub keeper: KeeperId,
    pub zone: String,
    pub quiet_ms: u64,
    pub capacity: usize,
    pub expiry_ms: u64,
    /// The keeper's CA-bound identity: signs `Fenced` replies (`SignKind::Fenced`).
    pub identity: Option<Arc<dyn IdentitySigner>>,
    /// Checks genesis predecessors (fence certificates and checkpoints) against
    /// the cell CA.
    pub verifier: Option<Arc<dyn IdentityVerifier>>,
    /// The cell the keeper's certificate names: the only cell it answers
    /// `Witness` for (none: it answers no `Witness`).
    pub cell: Option<CellId>,
}

impl StoreSettings {
    pub fn new(keeper: KeeperId, zone: impl Into<String>, quiet_ms: u64) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            quiet_ms,
            capacity: 1 << 20,
            expiry_ms: crate::core::DEFAULT_EXPIRY_MS,
            identity: None,
            verifier: None,
            cell: None,
        }
    }
}

impl std::fmt::Debug for StoreSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreSettings")
            .field("keeper", &self.keeper)
            .field("zone", &self.zone)
            .field("quiet_ms", &self.quiet_ms)
            .field("capacity", &self.capacity)
            .field("expiry_ms", &self.expiry_ms)
            .field("identity", &self.identity.as_ref().map(|i| i.keeper()))
            .field("verifier", &self.verifier.is_some())
            .field("cell", &self.cell)
            .finish()
    }
}

struct WitnessState {
    segments: Segments,
    durable_at: Option<i64>,
}

/// One keeper's segments, durable in the WAL and its incremental checkpoints.
pub struct SegmentStore {
    dir: std::path::PathBuf,
    commit: Committer,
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
        Self::open_inner(dir, settings, clock, SyncHook::default())
    }

    fn open_inner(
        dir: &Path,
        settings: StoreSettings,
        clock: WallClock,
        before_sync: SyncHook,
    ) -> io::Result<Self> {
        format::ensure_dir(dir)?;
        let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(dir.join("keeper.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let mut segments = Segments::new(
            settings.keeper,
            &settings.zone,
            settings.quiet_ms,
            settings.capacity,
        )
        .with_advance_feed(AdvanceFeed::fresh()?)
        .with_expiry(settings.expiry_ms)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        if let Some(identity) = settings.identity {
            segments = segments.with_identity(identity);
        }
        if let Some(verifier) = settings.verifier {
            segments = segments.with_verifier(verifier);
        }
        if let Some(cell) = settings.cell {
            segments = segments.with_cell(cell);
        }
        let durable_at = read_witness(dir)?;
        let witness = Mutex::new(WitnessState {
            segments: segments.clone().with_witness_last(durable_at),
            durable_at,
        });
        let wal = Wal::open(dir, &mut segments)?;
        let commit = Committer::start(segments, wal, Arc::clone(&clock), before_sync)?;
        let store = Self {
            dir: dir.to_path_buf(),
            commit,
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
            SegRequest::Witness { .. } => self.witness(caller, request),
            SegRequest::Query { .. } | SegRequest::Read { .. } | SegRequest::Describe { .. } | SegRequest::PlainBatch { .. }
            | SegRequest::Advances { .. } => {
                Ok(self.commit.read(caller, request))
            }
            _ => self.commit.decide(caller, request),
        }
    }

    fn witness(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let wall = (self.clock)();
        // Witness files serialize only with other witnesses, independently of
        // WAL decisions, writes and publication.
        let mut state = self.witness.lock();
        let before = state.segments.witness_last();
        let (reply, _) = state.segments.step_witnessed(caller, elapsed_ms(self.started_at), wall, request);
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
