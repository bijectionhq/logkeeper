//! Serving the keeper wire on authenticated connections.

use std::{future::poll_fn, io, pin::pin, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use h2::{Reason, RecvStream, server::SendResponse};
use http::{Method, Request, Response, header::CONTENT_LENGTH};
use logkeeper_contract::{Caller, CellId};
use logkeeper_proto::{SegReply, kwire::ALPN, wire};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::OwnedSemaphorePermit,
    time::{Instant, sleep, timeout},
};
use tokio_rustls::TlsAcceptor;

use super::budget::{Budget, transport_budget};
use crate::certificate::caller;
use crate::kwire::{HEADER_LIMIT, SEGMENT_PATH, body_len, receive_body, send_body};
use crate::segment::{SegmentService, decode_segment};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// The connection-level gate (IDEAL L7). Segment authorization still
/// follows from the segment's pool and the authenticated caller.
fn admit(cell: &CellId, caller: &Caller) -> io::Result<()> {
    if caller.scope.cell != *cell {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the peer certificate names another cell",
        ));
    }
    Ok(())
}

/// Serve segment calls on independent streams of an authenticated
/// connection. Every stream uses the caller derived from the same
/// certificate and competes for the keeper process's shared byte budget.
pub async fn serve_connection(
    socket: TcpStream,
    acceptor: TlsAcceptor,
    cell: &CellId,
    service: Arc<dyn SegmentService>,
) -> io::Result<()> {
    let budget = transport_budget()?;
    socket.set_nodelay(true)?;
    let channel = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(socket)).await??;
    let (_, session) = channel.get_ref();
    if session.alpn_protocol() != Some(ALPN) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "kernel wire requires ALPN logkeeper/kernel/3",
        ));
    }
    let leaf = session
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "no peer certificate"))?;
    let caller = caller(leaf)?;
    admit(cell, &caller)?;
    serve_streams(channel, caller, service, budget, IDLE_TIMEOUT).await
}

async fn serve_streams<T: AsyncRead + AsyncWrite + Unpin>(
    channel: T,
    caller: Caller,
    service: Arc<dyn SegmentService>,
    budget: &Budget,
    idle_timeout: Duration,
) -> io::Result<()> {
    let mut connection = timeout(
        HANDSHAKE_TIMEOUT,
        h2::server::Builder::new()
            .max_header_list_size(HEADER_LIMIT)
            .handshake::<_, Bytes>(channel),
    )
    .await?
    .map_err(io::Error::other)?;
    let mut active = FuturesUnordered::new();
    let mut idle = pin!(sleep(idle_timeout));
    loop {
        tokio::select! {
            incoming = connection.accept() => {
                let Some(incoming) = incoming else { return Ok(()) };
                let (request, mut response) = incoming.map_err(io::Error::other)?;
                match admit_stream(&request, budget) {
                    Ok((len, permit)) => active.push(serve_stream(
                        request.into_body(), response, len, permit,
                        caller.clone(), Arc::clone(&service), budget.clone(),
                    )),
                    Err(reason) => response.send_reset(reason),
                }
                idle.as_mut().reset(Instant::now() + idle_timeout);
            }
            Some(()) = active.next(), if !active.is_empty() => {
                idle.as_mut().reset(Instant::now() + idle_timeout);
            }
            () = &mut idle, if active.is_empty() => {
                connection.graceful_shutdown();
                let _ = timeout(HANDSHAKE_TIMEOUT, poll_fn(|cx| connection.poll_closed(cx))).await;
                return Ok(());
            }
        }
    }
}

fn admit_stream(request: &Request<RecvStream>, budget: &Budget) -> Result<(usize, OwnedSemaphorePermit), Reason> {
    if request.method() != Method::POST
        || request.uri().path() != SEGMENT_PATH
        || request.uri().query().is_some()
    {
        return Err(Reason::PROTOCOL_ERROR);
    }
    let len = body_len(request.headers()).map_err(|_| Reason::PROTOCOL_ERROR)?;
    let permit = budget.request(len).ok_or(Reason::REFUSED_STREAM)?;
    Ok((len, permit))
}

struct ChargedReply {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for ChargedReply {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

async fn serve_stream(
    request: RecvStream,
    mut response: SendResponse<Bytes>,
    len: usize,
    permit: OwnedSemaphorePermit,
    caller: Caller,
    service: Arc<dyn SegmentService>,
    budget: Budget,
) {
    let exchange = async {
        let body = receive_body(request, len).await.map_err(|_| Reason::PROTOCOL_ERROR)?;
        let reply = tokio::task::spawn_blocking(move || {
            // Blocking decisions can outlive a disconnected or timed-out stream.
            let _permit = permit;
            let reply = match decode_segment(&body) {
                Ok(request) => service.step(&caller, request).map_err(|_| Reason::INTERNAL_ERROR)?,
                Err(refusal) => SegReply::Refused(refusal),
            };
            let (bytes, permit) = wire::encode_reply_reserved(&reply, |len| {
                u32::try_from(len).ok()?;
                budget.reply(len)
            }).ok_or(Reason::ENHANCE_YOUR_CALM)?;
            Ok::<_, Reason>(Bytes::from_owner(ChargedReply { bytes, _permit: permit }))
        })
        .await
        .map_err(|_| Reason::INTERNAL_ERROR)??;
        let head = Response::builder()
            .header(CONTENT_LENGTH, reply.len() as u32)
            .body(())
            .expect("static keeper response headers");
        let mut send = response.send_response(head, false).map_err(|_| Reason::CANCEL)?;
        send_body(&mut send, reply).await.map_err(|_| Reason::CANCEL)
    };
    match timeout(STREAM_TIMEOUT, exchange).await {
        Ok(Ok(())) => {}
        Ok(Err(reason)) => response.send_reset(reason),
        Err(_) => response.send_reset(Reason::CANCEL),
    }
}

#[cfg(test)]
mod tests;
