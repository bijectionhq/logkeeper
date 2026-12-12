use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use logkeeper_contract::{AdvanceStream, Caller, Scope, SegmentId};
use logkeeper_proto::{SegReply, SegRequest};
use parking_lot::{Condvar, Mutex, MutexGuard, RwLock};

use crate::advances::{OutboxPosition, OutboxRead, ShardKey};
use crate::core::Segments;

use super::change::{Change, Published, Replay};
use super::checkpoint::Checkpoint;
use super::wal::{Wal, remove_covered};

const GROUP_WINDOW: Duration = Duration::from_millis(2);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(30);
const SEGMENT_BYTES: u64 = 64 << 20;
const MAINTENANCE_BATCH: usize = 128;

/// A wall clock in µs since the Unix epoch.
pub type WallClock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[cfg(test)]
pub(super) type Hook = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;
#[cfg(test)]
#[derive(Default)]
pub(super) struct CommitHooks {
    pub(super) before_group: Option<Hook>,
    pub(super) before_sync: Option<Hook>,
    pub(super) before_checkpoint: Option<Hook>,
}
#[cfg(not(test))]
pub(super) type CommitHooks = ();

struct Queue {
    decided: Segments,
    advance_high: HashMap<Scope, u64>,
    pending: Vec<(Change, u64)>,
    pending_ids: HashMap<SegmentId, u64>,
    latest: u64,
    durable: u64,
    failed: Option<(io::ErrorKind, String)>,
    closing: bool,
}

impl Queue {
    fn push(&mut self, change: Change, now_ms: u64) {
        self.latest += 1;
        self.pending_ids.insert(change.id(), self.latest);
        self.pending.push((change, now_ms));
    }

    fn result(&self) -> io::Result<()> {
        if let Some((kind, message)) = &self.failed {
            return Err(io::Error::new(*kind, message.clone()));
        }
        Ok(())
    }

    fn maintain(&mut self, now_ms: u64, wall_us: i64) -> bool {
        let expired = self.decided.expire_due(now_ms, MAINTENANCE_BATCH);
        let retired = self.decided.tombstones_due(wall_us, MAINTENANCE_BATCH);
        let more = expired.len() == MAINTENANCE_BATCH || retired.len() == MAINTENANCE_BATCH;
        for event in expired {
            self.push(Change::Segment(event), now_ms);
        }
        for (issued_ms, id) in retired {
            self.push(Change::Forget { id, issued_ms }, now_ms);
        }
        more
    }
}

struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
    published: RwLock<Published>,
    advance_work: Arc<tokio::sync::Notify>,
    started_at: Instant,
    clock: WallClock,
    #[cfg(test)]
    hooks: CommitHooks,
}

