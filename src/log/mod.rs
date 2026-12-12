//! [`Log`]: one node's handle on its databases' logs (`IDEAL.md` §0,
//! API-v1): the role traits `Heads` (`birth`, `adopt`, `seal`), `HeadReads`
//! (`head`, `fresh`, `feed`), `SegmentReads` (`query`, `read`, `predecessor`, `genesis`),
//! `Maintenance` (`fence`, `trim`, `drop_segment`) and `Clock` (`witness`:
//! keeper-signed time, no segment, no write). `seal(Next::Hot)` returns the
//! segment's only `Writer` (`crate::writer`), through which every append,
//! checkpoint and self-seal goes. Also its [`LogConfig`] and the
//! [`KeeperSet`] it chooses members from.
//!
//! **Safety needs no clock.** Silence (`q`), beacons, `D_seg`, and timeouts
//! only decide how fast things happen.

mod advances;
mod clock;
mod genesis;
mod heads;
mod local;
mod maintenance;
mod reads;
pub use reads::FencedPrefix;
mod recovery_bound;
mod segment_io;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use logkeeper_contract::{
    CellId, D_SEG, DbRef, DomainId, EndCause, Ending, Head, HeadRecord, Next, HeadSlot, IdentityVerifier, KeeperId, KeyDigest, Lsn,
    MAX_SEGMENT_RECORDS, Member, NodeId, PoolId, ReadResult, Refusal, RootFetch, SegmentId,
    SegmentKeyError, SegmentKeys, SegmentRef, UnknownCause, WITNESS_REUSE, Witnessed, WriteError,
};
use logkeeper_law as law;
use logkeeper_proto::{HintState, SegRefusal, SegReply, SegRequest};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use self::local::LocalSegments;
use crate::register::{self, Objects, RegisterError, head_key};
use crate::{KeeperPort, PortError};
use tokio::time::Instant;

/// Default `LogConfig::pipeline_depth`: appends one writer keeps claimed
/// and undelivered (API-v1 §5.4, EG5.1).
pub(crate) const DEFAULT_PIPELINE_DEPTH: usize = 16;

/// Largest `LogConfig::pipeline_depth`. With at most
/// `MAX_APPEND_RECORDS` records per batch, it bounds a writer's in-flight
/// memory (EG5.1: batch size × pipeline depth).
pub(crate) const MAX_PIPELINE_DEPTH: usize = 1024;

/// Timing of one [`Log`]. None of it decides safety.
#[derive(Clone, Debug)]
pub struct LogConfig {
    /// `q`: writer silence before a non-writer fence. Must equal keepers' `q`.
    pub quiet: Duration,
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
    /// How long [`Log::bounded_time`] reuses a witnessed interval (default
    /// `WITNESS_REUSE`, 1 s, or zero to disable reuse).
    pub witness_reuse: Duration,
    /// API-v1 §5.4, EG5.1: most appends one writer keeps claimed and not yet
    /// delivered: default 16, from 1 to 1024. `Writer::send` refuses `Busy`
    /// at the bound, and `Writer::ready` waits for room. 1 is the
    /// unpipelined writer.
    pub pipeline_depth: usize,
}

impl LogConfig {
    /// Timing and capacity defaults for a writer with silence bound `quiet`.
    pub fn new(quiet: Duration) -> Self {
        Self {
            quiet,
            call_timeout: Duration::from_secs(2),
            retries: 3,
            fresh_deadline: Duration::from_secs(5),
            segment_lifetime: D_SEG,
            max_segment_records: MAX_SEGMENT_RECORDS,
            witness_reuse: WITNESS_REUSE,
            pipeline_depth: DEFAULT_PIPELINE_DEPTH,
        }
    }

    /// Validates the silence bound, segment lifetime and pipeline capacity.
    pub fn validate(&self) -> Result<(), String> {
        if self.quiet.is_zero() {
            return Err("writer silence bound must be positive".into());
        }
        if self.segment_lifetime.is_zero() {
            return Err("segment lifetime (D_seg) must be positive".into());
        }
        if self.max_segment_records == 0 {
            return Err("max_segment_records must be positive".into());
        }
        if !(1..=MAX_PIPELINE_DEPTH).contains(&self.pipeline_depth) {
            return Err(format!("pipeline_depth must be 1 to {MAX_PIPELINE_DEPTH}"));
        }
        Ok(())
    }
}

