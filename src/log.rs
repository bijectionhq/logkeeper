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

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::BoxFuture;
use logkeeper_contract::{
    Appended, BatchSeal, CellId, Checkpoint, D_SEG, DbRef, Digest32, DurablePoint, EMPTY_CHAIN,
    EndCause, Ending, Feed, FenceCertificate, Head, HeadRecord, HeadVersion, IdentityVerifier,
    Clock, Heads, KeeperId, Key32, KeyDigest, LOG_FORMAT, Lsn, MAX_SEGMENT_RECORDS, Maintenance,
    Reads, ReadResult, Refusal, ResealFailed, Sealed, UnknownCause, WriteError, WriteResult, Writer,
    MAX_TERMINAL_MEMO, Member, NO_ROOT, Next, Page, PoolId, Predecessor, QUORUM, Query, Record, RootBasis, RootFetch, Scope,
    SegmentGenesis, SegmentId, SegmentKeyError, SegmentKeys, SegmentRef, SignedWitness, Signer,
    TimeWitness, Versioned, Witnessed, admit_drop, chain_base, chain_fold_leaves, chain_step, feed_via, fork_chain, open_record_payload,
    roll_due, root_digest, seal_record_payload,
};
use logkeeper_contract::Fresh;
use logkeeper_law as law;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use logkeeper_proto::{SegRefusal, SegReply, SegRequest, SegState, seal_verifies};
use crate::port::{KeeperPort, PortError};
use crate::writer::{
    Job, MAX_BATCH_ENDS, MAX_PREDECESSORS, SealedPredecessor, Secrets, WriterCore,
    WriterHandle, WriterHost, WriterState, sign_seal,
};
use crate::register::{self, Condition, RegisterError, RegisterStore, head_key};

/// Most records one repair or read page carries.
const PAGE: u32 = 1024;

/// Genesis rounds before a seal settles for two live members of three.
const GENESIS_ATTEMPTS: usize = 4;

/// Default maximum lifetime of one segment key (`D_seg = 24 h`, `IDEAL.md` §0.1).
pub(crate) const DEFAULT_SEGMENT_LIFETIME: Duration = D_SEG;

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

/// What a fence recovered: `E`, `last_masking` at `E`, ciphertext chain digest
/// at `E`, writer seal at `E`, and quorum [`FenceCertificate`].
struct Recovered {
    end: Lsn,
    masking: Lsn,
    chain: Digest32,
    seal: Option<BatchSeal>,
    certificate: FenceCertificate,
}

/// The prefix of ciphertext `records` (laid after `chain`) that a verified
/// writer batch seal covers.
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
    /// [`Checkpoint::verify`]; fixed at construction (`NoRoots` fails closed).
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

