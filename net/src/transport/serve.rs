//! Serving the keeper wire on authenticated connections.

use std::{future::poll_fn, io, pin::pin, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use h2::{Reason, RecvStream, server::SendResponse};
use http::{Method, Request, Response, header::CONTENT_LENGTH};
use logkeeper_contract::{Caller, CellId};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, wire};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, rustls::RootCertStore};
use webpki::KeyUsage;

use super::budget::TransportBudget;
use super::peer::{PeerExpiry, peer_expired};
use crate::certificate::caller;
use crate::kwire::{ALPN, HEADER_LIMIT, SEGMENT_PATH, body_len, receive_body, send_body};
use crate::lifetime::wall_ms;
use crate::segment::{SegmentService, answer_held, decode_segment};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const STREAM_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Most reads one connection may have held at once
/// ([`SegRequest::hold_bound`]). A held read beyond it is answered at once
/// with the busy refusal (`SegRefusal::Busy`), never queued. The
/// keeper also caps held reads across its connections.
pub(super) const HELD_PER_CONNECTION: usize = 256;

/// A keeper's TLS server configuration, with the trust anchors its client
/// verifier checks peers against: [`serve_connection`] derives from them how
/// long each peer stays authenticated (SPEC §7.4). Built by
/// [`NodeIdentity::acceptor`](crate::NodeIdentity::acceptor) and
/// [`ReloadingIdentity::acceptor`](crate::ReloadingIdentity::acceptor).
#[derive(Clone)]
pub struct KeeperAcceptor {
    pub(super) tls: TlsAcceptor,
    pub(super) roots: Arc<RootCertStore>,
}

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
///
/// The connection lives as long as its peer is authenticated: at the end of
/// the peer's verified certificate path (SPEC §7.4) it decides nothing more,
/// answers what it had not decided, closes, and returns the
/// `PermissionDenied` error that says so.
pub async fn serve_connection(
    socket: TcpStream,
    acceptor: KeeperAcceptor,
    cell: &CellId,
    service: Arc<dyn SegmentService>,
    budget: &TransportBudget,
) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let channel = timeout(HANDSHAKE_TIMEOUT, acceptor.tls.accept(socket)).await??;
    let (_, session) = channel.get_ref();
    if session.alpn_protocol() != Some(ALPN) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "kernel wire requires ALPN logkeeper/kernel/3",
        ));
    }
    let chain = session
        .peer_certificates()
        .filter(|chain| !chain.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "no peer certificate"))?;
    let caller = caller(&chain[0])?;
    admit(cell, &caller)?;
    let peer = PeerExpiry::verified(&acceptor.roots, chain, KeyUsage::client_auth(), wall_ms())?;
    serve_streams(
        channel,
        caller,
        peer,
        service,
        budget,
        IDLE_TIMEOUT,
        HELD_PER_CONNECTION,
    )
    .await
}

/// Serve the streams of a connection whose peer is authenticated until
/// `peer`. At that point the connection:
///
/// - sends GOAWAY, so the peer opens no new stream on it;
/// - answers every stream it has not decided, held reads included, with the
///   definite refusal `SegRefusal::PeerExpired`: nothing was done;
/// - delivers the replies of decisions already running: they were taken
///   while the peer was authenticated, and dropping them would leave their
///   outcome unknown;
/// - closes once those are delivered, and at the latest after one stream
///   timeout and the close grace.
#[allow(clippy::too_many_arguments)]
async fn serve_streams<T: AsyncRead + AsyncWrite + Unpin>(
    channel: T,
    caller: Caller,
    peer: PeerExpiry,
    service: Arc<dyn SegmentService>,
    budget: &TransportBudget,
    idle_timeout: Duration,
    held_limit: usize,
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
    let held = Arc::new(Semaphore::new(held_limit));
    let mut idle = pin!(sleep(idle_timeout));
    let (expire, expired) = watch::channel(false);
    let mut expiry = pin!(peer.expired());
    let mut drain = pin!(sleep(Duration::ZERO));
    let mut ended = false;
    loop {
        tokio::select! {
            incoming = connection.accept() => {
                let Some(incoming) = incoming else {
                    return if ended { Err(peer_expired()) } else { Ok(()) };
                };
                let (request, mut response) = match incoming {
                    Ok(incoming) => incoming,
                    Err(_) if ended => return Err(peer_expired()),
                    Err(error) => return Err(io::Error::other(error)),
                };
                match admit_stream(&request, budget) {
                    Ok((len, permit)) => active.push(serve_stream(
                        request.into_body(), response, len, permit,
                        caller.clone(), Arc::clone(&service), budget.clone(), Arc::clone(&held),
                        expired.clone(),
                    )),
                    Err(reason) => {
                        eprintln!("logkeeper keeper: rejected stream: {reason:?}");
                        response.send_reset(reason);
                    }
                }
                idle.as_mut().reset(Instant::now() + idle_timeout);
            }
            Some(()) = active.next(), if !active.is_empty() => {
                idle.as_mut().reset(Instant::now() + idle_timeout);
            }
            () = &mut idle, if active.is_empty() && !ended => {
                connection.graceful_shutdown();
                let _ = timeout(HANDSHAKE_TIMEOUT, poll_fn(|cx| connection.poll_closed(cx))).await;
                return Ok(());
            }
            () = &mut expiry, if !ended => {
                // SPEC §7.4: the peer is no longer authenticated.
                ended = true;
                expire.send_replace(true);
                connection.graceful_shutdown();
                drain.as_mut().reset(Instant::now() + STREAM_TIMEOUT + HANDSHAKE_TIMEOUT);
            }
            () = &mut drain, if ended => return Err(peer_expired()),
        }
    }
}

