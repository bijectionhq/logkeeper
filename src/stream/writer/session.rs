//! The virtual-log session: `journal_contract::Journal` over chains of
//! segments (CONTRACT.md §2–§7, SPEC §5, annex 2 §2.4–§2.6).
//!
//! - **Ids and positions.** A log's `StreamId` is its root genesis digest;
//!   positions run on across segments. The session maps them to segments.
//! - **Segment cache.** Every segment a walk, an extend or a backward step
//!   meets is cached by base. The newest cached segment is the first hint of
//!   the next walk; the archive's hint objects and root object follow.
//! - **Tenure.** A claim is a chain claim (OD-SP5: one claim kind; each
//!   keeper grants it on fence, scope, and release-or-quiet); the resulting
//!   holder handle keeps the tenure across extends (its own or the placement
//!   watch's) until it releases, ends or is fenced.
//! - **AR5.** Every hop over a committed `Extend` is checked under the
//!   region's anchor set, and a walk whose hints are all forgotten starts
//!   from the verified-terminal walk over the archive.
//! - **Trim.** The tail trims at `through`; every older unforgotten segment
//!   with positions at or below `through` is trimmed in the background.
//! - **Archive.** `View.archived` is the archive cut; `Durability::Archived`
//!   appends wait for it. A read below the keeper floor falls through to
//!   the verified archive (CONTRACT §6, O7).

mod holder;
mod watch;

use std::{
    collections::{BTreeMap, HashMap},
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use journal_contract::next::{
    BoxFuture, Durability, Epoch, Genesis as Root, Journal, JournalError, JournalId, Lsn, Mode,
    NodeId, Page, Placement, Reader, Result, Scope, Stamp, StreamId, Tenure, View,
};
use journal_history::{
    KeeperId,
    attest::{RosterEntry, RosterRecord},
    kernel::{Ballot, DATA_VOTERS, Ensemble, Genesis, Params, Prev},
};
use parking_lot::{Mutex, RwLock};
use tokio::{sync::Mutex as AsyncMutex, time::Instant};
use tokio_util::sync::CancellationToken;

use super::{
    hints::ArchiveHints,
    network::Network,
    roster::Roster,
    verify::{Hop, Verifier},
};
use crate::stream::{
    Body,
    kwire::Transport,
    placement,
    proposer::{
        access,
        chain::{self, ChainObserved, Segment, Start, chain_observe},
        create::{self, Joined},
        driver::{RPC_TIMEOUT, contract_error},
        holder::Success,
        observe::{ObserveMode, ObservedView},
        outcome::Failure,
        read,
        seal::{RetiredBallots, SealRoute},
    },
    transport::NodeIdentity,
};
use holder::{Command, HolderHandle, Observer, ProposedRefusal};

/// Roster reads are reused this long unless a placement was refused.
const ROSTER_TTL: Duration = Duration::from_secs(1);
/// Archive cut reads for `head` are reused this long.
const ARCHIVE_TTL: Duration = Duration::from_millis(500);
const ARCHIVE_POLL: Duration = Duration::from_millis(25);
const ARCHIVE_WAIT: Duration = Duration::from_secs(10);
/// Placement attempts after `Expired` (I7).
const PLACEMENTS: usize = 3;
/// Segments a backward step or a background trim visits at most.
const MAX_BACK: usize = 64;
const ROSTER_PAGE: usize = 256;
/// Roster snapshot pointers a cold roster fold tries before position 1.
const SNAPSHOT_TRIES: usize = 4;

/// The result of a chain claim, for the steward.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sealed {
    pub tail: Genesis,
    pub tail_id: StreamId,
    pub base: Lsn,
    pub head: Lsn,
    pub floor: Lsn,
    pub ended: bool,
}

/// A successor genesis that satisfies `extend_ok` by construction: the
/// holder that issues the `Extend` at `at` under `epoch` on `tail`.
#[allow(clippy::too_many_arguments)]
pub fn successor_genesis(
    tail: &Genesis,
    tail_id: StreamId,
    at: Lsn,
    epoch: u64,
    members: Ensemble,
    roster_at: Lsn,
    journal: JournalId,
    writer_scope: Scope,
    reader_scope: Scope,
    nonce: u128,
) -> Genesis {
    Genesis {
        journal,
        nonce,
        roster_at,
        params: tail.params,
        members,
        base: at,
        prev: Some(Prev {
            log: tail.log_id(),
            stream: tail_id,
            base: at,
            epoch_floor: epoch,
            // The holder rebinds it to its `last_masking` at the `Extend`.
            masking_base: Lsn(0),
            ensemble: tail.members.clone(),
            writer_scope: tail.writer_scope.clone(),
        }),
        writer_scope,
        reader_scope,
        durability: tail.durability,
        // The holder rebinds it to the config in force at its `Extend`.
        config: tail.config,
        fork: tail.fork,
    }
}

/// A placement for the holder to extend onto. The holder binds `base` and
/// `prev` to the head it freezes at (H4).
fn placed(
    tail: &Genesis,
    journal: JournalId,
    members: Ensemble,
    roster_at: Lsn,
    writer_scope: Scope,
    reader_scope: Scope,
) -> Genesis {
    Genesis {
        journal,
        nonce: fresh_nonce(),
        roster_at,
        params: tail.params,
        members,
        base: tail.base,
        prev: None,
        writer_scope,
        reader_scope,
        durability: tail.durability,
        config: tail.config,
        fork: tail.fork,
    }
}