pub(super) struct Committer {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Committer {
    pub(super) fn start(
        initial: Published,
        wal: Wal,
        clock: WallClock,
        advance_work: Arc<tokio::sync::Notify>,
        hooks: CommitHooks,
    ) -> io::Result<Self> {
        #[cfg(not(test))]
        let () = hooks;
        let decided = initial.segments.clone();
        let advance_high = initial.advances.watermarks();
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                decided,
                advance_high,
                pending: Vec::new(),
                pending_ids: HashMap::new(),
                latest: 0,
                durable: 0,
                failed: None,
                closing: false,
            }),
            changed: Condvar::new(),
            published: RwLock::new(initial),
            advance_work,
            started_at: Instant::now(),
            clock,
            #[cfg(test)]
            hooks,
        });
        let writer = Arc::clone(&shared);
        let worker = thread::Builder::new().name("keeper-wal".into()).spawn(move || {
            if let Err(e) = run(&writer, wal) {
                latch_failure(&writer, &e);
                eprintln!("logkeeper keeper: WAL persistence stopped: {e}");
            }
        })?;
        Ok(Self { shared, worker: Some(worker) })
    }

    pub(super) fn read(&self, caller: &Caller, request: SegRequest) -> SegReply {
        let state = self.shared.published.read();
        state.segments.read_durable(caller, request)
    }

    #[cfg(test)]
    pub(super) fn local_advances(
        &self, scope: &Scope, intervals: &[crate::advances::local_tests::AdvanceInterval], limit: u32,
    ) -> Result<crate::advances::local_tests::Advances, crate::advances::local_tests::LocalReadError> {
        self.shared.published.read().advances.page(scope, intervals, limit)
    }

    pub(super) fn advance_outbox(
        &self, stream: &AdvanceStream, after: Option<&OutboxPosition>, limit: usize,
    ) -> io::Result<OutboxRead> {
        let selected = {
            let state = self.shared.published.read();
            if state.segments.cell().is_some_and(|cell| *cell != stream.scope.cell) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "advance outbox belongs to another cell"));
            }
            state.advances.select_outbox(state.segments.keeper(), stream, after, limit)?
        };
        selected.load()
    }

    pub(super) fn advance_generation(&self) -> u128 {
        self.shared.published.read().advances.generation()
    }

    pub(super) fn has_source_work(&self, scope: &Scope) -> bool {
        self.shared.published.read().advances.has_source_work(scope)
    }

    pub(super) fn take_advance_dispatch(&self, limit: usize) -> Vec<ShardKey> {
        self.shared.published.write().advances.take_dispatch(limit)
    }

    pub(super) fn published_source_cut(&self, scope: &Scope) -> (u64, i64) {
        let state = self.shared.published.read();
        (state.advances.scope_high(scope), (self.shared.clock)())
    }

    pub(super) fn drain_cut(&self, scope: &Scope) -> io::Result<Option<(u64, i64)>> {
        let queue = self.shared.queue.lock();
        queue.result()?;
        if !queue.decided.draining() || queue.decided.live() != 0 { return Ok(None); }
        let offset = queue.advance_high.get(scope).copied().unwrap_or_default();
        Ok(Some((offset, (self.shared.clock)())))
    }

    pub(super) fn source_cut(&self, scope: &Scope) -> io::Result<(u64, i64)> {
        let queue = self.shared.queue.lock();
        queue.result()?;
        // Include decided observations in both WAL buffers. A numbered
        // prefix cannot cover this offset until those observations sync.
        let offset = queue.advance_high.get(scope).copied().unwrap_or_default();
        Ok((offset, (self.shared.clock)()))
    }

    pub(super) fn fence_current_cut(
        &self,
        scope: &Scope,
        offset: u64,
        fence: impl FnOnce(),
    ) -> io::Result<bool> {
        let queue = self.shared.queue.lock();
        queue.result()?;
        if queue.advance_high.get(scope).copied().unwrap_or_default() != offset {
            return Ok(false);
        }
        fence();
        Ok(true)
    }

    pub(super) fn decide(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let id = request.segment().expect("a mutation names a segment");
        let shared = &self.shared;
        let mut queue = shared.queue.lock();
        queue.result()?;
        let now_ms = elapsed_ms(shared.started_at);
        let wall_us = (shared.clock)();
        let before = queue.decided.signed(id);
        let (reply, events) = queue.decided.durable_step(caller, now_ms, wall_us, request);
        if events.is_empty() {
            if let Some(seal) = queue.decided.signed(id).filter(|seal| Some(*seal) != before) {
                queue.push(Change::Note { id, seal }, now_ms);
            }
        } else {
            for event in events {
                let Queue { decided, advance_high, .. } = &mut *queue;
                let change = Change::from_event(event, decided, advance_high, wall_us);
                queue.push(change, now_ms);
            }
        }
        if let Some(ticket) = queue.pending_ids.get(&id).copied() {
            shared.changed.notify_all();
            while queue.durable < ticket {
                queue.result()?;
                shared.changed.wait(&mut queue);
            }
        }
        Ok(reply)
    }

    pub(super) fn live(&self) -> usize {
        self.shared.published.read().segments.live()
    }

    pub(super) fn set_draining(&self, draining: bool) {
        self.shared.queue.lock().decided.set_draining(draining);
    }

    pub(super) fn draining(&self) -> bool {
        self.shared.queue.lock().decided.draining()
    }

    #[cfg(test)]
    pub(super) fn pending(&self) -> usize {
        self.shared.queue.lock().pending.len()
    }

    /// Hold the segment WAL locks, the commit queue and the published state, until the
    /// returned guard drops. Takes them in the order the worker never inverts: it never
    /// waits for the queue while holding the published state.
    #[cfg(test)]
    pub(super) fn hold_wal_locks(&self) -> WalLocksHeld<'_> {
        let queue = self.shared.queue.lock();
        let published = self.shared.published.write();
        WalLocksHeld { _queue: queue, _published: published }
    }
}

