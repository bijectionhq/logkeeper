//! Keeper storage. Segment mutations are group committed in a segmented WAL.
//! Queries read only the published, durable state. The independent witness file
//! carries the last signed time across a restart.

mod advance_checkpoint;
mod advance_error;
mod change;
mod checkpoint;
mod commit;
pub mod durability;
mod format;
mod owner;
mod source_lease;
mod source_routes;
mod source_wal;
mod wal;
mod witness;

use logkeeper_proto::OwnerRequest;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[cfg(test)]
use logkeeper_contract::KeeperId;
use logkeeper_contract::{
    AdvanceStream, Caller, CellId, FeedKey, MAX_ADVANCES, OwnerCheckpoint, OwnerCursor, Scope,
    SourceIncarnation,
};
use logkeeper_proto::{KeeperLease, SegRefusal, SegReply, SegRequest, ViewSnapshot};
use parking_lot::Mutex;

use crate::advances::AdvanceFeed;
use crate::advances::{OutboxPosition, OutboxRead};
use crate::core::Segments;
use crate::{KeeperIdentity, WitnessSigner};

use self::change::Published;
use self::commit::{CommitHooks, Committer, elapsed_ms};
use self::owner::OwnerJournals;
use self::source_lease::SourceLeases;
use self::source_wal::SourceWals;
use self::wal::Wal;
use self::witness::{read_witness, write_witness};

pub use self::advance_error::AdvanceStoreError;
pub use self::commit::WallClock;
pub use self::owner::{
    AdvanceWake, Held, MAX_HELD_ADVANCES, OwnerCatchup, OwnerFeedDemand, OwnerJournal,
};
pub use self::source_wal::{
    SourceBackfill, SourceCut, SourcePage, SourcePosition, SourceWatermark,
};

/// What a keeper's store is configured with.
#[derive(Clone, Debug)]
pub struct StoreSettings {
    pub identity: KeeperIdentity,
    pub quiet_ms: u64,
    pub capacity: usize,
    pub expiry_ms: u64,
}

impl StoreSettings {
    pub fn new(identity: KeeperIdentity, quiet_ms: u64) -> Self {
        Self {
            identity,
            quiet_ms,
            capacity: 1 << 20,
            expiry_ms: crate::core::DEFAULT_EXPIRY_MS,
        }
    }
}

struct WitnessState {
    signer: WitnessSigner,
    durable_at: Option<i64>,
}

