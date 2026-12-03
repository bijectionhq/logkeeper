//! The keeper's Prometheus exporter (section 12.3): a minimal HTTP/1.1
//! `GET /metrics` server and the text-format helpers. The kernel keeper and
//! the repairer render their own families through it.

use std::{fmt::Write as _, future::Future, io, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

/// One deadline for reading a scrape request and writing its answer.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_CONNECTIONS: usize = 8;
const HTTP_REQUEST_BYTES: usize = 8 * 1024;

pub(crate) fn family(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

pub(crate) fn render_destroyed_history_keys(out: &mut String, destroyed: usize) {
    gauge(
        out,
        "logkeeper_history_keys_destroyed",
        "Configured history key files whose retirement completed durably.",
        destroyed as u64,
    );
}

pub(crate) fn gauge(out: &mut String, name: &str, help: &str, value: u64) {
    family(out, name, "gauge", help);
    let _ = writeln!(out, "{name} {value}");
}

/// Serve `GET /metrics` over plain HTTP/1.1 on `listener` until `stop`, each
/// answer the text `render` produces. The repairer exports through it too.
pub(crate) async fn serve<F, Fut>(listener: TcpListener, stop: CancellationToken, render: F)
where
    F: Fn() -> Fut + Clone + Send + 'static,
    Fut: Future<Output = String> + Send,
{
    let mut scrapes = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = scrapes.join_next(), if !scrapes.is_empty() => {}
            accepted = listener.accept(), if scrapes.len() < HTTP_CONNECTIONS => {
                let Ok((socket, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let render = render.clone();
                scrapes.spawn(async move {
                    let _ = timeout(HTTP_TIMEOUT, scrape(socket, render)).await;
                });
            }
        }
    }
    scrapes.shutdown().await;
}

async fn scrape<F, Fut>(mut socket: TcpStream, render: F) -> io::Result<()>
where
    F: Fn() -> Fut,
    Fut: Future<Output = String>,
{
    let mut request = Vec::new();
    let mut chunk = [0; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = socket.read(&mut chunk).await?;
        if read == 0 || request.len() + read > HTTP_REQUEST_BYTES {
            return Ok(());
        }
        request.extend_from_slice(&chunk[..read]);
    }
    let line = String::from_utf8_lossy(&request);
    let mut parts = line.lines().next().unwrap_or_default().split_whitespace();
    let (method, target, version) = (parts.next(), parts.next(), parts.next());
    let valid = version.is_some_and(|v| v.starts_with("HTTP/1.")) && parts.next().is_none();
    let (status, body) = match (method, target) {
        (Some("GET" | "HEAD"), Some("/metrics")) if valid => {
            ("200 OK", render().await.into_bytes())
        }
        (Some(_), Some(_)) if valid => ("404 Not Found", b"not found\n".to_vec()),
        _ => ("400 Bad Request", b"bad request\n".to_vec()),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes()).await?;
    if method != Some("HEAD") {
        socket.write_all(&body).await?;
    }
    socket.shutdown().await
}

