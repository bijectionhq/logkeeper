//! [`Log`]: one node's handle on its databases' logs (`IDEAL.md` §0,
//! API-v1): the role traits `Heads` (`create`, `adopt`, `seal`), `Reads`
//! (`head`, `fresh`, `query`, `read`, `predecessor`, `genesis`, `feed`),
//! `Maintenance` (`fence`, `trim`, `drop_segment`) and `Clock` (`witness`:
//! keeper-signed time, no segment, no write). `seal(Next::Hot)` returns the
//! segment's only `Writer` (`crate::writer`), through which every append,
//! checkpoint and self-seal goes. Also its [`LogConfig`] and the
//! [`KeeperSet`] it chooses members from.//!
//! **Safety needs no clock.** Silence (`q`), beacons, `D_seg`, and timeouts
//! only decide how fast things happen.

mod checkpoint;
mod clock;
mod genesis;
mod heads;
mod maintenance;
mod reads;
mod writer_host;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use logkeeper_contract::{
    CellId, D_SEG, DbRef, HeadRecord, IdentityVerifier, KeeperId, KeyDigest, Lsn,
    MAX_SEGMENT_RECORDS, Member, NodeId, PoolId, ReadResult, Refusal, RootFetch, SegmentId,
    SegmentKeyError, SegmentKeys, UnknownCause, WriteError,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use crate::port::{KeeperPort, PortError};
use crate::register::{self, RegisterError, RegisterStore, head_key};
use crate::writer::WriterCore;

/// Default maximum lifetime of one segment key (`D_seg = 24 h`, `IDEAL.md` §0.1).
pub(crate) const DEFAULT_SEGMENT_LIFETIME: Duration = D_SEG;

/// `NODE_BUCKETS`: hint buckets a node reads per zone (SCALE-v1 S1).
pub const NODE_BUCKETS: usize = 3;

/// Timing of one [`Log`]. None of it decides safety.
#[derive(Clone, Debug)]
pub struct LogConfig {
    /// `q`: writer silence before a non-writer fence. Must equal keepers' `q`.
    pub quiet: Duration,
    /// `d_max`: network delay bound assumed for liveness.
    pub delay_bound: Duration,
    /// An idle writer's beacon interval; at most `(q - d_max) / 2`.
    pub beacon_interval: Duration,
    /// β: a commit with no append after it within β is beaconed.
    pub beacon_delay: Duration,
    /// One keeper call.
    pub call_timeout: Duration,
    /// Retries of one call on a lane before the member counts as lost.
    pub retries: u32,
    /// How long [`Log::fresh`] keeps trying before `Unreachable`.
    pub fresh_deadline: Duration,
    /// `D_seg`: maximum lifetime of a segment before the writer rolls onto a
    /// fresh segment and fresh key `K_S` (default 24 h, `IDEAL.md` §0.1).
    pub segment_lifetime: Duration,
    /// Maximum records sealed under one segment key `K_S` before the writer
    /// rolls onto a fresh segment (default `2^30`, AES-256-GCM random-nonce
    /// safety bound).
    pub max_segment_records: u64,
    /// `b`: hint buckets this node reads per zone (default [`NODE_BUCKETS`],
    /// SCALE-v1 S1); a refresh reads at most `b + 2` per zone.
    pub node_buckets: usize,
}

impl LogConfig {
    /// Defaults for `q`: beacons every `q/3`, `d_max = q/10`, `D_seg = 24 h`,
    /// `max_segment_records = 2^30`.
    pub fn new(quiet: Duration) -> Self {
        Self {
            quiet,
            delay_bound: quiet / 10,
            beacon_interval: quiet / 3,
            beacon_delay: Duration::from_millis(1),
            call_timeout: Duration::from_secs(2),
            retries: 3,
            fresh_deadline: Duration::from_secs(5),
            segment_lifetime: DEFAULT_SEGMENT_LIFETIME,
            max_segment_records: MAX_SEGMENT_RECORDS,
            node_buckets: NODE_BUCKETS,
        }
    }

