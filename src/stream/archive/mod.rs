//! The archive tier (annex 2 §2.7, README §B.4, SPEC §5.5, CONTRACT §6;
//! `docs/endgame/IMPLEMENTATION.md` §2.6 and §4.4).
//!
//! Object storage is Logkeeper's cold tier, never on the commit path:
//!
//! - **Uploader** (`uploader.rs`, run inside a keeper by lane A's driver).
//!   Any segment member uploads committed, certified slices create-only
//!   under content-named keys, then **confirms** them by comparing the
//!   archived content with its own committed bytes (EA3′, X1: no signature
//!   check in the keeper). The confirmed cut per segment is monotone and
//!   feeds `ForgetFacts::{archived, archived_terminal}`. A member of a
//!   successor segment advances the log's hint register once its segment
//!   holds a committed entry (J5).
//! - **Root** (`root.rs`). Create-only attempts `root/<attempt>` decide the
//!   log's first segment (I2); a creator moves to the next attempt only
//!   after a majority of the current one's members answer `Expired` (I7),
//!   and walkers start from the highest committed attempt.
//! - **Hint register** (`register.rs`). The archive `hint` is a P4 register
//!   object (SPEC P4, OD-SP21 pattern): create-only versions named by their
//!   value, read as the greatest valid version, monotone per process. Keepers
//!   are its only writer. Hints are inert (T2): the walker witnesses them.
//! - **Reader** (`reader.rs`, for repair, restore, forgetting and the
//!   session's archive cut). It trusts no archive byte: slices verify by
//!   content tag, link chaining, Merkle root and a `Committed` certificate
//!   under the segment's members (AR1); terminals verify as AR5
//!   (`VerifiedTerminal`, `locate_from_archive`).
//! - **Snapshot pointers** (`snapshot.rs`). Create-only, empty objects
//!   `snapshot/<at>` that the roster class writes after appending a roster
//!   `Snapshot` record to its journal log (SPEC §5.11). Readers start the
//!   roster fold at the newest one whose record reads back as a `Snapshot`.
//! - **Collector** (`collector.rs`, LK's archive collector, R5). Deletes an
//!   object only once it is unreachable from every live root of its log and
//!   `H_arch` has passed: trimmed `records` slices and dominated hint
//!   versions of live logs, and the whole archive of a log whose
//!   `End{dispose: true}` grant is older than `H_arch` (SPEC §5.8).
//!   `H_arch ≥ ARCHIVE_RETENTION_FLOOR` (`W_max` + 1 d), so a restore's
//!   replay (SPEC §5.9, O7) always finds the records of its window, and the
//!   session's `read` falls through to them below the keeper floor
//!   (`Archive::read_archived`, CONTRACT §6).

mod collector;
mod frontier;
mod names;
mod object;
mod plan;
mod reader;
mod register;
mod root;
#[cfg(feature = "s3")]
mod s3;
mod snapshot;
mod store;
mod uploader;

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use journal_history::{KeeperId, Lsn, StreamId};
use parking_lot::Mutex;

pub use collector::Collection;
pub use names::{
    SliceKind, SliceName, content_tag, hint_name, hint_prefix, log_prefix, records_prefix,
    root_name, root_prefix, segment_prefix, slice_name, terminal_name,
};
pub use plan::{
    CLOCK_MARGIN, CommittedView, MAX_SLICE_BYTES, MAX_SLICE_RECORDS, SegmentCut, chosen_root,
    disposal_granted, effective_rank, envelopes, grant_matured, log_cut, may_upload,
    records_reachable, recover_point, successor_attempt, upload_rank,
};
pub use reader::{Located, VerifiedSnapshot, VerifiedTerminal};
pub use register::HintWrite;
#[cfg(feature = "s3")]
pub use s3::S3Store;
pub use store::{MemoryStore, ObjectStore, Put};

use collector::Horizon;
use reader::Cursor;
use register::HintValue;

/// `W_max`: the longest per-database `history_window` (SPEC O7, §7 limit
/// 12). A restore replays the archived log over the window.
pub const W_MAX: Duration = Duration::from_secs(35 * 24 * 60 * 60);

/// The archive's retention floor (SPEC §7, O7): `W_max` plus a day of
/// margin. The collector never forgets archived records of a live log
/// younger than this, and `H_arch` (an ended log's archive) is never below
/// it. [`Archive::keeper`] clamps a shorter `horizon` up to it.
pub const ARCHIVE_RETENTION_FLOOR: Duration =
    Duration::from_secs(W_MAX.as_secs() + 24 * 60 * 60);

/// `H_arch`'s default: the retention floor. It must be at least RTDB's
/// deletion and erasure horizon and at least `W_max` plus a margin (SPEC §7).
pub const DEFAULT_HORIZON: Duration = ARCHIVE_RETENTION_FLOOR;

/// Archive tuning. No value here affects what is confirmed; `horizon` only
/// delays deletes.
#[derive(Clone, Debug)]
pub struct ArchiveConfig {
    /// A member of rendezvous rank `r` uploads a slice once `r` of these
    /// have passed without the slice appearing (the follower rule).
    pub follower_delay: Duration,
    /// Segments processed concurrently by one `run_uploads` pass.
    pub parallel: usize,
    /// `H_arch`: how long an object stays after it became unreachable, and
    /// how old an `End{dispose: true}` grant must be before the log's archive
    /// goes (SPEC §5.8, §7). Never below [`ARCHIVE_RETENTION_FLOOR`]:
    /// [`Archive::keeper`] clamps it.
    pub horizon: Duration,
}

