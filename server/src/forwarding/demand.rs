//! Coalesce source and client wakeups at the configured pool boundary.

use std::{
    collections::{BTreeSet, HashMap},
    io,
    sync::{Arc, Mutex},
};

use logkeeper_contract::{CellId, PoolId, Scope};
use logkeeper_keeper::OwnerFeedDemand;
use tokio::{sync::Notify, time::Instant};

use super::pacing::HANDOFF_GRACE;
use crate::config::AdvanceDirectoryConfig;

/// A configured pool wakes on durable source work or authenticated discovery.
pub(crate) struct PoolDemand {
    cell: CellId,
    allowed: BTreeSet<PoolId>,
    work: Mutex<Demand>,
    ready: Notify,
}

#[derive(Default)]
struct Demand {
    active: BTreeSet<PoolId>,
    pending: HashMap<PoolId, bool>,
    last_request: HashMap<PoolId, Instant>,
}

impl PoolDemand {
    pub(crate) fn new(config: &AdvanceDirectoryConfig, cell: &CellId) -> io::Result<Arc<Self>> {
        let allowed: BTreeSet<_> = config.pools.iter().cloned().collect();
        if allowed.is_empty() || allowed.iter().any(PoolId::is_reserved) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "advance_directory requires application pools",
            ));
        }
        Ok(Arc::new(Self {
            cell: cell.clone(),
            allowed,
            work: Mutex::default(),
            ready: Notify::new(),
        }))
    }

    pub(crate) fn observe(&self, signal: OwnerFeedDemand<'_>) {
        match signal {
            OwnerFeedDemand::Admitted { scope, .. } => self.note(scope),
            OwnerFeedDemand::FirstDiscovery { scope, .. } => self.wake(scope, false),
        }
    }

    pub(crate) fn note(&self, scope: &Scope) {
        self.wake(scope, true);
    }

    fn wake(&self, scope: &Scope, refresh: bool) {
        if scope.cell != self.cell || !self.allowed.contains(&scope.pool) {
            return;
        }
        let mut work = self.work.lock().expect("pool demand");
        // Discovery sets a deadline once. Only admitted or durable source
        // work can extend the deadline while this follower is active.
        let last = work.last_request.entry(scope.pool.clone());
        if refresh {
            last.insert_entry(Instant::now());
        } else {
            last.or_insert_with(Instant::now);
        }
        if work.active.insert(scope.pool.clone()) {
            work.pending.insert(scope.pool.clone(), false);
            self.ready.notify_one();
        }
    }

    pub(crate) fn configured(&self) -> impl Iterator<Item = &PoolId> {
        self.allowed.iter()
    }

    pub(crate) fn cell(&self) -> &CellId {
        &self.cell
    }

    pub(crate) fn recover(&self, pool: PoolId) {
        let mut work = self.work.lock().expect("pool demand");
        if work.active.insert(pool.clone()) {
            work.pending.insert(pool, true);
            self.ready.notify_one();
        }
    }

    pub(crate) async fn changed(&self) {
        self.ready.notified().await;
    }

    pub(crate) fn take(&self) -> HashMap<PoolId, bool> {
        std::mem::take(&mut self.work.lock().expect("pool demand").pending)
    }

    pub(crate) fn until(&self, pool: &PoolId) -> Option<Instant> {
        self.work
            .lock()
            .expect("pool demand")
            .last_request
            .get(pool)
            .map(|last| *last + HANDOFF_GRACE)
    }

    pub(crate) fn recent(&self, pool: &PoolId) -> bool {
        self.until(pool).is_some_and(|until| Instant::now() < until)
    }

    pub(crate) fn retire(&self, pool: &PoolId, remove_routes: impl FnOnce()) -> bool {
        let mut work = self.work.lock().expect("pool demand");
        if work
            .last_request
            .get(pool)
            .is_some_and(|last| last.elapsed() < HANDOFF_GRACE)
        {
            return false;
        }
        // Enqueue route removal before a concurrent request can start a
        // new follower and publish its routes.
        remove_routes();
        work.last_request.remove(pool);
        work.active.remove(pool);
        true
    }
}
