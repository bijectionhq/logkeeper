use std::{io, sync::Arc};

use logkeeper_contract::Caller;
use logkeeper_keeper::{Held, SegmentStore};
use logkeeper_net::{Hold, SegmentService};
use logkeeper_proto::{OwnerMutation, OwnerReply, OwnerRequest, SegReply, SegRequest};

use crate::forwarding::PoolDemand;

/// A keeper's store as the connection's [`SegmentService`]: it decides each
/// segment-wire request with the store, which persists it before the reply.
#[derive(Clone)]
pub(crate) struct KeeperService {
    pub(crate) store: Arc<SegmentStore>,
    pub(crate) demand: Option<Arc<PoolDemand>>,
}

impl KeeperService {
    fn observe_reader(demand: &PoolDemand, caller: &Caller, request: &SegRequest) {
        let SegRequest::Owner(request) = request else {
            return;
        };
        let scope = match request {
            OwnerRequest::Routes { scope, .. } => scope,
            OwnerRequest::Read { stream, .. }
            | OwnerRequest::Tail { stream, .. }
            | OwnerRequest::Replay { stream, .. } => &stream.scope,
            OwnerRequest::ReplayCursor { cursor } => &cursor.stream.scope,
            OwnerRequest::Apply { .. } => return,
        };
        if &caller.scope == scope {
            demand.request(scope);
        }
    }
}

impl SegmentService for KeeperService {
    fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let Some(demand) = &self.demand else {
            return self.store.step(caller, request);
        };
        Self::observe_reader(demand, caller, &request);

        // Only durable source observations count as peer demand. Background
        // watermarks and handoff requests cannot keep a pool alive by themselves.
        let forwarded = match &request {
            SegRequest::Owner(OwnerRequest::Apply {
                stream,
                mutation: OwnerMutation::Forward(_),
                ..
            }) => Some(stream.scope.clone()),
            _ => None,
        };
        let reply = self.store.step(caller, request)?;
        if let (Some(scope), SegReply::Owner(OwnerReply::Applied { .. })) = (forwarded, &reply) {
            demand.request(&scope);
        }
        Ok(reply)
    }

    /// A held advance-position read waits on the store's own wake-up: the
    /// owner journal append that passes its cursor.
    fn hold(&self, caller: &Caller, request: SegRequest) -> io::Result<Hold> {
        if let Some(demand) = &self.demand {
            Self::observe_reader(demand, caller, &request);
        }
        Ok(match self.store.hold(caller, request)? {
            Held::Answer(reply) => Hold::Answer(reply),
            Held::Wait(wake) => Hold::Wait(Box::pin(wake)),
        })
    }
}
