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

mod clock;
mod genesis;
mod heads;
mod maintenance;
mod reads;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::BoxFuture;
use logkeeper_contract::{
    Appended, BatchSeal, CellId, Checkpoint, D_SEG, DbRef, Digest32,
    Head, HeadRecord, IdentityVerifier,
    KeeperId, KeyDigest, Lsn, MAX_SEGMENT_RECORDS,
    ReadResult, Refusal, ResealFailed, Sealed, UnknownCause, WriteError, WriteResult, Writer,
    Member, Next, PoolId, QUORUM, Record, RootFetch,
    SegmentId, SegmentKeyError, SegmentKeys, SegmentRef,
    TimeWitness, chain_step,
    roll_due, seal_record_payload,
};
use logkeeper_law as law;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use tokio::time::Instant;

use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use crate::port::{KeeperPort, PortError};
use crate::writer::{
    MAX_BATCH_ENDS, WriterCore,
    WriterHandle, WriterHost, sign_seal,
};
use crate::register::{self, RegisterError, RegisterStore, head_key};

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