/// The first segment of a log: the root's fields, `base = 0`, no `prev`.
pub(super) fn first_segment(root: &Root, members: Ensemble, roster_at: Lsn) -> Option<Genesis> {
    let spec = root.spec();
    Some(Genesis {
        journal: root.journal(),
        nonce: spec.nonce,
        roster_at,
        params: Params {
            n: u8::try_from(members.len()).ok()?,
            quiet_ms: spec.quiet_ms,
            quota_bytes: spec.quota_bytes,
            max_record_bytes: spec.max_record_bytes,
            max_batch_bytes: spec.max_batch_bytes,
        },
        members,
        base: Lsn(0),
        prev: None,
        writer_scope: spec.writer_scope.clone(),
        reader_scope: spec.reader_scope.clone(),
        durability: spec.durability,
        config: spec.config,
        fork: spec.fork,
    })
}

fn fresh_nonce() -> u128 {
    loop {
        let nonce = uuid::Uuid::new_v4().as_u128();
        if nonce != 0 {
            return nonce;
        }
    }
}

fn keepers(segment: &Segment) -> Vec<KeeperId> {
    segment
        .genesis
        .members
        .iter()
        .map(|(member, _)| member.keeper)
        .collect()
}

/// One node's handle. Clones share a proposal and every log's session state.
#[derive(Clone)]
pub struct Keepers(Arc<Session>);

struct Journaled {
    first: Segment,
    initial: Vec<RosterEntry>,
}

struct CachedRoster {
    roster: Roster,
    checked: Option<Instant>,
}

pub(crate) struct Session {
    journal: JournalId,
    transport: Arc<dyn Transport>,
    hints: ArchiveHints,
    /// AR5 under the region's anchor set; `None` without anchors.
    verifier: Option<Arc<Verifier>>,
    journals: HashMap<JournalId, Journaled>,
    rosters: AsyncMutex<HashMap<JournalId, CachedRoster>>,
    proposal: u128,
    logs: Mutex<HashMap<StreamId, Arc<Log>>>,
    shutdown: CancellationToken,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Per-log session state.
#[derive(Default)]
pub(crate) struct Log {
    /// Known segments by base. Learned only from walks, extends and backward
    /// steps, so every entry is on the chain.
    segments: Mutex<BTreeMap<Lsn, Segment>>,
    elections: AsyncMutex<RetiredBallots>,
    holder: RwLock<Option<HolderHandle>>,
    /// The highest head and archive cut seen; both are monotone.
    head: AtomicU64,
    archived: AtomicU64,
    archive_checked: AsyncMutex<Option<Instant>>,
    /// Older segments already trimmed through a position by this session.
    trimmed: Mutex<HashMap<StreamId, Lsn>>,
}

impl Log {
    fn learn(&self, segment: &Segment) {
        self.segments
            .lock()
            .insert(segment.base(), segment.clone());
    }

    fn learn_all(&self, segments: &[Segment]) {
        let mut known = self.segments.lock();
        for segment in segments {
            known.insert(segment.base(), segment.clone());
        }
    }

    fn tail(&self) -> Option<Segment> {
        self.segments.lock().values().next_back().cloned()
    }

    fn newest_first(&self) -> Vec<Segment> {
        self.segments.lock().values().rev().cloned().collect()
    }

    fn cached_predecessor(&self, segment: &Segment) -> Option<Segment> {
        let prev = segment.genesis.prev.as_ref()?;
        self.segments
            .lock()
            .range(..segment.base())
            .next_back()
            .map(|(_, found)| found.clone())
            .filter(|found| found.id == prev.stream)
    }

    fn holder_for(&self, ballot: Ballot) -> Option<HolderHandle> {
        self.holder
            .read()
            .clone()
            .filter(|holder| holder.ballot() == ballot && !holder.closed())
    }
}

/// Learns segment switches from a tenure. The hint register is written by
/// the successor's keepers (J5), never by the session.
struct LogObserver {
    state: Arc<Log>,
}

impl Observer for LogObserver {
    fn switched(&self, segment: &Segment) {
        self.state.learn(segment);
    }
}

impl Keepers {
    /// One node's handle on `journal`, with the node's certificate and the
    /// deployment's discovery, archive and anchors (CONTRACT §5).
    pub async fn connect(journal: JournalId, identity: NodeIdentity) -> io::Result<Self> {
        Ok(Self::open(journal, Network::from_environment(identity).await?))
    }

    pub fn open(journal: JournalId, network: Network) -> Self {
        let journals = network
            .anchors
            .iter()
            .filter_map(|anchor| {
                let first = Segment::new(anchor.genesis().clone())?;
                Some((
                    first.genesis.journal,
                    Journaled {
                        first,
                        initial: anchor.initial().to_vec(),
                    },
                ))
            })
            .collect();
        let verifier = Verifier::new(network.transport.clone(), &network.anchors).map(Arc::new);
        Self(Arc::new(Session {
            journal,
            hints: ArchiveHints::new(network.store, verifier.clone()),
            verifier,
            transport: network.transport,
            journals,
            rosters: AsyncMutex::default(),
            proposal: fresh_nonce(),
            logs: Mutex::default(),
            shutdown: CancellationToken::new(),
        }))
    }

