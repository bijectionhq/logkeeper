//! The segment wire over the keeper wire: a [`SegRequest`] travels as a
//! `Request::Segment` in [`wire`] bytes and comes back as a [`SegReply`].
//!
//! - Client side: [`call`] sends one request over any [`Transport`]. The
//!   Log's `KeeperPort` adapter (`logkeeper::TransportPort`) wraps it.
//! - Server side: [`answer_segment`] decodes a body, has a
//!   [`SegmentService`] decide it, and encodes the reply. The keeper
//!   implements the service; this crate never links it.

use std::io;
use std::sync::Arc;

use bytes::Bytes;
use logkeeper_contract::Caller;
use logkeeper_contract::KeeperId;
use logkeeper_proto::kwire::{Reply, Request};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, wire};

use crate::client::{Transport, TransportError};

/// Send one segment-wire request to `keeper` and decode its answer. A reply
/// that does not decode is `TransportError::Protocol`.
pub async fn call(
    transport: &dyn Transport,
    keeper: KeeperId,
    request: &SegRequest,
) -> Result<SegReply, TransportError> {
    let body = wire::encode_request(request).into();
    let Reply::Segment { body } = transport.call(keeper, Request::Segment { body }).await?;
    wire::decode_reply(&body)
        .ok_or_else(|| TransportError::Protocol("malformed segment reply".into()))
}

/// What a keeper does with one decoded segment-wire request: the hook the
/// keeper connection ([`answer_segment`], and `transport::serve_connection`
/// under feature `tls`) calls. `step` may block: it decides and persists the
/// request before the reply goes out.
pub trait SegmentService: Send + Sync + 'static {
    fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply>;
}

/// One segment-wire request: decided by the service, persisted, then
/// answered. Without a service, or on a malformed body, `Refused`. A failed
/// step answers nothing.
pub async fn answer_segment(
    service: Option<Arc<dyn SegmentService>>,
    caller: &Caller,
    body: Bytes,
) -> Result<Reply, TransportError> {
    let refused = |refusal| Reply::Segment {
        body: wire::encode_reply(&SegReply::Refused(refusal)).into(),
    };
    let Some(service) = service else {
        return Ok(refused(SegRefusal::NotFound));
    };
    let request = match decode_segment(&body) {
        Ok(request) => request,
        Err(refusal) => return Ok(refused(refusal)),
    };
    let caller = caller.clone();
    match tokio::task::spawn_blocking(move || service.step(&caller, request)).await {
        Ok(Ok(reply)) => Ok(Reply::Segment {
            body: wire::encode_reply(&reply).into(),
        }),
        Ok(Err(error)) => Err(TransportError::Protocol(error.to_string())),
        Err(error) => Err(TransportError::Protocol(error.to_string())),
    }
}

pub(crate) fn decode_segment(body: &[u8]) -> Result<SegRequest, SegRefusal> {
    wire::decode_request(body).ok_or(SegRefusal::Malformed)
}