fn admit_stream(
    request: &Request<RecvStream>,
    budget: &TransportBudget,
) -> Result<(usize, OwnedSemaphorePermit), Reason> {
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

/// A stream's request after its blocking decision: answered, or held.
enum Decided {
    Reply(Bytes),
    Held(SegRequest),
}

fn charged(reply: &SegReply, budget: &TransportBudget) -> Result<Bytes, Reason> {
    let (bytes, permit) = wire::encode_reply_reserved(reply, |len| {
        u32::try_from(len).ok()?;
        budget.reply(len)
    })
    .ok_or(Reason::ENHANCE_YOUR_CALM)?;
    Ok(Bytes::from_owner(ChargedReply {
        bytes,
        _permit: permit,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn serve_stream(
    request: RecvStream,
    mut response: SendResponse<Bytes>,
    len: usize,
    permit: OwnedSemaphorePermit,
    caller: Caller,
    service: Arc<dyn SegmentService>,
    budget: TransportBudget,
    held: Arc<Semaphore>,
    mut expired: watch::Receiver<bool>,
) {
    let exchange = async {
        let body = receive_body(request, len)
            .await
            .map_err(|_| Reason::PROTOCOL_ERROR)?;
        let ended = *expired.borrow();
        if ended {
            // The peer's certificate expired (SPEC §7.4): decide nothing more.
            drop(permit);
            let reply = charged(&SegReply::Refused(SegRefusal::PeerExpired), &budget)?;
            return respond(&mut response, reply).await;
        }
        let (decider, by, charge) = (Arc::clone(&service), caller.clone(), budget.clone());
        let decided = tokio::task::spawn_blocking(move || {
            // Blocking decisions can outlive a disconnected or timed-out stream.
            let _permit = permit;
            let reply = match decode_segment(&body) {
                // The request is decoded: a held read keeps no body bytes.
                Ok(request) if request.hold_bound().is_some() => return Ok(Decided::Held(request)),
                Ok(request) => decider.step(&by, request).map_err(|error| {
                    eprintln!("logkeeper keeper: store decision failed: {error}");
                    Reason::INTERNAL_ERROR
                })?,
                Err(refusal) => SegReply::Refused(refusal),
            };
            Ok::<_, Reason>(Decided::Reply(charged(&reply, &charge)?))
        })
        .await
        .map_err(|error| {
            eprintln!("logkeeper keeper: store decision task failed: {error}");
            Reason::INTERNAL_ERROR
        })??;
        let reply = match decided {
            Decided::Reply(reply) => reply,
            Decided::Held(request) => {
                let reply = match Arc::clone(&held).try_acquire_owned() {
                    Ok(_slot) => tokio::select! {
                        reply = answer_held(service, caller, request) => reply.map_err(|error| {
                            eprintln!("logkeeper keeper: held read failed: {error}");
                            Reason::INTERNAL_ERROR
                        })?,
                        // The caller cancelled: dropping the hold withdraws its waiter.
                        _ = poll_fn(|context| response.poll_reset(context)) => return Err(Reason::CANCEL),
                        // The peer's certificate expired (SPEC §7.4): the hold is withdrawn.
                        () = async { let _ = expired.wait_for(|expired| *expired).await; } => {
                            SegReply::Refused(SegRefusal::PeerExpired)
                        }
                    },
                    Err(_) => SegReply::Refused(SegRefusal::Busy),
                };
                charged(&reply, &budget)?
            }
        };
        respond(&mut response, reply).await
    };
    match timeout(STREAM_TIMEOUT, exchange).await {
        Ok(Ok(())) => {}
        Ok(Err(reason)) => {
            if reason != Reason::CANCEL && reason != Reason::INTERNAL_ERROR {
                eprintln!("logkeeper keeper: stream reset: {reason:?}");
            }
            response.send_reset(reason);
        }
        Err(_) => {
            eprintln!("logkeeper keeper: stream deadline elapsed");
            response.send_reset(Reason::CANCEL);
        }
    }
}

async fn respond(response: &mut SendResponse<Bytes>, reply: Bytes) -> Result<(), Reason> {
    let head = Response::builder()
        .header(CONTENT_LENGTH, reply.len() as u32)
        .body(())
        .expect("static keeper response headers");
    let mut send = response
        .send_response(head, false)
        .map_err(|_| Reason::CANCEL)?;
    send_body(&mut send, reply)
        .await
        .map_err(|_| Reason::CANCEL)
}

#[cfg(test)]
mod tests;
