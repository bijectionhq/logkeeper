//! Coalesce source and client wakeups at the configured pool boundary.

use std::{
    collections::{BTreeSet, HashMap},
    io,
    sync::{Arc, Mutex},
};

use logkeeper_contract::{CellId, PoolId, Scope};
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
    pending: BTreeSet<PoolId>,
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

    pub(crate) fn request(&self, scope: &Scope) {
        if scope.cell != self.cell || !self.allowed.contains(&scope.pool) {
            return;
        }
        let mut work = self.work.lock().expect("pool demand");
        work.last_request.insert(scope.pool.clone(), Instant::now());
        if work.active.insert(scope.pool.clone()) {
            work.pending.insert(scope.pool.clone());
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
        self.work.lock().expect("pool demand").active.insert(pool);
    }

    pub(crate) async fn changed(&self) {
        self.ready.notified().await;
    }

    pub(crate) fn take(&self) -> BTreeSet<PoolId> {
        std::mem::take(&mut self.work.lock().expect("pool demand").pending)
    }

    pub(crate) fn recent(&self, pool: &PoolId) -> bool {
        self.work
            .lock()
            .expect("pool demand")
            .last_request
            .get(pool)
            .is_some_and(|last| last.elapsed() < HANDOFF_GRACE)
    }

    pub(crate) fn retire(&self, pool: &PoolId) -> bool {
        let mut work = self.work.lock().expect("pool demand");
        if work
            .last_request
            .get(pool)
            .is_some_and(|last| last.elapsed() < HANDOFF_GRACE)
        {
            return false;
        }
        work.last_request.remove(pool);
        work.active.remove(pool);
        true
    }
}