fn combine(states: &[SegState]) -> Query {
    let answer = |s: &SegState| law::Answer {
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
        .fold(law::summary_of(answer(first)), |summary, s| {
            law::summary_join(summary, answer(s))
        });
    let combined = law::answer(summary);
    Query {
        fenced: combined.fenced,
        target: Lsn(combined.target),
        commit: Lsn(combined.commit),
        last_masking: Lsn(combined.last_masking),
    }
}

fn member_answer(
    reply: &Result<Result<SegReply, PortError>, oneshot::error::RecvError>,
    last: Lsn,
) -> law::MemberAnswer {
    match reply {
        Ok(Ok(SegReply::Accepted { accepted, .. })) if *accepted >= last => {
            law::MemberAnswer::Accepted
        }
        Ok(Ok(SegReply::Refused(SegRefusal::Fenced))) => law::MemberAnswer::Fenced,
        Ok(Ok(SegReply::Refused(SegRefusal::NotFound))) => law::MemberAnswer::NotFound,
        Ok(Ok(SegReply::Refused(SegRefusal::Expired))) => law::MemberAnswer::Expired,
        _ => law::MemberAnswer::Other,
    }
}

impl Log {
    /// A handle for the node behind `port`, in `{cell, pool}`, sealing and
    /// opening per-segment payloads via `segment_keys`, and fetching root
    /// objects for [`Checkpoint::verify`] through `roots` (`NoRoots` fails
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

    /// The head, by a strongly consistent read. Never caches.
    pub async fn head(&self, db: &DbRef) -> ReadResult<Option<Versioned<Head>>> {
        self.scoped(db)?;
        Ok(self.read_head(db).await?.map(|(record, _)| Versioned {
            value: record.head,
            version: record.version,
        }))
    }

    /// Puts `record` under `condition`: `Ok(true)` if it landed, `Ok(false)`
    /// if another write won. A throttled or failed put is definite; an
    /// ambiguous one the nonce re-read cannot settle is `Unknown(Register)`.
    async fn put_head(&self, record: &HeadRecord, condition: Condition) -> WriteResult<bool> {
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
                                Err(WriteError::unknown(UnknownCause::Register))
                            };
                        }
                        Err(Refusal::Busy) => tokio::time::sleep(Duration::from_millis(20)).await,
                        Ok(None) | Err(_) => return Err(WriteError::unknown(UnknownCause::Register)),
                    }
                }
                Err(WriteError::unknown(UnknownCause::Register))
            }
            Err(error) => Err(register_error(error).into()),
        }
    }

    /// Creates `head = Cold{root, through: 0, basis: Empty}` create-only.
    pub async fn create(&self, db: &DbRef, root: Bytes) -> WriteResult<Versioned<Head>> {
        self.adopt(
            db,
            root,
            Lsn(0),
            EMPTY_CHAIN,
            RootBasis::Empty,
            Lsn(0),
            HeadVersion(0),
        )
        .await
    }

    /// Creates `head = Cold{root, through, chain, basis, last_masking}`
    /// create-only (pool-move successor or fork child).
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
    ) -> WriteResult<Versioned<Head>> {
        self.scoped(db)?;
        let record = HeadRecord {
            db: db.clone(),
            version: HeadVersion(after.0.checked_add(1).ok_or(Refusal::Corrupted)?),
            nonce: random_nonce(),
            head: Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking: last_masking.min(through),
            },
        };
        let roots = self.roots();
        record
            .head
            .check_basis(db, self.verifier(), Some(roots.as_ref()))?;
        if self.put_head(&record, Condition::Absent).await? {
            Ok(Versioned {
                value: record.head,
                version: record.version,
            })
        } else {
            Err(Refusal::Exists.into())
        }
    }

    /// Walks predecessors of a lost segment to determine its birth basis
    /// (`Empty` or `Fork`, Ruling 5) when no flush checkpoint was supplied.
    async fn birth_durable_point(&self, segment: &SegmentRef) -> ReadResult<(DurablePoint, Lsn, Digest32, Lsn)> {
        let mut cursor = segment.genesis.clone();
        for _ in 0..64 {
            match &cursor.predecessor {
                Predecessor::Empty => {
                    return Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)));
                }
                Predecessor::Checkpoint(cp) => {
                    return Ok((
                        DurablePoint::Checkpoint(cp.clone()),
                        cp.through,
                        cp.chain,
                        cp.last_masking,
                    ));
                }
                Predecessor::Root { basis, .. } => {
                    return match basis {
                        RootBasis::Empty => Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0))),
                        RootBasis::Fork { parent, cap } => Ok((
                            DurablePoint::Fork {
                                parent: parent.clone(),
                                cap: *cap,
                            },
                            *cap,
                            fork_chain(parent, *cap),
                            parent.last_masking.min(*cap),
                        )),
                        RootBasis::Checkpoint(cp) => Ok((
                            DurablePoint::Checkpoint(cp.clone()),
                            cp.through,
                            cp.chain,
                            cp.last_masking,
                        )),
                        RootBasis::Reroot { prev, .. } => Ok((
                            DurablePoint::Checkpoint(prev.clone()),
                            prev.through,
                            prev.chain,
                            prev.last_masking,
                        )),
                        RootBasis::Lost { durable, .. } => match durable {
                            DurablePoint::Empty => {
                                Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)))
                            }
                            DurablePoint::Fork { parent, cap } => Ok((
                                DurablePoint::Fork {
                                    parent: parent.clone(),
                                    cap: *cap,
                                },
                                *cap,
                                fork_chain(parent, *cap),
                                parent.last_masking.min(*cap),
                            )),
                            DurablePoint::Checkpoint(cp) => Ok((
                                DurablePoint::Checkpoint(cp.clone()),
                                cp.through,
                                cp.chain,
                                cp.last_masking,
                            )),
                        },
                    };
                }
                Predecessor::Segment {
                    checkpoint: Some(cp),
                    ..
                } => {
                    return Ok((
                        DurablePoint::Checkpoint(cp.clone()),
                        cp.through,
                        cp.chain,
                        cp.last_masking,
                    ));
                }
                Predecessor::Segment { id, members, .. } => {
                    match self.genesis(*id, members).await {
                        Ok(older) => cursor = older.genesis,
                        Err(_) => {
                            // Unreachable older segment with no checkpoint provided:
                            // declared loss is never refused for being unrooted (Ruling 5).
                            return Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)));
                        }
                    }
                }
            }
        }
        Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)))
    }

    // ---- seal ---------------------------------------------------------

    /// The only authority act (`IDEAL.md` §0.2, Rulings 1-5; API-v1 §4.1).
    /// `law::transition` decides; this only carries out its effect:
    ///
    /// 1. scope; 2. read the head; 3. version (`HeadMoved`);
    /// 4. the law over the unfenced head (`Ended`, and every refusal that
    ///    needs no `E`, before any fence), then the inputs: the memo's size,
    ///    every given checkpoint (`same_database`, `Checkpoint::verify`), a
    ///    cold head's basis;
    /// 5. fence and recover a hot head (`NoQuorum` when no quorum answers),
    ///    and the law again over what it recovered;
    /// 6. carry out the transition (prepare and admit a segment, or build
    ///    the cold or ended head) and CAS it from `expected`.
    pub async fn seal(
        &self,
        db: &DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> WriteResult<Sealed> {
        // Once a fence or genesis request left this process, an
        // `Unreachable` is no longer definite (API-v1 §5.1, the design
        // partner's condition on `Unreachable`).
        let mut sent = false;
        let result = self.seal_steps(db, expected, next, &mut sent).await;
        if sent {
            result.map_err(|error| after_send(error, UnknownCause::Keepers))
        } else {
            result
        }
    }

    /// [`Self::seal`]'s steps; sets `sent` before the first keeper request.
    async fn seal_steps(
        &self,
        db: &DbRef,
        expected: HeadVersion,
        next: Next,
        sent: &mut bool,
    ) -> WriteResult<Sealed> {
        // 1. Scope.
        self.scoped(db)?;
        let roots = self.roots();
        // 2. Read the head, strongly consistent.
        let (current, tag) = self.read_head(db).await?.ok_or(Refusal::NotFound)?;
        let observed = Versioned {
            value: current.head.clone(),
            version: current.version,
        };
        // 3. Version.
        if current.version != expected {
            return Err(Refusal::HeadMoved {
                current: Box::new(observed),
            }.into());
        }
        // 4. The law over the unfenced head: an `End` head, and every refusal
        // that needs no `E`, before anything else.
        let head_shape = current.head.shape();
        let next_shape = next.shape(&current.head);
        let fold = match (&current.head, &next) {
            (Head::Cold { chain, .. }, Next::Reroot { leaves, .. }) => chain_fold_leaves(*chain, leaves),
            _ => EMPTY_CHAIN,
        };
        let mut transition = law::transition(head_shape, next_shape, law::Recovered::NotRun)
            .map_err(|refusal| Refusal::from_law(refusal, &observed, fold))?;
        // The inputs, before any fence.
        if let Next::End(Ending::Terminal { memo, .. }) = &next
            && memo.len() > MAX_TERMINAL_MEMO
        {
            return Err(Refusal::MemoTooLarge { len: memo.len() }.into());
        }
        let given = match &next {
            Next::Hot {
                checkpoint: Some(cp),
            }
            | Next::End(Ending::Moved {
                checkpoint: Some(cp),
                ..
            })
            | Next::End(Ending::Lost {
                durable: Some(cp), ..
            }) => Some(cp),
            _ => None,
        };
        // `verify`'s fetched bytes become the `End.root` of `Moved` from Hot
        // and of `Lost` with `durable`.
        let mut fetched_root = None;
        if let Some(cp) = given {
            if !cp.db.same_database(db) {
                return Err(Refusal::InvalidBasis.into());
            }
            fetched_root = Some(cp.verify(self.verifier(), roots.as_ref())?.bytes);
        }
        if let Head::Cold { .. } = &current.head {
            current
                .head
                .check_basis(db, self.verifier(), Some(roots.as_ref()))?;
        }

        // 5. Fence a hot head, and the law again over what it recovered.
        let mut hot = None;
        let mut fenced = None;
        if let law::Transition::Fence = transition {
            let Head::Hot { genesis, .. } = &current.head else {
                return Err(Refusal::Corrupted.into());
            };
            let segment = SegmentRef::new(genesis.clone());
            if let Some(writer) = self.inner.writers.lock().get(&segment.id).and_then(Weak::upgrade) {
                writer.mark(Refusal::Fenced);
            }
            *sent = true;
            let recovered = match self.fence_recover(&segment).await {
                Ok(recovered) => Some(recovered),
                // No quorum answered the fence.
                Err(Refusal::Unreachable) => None,
                Err(error) => return Err(error.into()),
            };
            let (shape, compared) = match &recovered {
                Some(r) => (
                    law::Recovered::Fenced(law::Cut {
                        through: r.end.0,
                        chain: r.chain,
                    }),
                    r.chain,
                ),
                None => (law::Recovered::NoQuorum, EMPTY_CHAIN),
            };
            transition = law::transition(head_shape, next_shape, shape)
                .map_err(|refusal| Refusal::from_law(refusal, &observed, compared))?;
            hot = Some(segment);
            fenced = recovered;
        }

        // 6. Carry out the transition. Nothing below decides: a `next` that
        // does not fit the transition is a broken law, never a panic.
        let mut prepared = None;
        let value = match (transition, next) {
            (law::Transition::Install { base }, Next::Hot { checkpoint }) => {
                let (masking, predecessor) = match (&current.head, &hot, &fenced) {
                    (
                        Head::Cold {
                            root,
                            through,
                            chain,
                            basis,
                            last_masking,
                        },
                        _,
                        _,
                    ) => {
                        let predecessor = match basis {
                            RootBasis::Empty => Predecessor::Empty,
                            RootBasis::Checkpoint(cp) => Predecessor::Checkpoint(cp.clone()),
                            _ => Predecessor::Root {
                                digest: root_digest(root),
                                through: *through,
                                chain: *chain,
                                basis: basis.clone(),
                            },
                        };
                        (*last_masking, predecessor)
                    }
                    (Head::Hot { .. }, Some(segment), Some(r)) => (
                        r.masking,
                        Predecessor::Segment {
                            id: segment.id,
                            base: segment.genesis.base,
                            end: r.end,
                            members: segment.genesis.members.clone(),
                            chain: r.chain,
                            seal: r.seal.clone(),
                            fence: r.certificate.clone(),
                            checkpoint: checkpoint.map(Box::new),
                        },
                    ),
                    _ => return Err(Refusal::Corrupted.into()),
                };
                *sent = true;
                let (segment, signer, data_key) =
                    self.prepare(db, Lsn(base), predecessor, masking).await?;
                if let Some(old) = &hot
                    && let Err(error) = self.admit(&segment.genesis, old).await
                {
                    self.record_orphan(db, segment.id, segment.genesis.base);
                    self.fence_unused(&segment).await;
                    return Err(error.into());
                }
                prepared = Some((segment.clone(), signer, data_key));
                Head::hot(segment.genesis.clone())
            }
            (
                law::Transition::Park { through },
                Next::Park {
                    root,
                    chain,
                    last_masking,
                    ..
                },
            ) => {
                let (Some(segment), Some(r)) = (&hot, &fenced) else {
                    return Err(Refusal::Corrupted.into());
                };
                let through = Lsn(through);
                let final_masking = last_masking.max(r.masking).min(through);
                let cp = Checkpoint::sealed(
                    segment,
                    r.end,
                    r.chain,
                    root_digest(&root),
                    final_masking,
                    r.certificate.clone(),
                );
                Head::Cold {
                    root,
                    through,
                    chain,
                    basis: RootBasis::Checkpoint(Box::new(cp)),
                    last_masking: final_masking,
                }
            }
            (
                law::Transition::Reroot { .. },
                Next::Reroot {
                    root,
                    through,
                    chain,
                    leaves,
                    last_masking,
                },
            ) => {
                let Head::Cold {
                    through: prev_through,
                    chain: prev_chain,
                    basis: prev_basis,
                    last_masking: prev_masking,
                    ..
                } = &current.head
                else {
                    return Err(Refusal::Corrupted.into());
                };
                let basis =
                    RootBasis::fold(*prev_through, *prev_chain, prev_basis, through, chain, leaves)?;
                Head::Cold {
                    root,
                    through,
                    chain,
                    basis,
                    last_masking: last_masking.max(*prev_masking).min(through),
                }
            }
            (
                law::Transition::End {
                    kind: law::EndKind::Moved,
                    ..
                },
                Next::End(Ending::Moved { to, checkpoint }),
            ) => match (&current.head, checkpoint) {
                (
                    Head::Cold {
                        root,
                        through,
                        chain,
                        basis,
                        last_masking,
                    },
                    None,
                ) => Head::End {
                    end: *through,
                    root: Some(root.clone()),
                    chain: *chain,
                    basis: basis.clone(),
                    cause: EndCause::Moved { to },
                    last_masking: *last_masking,
                },
                (Head::Hot { .. }, Some(cp)) => {
                    let (Some(segment), Some(r)) = (&hot, &fenced) else {
                        return Err(Refusal::Corrupted.into());
                    };
                    let masking = cp.last_masking.max(r.masking).min(r.end);
                    Head::End {
                        end: r.end,
                        root: fetched_root.take(),
                        chain: r.chain,
                        basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                            segment,
                            r.end,
                            r.chain,
                            cp.root,
                            masking,
                            r.certificate.clone(),
                        ))),
                        cause: EndCause::Moved { to },
                        last_masking: masking,
                    }
                }
                _ => return Err(Refusal::Corrupted.into()),
            },
            (
                law::Transition::End {
                    kind: law::EndKind::Terminal,
                    ..
                },
                Next::End(Ending::Terminal { memo, .. }),
            ) => match &current.head {
                // TERM-v1 from Cold: exact on `through`; root and basis carry over.
                Head::Cold {
                    root,
                    through,
                    chain,
                    basis,
                    last_masking,
                } => Head::End {
                    end: *through,
                    root: Some(root.clone()),
                    chain: *chain,
                    basis: basis.clone(),
                    cause: EndCause::Terminal { last: None, memo },
                    last_masking: *last_masking,
                },
                // TERM-v1 from Hot: at the quorum-fenced end, rootless; reads
                // walk down from `last`, the fenced final segment.
                Head::Hot { .. } => {
                    let (Some(segment), Some(r)) = (&hot, &fenced) else {
                        return Err(Refusal::Corrupted.into());
                    };
                    Head::End {
                        end: r.end,
                        root: None,
                        chain: r.chain,
                        basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                            segment,
                            r.end,
                            r.chain,
                            NO_ROOT,
                            r.masking,
                            r.certificate.clone(),
                        ))),
                        cause: EndCause::Terminal {
                            last: Some(Box::new(segment.genesis.clone())),
                            memo,
                        },
                        last_masking: r.masking,
                    }
                }
                Head::End { .. } => return Err(Refusal::Corrupted.into()),
            },
            (
                law::Transition::DeclareLoss,
                Next::End(Ending::Lost {
                    evidence,
                    durable,
                    successor,
                }),
            ) => {
                // Declared loss (Ruling 5): no fence quorum; the durable point
                // is `durable`, else the birth basis.
                let Some(segment) = &hot else {
                    return Err(Refusal::Corrupted.into());
                };
                let (point, end, chain, masking) = match durable {
                    Some(cp) => {
                        let (through, chain, masking) = (cp.through, cp.chain, cp.last_masking);
                        (DurablePoint::Checkpoint(Box::new(cp)), through, chain, masking)
                    }
                    None => self.birth_durable_point(segment).await?,
                };
                Head::End {
                    end,
                    root: fetched_root.take(),
                    chain,
                    basis: RootBasis::Lost {
                        durable: point,
                        evidence,
                    },
                    cause: EndCause::Lost { successor },
                    last_masking: masking,
                }
            }
            _ => return Err(Refusal::Corrupted.into()),
        };

        // 7. CAS from `expected`.
        let record = HeadRecord {
            db: db.clone(),
            version: HeadVersion(current.version.0.checked_add(1).ok_or(Refusal::Exhausted)?),
            nonce: random_nonce(),
            head: value,
        };
        let (outcome, cas_error) = match self.put_head(&record, Condition::Matches(tag)).await {
            Ok(true) => (law::CasOutcome::Won, None),
            Ok(false) => (law::CasOutcome::Lost, None),
            Err(error) => (law::CasOutcome::Ambiguous, Some(error)),
        };
        // K_S is NEVER deleted on the genesis path: a lost or ambiguous CAS
        // records it as an orphan candidate, deleted only after a later
        // winning CAS; an ambiguous CAS (the register may have accepted
        // `record`) does not fence the segment either. Only an `Install`
        // prepares a segment, so no other transition sweeps anything
        // (a terminal seal disposes of nothing, API-v1 §4.6).
        let after = law::after_cas(outcome);
        if let Some((segment, _, _)) = &prepared {
            if after.record_orphan {
                self.record_orphan(db, segment.id, segment.genesis.base);
            }
            if after.fence_unused {
                self.fence_unused(segment).await;
            }
        }
        if let Some(error) = cas_error {
            return Err(error);
        }
        let won = after.install;
        if !won {
            let now = match self.read_head(db).await {
                Ok(Some((record, _))) => record,
                _ => current,
            };
            return Err(Refusal::HeadMoved {
                current: Box::new(Versioned {
                    value: now.head,
                    version: now.version,
                }),
            }.into());
        }
        // 8. After a won CAS over a hot head, its recovered end is recorded and
        // a writer this process held for it stops.
        let mut old_writer = None;
        if let Some(old) = &hot {
            if let Some(r) = &fenced {
                self.inner.ends.lock().insert(old.id, r.end);
            }
            // The old core stops; its handle, if alive, now refuses
            // `Definite(Fenced)` (it was marked before the fence).
            if let Some(writer) = self.inner.writers.lock().remove(&old.id).and_then(|w| w.upgrade()) {
                writer.stop.cancel();
                old_writer = Some(writer);
            }
        }
        let head = Versioned {
            value: record.head,
            version: record.version,
        };
        if let Some((segment, signer, data_key)) = prepared
            && law::installs(true, won)
        {
            let installed = segment.clone();
            let predecessors = self
                .sealed_predecessors(&installed, hot.as_ref(), old_writer.as_deref())
                .await;
            let writer = self.install(segment, signer, data_key, predecessors);
            // Winning CAS for `installed`: safe to delete orphaned K_S of `db`
            // strictly below (or competing at) `installed` and outside its chain.
            if after.delete_orphans {
                self.drop_orphans(db, &installed).await;
            }
            return Ok(Sealed::Hot {
                head,
                writer: Box::new(writer),
            });
        }
        Ok(Sealed::Settled(head))
    }

    /// Whether the writer should self-seal its segment: a member fenced it,
    /// was lost, `D_seg` (`segment_lifetime`) elapsed, or `max_segment_records`
    /// (`2^30`) encryptions have been performed under `K_S`.
    fn writer_needs_reseal(&self, w: &WriterCore) -> bool {
        let state = w.state.lock();
        let expired = roll_due(
            w.created_at.elapsed(),
            state.encryptions,
            self.inner.config.segment_lifetime,
            self.inner.config.max_segment_records,
        );
        expired || law::needs_reseal(state.broken.is_some(), w.is_degraded())
    }

    /// Produces a [`Checkpoint`] for a cut at `through`, under the authority
    /// of the writer of the writer's segment:
    ///
    /// - `through >= segment.base`: `through` must be a batch end of `segment`
    ///   (`NotFound` otherwise) with `commit >= through` (`Uncommitted`
    ///   otherwise); `CheckpointEvidence::Committed` with a fresh writer seal
    ///   (`SignKind::Batch`, `commit` = the writer's commit).
    /// - `through < segment.base`: `through` must lie in `[base, E]` of a
    ///   sealed predecessor `P` of `segment`'s own chain (reached through
    ///   `Predecessor::Segment` links, at most [`MAX_PREDECESSORS`];
    ///   `NotFound` otherwise; empty segments hold no position). If
    ///   `through == E(P)`, the evidence is `Sealed { P's header, the link's
    ///   quorum fence certificate }`. If `through < E(P)`, it is
    ///   `Committed { P's header, seal }` with a seal by `P`'s own writer key
    ///   (`last = through`, `commit = E(P)`), available only when this process
    ///   wrote `P` (a self-seal): `through` must be one of its batch ends
    ///   (`NotFound` otherwise); a predecessor this process did not write
    ///   refuses `Needed { through: E(P) }` (only `E(P)` is provable), since
    ///   the batch seals its keepers hold carry `commit < last`.
    ///
    /// `last_masking` must lie in `[masking_base, through]` of the segment
    /// the evidence names (`InvalidBasis` otherwise). Every result verifies
    /// under [`Checkpoint::verify_evidence`].
    fn writer_checkpoint(
        &self,
        writer: &WriterCore,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint> {
        let segment = &writer.segment;
        if through < segment.genesis.base {
            return self.checkpoint_predecessor(writer, through, root, last_masking);
        }
        if last_masking < segment.genesis.masking_base || last_masking > through {
            return Err(Refusal::InvalidBasis);
        }
        let seal = Self::own_committed_seal(writer, through)?;
        Ok(Checkpoint::committed(
            segment,
            through,
            seal.chain,
            root,
            last_masking,
            seal,
        ))
    }

    fn own_committed_seal(writer: &WriterCore, through: Lsn) -> ReadResult<BatchSeal> {
        let signer = writer.signer().ok_or(Refusal::NotWriter)?;
        let state = writer.state.lock();
        let (last, chain) = state
            .ends
            .iter()
            .find(|(last, _)| *last == through)
            .copied()
            .ok_or(Refusal::NotFound)?;
        if state.commit < last {
            return Err(Refusal::Uncommitted {
                commit: state.commit,
            });
        }
        Ok(sign_seal(
            &signer,
            writer.segment.id,
            last,
            chain,
            state.commit,
        ))
    }

    /// `Writer::reseal` (`IDEAL.md` §0.1 `D_seg` roll & hygiene, Ruling 3):
    /// seals the head onto fresh members and a fresh key `K_S`, carrying an
    /// optional handover [`Checkpoint`], from the head's current version.
    /// Refusals decided before any fence request was sent return the handle;
    /// an `End` head is `Ended { current }` and returns none.
    async fn reseal_handle(
        &self,
        handle: WriterHandle,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Box<dyn Writer>, ResealFailed> {
        let keep = |error: WriteError, handle: WriterHandle| ResealFailed {
            error,
            writer: Some(Box::new(handle) as Box<dyn Writer>),
        };
        let db = handle.core.segment.db().clone();
        let head = match self.head(&db).await {
            Ok(Some(head)) => head,
            Ok(None) => return Err(keep(Refusal::NotFound.into(), handle)),
            Err(refusal) => return Err(keep(refusal.into(), handle)),
        };
        match &head.value {
            // TERM-v1: an ended head is never resealed.
            Head::End { .. } => Err(ResealFailed {
                error: Refusal::Ended {
                    current: Box::new(head.clone()),
                }
                .into(),
                writer: None,
            }),
            Head::Hot { segment, .. } if *segment == handle.core.segment.id => {
                let mut sent = false;
                match self
                    .seal_steps(&db, head.version, Next::Hot { checkpoint }, &mut sent)
                    .await
                {
                    // The old handle drops here: its keys are zeroized.
                    Ok(Sealed::Hot { writer, .. }) => Ok(writer),
                    Ok(Sealed::Settled(_)) => Err(ResealFailed {
                        error: Refusal::Corrupted.into(),
                        writer: None,
                    }),
                    Err(error) if sent => Err(ResealFailed {
                        error: after_send(error, UnknownCause::Keepers),
                        writer: None,
                    }),
                    Err(error) => Err(keep(error, handle)),
                }
            }
            // Another seal moved the head past this writer's segment.
            _ => Err(keep(
                Refusal::HeadMoved {
                    current: Box::new(head.clone()),
                }
                .into(),
                handle,
            )),
        }
    }

    /// `Writer::checkpoint` for a `through` in a sealed predecessor.
    fn checkpoint_predecessor(
        &self,
        writer: &WriterCore,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint> {
        let pred = writer
            .secrets
            .lock()
            .as_ref()
            .ok_or(Refusal::NotWriter)?
            .predecessors
            .iter()
            .find(|p| p.segment.genesis.base <= through && through <= p.end)
            .cloned()
            .ok_or(Refusal::NotFound)?;
        if last_masking < pred.segment.genesis.masking_base || last_masking > through {
            return Err(Refusal::InvalidBasis);
        }
        let checkpoint = if through == pred.end {
            Checkpoint::sealed(
                &pred.segment,
                through,
                pred.chain,
                root,
                last_masking,
                pred.fence.clone(),
            )
        } else {
            let Some((signer, ends)) = &pred.own else {
                return Err(Refusal::Needed { through: pred.end });
            };
            let Some((last, chain)) = ends.iter().find(|(last, _)| *last == through).copied()
            else {
                // A batch end evicted from the bounded list is unknown, not absent.
                return Err(
                    if ends.front().is_some_and(|(oldest, _)| *oldest > through) {
                        Refusal::Needed { through: pred.end }
                    } else {
                        Refusal::NotFound
                    },
                );
            };
            // Everything through `E(P)` is decided by the quorum fence, so
            // `commit = E(P)` (never above it: `admit` refuses a seal whose
            // commit exceeds the recorded end).
            let seal = sign_seal(signer, pred.segment.id, last, chain, pred.end);
            Checkpoint::committed(&pred.segment, through, chain, root, last_masking, seal)
        };
        checkpoint
            .verify_evidence(self.verifier())
            .map_err(|_| Refusal::Needed { through: pred.end })?;
        Ok(checkpoint)
    }

    fn record_orphan(&self, db: &DbRef, segment: SegmentId, base: Lsn) {
        self.inner
            .orphans
            .lock()
            .entry(db.clone())
            .or_default()
            .push((segment, base));
    }

    /// Fences an unused prepared segment's keepers without touching `K_S`.
    /// Called only when the Hot CAS definitely did not succeed (never on an
    /// ambiguous CAS).
    async fn fence_unused(&self, segment: &SegmentRef) {
        let _ = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Fence {
                    segment: segment.id,
                },
            )
        }))
        .await;
    }

    /// After a winning CAS installs `installed` for `db`, deletes orphaned
    /// `K_S` keys of `db` whose `base <= installed.genesis.base` and that are
    /// not in `installed`'s predecessor chain. Fails closed: any key whose
    /// delete fails stays recorded for retry on the next install.
    async fn drop_orphans(&self, db: &DbRef, installed: &SegmentRef) {
        let candidates = match self.inner.orphans.lock().remove(db) {
            Some(list) if !list.is_empty() => list,
            _ => return,
        };
        let mut chain_ids = HashSet::new();
        chain_ids.insert(installed.id);
        let mut cursor = installed.clone();
        // If the predecessor walk cannot reach the origin (e.g. an intermediate
        // segment is temporarily unreachable or already dropped), fail closed
        // for any candidate below `walked_floor`: it might lie in the unwalked
        // tail of the head chain after an earlier ambiguous CAS.
        let mut walked_floor: Option<Lsn> = None;
        while let Predecessor::Segment { id, base, .. } = &cursor.genesis.predecessor {
            chain_ids.insert(*id);
            match self.predecessor(&cursor).await {
                Ok(Some(older)) => cursor = older,
                _ => {
                    walked_floor = Some(*base);
                    break;
                }
            }
        }
        let mut remaining = Vec::new();
        for (orphan_id, orphan_base) in candidates {
            let in_chain = chain_ids.contains(&orphan_id);
            if !in_chain && walked_floor.is_some_and(|floor| orphan_base < floor) {
                remaining.push((orphan_id, orphan_base));
                continue;
            }
            if !law::orphan_deletable(in_chain, orphan_base.0, installed.genesis.base.0) {
                // In the head chain (e.g. after an earlier ambiguous CAS):
                // NEVER delete its K_S, nor keep it as a candidate. Above the
                // installed base: keep it for a later install.
                if !in_chain {
                    remaining.push((orphan_id, orphan_base));
                }
                continue;
            }
            if self.inner.segment_keys.delete(orphan_id).await.is_err() {
                remaining.push((orphan_id, orphan_base));
            }
        }
        if !remaining.is_empty() {
            self.inner
                .orphans
                .lock()
                .entry(db.clone())
                .or_default()
                .extend(remaining);
        }
    }

    /// Drop path for an orphaned `K_S` of `db` after a later winning CAS
    /// installed segment `n`: verifies `orphan` is strictly not in the current
    /// head chain and `orphan.genesis.base <= current.genesis.base`, then
    /// deletes `K_S` (failing closed on key-home error).
    pub async fn drop_orphan_key(&self, orphan: &SegmentRef) -> WriteResult<()> {
        let db = orphan.db();
        self.scoped(db)?;
        let head = self.head(db).await?.ok_or(Refusal::NotFound)?;
        let Head::Hot { genesis, .. } = head.value else {
            return Err(Refusal::Needed {
                through: orphan.genesis.predecessor_end(),
            }.into());
        };
        let current = SegmentRef::new(genesis);
        if orphan.genesis.base > current.genesis.base {
            return Err(Refusal::Needed {
                through: orphan.genesis.predecessor_end(),
            }.into());
        }
        let mut cursor = current;
        loop {
            if cursor.id == orphan.id {
                return Err(Refusal::Needed {
                    through: orphan.genesis.predecessor_end(),
                }.into());
            }
            match &cursor.genesis.predecessor {
                Predecessor::Segment { id, .. } if *id == orphan.id => {
                    return Err(Refusal::Needed {
                        through: orphan.genesis.predecessor_end(),
                    }.into());
                }
                Predecessor::Segment { .. } => match self.predecessor(&cursor).await {
                    Ok(Some(older)) => cursor = older,
                    Ok(None) | Err(Refusal::NotFound) => break,
                    Err(e) => return Err(e.into()),
                },
                _ => break,
            }
        }
        // The delete was sent: an unreachable key home is an unknown outcome
        // (idempotent: retry).
        self.inner
            .segment_keys
            .delete(orphan.id)
            .await
            .map_err(|e| after_send(segment_key_error(e), UnknownCause::Keepers))
    }

    /// [`Self::admit`] alone, for the integration test that hands a new
    /// writer forged successors (`tests/log/genesis.rs`). Only under the
    /// off-by-default `testing` feature, which `logkeeper-testkit` turns on in
    /// test builds; no production build has it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub async fn admit_successor(
        &self,
        genesis: &SegmentGenesis,
        old: &SegmentRef,
    ) -> ReadResult<()> {
        self.admit(genesis, old).await
    }

    async fn admit(&self, genesis: &SegmentGenesis, old: &SegmentRef) -> ReadResult<()> {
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
            return Err(Refusal::Corrupted);
        }
        fence.admits(old, *end, chain, false, self.verifier())?;
        let bound = match seal {
            None => *end == old.genesis.predecessor_end() && *chain == chain_base(old.id),
            Some(seal) => {
                seal.last == *end
                    && seal.chain == *chain
                    && seal_verifies(&old.genesis, old.id, seal)
            }
        };
        if !bound {
            return Err(Refusal::Corrupted);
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
            return Err(Refusal::Unreachable);
        }
        if signed > *end {
            return Err(Refusal::Corrupted);
        }
        Ok(())
    }

    /// Generates a fresh segment writer key and data key `K_S`, and writes
    /// `K_S` create-only to the key home **in parallel** with keeper genesis
    /// (`IDEAL.md` §0.1).
    async fn prepare(
        &self,
        db: &DbRef,
        base: Lsn,
        predecessor: Predecessor,
        masking: Lsn,
    ) -> ReadResult<(SegmentRef, Signer, Key32)> {
        // Every refusal here is definite in itself; `seal` turns an
        // `Unreachable` after a genesis request into `Unknown`.
        let mut exclude = HashSet::new();
        let mut last_error = Refusal::Unreachable;
        let nonce = random_nonce();
        for attempt in 0..GENESIS_ATTEMPTS {
            // A fresh writer key and data key per attempt: an attempt that
            // loses leaves an orphan K_S, and that K_S must wrap a key that
            // never sealed anything (one data key per K_S, one K_S per data
            // key), so dropping the installed segment's K_S erases it.
            let signer = Signer::generate();
            let data_key = Key32::random().map_err(|_| Refusal::Unreachable)?;
            let Some(members) = self.inner.keepers.lock().choose(nonce, &exclude) else {
                return Err(last_error);
            };
            let genesis = SegmentGenesis {
                format: LOG_FORMAT,
                db: db.clone(),
                writer: self.key(),
                writer_node: self.inner.port.node(),
                segment_key: signer.public_key(),
                base,
                predecessor: predecessor.clone(),
                members: members.clone(),
                masking_base: masking,
                nonce,
            };
            let seg_id = genesis.id();
            let key_fut = self.inner.segment_keys.create(&db.pool, seg_id, &data_key);
            let keepers_fut = futures::future::join_all(members.iter().map(|m| {
                self.call(
                    m.keeper,
                    SegRequest::Genesis {
                        genesis: genesis.clone(),
                    },
                )
            }));
            let (key_res, replies) = tokio::join!(key_fut, keepers_fut);
            let mut created = 0;
            for (member, reply) in members.iter().zip(replies) {
                match reply {
                    Ok(SegReply::Created) => created += 1,
                    Ok(SegReply::Refused(SegRefusal::NotInScope)) => {
                        if key_res.is_ok() {
                            self.record_orphan(db, seg_id, genesis.base);
                        }
                        return Err(Refusal::NotInScope);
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
            match law::genesis_step(
                key_res.is_ok(),
                created,
                members.len(),
                attempt + 1 == GENESIS_ATTEMPTS,
                QUORUM,
            ) {
                law::GenesisStep::Ready => {
                    return Ok((SegmentRef::new(genesis), signer, data_key));
                }
                law::GenesisStep::KeyFailed => {
                    let seg_ref = SegmentRef::new(genesis);
                    self.fence_unused(&seg_ref).await;
                    return Err(key_res.err().map_or(Refusal::Unreachable, segment_key_error));
                }
                law::GenesisStep::Retry => {}
            }
            if key_res.is_ok() {
                self.record_orphan(db, seg_id, genesis.base);
            }
        }
        Err(last_error)
    }

    /// The sealed predecessors of a just-installed segment, newest first: the
    /// one it continues (`old`, with its link's end, chain and quorum fence
    /// certificate), then — if this process wrote `old` — the ones `old`'s
    /// writer remembered, else a best-effort walk of the older links. At most
    /// [`MAX_PREDECESSORS`]; the walk stops at the first unreachable segment.
    async fn sealed_predecessors(
        &self,
        installed: &SegmentRef,
        old: Option<&SegmentRef>,
        old_writer: Option<&WriterCore>,
    ) -> Vec<SealedPredecessor> {
        let Some(old) = old else {
            return Vec::new();
        };
        let entry = |segment: &SegmentRef, link: &Predecessor| match link {
            Predecessor::Segment {
                id,
                end,
                chain,
                fence,
                ..
            } if *id == segment.id => Some(SealedPredecessor {
                segment: segment.clone(),
                end: *end,
                chain: *chain,
                fence: fence.clone(),
                own: None,
            }),
            _ => None,
        };
        let Some(mut first) = entry(old, &installed.genesis.predecessor) else {
            return Vec::new();
        };
        let mut predecessors = Vec::new();
        // The old writer's keys, while its handle lives (a self-seal).
        let own = old_writer.and_then(|writer| {
            let secrets = writer.secrets.lock();
            secrets.as_ref().map(|secrets| {
                (
                    secrets.signer.clone(),
                    writer.state.lock().ends.clone(),
                    secrets.predecessors.clone(),
                )
            })
        });
        if let Some((signer, ends, older)) = own {
            first.own = Some((signer, ends));
            predecessors.push(first);
            predecessors.extend(older);
        } else {
            predecessors.push(first);
            let mut cursor = old.clone();
            while predecessors.len() < MAX_PREDECESSORS {
                let Ok(Some(older)) = self.predecessor(&cursor).await else {
                    break;
                };
                let Some(next) = entry(&older, &cursor.genesis.predecessor) else {
                    break;
                };
                predecessors.push(next);
                cursor = older;
            }
        }
        predecessors.truncate(MAX_PREDECESSORS);
        predecessors
    }

    fn install(
        &self,
        segment: SegmentRef,
        signer: Signer,
        data_key: Key32,
        predecessors: Vec<SealedPredecessor>,
    ) -> WriterHandle {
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
        let pred_end = segment.genesis.predecessor_end();
        let now = Instant::now();
        let writer = Arc::new(WriterCore {
            segment: segment.clone(),
            secrets: Mutex::new(Some(Secrets {
                signer: Arc::new(signer),
                data_key,
                predecessors,
            })),
            created_at: now,
            state: Mutex::new(WriterState {
                next: segment.genesis.base,
                chain: chain_base(segment.id),
                commit: pred_end,
                broken: None,
                beaconed: pred_end,
                last_activity: now,
                ends: Arc::default(),
                encryptions: 0,
            }),
            lanes,
            notify: Notify::new(),
            stop,
            degraded: AtomicBool::new(false),
        });
        tokio::spawn(beacons(writer.clone(), self.inner.config.clone()));
        self.inner
            .writers
            .lock()
            .insert(segment.id, Arc::downgrade(&writer));
        WriterHandle {
            host: Arc::new(self.clone()),
            core: writer,
        }
    }

    // ---- fence --------------------------------------------------------

    async fn fence_recover(&self, segment: &SegmentRef) -> ReadResult<Recovered> {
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
            // `Unreachable` here means no quorum fenced: `seal` reads it as
            // `Recovered::NoQuorum`, `fence` as an unknown outcome.
            return Err(if reached < QUORUM {
                Refusal::Unreachable
            } else if out_of_scope >= QUORUM {
                Refusal::NotInScope
            } else if let Some(remaining_ms) = silent {
                Refusal::NotSilent { remaining_ms }
            } else {
                Refusal::Unreachable
            });
        }
        let end = fenced
            .iter()
            .map(|(_, s)| s.accepted)
            .max()
            .unwrap_or(segment.genesis.predecessor_end());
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
        let (chain, seal) = if end == segment.genesis.predecessor_end() {
            (chain_base(segment.id), None)
        } else {
            match tip {
                Some(seal)
                    if seal.last == end && seal_verifies(&segment.genesis, segment.id, &seal) =>
                {
                    (seal.chain, Some(seal))
                }
                _ => return Err(Refusal::Corrupted),
            }
        };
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
            return Err(Refusal::Unreachable);
        }
        Ok(Recovered {
            end,
            masking,
            chain,
            seal,
            certificate,
        })
    }

    async fn repair(
        &self,
        segment: SegmentId,
        source: KeeperId,
        target: KeeperId,
        mut have: Lsn,
        end: Lsn,
    ) -> bool {
        while have < end {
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

    /// Fences `segment` at a quorum and recovers its end. Idempotent: an
    /// outcome that reached no quorum after the fence was sent is
    /// `Unknown(Keepers)`; retry.
    pub async fn fence(&self, segment: &SegmentRef) -> WriteResult<FenceCertificate> {
        self.scoped(segment.db())?;
        if let Some(writer) = self.inner.writers.lock().get(&segment.id).and_then(Weak::upgrade) {
            writer.mark(Refusal::Fenced);
        }
        self.fence_recover(segment)
            .await
            .map(|recovered| recovered.certificate)
            .map_err(|e| after_send(e, UnknownCause::Keepers))
    }

    // ---- append -------------------------------------------------------

    /// Seals every record payload under `K_S` (random nonce, AES-256-GCM) and
    /// appends ciphertext to a quorum of keepers. Refuses `Expired` once
    /// `D_seg` (`segment_lifetime`) has elapsed or the batch would pass
    /// `max_segment_records`.
    ///
    /// API-v1 §5.2: the failure is `Definite` only if nothing was sent
    /// (`Gap`, `TooLarge`, a roll due, the writer already broken or degraded,
    /// payload sealing failed), or every member refused the batch and some
    /// answered `Fenced` (else `Expired`): then no keeper holds it. Every
    /// other failure is `Unknown(Append)`, a post-send `Fenced` with a member
    /// that may hold the batch included: reseal, and the recovered end `E`
    /// tells whether the batch landed. Either way the writer is marked for
    /// reseal. `Writer::append` of the handle over `writer`.
    async fn writer_append(
        &self,
        writer: &Arc<WriterCore>,
        at: Lsn,
        records: Vec<Record>,
    ) -> WriteResult<Appended> {
        let writer = writer.clone();
        let segment = &writer.segment;
        // The handle's keys: absent once it dropped (nothing may seal then).
        let (signer, data_key) = {
            let secrets = writer.secrets.lock();
            let secrets = secrets.as_ref().ok_or(Refusal::NotWriter)?;
            (secrets.signer.clone(), secrets.data_key.clone())
        };
        if records.len() > logkeeper_contract::MAX_APPEND_RECORDS {
            return Err(Refusal::TooLarge {
                max: logkeeper_contract::MAX_APPEND_RECORDS,
            }
            .into());
        }
        let (last, batch_chain, receivers) = {
            let mut state = writer.state.lock();
            if roll_due(
                writer.created_at.elapsed(),
                state.encryptions,
                self.inner.config.segment_lifetime,
                self.inner.config.max_segment_records,
            ) || state.encryptions.saturating_add(records.len() as u64)
                > self.inner.config.max_segment_records
            {
                state.broken = Some(Refusal::Expired);
                return Err(Refusal::Expired.into());
            }
            // Nothing is sent below: each refusal here is definite.
            let degraded = writer.degraded.load(Ordering::Relaxed);
            if !law::writer_may_append(true, state.broken.is_some(), degraded) {
                return Err(state.broken.clone().unwrap_or(Refusal::Unreachable).into());
            }
            if at != state.next {
                return Err(Refusal::Gap {
                    accepted: Lsn(state.next.0 - 1),
                }
                .into());
            }
            if records.is_empty() {
                return Ok(Appended {
                    end: Lsn(at.0 - 1),
                    chain: state.chain,
                    witnessed: TimeWitness::default(),
                });
            }
            // Seal payloads under K_S with random nonces; keepers store ciphertext only.
            // Count every encryption under K_S (including unacknowledged/failed appends).
            let mut sealed_records = Vec::with_capacity(records.len());
            for (i, record) in records.into_iter().enumerate() {
                state.encryptions = state.encryptions.saturating_add(1);
                let pos = Lsn(at.0 + i as u64);
                let ct = seal_record_payload(
                    &data_key,
                    segment.id,
                    pos,
                    record.masking,
                    &record.bytes,
                )
                .map_err(|_| Refusal::Unreachable)?;
                sealed_records.push(Record {
                    bytes: ct.into(),
                    masking: record.masking,
                });
            }
            let last = Lsn(at.0 + sealed_records.len() as u64 - 1);
            state.chain = sealed_records
                .iter()
                .fold(state.chain, |chain, record| chain_step(&chain, record));
            let batch_chain = state.chain;
            state.next = Lsn(last.0 + 1);
            state.last_activity = Instant::now();
            let seal = sign_seal(&signer, segment.id, last, batch_chain, state.commit);
            let ends = Arc::make_mut(&mut state.ends);
            if ends.len() == MAX_BATCH_ENDS {
                ends.pop_front();
            }
            ends.push_back((last, batch_chain));
            let request = SegRequest::Append {
                segment: segment.id,
                at,
                records: sealed_records,
                seal,
            };
            (last, batch_chain, writer.send(&request))
        };
        let mut pending: FuturesUnordered<_> = receivers
            .into_iter()
            .zip(segment.genesis.members.iter().map(|m| m.keeper))
            .map(|(receiver, keeper)| async move { (keeper, receiver.await) })
            .collect();
        let mut acks = Vec::new();
        let mut fenced = false;
        let mut expired = false;
        // Whether some member may hold this batch: it accepted (even below
        // `last`), or its reply never came back, so it may have stored the
        // batch unseen. Only when every member definitely refused is
        // `Expired` a promise that nothing of the batch was appended.
        let mut maybe_held = false;
        while let Some((keeper, reply)) = pending.next().await {
            if !matches!(reply, Ok(Ok(SegReply::Refused(_)))) {
                maybe_held = true;
            }
            match law::break_on(member_answer(&reply, last)) {
                None => {
                    if let Ok(Ok(SegReply::Accepted { witnessed_us, .. })) = reply {
                        acks.push((keeper, witnessed_us));
                    }
                }
                Some(law::Break::Fenced) => fenced = true,
                Some(law::Break::Expired) => expired = true,
                Some(law::Break::Degraded) => writer.degraded.store(true, Ordering::Relaxed),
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
                    match law::break_on(member_answer(&reply, Lsn(0))) {
                        None => {}
                        Some(law::Break::Fenced) => writer.mark(Refusal::Fenced),
                        Some(law::Break::Expired) => writer.mark(Refusal::Expired),
                        Some(law::Break::Degraded) => {
                            writer.degraded.store(true, Ordering::Relaxed)
                        }
                    }
                }
            });
        }
        if fenced {
            writer.mark(Refusal::Fenced);
        } else if expired {
            writer.mark(Refusal::Expired);
        }
        if acks.len() >= QUORUM {
            let witnessed = TimeWitness::of(acks);
            {
                let mut state = writer.state.lock();
                state.commit = state.commit.max(last);
            }
            writer.notify.notify_one();
            Ok(Appended {
                end: last,
                chain: batch_chain,
                witnessed,
            })
        } else {
            // The batch was sent and no quorum acknowledged it (API-v1 §5.2).
            match law::append_outcome(true, maybe_held, fenced, expired) {
                law::AppendOutcome::Definite(law::Break::Fenced) => {
                    writer.mark(Refusal::Fenced);
                    Err(Refusal::Fenced.into())
                }
                law::AppendOutcome::Definite(law::Break::Expired) => {
                    writer.mark(Refusal::Expired);
                    Err(Refusal::Expired.into())
                }
                // A member may hold the batch (or every member refused it for
                // another reason): unknown. The writer is broken either way,
                // so its next append refuses before sending.
                _ => {
                    writer.mark(if fenced {
                        Refusal::Fenced
                    } else if expired {
                        Refusal::Expired
                    } else {
                        Refusal::Unreachable
                    });
                    Err(WriteError::unknown(UnknownCause::Append))
                }
            }
        }
    }

    // ---- query and reads ----------------------------------------------

    /// One fresh-read query (`IDEAL.md` §0.3 item 1, single reader rule):
    /// asks all three members and returns as soon as a quorum answers; if ANY
    /// responder in that quorum is fenced, the result is `fenced: true` at once
    /// without waiting for the third member.
    pub async fn query(&self, segment: &SegmentRef) -> ReadResult<Query> {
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
            if states.len() >= QUORUM {
                return Ok(combine(&states));
            }
        }
        Err(if out_of_scope >= QUORUM {
            Refusal::NotInScope
        } else if not_found >= QUORUM {
            Refusal::NotFound
        } else {
            Refusal::Unreachable
        })
    }

    /// The single reader rule (`IDEAL.md` §0.3 item 1): re-read the head (never
    /// a cached `Cold`), query its segment, re-read on `fenced`, re-query
    /// until one post-invocation response from an all-unfenced quorum shows
    /// `commit >= target`.
    pub async fn fresh(&self, db: &DbRef) -> ReadResult<Fresh> {
        let deadline = Instant::now() + self.inner.config.fresh_deadline;
        let mut pause = Duration::from_millis(1);
        let mut last_head_version = None;
        loop {
            let head = self.head(db).await?.ok_or(Refusal::NotFound)?;
            let same_head = last_head_version == Some(head.version);
            last_head_version = Some(head.version);
            let segment = match &head.value {
                Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
                _ => return Ok(Fresh::Settled(head)),
            };
            if same_head {
                if Instant::now() >= deadline {
                    return Err(Refusal::Unreachable);
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(
                    self.inner
                        .config
                        .beacon_interval
                        .max(Duration::from_millis(1)),
                );
            }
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
                    Ok(_) | Err(Refusal::Unreachable) => {}
                    Err(Refusal::NotFound) => break,
                    Err(error) => return Err(error),
                }
                if Instant::now() >= deadline {
                    return Err(Refusal::Unreachable);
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
                return Err(Refusal::Unreachable);
            }
        }
    }

    pub async fn genesis(&self, segment: SegmentId, members: &[Member]) -> ReadResult<SegmentRef> {
        let replies = futures::future::join_all(
            members
                .iter()
                .map(|m| self.call(m.keeper, SegRequest::Describe { segment })),
        )
        .await;
        replies
            .into_iter()
            .find_map(|reply| match reply {
                Ok(SegReply::Described { genesis }) if genesis.id() == segment => {
                    Some(SegmentRef::new(genesis))
                }
                _ => None,
            })
            .ok_or(Refusal::NotFound)
    }

    pub async fn predecessor(&self, segment: &SegmentRef) -> ReadResult<Option<SegmentRef>> {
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

    async fn recorded_end(&self, segment: &SegmentRef) -> ReadResult<Option<Lsn>> {
        if let Some(end) = self.inner.ends.lock().get(&segment.id) {
            return Ok(Some(*end));
        }
        let Some(head) = self.head(segment.db()).await? else {
            return Ok(None);
        };
        let mut cursor = match head.value {
            Head::Hot { genesis, .. } => genesis,
            // TERM-v1 (API-v1 §4.4): the fenced final segment ends at `end`,
            // and its predecessors are walked exactly as from a hot genesis.
            Head::End {
                end,
                cause:
                    EndCause::Terminal {
                        last: Some(last), ..
                    },
                ..
            } => {
                let last = *last;
                self.inner.ends.lock().insert(last.id(), end);
                if last.id() == segment.id {
                    return Ok(Some(end));
                }
                last
            }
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

    /// Reads committed ciphertext records from keepers, verifies writer batch
    /// seals, fetches `K_S` from the key home (cached <= `L_key`), opens
    /// payloads, and returns plaintext records plus the ciphertext chain digest.
    pub async fn read(&self, segment: &SegmentRef, from: Lsn, max: usize) -> ReadResult<Page> {
        self.scoped(segment.db())?;
        let (committed, sealed) = match self.recorded_end(segment).await? {
            Some(end) => (end, true),
            None => {
                let query = self.query(segment).await?;
                if query.fenced {
                    match self.recorded_end(segment).await? {
                        Some(end) => (end, true),
                        None => {
                            if let Err(SegmentKeyError::Punctured) = self
                                .inner
                                .segment_keys
                                .get(&segment.genesis.db.pool, segment.id)
                                .await
                            {
                                return Err(Refusal::Punctured);
                            }
                            return Err(Refusal::Fenced);
                        }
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
                chain: chain_base(segment.id),
            });
        }
        // Fetch K_S (cached <= L_key): if deleted, refuses Punctured immediately.
        let seg_key = self
            .inner
            .segment_keys
            .get(&segment.genesis.db.pool, segment.id)
            .await
            .map_err(segment_key_error)?;
        let page_max = max.min(logkeeper_proto::MAX_RECORDS as usize);
        let ask = page_max.max(logkeeper_contract::MAX_APPEND_RECORDS);
        let want = (committed.0 - from.0 + 1).min(ask as u64) as u32;
        let mut best: Vec<(Lsn, Record)> = Vec::new();
        let mut best_base_chain = chain_base(segment.id);
        let mut trimmed = None;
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
                        best_base_chain = chain;
                    }
                    if best.len() == (want as usize).min(page_max) {
                        break;
                    }
                }
                Ok(SegReply::Refused(SegRefusal::Trimmed { base })) => trimmed = Some(base),
                _ => {}
            }
        }
        if best.is_empty() {
            return Err(match trimmed {
                Some(base) => Refusal::Trimmed { base },
                None => Refusal::Unreachable,
            });
        }
        let mut end_chain = best_base_chain;
        let mut opened = Vec::with_capacity(best.len());
        for (pos, ct_record) in best {
            end_chain = chain_step(&end_chain, &ct_record);
            let plaintext = open_record_payload(
                &seg_key.key,
                segment.id,
                pos,
                ct_record.masking,
                &ct_record.bytes,
            )
            .map_err(|_| Refusal::Corrupted)?;
            opened.push((
                pos,
                Record {
                    bytes: plaintext.into(),
                    masking: ct_record.masking,
                },
            ));
        }
        Ok(Page {
            records: opened,
            committed,
            sealed,
            chain: end_chain,
        })
    }

    pub async fn feed(&self, db: &DbRef, from: Lsn, max: usize) -> ReadResult<Feed> {
        feed_via(self, db, from, max).await
    }

    /// Writer only: reclaims a prefix of `segment` covered by a verified
    /// [`Checkpoint`], advancing the keepers' lowest retained position `base`
    /// up to `min(coverage.through, accepted) + 1`.
    /// Trims a covered prefix of `segment` (K6). Idempotent: a trim sent and
    /// acknowledged by no member is `Unknown(Keepers)`; retry.
    pub async fn trim(&self, segment: &SegmentRef, coverage: &Checkpoint) -> WriteResult<()> {
        self.scoped(segment.db())?;
        if segment.genesis.writer != self.key() {
            return Err(Refusal::NotWriter.into());
        }
        let db_matches = coverage.db == *segment.db();
        // A checkpoint through `u64::MAX` names no trimmable prefix (K6):
        // refused before it is verified.
        let verified = db_matches && coverage.through.0 < u64::MAX && {
            let roots = self.roots();
            coverage.verify(self.verifier(), roots.as_ref())?;
            true
        };
        let Some(through) = law::trim_through(db_matches, verified, coverage.through.0) else {
            return Err(Refusal::InvalidBasis.into());
        };
        let through = Lsn(through);
        // Never trim a keeper past what every member of the segment has
        // accepted: otherwise a lagging keeper at `m < through` cannot be
        // repaired if one of the two ahead keepers later loses its WAL.
        let mut safe_through = None;
        for attempt in 0..4u32 {
            let states = futures::future::join_all(segment.genesis.members.iter().map(|m| {
                self.call(
                    m.keeper,
                    SegRequest::Query {
                        segment: segment.id,
                    },
                )
            }))
            .await;
            let mut answered = Vec::with_capacity(segment.genesis.members.len());
            for reply in states {
                if let Ok(SegReply::State(state)) | Ok(SegReply::Fenced(state)) = reply {
                    answered.push(state.accepted);
                }
            }
            if answered.len() < QUORUM {
                // Only queries were sent: nothing was trimmed.
                return Err(Refusal::Unreachable.into());
            }
            if answered.len() < segment.genesis.members.len() {
                // One member is unreachable: defer trim rather than reclaiming
                // records it may still need for future tail repair.
                return Ok(());
            }
            let min_accepted = answered.into_iter().min().unwrap_or(Lsn(0));
            let bound = through.min(min_accepted);
            safe_through = Some(bound);
            if bound == through || attempt == 3 {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let through = match safe_through {
            Some(bound) if bound >= segment.genesis.base => bound,
            _ => return Ok(()),
        };
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Trim {
                    segment: segment.id,
                    through,
                },
            )
        }))
        .await;
        if replies.iter().any(|r| matches!(r, Ok(SegReply::State(_)))) {
            if let Some(writer) = self.inner.writers.lock().get(&segment.id).and_then(Weak::upgrade) {
                let mut state = writer.state.lock();
                let ends = Arc::make_mut(&mut state.ends);
                while ends.get(1).is_some_and(|(last, _)| *last <= through) {
                    ends.pop_front();
                }
            }
            Ok(())
        } else {
            Err(WriteError::unknown(UnknownCause::Keepers))
        }
    }

    /// Drops a fenced segment (`IDEAL.md` §0.1, §0.2): verifies `coverage`
    /// (`Checkpoint::verify` + `through >= E(S)` + fenced + not active head),
    /// deletes `K_S` from the key home, then asks keepers to drop bytes.
    pub async fn drop_segment(
        &self,
        segment: &SegmentRef,
        coverage: &Checkpoint,
    ) -> WriteResult<()> {
        self.scoped(segment.db())?;
        let roots = self.roots();
        admit_drop(self, segment, coverage, self.verifier(), roots.as_ref()).await?;
        // Cryptographic erasure first: delete K_S in the key home. Once the
        // delete is sent, an unreachable key home is an unknown outcome
        // (idempotent: a `K_S` tombstone is permanent; retry).
        self.inner
            .segment_keys
            .delete(segment.id)
            .await
            .map_err(|e| after_send(segment_key_error(e), UnknownCause::Keepers))?;
        // Hygiene: ask keepers to drop ciphertext bytes. `admit_drop` already
        // proved a quorum is fenced and `K_S` is now permanently deleted, so a
        // lagging minority keeper that missed the earlier fence gets fenced and
        // dropped as best-effort hygiene — never return `NotFenced` after `K_S`
        // is already gone (`IDEAL.md` §0.1).
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Drop {
                    segment: segment.id,
                },
            )
        }))
        .await;
        for (member, reply) in segment.genesis.members.iter().zip(replies) {
            if let Ok(SegReply::Refused(SegRefusal::NotFenced)) = reply {
                let _ = self
                    .call(
                        member.keeper,
                        SegRequest::Fence {
                            segment: segment.id,
                        },
                    )
                    .await;
                let _ = self
                    .call(
                        member.keeper,
                        SegRequest::Drop {
                            segment: segment.id,
                        },
                    )
                    .await;
            }
        }
        Ok(())
    }

    /// Keeper-witnessed wall time for `scope.cell`, with no write and no
    /// segment: one round to every keeper the directory lists. An answer
    /// counts only if it verifies for `(scope.cell, nonce)` under the
    /// keeper's identity and names the keeper and zone listed. Answers more
    /// than `MAX_WITNESS_STEP` above their median are dropped
    /// ([`Witnessed::inliers`]); the rest must span [`QUORUM`] distinct
    /// zones, and `lo`/`hi` are their min/max.
    pub async fn witness(&self, scope: &Scope, nonce: [u8; 32]) -> ReadResult<Witnessed> {
        let members = self.inner.keepers.lock().members.clone();
        let replies = futures::future::join_all(members.iter().map(|member| async move {
            let request = SegRequest::Witness {
                cell: scope.cell.clone(),
                nonce,
            };
            (member, self.call(member.keeper, request).await)
        }))
        .await;
        let mut answers: Vec<SignedWitness> = Vec::new();
        let mut refused = false;
        for (member, reply) in replies {
            match reply {
                Ok(SegReply::Witnessed(answer))
                    if answer.keeper == member.keeper
                        && answer.zone == member.zone
                        && !answers.iter().any(|a| a.keeper == answer.keeper)
                        && answer.verifies(&scope.cell, &nonce, self.verifier()) =>
                {
                    answers.push(answer);
                }
                Ok(SegReply::Refused(SegRefusal::NotInScope)) => refused = true,
                _ => {}
            }
        }
        if Witnessed::zones(&Witnessed::inliers(&answers)) >= QUORUM {
            Ok(Witnessed::of(answers))
        } else if refused {
            Err(Refusal::NotInScope)
        } else {
            Err(Refusal::Unreachable)
        }
    }
}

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