#[cfg(test)]
pub(super) struct WalLocksHeld<'a> {
    _queue: MutexGuard<'a, Queue>,
    _published: parking_lot::RwLockWriteGuard<'a, Published>,
}

impl Drop for Committer {
    fn drop(&mut self) {
        self.shared.queue.lock().closing = true;
        self.shared.changed.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(shared: &Shared, wal: Wal) -> io::Result<()> {
    let mut checkpoint = None;
    let result = run_batches(shared, wal, &mut checkpoint);
    if let Err(error) = &result {
        latch_failure(shared, error);
    }
    // Keep ownership of the store directory until every checkpoint writer has
    // stopped, including when a later WAL sync fails.
    let completion = checkpoint.map(finished).transpose();
    result.and(completion.map(|_| ()))
}

fn run_batches(
    shared: &Shared,
    mut wal: Wal,
    checkpoint: &mut Option<JoinHandle<io::Result<u64>>>,
) -> io::Result<()> {
    let mut maintenance_at = Instant::now() + MAINTENANCE_INTERVAL;
    let mut checkpoint_at = Instant::now() + CHECKPOINT_INTERVAL;
    let mut syncing = Vec::new();
    loop {
        let mut queue = shared.queue.lock();
        if Instant::now() >= maintenance_at && !queue.closing {
            let now_ms = elapsed_ms(shared.started_at);
            let wall_us = (shared.clock)();
            let more_slots = queue.maintain(now_ms, wall_us);
            drop(queue);
            let more_advances = shared.published.write().advances.prune(wall_us, MAINTENANCE_BATCH);
            queue = shared.queue.lock();
            let more = more_slots || more_advances;
            maintenance_at = Instant::now();
            if !more {
                maintenance_at += MAINTENANCE_INTERVAL;
            }
        }

        if queue.pending.is_empty() {
            if queue.closing {
                return Ok(());
            }
            shared.changed.wait_until(&mut queue, maintenance_at);
        }
        if !queue.pending.is_empty() {
            #[cfg(test)]
            if let Some(before_group) = &shared.hooks.before_group {
                drop(queue);
                before_group()?;
                queue = shared.queue.lock();
            }
            let deadline = Instant::now() + GROUP_WINDOW;
            while !queue.closing && Instant::now() < deadline {
                shared.changed.wait_until(&mut queue, deadline);
            }
            flush(shared, &mut wal, queue, &mut syncing)?;
        } else {
            drop(queue);
        }

        if checkpoint.as_ref().is_some_and(|job| job.is_finished()) {
            wal.checkpointed = finished(checkpoint.take().expect("completed job"))?;
        }
        let checkpoint_due = Instant::now() >= checkpoint_at
            && (wal.bytes > 0 || (checkpoint.is_none() && shared.published.read().advances.has_dirty()));
        let reclaim_due = checkpoint.is_none() && wal.generation - 1 == wal.checkpointed
            && shared.published.read().advances.has_removals();
        if wal.bytes >= SEGMENT_BYTES || checkpoint_due || reclaim_due {
            wal.rotate()?;
        }
        let cut = wal.generation - 1;
        if checkpoint.is_none() && cut > wal.checkpointed {
            // The active generation must also be covered by the images if it
            // has already published changes. Cut it before capturing state.
            if wal.bytes > 0 {
                wal.rotate()?;
            }
            *checkpoint = Some(start_checkpoint(shared, &mut wal)?);
            checkpoint_at = Instant::now() + CHECKPOINT_INTERVAL;
        }
    }
}

fn latch_failure(shared: &Shared, error: &io::Error) {
    let mut queue = shared.queue.lock();
    queue.failed.get_or_insert_with(|| (error.kind(), error.to_string()));
    shared.changed.notify_all();
}

fn flush(
    shared: &Shared,
    wal: &mut Wal,
    mut queue: MutexGuard<'_, Queue>,
    syncing: &mut Vec<(Change, u64)>,
) -> io::Result<()> {
    std::mem::swap(syncing, &mut queue.pending);
    let ticket = queue.latest;
    // Keep the per-slot tickets across both buffers. A decision that
    // observes the staged state of this batch still waits for its ticket.
    drop(queue);
    let result = wal.write(syncing).and_then(|()| {
        #[cfg(test)]
        if let Some(before_sync) = &shared.hooks.before_sync {
            before_sync()?;
        }
        wal.sync()
    });
    if let Err(error) = result {
        // Admission must see the failure even while the worker joins a checkpoint.
        latch_failure(shared, &error);
        return Err(error);
    }
    let mut ids = Vec::with_capacity(syncing.len());
    let mut forgotten = Vec::new();
    for (change, now_ms) in syncing.drain(..) {
        ids.push(change.id());
        if let Change::Forget { id, issued_ms } = &change {
            forgotten.push((*id, *issued_ms));
        }
        let advances = matches!(&change, Change::Advance { .. });
        change.apply(&mut shared.published.write(), now_ms, Replay::All, false)
            .map_err(|refusal| super::format::corrupt(&format!("durable event refused: {refusal:?}")))?;
        if advances {
            shared.advance_work.notify_one();
        }
    }
    let mut queue = shared.queue.lock();
    // Only advance admission's floor after the retirement is durable. While
    // syncing, the original tombstone still blocks recreating this id.
    for (id, issued_ms) in forgotten {
        queue.decided.forget(id, issued_ms);
    }
    queue.durable = ticket;
    for id in ids {
        if queue.pending_ids.get(&id).is_some_and(|seen| *seen <= ticket) {
            queue.pending_ids.remove(&id);
        }
    }
    shared.changed.notify_all();
    Ok(())
}

fn start_checkpoint(shared: &Shared, wal: &mut Wal) -> io::Result<JoinHandle<io::Result<u64>>> {
    let cut = wal.generation - 1;
    let floor = shared.published.read().segments.genesis_floor();
    let slots = wal.dirty.drain().map(|id| {
        let slot = shared.published.read().segments.slot(id).cloned();
        (id, slot)
    }).collect();
    let (advance_generation, advances) = {
        let mut published = shared.published.write();
        (published.advances.generation(), published.advances.snapshot_dirty())
    };
    let image = Checkpoint { cut, floor, slots, advance_generation, advances };
    let dir = wal.dir.clone();
    let previous = wal.checkpointed;
    #[cfg(test)]
    let before_checkpoint = shared.hooks.before_checkpoint.clone();
    thread::Builder::new().name("keeper-checkpoint".into()).spawn(move || {
        #[cfg(test)]
        if let Some(before_checkpoint) = before_checkpoint {
            before_checkpoint()?;
        }
        image.save(&dir)?;
        remove_covered(&dir, previous, cut)?;
        Ok(cut)
    })
}

fn finished(job: JoinHandle<io::Result<u64>>) -> io::Result<u64> {
    job.join().map_err(|_| io::Error::other("keeper checkpoint worker panicked"))?
}

pub(super) fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}