    /// SPEC P6 (`T_cert` 24 h, renewed every 8 h over the same key): install
    /// a renewed certificate chain in place. Refused unless `identity` has
    /// the same key digest (and names the same node, scope and role), so
    /// every ballot identity stays what keepers recorded in the tenures.
    /// Calls in flight finish on their connections, which then close; new
    /// connections present the new chain. Live tenures, holders and
    /// sessions are untouched: a renewal never makes a holder release.
    pub fn renew(&self, identity: NodeIdentity) -> io::Result<()> {
        if identity.key_digest() != self.0.transport.identity_id() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a renewal keeps the key: the key digest is every ballot's identity",
            ));
        }
        self.0.transport.renew(identity)
    }

    /// The node transport this session calls keepers through.
    pub fn transport(&self) -> Arc<dyn Transport> {
        self.0.transport.clone()
    }

    /// The journal this handle creates logs on by default.
    pub fn journal(&self) -> JournalId {
        self.0.journal
    }

    /// This node's ballot at `epoch`: the tenure key is the node's key
    /// digest and `node` the node id its certificate names (`holder_node`).
    pub fn ballot(&self, epoch: Epoch, tenure: Tenure) -> Ballot {
        Ballot {
            epoch: epoch.0,
            identity: self.0.transport.identity_id(),
            node: self.node(),
            proposal: self.0.proposal,
            tenure,
        }
    }

    /// The node id this handle's certificate names.
    pub fn node(&self) -> NodeId {
        self.0.transport.node_id()
    }

    /// The log id of `journal`'s own log (roster records), from its anchor.
    pub fn journal_log(&self, journal: JournalId) -> Option<StreamId> {
        self.0
            .journals
            .get(&journal)
            .map(|journaled| journaled.first.genesis.log_id())
    }

    fn log(&self, log: StreamId) -> Arc<Log> {
        let state = self.0.logs.lock().entry(log).or_default().clone();
        let empty = state.segments.lock().is_empty();
        if empty
            && let Some(journaled) = self
                .0
                .journals
                .values()
                .find(|journaled| journaled.first.genesis.log_id() == log)
        {
            state.learn(&journaled.first);
        }
        state
    }

    fn start<'a>(&'a self, log: StreamId, state: &Log) -> Start<'a> {
        Start {
            log,
            cached: state.newest_first(),
            hints: &self.0.hints,
        }
    }

    // ---- rosters --------------------------------------------------------

    /// `journal`'s roster, folded from its own log. `fresh` forces a read
    /// (after `Expired`).
    pub async fn journal_roster(&self, journal: JournalId, fresh: bool) -> Result<Roster> {
        self.0.roster_of(self, journal, fresh).await
    }

    /// SPEC §5.11: the roster at the newest snapshot pointer of the journal
    /// log `log` whose record reads back as a `Snapshot` on a verified
    /// chain from `first` (the journal's anchored first segment). `None`
    /// when no pointer survives: the fold then starts at position 1. A
    /// lying pointer costs one read.
    async fn roster_snapshot(&self, log: StreamId, first: &Segment) -> Option<Roster> {
        let pointers = self.0.hints.snapshot_pointers(log).await;
        for at in pointers.into_iter().take(SNAPSHOT_TRIES) {
            let Ok(page) = self.read_log(log, at, 1, Duration::ZERO).await else {
                continue;
            };
            let Some((found, bytes)) = page.records.into_iter().next() else {
                continue;
            };
            if found != at {
                continue;
            }
            let Ok(RosterRecord::Snapshot(entries)) = RosterRecord::decode(&bytes) else {
                continue;
            };
            if !self.chain_verified(log, first, at).await {
                continue;
            }
            return Some(Roster {
                at,
                entries,
                snapshot_at: at,
            });
        }
        None
    }

    /// AR5 across the segments of `log` up to the one holding `at`: walk
    /// back from the tail to that segment, then on to `first` (each step
    /// bound by `prev.stream`, the predecessor's genesis digest), and check
    /// every hop over a committed `Extend` from `first` forward with the
    /// verifier. A hop that is not yet certified is taken, as walks take it;
    /// a refused hop refuses the snapshot. Without anchors the digests are
    /// the whole check.
    async fn chain_verified(&self, log: StreamId, first: &Segment, at: Lsn) -> bool {
        let state = self.log(log);
        let Ok(mut segment) = self.tail(log, &state).await else {
            return false;
        };
        let mut path = Vec::new();
        for _ in 0..MAX_BACK {
            if segment.base() < at {
                path.push(segment.clone());
            }
            if segment.genesis.prev.is_none() {
                break;
            }
            let Some(older) = self.predecessor(&state, &segment).await else {
                return false;
            };
            segment = older;
        }
        // `path` runs newest first from the holding segment to `first`.
        if segment.genesis.prev.is_some() || segment.id != first.id || path.is_empty() {
            return false;
        }
        let Some(verifier) = &self.0.verifier else {
            return true;
        };
        for pair in path.windows(2) {
            let (next, pred) = (&pair[0], &pair[1]);
            if verifier.hop(&pred.genesis, pred.id, &next.genesis).await == Hop::Invalid {
                return false;
            }
        }
        true
    }

    /// The home journal's roster position and entries, read afresh (for the
    /// reconciler's roster and custody classes).
    pub async fn roster(&self) -> io::Result<(Lsn, Vec<RosterEntry>)> {
        let roster = self
            .journal_roster(self.0.journal, true)
            .await
            .map_err(io::Error::other)?;
        Ok((roster.at, roster.entries))
    }

    // ---- chain walks ----------------------------------------------------

    async fn observe_tail(
        &self,
        log: StreamId,
        state: &Log,
        mode: ObserveMode,
    ) -> Result<ObservedView> {
        let walk = chain_observe(self.0.transport.clone(), self.start(log, state), mode);
        let ChainObserved { view, walked, .. } = tokio::time::timeout(RPC_TIMEOUT * 2, walk)
            .await
            .map_err(|_| JournalError::Unavailable)?
            .map_err(contract_error)?;
        state.learn_all(&walked);
        state.head.fetch_max(view.head.0, Ordering::Relaxed);
        Ok(view)
    }

    async fn tail(&self, log: StreamId, state: &Log) -> Result<Segment> {
        if let Some(tail) = state.tail() {
            return Ok(tail);
        }
        self.observe_tail(log, state, ObserveMode::Acknowledged)
            .await?;
        state.tail().ok_or(JournalError::Unavailable)
    }

    /// Backward navigation (annex 2 §2.5): the cache, else the predecessor's
    /// members named in `prev.ensemble`.
    async fn predecessor(&self, state: &Log, segment: &Segment) -> Option<Segment> {
        if let Some(found) = state.cached_predecessor(segment) {
            return Some(found);
        }
        let found = chain::predecessor(&self.0.transport, segment).await?;
        state.learn(&found);
        Some(found)
    }

    // ---- create ---------------------------------------------------------

    async fn create_log(&self, root: Root) -> Result<StreamId> {
        // SPEC §5.7: only the fork basis's shape is checked; keepers would
        // refuse the segment genesis at `Join` (`genesis_ok`).
        if !journal_contract::next::fork_well_formed(&root.spec().fork) {
            return Err(JournalError::Unauthorized);
        }
        let log = root.stream_id();
        let state = self.log(log);
        let mut fresh = false;
        let mut created = None;
        // I2 and I7, decided by the keepers (IMPLEMENTATION §8.7): each
        // member of `s₀` writes the log's root through its own archive store
        // before it joins, and answers `Rooted` with the root's genesis when
        // the root names another one. The session joins that genesis, and
        // re-places only after a majority of it answers `Expired`, naming it
        // in `supersedes`. The session never touches the archive bucket.
        let mut adopted: Option<Genesis> = None;
        let mut supersedes = None;
        let mut placements = 0;
        for _ in 0..PLACEMENTS * 2 + 1 {
            let (s0, from_root) = match adopted.take() {
                Some(root_genesis) => (root_genesis, true),
                None => {
                    if placements == PLACEMENTS {
                        break;
                    }
                    placements += 1;
                    let roster = self.journal_roster(root.journal(), fresh).await?;
                    let members = placement::place(roster.entries.iter(), log, DATA_VOTERS, &[])
                        .ok_or(JournalError::Unavailable)?;
                    let s0 = first_segment(&root, members, roster.at)
                        .ok_or(JournalError::Unavailable)?;
                    (s0, false)
                }
            };
            let segment = Segment::new(s0).ok_or(JournalError::Corrupted)?;
            if segment.genesis.log_id() != log {
                return Err(JournalError::Corrupted);
            }
            match create::join(
                self.0.transport.clone(),
                segment.id,
                &segment.genesis,
                supersedes,
            )
            .await
            {
                Ok(Joined::Held) => {
                    created = Some(segment);
                    break;
                }
                // Another placement won the root: join it.
                Ok(Joined::Rooted(root_genesis)) => {
                    adopted = Some(root_genesis);
                    supersedes = None;
                }
                // This s₀ can never be created: re-place on a fresh roster,
                // and ask the keepers for the next root attempt.
                Ok(Joined::Expired) => {
                    fresh = true;
                    supersedes = Some(segment.id);
                }
                Err(JournalError::Unavailable) if from_root => {
                    // The root's s₀ may already be forgotten behind later
                    // segments: creation is idempotent while the log is not
                    // ended, and the walk starts from it.
                    state.learn(&segment);
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(segment) = &created {
            state.learn(segment);
        }
        let view = self
            .observe_tail(log, &state, ObserveMode::Linearizable(None))
            .await?;
        if view.ended {
            return Err(JournalError::Ended { size: view.head });
        }
        Ok(log)
    }

    // ---- claim ----------------------------------------------------------

    /// `ChainClaim(b)` and install the tenure (OD-SP5). Used for Writer
    /// claims and by the steward for Custody claims.
    pub async fn chain_claim(&self, log: StreamId, ballot: Ballot) -> Result<Sealed> {
        let state = self.log(log);
        let mut elections = state.elections.lock().await;
        let current = state
            .holder
            .read()
            .clone()
            .filter(|holder| !holder.closed());
        match elections.route(ballot, current.as_ref().map(HolderHandle::ballot)) {
            SealRoute::Publish => {
                let holder = current.as_ref().expect("route selected the open holder");
                let Success::Published(head) = holder.call(Command::Publish).await? else {
                    return Err(JournalError::Unavailable);
                };
                let tail = holder.tail();
                return Ok(Sealed {
                    base: tail.base(),
                    floor: Lsn(tail.base().0 + 1),
                    tail: tail.genesis,
                    tail_id: tail.id,
                    head,
                    ended: false,
                });
            }
            SealRoute::Retired => {
                return Err(contract_error(elections.retired_outcome(ballot)));
            }
            SealRoute::Elect => {}
        }
        let sealed = match chain::chain_claim(
            self.0.transport.clone(),
            self.start(log, &state),
            ballot,
        )
        .await
        {
            Ok(sealed) => sealed,
            Err(failure) => {
                drop(elections);
                return Err(self.claim_refusal(log, &state, ballot, failure).await);
            }
        };
        state.learn_all(&sealed.walked);
        state.head.fetch_max(sealed.head.0, Ordering::Relaxed);
        if let Some(previous) = current {
            elections.retire(previous.ballot(), Some(ballot));
            previous.retire(sealed.holder.published_entries().to_vec(), ballot);
        }
        let result = Sealed {
            tail: sealed.tail.genesis.clone(),
            tail_id: sealed.tail.id,
            base: sealed.tail.base(),
            head: sealed.head,
            floor: sealed.floor,
            ended: sealed.ended.is_some(),
        };
        if let Some(size) = sealed.ended {
            return Err(JournalError::Ended { size });
        }
        let observer = Arc::new(LogObserver {
            state: state.clone(),
        });
        let incidents =
            (ballot.tenure == Tenure::Writer).then(|| watch::start(&self.0, &state, log, ballot));
        let handle = HolderHandle::start(
            sealed.calls,
            ballot,
            sealed.tail,
            sealed.holder,
            incidents,
            observer,
        );
        *state.holder.write() = Some(handle);
        Ok(result)
    }

    async fn claim_refusal(
        &self,
        log: StreamId,
        state: &Log,
        ballot: Ballot,
        failure: Failure,
    ) -> JournalError {
        match failure {
            // Confirm an excluding seal and attribute a same-epoch seal to
            // the requesting ballot before deciding whether it excludes it.
            Failure::Fenced(_) => {
                self.confirm_refusal(log, state, ballot, failure, None, None)
                    .await
            }
            // `Active` changed nothing; it is reported only with the genesis
            // `q_W` and an observed older tenure not released to this node.
            Failure::Active { quiet_ms } => {
                let observed = self
                    .observe_tail(log, state, ObserveMode::Linearizable(Some(ballot)))
                    .await
                    .ok();
                let genesis_quiet_ms = state
                    .tail()
                    .map_or(u64::MAX, |tail| tail.genesis.params.quiet_ms);
                access::confirm_claim_activity(
                    ballot,
                    quiet_ms,
                    genesis_quiet_ms,
                    observed.as_ref(),
                )
            }
            failure => contract_error(failure),
        }
    }

    /// `StartExtend` under the open tenure `b` onto `next` (a placement; the
    /// holder binds its base and `prev`). Returns the boundary position.
    pub async fn extend_to(&self, log: StreamId, ballot: Ballot, next: Genesis) -> Result<Lsn> {
        let state = self.log(log);
        let Some(holder) = state.holder_for(ballot) else {
            return Err(self.idle_refusal(log, &state, ballot).await);
        };
        match holder.invoke(Command::Extend { next }).await {
            Ok(Success::Extended(at)) => Ok(at),
            Ok(_) => Err(JournalError::Unavailable),
            Err(refusal) => Err(self.refusal(log, &state, ballot, refusal, None).await),
        }
    }

    /// Commit `Release{to}` under this session's open tenure at `epoch`, of
    /// either kind (OD-SP5). Irrevocable: the holder stops writing when it
    /// issues the link and closes once the release is committed; the session
    /// retires the ballot. A claim by `to` (or anyone, for `None`) is then
    /// granted without waiting for `q_W`.
    async fn release_log(&self, log: StreamId, epoch: Epoch, to: Option<NodeId>) -> Result<()> {
        let state = self.log(log);
        let open = state.holder.read().clone().filter(|holder| {
            let ballot = holder.ballot();
            ballot.epoch == epoch.0 && ballot == self.ballot(epoch, ballot.tenure)
        });
        let Some(holder) = open else {
            let ballot = self.ballot(epoch, Tenure::Writer);
            return Err(self.idle_refusal(log, &state, ballot).await);
        };
        let ballot = holder.ballot();
        match holder.invoke(Command::Release { to }).await {
            Ok(Success::Released) => {
                let mut elections = state.elections.lock().await;
                elections.retire(ballot, None);
                let mut current = state.holder.write();
                if current.as_ref().is_some_and(|open| open.ballot() == ballot) {
                    *current = None;
                }
                Ok(())
            }
            Ok(_) => Err(JournalError::Unavailable),
            Err(refusal) => Err(self.refusal(log, &state, ballot, refusal, None).await),
        }
    }

    /// L1-T: `f + 1` anchor-set signers over `challenge`.
    async fn stamp_challenge(&self, challenge: [u8; 32]) -> Result<Stamp> {
        let verifier = self.0.verifier.as_ref().ok_or(JournalError::Unavailable)?;
        tokio::time::timeout(RPC_TIMEOUT * 2, verifier.stamp(challenge))
            .await
            .ok()
            .flatten()
            .ok_or(JournalError::Unavailable)
    }

    // ---- mutations ------------------------------------------------------

    async fn mutate(&self, log: StreamId, epoch: Epoch, command: Command) -> Result<Success> {
        let state = self.log(log);
        let ballot = self.ballot(epoch, Tenure::Writer);
        let Some(holder) = state.holder_for(ballot) else {
            return Err(self.idle_refusal(log, &state, ballot).await);
        };
        let first = match &command {
            Command::Append { at, records } if !records.is_empty() => Some(*at),
            _ => None,
        };
        match holder.invoke(command).await {
            Ok(success) => Ok(success),
            Err(refusal) => Err(self.refusal(log, &state, ballot, refusal, first).await),
        }
    }

    async fn refusal(
        &self,
        log: StreamId,
        state: &Log,
        ballot: Ballot,
        refusal: ProposedRefusal,
        first: Option<Lsn>,
    ) -> JournalError {
        let ProposedRefusal { failure, published } = refusal;
        let unresolved_append_at = (failure == Failure::Unavailable).then_some(first).flatten();
        if !access::requires_confirmation(failure) && unresolved_append_at.is_none() {
            return contract_error(failure);
        }
        self.confirm_refusal(log, state, ballot, failure, published, unresolved_append_at)
            .await
    }

    /// No open tenure for `ballot` here: classify from the tail's keepers.
    async fn idle_refusal(&self, log: StreamId, state: &Log, ballot: Ballot) -> JournalError {
        {
            let elections = state.elections.lock().await;
            if elections.route(ballot, None) == SealRoute::Retired {
                return contract_error(elections.retired_outcome(ballot));
            }
        }
        let tail = match self.tail(log, state).await {
            Ok(tail) => tail,
            Err(error) => return error,
        };
        let failure = access::refusal(
            &*self.0.transport,
            tail.id,
            ballot,
            &tail.genesis.members,
        )
        .await;
        if failure == Failure::Unauthorized {
            return contract_error(failure);
        }
        self.confirm_refusal(log, state, ballot, failure, None, None)
            .await
    }

    async fn confirm_refusal(
        &self,
        log: StreamId,
        state: &Log,
        ballot: Ballot,
        failure: Failure,
        published: Option<access::PublishedCut>,
        unresolved_append_at: Option<Lsn>,
    ) -> JournalError {
        match self
            .observe_tail(log, state, ObserveMode::Linearizable(Some(ballot)))
            .await
        {
            Ok(observed) => {
                access::confirm_refusal(ballot, failure, published, unresolved_append_at, &observed)
            }
            Err(_) => JournalError::Unavailable,
        }
    }

    // ---- trim -----------------------------------------------------------

    async fn trim_log(&self, log: StreamId, epoch: Epoch, through: Lsn) -> Result<()> {
        let state = self.log(log);
        let ballot = self.ballot(epoch, Tenure::Writer);
        let Some(holder) = state.holder_for(ballot) else {
            return Err(self.idle_refusal(log, &state, ballot).await);
        };
        let tail = holder.tail();
        if through > tail.base() {
            match self.mutate(log, epoch, Command::Trim { through }).await? {
                Success::Trimmed => {}
                _ => return Err(JournalError::Unavailable),
            }
        }
        // annex 2 §2.6: per-segment trims behind the tail, in the background.
        let session = self.clone();
        let shutdown = self.0.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = shutdown.cancelled() => {}
                _ = session.trim_older(&state, tail, ballot, through) => {}
            }
        });
        Ok(())
    }

    async fn trim_older(&self, state: &Log, tail: Segment, ballot: Ballot, through: Lsn) {
        let mut segment = tail;
        for _ in 0..MAX_BACK {
            if segment.base() == Lsn(0) {
                return;
            }
            let end = segment.base();
            let Some(older) = self.predecessor(state, &segment).await else {
                // Forgotten: everything older is trimmed and archived.
                return;
            };
            if older.base() < through {
                let at = through.min(end);
                let done = state
                    .trimmed
                    .lock()
                    .get(&older.id)
                    .is_some_and(|trimmed| *trimmed >= at);
                if !done && chain::trim_segment(&self.0.transport, &older, ballot, at).await {
                    state.trimmed.lock().insert(older.id, at);
                }
            }
            segment = older;
        }
    }

    // ---- archive --------------------------------------------------------

    async fn archived(&self, log: StreamId, state: &Log, max_age: Duration) -> Lsn {
        let known = Lsn(state.archived.load(Ordering::Relaxed));
        if !self.0.hints.enabled() {
            return known;
        }
        let mut checked = state.archive_checked.lock().await;
        if checked.is_some_and(|at| at.elapsed() < max_age) {
            return Lsn(state.archived.load(Ordering::Relaxed));
        }
        let cut = self.0.hints.archived(log, &state.newest_first()).await;
        *checked = Some(Instant::now());
        Lsn(state.archived.fetch_max(cut.0, Ordering::Relaxed).max(cut.0))
    }

    /// CONTRACT §6: an `Archived` log's append returns once the archive cut
    /// covers its last position; a timeout is `Unavailable` (maybe committed).
    async fn wait_archived(&self, log: StreamId, state: &Log, at: Lsn) -> Result<()> {
        if !self.0.hints.enabled() {
            return Err(JournalError::Unavailable);
        }
        let deadline = Instant::now() + ARCHIVE_WAIT;
        loop {
            if self.archived(log, state, ARCHIVE_POLL).await >= at {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(JournalError::Unavailable);
            }
            tokio::time::sleep(ARCHIVE_POLL).await;
        }
    }

    // ---- views ----------------------------------------------------------

    /// The log floor: the tail's, or an older segment's while the tail
    /// retains everything from its base (backward navigation).
    async fn log_floor(&self, state: &Log, tail: Segment, view: &ObservedView) -> (Lsn, u64) {
        let mut floor = view.floor;
        let mut retained = view.retained_bytes;
        let mut segment = tail;
        for _ in 0..MAX_BACK {
            if segment.base() == Lsn(0) || floor.0 != segment.base().0 + 1 {
                break;
            }
            let Some(older) = self.predecessor(state, &segment).await else {
                break;
            };
            match chain::observe_segment(&self.0.transport, &older, ObserveMode::Acknowledged)
                .await
            {
                Ok(Some(seen)) if seen.floor <= segment.base() => {
                    floor = seen.floor;
                    retained = retained.saturating_add(seen.retained_bytes);
                    segment = older;
                }
                _ => break,
            }
        }
        (floor, retained)
    }

    async fn contract_view(&self, log: StreamId, state: &Log, view: ObservedView) -> Result<View> {
        let tail = state.tail().ok_or(JournalError::Unavailable)?;
        let (floor, retained) = self.log_floor(state, tail.clone(), &view).await;
        let archived = self.archived(log, state, ARCHIVE_TTL).await;
        Ok(View {
            head: view.head,
            floor,
            epoch: view.epoch.map(Epoch),
            tenure: view.tenure,
            mine: view.mine,
            ended: view.ended,
            retained_bytes: Some(retained),
            writer: view.writer,
            holder_node: view.holder_node,
            released: view.released,
            released_to: view.released_to,
            writer_scope: tail.genesis.writer_scope.clone(),
            archived,
            fork: tail.genesis.fork,
            last_masking: view.last_masking,
        })
    }

    async fn head_of(&self, log: StreamId, mode: Mode) -> Result<View> {
        let state = self.log(log);
        if mode == Mode::Acknowledged {
            let view = self
                .observe_tail(log, &state, ObserveMode::Acknowledged)
                .await?;
            return self.contract_view(log, &state, view).await;
        }
        // Read the caller's ballot and observe under the same local election
        // lock. A concurrent seal can publish before replacing the holder.
        let elections = state.elections.lock().await;
        let mut caller = state
            .holder
            .read()
            .as_ref()
            .map(HolderHandle::ballot)
            .filter(|ballot| ballot.tenure == Tenure::Writer);
        let attribute = async {
            let mut view = self
                .observe_tail(log, &state, ObserveMode::Linearizable(caller))
                .await?;
            while !view.mine
                && view.tenure == Some(Tenure::Writer)
                && let Some(epoch) = view.epoch
            {
                let ballot = self.ballot(Epoch(epoch), Tenure::Writer);
                if caller == Some(ballot) {
                    break;
                }
                // Attribute the published seal even before this session has
                // installed its local holder.
                caller = Some(ballot);
                view = self
                    .observe_tail(log, &state, ObserveMode::Linearizable(caller))
                    .await?;
            }
            Ok::<_, JournalError>(view)
        };
        let view = tokio::time::timeout(RPC_TIMEOUT * 2, attribute)
            .await
            .map_err(|_| JournalError::Unavailable)??;
        drop(elections);
        self.contract_view(log, &state, view).await
    }

    // ---- reads ----------------------------------------------------------

    /// SPEC P1 (keepers, then archive), CONTRACT §6: a range below the
    /// keeper floor falls through to the archive. `Trimmed{floor}` only when
    /// the archive does not hold `from` either (below its own floor), or the
    /// node has no archive store.
    async fn read_log(
        &self,
        log: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> Result<Page> {
        match self.read_keepers(log, from, max, wait).await {
            Err(JournalError::Trimmed { floor }) if from < floor => {
                self.read_archive(log, from, max, floor).await
            }
            other => other,
        }
    }

    /// Verified records `from..` from the archive (`ArchiveHints::read`):
    /// the segment holding `from` is reached over AR5-verified terminals and
    /// its leaves verify as the archive cut does; every record must hash to
    /// its verified leaf. The page stops below `keeper_floor` and at the
    /// segment's verified end; its `floor` is `from` (the archive's own
    /// floor is at or below it).
    async fn read_archive(
        &self,
        log: StreamId,
        from: Lsn,
        max: usize,
        keeper_floor: Lsn,
    ) -> Result<Page> {
        let trimmed = JournalError::Trimmed {
            floor: keeper_floor,
        };
        if !self.0.hints.enabled() {
            return Err(trimmed);
        }
        let state = self.log(log);
        let below = usize::try_from(keeper_floor.0 - from.0).unwrap_or(usize::MAX);
        let records = self
            .0
            .hints
            .read(log, &state.newest_first(), from, max.min(below))
            .await
            .map_err(|_| JournalError::Unavailable)?;
        if records.is_empty() && max > 0 {
            return Err(trimmed);
        }
        Ok(Page {
            floor: from,
            head: Lsn(state.head.load(Ordering::Relaxed).max(keeper_floor.0 - 1)),
            ended: false,
            records,
        })
    }

    async fn read_keepers(
        &self,
        log: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> Result<Page> {
        let state = self.log(log);
        let mut tail = self.tail(log, &state).await?;
        if from <= tail.base() {
            return self.read_older(&state, &tail, from, max).await;
        }
        for _ in 0..4 {
            let page = read::run(
                &*self.0.transport,
                tail.id,
                &keepers(&tail),
                from,
                max,
                wait,
            )
            .await;
            let refresh = match &page {
                // A terminal may be an Extend: the log continues elsewhere.
                Ok(page) => page.ended,
                Err(JournalError::Unavailable) => true,
                Err(_) => false,
            };
            if !refresh {
                return page.inspect(|page| {
                    state.head.fetch_max(page.head.0, Ordering::Relaxed);
                });
            }
            let view = self
                .observe_tail(log, &state, ObserveMode::Acknowledged)
                .await?;
            let next = state.tail().ok_or(JournalError::Unavailable)?;
            if next.id == tail.id {
                return match page {
                    Ok(mut page) => {
                        page.ended = view.ended;
                        Ok(page)
                    }
                    error => error,
                };
            }
            tail = next;
            if from <= tail.base() {
                return self.read_older(&state, &tail, from, max).await;
            }
        }
        Err(JournalError::Unavailable)
    }

    /// A page from the older segment holding `from`, clamped to its end.
    async fn read_older(&self, state: &Log, tail: &Segment, from: Lsn, max: usize) -> Result<Page> {
        let mut segment = tail.clone();
        let mut end = None;
        for _ in 0..MAX_BACK {
            if from > segment.base() {
                break;
            }
            end = Some(segment.base());
            segment = self
                .predecessor(state, &segment)
                .await
                .ok_or(JournalError::Trimmed {
                    floor: Lsn(segment.base().0 + 1),
                })?;
        }
        let end = end.ok_or(JournalError::Unavailable)?;
        if from <= segment.base() {
            return Err(JournalError::Unavailable);
        }
        let mut page = read::run(
            &*self.0.transport,
            segment.id,
            &keepers(&segment),
            from,
            max,
            Duration::ZERO,
        )
        .await?;
        page.records.retain(|(at, _)| *at <= end);
        page.head = Lsn(state.head.load(Ordering::Relaxed).max(end.0));
        page.ended = false;
        Ok(page)
    }
}

impl Session {
    async fn roster_of(&self, keepers: &Keepers, journal: JournalId, fresh: bool) -> Result<Roster> {
        let journaled = self
            .journals
            .get(&journal)
            .ok_or(JournalError::Unavailable)?;
        let mut rosters = self.rosters.lock().await;
        let cached = rosters.entry(journal).or_insert_with(|| CachedRoster {
            roster: Roster::initial(&journaled.initial),
            checked: None,
        });
        if !fresh && cached.checked.is_some_and(|at| at.elapsed() < ROSTER_TTL) {
            return Ok(cached.roster.clone());
        }
        let log = journaled.first.genesis.log_id();
        // SPEC §5.11: a cold fold starts at the newest verified snapshot.
        if cached.roster.at == Lsn(0)
            && let Some(start) = keepers.roster_snapshot(log, &journaled.first).await
        {
            cached.roster = start;
        }
        loop {
            let from = Lsn(cached.roster.at.0 + 1);
            let page = keepers
                .read_log(log, from, ROSTER_PAGE, Duration::ZERO)
                .await?;
            if page.records.is_empty() {
                break;
            }
            for (at, bytes) in page.records {
                if at.0 != cached.roster.at.0 + 1 {
                    return Err(JournalError::Corrupted);
                }
                let record = RosterRecord::decode(&bytes).map_err(|_| JournalError::Corrupted)?;
                cached.roster.apply(at, record);
            }
            if cached.roster.at >= page.head {
                break;
            }
        }
        cached.checked = Some(Instant::now());
        Ok(cached.roster.clone())
    }

    async fn roster(self: &Arc<Self>, journal: JournalId, fresh: bool) -> Result<Roster> {
        Keepers(self.clone()).journal_roster(journal, fresh).await
    }
}

impl Reader for Keepers {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>> {
        Box::pin(self.head_of(stream, mode))
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>> {
        Box::pin(self.read_log(stream, from, max, wait))
    }
}

impl Journal for Keepers {
    fn create(&self, genesis: Root) -> BoxFuture<'_, Result<StreamId>> {
        Box::pin(self.create_log(genesis))
    }

    fn claim(&self, stream: StreamId, epoch: Epoch, kind: Tenure) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            let ballot = self.ballot(epoch, kind);
            self.chain_claim(stream, ballot)
                .await
                .map(|sealed| sealed.head)
        })
    }

    fn release(
        &self,
        stream: StreamId,
        epoch: Epoch,
        to: Option<NodeId>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.release_log(stream, epoch, to))
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Body>,
    ) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            let Success::Appended(last) = self
                .mutate(stream, epoch, Command::Append { at, records })
                .await?
            else {
                return Err(JournalError::Unavailable);
            };
            let state = self.log(stream);
            if state
                .tail()
                .is_some_and(|tail| tail.genesis.durability == Durability::Archived)
            {
                self.wait_archived(stream, &state, last).await?;
            }
            Ok(last)
        })
    }

    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.trim_log(stream, epoch, through))
    }

    fn end(
        &self,
        stream: StreamId,
        epoch: Epoch,
        size: Lsn,
        dispose: bool,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match self
                .mutate(stream, epoch, Command::End { size, dispose })
                .await?
            {
                Success::Ended => Ok(()),
                _ => Err(JournalError::Unavailable),
            }
        })
    }

    fn extend(&self, stream: StreamId, epoch: Epoch, to: Placement) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            let state = self.log(stream);
            let ballot = self.ballot(epoch, Tenure::Writer);
            let Some(holder) = state.holder_for(ballot) else {
                return Err(self.idle_refusal(stream, &state, ballot).await);
            };
            let tail = holder.tail();
            let mut fresh = false;
            for _ in 0..PLACEMENTS {
                let roster = self.journal_roster(to.journal, fresh).await?;
                let members = placement::place(
                    roster.entries.iter(),
                    stream,
                    tail.genesis.params.n,
                    &[],
                )
                .ok_or(JournalError::Unavailable)?;
                let next = placed(
                    &tail.genesis,
                    to.journal,
                    members,
                    roster.at,
                    to.writer_scope.clone(),
                    to.reader_scope.clone(),
                );
                match holder.invoke(Command::Extend { next }).await {
                    Ok(Success::Extended(at)) => return Ok(at),
                    Ok(_) => return Err(JournalError::Unavailable),
                    Err(refusal) if refusal.failure == Failure::Expired => fresh = true,
                    Err(refusal) => {
                        return Err(self.refusal(stream, &state, ballot, refusal, None).await);
                    }
                }
            }
            Err(JournalError::Unavailable)
        })
    }

    fn stamp(&self, challenge: [u8; 32]) -> BoxFuture<'_, Result<Stamp>> {
        Box::pin(self.stamp_challenge(challenge))
    }
}
