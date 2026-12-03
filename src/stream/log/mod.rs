//! `log` (IDEAL draft 4 §13 module 1): keepers, segments, fence, query,
//! the head register and `seal` (`docs/endgame/SPEC-r4-authority.md` §2
//! to §4). The contract types live in `journal_contract::next::log`.
//!
//! - [`keeper`]: the per-keeper segment state machine.
//! - [`register`]: the head register on an object store (CAS by
//!   conditional put).
//! - [`port`]: how a [`Log`] reaches a keeper; [`memory`] provides
//!   in-process keepers with scripted faults.
//! - [`Log`]: one node's handle: `head`, `create`, `seal`, `append`,
//!   `query`, `read`, `fence`, `trim`, plus [`Log::fresh`] (the fresh-read
//!   loop of §4.1) and [`Log::reseal`] (the writer's self-seal, Q1(a)).
//!
//! **Safety needs no clock.** Silence (`q`), beacons and timeouts only
//! decide how fast things happen.

pub mod admission;
pub mod epoch;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzzing;
pub mod hints;
pub mod identity;
pub mod keeper;
#[cfg(test)]
mod law_tests;
pub mod memory;
pub mod net;
#[cfg(feature = "stream")]
pub mod node;
pub mod port;
pub mod recovery;
pub mod register;
pub mod rules;
pub mod store;
#[cfg(test)]
mod tests;
pub mod wire;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use journal_contract::BoxFuture;
use journal_contract::next::log::{
    Appended, BatchSeal, CellId, DbRef, Digest32, EMPTY_CHAIN, Feed, FenceCertificate, Head,
    HeadRecord, HeadVersion, IdentityVerifier, KeeperId, RootFetch, KeyDigest, LOG_FORMAT, LogApi, LogError, LogResult, Lsn,
    Member, Next, Page, PoolId, Predecessor, QUORUM, Query, Record, RootBasis, SegmentGenesis,
    SegmentId, SegmentRef, Signature, TimeWitness, Versioned, chain_base, chain_step,
    drop_admitted, feed_via, root_digest,
};
use journal_history::Signer;

pub use journal_contract::next::log::Fresh;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use keeper::{FloorSeal, SegRefusal, SegReply, SegRequest, SegState, TrimSeal, seal_verifies};
use port::{KeeperPort, PortError};
use register::{Condition, RegisterError, RegisterStore, head_key};

/// Most records one repair or read page carries.
const PAGE: u32 = 1024;

/// Genesis rounds before a seal settles for two live members of three.
const GENESIS_ATTEMPTS: usize = 4;

/// Timing of one [`Log`]. None of it decides safety.
#[derive(Clone, Debug)]
pub struct LogConfig {
    /// `q`: writer silence before a non-writer fence. Must equal the
    /// keepers' own `q`.
    pub quiet: Duration,
    /// `d_max`: the network delay bound assumed for liveness.
    pub delay_bound: Duration,
    /// An idle writer's beacon interval; at most `(q − d_max) / 2`, so one
    /// lost beacon plus a delay never makes a live writer look silent.
    pub beacon_interval: Duration,
    /// β: a commit with no append after it within β is beaconed.
    pub beacon_delay: Duration,
    /// One keeper call.
    pub call_timeout: Duration,
    /// Retries of one call on a lane before the member counts as lost.
    pub retries: u32,
    /// How long [`Log::fresh`] keeps trying before `Unavailable`.
    pub fresh_deadline: Duration,
}

impl LogConfig {
    /// Defaults for `q`: beacons every `q/3`, `d_max = q/10`.
    pub fn new(quiet: Duration) -> Self {
        Self {
            quiet,
            delay_bound: quiet / 10,
            beacon_interval: quiet / 3,
            beacon_delay: Duration::from_millis(1),
            call_timeout: Duration::from_secs(2),
            retries: 3,
            fresh_deadline: Duration::from_secs(5),
        }
    }

