//! Segment bodies on HTTP/2 streams. TLS authenticates the connection and
//! checks integrity. Each stream carries exactly one request and response.

use std::{future::poll_fn, io};

use bytes::Bytes;
use h2::{RecvStream, SendStream};
use http::{HeaderMap, header::CONTENT_LENGTH};

pub(crate) const ALPN: &[u8] = b"logkeeper/kernel/3";

pub(crate) const SEGMENT_PATH: &str = "/segment";
pub(crate) const SEGMENT_URI: &str = "https://logkeeper/segment";
pub(crate) const HEADER_LIMIT: u32 = 4096;
const CHUNK_BYTES: usize = 16 * 1024;

pub(crate) fn body_len(headers: &HeaderMap) -> io::Result<usize> {
    let mut lengths = headers.get_all(CONTENT_LENGTH).iter();
    let len = lengths
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|_| lengths.next().is_none())
        .ok_or_else(|| invalid("a keeper stream needs one content-length"))?;
    Ok(len as usize)
}

pub(crate) async fn receive_body(mut stream: RecvStream, len: usize) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = stream.data().await {
        let chunk = chunk.map_err(io::Error::other)?;
        if chunk.len() > len - body.len() {
            return Err(invalid("keeper stream exceeded its content-length"));
        }
        if body.capacity() == 0 && !chunk.is_empty() {
            body.try_reserve_exact(len).map_err(io::Error::other)?;
        }
        body.extend_from_slice(&chunk);
        stream
            .flow_control()
            .release_capacity(chunk.len())
            .map_err(io::Error::other)?;
    }
    if body.len() != len || stream.trailers().await.map_err(io::Error::other)?.is_some() {
        return Err(invalid("incomplete keeper body or unexpected trailers"));
    }
    Ok(body)
}

/// Queue only flow-controlled DATA. Slices retain the original Bytes owner
/// through the last queued chunk, including any reservation it carries.
pub(crate) async fn send_body(
    stream: &mut SendStream<Bytes>,
    mut body: Bytes,
) -> Result<(), h2::Error> {
    while !body.is_empty() {
        stream.reserve_capacity(body.len().min(CHUNK_BYTES));
        let capacity = match poll_fn(|cx| stream.poll_capacity(cx)).await {
            Some(result) => result?,
            None => return Err(h2::Reason::CANCEL.into()),
        };
        let chunk = body.split_to(capacity.min(CHUNK_BYTES).min(body.len()));
        stream.send_data(chunk, body.is_empty())?;
    }
    Ok(())
}

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    #[test]
    fn exact_length_is_required_before_body_allocation() {
        for value in ["bogus", "4294967296"] {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_LENGTH, HeaderValue::from_static(value));
            assert!(body_len(&headers).is_err());
        }

        let mut headers = HeaderMap::new();
        assert!(body_len(&headers).is_err());
        headers.append(CONTENT_LENGTH, HeaderValue::from_static("32768"));
        assert_eq!(body_len(&headers).unwrap(), 32768);
        headers.append(CONTENT_LENGTH, HeaderValue::from_static("32768"));
        assert!(body_len(&headers).is_err());
    }
}
