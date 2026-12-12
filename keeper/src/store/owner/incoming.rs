use logkeeper_proto::{OwnerRefusal, OwnerReply};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use logkeeper_contract::{
    AdvanceReplayPoint, AdvanceStream, AdvanceVector, Caller, CellId, Digest32, DomainId, FeedKeyRange,
    KeeperId, OwnerCheckpoint, OwnerCursor, OwnerReadError, RangeTraffic, Scope, SourceIncarnation,
    root_digest,
};
use logkeeper_proto::{OwnerHold, OwnerMutation, SegRefusal, SegReply, ViewSnapshot};
use parking_lot::Mutex;

use super::domains::{PoolDomain, PoolDomains};
use super::holds::{AdvanceWake, Holds, MAX_HELD_ADVANCES, Refused};
use super::views::{Access, AccessError, Views};
use super::{OwnerJournal, codec, traffic::Traffic};
use crate::advances::RETENTION_US;
use crate::store::{durability::sync_directory, format::ensure_dir};

const MAINTENANCE_BATCH: usize = 16;
const MAX_QUEUED_CATCHUPS: usize = 4096;

#[derive(Default)]
struct Slot {
    journal: Option<OwnerJournal>,
    deadline: Option<i64>,
}

struct Dispatch<T> {
    queue: VecDeque<T>,
    pending: HashSet<T>,
}

impl<T> Default for Dispatch<T> {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            pending: HashSet::new(),
        }
    }
}

impl<T: Clone + Eq + Hash> Dispatch<T> {
    fn push(&mut self, work: T) {
        if self.pending.insert(work.clone()) {
            self.queue.push_back(work);
        }
    }

    fn take(&mut self, limit: usize) -> Vec<T> {
        (0..limit)
            .map_while(|_| {
                let work = self.queue.pop_front()?;
                self.pending.remove(&work);
                Some(work)
            })
            .collect()
    }
}

/// Work requested by an authorized read or by the owner serving that read.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OwnerCatchup {
    Cold {
        stream: AdvanceStream,
        view: u64,
        generation: u128,
    },
    Deliver {
        stream: AdvanceStream,
        view: u64,
        owner: KeeperId,
        generation: u128,
    },
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CatchupTarget {
    stream: AdvanceStream,
    view: u64,
    owner: Option<KeeperId>,
}

#[derive(Default)]
struct Catchups {
    queue: VecDeque<CatchupTarget>,
    generations: HashMap<CatchupTarget, u128>,
}

impl Catchups {
    fn offer(&mut self, work: OwnerCatchup) -> bool {
        let (target, generation) = match work {
            OwnerCatchup::Cold { stream, view, generation } => {
                (CatchupTarget { stream, view, owner: None }, generation)
            }
            OwnerCatchup::Deliver { stream, view, owner, generation } => {
                (CatchupTarget { stream, view, owner: Some(owner) }, generation)
            }
        };
        if let Some(pending) = self.generations.get_mut(&target) {
            *pending = generation;
            return true;
        }
        if self.queue.len() == MAX_QUEUED_CATCHUPS {
            return false;
        }
        self.queue.push_back(target.clone());
        self.generations.insert(target, generation);
        true
    }

    fn take(&mut self, limit: usize) -> Vec<OwnerCatchup> {
        (0..limit)
            .map_while(|_| {
                let target = self.queue.pop_front()?;
                let generation = self.generations.remove(&target).expect("queued catch-up");
                let CatchupTarget { stream, view, owner } = target;
                Some(match owner {
                    Some(owner) => OwnerCatchup::Deliver { stream, view, owner, generation },
                    None => OwnerCatchup::Cold { stream, view, generation },
                })
            })
            .collect()
    }
}

/// A held advance-position read decided now: its answer, or the wake-up
/// after which the keeper decides it again (`SegmentStore::hold`).
#[derive(Debug)]
pub enum Held {
    Answer(SegReply),
    Wait(AdvanceWake),
}

/// Demand established by the owner feed's own decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerFeedDemand<'a> {
    Admitted {
        scope: &'a Scope,
        domain: Option<&'a DomainId>,
    },
    /// An authorized route lookup or direct read needs a view before it can answer.
    FirstDiscovery {
        scope: &'a Scope,
        domain: Option<&'a DomainId>,
    },
}