    /// The beacon bound (Q9): `2 · interval + d_max ≤ q`.
    pub fn validate(&self) -> Result<(), String> {
        if self.beacon_interval.is_zero() {
            return Err("beacon interval must be positive".into());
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

/// The keepers a node may place segments on: the eligible keeper hints
/// (`hints::keeper_set`), or a configured set. A segment takes one keeper
/// in each of three zones by rendezvous on its nonce (SPEC r4 §5.4).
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

/// What a fence recovered: the end `E`, the history's `last_masking` at
/// `E`, the chain digest at `E`, and the writer's seal of the batch ending
/// at `E` (`None` when the segment is empty).
struct Recovered {
    end: Lsn,
    masking: Lsn,
    chain: Digest32,
    seal: Option<BatchSeal>,
    /// The fence quorum's signed replies: `end` is their max `accepted`.
    certificate: FenceCertificate,
}

type Job = (SegRequest, oneshot::Sender<Result<SegReply, PortError>>);

/// The members of the segment a root basis sealed.
fn basis_members(basis: &RootBasis) -> Option<&[Member]> {
    basis.sealed_members()
}

/// Signs one batch seal with a segment key.
pub fn sign_seal(
    signer: &Signer,
    segment: SegmentId,
    last: Lsn,
    chain: Digest32,
    commit: Lsn,
) -> BatchSeal {
    BatchSeal {
        last,
        chain,
        commit,
        signature: Signature(signer.sign(&BatchSeal::message(segment, last, &chain, commit))),
    }
}

/// Signs one durable seal (a flush root's, [`Log::durable_seal`]) with a
/// segment key, under the durable context.
pub fn sign_durable_seal(
    signer: &Signer,
    segment: SegmentId,
    last: Lsn,
    chain: Digest32,
    commit: Lsn,
) -> BatchSeal {
    BatchSeal {
        last,
        chain,
        commit,
        signature: Signature(signer.sign(&BatchSeal::durable_message(segment, last, &chain, commit))),
    }
}

/// The prefix of `records` (laid after `chain`) that a verified writer
/// seal covers: readers check the same signature keepers do.
fn verified_prefix(
    segment: &SegmentRef,
    chain: Digest32,
    records: &[(Lsn, Record)],
    seals: &[BatchSeal],
) -> usize {
    let Some(first) = records.first().map(|(at, _)| *at) else {
        return 0;
    };
    let mut chains = Vec::with_capacity(records.len());
    let mut current = chain;
    for (_, record) in records {
        current = chain_step(&current, record);
        chains.push(current);
    }
    seals
        .iter()
        .filter(|seal| {
            seal.last >= first
                && chains.get((seal.last.0 - first.0) as usize) == Some(&seal.chain)
                && seal_verifies(&segment.genesis, segment.id, seal)
        })
        .map(|seal| (seal.last.0 - first.0 + 1) as usize)
        .max()
        .unwrap_or(0)
}

struct WriterState {
    /// The next position to append.
    next: Lsn,
    /// The chain digest at `next − 1`.
    chain: Digest32,
    /// The highest position known committed.
    commit: Lsn,
    /// Set once the writer must stop using the segment and self-seal.
    broken: Option<LogError>,
    beaconed: Lsn,
    last_activity: Instant,
    /// Untrimmed appends by epoch: `(day, last position)` runs, oldest
    /// first, the day from the earliest keeper witness of each batch.
    epochs: std::collections::VecDeque<(u32, Lsn)>,
    /// `(last, chain)` of every untrimmed batch this writer sealed, oldest
    /// first (at most [`MAX_BATCH_ENDS`]): what a [`TrimSeal`] can name.
    ends: std::collections::VecDeque<(Lsn, Digest32)>,
    /// Set once every predecessor in this segment's walk was sent its
    /// successor-signed floor ([`Log::trim`]).
    predecessors_sealed: bool,
}

/// Most batch ends a writer keeps for signing trims.
const MAX_BATCH_ENDS: usize = 1 << 16;

/// One segment this process writes: installed by its own winning CAS.
struct Writer {
    segment: SegmentRef,
    /// The segment key: its public half is `genesis.segment_key`.
    signer: Signer,
    state: Mutex<WriterState>,
    lanes: Vec<mpsc::UnboundedSender<Job>>,
    notify: Notify,
    stop: CancellationToken,
    degraded: AtomicBool,
}

impl Writer {
    fn mark(&self, error: LogError) {
        let mut state = self.state.lock();
        if state.broken.is_none() || error == LogError::Fenced {
            state.broken = Some(error);
        }
    }

    /// Queues `request` on every member's lane, in order.
    fn send(&self, request: &SegRequest) -> Vec<oneshot::Receiver<Result<SegReply, PortError>>> {
        self.lanes
            .iter()
            .map(|lane| {
                let (tx, rx) = oneshot::channel();
                let _ = lane.send((request.clone(), tx));
                rx
            })
            .collect()
    }
}

struct Inner {
    port: Arc<dyn KeeperPort>,
    registers: Arc<dyn RegisterStore>,
    keepers: Mutex<KeeperSet>,
    cell: CellId,
    pool: PoolId,
    config: LogConfig,
    writers: Mutex<HashMap<SegmentId, Arc<Writer>>>,
    /// Recorded ends of sealed segments this process learned.
    ends: Mutex<HashMap<SegmentId, Lsn>>,
    /// Checks keepers' fence replies: certificate chains to the cell CA.
    verifier: Arc<dyn IdentityVerifier>,
    /// The node's CA-bound identity: it signs node-attested floors
    /// ([`Log::seal_floor`]).
    identity: Mutex<Option<Arc<dyn identity::IdentitySigner>>>,
    /// Fetches a fork's parent root ([`Log::set_root_fetch`]).
    roots: Mutex<Option<Arc<dyn RootFetch>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for writer in self.writers.lock().values() {
            writer.stop.cancel();
        }
    }
}

/// One node's handle on the log tier: keepers through `port`, heads
/// through `registers`.
#[derive(Clone)]
pub struct Log {
    inner: Arc<Inner>,
}

fn refusal_error(refusal: SegRefusal) -> LogError {
    match refusal {
        SegRefusal::Fenced => LogError::Fenced,
        SegRefusal::NotWriter => LogError::NotWriter,
        SegRefusal::NotSilent { remaining_ms } => LogError::NotSilent { remaining_ms },
        SegRefusal::NotInScope => LogError::NotInScope,
        SegRefusal::Gap { accepted } => LogError::Gap { accepted },
        SegRefusal::Full => LogError::Full,
        SegRefusal::NotFound => LogError::NotFound,
        SegRefusal::FormatUnsupported => LogError::FormatUnsupported,
        SegRefusal::Trimmed { floor } => LogError::Trimmed { floor },
        SegRefusal::Forged => LogError::Corrupted,
        SegRefusal::Expired => LogError::Expired,
        SegRefusal::Punctured { .. } => LogError::Punctured,
        SegRefusal::NotMember
        | SegRefusal::Malformed
        | SegRefusal::Conflict { .. }
        | SegRefusal::NotFenced => LogError::Unavailable,
    }
}

fn register_error(error: RegisterError) -> LogError {
    match error {
        RegisterError::Busy => LogError::Busy,
        RegisterError::Lost | RegisterError::Ambiguous | RegisterError::Failed(_) => {
            LogError::Unavailable
        }
    }
}

fn random_nonce() -> u128 {
    uuid::Uuid::new_v4().as_u128()
}

/// Combines one quorum of query answers (SPEC r4 §2.5): a pure function
/// of the answers ([`rules::answer`]); `fenced` if any responder is.
fn combine(states: &[SegState]) -> Query {
    let answer = |s: &SegState| rules::Answer {
        fenced: s.fenced,
        accepted: s.accepted.0,
        commit_seen: s.commit.0,
        last_masking: s.last_masking.0,
    };
    let Some((first, rest)) = states.split_first() else {
        return Query {
            fenced: false,
            target: Lsn(0),
            commit: Lsn(0),
            last_masking: Lsn(0),
        };
    };
    let summary = rest
        .iter()
        .fold(rules::summary_of(answer(first)), |summary, s| {
            rules::summary_join(summary, answer(s))
        });
    let combined = rules::answer(summary);
    Query {
        fenced: combined.fenced,
        target: Lsn(combined.target),
        commit: Lsn(combined.commit),
        last_masking: Lsn(combined.last_masking),
    }
}

/// What a member's reply to an append means to the writer.
fn member_answer(
    reply: &Result<Result<SegReply, PortError>, oneshot::error::RecvError>,
    last: Lsn,
) -> rules::MemberAnswer {
    match reply {
        Ok(Ok(SegReply::Accepted { accepted, .. })) if *accepted >= last => {
            rules::MemberAnswer::Accepted
        }
        Ok(Ok(SegReply::Refused(SegRefusal::Fenced))) => rules::MemberAnswer::Fenced,
        Ok(Ok(SegReply::Refused(SegRefusal::NotFound))) => rules::MemberAnswer::NotFound,
        Ok(Ok(SegReply::Refused(SegRefusal::Expired))) => rules::MemberAnswer::Expired,
        _ => rules::MemberAnswer::Other,
    }
}

impl Log {
    /// A handle for the node behind `port`, in `{cell, pool}`.
    pub fn new(
        port: Arc<dyn KeeperPort>,
        registers: Arc<dyn RegisterStore>,
        keepers: KeeperSet,
        cell: CellId,
        pool: PoolId,
        config: LogConfig,
        verifier: Arc<dyn IdentityVerifier>,
    ) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            inner: Arc::new(Inner {
                port,
                registers,
                keepers: Mutex::new(keepers),
                cell,
                pool,
                config,
                writers: Mutex::default(),
                ends: Mutex::default(),
                verifier,
                identity: Mutex::default(),
                roots: Mutex::default(),
            }),
        })
    }

    /// The verifier of keepers' CA-bound identities this log checks fence
    /// certificates with.
    pub fn verifier(&self) -> &dyn IdentityVerifier {
        self.inner.verifier.as_ref()
    }

    /// Sets the node identity [`Log::seal_floor`] signs with (its
    /// certificate names the node role in this `{cell, pool}`).
    pub fn set_identity(&self, identity: Arc<dyn identity::IdentitySigner>) {
        *self.inner.identity.lock() = Some(identity);
    }

    /// Sets the hook that fetches a parent database's immutable root by
    /// digest. `adopt` of a fork child and `seal` from a fork child's `Cold`
    /// head check the parent root through it; while it is unset they
    /// refuse with `RootUnavailable`.
    pub fn set_root_fetch(&self, roots: Arc<dyn RootFetch>) {
        *self.inner.roots.lock() = Some(roots);
    }

    fn check_fork_parent(&self, basis: &RootBasis) -> LogResult<()> {
        let roots = self.inner.roots.lock().clone();
        journal_contract::next::log::check_fork_parent(basis, roots.as_deref())
    }

    /// This node's key digest.
    pub fn key(&self) -> KeyDigest {
        self.inner.port.key()
    }

    pub fn config(&self) -> &LogConfig {
        &self.inner.config
    }

    /// Replaces the keepers new segments are placed on, from fresh hints
    /// (`hints::keeper_set`). Hints are liveness only: segments already
    /// placed keep their members.
    pub fn set_keepers(&self, keepers: KeeperSet) {
        *self.inner.keepers.lock() = keepers;
    }

    fn scoped(&self, db: &DbRef) -> LogResult<()> {
        if db.cell == self.inner.cell && db.pool == self.inner.pool {
            Ok(())
        } else {
            Err(LogError::NotInScope)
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

    async fn read_head(&self, db: &DbRef) -> LogResult<Option<(HeadRecord, register::Tag)>> {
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
        let record = HeadRecord::decode(&bytes).ok_or(LogError::FormatUnsupported)?;
        if &record.db != db {
            return Err(LogError::Corrupted);
        }
        Ok(Some((record, tag)))
    }

    /// The head, by a strongly consistent read. A cached `Cold` must never
    /// serve a fresh read; this never caches.
    pub async fn head(&self, db: &DbRef) -> LogResult<Option<Versioned<Head>>> {
        self.scoped(db)?;
        Ok(self.read_head(db).await?.map(|(record, _)| Versioned {
            value: record.head,
            version: record.version,
        }))
    }

    /// Writes `record` with `condition`; settles an ambiguous put by
    /// re-reading the nonce. `Ok(true)` won, `Ok(false)` lost.
    async fn put_head(&self, record: &HeadRecord, condition: Condition) -> LogResult<bool> {
        let key = head_key(&record.db);
        match self
            .inner
            .registers
            .put(&key, Bytes::from(record.bytes()), condition)
            .await
        {
            Ok(_) => Ok(true),
            Err(RegisterError::Lost) => Ok(false),
            Err(RegisterError::Ambiguous) => {
                for _ in 0..4 {
                    match self.read_head(&record.db).await {
                        Ok(Some((current, _))) => {
                            return if current.nonce == record.nonce {
                                Ok(true)
                            } else if current.version >= record.version {
                                Ok(false)
                            } else {
                                // Unchanged: the put has not landed (yet).
                                Err(LogError::Unavailable)
                            };
                        }
                        Ok(None) => return Err(LogError::Unavailable),
                        Err(LogError::Busy) => tokio::time::sleep(Duration::from_millis(20)).await,
                        Err(error) => return Err(error),
                    }
                }
                Err(LogError::Unavailable)
            }
            Err(error) => Err(register_error(error)),
        }
    }

    /// Creates `head = Cold{root, through: 0}` create-only.
    pub async fn create(&self, db: &DbRef, root: Bytes) -> LogResult<Versioned<Head>> {
        self.adopt(db, root, Lsn(0), EMPTY_CHAIN, RootBasis::Empty, Lsn(0), HeadVersion(0))
            .await
    }

    /// Creates `head = Cold{root, through, chain, basis, last_masking}`
    /// create-only: a pool move's successor rebuilt from the old pool's
    /// `End{root, end, chain, basis}`, or a fork's `ForkRoot` (which carries
    /// the `ForkBasis` and its cap) on a `RootBasis::Fork{parent, prev, cap}`
    /// with `through = cap`. The basis must
    /// admit `through` and `chain` (`Head::check_basis`).
    /// The head is written at `after + 1` (the old `End`'s version for a pool
    /// move, `HeadVersion(0)` for a fork).
    #[allow(clippy::too_many_arguments)]
    pub async fn adopt(
        &self,
        db: &DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> LogResult<Versioned<Head>> {
        self.scoped(db)?;
        let record = HeadRecord {
            db: db.clone(),
            // `after + 1`: a pool move continues the old pool's versions,
            // so the same database id never reuses one.
            version: HeadVersion(after.0.checked_add(1).ok_or(LogError::Corrupted)?),
            nonce: random_nonce(),
            head: Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking: last_masking.min(through),
            },
        };
        // The receiver checks the basis: the old end's fence certificate,
        // a fork's parent root and leaves, or create's empty root.
        record.head.check_basis(self.verifier())?;
        // Fail early: a fork child's parent root is fetched and checked
        // before the child exists.
        if let Head::Cold { basis, .. } = &record.head {
            self.check_fork_parent(basis)?;
        }
        if self.put_head(&record, Condition::Absent).await? {
            Ok(Versioned {
                value: record.head,
                version: record.version,
            })
        } else {
            Err(LogError::Exists)
        }
    }

    // ---- seal ---------------------------------------------------------

    /// The only authority act (SPEC r4 §3.2): fence and recover the head's
    /// segment, prepare `next`, CAS the head from `expected`.
    pub async fn seal(
        &self,
        db: &DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> LogResult<Versioned<Head>> {
        self.scoped(db)?;
        // S0: a strongly consistent read; the CAS is conditioned on it.
        let (current, tag) = self.read_head(db).await?.ok_or(LogError::NotFound)?;
        if current.version != expected {
            return Err(LogError::Moved {
                current: Box::new(Versioned {
                    value: current.head,
                    version: current.version,
                }),
            });
        }
        if let Next::Hot { writer, .. } = &next
            && *writer != self.key()
        {
            return Err(LogError::NotWriter);
        }
        // A checkpoint names a flush root of the Hot segment being sealed,
        // checked before anything is fenced (and against `E` once
        // recovered).
        let checkpoint = match (&next, &current.head) {
            (
                Next::Hot {
                    checkpoint: Some(root),
                    ..
                },
                Head::Hot { genesis, .. },
            ) => {
                root.check(genesis)?;
                Some(Box::new(journal_contract::next::log::Checkpoint::of(*root, genesis)))
            }
            (
                Next::Hot {
                    checkpoint: Some(_),
                    ..
                },
                _,
            ) => return Err(LogError::InvalidBasis),
            _ => None,
        };
        // A declared loss needs evidence that a quorum of the segment's
        // members is gone; evidence comes only with `lost`.
        // A loss is declared of a hot segment only.
        if let Next::End {
            lost,
            evidence,
            durable,
            root,
            ..
        } = &next
        {
            let covered = match (&current.head, evidence) {
                (Head::Hot { genesis, .. }, Some(evidence)) => evidence.covers(&genesis.members),
                (_, _) => false,
            };
            if *lost != evidence.is_some() || (*lost && !covered) {
                return Err(LogError::UnprovenLoss);
            }
            // A durable root comes only with a declared loss, is a
            // committed batch end its segment's writer signed, and is the
            // root the End records. Checked before anything is fenced.
            if let Some(durable) = durable {
                let named = match &current.head {
                    Head::Hot { genesis, .. } => durable.check(genesis).is_ok(),
                    _ => false,
                };
                if !*lost || !named || !root.as_deref().is_some_and(|r| durable.names(r)) {
                    return Err(LogError::InvalidBasis);
                }
            }
        }
        // S1 to S4: fence and recover.
        let (loss_evidence, durable) = match &next {
            Next::End {
                lost: true,
                evidence: Some(evidence),
                durable,
                ..
            } => (Some(evidence.clone()), *durable),
            _ => (None, None),
        };
        let declared_loss = loss_evidence.is_some();
        let mut recovered = true;
        let (end, masking, recovered_chain, basis, predecessor, hot) = match &current.head {
            Head::End { .. } => return Err(LogError::Ended),
            Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking,
            } => {
                // A cold head's basis must hold before anything continues
                // from it: a stripped or orphan root is refused.
                current.head.check_basis(self.verifier())?;
                // A fork child's first move off `Cold` checks its parent
                // root (fail closed without a hook).
                self.check_fork_parent(basis)?;
                (
                    *through,
                    *last_masking,
                    *chain,
                    basis.clone(),
                    Predecessor::Root {
                        digest: root_digest(root),
                        through: *through,
                        chain: *chain,
                        basis: basis.clone(),
                    },
                    None,
                )
            }
            Head::Hot { genesis, .. } => {
                let segment = &SegmentRef::new(genesis.clone());
                if let Some(writer) = self.inner.writers.lock().get(&segment.id) {
                    writer.mark(LogError::Fenced);
                }
                match self.fence_recover(segment).await {
                    // A quorum answered: nothing is lost. The declaration
                    // is refused and nothing is written; the caller seals
                    // or fails over normally (same database).
                    Ok(_) if declared_loss => return Err(LogError::NotLost),
                    Ok(Recovered { end, .. })
                        if checkpoint.as_ref().is_some_and(|c| c.root.through > end) =>
                    {
                        return Err(LogError::InvalidBasis);
                    }
                    Ok(Recovered {
                        end,
                        masking,
                        chain,
                        seal,
                        certificate,
                    }) => (
                        end,
                        masking,
                        chain,
                        RootBasis::sealed(segment, end, certificate.clone()),
                        Predecessor::Segment {
                            id: segment.id,
                            base: segment.genesis.base,
                            end,
                            members: segment.genesis.members.clone(),
                            chain,
                            seal,
                            fence: certificate,
                            checkpoint,
                        },
                        Some(segment.clone()),
                    ),
                    // The declared exception to S2: no quorum fence. The
                    // minority that answered signs what it holds.
                    Err(LogError::Unavailable) if declared_loss => {
                        recovered = false;
                        let certificate = self.fence_minority(segment).await;
                        // The newest durable root, when declared, is what
                        // survives; else nothing of the segment does.
                        let (end, chain, masking) = match &durable {
                            Some(d) => (d.through, d.chain, d.last_masking),
                            None => (
                                segment.genesis.floor(),
                                chain_base(segment.id),
                                segment.genesis.masking_base,
                            ),
                        };
                        let evidence = loss_evidence.clone().ok_or(LogError::UnprovenLoss)?;
                        let basis = RootBasis::lost(segment, certificate, evidence, durable);
                        basis.check(end, &chain, self.verifier())?;
                        (
                            end,
                            masking,
                            chain,
                            basis,
                            Predecessor::Empty,
                            Some(segment.clone()),
                        )
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        // S5 to S7: prepare.
        let mut prepared = None;
        let value = match next {
            Next::Hot { writer, .. } => {
                let (segment, signer) = self.prepare(db, end, predecessor, masking).await?;
                // Before its first append (here: before its CAS), the new
                // writer checks the recorded end against what the old
                // writer signed.
                if let Some(old) = &hot
                    && let Err(error) = self.admit(&segment.genesis, old).await
                {
                    self.abandon(&segment).await;
                    return Err(error);
                }
                prepared = Some((segment.clone(), signer));
                Head::Hot {
                    segment: segment.id,
                    writer,
                    genesis: segment.genesis.clone(),
                }
            }
            Next::Cold {
                root,
                through,
                chain,
                leaves,
                last_masking,
            } => {
                // S6, split: exact from Hot; strictly forward from Cold, by
                // the folded leaves on top of the parked root.
                let basis = if let Head::Cold { root: prev, .. } = &current.head {
                    RootBasis::fold(prev, end, recovered_chain, basis, through, chain, leaves)?
                } else {
                    if through < end {
                        return Err(LogError::TailBeyondRoot { end });
                    }
                    if through > end {
                        return Err(LogError::RootBeyondTail { end });
                    }
                    // The root's chain is the recovered chain at `E`: the
                    // anchor of history proofs below the root.
                    if chain != recovered_chain {
                        return Err(LogError::ChainMismatch {
                            chain: recovered_chain,
                        });
                    }
                    if !leaves.is_empty() {
                        return Err(LogError::InvalidBasis);
                    }
                    // From Hot: the fenced segment and its certificate.
                    basis
                };
                Head::Cold {
                    root,
                    through,
                    chain,
                    basis,
                    last_masking: last_masking.max(masking).min(through),
                }
            }
            Next::End {
                root: given,
                successor,
                lost: _,
                evidence: _,
                durable: _,
            } => Head::End {
                end,
                root: given.or_else(|| match &current.head {
                    Head::Cold { root, .. } => Some(root.clone()),
                    _ => None,
                }),
                chain: recovered_chain,
                // A loss is recorded only when no quorum answered: a
                // declared loss whose fence reached a quorum lost nothing
                // and records the recovered end.
                lost: basis.is_lost(),
                basis,
                successor,
                // The recovered segment's, or the parked root's (`masking`
                // is the head's `last_masking` when cold).
                last_masking: masking,
            },
        };
        // S8: the decision.
        let record = HeadRecord {
            db: db.clone(),
            version: HeadVersion(current.version.0 + 1),
            nonce: random_nonce(),
            head: value,
        };
        let won = match self.put_head(&record, Condition::Matches(tag)).await {
            Ok(won) => won,
            Err(error) => {
                if let Some((segment, _)) = &prepared {
                    self.abandon(segment).await;
                }
                return Err(error);
            }
        };
        if !won {
            if let Some((segment, _)) = &prepared {
                self.abandon(segment).await;
            }
            let now = match self.read_head(db).await {
                Ok(Some((record, _))) => record,
                _ => current,
            };
            return Err(LogError::Moved {
                current: Box::new(Versioned {
                    value: now.head,
                    version: now.version,
                }),
            });
        }
        if let Some(old) = hot {
            if recovered {
                self.inner.ends.lock().insert(old.id, end);
            }
            let writer = self.inner.writers.lock().remove(&old.id);
            if let Some(writer) = writer {
                writer.stop.cancel();
                // A writer that parks signs its own floor at `E` right
                // after its CAS: the root covers it exactly. If it dies
                // first, any in-scope node attests it (`seal_floor`).
                // The floor carries the head's basis: it proves the seal,
                // so it covers the members' copies above `E` too.
                let basis = match &record.head {
                    Head::Cold { basis, .. } => Some(basis),
                    Head::End {
                        root, lost, basis, ..
                    } if root.is_some() && !lost => Some(basis),
                    _ => None,
                };
                if let Some(basis) = basis
                    && recovered
                {
                    let seal = FloorSeal::parked(&writer.signer, old.id, end, recovered_chain, basis.clone());
                    let _ = futures::future::join_all(old.genesis.members.iter().map(|m| {
                        self.call(
                            m.keeper,
                            SegRequest::Floor {
                                segment: old.id,
                                seal: seal.clone(),
                            },
                        )
                    }))
                    .await;
                }
            }
        }
        // W: a writer appends only to a segment it installed, and installs
        // only after it observed its own CAS succeed.
        if let Some((segment, signer)) = prepared
            && rules::installs(true, won)
        {
            self.install(segment, signer);
        }
        Ok(Versioned {
            value: record.head,
            version: record.version,
        })
    }

    /// Q1(a): the writer's self-seal. If the head names a segment of this
    /// key, seal it onto fresh members with this node as writer.
    pub async fn reseal(&self, db: &DbRef) -> LogResult<Versioned<Head>> {
        let head = self.head(db).await?.ok_or(LogError::NotFound)?;
        match &head.value {
            Head::Hot { writer, .. } if *writer == self.key() => {
                self.seal(db, head.version, Next::Hot { writer: self.key(), checkpoint: None })
                    .await
            }
            _ => Err(LogError::NotWriter),
        }
    }

    /// Whether the writer must self-seal its segment: a member fenced it or
    /// was lost.
    pub fn needs_reseal(&self, segment: SegmentId) -> bool {
        self.inner.writers.lock().get(&segment).is_some_and(|w| {
            rules::needs_reseal(
                w.state.lock().broken.is_some(),
                w.degraded.load(Ordering::Relaxed),
            )
        })
    }

    /// The writer's seal of the committed batch that ends exactly at
    /// `through`, with its current commit index, under the durable context
    /// (never a batch seal): what a flush root at
    /// `through` keeps as [`journal_contract::next::log::DurableRoot::seal`],
    /// so a later declared loss can keep the root with no keeper. Call it
    /// once the root is durable and before the trim through it (a trim
    /// keeps only the newest batch end at or below `through`).
    /// `NotWriter` unless this process writes `segment`; `NotFound` if
    /// `through` is not a batch end it still holds; `Unavailable` while
    /// `through` is not yet committed.
    pub fn durable_seal(&self, segment: &SegmentRef, through: Lsn) -> LogResult<BatchSeal> {
        let writer = self
            .inner
            .writers
            .lock()
            .get(&segment.id)
            .cloned()
            .ok_or(LogError::NotWriter)?;
        let state = writer.state.lock();
        let (last, chain) = state
            .ends
            .iter()
            .find(|(last, _)| *last == through)
            .copied()
            .ok_or(LogError::NotFound)?;
        if state.commit < last {
            return Err(LogError::Unavailable);
        }
        Ok(sign_durable_seal(&writer.signer, segment.id, last, chain, state.commit))
    }

    /// A loser fences its own prepared segment: hygiene, never safety (its
    /// segment is empty by the writer rule).
    async fn abandon(&self, segment: &SegmentRef) {
        let calls = segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Fence {
                    segment: segment.id,
                },
            )
        });
        futures::future::join_all(calls).await;
    }

    /// The new writer's check of a successor genesis (phase 2 step 0):
    /// the recorded end `E` must be what the predecessor's writer signed
    /// (its chain digest and the seal of the batch ending at `E`), and no
    /// lower than the highest commit index the predecessor's writer signed
    /// that a quorum of its members reports. A buggy fencer then cannot
    /// truncate acknowledged writes. `Corrupted` refuses.
    async fn admit(&self, genesis: &SegmentGenesis, old: &SegmentRef) -> LogResult<()> {
        let Predecessor::Segment {
            id,
            end,
            chain,
            seal,
            fence,
            ..
        } = &genesis.predecessor
        else {
            return Ok(());
        };
        if *id != old.id {
            return Err(LogError::Corrupted);
        }
        // `E` is the fence quorum's max `accepted`, with its chain.
        fence.admits(old, *end, chain, false, self.verifier())?;
        let bound = match seal {
            None => *end == old.genesis.floor() && *chain == chain_base(old.id),
            Some(seal) => {
                seal.last == *end
                    && seal.chain == *chain
                    && seal_verifies(&old.genesis, old.id, seal)
            }
        };
        if !bound {
            return Err(LogError::Corrupted);
        }
        let replies = futures::future::join_all(
            old.genesis
                .members
                .iter()
                .map(|m| self.call(m.keeper, SegRequest::Query { segment: old.id })),
        )
        .await;
        let mut answered = 0;
        let mut signed = Lsn(0);
        for reply in replies {
            if let Ok(SegReply::State(state) | SegReply::Fenced(state)) = reply {
                answered += 1;
                if let Some(seal) = state.signed
                    && seal_verifies(&old.genesis, old.id, &seal)
                {
                    signed = signed.max(seal.commit);
                }
            }
        }
        if answered < QUORUM {
            return Err(LogError::Unavailable);
        }
        if signed > *end {
            return Err(LogError::Corrupted);
        }
        Ok(())
    }

    /// Creates a genesis at three members, re-choosing a member that fails.
    /// Returns the segment and its fresh segment key.
    async fn prepare(
        &self,
        db: &DbRef,
        end: Lsn,
        predecessor: Predecessor,
        masking: Lsn,
    ) -> LogResult<(SegmentRef, Signer)> {
        let (signer, _) = Signer::generate();
        let mut exclude = HashSet::new();
        let mut last_error = LogError::Unavailable;
        // One nonce: a member that fails is replaced by the next candidate
        // of its zone, the other picks stay (SPEC r4 §5.4).
        let nonce = random_nonce();
        for attempt in 0..GENESIS_ATTEMPTS {
            let Some(members) = self.inner.keepers.lock().choose(nonce, &exclude) else {
                return Err(last_error);
            };
            let genesis = SegmentGenesis {
                format: LOG_FORMAT,
                db: db.clone(),
                writer: self.key(),
                writer_node: self.inner.port.node(),
                segment_key: signer.public_key(),
                base: Lsn(end.0 + 1),
                predecessor: predecessor.clone(),
                members: members.clone(),
                masking_base: masking,
                nonce,
            };
            let replies = futures::future::join_all(members.iter().map(|m| {
                self.call(
                    m.keeper,
                    SegRequest::Genesis {
                        genesis: genesis.clone(),
                    },
                )
            }))
            .await;
            let mut created = 0;
            for (member, reply) in members.iter().zip(replies) {
                match reply {
                    Ok(SegReply::Created) => created += 1,
                    Ok(SegReply::Refused(SegRefusal::NotInScope)) => {
                        return Err(LogError::NotInScope);
                    }
                    Ok(SegReply::Refused(refusal)) => {
                        last_error = refusal_error(refusal);
                        exclude.insert(member.keeper);
                    }
                    _ => {
                        exclude.insert(member.keeper);
                    }
                }
            }
            if created == members.len() || (attempt + 1 == GENESIS_ATTEMPTS && created >= QUORUM) {
                return Ok((SegmentRef::new(genesis), signer));
            }
        }
        Err(last_error)
    }

    /// Starts writing `segment`: one ordered lane per member and a beacon
    /// task. Only after this process saw its own CAS succeed.
    fn install(&self, segment: SegmentRef, signer: Signer) {
        let stop = CancellationToken::new();
        let lanes = segment
            .genesis
            .members
            .iter()
            .map(|member| {
                let (tx, rx) = mpsc::unbounded_channel::<Job>();
                tokio::spawn(lane(
                    self.inner.port.clone(),
                    self.inner.config.clone(),
                    member.keeper,
                    rx,
                    stop.clone(),
                ));
                tx
            })
            .collect();
        let floor = segment.genesis.floor();
        let writer = Arc::new(Writer {
            segment: segment.clone(),
            signer,
            state: Mutex::new(WriterState {
                next: segment.genesis.base,
                chain: chain_base(segment.id),
                commit: floor,
                broken: None,
                beaconed: floor,
                last_activity: Instant::now(),
                epochs: std::collections::VecDeque::new(),
                ends: std::collections::VecDeque::new(),
                predecessors_sealed: false,
            }),
            lanes,
            notify: Notify::new(),
            stop,
            degraded: AtomicBool::new(false),
        });
        tokio::spawn(beacons(writer.clone(), self.inner.config.clone()));
        self.inner.writers.lock().insert(segment.id, writer);
    }

    // ---- fence --------------------------------------------------------

    /// Fence at a quorum, recover `E` and the history's `last_masking` at
    /// `E`, and re-replicate `(base .. E]` to a quorum (SPEC r4 §2.4). A
    /// fence that reaches only a minority refuses and decides nothing.
    async fn fence_recover(&self, segment: &SegmentRef) -> LogResult<Recovered> {
        let members = &segment.genesis.members;
        let replies = futures::future::join_all(members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Fence {
                    segment: segment.id,
                },
            )
        }))
        .await;
        let mut fenced: Vec<(KeeperId, SegState)> = Vec::new();
        let mut silent = None;
        let mut out_of_scope = 0;
        let mut reached = 0;
        for (member, reply) in members.iter().zip(replies) {
            reached += usize::from(reply.is_ok());
            match reply {
                Ok(SegReply::Fenced(state)) => fenced.push((member.keeper, state)),
                Ok(SegReply::Refused(SegRefusal::NotSilent { remaining_ms })) => {
                    silent = Some(silent.unwrap_or(0).max(remaining_ms));
                }
                Ok(SegReply::Refused(SegRefusal::NotInScope)) => out_of_scope += 1,
                _ => {}
            }
        }
        if fenced.len() < QUORUM {
            // A minority: refuse and decide nothing, whatever it said.
            return Err(if reached < QUORUM {
                LogError::Unavailable
            } else if out_of_scope >= QUORUM {
                LogError::NotInScope
            } else if let Some(remaining_ms) = silent {
                LogError::NotSilent { remaining_ms }
            } else {
                LogError::Unavailable
            });
        }
        let end = fenced
            .iter()
            .map(|(_, s)| s.accepted)
            .max()
            .unwrap_or(segment.genesis.floor());
        let masking = fenced
            .iter()
            .map(|(_, s)| s.last_masking)
            .max()
            .unwrap_or(segment.genesis.masking_base)
            .min(end);
        let (source, tip) = fenced
            .iter()
            .find(|(_, s)| s.accepted == end)
            .map(|(k, s)| (*k, s.tip))
            .expect("the max is held by some responder");
        // `E` is bound to the writer's seal of the batch ending there.
        let (chain, seal) = if end == segment.genesis.floor() {
            (chain_base(segment.id), None)
        } else {
            match tip {
                Some(seal)
                    if seal.last == end && seal_verifies(&segment.genesis, segment.id, &seal) =>
                {
                    (seal.chain, Some(seal))
                }
                _ => return Err(LogError::Corrupted),
            }
        };
        // The fence certificate: the quorum's signed replies. `E` and its
        // chain must be exactly the certificate's (SPEC r4 §7.1 step 6).
        let certificate = FenceCertificate {
            replies: fenced
                .iter()
                .filter_map(|(keeper, state)| state.signed_fenced(*keeper))
                .collect(),
        };
        certificate.admits(segment, end, &chain, false, self.verifier())?;
        let mut holding = fenced.iter().filter(|(_, s)| s.accepted == end).count();
        for (keeper, state) in fenced.iter().filter(|(_, s)| s.accepted < end) {
            if holding >= QUORUM {
                break;
            }
            if self
                .repair(segment.id, source, *keeper, state.accepted, end)
                .await
            {
                holding += 1;
            }
        }
        // The third member, if the quorum still lacks the tail.
        if holding < QUORUM
            && let Some(third) = members
                .iter()
                .find(|m| !fenced.iter().any(|(k, _)| *k == m.keeper))
            && let Ok(SegReply::Fenced(state)) = self
                .call(
                    third.keeper,
                    SegRequest::Fence {
                        segment: segment.id,
                    },
                )
                .await
            && (state.accepted >= end
                || self
                    .repair(segment.id, source, third.keeper, state.accepted, end)
                    .await)
        {
            holding += 1;
        }
        if holding < QUORUM {
            return Err(LogError::Unavailable);
        }
        Ok(Recovered {
            end,
            masking,
            chain,
            seal,
            certificate,
        })
    }

    /// A declared loss's certificate: the signed fence replies of whatever
    /// members still answer (fewer than a quorum).
    async fn fence_minority(&self, segment: &SegmentRef) -> FenceCertificate {
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Fence {
                    segment: segment.id,
                },
            )
        }))
        .await;
        FenceCertificate {
            replies: segment
                .genesis
                .members
                .iter()
                .zip(replies)
                .filter_map(|(member, reply)| match reply {
                    Ok(SegReply::Fenced(state)) => state.signed_fenced(member.keeper),
                    _ => None,
                })
                .collect(),
        }
    }

    /// Copies `(from_accepted, end]` from `source` to the fenced `target`.
    async fn repair(
        &self,
        segment: SegmentId,
        source: KeeperId,
        target: KeeperId,
        mut have: Lsn,
        end: Lsn,
    ) -> bool {
        while have < end {
            // Gather pages until they reach a batch the writer sealed: the
            // target accepts records only up to a seal.
            let mut records: Vec<Record> = Vec::new();
            let mut seals: Vec<BatchSeal> = Vec::new();
            let mut next = Lsn(have.0 + 1);
            while next <= end && seals.is_empty() {
                let want = u32::try_from((end.0 - next.0 + 1).min(u64::from(PAGE))).unwrap_or(PAGE);
                let (page, page_seals) = match self
                    .call(
                        source,
                        SegRequest::Read {
                            segment,
                            from: next,
                            max: want,
                        },
                    )
                    .await
                {
                    Ok(SegReply::Records { records, seals, .. }) if !records.is_empty() => {
                        (records, seals)
                    }
                    _ => return false,
                };
                if page[0].0 != next {
                    return false;
                }
                for (at, record) in page.into_iter().take_while(|(at, _)| *at <= end) {
                    next = Lsn(at.0 + 1);
                    records.push(record);
                }
                seals.extend(page_seals.into_iter().filter(|seal| seal.last <= end));
            }
            match self
                .call(
                    target,
                    SegRequest::Repair {
                        segment,
                        at: Lsn(have.0 + 1),
                        records,
                        seals,
                    },
                )
                .await
            {
                Ok(SegReply::State(state)) if state.accepted > have => {
                    have = state.accepted.min(end)
                }
                _ => return false,
            }
        }
        true
    }

    /// Fence `segment` and recover its end (for hygiene timers and tests;
    /// a seal fences by itself).
    pub async fn fence(&self, segment: &SegmentRef) -> LogResult<FenceCertificate> {
        self.scoped(segment.db())?;
        if let Some(writer) = self.inner.writers.lock().get(&segment.id) {
            writer.mark(LogError::Fenced);
        }
        Ok(self.fence_recover(segment).await?.certificate)
    }

    // ---- append -------------------------------------------------------

    /// Appends a batch at `at` (the next position). Only a segment this
    /// process installed by its own CAS. Returns the last position once a
    /// quorum accepted it. After a member refused `Fenced` or was lost, the
    /// next append refuses and the writer self-seals ([`Log::reseal`]).
    pub async fn append(
        &self,
        segment: &SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> LogResult<Appended> {
        let writer = self
            .inner
            .writers
            .lock()
            .get(&segment.id)
            .cloned()
            .ok_or(LogError::NotWriter)?;
        if records.len() > journal_contract::MAX_APPEND_RECORDS {
            return Err(LogError::TooLarge {
                max: journal_contract::MAX_APPEND_RECORDS,
            });
        }
        let (last, receivers) = {
            let mut state = writer.state.lock();
            // W: only an installed writer (found above) that no member broke.
            let degraded = writer.degraded.load(Ordering::Relaxed);
            if !rules::writer_may_append(true, state.broken.is_some(), degraded) {
                return Err(state.broken.clone().unwrap_or(LogError::Unavailable));
            }
            if at != state.next {
                return Err(LogError::Gap {
                    accepted: Lsn(state.next.0 - 1),
                });
            }
            if records.is_empty() {
                return Ok(Appended {
                    end: Lsn(at.0 - 1),
                    witnessed: TimeWitness::default(),
                });
            }
            let last = Lsn(at.0 + records.len() as u64 - 1);
            state.chain = records
                .iter()
                .fold(state.chain, |chain, record| chain_step(&chain, record));
            state.next = Lsn(last.0 + 1);
            state.last_activity = Instant::now();
            let seal = sign_seal(&writer.signer, segment.id, last, state.chain, state.commit);
            if state.ends.len() == MAX_BATCH_ENDS {
                state.ends.pop_front();
            }
            let chain = state.chain;
            state.ends.push_back((last, chain));
            let request = SegRequest::Append {
                segment: segment.id,
                at,
                records,
                seal,
            };
            (last, writer.send(&request))
        };
        let mut pending: FuturesUnordered<_> = receivers
            .into_iter()
            .zip(segment.genesis.members.iter().map(|m| m.keeper))
            .map(|(receiver, keeper)| async move { (keeper, receiver.await) })
            .collect();
        let mut acks = Vec::new();
        let mut fenced = false;
        let mut expired = false;
        while let Some((keeper, reply)) = pending.next().await {
            match rules::break_on(member_answer(&reply, last)) {
                None => {
                    if let Ok(Ok(SegReply::Accepted { witnessed_us, .. })) = reply {
                        acks.push((keeper, witnessed_us));
                    }
                }
                Some(rules::Break::Fenced) => fenced = true,
                // An expired segment (`NotFound` or its tombstone): the
                // writer self-seals as for a fence (SPEC r4 §5.5).
                Some(rules::Break::Expired) => expired = true,
                Some(rules::Break::Degraded) => writer.degraded.store(true, Ordering::Relaxed),
            }
            if acks.len() >= QUORUM {
                break;
            }
        }
        if !pending.is_empty() {
            let rest = Arc::downgrade(&writer);
            tokio::spawn(async move {
                while let Some((_, reply)) = pending.next().await {
                    let Some(writer) = rest.upgrade() else { return };
                    // A late answer: any `Accepted` counts as no break.
                    match rules::break_on(member_answer(&reply, Lsn(0))) {
                        None => {}
                        Some(rules::Break::Fenced) => writer.mark(LogError::Fenced),
                        Some(rules::Break::Expired) => writer.mark(LogError::Expired),
                        Some(rules::Break::Degraded) => {
                            writer.degraded.store(true, Ordering::Relaxed)
                        }
                    }
                }
            });
        }
        if fenced {
            writer.mark(LogError::Fenced);
        } else if expired {
            writer.mark(LogError::Expired);
        }
        if acks.len() >= QUORUM {
            let witnessed = TimeWitness::of(acks);
            let mut state = writer.state.lock();
            state.commit = state.commit.max(last);
            let day = epoch::day_of(witnessed.lo);
            match state.epochs.back_mut() {
                Some((held, end)) if *held >= day => *end = (*end).max(last),
                _ => state.epochs.push_back((day, last)),
            }
            drop(state);
            writer.notify.notify_one();
            Ok(Appended {
                end: last,
                witnessed,
            })
        } else {
            let error = if fenced {
                LogError::Fenced
            } else if expired {
                LogError::Expired
            } else {
                LogError::Unavailable
            };
            writer.mark(error.clone());
            Err(error)
        }
    }

    // ---- query and reads ----------------------------------------------

    /// One fresh-read query (SPEC r4 §2.5, Q1(b)): asks all three members
    /// and answers from an all-unfenced quorum if one answers; otherwise,
    /// once every member has answered or failed, from all responders with
    /// `fenced` if any is.
    pub async fn query(&self, segment: &SegmentRef) -> LogResult<Query> {
        self.scoped(segment.db())?;
        let mut pending: FuturesUnordered<_> = segment
            .genesis
            .members
            .iter()
            .map(|m| {
                self.call(
                    m.keeper,
                    SegRequest::Query {
                        segment: segment.id,
                    },
                )
            })
            .collect();
        let mut states = Vec::new();
        let (mut not_found, mut out_of_scope) = (0, 0);
        while let Some(reply) = pending.next().await {
            match reply {
                Ok(SegReply::State(state)) | Ok(SegReply::Fenced(state)) => states.push(state),
                Ok(SegReply::Refused(SegRefusal::NotFound)) => not_found += 1,
                Ok(SegReply::Refused(SegRefusal::NotInScope)) => out_of_scope += 1,
                _ => {}
            }
            let unfenced: Vec<SegState> = states.iter().filter(|s| !s.fenced).cloned().collect();
            if unfenced.len() >= QUORUM {
                return Ok(combine(&unfenced));
            }
        }
        if states.len() >= QUORUM {
            // Fewer than a quorum is unfenced, so some responder is fenced.
            return Ok(combine(&states));
        }
        Err(if out_of_scope >= QUORUM {
            LogError::NotInScope
        } else if not_found >= QUORUM {
            LogError::NotFound
        } else {
            LogError::Unavailable
        })
    }

    /// The fresh-read loop (SPEC r4 §4.1): re-read the head (never a cached
    /// `Cold`), query its segment, re-read on `fenced`, re-query until one
    /// query from an all-unfenced quorum shows `commit ≥ target`. The
    /// caller then applies records up to `target` and answers there.
    pub async fn fresh(&self, db: &DbRef) -> LogResult<Fresh> {
        let deadline = Instant::now() + self.inner.config.fresh_deadline;
        let mut pause = Duration::from_millis(1);
        loop {
            let head = self.head(db).await?.ok_or(LogError::NotFound)?;
            let segment = match &head.value {
                Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
                _ => return Ok(Fresh::Settled(head)),
            };
            loop {
                match self.query(&segment).await {
                    Ok(query) if query.fenced => break,
                    Ok(query) if query.committed() => {
                        return Ok(Fresh::Hot {
                            head,
                            segment,
                            query,
                        });
                    }
                    Ok(_) | Err(LogError::Unavailable) => {}
                    // Dropped after a seal: the head has moved on.
                    Err(LogError::NotFound) => break,
                    Err(error) => return Err(error),
                }
                if Instant::now() >= deadline {
                    return Err(LogError::Unavailable);
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(
                    self.inner
                        .config
                        .beacon_interval
                        .max(Duration::from_millis(1)),
                );
            }
            if Instant::now() >= deadline {
                return Err(LogError::Unavailable);
            }
        }
    }

    /// A segment's genesis as its members hold it (a convenience for walking
    /// older predecessors: the head's own genesis is in `Head::Hot.segment`,
    /// so a failover costs one GET). Checked against the segment id.
    pub async fn genesis(&self, segment: SegmentId, members: &[Member]) -> LogResult<SegmentRef> {
        let replies = futures::future::join_all(
            members
                .iter()
                .map(|m| self.call(m.keeper, SegRequest::Describe { segment })),
        )
        .await;
        // The id commits to every field, so any one copy that digests to
        // it is the genesis.
        replies
            .into_iter()
            .find_map(|reply| match reply {
                Ok(SegReply::Described { genesis }) if genesis.id() == segment => {
                    Some(SegmentRef::new(genesis))
                }
                _ => None,
            })
            .ok_or(LogError::NotFound)
    }

    /// The segment `segment` continues, or `None` after a root.
    pub async fn predecessor(&self, segment: &SegmentRef) -> LogResult<Option<SegmentRef>> {
        self.scoped(segment.db())?;
        match &segment.genesis.predecessor {
            Predecessor::Segment {
                id, members, end, ..
            } => {
                self.inner.ends.lock().insert(*id, *end);
                Ok(Some(self.genesis(*id, members).await?))
            }
            _ => Ok(None),
        }
    }

    /// The recorded end of a sealed segment, by walking back from the head
    /// through predecessors (each genesis names its predecessor's end and
    /// members).
    async fn recorded_end(&self, segment: &SegmentRef) -> LogResult<Option<Lsn>> {
        if let Some(end) = self.inner.ends.lock().get(&segment.id) {
            return Ok(Some(*end));
        }
        let Some(head) = self.head(segment.db()).await? else {
            return Ok(None);
        };
        let mut cursor = match head.value {
            Head::Hot { genesis, .. } => genesis,
            _ => return Ok(None),
        };
        for _ in 0..64 {
            let (id, end, members) = match &cursor.predecessor {
                Predecessor::Segment {
                    id, end, members, ..
                } => (*id, *end, members.clone()),
                _ => return Ok(None),
            };
            self.inner.ends.lock().insert(id, end);
            if id == segment.id {
                return Ok(Some(end));
            }
            let mut next = None;
            for member in &members {
                if let Ok(SegReply::Described { genesis }) = self
                    .call(member.keeper, SegRequest::Describe { segment: id })
                    .await
                    && genesis.id() == id
                {
                    next = Some(genesis);
                    break;
                }
            }
            match next {
                Some(genesis) => cursor = genesis,
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    /// Committed records of `segment` from `from`, at most `max`. Capped at
    /// the recorded end once the segment is sealed, and otherwise at a
    /// commit position this read confirmed.
    pub async fn read(&self, segment: &SegmentRef, from: Lsn, max: usize) -> LogResult<Page> {
        self.scoped(segment.db())?;
        let (committed, sealed) = match self.recorded_end(segment).await? {
            Some(end) => (end, true),
            None => {
                let query = self.query(segment).await?;
                if query.fenced {
                    // Fenced but not (yet) named by a successor: only what a
                    // quorum holds is certain, and the recorded end may be
                    // lower if no successor ever names this fence.
                    match self.recorded_end(segment).await? {
                        Some(end) => (end, true),
                        None => return Err(LogError::Fenced),
                    }
                } else {
                    (query.commit, false)
                }
            }
        };
        let from = from.max(segment.genesis.base);
        if from > committed || max == 0 {
            return Ok(Page {
                records: Vec::new(),
                committed,
                sealed,
            });
        }
        let page_max = max.min(wire::MAX_RECORDS as usize);
        // A page is verified up to the last writer seal it holds; a batch is
        // at most `MAX_APPEND_RECORDS`, so asking that many reaches one.
        let ask = page_max.max(journal_contract::MAX_APPEND_RECORDS);
        let want = (committed.0 - from.0 + 1).min(ask as u64) as u32;
        let mut best: Vec<(Lsn, Record)> = Vec::new();
        let mut trimmed = None;
        let mut punctured = false;
        for member in &segment.genesis.members {
            match self
                .call(
                    member.keeper,
                    SegRequest::Read {
                        segment: segment.id,
                        from,
                        max: want,
                    },
                )
                .await
            {
                Ok(SegReply::Records {
                    chain,
                    records,
                    seals,
                    ..
                }) if records.first().map(|(at, _)| *at) == Some(from) => {
                    let mut records: Vec<(Lsn, Record)> = records
                        .into_iter()
                        .take_while(|(at, _)| *at <= committed)
                        .collect();
                    records.truncate(verified_prefix(segment, chain, &records, &seals));
                    records.truncate(page_max);
                    if records.len() > best.len() {
                        best = records;
                    }
                    if best.len() == (want as usize).min(page_max) {
                        break;
                    }
                }
                Ok(SegReply::Refused(SegRefusal::Trimmed { floor })) => trimmed = Some(floor),
                Ok(SegReply::Refused(SegRefusal::Punctured { .. })) => punctured = true,
                _ => {}
            }
        }
        if best.is_empty() {
            return Err(match trimmed {
                Some(floor) => LogError::Trimmed { floor },
                None if punctured => LogError::Punctured,
                None => LogError::Unavailable,
            });
        }
        Ok(Page {
            records: best,
            committed,
            sealed,
        })
    }

    /// A change feed's next step from position `from`: [`feed_via`] over
    /// this log.
    pub async fn feed(&self, db: &DbRef, from: Lsn, max: usize) -> LogResult<Feed> {
        feed_via(self, db, from, max).await
    }

    /// Writer only: keepers may forget records at or below `through`.
    ///
    /// The caller trims only through a root whose Announce is committed.
    /// The trim carries this writer's [`TrimSeal`] at the last batch end at
    /// or below `through` (when this process still writes the segment):
    /// the seal attests that root, and keepers publish it as the coverage
    /// fact the cell-wide epoch forget needs (SPEC r4 §2.9).
    ///
    /// The root also covers every predecessor in the segment's walk whose
    /// recorded end is at or below `through`: their writers may have died
    /// before trimming. Once, this writer signs a successor floor
    /// ([`FloorSeal::successor`]) for each and sends it to its members
    /// ([`Log::seal_predecessors`]).
    pub async fn trim(&self, segment: &SegmentRef, through: Lsn) -> LogResult<()> {
        if segment.genesis.writer != self.key() {
            return Err(LogError::NotWriter);
        }
        let seal = self
            .inner
            .writers
            .lock()
            .get(&segment.id)
            .cloned()
            .and_then(|writer| {
                let state = writer.state.lock();
                let (last, chain) = state.ends.iter().rev().find(|(last, _)| *last <= through)?;
                Some(TrimSeal::sign(&writer.signer, segment.id, *last, *chain))
            });
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Trim {
                    segment: segment.id,
                    through,
                    seal,
                },
            )
        }))
        .await;
        if replies.iter().any(|r| matches!(r, Ok(SegReply::State(_)))) {
            if let Some(writer) = self.inner.writers.lock().get(&segment.id) {
                let mut state = writer.state.lock();
                while state.epochs.front().is_some_and(|(_, end)| *end <= through) {
                    state.epochs.pop_front();
                }
                // Keep the newest end at or below `through`: a later trim
                // may name it again.
                while state.ends.get(1).is_some_and(|(last, _)| *last <= through) {
                    state.ends.pop_front();
                }
            }
            self.seal_predecessors(segment, through).await;
            Ok(())
        } else {
            Err(LogError::Unavailable)
        }
    }

    /// Sends a successor floor (co-signed by this node's identity,
    /// [`Log::set_identity`]) for every predecessor in `segment`'s walk
    /// that a root through `through` covers (recorded end at or below
    /// `through`), newest first, until a root, the nearest link carrying a
    /// checkpoint (its segment is the last one sent a floor), or
    /// an empty predecessor, a predecessor no member holds any more, or
    /// [`keeper::MAX_WALK`] links. Each floor carries the walk from
    /// `segment` down to its predecessor, so its keepers check it against
    /// the fence certificates in the geneses alone. Done once per writer
    /// (keepers ignore a floor not newer than the one they hold); retried
    /// on the next trim if a predecessor's members did not answer.
    async fn seal_predecessors(&self, segment: &SegmentRef, through: Lsn) {
        let Some(writer) = self.inner.writers.lock().get(&segment.id).cloned() else {
            return;
        };
        if writer.state.lock().predecessors_sealed {
            return;
        }
        // The floors are co-signed by this node's identity: without one
        // there is nothing a keeper would take.
        let Some(identity) = self.inner.identity.lock().clone() else {
            return;
        };
        let now_ms = u64::try_from(store::wall_us() / 1000).unwrap_or(0);
        let mut walk = vec![segment.genesis.clone()];
        let mut done = true;
        while walk.len() <= keeper::MAX_WALK {
            let Some(Predecessor::Segment {
                id,
                end,
                members,
                chain,
                checkpoint,
                ..
            }) = walk.last().map(|g| g.predecessor.clone())
            else {
                break;
            };
            let Ok(previous) = self.genesis(id, &members).await else {
                break;
            };
            if end > through {
                // Not yet covered (an older one may be): the next trim
                // tries again.
                done = false;
                if checkpoint.is_some() {
                    break;
                }
                walk.push(previous.genesis);
                continue;
            }
            let Ok(seal) = FloorSeal::successor(
                &writer.signer,
                identity.as_ref(),
                id,
                end,
                chain,
                walk.clone(),
                now_ms,
            ) else {
                return;
            };
            let replies = futures::future::join_all(members.iter().map(|m| {
                self.call(
                    m.keeper,
                    SegRequest::Floor {
                        segment: id,
                        seal: seal.clone(),
                    },
                )
            }))
            .await;
            if !replies.iter().any(|r| {
                matches!(
                    r,
                    Ok(SegReply::State(_)) | Ok(SegReply::Refused(SegRefusal::Fenced))
                )
            }) {
                done = false;
            }
            // The nearest checkpoint is a checked root: the segments below
            // it were covered by its writer's own floors.
            if checkpoint.is_some() {
                break;
            }
            walk.push(previous.genesis);
        }
        if done {
            writer.state.lock().predecessors_sealed = true;
        }
    }

    /// Attests the floor of the segment a parked head sealed, for a writer
    /// that died between its CAS and its own floor (SPEC r4 §2.9): reads
    /// the head; if it is `Cold`, or `End` with a root or a declared loss,
    /// and its [`RootBasis`] checks (`Head::check_basis`) and names a
    /// segment (`Segment{segment, end, ..}`, or `Lost` at `base − 1`),
    /// signs with this node's identity a floor at exactly that end, with
    /// the basis, and sends it to the segment's members. Any in-scope node
    /// may call it, any number of times (keepers ignore a floor not newer
    /// than the one they hold).
    ///
    /// `Ok` when there is nothing to attest or a member took it (or no
    /// longer holds the segment); `Unavailable` if no member answered or
    /// this handle has no identity ([`Log::set_identity`]); the basis's
    /// error (`InvalidFence`, `InvalidBasis`, `UnprovenLoss`) if it does
    /// not check; `Corrupted` if a member refuses the floor as forged.
    pub async fn seal_floor(&self, db: &DbRef) -> LogResult<()> {
        self.scoped(db)?;
        let Some((record, _)) = self.read_head(db).await? else {
            return Err(LogError::NotFound);
        };
        let (through, chain, basis, members) = match &record.head {
            Head::Cold {
                through,
                chain,
                basis,
                ..
            } => (*through, *chain, basis, basis_members(basis)),
            Head::End {
                end,
                chain,
                basis,
                root,
                lost,
                ..
            } if root.is_some() || *lost => (*end, *chain, basis, basis_members(basis)),
            _ => return Ok(()),
        };
        let (Some((segment, end)), Some(members)) = (FloorSeal::sealed_by(basis), members) else {
            return Ok(());
        };
        record.head.check_basis(self.verifier())?;
        if end != through {
            return Err(LogError::InvalidBasis);
        }
        let identity = self.inner.identity.lock().clone().ok_or(LogError::Unavailable)?;
        let now_ms = u64::try_from(store::wall_us() / 1000).unwrap_or(0);
        let seal = FloorSeal::node(identity.as_ref(), basis, through, chain, now_ms)
            .map_err(|_| LogError::Unavailable)?;
        let replies = futures::future::join_all(members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Floor {
                    segment,
                    seal: seal.clone(),
                },
            )
        }))
        .await;
        let mut answered = false;
        for reply in replies {
            match reply {
                Ok(SegReply::State(_))
                | Ok(SegReply::Refused(SegRefusal::Fenced | SegRefusal::NotFound)) => {
                    answered = true
                }
                Ok(SegReply::Refused(SegRefusal::Forged)) => return Err(LogError::Corrupted),
                _ => {}
            }
        }
        if answered { Ok(()) } else { Err(LogError::Unavailable) }
    }

    /// The oldest epoch (day since the Unix epoch, by the keepers' clocks)
    /// of a record this writer appended to `segment` and has not trimmed
    /// (Q20). Keepers cannot forget that day's key while it is held, so a
    /// writer whose oldest epoch is before today flushes and trims: at
    /// least once per epoch, even when idle. `None` when nothing untrimmed
    /// was appended here (or this process does not write `segment`).
    pub fn oldest_epoch_held(&self, segment: SegmentId) -> Option<u32> {
        let writer = self.inner.writers.lock().get(&segment).cloned()?;
        let state = writer.state.lock();
        state.epochs.front().map(|(day, _)| *day)
    }

    /// Drops a fenced segment the database no longer needs, keeping
    /// tombstones (hygiene, SPEC r4 §2.7). Refused, with nothing sent,
    /// unless [`drop_admitted`] holds (`NotFenced`, `Needed`); then
    /// `NotFenced` if a member refuses, `Unavailable` if no quorum
    /// answers.
    pub async fn drop_segment(&self, segment: &SegmentRef) -> LogResult<()> {
        self.scoped(segment.db())?;
        drop_admitted(self, segment).await?;
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Drop {
                    segment: segment.id,
                },
            )
        }))
        .await;
        let mut dropped = 0;
        for reply in replies {
            match reply {
                Ok(SegReply::Fenced(_)) | Ok(SegReply::Refused(SegRefusal::NotFound)) => {
                    dropped += 1
                }
                Ok(SegReply::Refused(SegRefusal::NotFenced)) => return Err(LogError::NotFenced),
                Ok(SegReply::Refused(refusal)) => return Err(refusal_error(refusal)),
                _ => {}
            }
        }
        if dropped >= QUORUM {
            Ok(())
        } else {
            Err(LogError::Unavailable)
        }
    }
}

