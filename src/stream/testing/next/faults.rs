//! Route and latency faults around real kernel RPCs.

use std::{
    collections::{HashMap, HashSet},
    mem::discriminant,
    sync::Arc,
    time::Duration,
};

use journal_contract::{BoxFuture, Lsn, StreamId};
use journal_history::{KeeperId, kernel::IdentityId};
use parking_lot::Mutex;

use crate::stream::{
    keeper::kernel::KRequest,
    kwire::{Reply, Request, Transport, TransportError},
    testing::dst::{Effect, Io, Owner},
};

#[derive(Default)]
pub(super) struct Faults {
    routes: Mutex<Routes>,
    packets: Mutex<HashMap<String, u64>>,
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

    fn endpoint(&self, principal: &str, keeper: KeeperId, request: &Request) -> String {
        let kind = discriminant(request);
        let operation = match request {
            Request::Kernel { stream, kernel, .. } => {
                let ballot = match kernel {
                    KRequest::Promise { b, .. }
                    | KRequest::Accept { b, .. }
                    | KRequest::Fetch { b, .. }
                    | KRequest::Trim { b, .. }
                    | KRequest::Discard { b } => Some(*b),
                    KRequest::Observe { b, .. } => *b,
                    KRequest::Join { .. } => None,
                };
                format!(
                    "{:032x}/{:?}/{:?}",
                    stream.0,
                    discriminant(kernel),
                    ballot.map(|b| (b.epoch, b.proposal))
                )
            }
            Request::Read { stream, .. }
            | Request::Chain { stream, .. }
            | Request::Leaves { stream, .. }
            | Request::Path { stream, .. } => format!("{:032x}", stream.0),
            _ => String::new(),
        };
        let route = format!("{:032x}/{principal}/{kind:?}/{operation}", keeper.0);
        let mut packets = self.packets.lock();
        let sequence = packets.entry(route.clone()).or_default();
        let endpoint = format!("{route}/{sequence}");
        *sequence += 1;
        endpoint
    }
}

pub(super) struct Faulty {
    pub(super) principal: String,
    pub(super) transport: Arc<dyn Transport>,
    pub(super) faults: Arc<Faults>,
    pub(super) scheduled: Option<Io>,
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
            let endpoint = self
                .scheduled
                .as_ref()
                .map(|_| self.faults.endpoint(&self.principal, keeper, &request));
            packet(&self.scheduled, endpoint.as_deref(), "packet.request").await?;
            self.faults.reachable(identity, keeper)?;

            let delay = self.faults.routes.lock().slow.get(&keeper).copied();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
                self.faults.reachable(identity, keeper)?;
            }

            let reply = self.transport.call(keeper, request).await;
            packet(&self.scheduled, endpoint.as_deref(), "packet.reply").await?;
            self.faults.reachable(identity, keeper)?;
            reply
        })
    }
}

async fn packet(
    scheduled: &Option<Io>,
    endpoint: Option<&str>,
    operation: &str,
) -> Result<(), TransportError> {
    if let (Some(io), Some(endpoint)) = (scheduled, endpoint) {
        io.complete(Effect::new(Owner::Logkeeper, endpoint, operation))
            .await
            .map_err(|_| TransportError::TimedOut)?;
    }
    Ok(())
}