/// One keeper's segments, durable in the WAL and its incremental checkpoints.
pub struct SegmentStore {
    dir: std::path::PathBuf,
    commit: Committer,
    source_wals: SourceWals,
    source_leases: SourceLeases,
    owner_journals: OwnerJournals,
    advance_work: Arc<tokio::sync::Notify>,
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
        Self::open_inner(dir, settings, clock, CommitHooks::default())
    }

    /// Subscribe to demand from decided owner-feed requests before serving.
    pub fn with_owner_feed_demand(
        mut self,
        observer: impl Fn(OwnerFeedDemand<'_>) + Send + Sync + 'static,
    ) -> Self {
        self.owner_journals.observe_demand(Box::new(observer));
        self
    }

    fn open_inner(
        dir: &Path,
        settings: StoreSettings,
        clock: WallClock,
        hooks: CommitHooks,
    ) -> io::Result<Self> {
        format::ensure_dir(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("keeper.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let segments = Segments::new(
            settings.identity.clone(),
            settings.quiet_ms,
            settings.capacity,
        )
        .with_expiry(settings.expiry_ms)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let durable_at = read_witness(dir)?;
        let keeper = settings.identity.keeper();
        let cell = settings.identity.cell().cloned();
        let witness = Mutex::new(WitnessState {
            signer: WitnessSigner::new(settings.identity, durable_at),
            durable_at,
        });
        let mut published = Published {
            segments,
            advances: AdvanceFeed::unloaded(),
        };
        let wal = Wal::open(dir, &mut published)?;
        let advance_work = Arc::new(tokio::sync::Notify::new());
        let owner_journals = OwnerJournals::open(dir, keeper, cell, Arc::clone(&advance_work))?;
        published.advances.prune(clock(), usize::MAX);
        let source_wals = SourceWals::open(dir)?;
        let source_leases = SourceLeases::open(dir, keeper, published.advances.generation())?;
        let commit = Committer::start(
            published,
            wal,
            Arc::clone(&clock),
            Arc::clone(&advance_work),
            hooks,
        )?;
        // A replayed WAL can already have delivery work.
        advance_work.notify_one();
        let store = Self {
            dir: dir.to_path_buf(),
            commit,
            source_wals,
            source_leases,
            owner_journals,
            advance_work,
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
            SegRequest::Witness { cell, nonce } => self.witness(caller, &cell, &nonce),
            SegRequest::Owner(request) => self.owner_request(caller, request),
            SegRequest::Query { .. }
            | SegRequest::Read { .. }
            | SegRequest::Describe { .. }
            | SegRequest::PlainBatch { .. } => Ok(self.commit.read(caller, request)),
            _ => self.commit.decide(caller, request),
        }
    }

    fn owner_request(&self, caller: &Caller, request: OwnerRequest) -> io::Result<SegReply> {
        match request {
            OwnerRequest::Apply {
                stream,
                epoch,
                mutation,
            } => self
                .owner_journals
                .receive(caller, stream, epoch, mutation, (self.clock)()),
            OwnerRequest::Read {
                stream,
                epoch,
                cursor,
                delivered,
                interval,
                limit,
            } => self.owner_journals.page(
                caller,
                stream,
                epoch,
                cursor.as_ref(),
                delivered.as_ref(),
                &interval,
                limit as usize,
                (self.clock)(),
            ),
            OwnerRequest::Routes {
                scope,
                interval,
                held,
            } => Ok(self
                .owner_journals
                .routing(caller, &scope, &interval, &held)),
            OwnerRequest::ReplayCursor { cursor } => {
                self.owner_journals.replay_vector(caller, cursor)
            }
            OwnerRequest::Replay {
                stream,
                epoch,
                interval,
                after,
                through,
                point,
                limit,
            } => self.owner_journals.replay_page(
                caller,
                stream,
                epoch,
                &interval,
                &after,
                &through,
                point,
                limit as usize,
                (self.clock)(),
            ),
            OwnerRequest::Tail {
                stream,
                epoch,
                hold,
            } => self
                .owner_journals
                .position(caller, stream, epoch, hold.as_ref(), (self.clock)()),
        }
    }

    /// Decides a request the keeper may hold ([`SegRequest::hold_bound`]):
    /// its answer now, or the wake-up after which the caller decides it
    /// again with `hold`. The caller owns the bound: once it runs out,
    /// [`SegmentStore::step`] decides the request without waiting. Every
    /// other request is [`SegmentStore::step`]'s answer.
    pub fn hold(&self, caller: &Caller, request: SegRequest) -> io::Result<Held> {
        match request {
            SegRequest::Owner(OwnerRequest::Tail {
                stream,
                epoch: view,
                hold: Some(hold),
            }) => self
                .owner_journals
                .hold(caller, stream, view, &hold, (self.clock)()),
            request => self.step(caller, request).map(Held::Answer),
        }
    }

    /// Stop holding reads, when the keeper stops serving: every held read
    /// decides again at once, and a later hold is refused as stopping.
    pub fn end_holds(&self) {
        self.owner_journals.end_holds();
    }

    /// Read a bounded range of durable source observations for forwarding.
    /// Retry an I/O error with the same position, including when a checkpoint
    /// is reclaimed between selection and loading. A gap carries the floor
    /// separately so the forwarder can report the missing prefix.
    pub fn advance_outbox(
        &self,
        stream: &AdvanceStream,
        after: Option<&OutboxPosition>,
        limit: usize,
    ) -> io::Result<OutboxRead> {
        self.commit.advance_outbox(stream, after, limit)
    }

    pub fn advance_generation(&self) -> u128 {
        self.commit.advance_generation()
    }

    /// Retained local observations can still need forwarding after restart.
    pub fn has_source_work(&self, scope: &Scope) -> bool {
        self.commit.has_source_work(scope)
    }

    /// The keeper-wide wake for durable dispatch, owner catch-up, and range activity.
    pub fn advance_work(&self) -> &tokio::sync::Notify {
        &self.advance_work
    }

    /// Take a bounded batch of feed keys whose retained WAL evidence may need
    /// forwarding. The dispatcher owns retries for the keys it takes.
    pub fn take_advance_dispatch(&self, limit: usize) -> Vec<(Scope, FeedKey)> {
        self.commit
            .take_advance_dispatch(limit.min(MAX_ADVANCES as usize))
    }

    /// Bind source assignments to a successful renewal of this store's
    /// current directory incarnation. Segment admission does not consult it.
    pub fn install_source_lease(
        &self,
        scope: Scope,
        lease: KeeperLease,
    ) -> Result<(), AdvanceStoreError> {
        let raw = self.outbox_origin(&scope)?;
        if raw.source != lease.member.keeper || raw.incarnation != lease.store_generation {
            return Err(AdvanceStoreError::Invalid(
                "lease belongs to another keeper store",
            ));
        }
        self.source_leases
            .install(scope, lease, (self.clock)())
            .map_err(Into::into)
    }

    /// The last activated incarnation recorded for a scope. A recovered
    /// identity cannot number entries until the directory accounts for it.
    pub fn recorded_source_lease(&self, scope: &Scope) -> io::Result<Option<SourceIncarnation>> {
        self.source_leases.recorded(scope)
    }

    /// The applied directory still contains this recovered incarnation. A
    /// successful lease renewal is required before it can assign again.
    pub fn observe_recovered_source_lease(&self, scope: &Scope, source: SourceIncarnation) {
        self.source_leases.observe(scope, source);
    }

    /// Revoke this store's local permission to number new advances for the
    /// specified incarnation. Already numbered positions remain replayable.
    pub fn fence_source_lease(&self, scope: &Scope, source: SourceIncarnation) {
        // A numbered batch publishes its source head under this same lock.
        // A follower applying removal waits for that commit point, never
        // for Append or for the segment WAL.
        self.source_wals
            .synchronize(scope, source, || self.source_leases.revoke(scope, source));
    }

    /// Revoke numbering after the current view's owners acknowledge this cut.
    /// The scope tail and numbering commit point stay fixed through revocation.
    /// Later observations remain in the outbox for the next admission.
    pub fn fence_drained_source_cut(&self, cut: &SourceCut) -> Result<bool, AdvanceStoreError> {
        self.source_wals
            .synchronize(&cut.scope, cut.source, || {
                self.commit.fence_current_cut(&cut.scope, cut.offset, || {
                    self.source_leases.revoke(&cut.scope, cut.source);
                })
            })
            .map_err(Into::into)
    }

    /// Source WAL identity retained across a restart with the same data.
    pub fn outbox_origin(&self, scope: &Scope) -> io::Result<OutboxPosition> {
        let stream = AdvanceStream {
            scope: scope.clone(),
            birth: 1,
            range: Default::default(),
        };
        Ok(match self.advance_outbox(&stream, None, 0)? {
            OutboxRead::Page { next, .. } => next,
            OutboxRead::Gap { floor } => floor,
        })
    }

    /// Read source-numbered observations or assign a fresh batch under the
    /// current incarnation's lease. An old cursor can replay assigned entries.
    pub fn source_advances(
        &self,
        stream: &AdvanceStream,
        after: Option<&SourcePosition>,
        limit: usize,
    ) -> Result<SourcePage, AdvanceStoreError> {
        let source = match after {
            Some(after) => after.source,
            None => self.source_identity(&stream.scope)?,
        };
        self.source_wals
            .read(
                stream,
                source,
                after,
                limit,
                &|position, count| self.advance_outbox(stream, position, count),
                &|| self.check_source_assignment(&stream.scope, source),
            )
            .map_err(Into::into)
    }

    /// Sample a fixed WAL target before draining a stream. The same cut
    /// can cover several streams within this scope.
    pub fn sample_source_cut(&self, scope: &Scope) -> Result<SourceCut, AdvanceStoreError> {
        let source = self.source_identity(scope)?;
        let (offset, at_us) = self.commit.source_cut(scope)?;
        self.source_leases.check(scope, source, at_us)?;
        Ok(SourceCut {
            source,
            scope: scope.clone(),
            offset,
            at_us,
        })
    }

    /// Sample the final WAL cut once no segment can accept another advance.
    pub fn drain_source_cut(&self, scope: &Scope) -> Result<Option<SourceCut>, AdvanceStoreError> {
        let Some((offset, at_us)) = self.commit.drain_cut(scope)? else {
            return Ok(None);
        };
        let source = self.source_identity(scope)?;
        self.source_leases.check(scope, source, at_us)?;
        Ok(Some(SourceCut {
            source,
            scope: scope.clone(),
            offset,
            at_us,
        }))
    }

    /// Atomically fence the source's predecessor streams and open successors
    /// at one WAL cut. This never waits for the segment WAL to sync.
    pub fn apply_source_transition(
        &self,
        transition: &logkeeper_contract::RangeTransition,
        source: SourceIncarnation,
    ) -> Result<(), AdvanceStoreError> {
        self.source_wals
            .apply_transition(transition, source, || {
                let cut = self.commit.published_source_cut(&transition.scope);
                self.source_leases.check(&transition.scope, source, cut.1)?;
                Ok(cut)
            })
            .map_err(Into::into)
    }

    fn source_identity(&self, scope: &Scope) -> io::Result<SourceIncarnation> {
        self.source_leases.current(scope, (self.clock)())
    }

    fn check_source_assignment(&self, scope: &Scope, source: SourceIncarnation) -> io::Result<()> {
        self.source_leases.check(scope, source, (self.clock)())
    }

    /// Certify the sampled time through a forwarded stream tail. While the
    /// tail is behind, drain and retry against the same cut.
    pub fn source_watermark(
        &self,
        through: &SourcePosition,
        cut: &SourceCut,
    ) -> Result<Option<SourceWatermark>, AdvanceStoreError> {
        let stream = &through.stream;
        if cut.scope != stream.scope || cut.source != through.source {
            return Err(AdvanceStoreError::Invalid(
                "source cut belongs to another scope or incarnation",
            ));
        }
        self.source_wals
            .watermark(
                through,
                cut.offset,
                cut.at_us,
                &|position, count| self.advance_outbox(stream, position, count),
                &|| self.check_source_assignment(&stream.scope, cut.source),
            )
            .map_err(Into::into)
    }

    /// Number at most one page toward a fixed cut. When it is covered, read
    /// the durable retained floor and watermark for the owner's backfill.
    pub fn prepare_source_backfill(
        &self,
        stream: &AdvanceStream,
        cut: &SourceCut,
    ) -> Result<Option<SourceBackfill>, AdvanceStoreError> {
        if cut.scope != stream.scope {
            return Err(AdvanceStoreError::Invalid(
                "source cut belongs to another scope",
            ));
        }
        self.source_wals
            .prepare_backfill(
                stream,
                cut,
                &|position, count| self.advance_outbox(stream, position, count),
                &|| self.check_source_assignment(&stream.scope, cut.source),
            )
            .map_err(Into::into)
    }

    /// Sync a due local checkpoint, then seek the next link in the issuer's
    /// chain. A new owner replica starts at the first full checkpoint.
    pub fn next_owner_checkpoint(
        &self,
        stream: AdvanceStream,
        after: Option<&OwnerCursor>,
    ) -> Result<Option<(OwnerCheckpoint, Option<u64>)>, AdvanceStoreError> {
        self.owner_journals
            .checkpoint(stream, after, (self.clock)())
            .map_err(Into::into)
    }

    /// Seek one locally retained checkpoint link from a previous owner view.
    pub fn next_carried_checkpoint(
        &self,
        stream: AdvanceStream,
        after: Option<&OwnerCursor>,
    ) -> Result<Option<(OwnerCheckpoint, Option<u64>)>, AdvanceStoreError> {
        self.owner_journals
            .carried_checkpoint(stream, after)
            .map_err(Into::into)
    }

    /// Publish an applied signed directory view to the keeper's owner ports.
    pub fn install_owner_view(&self, scope: Scope, view: u64, snapshot: &ViewSnapshot) {
        self.owner_journals
            .install_view(scope, view, snapshot, (self.clock)());
    }

    /// Take owner streams whose sampled advance rate changed.
    pub fn take_range_activity(&self, limit: usize) -> Vec<AdvanceStream> {
        self.owner_journals
            .take_traffic(limit.min(MAX_ADVANCES as usize))
    }

    pub fn range_traffic(&self, stream: &AdvanceStream) -> logkeeper_contract::RangeTraffic {
        self.owner_journals.range_traffic(stream, (self.clock)())
    }

    /// Take streams whose synced local checkpoint chain has advanced.
    pub fn take_checkpoint_dispatch(&self, limit: usize) -> Vec<AdvanceStream> {
        self.owner_journals
            .take_dispatch(limit.min(MAX_ADVANCES as usize))
    }

    /// Take bounded recovery work for the owner forwarding worker.
    pub fn take_owner_catchups(&self, limit: usize) -> Vec<OwnerCatchup> {
        self.owner_journals
            .take_catchups(limit.min(MAX_ADVANCES as usize))
    }

    /// Prune and compact a bounded number of due owner journals. This work
    /// runs outside the segment WAL worker and skips journals without work.
    /// The next retained owner-journal maintenance deadline, in Unix microseconds.
    pub fn owner_maintenance_deadline(&self) -> Option<i64> {
        self.owner_journals.maintenance_deadline()
    }

    /// Wakes the owner maintenance worker when an earlier deadline is added.
    pub fn owner_maintenance_changed(&self) -> &tokio::sync::Notify {
        self.owner_journals.maintenance_changed()
    }

    pub fn maintain_owner_advances(&self) -> io::Result<()> {
        self.owner_journals.maintain((self.clock)())
    }

    fn witness(&self, caller: &Caller, cell: &CellId, nonce: &[u8; 32]) -> io::Result<SegReply> {
        let wall = (self.clock)();
        // Witness files serialize only with other witnesses, independently of
        // WAL decisions, writes and publication.
        let mut state = self.witness.lock();
        let before = state.signer.last();
        let reply = state
            .signer
            .witness(caller, cell, nonce, elapsed_ms(self.started_at), wall);
        match &reply {
            SegReply::Witnessed(signed) => {
                if state.durable_at != Some(signed.at_us) {
                    write_witness(&self.dir, signed.at_us)?;
                    state.durable_at = Some(signed.at_us);
                }
                self.note_witness_ahead(signed.at_us, wall);
            }
            SegReply::Refused(SegRefusal::ClockAhead) => eprintln!(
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

    /// Enters or leaves draining. While draining the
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

#[cfg(fuzzing)]
pub fn fuzz_disk_decoders(bytes: &[u8]) {
    let stream = AdvanceStream {
        scope: Scope {
            cell: CellId::new("fuzz").expect("fixed cell"),
            pool: logkeeper_contract::PoolId::new("pool").expect("fixed pool"),
        },
        range: Default::default(),
        birth: 1,
    };
    owner::fuzz_codec(bytes, &stream);
    advance_checkpoint::fuzz_checkpoint(bytes);
    source_wal::fuzz_assignments(bytes);
}