/// One member's ordered lane: requests reach the keeper in the order the
/// writer issued them, so a member that accepted position `p` accepted
/// every position before it.
async fn lane(
    port: Arc<dyn KeeperPort>,
    config: LogConfig,
    keeper: KeeperId,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    stop: CancellationToken,
) {
    loop {
        let (request, reply) = tokio::select! {
            _ = stop.cancelled() => return,
            job = jobs.recv() => match job { Some(job) => job, None => return },
        };
        let mut outcome = Err(PortError::Unreachable);
        for attempt in 0..=config.retries {
            outcome =
                match tokio::time::timeout(config.call_timeout, port.call(keeper, request.clone()))
                    .await
                {
                    Ok(reply) => reply,
                    Err(_) => Err(PortError::TimedOut),
                };
            match &outcome {
                Ok(_) => break,
                // A dropped beacon is not retried: the next one follows.
                Err(_) if matches!(request, SegRequest::Beacon { .. }) => break,
                Err(_) if attempt < config.retries => {
                    tokio::time::sleep(Duration::from_millis(5 << attempt)).await;
                }
                Err(_) => {}
            }
        }
        let _ = reply.send(outcome);
    }
}

/// Commit beacons (SPEC r4 §2.3, Q9): within β of a commit nothing else
/// carried, and every `beacon_interval` while idle.
async fn beacons(writer: Arc<Writer>, config: LogConfig) {
    loop {
        let idle_at = writer.state.lock().last_activity + config.beacon_interval;
        let notified = tokio::select! {
            _ = writer.stop.cancelled() => return,
            _ = writer.notify.notified() => true,
            _ = tokio::time::sleep_until(idle_at) => false,
        };
        if notified {
            tokio::time::sleep(config.beacon_delay).await;
        }
        let strong = &writer;
        let request = {
            let mut state = strong.state.lock();
            let now = Instant::now();
            let due = state.commit > state.beaconed
                || now >= state.last_activity + config.beacon_interval;
            // A broken writer self-seals; its segment needs no beacons.
            if state.broken.is_some() {
                return;
            }
            if !due {
                continue;
            }
            state.beaconed = state.commit;
            state.last_activity = now;
            SegRequest::Beacon {
                segment: strong.segment.id,
                seal: sign_seal(
                    &strong.signer,
                    strong.segment.id,
                    Lsn(state.next.0 - 1),
                    state.chain,
                    state.commit,
                ),
            }
        };
        for receiver in strong.send(&request) {
            let watch = Arc::downgrade(strong);
            tokio::spawn(async move {
                let error = match receiver.await {
                    Ok(Ok(SegReply::Refused(SegRefusal::Fenced))) => LogError::Fenced,
                    Ok(Ok(SegReply::Refused(SegRefusal::Expired | SegRefusal::NotFound))) => {
                        LogError::Expired
                    }
                    _ => return,
                };
                if let Some(writer) = watch.upgrade() {
                    writer.mark(error);
                }
            });
        }
    }
}