type DemandObserver = dyn Fn(OwnerFeedDemand<'_>) + Send + Sync;

/// Open each journal on its first mutation. A cold open or sync in one
/// stream never holds the segment WAL lock or a different stream's lock.
pub(in crate::store) struct OwnerJournals {
    dir: PathBuf,
    cell: Option<CellId>,
    owner: KeeperId,
    journals: Mutex<HashMap<AdvanceStream, Arc<Mutex<Slot>>>>,
    deadlines: Mutex<BTreeMap<(i64, Digest32), AdvanceStream>>,
    dispatch: Mutex<Dispatch<AdvanceStream>>,
    catchups: Mutex<Catchups>,
    views: Views,
    traffic: Mutex<Traffic>,
    holds: Holds,
    advance_work: Arc<tokio::sync::Notify>,
    maintenance_changed: tokio::sync::Notify,
    demand: Option<Box<DemandObserver>>,
    /// Each data pool's storage domain (R88), learned from an own-pool
    /// caller's certificate and from forwarded segment geneses (whose domain
    /// keepers admitted only from a creator certified in it). Durable
    /// (`domains`): written before a cross-pool read relies on it and
    /// restored before the owner serves, so a restart never turns a binding
    /// back into `NotInScope`.
    pool_domains: Mutex<PoolDomains>,
}

impl OwnerJournals {
    pub(in crate::store) fn open(
        store: &Path,
        owner: KeeperId,
        cell: Option<CellId>,
        advance_work: Arc<tokio::sync::Notify>,
    ) -> io::Result<Self> {
        let dir = store.join("advance-owner");
        ensure_dir(&dir)?;
        sync_directory(store)?;
        let pool_domains = PoolDomains::open(&dir)?;
        Ok(Self {
            dir,
            cell,
            owner,
            journals: Mutex::default(),
            deadlines: Mutex::default(),
            dispatch: Mutex::default(),
            catchups: Mutex::default(),
            views: Views::default(),
            traffic: Mutex::default(),
            holds: Holds::new(MAX_HELD_ADVANCES),
            advance_work,
            maintenance_changed: tokio::sync::Notify::new(),
            demand: None,
            pool_domains: Mutex::new(pool_domains),
        })
    }

    pub(in crate::store) fn observe_demand(&mut self, observer: Box<DemandObserver>) {
        self.demand = Some(observer);
    }

    fn note_demand(&self, demand: OwnerFeedDemand<'_>) {
        if let Some(observer) = &self.demand {
            observer(demand);
        }
    }

    fn note_reader(&self, caller: &Caller, scope: &Scope, reply: &SegReply) {
        if matches!(reply, SegReply::Owner(_)) {
            self.note_demand(OwnerFeedDemand::Admitted {
                scope,
                domain: caller.domain.as_ref(),
            });
        }
    }

    /// Record, durably, that the data pool `scope` belongs to `domain`. A
    /// failed write leaves the binding unlearned: cross-pool reads of `scope`
    /// stay refused (fail closed) until a later observation records it. The
    /// observation itself (an own-pool read, an applied forward) is
    /// unaffected.
    fn learn_domain(&self, scope: &Scope, domain: &DomainId) {
        if let Err(error) = self.pool_domains.lock().learn(scope, domain) {
            eprintln!("logkeeper keeper: pool domain of {}/{} not recorded: {error}", scope.cell.as_str(), scope.pool.as_str());
        }
    }

    /// R88 `Domain` scope for pool-feed reads of `scope` (`Read`, `Tail`
    /// and its held form, `Replay`, `ReplayCursor`, `Routes`): this cell's
    /// data pool, read by its own pool, or by another data pool of this cell
    /// whose certificate names the domain this owner has learned for
    /// `scope`. An own-pool reader's certificate teaches the binding.
    fn feed_reader_in_scope(&self, caller: &Caller, scope: &Scope) -> bool {
        if self.cell.as_ref() != Some(&scope.cell)
            || caller.scope.cell != scope.cell
            || scope.pool.is_reserved()
            || caller.scope.pool.is_reserved()
        {
            return false;
        }
        if caller.scope == *scope {
            if let Some(domain) = &caller.domain {
                self.learn_domain(scope, domain);
            }
            return true;
        }
        let Some(domain) = &caller.domain else {
            return false;
        };
        matches!(self.pool_domains.lock().get(scope), Some(PoolDomain::Bound(known)) if known == domain)
    }

    /// Hold at most `limit` reads instead of [`MAX_HELD_ADVANCES`].
    #[cfg(test)]
    pub(in crate::store) fn cap_holds(&mut self, limit: usize) {
        self.holds = Holds::new(limit);
    }

    #[cfg(test)]
    pub(in crate::store) fn held(&self) -> usize {
        self.holds.held()
    }

    pub(in crate::store) fn install_view(
        &self,
        scope: Scope,
        view: u64,
        snapshot: &ViewSnapshot,
        now_us: i64,
    ) {
        self.views.install(scope.clone(), view, snapshot, now_us);
        // An owner may have moved: every read held in the scope decides again.
        self.holds.release_scope(&scope);
    }

    /// Stop holding reads: every held read decides again at once, and a
    /// later hold is refused as busy.
    pub(in crate::store) fn end_holds(&self) {
        self.holds.end();
    }

    pub(in crate::store) fn receive(
        &self,
        caller: &Caller,
        stream: AdvanceStream,
        view: u64,
        mutation: OwnerMutation,
        now_us: i64,
    ) -> io::Result<SegReply> {
        let peer = KeeperId(caller.node.0);
        let issuer = match &mutation {
            OwnerMutation::Backfill { source, .. } | OwnerMutation::Watermark { source, .. } => {
                source.keeper
            }
            OwnerMutation::Forward(advance) => advance.source.keeper,
            OwnerMutation::Replicate { checkpoint, .. } => checkpoint.position.owner,
            OwnerMutation::Boundary(marker) => marker.source.keeper,
            OwnerMutation::Origin
            | OwnerMutation::Load
            | OwnerMutation::Starts { .. }
            | OwnerMutation::Relay { .. }
            | OwnerMutation::Catchup { .. } => peer,
        };
        if self.cell.as_ref() != Some(&stream.scope.cell)
            || caller.scope.cell != stream.scope.cell
            || !caller.scope.pool.is_keepers()
            || issuer != peer
        {
            return Ok(SegReply::Refused(SegRefusal::NotInScope));
        }
        if !stream.valid()
            || matches!(&mutation, OwnerMutation::Replicate { checkpoint, .. } | OwnerMutation::Relay { checkpoint, .. }
                if checkpoint.position.stream != stream)
            || matches!(&mutation, OwnerMutation::Replicate { checkpoint, retired_before: Some(floor) }
                | OwnerMutation::Relay { checkpoint, retired_before: Some(floor), .. } if *floor > checkpoint.position.seq)
            || matches!(&mutation, OwnerMutation::Backfill { floor, through, .. } if floor > through)
        {
            return Ok(SegReply::Refused(SegRefusal::Malformed));
        }

        let Ok(access) = self.views.get(&stream, view, now_us, false) else {
            return Ok(SegReply::Refused(SegRefusal::Busy));
        };
        if let OwnerMutation::Catchup { generation } = &mutation {
            let member = access
                .members
                .binary_search_by_key(&self.owner, |member| member.keeper)
                .is_ok()
                || self.views.is_recent_owner(&stream, self.owner, now_us);
            if member
                && access.owners.contains(&peer)
                && self.queue_catchup(OwnerCatchup::Deliver {
                    stream,
                    view,
                    owner: peer,
                    generation: *generation,
                })
            {
                return Ok(SegReply::Owner(OwnerReply::Applied { seq: 0 }));
            }
            return Ok(SegReply::Refused(SegRefusal::Busy));
        }
        let allowed = match &mutation {
            OwnerMutation::Backfill { source, .. } | OwnerMutation::Watermark { source, .. } => {
                access.members.binary_search(source).is_ok()
            }
            OwnerMutation::Forward(advance) => {
                access.members.binary_search(&advance.source).is_ok()
            }
            OwnerMutation::Boundary(marker) => {
                access.members.binary_search(&marker.source).is_ok()
                    && marker.source.incarnation >> 64 <= u128::from(marker.view)
                    && self
                        .views
                        .transition(&stream.scope, marker.view)
                        .is_some_and(|change| {
                            change.predecessors.contains(&marker.predecessor)
                                && (stream == marker.predecessor
                                    || change.successors.contains(&stream))
                        })
            }
            OwnerMutation::Origin | OwnerMutation::Load => access
                .members
                .binary_search_by_key(&peer, |member| member.keeper)
                .is_ok(),
            OwnerMutation::Starts {
                transition,
                cursors,
            } => {
                access
                    .members
                    .binary_search_by_key(&peer, |member| member.keeper)
                    .is_ok()
                    && access.closing.as_ref().is_some_and(|change| {
                        *transition == change.view
                            && cursors.len() == change.successors.len()
                            && cursors
                                .iter()
                                .zip(&change.successors)
                                .all(|(cursor, range)| {
                                    cursor.seq == 0
                                        && cursor.stream == *range
                                        && self.views.get(range, view, now_us, false).is_ok_and(
                                            |target| target.owners.contains(&cursor.owner),
                                        )
                                })
                    })
            }
            OwnerMutation::Replicate { .. } => access.owners.contains(&peer),
            OwnerMutation::Relay { predecessor, .. } => {
                *predecessor < view
                    && self
                        .views
                        .get(&stream, *predecessor, now_us, true)
                        .is_ok_and(|previous| previous.owners.contains(&peer))
            }
            OwnerMutation::Catchup { .. } => false,
        };
        if !allowed || !access.owners.contains(&self.owner) {
            return Ok(SegReply::Refused(SegRefusal::Busy));
        }
        if matches!(mutation, OwnerMutation::Load) {
            return Ok(SegReply::Owner(OwnerReply::Load(
                self.traffic.lock().read(&stream, now_us),
            )));
        }
        // A forwarded genesis of this pool names the pool's domain
        // (keepers admit a genesis only from a creator certified in it).
        let forwarded = match &mutation {
            OwnerMutation::Forward(advance)
                if advance.evidence.genesis.db.cell == stream.scope.cell
                    && advance.evidence.genesis.db.pool == stream.scope.pool =>
            {
                Some(advance.evidence.genesis.domain.clone())
            }
            _ => None,
        };
        let (reply, forwarded) = self.with_journal(stream.clone(), |journal| {
            if let Some(oldest) = self.views.oldest_readable(&stream.scope, now_us) {
                journal
                    .state
                    .release_views_before(oldest, MAINTENANCE_BATCH);
            }
            let opens_after_markers = |source: SourceIncarnation| {
                access.opening.as_ref().is_none_or(|change| {
                    source.incarnation >> 64 > u128::from(change.view)
                        || journal.state.has_markers(source, &change.predecessors)
                })
            };
            let ready = match &mutation {
                OwnerMutation::Backfill { source, .. }
                | OwnerMutation::Watermark { source, .. } => opens_after_markers(*source),
                OwnerMutation::Forward(advance) => opens_after_markers(advance.source),
                OwnerMutation::Starts { transition, .. } => {
                    journal.state.closed().is_some()
                        || journal.state.has_predecessor_marks(
                            view,
                            *transition,
                            &access.members,
                            MAINTENANCE_BATCH,
                        )
                }
                _ => true,
            };
            if !ready {
                return Ok((SegReply::Refused(SegRefusal::Busy), None));
            }
            let high = journal.state.high();
            let key = match &mutation {
                OwnerMutation::Forward(advance) if access.closing.is_none() => {
                    Some(advance.evidence.feed_key.clone())
                }
                _ => None,
            };
            let watermark = matches!(mutation, OwnerMutation::Watermark { .. });
            let reply = apply(journal, mutation, now_us, view)?;
            let applied = matches!(reply, SegReply::Owner(OwnerReply::Applied { .. }));
            let forwarded = forwarded.filter(|_| applied);
            if let Some(domain) = &forwarded {
                self.learn_domain(&stream.scope, domain);
            }
            if watermark && applied {
                journal.state.bind_view_members(view, &access.members);
            }
            if let Some(key) = key
                && journal.state.high() > high
            {
                self.traffic.lock().record(&stream, key, now_us);
                self.advance_work.notify_one();
            }
            Ok((reply, forwarded))
        })?;
        if let Some(domain) = &forwarded {
            self.note_demand(OwnerFeedDemand::Admitted {
                scope: &stream.scope,
                domain: Some(domain),
            });
        }
        Ok(reply)
    }

    pub(in crate::store) fn page(
        &self,
        caller: &Caller,
        stream: AdvanceStream,
        view: u64,
        cursor: Option<&OwnerCursor>,
        delivered: Option<&AdvanceVector>,
        interval: &FeedKeyRange,
        limit: usize,
        now_us: i64,
    ) -> io::Result<SegReply> {
        if let Some(refusal) = self.authorize_read(caller, &stream) {
            return Ok(SegReply::Refused(refusal));
        }
        let access = match self.read_access(caller, &stream, view, now_us) {
            Ok(access) => access,
            Err(refusal) => return Ok(SegReply::Refused(refusal)),
        };
        let reply = self.with_journal(stream.clone(), |journal| {
            let page = (|| {
                if journal.writable().is_err() {
                    return Err(OwnerReadError::Busy);
                }
                if access.closing.is_some() {
                    let Some((_, starts)) = journal.state.closed() else {
                        return Err(OwnerReadError::Busy);
                    };
                    let mut page = journal
                        .state
                        .read_page(cursor, delivered, interval, limit, None)?;
                    if limit != 0 && page.next.seq == journal.state.high() {
                        page.successors.extend(starts.iter().cloned());
                    }
                    return Ok(page);
                }
                let complete = journal.state.complete_view(view, &access.members)?;
                journal
                    .state
                    .read_page(cursor, delivered, interval, limit, Some(complete))
            })();
            let reply = page.map_or_else(replay_refusal, |value| {
                SegReply::Owner(OwnerReply::Page(value))
            });
            self.catch_up_on_busy(&stream, view, journal.state.generation(), &reply);
            Ok(reply)
        })?;
        self.note_reader(caller, &stream.scope, &reply);
        Ok(reply)
    }

    /// The owner's tail of `stream`, decided at once. A `hold` whose
    /// position the tail does not pass answers [`OwnerReply::Elapsed`]:
    /// there is no time left to wait.
    pub(in crate::store) fn position(
        &self,
        caller: &Caller,
        stream: AdvanceStream,
        view: u64,
        hold: Option<&OwnerHold>,
        now_us: i64,
    ) -> io::Result<SegReply> {
        let reply = self.decide_position(
            caller,
            &stream,
            view,
            hold,
            now_us,
            |_| SegReply::Owner(OwnerReply::Elapsed),
            |reply| reply,
        )?;
        self.note_reader(caller, &stream.scope, &reply);
        Ok(reply)
    }

    /// A held position read: its answer now, or a wake-up admitted under
    /// the stream's journal lock once the tail was seen not to pass `hold`.
    /// The cap and the end of serving each give a definite refusal.
    pub(in crate::store) fn hold(
        &self,
        caller: &Caller,
        stream: AdvanceStream,
        view: u64,
        hold: &OwnerHold,
        now_us: i64,
    ) -> io::Result<Held> {
        let admitted = |hold: &OwnerHold| {
            if hold.bound_ms == 0 {
                return Held::Answer(SegReply::Owner(OwnerReply::Elapsed));
            }
            match self.holds.admit(&stream, hold) {
                Ok(wake) => Held::Wait(wake),
                Err(Refused::Full) => Held::Answer(SegReply::Refused(SegRefusal::Busy)),
                Err(Refused::Ended) => Held::Answer(SegReply::Refused(SegRefusal::Stopping)),
            }
        };
        let held = self.decide_position(
            caller,
            &stream,
            view,
            Some(hold),
            now_us,
            admitted,
            Held::Answer,
        )?;
        match &held {
            Held::Answer(reply) => self.note_reader(caller, &stream.scope, reply),
            Held::Wait(_) => self.note_demand(OwnerFeedDemand::Admitted {
                scope: &stream.scope,
                domain: caller.domain.as_ref(),
            }),
        }
        Ok(held)
    }

    /// The position read's one decision. `pending` runs under the stream's
    /// journal lock when `hold`'s position is not passed and the range is
    /// open; every other outcome is an `answer`.
    fn decide_position<T>(
        &self,
        caller: &Caller,
        stream: &AdvanceStream,
        view: u64,
        hold: Option<&OwnerHold>,
        now_us: i64,
        pending: impl FnOnce(&OwnerHold) -> T,
        answer: impl Fn(SegReply) -> T,
    ) -> io::Result<T> {
        if let Some(refusal) = self.authorize_read(caller, stream) {
            return Ok(answer(SegReply::Refused(refusal)));
        }
        if hold.is_some_and(|hold| !hold.bounded()) {
            return Ok(answer(SegReply::Refused(SegRefusal::Malformed)));
        }
        let access = match self.read_access(caller, stream, view, now_us) {
            Ok(access) => access,
            Err(refusal) => return Ok(answer(SegReply::Refused(refusal))),
        };
        self.with_journal(stream.clone(), |journal| {
            let closed = journal.state.closed().is_some();
            let ready = journal.writable().is_ok()
                && if access.closing.is_some() {
                    closed
                } else {
                    journal.state.complete_view(view, &access.members).is_ok()
                };
            if !ready {
                self.queue_catchup(OwnerCatchup::Cold {
                    stream: stream.clone(),
                    view,
                    generation: journal.state.generation(),
                });
                return Ok(answer(SegReply::Refused(SegRefusal::Busy)));
            }
            let tail = journal.state.tail();
            Ok(match hold {
                Some(hold) if hold.ahead_of(&tail) => {
                    answer(SegReply::Refused(SegRefusal::Malformed))
                }
                Some(hold) if !closed && !hold.passed_by(&tail) => pending(hold),
                _ => answer(SegReply::Owner(OwnerReply::Tail(tail))),
            })
        })
    }

    pub(in crate::store) fn replay_vector(
        &self,
        caller: &Caller,
        cursor: OwnerCursor,
    ) -> io::Result<SegReply> {
        if let Some(refusal) = self.authorize_read(caller, &cursor.stream) {
            return Ok(SegReply::Refused(refusal));
        }
        if cursor.owner != self.owner || !cursor.stream.valid() {
            return Ok(SegReply::Refused(SegRefusal::Malformed));
        }
        let digest = root_digest(&codec::header(&cursor.stream, self.owner));
        if !self.directory(&digest).join(super::WAL_NAME).try_exists()? {
            return Ok(SegReply::Refused(SegRefusal::NotFound));
        }
        let reply = self.with_journal(cursor.stream.clone(), |journal| {
            Ok(match journal.writable() {
                Ok(()) => journal
                    .state
                    .replay_vector(&cursor)
                    .map_or_else(replay_refusal, |value| {
                        SegReply::Owner(OwnerReply::ReplayCursor(value))
                    }),
                Err(_) => SegReply::Refused(SegRefusal::Busy),
            })
        })?;
        self.note_reader(caller, &cursor.stream.scope, &reply);
        Ok(reply)
    }

    pub(in crate::store) fn replay_page(
        &self,
        caller: &Caller,
        stream: AdvanceStream,
        view: u64,
        interval: &FeedKeyRange,
        after: &AdvanceVector,
        through: &AdvanceVector,
        point: Option<AdvanceReplayPoint>,
        limit: usize,
        now_us: i64,
    ) -> io::Result<SegReply> {
        if let Some(refusal) = self.authorize_read(caller, &stream) {
            return Ok(SegReply::Refused(refusal));
        }
        let access = match self.read_access(caller, &stream, view, now_us) {
            Ok(access) => access,
            Err(refusal) => return Ok(SegReply::Refused(refusal)),
        };
        let reply = self.with_journal(stream.clone(), |journal| {
            let page = (|| {
                if journal.writable().is_err() {
                    return Err(OwnerReadError::Busy);
                }
                if access.closing.is_some() {
                    if journal.state.closed().is_none() {
                        return Err(OwnerReadError::Busy);
                    }
                } else {
                    journal.state.complete_view(view, &access.members)?;
                }
                for (&source, &upper) in through {
                    if after.get(&source).copied().unwrap_or(0) < upper
                        && journal.state.source_high(source).is_none()
                        && access.members.binary_search(&source).is_err()
                    {
                        return Err(OwnerReadError::CursorExpired {
                            floor: journal.state.tail(),
                        });
                    }
                }
                journal
                    .state
                    .replay_page(interval, after, through, point, limit)
            })();
            let reply = page.map_or_else(replay_refusal, |value| {
                SegReply::Owner(OwnerReply::ReplayPage(value))
            });
            self.catch_up_on_busy(&stream, view, journal.state.generation(), &reply);
            Ok(reply)
        })?;
        self.note_reader(caller, &stream.scope, &reply);
        Ok(reply)
    }

    pub(in crate::store) fn routing(
        &self,
        caller: &Caller,
        scope: &Scope,
        interval: &FeedKeyRange,
        held: &[AdvanceStream],
    ) -> SegReply {
        if !self.feed_reader_in_scope(caller, scope) {
            return SegReply::Refused(SegRefusal::NotInScope);
        }
        if !interval.valid()
            || held
                .iter()
                .any(|stream| !stream.valid() || stream.scope != *scope)
        {
            return SegReply::Refused(SegRefusal::Malformed);
        }
        let Some(routes) = self.views.routing(scope, interval, held) else {
            self.note_demand(OwnerFeedDemand::FirstDiscovery {
                scope,
                domain: caller.domain.as_ref(),
            });
            return SegReply::Refused(SegRefusal::Busy);
        };
        self.note_demand(OwnerFeedDemand::Admitted {
            scope,
            domain: caller.domain.as_ref(),
        });
        SegReply::Owner(OwnerReply::Routes(routes))
    }

    fn authorize_read(&self, caller: &Caller, stream: &AdvanceStream) -> Option<SegRefusal> {
        if !self.feed_reader_in_scope(caller, &stream.scope) {
            return Some(SegRefusal::NotInScope);
        }
        (!stream.range.valid()).then_some(SegRefusal::Malformed)
    }

    /// Resolve ownership after read admission. Discovery starts view recovery for
    /// an unavailable view without refreshing the follower's idle deadline.
    fn read_access(
        &self,
        caller: &Caller,
        stream: &AdvanceStream,
        view: u64,
        now_us: i64,
    ) -> Result<Access, SegRefusal> {
        match self.views.get(stream, view, now_us, true) {
            Ok(access) if access.owners.contains(&self.owner) => return Ok(access),
            Err(AccessError::MissingView) => self.note_demand(OwnerFeedDemand::FirstDiscovery {
                scope: &stream.scope,
                domain: caller.domain.as_ref(),
            }),
            Ok(_) | Err(AccessError::MissingStream) => {}
        }
        Err(SegRefusal::Busy)
    }

    pub(in crate::store) fn checkpoint(
        &self,
        stream: AdvanceStream,
        after: Option<&OwnerCursor>,
        now_us: i64,
    ) -> io::Result<Option<(OwnerCheckpoint, Option<u64>)>> {
        if self.cell.as_ref() != Some(&stream.scope.cell)
            || !stream.valid()
            || after.is_some_and(|cursor| cursor.stream != stream || cursor.owner != self.owner)
        {
            return Err(io::Error::other(crate::store::advance_error::AdvanceStoreError::Invalid(
                "checkpoint cursor belongs to another stream or owner",
            )));
        }
        self.with_journal(stream, |journal| {
            Ok(journal.next_checkpoint(after, now_us)?.map(|checkpoint| {
                let floor = journal.state.checkpoint_floor(&checkpoint.position);
                (checkpoint, floor)
            }))
        })
    }

    pub(in crate::store) fn carried_checkpoint(
        &self,
        stream: AdvanceStream,
        after: Option<&OwnerCursor>,
    ) -> io::Result<Option<(OwnerCheckpoint, Option<u64>)>> {
        if !stream.valid()
            || self.cell.as_ref() != Some(&stream.scope.cell)
            || after.is_some_and(|after| after.stream != stream)
        {
            return Err(io::Error::other(crate::store::advance_error::AdvanceStoreError::Invalid(
                "checkpoint cursor belongs to another stream",
            )));
        }
        self.with_journal(stream, |journal| {
            Ok(journal
                .state
                .next_carried_checkpoint(after)
                .map(|checkpoint| {
                    let floor = journal.state.checkpoint_floor(&checkpoint.position);
                    (checkpoint, floor)
                }))
        })
    }

    fn directory(&self, digest: &Digest32) -> PathBuf {
        let name = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        self.dir.join(name)
    }

    fn with_journal<T>(
        &self,
        stream: AdvanceStream,
        operation: impl FnOnce(&mut OwnerJournal) -> io::Result<T>,
    ) -> io::Result<T> {
        let slot = Arc::clone(self.journals.lock().entry(stream.clone()).or_default());
        let mut slot = slot.lock();
        let digest = root_digest(&codec::header(&stream, self.owner));
        if slot.journal.as_ref().is_some_and(|journal| journal.failed) {
            slot.journal = None;
        }
        if slot.journal.is_none() {
            match OwnerJournal::open(&self.directory(&digest), stream.clone(), self.owner) {
                Ok(journal) => slot.journal = Some(journal),
                Err(error) => {
                    self.holds.release(&stream);
                    return Err(error);
                }
            }
        }
        let journal = slot.journal.as_mut().expect("opened journal");
        let before = journal.state.last_checkpoint();
        let outcome = operation(journal);
        if outcome.is_ok() && journal.state.last_checkpoint() > before {
            self.dispatch.lock().push(stream.clone());
            self.advance_work.notify_one();
        }
        self.publish(&stream, slot.journal.as_ref(), outcome.is_ok());
        self.reschedule(&mut slot, &stream, digest);
        outcome
    }

    /// Publish `stream`'s tail to its held reads, under its journal lock.
    /// A failed operation or journal wakes them all to decide again.
    fn publish(&self, stream: &AdvanceStream, journal: Option<&OwnerJournal>, succeeded: bool) {
        match journal {
            Some(journal) if succeeded && !journal.failed => self.holds.publish(
                stream,
                journal.state.generation(),
                journal.state.high(),
                journal.state.closed().is_some(),
            ),
            _ => self.holds.release(stream),
        }
    }

    pub(in crate::store) fn maintenance_changed(&self) -> &tokio::sync::Notify {
        &self.maintenance_changed
    }

    pub(in crate::store) fn maintenance_deadline(&self) -> Option<i64> {
        self.deadlines
            .lock()
            .first_key_value()
            .map(|(&(at, _), _)| at)
    }

    pub(in crate::store) fn maintain(&self, now_us: i64) -> io::Result<()> {
        let mut outcome = Ok(());
        for _ in 0..MAINTENANCE_BATCH {
            let next = {
                let mut deadlines = self.deadlines.lock();
                deadlines
                    .first_key_value()
                    .is_some_and(|((at, _), _)| *at <= now_us)
                    .then(|| deadlines.pop_first().expect("due journal"))
            };
            let Some(((at, digest), stream)) = next else {
                break;
            };
            let slot = Arc::clone(&self.journals.lock()[&stream]);
            let mut slot = slot.lock();
            if slot.deadline != Some(at) {
                continue;
            }
            self.deadlines.lock().remove(&(at, digest));
            slot.deadline = None;
            let journal = slot.journal.as_mut().expect("scheduled journal");
            let before = journal.state.last_checkpoint();
            let keep_until = self.retain_until(&stream, journal);
            let result = journal.maintain(now_us, now_us >= keep_until);
            if result.is_ok() && journal.state.last_checkpoint() > before {
                self.dispatch.lock().push(stream.clone());
                self.advance_work.notify_one();
            }
            self.publish(&stream, slot.journal.as_ref(), result.is_ok());
            self.reschedule(&mut slot, &stream, digest);
            if let Err(error) = result
                && outcome.is_ok()
            {
                outcome = Err(error);
            }
        }
        outcome
    }

    pub(in crate::store) fn take_traffic(&self, limit: usize) -> Vec<AdvanceStream> {
        self.traffic.lock().take(limit)
    }

    pub(in crate::store) fn range_traffic(
        &self,
        stream: &AdvanceStream,
        now_us: i64,
    ) -> RangeTraffic {
        self.traffic.lock().read(stream, now_us)
    }

    pub(in crate::store) fn take_dispatch(&self, limit: usize) -> Vec<AdvanceStream> {
        self.dispatch.lock().take(limit)
    }

    pub(in crate::store) fn take_catchups(&self, limit: usize) -> Vec<OwnerCatchup> {
        self.catchups.lock().take(limit)
    }

    fn queue_catchup(&self, work: OwnerCatchup) -> bool {
        if !self.catchups.lock().offer(work) {
            return false;
        }
        self.advance_work.notify_one();
        true
    }

    fn catch_up_on_busy(
        &self,
        stream: &AdvanceStream,
        view: u64,
        generation: u128,
        reply: &SegReply,
    ) {
        if matches!(reply, SegReply::Refused(SegRefusal::Busy)) {
            self.queue_catchup(OwnerCatchup::Cold {
                stream: stream.clone(),
                view,
                generation,
            });
        }
    }

    fn retain_until(&self, stream: &AdvanceStream, journal: &OwnerJournal) -> i64 {
        if self.views.is_retiring(stream) {
            return journal
                .state
                .closed()
                .map_or(i64::MAX, |(at, _)| at.saturating_add(RETENTION_US));
        }
        i64::MIN
    }

    fn reschedule(&self, slot: &mut Slot, stream: &AdvanceStream, digest: Digest32) {
        let next = slot
            .journal
            .as_ref()
            .and_then(|journal| journal.maintenance_due(self.retain_until(stream, journal)));
        if slot.deadline == next {
            return;
        }
        let mut deadlines = self.deadlines.lock();
        if let Some(before) = slot.deadline {
            deadlines.remove(&(before, digest));
        }
        if let Some(at) = next {
            if deadlines
                .first_key_value()
                .is_none_or(|(&(first, _), _)| at < first)
            {
                self.maintenance_changed.notify_one();
            }
            deadlines.insert((at, digest), stream.clone());
        }
        slot.deadline = next;
    }
}

fn apply(
    journal: &mut OwnerJournal,
    mutation: OwnerMutation,
    now_us: i64,
    view: u64,
) -> io::Result<SegReply> {
    let ack = |seq| SegReply::Owner(OwnerReply::Applied { seq });
    let busy = SegReply::Refused(SegRefusal::Busy);
    Ok(match mutation {
        OwnerMutation::Backfill {
            source,
            floor,
            through,
        } => {
            journal.writable()?;
            if let Some(high) = journal.state.source_high(source) {
                if high >= floor {
                    return Ok(ack(high));
                }
            }
            if journal.begin_backfill(source, floor, through)? {
                ack(floor)
            } else {
                busy
            }
        }
        OwnerMutation::Forward(advance) => match journal.ingest(advance)? {
            Ok(seq) => ack(seq),
            Err(OwnerReadError::Invalid) => SegReply::Refused(SegRefusal::Malformed),
            Err(_) => busy,
        },
        OwnerMutation::Watermark {
            source,
            through,
            at_us,
        } => {
            if journal.watermark(source, through, at_us, view)? {
                ack(through)
            } else {
                busy
            }
        }
        OwnerMutation::Load | OwnerMutation::Catchup { .. } => {
            SegReply::Refused(SegRefusal::Malformed)
        }
        OwnerMutation::Origin => {
            journal.writable()?;
            SegReply::Owner(OwnerReply::Tail(journal.state.origin()))
        }
        OwnerMutation::Boundary(marker) => {
            let sequence = marker.sequence;
            match journal.mark(marker, view)? {
                Ok(_) => ack(sequence),
                Err(OwnerReadError::Invalid) => SegReply::Refused(SegRefusal::Malformed),
                Err(_) => busy,
            }
        }
        OwnerMutation::Starts { cursors, .. } => {
            if journal.close(now_us, cursors)? {
                ack(journal.state.high())
            } else {
                busy
            }
        }
        OwnerMutation::Replicate {
            checkpoint,
            retired_before,
        }
        | OwnerMutation::Relay {
            checkpoint,
            retired_before,
            ..
        } => {
            let position = checkpoint.position.clone();
            if !journal.replicate_checkpoint(checkpoint, now_us)? {
                return Ok(
                    if journal
                        .state
                        .checkpoint_floor(&position)
                        .is_some_and(|floor| position.seq < floor)
                    {
                        ack(position.seq)
                    } else {
                        busy
                    },
                );
            }
            if let Some(floor) = retired_before {
                journal.record_checkpoint_floor(&position, floor)?;
            }
            ack(position.seq)
        }
    })
}

fn replay_refusal(error: OwnerReadError) -> SegReply {
    SegReply::Refused(match error {
        OwnerReadError::CursorExpired { floor } => {
            SegRefusal::Owner(OwnerRefusal::CursorExpired { floor })
        }
        OwnerReadError::Invalid => SegRefusal::Malformed,
        OwnerReadError::Busy | OwnerReadError::Unavailable => SegRefusal::Busy,
    })
}