    /// The beacon bound (`2 * interval + d_max <= q`), positive `D_seg`, and
    /// positive `max_segment_records`.
    pub fn validate(&self) -> Result<(), String> {
        if self.beacon_interval.is_zero() {
            return Err("beacon interval must be positive".into());
        }
        if self.segment_lifetime.is_zero() {
            return Err("segment lifetime (D_seg) must be positive".into());
        }
        if self.max_segment_records == 0 {
            return Err("max_segment_records must be positive".into());
        }
        if self.node_buckets == 0 {
            return Err("node_buckets must be positive".into());
        }
        if self.beacon_interval * 2 + self.delay_bound > self.quiet {
            return Err(format!(
                "beacon interval {:?} exceeds (q - d_max)/2 for q = {:?}, d_max = {:?}",
                self.beacon_interval, self.quiet, self.delay_bound
            ));
        }
        Ok(())
    }
}

/// The keepers a node may place segments on: eligible keeper hints
/// (`hints::keeper_set`), or a configured set.
#[derive(Clone, Debug)]
pub struct KeeperSet {
    members: Vec<Member>,
}

fn score(nonce: u128, part: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(nonce.to_be_bytes());
    hasher.update(part);
    hasher.finalize().into()
}

impl KeeperSet {
    pub fn new(members: Vec<Member>) -> Self {
        Self { members }
    }

    /// Three members in three distinct zones, skipping `exclude`.
    pub fn choose(&self, nonce: u128, exclude: &HashSet<KeeperId>) -> Option<Vec<Member>> {
        let mut zones: HashMap<&str, Vec<&Member>> = HashMap::new();
        for member in self.members.iter().filter(|m| !exclude.contains(&m.keeper)) {
            zones.entry(member.zone.as_str()).or_default().push(member);
        }
        let mut ranked: Vec<(&str, &Member)> = zones
            .into_iter()
            .map(|(zone, candidates)| {
                let best = candidates
                    .into_iter()
                    .max_by_key(|m| score(nonce, &m.keeper.0.to_be_bytes()))
                    .expect("a zone has a candidate");
                (zone, best)
            })
            .collect();
        ranked.sort_by_key(|(zone, _)| std::cmp::Reverse(score(nonce, zone.as_bytes())));
        (ranked.len() >= 3).then(|| ranked.into_iter().take(3).map(|(_, m)| m.clone()).collect())
    }
}

struct Inner {
    port: Arc<dyn KeeperPort>,
    registers: Arc<dyn RegisterStore>,
    segment_keys: Arc<dyn SegmentKeys>,
    keepers: Mutex<KeeperSet>,
    cell: CellId,
    pool: PoolId,
    config: LogConfig,
    /// Cores of the writers this process holds, by segment. Weak: a core
    /// lives only as long as its `WriterHandle` (and its tasks, briefly).
    writers: Mutex<HashMap<SegmentId, Weak<WriterCore>>>,
    ends: Mutex<HashMap<SegmentId, Lsn>>,
    /// Prepared segments whose Hot CAS failed or was ambiguous (or whose
    /// genesis did not complete). `K_S` is never deleted on the genesis path;
    /// orphaned keys below an installed head and outside its chain are deleted
    /// only after a subsequent winning CAS (`SPEC-REVIEW-1` item 7).
    orphans: Mutex<HashMap<DbRef, Vec<(SegmentId, Lsn)>>>,
    verifier: Arc<dyn IdentityVerifier>,
    /// Fetches immutable root objects by `(db, digest)` for
    /// [`Checkpoint::verify`](logkeeper_contract::Checkpoint::verify); fixed at construction (`NoRoots` fails closed).
    roots: Arc<dyn RootFetch>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for writer in self.writers.lock().values().filter_map(Weak::upgrade) {
            writer.stop.cancel();
        }
    }
}

/// One node's handle on the log tier: keepers through `port`, heads through
/// `registers`, and per-segment data keys through `segment_keys`.
#[derive(Clone)]
pub struct Log {
    inner: Arc<Inner>,
}

fn refusal_error(refusal: SegRefusal) -> Refusal {
    match refusal {
        SegRefusal::Fenced => Refusal::Fenced,
        SegRefusal::NotWriter => Refusal::NotWriter,
        SegRefusal::NotSilent { remaining_ms } => Refusal::NotSilent { remaining_ms },
        SegRefusal::NotInScope => Refusal::NotInScope,
        SegRefusal::Gap { accepted } => Refusal::Gap { accepted },
        SegRefusal::Full => Refusal::Full,
        SegRefusal::NotFound => Refusal::NotFound,
        SegRefusal::FormatUnsupported => Refusal::FormatUnsupported,
        SegRefusal::Trimmed { base } => Refusal::Trimmed { base },
        SegRefusal::Forged => Refusal::Corrupted,
        SegRefusal::Expired => Refusal::Expired,
        SegRefusal::NotMember
        | SegRefusal::Malformed
        | SegRefusal::Conflict { .. }
        | SegRefusal::NotFenced
        | SegRefusal::Unavailable => Refusal::Unreachable,
    }
}