impl LogApi for Log {
    fn set_root_fetch(&self, roots: Arc<dyn RootFetch>) {
        Log::set_root_fetch(self, roots);
    }

    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Option<Versioned<Head>>>> {
        Box::pin(Log::head(self, db))
    }

    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(Log::create(self, db, root))
    }

    fn adopt<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(Log::adopt(
            self,
            db,
            root,
            through,
            chain,
            basis,
            last_masking,
            after,
        ))
    }

    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(Log::seal(self, db, expected, next))
    }

    fn append<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, LogResult<Appended>> {
        Box::pin(Log::append(self, segment, at, records))
    }

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<Query>> {
        Box::pin(Log::query(self, segment))
    }

    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, LogResult<Option<SegmentRef>>> {
        Box::pin(Log::predecessor(self, segment))
    }

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, LogResult<Page>> {
        Box::pin(Log::read(self, segment, from, max))
    }

    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<FenceCertificate>> {
        Box::pin(Log::fence(self, segment))
    }

    fn trim<'a>(&'a self, segment: &'a SegmentRef, through: Lsn) -> BoxFuture<'a, LogResult<()>> {
        Box::pin(Log::trim(self, segment, through))
    }

    fn seal_floor<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<()>> {
        Box::pin(Log::seal_floor(self, db))
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Fresh>> {
        Box::pin(Log::fresh(self, db))
    }

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        members: &'a [Member],
    ) -> BoxFuture<'a, LogResult<SegmentRef>> {
        Box::pin(Log::genesis(self, segment, members))
    }

    fn reseal<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(Log::reseal(self, db))
    }

    fn needs_reseal(&self, segment: SegmentId) -> bool {
        Log::needs_reseal(self, segment)
    }

    fn durable_seal(&self, segment: &SegmentRef, through: Lsn) -> LogResult<BatchSeal> {
        Log::durable_seal(self, segment, through)
    }

    fn drop_segment<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<()>> {
        Box::pin(Log::drop_segment(self, segment))
    }
}