async fn beacons(writer: Arc<WriterCore>, config: LogConfig) {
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
        // The handle dropped: no key signs any more.
        let Some(signer) = strong.signer() else {
            return;
        };
        let request = {
            let mut state = strong.state.lock();
            let now = Instant::now();
            if strong.created_at.elapsed() >= config.segment_lifetime {
                state.broken = Some(Refusal::Expired);
                return;
            }
            let due = state.commit > state.beaconed
                || now >= state.last_activity + config.beacon_interval;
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
                    &signer,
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
                    Ok(Ok(SegReply::Refused(SegRefusal::Fenced))) => Refusal::Fenced,
                    Ok(Ok(SegReply::Refused(SegRefusal::Expired | SegRefusal::NotFound))) => {
                        Refusal::Expired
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

impl Heads for Log {
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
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
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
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
    ) -> BoxFuture<'a, WriteResult<Sealed>> {
        Box::pin(Log::seal(self, db, expected, next))
    }
}

impl Reads for Log {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        Box::pin(Log::head(self, db))
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>> {
        Box::pin(Log::fresh(self, db))
    }

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>> {
        Box::pin(Log::query(self, segment))
    }

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Page>> {
        Box::pin(Log::read(self, segment, from, max))
    }

    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>> {
        Box::pin(Log::predecessor(self, segment))
    }

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        members: &'a [Member],
    ) -> BoxFuture<'a, ReadResult<SegmentRef>> {
        Box::pin(Log::genesis(self, segment, members))
    }
}

