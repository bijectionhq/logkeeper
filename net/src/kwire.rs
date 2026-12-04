//! The keeper wire on a socket: [`Transport`], the client side of it, and
//! reading and writing whole messages as `logkeeper_proto::kwire` frames.
//!
//! A message is returned only after every frame of it has passed the
//! length, magic and checksum checks; a large one goes out as continuation
//! frames without re-encoding its body.

use std::io;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::KeeperId;
use logkeeper_contract::next::{IdentityId, NodeId};
use logkeeper_proto::kwire::{
    Reply, Request,
    codec::{read_reply_body, read_request_body, reply_body, request_body},
    frame::{Assembly, Decoder, assemble, frame_len, physical_frames},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// A failed delivery may have taken effect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransportError {
    Unreachable,
    TimedOut,
    Protocol(String),
}

/// The client side of the keeper wire. Calls run on mTLS sessions opened
/// with the node's certificate; the keeper derives the caller from them.
pub trait Transport: Send + Sync {
    /// This node's key digest.
    fn identity_id(&self) -> IdentityId;

    /// The node UUID this node's certificate names.
    fn node_id(&self) -> NodeId;

    /// SPEC P6: swap this node's certificate chain for a renewed one over
    /// the same key. `identity` must name the same caller (key digest,
    /// node, cell, pool), so `identity_id` and `node_id` never change.
    /// Calls in flight drain on their connections; new connections use the
    /// new chain. Transports without a certificate refuse it.
    #[cfg(feature = "tls")]
    fn renew(&self, identity: crate::certificate::NodeIdentity) -> io::Result<()> {
        let _ = identity;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this transport has no renewable certificate",
        ))
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>>;
}

/// Write a complete request, using continuation frames for a large message.
pub async fn write_request(
    stream: &mut (impl AsyncWrite + Unpin),
    request: &Request,
) -> io::Result<()> {
    write_message(stream, &request_body(request)?).await
}

/// Read one logical request before allowing the caller to dispatch it.
pub async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Request> {
    read_request_body(read_message(stream).await?)
}

/// Write a complete reply, using continuation frames for a large message.
pub async fn write_reply(stream: &mut (impl AsyncWrite + Unpin), reply: &Reply) -> io::Result<()> {
    write_message(stream, &reply_body(reply)?).await
}

/// Read one logical reply, including any continuation frames.
pub async fn read_reply(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Reply> {
    read_reply_body(read_message(stream).await?)
}

/// Write one logical message without changing its canonical body encoding.
async fn write_message(stream: &mut (impl AsyncWrite + Unpin), body: &[u8]) -> io::Result<()> {
    for frame in physical_frames(body) {
        for part in frame.parts() {
            stream.write_all(part).await?;
        }
    }
    stream.flush().await
}

/// Return only after a complete logical message has passed all integrity checks.
async fn read_message(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Decoder> {
    let mut assembly = assemble(read_physical_frame(stream).await?)?;
    loop {
        match assembly {
            Assembly::Message(message) => return Ok(message),
            Assembly::Partial(partial) => {
                assembly = partial.push(read_physical_frame(stream).await?)?;
            }
        }
    }
}

async fn read_physical_frame(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Decoder> {
    let len = stream.read_u32().await?;
    let mut frame = vec![0; frame_len(len)?];
    frame[..4].copy_from_slice(&len.to_be_bytes());
    stream.read_exact(&mut frame[4..]).await?;
    Decoder::frame(frame.into())
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use logkeeper_proto::kwire::codec::encode_request;
    use logkeeper_proto::kwire::MAX_FRAME_BYTES;

    use super::*;

    fn request() -> Request {
        Request::Segment {
            body: Bytes::from_static(b"\xf2segment request"),
        }
    }

    fn frame_with_valid_checksum(body: &[u8]) -> Bytes {
        let mut frame = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(b"LKW1");
        frame.extend_from_slice(body);
        let crc = crc32fast::hash(&frame[4..]);
        frame.extend_from_slice(&crc.to_be_bytes());
        frame.into()
    }

    #[tokio::test]
    async fn continued_frames_deliver_one_complete_message() {
        let request = Request::Segment {
            body: Bytes::from(vec![0xa7; MAX_FRAME_BYTES + 1024]),
        };
        let mut frames = Vec::new();
        write_request(&mut frames, &request).await.unwrap();
        let first_end = 4 + u32::from_be_bytes(frames[..4].try_into().unwrap()) as usize;
        assert_eq!(first_end, MAX_FRAME_BYTES);
        assert!(first_end < frames.len());

        assert!(read_request(&mut &frames[..first_end]).await.is_err());
        assert!(read_request(&mut &frames[first_end..]).await.is_err());

        // A changed continuation with a valid physical CRC fails the message CRC.
        let mut changed_tail = frames[first_end + 8..frames.len() - 4].to_vec();
        *changed_tail.last_mut().unwrap() ^= 1;
        let changed_frame = frame_with_valid_checksum(&changed_tail);
        let mut corrupted = (&frames[..first_end]).chain(changed_frame.as_ref());
        let error = read_request(&mut corrupted).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "kwire fragmented message checksum mismatch"
        );

        let next = self::request();
        let next_start = frames.len();
        write_request(&mut frames, &next).await.unwrap();
        assert_eq!(
            &frames[next_start..],
            encode_request(&next).unwrap().as_ref()
        );
        let mut stream = frames.as_slice();
        assert!(read_request(&mut stream).await.unwrap() == request);
        assert_eq!(read_request(&mut stream).await.unwrap(), next);
        assert!(stream.is_empty());
        drop(frames);

        let reply = Reply::Segment {
            body: Bytes::from(vec![0x5a; MAX_FRAME_BYTES + 1024]),
        };
        let mut frames = Vec::new();
        write_reply(&mut frames, &reply).await.unwrap();
        assert!(frames.len() > MAX_FRAME_BYTES);
        assert!(read_reply(&mut frames.as_slice()).await.unwrap() == reply);
    }

    #[tokio::test]
    async fn continuations_reject_noncanonical_lengths_and_offsets() {
        const HEADER_BYTES: usize = 1 + 8 + 8 + 4;
        let mut fragment = vec![0; HEADER_BYTES + 1];
        fragment[0] = 0xff;

        for (total, offset) in [
            (1, 0), // Fits in a single frame.
            (MAX_FRAME_BYTES as u64, 1),
            (MAX_FRAME_BYTES as u64, 0), // The first fragment must fill its frame.
            (u64::MAX, 0),
        ] {
            fragment[1..9].copy_from_slice(&total.to_be_bytes());
            fragment[9..17].copy_from_slice(&u64::to_be_bytes(offset));
            let frame = frame_with_valid_checksum(&fragment);
            assert!(read_request(&mut frame.as_ref()).await.is_err());
        }
    }
}