fn register_error(error: RegisterError) -> Refusal {
    match error {
        RegisterError::Busy => Refusal::Busy,
        RegisterError::Lost | RegisterError::Ambiguous | RegisterError::Failed(_) => {
            Refusal::Unreachable
        }
    }
}

fn segment_key_error(error: SegmentKeyError) -> Refusal {
    match error {
        SegmentKeyError::Punctured => Refusal::Punctured,
        SegmentKeyError::NotFound => Refusal::NotFound,
        SegmentKeyError::Busy(_) => Refusal::Busy,
        SegmentKeyError::Corrupt(_) => Refusal::Corrupted,
        SegmentKeyError::Conflict
        | SegmentKeyError::Unavailable(_)
        | SegmentKeyError::Invalid(_) => Refusal::Unreachable,
    }
}

/// A write's failure once a request may have left this process: an
/// `Unreachable` is no longer definite (`Refusal::Unreachable` is definite
/// only when nothing was sent), so it becomes `Unknown(cause)`.
fn after_send(error: impl Into<WriteError>, cause: UnknownCause) -> WriteError {
    match error.into() {
        WriteError::Definite(Refusal::Unreachable) => WriteError::unknown(cause),
        other => other,
    }
}

fn random_nonce() -> u128 {
    uuid::Uuid::new_v4().as_u128()
}

impl Log {
    /// A handle for the node behind `port`, in `{cell, pool}`, sealing and
    /// opening per-segment payloads via `segment_keys`, and fetching root
    /// objects for [`Checkpoint::verify`](logkeeper_contract::Checkpoint::verify) through `roots` (`NoRoots` fails
    /// closed: every verification that needs a root is `RootUnavailable`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        port: Arc<dyn KeeperPort>,
        registers: Arc<dyn RegisterStore>,
        segment_keys: Arc<dyn SegmentKeys>,
        keepers: KeeperSet,
        cell: CellId,
        pool: PoolId,
        config: LogConfig,
        verifier: Arc<dyn IdentityVerifier>,
        roots: Arc<dyn RootFetch>,
    ) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            inner: Arc::new(Inner {
                port,
                registers,
                segment_keys,
                keepers: Mutex::new(keepers),
                cell,
                pool,
                config,
                writers: Mutex::default(),
                ends: Mutex::default(),
                orphans: Mutex::default(),
                verifier,
                roots,
            }),
        })
    }

    pub fn verifier(&self) -> &dyn IdentityVerifier {
        self.inner.verifier.as_ref()
    }

    pub fn segment_keys(&self) -> &Arc<dyn SegmentKeys> {
        &self.inner.segment_keys
    }

    fn roots(&self) -> Arc<dyn RootFetch> {
        self.inner.roots.clone()
    }

    pub fn key(&self) -> KeyDigest {
        self.inner.port.key()
    }

    pub fn config(&self) -> &LogConfig {
        &self.inner.config
    }

    /// This node's id: what its hint buckets and witness keepers are ranked by.
    pub fn node(&self) -> NodeId {
        self.inner.port.node()
    }

    pub fn set_keepers(&self, keepers: KeeperSet) {
        *self.inner.keepers.lock() = keepers;
    }

    fn scoped(&self, db: &DbRef) -> ReadResult<()> {
        if db.cell == self.inner.cell && db.pool == self.inner.pool {
            Ok(())
        } else {
            Err(Refusal::NotInScope)
        }
    }

    async fn call(&self, keeper: KeeperId, request: SegRequest) -> Result<SegReply, PortError> {
        match tokio::time::timeout(
            self.inner.config.call_timeout,
            self.inner.port.call(keeper, request),
        )
        .await
        {
            Ok(reply) => reply,
            Err(_) => Err(PortError::TimedOut),
        }
    }

    // ---- the head register ------------------------------------------

    async fn read_head(&self, db: &DbRef) -> ReadResult<Option<(HeadRecord, register::Tag)>> {
        let key = head_key(db);
        let Some((bytes, tag)) = self
            .inner
            .registers
            .get(&key)
            .await
            .map_err(register_error)?
        else {
            return Ok(None);
        };
        let record = HeadRecord::decode(&bytes).ok_or(Refusal::FormatUnsupported)?;
        if &record.db != db {
            return Err(Refusal::Corrupted);
        }
        Ok(Some((record, tag)))
    }

}
