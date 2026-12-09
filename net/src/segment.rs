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
use logkeeper_contract::{BoxFuture, Caller, KeeperId};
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
/// under feature `tls`) calls. `step` and `hold` may block: they decide and
/// persist the request before the reply goes out.
pub trait SegmentService: Send + Sync + 'static {
    /// Decide `request` now, without waiting.
    fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply>;

    /// Decide a request the keeper may hold ([`SegRequest::hold_bound`]):
    /// its answer, or a wake-up after which the connection decides it again
    /// with `hold`, until the bound runs out and `step` decides it without
    /// waiting. The wake-up must not poll: the service completes it on the
    /// event that may change the answer. A service that holds nothing
    /// answers with `step`.
    fn hold(&self, caller: &Caller, request: SegRequest) -> io::Result<Hold> {
        self.step(caller, request).map(Hold::Answer)
    }
}

/// A held request decided now ([`SegmentService::hold`]).
pub enum Hold {
    Answer(SegReply),
    /// Completes when the answer may have changed. Dropping it cancels the
    /// hold and releases what the service keeps for it.
    Wait(BoxFuture<'static, ()>),
}

/// One segment-wire request: decided by the service, persisted, then
/// answered. Without a service, or on a malformed body, `Refused`. A failed
/// step answers nothing. A held request ([`SegRequest::hold_bound`]) is
/// answered by [`answer_held`].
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
    let reply = if request.hold_bound().is_some() {
        answer_held(service, caller, request).await
    } else {
        decide(move || service.step(&caller, request)).await
    };
    match reply {
        Ok(reply) => Ok(Reply::Segment {
            body: wire::encode_reply(&reply).into(),
        }),
        Err(error) => Err(TransportError::Protocol(error.to_string())),
    }
}

/// Answer a held request: hold it until the service's wake-up and decide
/// it again, at most until its bound runs out, then decide it without
/// waiting. Nothing polls: between decisions the call only awaits the
/// wake-up or the deadline. Dropping the returned future (a cancelled
/// stream, a closed connection, a stopping keeper) drops the wake-up.
pub(crate) async fn answer_held(
    service: Arc<dyn SegmentService>,
    caller: Caller,
    request: SegRequest,
) -> io::Result<SegReply> {
    let bound = request.hold_bound().unwrap_or_default();
    let deadline = tokio::time::Instant::now() + bound;
    loop {
        let (held, by, asked) = (Arc::clone(&service), caller.clone(), request.clone());
        match decide(move || held.hold(&by, asked)).await? {
            Hold::Answer(reply) => return Ok(reply),
            Hold::Wait(wake) => {
                if tokio::time::timeout_at(deadline, wake).await.is_err() {
                    return decide(move || service.step(&caller, request)).await;
                }
            }
        }
    }
}

/// Run one blocking decision off the runtime's workers.
async fn decide<T: Send + 'static>(decision: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(decision).await.map_err(io::Error::other)?
}

pub(crate) fn decode_segment(body: &[u8]) -> Result<SegRequest, SegRefusal> {
    wire::decode_request(body).ok_or(SegRefusal::Malformed)
}
