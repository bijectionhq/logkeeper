use std::{io, sync::Arc};

use logkeeper_contract::Caller;
use logkeeper_keeper::SegmentStore;
use logkeeper_net::SegmentService;
use logkeeper_proto::{SegReply, SegRequest};

/// A keeper's store as the connection's [`SegmentService`]: it decides each
/// segment-wire request with the store, which persists it before the reply.
#[derive(Clone)]
pub(crate) struct KeeperService(pub(crate) Arc<SegmentStore>);

impl SegmentService for KeeperService {
    fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        self.0.step(caller, request)
    }
}
