//! Serving the keeper wire on authenticated connections.

use std::{io, sync::Arc, time::Duration};

use futures::{StreamExt, stream::FuturesOrdered};
use logkeeper_contract::{Caller, CellId};
use logkeeper_proto::kwire::{ALPN, Request};
use tokio::{net::TcpStream, sync::mpsc, time::timeout};
use tokio_rustls::TlsAcceptor;

use crate::certificate::caller;
use crate::kwire::{read_request, write_reply};
use crate::segment::{SegmentService, answer_segment};

const FRAME_TIMEOUT: Duration = Duration::from_secs(60);
/// Requests one connection decides concurrently, answered in order.
const SERVER_PIPELINE: usize = 64;

/// The connection-level gate (IDEAL L7): every segment-wire request is a
/// writer's or reader's, allowed to a caller of the keeper's own cell; the
/// segment's pool then decides each request (`keeper::in_scope`). The keeper
/// has no keeper-only and no admin requests, so no pool (not `keepers`, not
/// `control`) is granted anything more.
fn admit(cell: &CellId, caller: &Caller) -> io::Result<()> {
    if caller.scope.cell != *cell {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the peer certificate names another cell",
        ));
    }
    Ok(())
}

/// One authenticated connection: derive the caller once, refuse it unless
/// it is of this keeper's `cell`, then decide its segment requests
/// concurrently and answer them in order. Any other request closes the
/// connection.
///
/// The keeper's accept loop calls it once per accepted socket, with the
/// acceptor of its current identity (`ReloadingIdentity::acceptor`) and its
/// segment store as the `service`.
pub async fn serve_connection(
    socket: TcpStream,
    acceptor: TlsAcceptor,
    cell: &CellId,
    service: Arc<dyn SegmentService>,
) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let channel = timeout(FRAME_TIMEOUT, acceptor.accept(socket)).await??;
    let (_, session) = channel.get_ref();
    if session.alpn_protocol() != Some(ALPN) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "kernel wire requires ALPN logkeeper/kernel/2",
        ));
    }
    let leaf = session
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "no peer certificate"))?;
    let caller = caller(leaf)?;
    admit(cell, &caller)?;
    let (mut read, mut write) = tokio::io::split(channel);
    let (queue, mut requests) = mpsc::channel(SERVER_PIPELINE);
    let receive = async {
        loop {
            // An idle connection may stay open; a stalled frame may not.
            let request = read_request(&mut read).await?;
            if queue.send(request).await.is_err() {
                return Ok::<_, io::Error>(());
            }
        }
    };
    let send = async {
        let mut running = FuturesOrdered::new();
        let mut open = true;
        loop {
            tokio::select! {
                request = requests.recv(), if open && running.len() < SERVER_PIPELINE => match request {
                    Some(Request::Segment { body }) => {
                        let caller = caller.clone();
                        let service = Arc::clone(&service);
                        running.push_back(async move {
                            answer_segment(Some(service), &caller, body).await
                        });
                    }
                    None => open = false,
                },
                Some(reply) = running.next(), if !running.is_empty() => {
                    let reply = reply.map_err(|error| io::Error::other(format!("{error:?}")))?;
                    timeout(FRAME_TIMEOUT, write_reply(&mut write, &reply)).await??;
                }
                else => return Ok::<_, io::Error>(()),
            }
        }
    };
    tokio::try_join!(receive, send)?;
    Ok(())
}
