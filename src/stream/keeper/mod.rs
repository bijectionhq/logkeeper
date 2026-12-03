//! The segment keeper (annex 2, `docs/endgame/IMPLEMENTATION.md` lane A).
//!
//! A keeper holds sealed segments of many virtual logs. Each segment is a
//! Paxos-sealed copy under the pure kernel (`kernel::step`): records at
//! base-relative virtual positions, `Seal` links that raise the epoch and
//! terminal `Extend`/`End` links. The shell (`engine`) serializes decisions
//! into WAL rounds, checkpoints the image, keeps the leaf ledger and signs
//! each round's committed statements. The create floor and forgetting are
//! `Maintenance` entries in the same WAL. The in-keeper archive driver
//! (`archive`) uploads committed slices and forgets what the archive holds.
//!
//! There is no runtime roster move on a keeper: no `Reconfigure`, `Learn`,
//! `Discard` or `Departed` path. A segment's ensemble is fixed by its genesis.
//!
//! Authority is one claim rule (OD-SP5): a keeper promises when the fence
//! and scope hold and the current tenure committed a `Release` for the
//! caller (or for anyone), or has been quiet for the genesis `q_W ≥ Q_cell`.
//! Every ballot carries the claimer's certificate node id (`Ballot::node`);
//! keepers report it, the release and its addressee in `Observe`. A genesis
//! whose `q_W` is below the keeper's `Q_cell` (default
//! `journal_history::kernel::Q_CELL_MS`) is refused at `Join`.

pub mod archive;
pub(crate) mod attest;
mod chain;
mod checkpoint;
mod checkpoint_bytes;
pub mod durability;
pub mod engine;
mod gate;
pub mod kernel;
mod ledger;
mod life;
pub(crate) mod metrics;
mod plan;
mod round;
mod sigma;
mod store_id;
mod wal;
mod wal_bytes;
mod wal_layout;
mod wal_replay;

pub use archive::ArchiveDriver;
pub use durability::SyncMode;
pub use engine::{
    Caller, CommittedView, HistoryKeys, KernelKeeper, KernelKeeperConfig, Outputs, SegmentSource,
    Snapshot,
};
pub use kernel::{
    LogView, claim_admits, create_admits, create_admits_caller, floor_admits,
    forget_leaves_admits, forget_segment_admits, holds, quiet_admits, raised_create_floor,
    read_admits, released_for, step,
};
pub(crate) use wal_bytes::{decode_u128, encode_u128};

/// Per-segment defaults a journal's genesis takes when its creator does not
/// choose: the segment quota, the largest record and the largest Accept
/// batch. The kernel enforces the values each genesis carries (`Params`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "stream",
    derive(serde::Deserialize, serde::Serialize),
    serde(deny_unknown_fields)
)]
pub struct Limits {
    pub stream_quota_bytes: u64,
    pub max_record_bytes: u32,
    pub round_bytes_per_stream: usize,
    pub round_requests: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            stream_quota_bytes: 8 * 1024 * 1024 * 1024,
            max_record_bytes: 32 * 1024 * 1024,
            round_bytes_per_stream: 4 * 1024 * 1024,
            round_requests: 64,
        }
    }
}
