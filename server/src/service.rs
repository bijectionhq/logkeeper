use std::{io, sync::Arc};

use logkeeper_contract::Caller;
use logkeeper_keeper::{Held, SegmentStore};
use logkeeper_net::{Hold, SegmentService};
use logkeeper_proto::{OwnerRequest, SegReply, SegRequest};

use crate::forwarding::PoolDemand;

/// A keeper's store as the connection's [`SegmentService`]: it decides each
/// segment-wire request with the store, which persists it before the reply.
#[derive(Clone)]
pub(crate) struct KeeperService {
    pub(crate) store: Arc<SegmentStore>,
    pub(crate) demand: Option<Arc<PoolDemand>>,
}

impl SegmentService for KeeperService {
    fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        if let (Some(demand), SegRequest::Owner(OwnerRequest::Routes { scope, .. })) =
            (&self.demand, &request)
            && &caller.scope == scope
        {
            demand.request(scope);
        }
        self.store.step(caller, request)
    }

    /// A held advance-position read waits on the store's own wake-up: the
    /// owner journal append that passes its cursor.
    fn hold(&self, caller: &Caller, request: SegRequest) -> io::Result<Hold> {
        Ok(match self.store.hold(caller, request)? {
            Held::Answer(reply) => Hold::Answer(reply),
            Held::Wait(wake) => Hold::Wait(Box::pin(wake)),
        })
    }
}