impl Default for ArchiveConfig {
    fn default() -> Self {
        Self {
            follower_delay: Duration::from_secs(2),
            parallel: 16,
            horizon: DEFAULT_HORIZON,
        }
    }
}

/// One region's archive: the object store plus this process's monotone
/// confirmation state. A keeper builds it with [`Archive::keeper`]; a
/// session, repairer or restorer with [`Archive::reader`].
pub struct Archive {
    store: Arc<dyn ObjectStore>,
    keeper: Option<KeeperId>,
    config: ArchiveConfig,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Keeper side, per hosted segment.
    uploads: HashMap<StreamId, Upload>,
    /// Reader side: verified progress per segment.
    cursors: HashMap<StreamId, Cursor>,
    /// Reader side: the monotone archive cut per virtual log.
    log_cuts: HashMap<StreamId, Lsn>,
    /// Per log: the hint register's value as last read (monotone).
    hints: HashMap<StreamId, HintValue>,
    /// Collector, per log: the register value whose lower versions are gone.
    hints_collected: HashMap<StreamId, (Lsn, StreamId)>,
    /// Collector, per log: floors observed, for `H_arch`.
    horizons: HashMap<StreamId, Horizon>,
    /// Collector, per log: records slices wholly below this are gone.
    collected: HashMap<StreamId, Lsn>,
    /// Collector, per log: creation time of the archived `End{dispose: true}`
    /// terminal, the grant's age bound.
    grants: HashMap<StreamId, SystemTime>,
    /// Logs whose archive this process saw disposed.
    disposed: HashSet<StreamId>,
}

#[derive(Clone, Debug)]
struct Upload {
    /// Confirmed by byte comparison: leaves, links and records above the
    /// floor over `(base, confirmed]` are on object storage. Monotone.
    confirmed: Lsn,
    /// The terminal object (and so every link) is confirmed.
    terminal: bool,
    /// This segment's hint object exists.
    hinted: bool,
    /// The slice start this member is waiting on as a follower, and since when.
    waiting: Option<(Lsn, Instant)>,
}

impl Archive {
    /// An archive run by keeper `keeper`: uploads, confirms and collects.
    /// `config.horizon` is clamped up to [`ARCHIVE_RETENTION_FLOOR`] (O7).
    pub fn keeper(store: Arc<dyn ObjectStore>, keeper: KeeperId, mut config: ArchiveConfig) -> Self {
        config.horizon = config.horizon.max(ARCHIVE_RETENTION_FLOOR);
        Self {
            store,
            keeper: Some(keeper),
            config,
            state: Mutex::new(State::default()),
        }
    }

    /// A read-only archive: the hint register, root attempts, verified reads
    /// and archive cuts. It never writes the register (keepers do) and never
    /// deletes.
    pub fn reader(store: Arc<dyn ObjectStore>) -> Self {
        Self {
            store,
            keeper: None,
            config: ArchiveConfig::default(),
            state: Mutex::new(State::default()),
        }
    }

    pub fn store(&self) -> &Arc<dyn ObjectStore> {
        &self.store
    }

    /// This keeper's confirmed archive cut of `segment` (`ForgetFacts::archived`).
    /// `Lsn(0)` before the first confirmation pass; never decreases.
    pub async fn confirmed(&self, segment: StreamId) -> Lsn {
        self.state
            .lock()
            .uploads
            .get(&segment)
            .map_or(Lsn(0), |upload| upload.confirmed)
    }

    /// Whether this keeper confirmed `segment`'s links, leaves and terminal
    /// (`ForgetFacts::archived_terminal`).
    pub fn archived_terminal(&self, segment: StreamId) -> bool {
        self.state
            .lock()
            .uploads
            .get(&segment)
            .is_some_and(|upload| upload.terminal)
    }

    /// Drops local state for a segment this keeper forgot.
    pub fn forget(&self, segment: StreamId) {
        let mut state = self.state.lock();
        state.uploads.remove(&segment);
        state.cursors.remove(&segment);
    }

    fn me(&self) -> io::Result<KeeperId> {
        self.keeper
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "read-only archive"))
    }
}

/// Environment variable naming the region's archive bucket
/// (`logkeeper-archive-<region>`). The region and credentials are the
/// ambient AWS configuration.
pub const ARCHIVE_BUCKET_ENV: &str = "LOGKEEPER_ARCHIVE_BUCKET";

/// The object store for `bucket`.
#[cfg(feature = "s3")]
pub async fn bucket_store(bucket: &str) -> io::Result<Arc<dyn ObjectStore>> {
    Ok(Arc::new(S3Store::from_env(bucket.to_owned()).await))
}

/// The object store for `bucket`.
#[cfg(not(feature = "s3"))]
pub async fn bucket_store(_bucket: &str) -> io::Result<Arc<dyn ObjectStore>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this build has no object-store client (feature `s3`)",
    ))
}

/// The deployment's archive store, from [`ARCHIVE_BUCKET_ENV`], or `None`
/// when the deployment has no archive tier.
pub async fn environment_store() -> io::Result<Option<Arc<dyn ObjectStore>>> {
    match std::env::var(ARCHIVE_BUCKET_ENV) {
        Ok(bucket) if !bucket.is_empty() => Ok(Some(bucket_store(&bucket).await?)),
        Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LOGKEEPER_ARCHIVE_BUCKET is not UTF-8",
        )),
    }
}

pub(crate) fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}