/// One keeper a node may place segments on, as its hint reports it (S2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub member: Member,
    /// Open segments it holds.
    pub load: u64,
    /// Segments it is sized for (0: fully loaded).
    pub capacity: u64,
    /// The rank of the leaf it was read from among its zone's non-empty
    /// leaves this node read (0 first, S1, S6).
    pub rank: u32,
    /// What its hint says (S7): `choose` skips a `Draining` keeper.
    pub state: HintState,
}

/// The keepers a node may place segments on: the eligible hints of its
/// buckets (`hints::keeper_set_ranked`), or a configured set.
#[derive(Clone, Debug)]
pub struct KeeperSet {
    candidates: Vec<Candidate>,
}

fn score(nonce: u128, part: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(nonce.to_be_bytes());
    hasher.update(part);
    hasher.finalize().into()
}

/// A rendezvous score: the first eight bytes of SHA-256 over the
/// length-prefixed `parts`.
pub(crate) fn rank_score(parts: &[&[u8]]) -> u64 {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(u32::try_from(part.len()).unwrap_or(u32::MAX).to_be_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(head)
}

/// The first eight bytes of [`score`], for the law's `u64` rank.
fn score64(nonce: u128, part: &[u8]) -> u64 {
    let digest = score(nonce, part);
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(head)
}

impl KeeperSet {
    /// Members with no load report (load 0, capacity 1) in one bucket.
    pub fn new(members: Vec<Member>) -> Self {
        Self::ranked(
            members
                .into_iter()
                .map(|member| Candidate {
                    member,
                    load: 0,
                    capacity: 1,
                    rank: 0,
                    state: HintState::Active,
                })
                .collect(),
        )
    }

    pub fn ranked(candidates: Vec<Candidate>) -> Self {
        Self { candidates }
    }

    /// Every member, in no particular order.
    pub fn members(&self) -> Vec<Member> {
        self.candidates.iter().map(|c| c.member.clone()).collect()
    }

    /// Three members in three distinct zones, skipping `exclude`
    /// ([`KeeperSet::choose_scored`]).
    pub fn choose(&self, nonce: u128, exclude: &HashSet<KeeperId>) -> Option<Vec<Member>> {
        self.choose_scored(nonce, exclude).0
    }

    /// S2: three members in three distinct zones, skipping `exclude` and
    /// every `Draining` candidate (S7, [`law::placeable`]), and how many
    /// candidates were scored by load. Per zone, among the placeable
    /// candidates of its best-ranked bucket (a zone whose
    /// bucket is exhausted by `exclude` falls back to its next bucket), the
    /// top two by rendezvous on `(nonce, keeper)` ([`law::rendezvous_best`]),
    /// and of those the less loaded ([`law::prefer_second`]; ties keep the
    /// higher-ranked): at most two scored per zone. Zones are then ranked by
    /// rendezvous on `(nonce, zone)` and the first three taken.
    pub fn choose_scored(
        &self,
        nonce: u128,
        exclude: &HashSet<KeeperId>,
    ) -> (Option<Vec<Member>>, usize) {
        let mut zones: HashMap<&str, Vec<&Candidate>> = HashMap::new();
        for candidate in self.candidates.iter().filter(|c| {
            law::placeable(
                c.state == HintState::Active,
                exclude.contains(&c.member.keeper),
            )
        }) {
            zones
                .entry(candidate.member.zone.as_str())
                .or_default()
                .push(candidate);
        }
        let mut scored = 0;
        let mut ranked: Vec<(&str, &Member)> = Vec::with_capacity(zones.len());
        for (zone, candidates) in zones {
            let Some(rank) = candidates.iter().map(|c| c.rank).min() else {
                continue;
            };
            let bucket: Vec<&Candidate> =
                candidates.into_iter().filter(|c| c.rank == rank).collect();
            let scores: Vec<u64> = bucket
                .iter()
                .map(|c| score64(nonce, &c.member.keeper.0.to_be_bytes()))
                .collect();
            let mut taken = vec![false; scores.len()];
            let Some(first) = law::rendezvous_best(&scores, &taken) else {
                continue;
            };
            taken[first] = true;
            scored += 1;
            let mut pick = bucket[first];
            if let Some(second) = law::rendezvous_best(&scores, &taken) {
                scored += 1;
                let (a, b) = (bucket[first], bucket[second]);
                if law::prefer_second(a.load, a.capacity, b.load, b.capacity) {
                    pick = b;
                }
            }
            ranked.push((zone, &pick.member));
        }
        ranked.sort_by_key(|(zone, _)| std::cmp::Reverse(score(nonce, zone.as_bytes())));
        let chosen = (ranked.len() >= 3)
            .then(|| ranked.into_iter().take(3).map(|(_, m)| m.clone()).collect());
        (chosen, scored)
    }
}

/// The one head register authority and its verification dependencies.
struct HeadAuthority {
    registers: Arc<dyn Objects>,
    cell: CellId,
    /// The storage domain the node's certificate names (R88): written into
    /// every genesis this node creates.
    domain: DomainId,
    pool: PoolId,
    verifier: Arc<dyn IdentityVerifier>,
    roots: Arc<dyn RootFetch>,
}

/// Shared keeper transport, timing configuration and placement view.
struct KeeperIo {
    port: Arc<dyn KeeperPort>,
    keepers: Mutex<KeeperSet>,
    config: LogConfig,
}

struct SegmentReader {
    io: Arc<KeeperIo>,
    heads: Arc<HeadAuthority>,
    segment_keys: Arc<dyn SegmentKeys>,
    local: Mutex<LocalSegments>,
}

struct WitnessClock {
    io: Arc<KeeperIo>,
    cell: CellId,
    verifier: Arc<dyn IdentityVerifier>,
    time: Mutex<Option<(Instant, Witnessed)>>,
}

/// One node's head, segment and keeper-clock capabilities.
#[derive(Clone)]
pub struct Log {
    heads: Arc<HeadAuthority>,
    segments: Arc<SegmentReader>,
    clock: Arc<WitnessClock>,
    wall_clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
    #[cfg(test)]
    test_signer_seed: Option<[u8; 32]>,
}

/// The caller's refusal for a request without a batch seal.
fn refusal_error(refusal: SegRefusal) -> Refusal {
    match refusal {
        SegRefusal::Fenced => Refusal::Fenced,
        SegRefusal::NotWriter => Refusal::NotWriter,
        SegRefusal::NotSilent { remaining_ms } => Refusal::NotSilent { remaining_ms },
        SegRefusal::NotInScope => Refusal::NotInScope,
        SegRefusal::Gap { accepted } => Refusal::Gap { accepted },
        // S7: to a writer, a draining keeper is one that takes no new
        // segment, as a full one.
        SegRefusal::Full | SegRefusal::Draining => Refusal::Full,
        SegRefusal::NotFound => Refusal::NotFound,
        SegRefusal::FormatUnsupported => Refusal::FormatUnsupported,
        SegRefusal::Trimmed { base } => Refusal::Trimmed { base },
        SegRefusal::Forged | SegRefusal::PlainRootMismatch { .. } => Refusal::Corrupted,
        SegRefusal::Equivocated { .. } => Refusal::Corrupted,
        SegRefusal::Expired => Refusal::Expired,
        SegRefusal::Owner(logkeeper_proto::OwnerRefusal::CursorExpired { floor }) => {
            Refusal::CursorExpired { floor }
        }
        // A member's `Malformed` on a quorum or segment call counts as that
        // member being unavailable: one member may be faulty, and quorum
        // aggregation tolerates it. The single-owner feed paths answer it as
        // the deterministic `Refusal::Malformed` instead (`advances.rs`,
        // `keeper_refusal`).
        SegRefusal::NotMember
        | SegRefusal::Malformed
        | SegRefusal::Conflict { .. }
        | SegRefusal::NotFenced
        | SegRefusal::ClockAhead
        | SegRefusal::PeerExpired
        | SegRefusal::Stopping => Refusal::Unreachable,
        SegRefusal::Busy => Refusal::Busy,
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
        SegmentKeyError::Conflict => Refusal::SegmentKeyConflict,
        SegmentKeyError::Unavailable(_) => Refusal::Unreachable,
        SegmentKeyError::Invalid(_) => Refusal::InvalidSegmentKey,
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
    /// A handle for the node behind `port`, in `{cell, pool}` of storage
    /// domain `domain` (the one its certificate names, R88), sealing and
    /// opening per-segment payloads via `segment_keys`, and fetching root
    /// objects for [`Checkpoint::verify`](logkeeper_contract::Checkpoint::verify) through `roots` (`NoRoots` fails
    /// closed: every verification that needs a root is `RootUnavailable`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        port: Arc<dyn KeeperPort>,
        registers: Arc<dyn Objects>,
        segment_keys: Arc<dyn SegmentKeys>,
        keepers: KeeperSet,
        cell: CellId,
        domain: DomainId,
        pool: PoolId,
        config: LogConfig,
        verifier: Arc<dyn IdentityVerifier>,
        roots: Arc<dyn RootFetch>,
    ) -> Result<Self, String> {
        config.validate()?;
        let io = Arc::new(KeeperIo {
            port,
            keepers: Mutex::new(keepers),
            config,
        });
        let heads = Arc::new(HeadAuthority {
            registers,
            cell: cell.clone(),
            domain,
            pool,
            verifier: verifier.clone(),
            roots,
        });
        let segments = Arc::new(SegmentReader {
            io: io.clone(),
            heads: heads.clone(),
            segment_keys,
            local: Mutex::default(),
        });
        let clock = Arc::new(WitnessClock {
            io,
            cell,
            verifier,
            time: Mutex::default(),
        });
        Ok(Self {
            heads,
            segments,
            clock,
            wall_clock: Arc::new(SystemTime::now),
            #[cfg(test)]
            test_signer_seed: None,
        })
    }

    /// Supplies the node's wall clock for segment genesis timestamps.
    pub fn with_wall_clock(
        mut self,
        wall_clock: impl Fn() -> SystemTime + Send + Sync + 'static,
    ) -> Self {
        self.wall_clock = Arc::new(wall_clock);
        self
    }

    pub fn verifier(&self) -> &dyn IdentityVerifier {
        self.heads.verifier.as_ref()
    }

    pub fn segment_keys(&self) -> &Arc<dyn SegmentKeys> {
        &self.segments.segment_keys
    }

    fn roots(&self) -> Arc<dyn RootFetch> {
        self.heads.roots.clone()
    }

    pub fn key(&self) -> KeyDigest {
        self.segments.io.port.key()
    }

    pub fn config(&self) -> &LogConfig {
        &self.segments.io.config
    }

    /// This node's id: what its hint buckets and witness keepers are ranked by.
    pub fn node(&self) -> NodeId {
        self.segments.io.port.node()
    }

    pub fn set_keepers(&self, keepers: KeeperSet) {
        *self.segments.io.keepers.lock() = keepers;
    }

    fn scoped_own(&self, db: &DbRef) -> ReadResult<()> {
        self.heads.scoped_own(db)
    }

    fn scoped_segment(&self, segment: &SegmentRef) -> ReadResult<()> {
        self.heads.scoped_segment(segment)
    }

    async fn call(&self, keeper: KeeperId, request: SegRequest) -> Result<SegReply, PortError> {
        self.segments.io.call(keeper, request).await
    }

    async fn call_held(
        &self,
        keeper: KeeperId,
        request: SegRequest,
        hold: Duration,
    ) -> Result<SegReply, PortError> {
        self.segments.io.call_within(keeper, request, hold).await
    }
}

impl KeeperIo {
    async fn call(&self, keeper: KeeperId, request: SegRequest) -> Result<SegReply, PortError> {
        self.call_within(keeper, request, Duration::ZERO).await
    }

    /// A call the keeper may hold for up to `hold` before it answers: the
    /// call timeout runs from the end of the hold.
    async fn call_within(
        &self,
        keeper: KeeperId,
        request: SegRequest,
        hold: Duration,
    ) -> Result<SegReply, PortError> {
        match tokio::time::timeout(
            self.config.call_timeout.saturating_add(hold),
            self.port.call(keeper, request),
        )
        .await
        {
            Ok(reply) => reply,
            Err(_) => Err(PortError::TimedOut),
        }
    }
}

impl HeadAuthority {
    /// R88 `Own`: a database of this node's own pool. Births, annexes, unborn
    /// retirements, prefix trims and seals (other than the foreign endings
    /// [`Self::foreign_ending`] admits) act only here.
    fn scoped_own(&self, db: &DbRef) -> ReadResult<()> {
        if db.cell == self.cell && db.pool == self.pool {
            Ok(())
        } else {
            Err(Refusal::NotInScope)
        }
    }

    /// R88 `Domain`: a database of any data pool of this cell whose segment
    /// names this node's storage domain (`domain` is the segment genesis's,
    /// CA-attested by its creator's certificate). Reads, fences, repair and
    /// drops act here; keepers check the same rule from the certificate.
    fn scoped_domain(&self, db: &DbRef, domain: &DomainId) -> ReadResult<()> {
        if db.cell == self.cell && !db.pool.is_reserved() && *domain == self.domain {
            Ok(())
        } else {
            Err(Refusal::NotInScope)
        }
    }

    /// [`Self::scoped_domain`] for a segment, by its own genesis.
    fn scoped_segment(&self, segment: &SegmentRef) -> ReadResult<()> {
        self.scoped_domain(segment.db(), &segment.genesis.domain)
    }

    /// A head register read: this cell's data pools before any I/O, then
    /// [`Self::scoped_head`] over what the register holds.
    fn scoped_cell(&self, db: &DbRef) -> ReadResult<()> {
        if db.cell == self.cell && !db.pool.is_reserved() {
            Ok(())
        } else {
            Err(Refusal::NotInScope)
        }
    }

    /// R88 foreign endings, before any I/O: a node may seal a head of another
    /// pool of its cell only to end it, by a live move into its own pool
    /// ([`Ending::Moved`] without a checkpoint, the same database), a terminal
    /// seal (dispose) or a declared loss. Every other seal of a foreign head
    /// (`Hot`, `Park`, `Reroot`, a checkpointed move or `Split`) is
    /// `NotInScope`. [`Self::scoped_foreign_head`] then checks the domain.
    fn foreign_ending(&self, db: &DbRef, next: &Next) -> ReadResult<()> {
        self.scoped_cell(db)?;
        match next {
            Next::End(Ending::Moved { checkpoint: None, .. })
            | Next::End(Ending::Terminal { .. })
            | Next::End(Ending::Lost { .. }) => Ok(()),
            _ => Err(Refusal::NotInScope),
        }
    }

    /// A foreign head may be ended only when it names this node's storage
    /// domain (a hot genesis, final segment or checkpoint segment header):
    /// fail closed, so a head naming no segment is `NotInScope` here.
    fn scoped_foreign_head(&self, record: &HeadRecord) -> ReadResult<()> {
        match head_domain(&record.head) {
            Some(domain) if *domain == self.domain => Ok(()),
            _ => Err(Refusal::NotInScope),
        }
    }

    /// R88 live move rules, for every sealer: a `Moved` without a checkpoint
    /// from `Hot` goes only to `(this node's pool, the same database)`, and
    /// never to the head's own pool (`InvalidBasis`). From a foreign `Cold`
    /// head it is a cold move, which only the head's own pool may seal.
    fn live_move(&self, db: &DbRef, head: &Head, next: &Next) -> ReadResult<()> {
        let Next::End(Ending::Moved { to, checkpoint: None }) = next else {
            return Ok(());
        };
        match head {
            Head::Hot { .. } if to.0 != self.pool || to.0 == db.pool || to.1 != db.db => {
                Err(Refusal::InvalidBasis)
            }
            Head::Hot { .. } => Ok(()),
            _ if db.pool != self.pool => Err(Refusal::NotInScope),
            _ => Ok(()),
        }
    }

    /// A head of another pool is readable only within this node's storage
    /// domain: refused `NotInScope` when it names a segment (hot genesis,
    /// final segment, or a sealed checkpoint's segment header) of another
    /// domain. A head naming none (a cold birth, a cold move) carries no
    /// domain to compare; its root is opened only through keys the key home
    /// grants per domain.
    fn scoped_head(&self, record: &HeadRecord) -> ReadResult<()> {
        if record.db.pool == self.pool {
            return Ok(());
        }
        match head_domain(&record.head) {
            Some(domain) if *domain != self.domain => Err(Refusal::NotInScope),
            _ => Ok(()),
        }
    }

    // ---- the head register ------------------------------------------

    async fn read_head(&self, db: &DbRef) -> ReadResult<Option<(HeadRecord, register::Tag)>> {
        match self.read_slot(db).await? {
            Some((HeadSlot::Head(record), tag)) => Ok(Some((record, tag))),
            Some((HeadSlot::RetiredUnborn(receipt), _)) => Err(Refusal::RetiredUnborn {
                receipt: Box::new(receipt),
            }),
            None => Ok(None),
        }
    }

    async fn read_slot(&self, db: &DbRef) -> ReadResult<Option<(HeadSlot, register::Tag)>> {
        let key = head_key(db);
        let Some((bytes, tag)) = self.registers.get(&key).await.map_err(register_error)? else {
            return Ok(None);
        };
        let record = HeadSlot::decode(&bytes).ok_or(Refusal::FormatUnsupported)?;
        if record.database() != db {
            return Err(Refusal::Corrupted);
        }
        Ok(Some((record, tag)))
    }

    /// A fresh register read authorizes only the current Hot segment.
    async fn check_writer_epoch(&self, segment: &SegmentRef) -> ReadResult<()> {
        let current = self.head(segment.db()).await?.ok_or(Refusal::Fenced)?;
        if current.value.end_kind() == Some(law::EndKind::Split) {
            return Err(Refusal::Ended {
                current: Box::new(current),
            });
        }
        if local::writer_epoch(&current.value) != Some(segment.id) {
            return Err(Refusal::Fenced);
        }
        Ok(())
    }

    /// Detect a settled split even when a different node won its CAS.
    async fn check_split_open(&self, db: &DbRef) -> ReadResult<()> {
        if let Some(current) = self.head(db).await?
            && current.value.end_kind() == Some(law::EndKind::Split)
        {
            return Err(Refusal::Ended {
                current: Box::new(current),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod keeper_selection_tests {
    use logkeeper_contract::Zone;

    use super::*;

    fn candidate(keeper: u128, zone: &str, load: u64, capacity: u64, rank: u32) -> Candidate {
        Candidate {
            member: Member {
                keeper: KeeperId(keeper),
                zone: Zone::new(zone).unwrap(),
            },
            load,
            capacity,
            rank,
            state: HintState::Active,
        }
    }

    /// S2: one member per distinct zone, three zones, exclusion respected,
    /// at most two candidates scored per zone whatever a bucket holds.
    #[test]
    fn choose_takes_one_member_per_zone_and_scores_two_per_zone() {
        let set = KeeperSet::ranked(
            (1..=60u64)
                .map(|k| candidate(u128::from(k), &format!("z{}", k % 4), k % 7, 10, 0))
                .collect(),
        );
        for nonce in 0..50u128 {
            let exclude: HashSet<KeeperId> = (1..=10).map(KeeperId).collect();
            let (chosen, scored) = set.choose_scored(nonce, &exclude);
            let chosen = chosen.unwrap();
            assert_eq!(chosen.len(), 3);
            let zones: HashSet<&str> = chosen.iter().map(|m| m.zone.as_str()).collect();
            assert_eq!(zones.len(), 3);
            assert!(chosen.iter().all(|m| !exclude.contains(&m.keeper)));
            assert_eq!(scored, 2 * 4);
        }
        // Fewer than three zones left: nothing.
        let two_zones: HashSet<KeeperId> = set
            .members()
            .into_iter()
            .filter(|m| m.zone.as_str() == "z0" || m.zone.as_str() == "z1")
            .map(|m| m.keeper)
            .collect();
        assert_eq!(set.choose(1, &two_zones), None);
    }

    /// S2: of a zone's two top candidates the less loaded wins, by
    /// `load / capacity`; a tie keeps the higher-ranked.
    #[test]
    fn choose_prefers_the_less_loaded_of_two() {
        let set = KeeperSet::ranked(vec![
            candidate(1, "a", 90, 100, 0),
            candidate(2, "a", 10, 100, 0),
            candidate(3, "b", 0, 1, 0),
            candidate(4, "c", 0, 1, 0),
        ]);
        for nonce in 0..64u128 {
            let chosen = set.choose(nonce, &HashSet::new()).unwrap();
            assert!(chosen.iter().any(|m| m.keeper == KeeperId(2)), "{nonce}");
        }
        // Equal load: the rendezvous winner, as before S2.
        let even = KeeperSet::new(vec![
            Member {
                keeper: KeeperId(1),
                zone: Zone::new("a").unwrap(),
            },
            Member {
                keeper: KeeperId(2),
                zone: Zone::new("a").unwrap(),
            },
            Member {
                keeper: KeeperId(3),
                zone: Zone::new("b").unwrap(),
            },
            Member {
                keeper: KeeperId(4),
                zone: Zone::new("c").unwrap(),
            },
        ]);
        let mut both = HashSet::new();
        for nonce in 0..64u128 {
            let chosen = even.choose(nonce, &HashSet::new()).unwrap();
            let in_a = chosen
                .iter()
                .find(|m| m.zone.as_str() == "a")
                .unwrap()
                .keeper;
            let first =
                if score64(nonce, &1u128.to_be_bytes()) >= score64(nonce, &2u128.to_be_bytes()) {
                    KeeperId(1)
                } else {
                    KeeperId(2)
                };
            assert_eq!(in_a, first);
            both.insert(in_a);
        }
        assert_eq!(both.len(), 2, "the rendezvous spreads ties");
    }

    /// S7: `choose` never returns a `Draining` candidate, even the only one
    /// of its zone or the least loaded.
    #[test]
    fn choose_never_returns_a_draining_keeper() {
        let mut draining = candidate(1, "a", 0, 100, 0);
        draining.state = HintState::Draining;
        let set = KeeperSet::ranked(vec![
            draining,
            candidate(2, "a", 99, 100, 0),
            candidate(3, "b", 0, 1, 0),
            candidate(4, "c", 0, 1, 0),
        ]);
        for nonce in 0..64u128 {
            let chosen = set.choose(nonce, &HashSet::new()).unwrap();
            assert!(chosen.iter().all(|m| m.keeper != KeeperId(1)), "{nonce}");
        }
        let mut alone = candidate(5, "d", 0, 1, 0);
        alone.state = HintState::Draining;
        let three = KeeperSet::ranked(vec![
            candidate(3, "b", 0, 1, 0),
            candidate(4, "c", 0, 1, 0),
            alone,
        ]);
        assert_eq!(
            three.choose(0, &HashSet::new()),
            None,
            "a draining zone is no zone"
        );
    }

    /// S2: only the best-ranked bucket of a zone is considered; once it is
    /// exhausted by exclusion the zone falls back to its next bucket.
    #[test]
    fn an_exhausted_zone_falls_back_to_the_next_bucket() {
        let set = KeeperSet::ranked(vec![
            candidate(1, "a", 99, 100, 0),
            candidate(2, "a", 0, 100, 1),
            candidate(3, "b", 0, 1, 0),
            candidate(4, "c", 0, 1, 0),
        ]);
        for nonce in 0..16u128 {
            let chosen = set.choose(nonce, &HashSet::new()).unwrap();
            assert!(
                chosen.iter().any(|m| m.keeper == KeeperId(1)),
                "rank 0 first"
            );
            let exclude = HashSet::from([KeeperId(1)]);
            let chosen = set.choose(nonce, &exclude).unwrap();
            assert!(
                chosen.iter().any(|m| m.keeper == KeeperId(2)),
                "then rank 1"
            );
        }
        let exclude = HashSet::from([KeeperId(1), KeeperId(2)]);
        assert_eq!(set.choose(0, &exclude), None);
    }
}

/// The storage domain a head names, if it names a segment (R88).
fn head_domain(head: &Head) -> Option<&DomainId> {
    match head {
        Head::Hot { genesis, .. } => Some(&genesis.domain),
        Head::End { cause: EndCause::Terminal { last: Some(last), .. }, .. }
        | Head::End { cause: EndCause::Moved { last: Some(last), .. }, .. } => Some(&last.domain),
        _ => head.checkpoint().map(|checkpoint| &checkpoint.genesis().domain),
    }
}