impl Maintenance for Log {
    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>> {
        Box::pin(Log::fence(self, segment))
    }

    fn trim<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(Log::trim(self, segment, coverage))
    }

    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(Log::drop_segment(self, segment, coverage))
    }
}

impl Clock for Log {
    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, ReadResult<Witnessed>> {
        Box::pin(Log::witness(self, scope, nonce))
    }
}

/// A [`WriterHandle`] reaches the log that installed it through this.
impl WriterHost for Log {
    fn append<'a>(
        &'a self,
        core: &'a Arc<WriterCore>,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, WriteResult<Appended>> {
        Box::pin(self.writer_append(core, at, records))
    }

    fn checkpoint(&self, core: &WriterCore, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint> {
        self.writer_checkpoint(core, through, root, last_masking)
    }

    fn committed_seal(&self, core: &WriterCore, through: Lsn) -> ReadResult<BatchSeal> {
        Self::own_committed_seal(core, through)
    }

    fn needs_reseal(&self, core: &WriterCore) -> bool {
        self.writer_needs_reseal(core)
    }

    fn reseal(
        &self,
        handle: WriterHandle,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>> {
        let log = self.clone();
        Box::pin(async move { log.reseal_handle(handle, checkpoint).await })
    }

    fn release(&self, segment: SegmentId) {
        let mut writers = self.inner.writers.lock();
        // Only a core that no handle holds any more is forgotten.
        if writers
            .get(&segment)
            .is_some_and(|core| core.upgrade().is_none_or(|core| core.released()))
        {
            writers.remove(&segment);
        }
    }
}
