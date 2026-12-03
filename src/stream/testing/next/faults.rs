//! Route and latency faults around real kernel RPCs.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use journal_contract::{BoxFuture, Lsn, StreamId};
use journal_history::{KeeperId, kernel::IdentityId};
use parking_lot::Mutex;

use crate::stream::kwire::{Reply, Request, Transport, TransportError};

#[derive(Default)]
pub(super) struct Faults {
    routes: Mutex<Routes>,
    suppressed_stores: Mutex<HashMap<StreamId, Option<Lsn>>>,
}

#[derive(Default)]
struct Routes {
    partitions: HashSet<(IdentityId, KeeperId)>,
    slow: HashMap<KeeperId, Duration>,
}

impl Faults {
    pub(super) fn partition(&self, identity: IdentityId, keeper: KeeperId) {
        self.routes.lock().partitions.insert((identity, keeper));
    }

    pub(super) fn slow(&self, keeper: KeeperId, delay: Duration) {
        self.routes.lock().slow.insert(keeper, delay);
    }

    pub(super) fn heal(&self) {
        *self.routes.lock() = Routes::default();
        self.suppressed_stores.lock().clear();
    }

    pub(super) fn suppress_store(&self, stream: StreamId) {
        self.suppressed_stores.lock().entry(stream).or_default();
    }

    pub(super) fn allow_store(&self, stream: StreamId, head: Lsn) -> bool {
        let mut stores = self.suppressed_stores.lock();
        let Some(suppressed) = stores.get_mut(&stream) else {
            return true;
        };
        *suppressed = (*suppressed).max(Some(head));
        false
    }

    pub(super) fn suppressed_through(&self, stream: StreamId) -> Option<Lsn> {
        self.suppressed_stores
            .lock()
            .get(&stream)
            .copied()
            .flatten()
    }

    fn reachable(&self, identity: IdentityId, keeper: KeeperId) -> Result<(), TransportError> {
        if self.routes.lock().partitions.contains(&(identity, keeper)) {
            return Err(TransportError::Unreachable);
        }
        Ok(())
    }
}

pub(super) struct Faulty {
    pub(super) transport: Arc<dyn Transport>,
    pub(super) faults: Arc<Faults>,
}

impl Transport for Faulty {
    fn identity_id(&self) -> IdentityId {
        self.transport.identity_id()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let identity = self.identity_id();
            self.faults.reachable(identity, keeper)?;

            let delay = self.faults.routes.lock().slow.get(&keeper).copied();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
                self.faults.reachable(identity, keeper)?;
            }

            let reply = self.transport.call(keeper, request).await;
            self.faults.reachable(identity, keeper)?;
            reply
        })
    }
}
