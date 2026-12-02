//! Protobuf keeper messages inside big-endian length-prefixed frames.
use std::{io, sync::Arc};

use bytes::{Buf, Bytes, BytesMut};
use prost::Message;
#[cfg(any(test, feature = "stream"))]
use tokio::io::{AsyncRead, AsyncReadExt};

use journal_history::{Statement, Timing};

use super::{
    clock::ClockSample,
    keeper::{decode_u128, encode_u128},
    timed::{TimedEvidence, TimedOriginal, TimedSample},
    wire::*,
};

mod append_replay;
mod append_wire;
mod append_write;
pub(super) use append_replay::decode as decode_wal_request;
pub(super) use append_write::encode as encode_wal_request_after;

#[cfg(feature = "stream")]
mod reply_write;
#[cfg(feature = "stream")]
pub(super) use reply_write::PreparedReply;

pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_ENVELOPE_REQUESTS: usize = 4_096;
pub(super) const PAGE_BYTES: usize = MAX_FRAME_BYTES - 64;

pub(super) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(any(test, feature = "stream"))]
pub(super) async fn read_frame(channel: &mut (impl AsyncRead + Unpin)) -> io::Result<Bytes> {
    let length = channel.read_u32().await? as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(invalid("invalid keeper frame length"));
    }
    let mut body = vec![0; length];
    channel.read_exact(&mut body).await?;
    Ok(Bytes::from(body))
}

pub(super) fn stream(request: &Request) -> StreamId {
    match *request {
        Request::Create { ref genesis, .. } => genesis.stream_id(),
        Request::List { cursor, .. } | Request::Damaged { cursor, .. } => cursor,
        Request::Seal { stream, .. }
        | Request::Prepare { stream, .. }
        | Request::Sync { stream, .. }
        | Request::Append { stream, .. }
        | Request::Trim { stream, .. }
        | Request::MarkReplay { stream, .. }
        | Request::Check { stream, .. }
        | Request::HeadShare { stream }
        | Request::FinishPublication { stream, .. }
        | Request::Recover { stream, .. }
        | Request::Read { stream, .. }
        | Request::Join { stream, .. }
        | Request::Chain { stream, .. }
        | Request::Leaves { stream, .. }
        | Request::Path { stream, .. }
        | Request::Consistency { stream, .. }
        | Request::Discard { stream, .. }
        | Request::SampleClock { stream, .. }
        | Request::Restore { stream, .. }
        | Request::StageOriginal { stream, .. } => stream,
        // An envelope names no stream. The keeper splits it before any per-stream rule.
        Request::Envelope(_) => StreamId(0),
        // The node answers an enrollment request; it names no stream.
        Request::Enrollment => StreamId(0),
    }
}

pub fn encode_request(request: &Request) -> io::Result<Bytes> {
    encode_request_after(request, |bytes| Ok(Vec::with_capacity(bytes)))
}

fn encode_request_after(
    request: &Request,
    prefix: impl FnOnce(usize) -> io::Result<Vec<u8>>,
) -> io::Result<Bytes> {
    let (message, len) = checked_request_frame(request)?;
    let mut body = prefix(len)?;
    message.encode(&mut body).map_err(io::Error::other)?;
    Ok(Bytes::from(body))
}

fn checked_request_frame(request: &Request) -> io::Result<(RequestFrame, usize)> {
    if !well_formed_envelope(request) {
        return Err(invalid("invalid keeper envelope"));
    }
    let message = RequestFrame::from(request);
    let len = message.encoded_len();
    if len > MAX_FRAME_BYTES {
        return Err(invalid("keeper message too large"));
    }
    Ok((message, len))
}

/// An envelope carries a bounded, nonempty sequence of individual requests.
fn well_formed_envelope(request: &Request) -> bool {
    match request {
        Request::Envelope(requests) => {
            !requests.is_empty()
                && requests.len() <= MAX_ENVELOPE_REQUESTS
                && !requests
                    .iter()
                    .any(|request| matches!(request, Request::Envelope(_)))
        }
        _ => true,
    }
}

/// Encoded size of one request inside an envelope frame, including its field header.
pub fn enveloped_request_len(request: &Request) -> usize {
    let len = RequestFrame::from(request).encoded_len();
    1 + prost::encoding::encoded_len_varint(len as u64) + len
}

pub fn decode_request(body: Bytes) -> io::Result<Request> {
    decode_request_buf(body)
}

pub(super) fn decode_request_buf(body: impl Buf) -> io::Result<Request> {
    if body.remaining() == 0 || body.remaining() > MAX_FRAME_BYTES {
        return Err(invalid("invalid keeper message length"));
    }
    RequestFrame::decode(body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
        .try_into()
}

pub fn encode_reply(reply: &Reply) -> io::Result<Bytes> {
    if let Reply::Envelope(replies) = reply {
        validate_reply_envelope(replies)?;
    }
    encode(&ReplyFrame::from(reply), MAX_FRAME_BYTES)
}

fn validate_reply_envelope(replies: &[Reply]) -> io::Result<()> {
    if replies.is_empty()
        || replies
            .iter()
            .any(|reply| matches!(reply, Reply::Envelope(_)))
    {
        return Err(invalid("empty or nested keeper envelope"));
    }
    Ok(())
}

pub fn decode_reply(body: Bytes) -> io::Result<Reply> {
    decode::<ReplyFrame>(body)?.try_into()
}

/// A stream's checkpoint row: its view, its chain with the shares held for
/// each link, the links an incomplete Sync staged, and whether it departed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CheckpointStream {
    pub view: StreamView,
    pub chain: CheckpointChain,
    pub staged: Vec<CertifiedLink>,
    pub departed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CheckpointChain {
    pub genesis: Genesis,
    pub links: Vec<CertifiedLink>,
    pub roster: Vec<CertifiedLink>,
}

pub(super) fn encode_checkpoint_stream(stream: &CheckpointStream) -> io::Result<Bytes> {
    let frame = CheckpointFrame {
        view: Some(encode_view(&stream.view)),
        genesis: Some(stream.chain.genesis.as_bytes().clone()),
        links: encode_links(&stream.chain.links),
        staged: encode_links(&stream.staged),
        departed: stream.departed,
        roster: encode_links(&stream.chain.roster),
    };
    encode(&frame, u32::MAX as usize)
}

pub(super) fn decode_checkpoint_stream(body: Bytes) -> io::Result<CheckpointStream> {
    let frame = CheckpointFrame::decode(body).map_err(io::Error::other)?;
    let view = decode_view(
        frame
            .view
            .ok_or_else(|| invalid("checkpoint row without a view"))?,
    )?;
    let chain = CheckpointChain {
        genesis: Genesis::new(
            frame
                .genesis
                .ok_or_else(|| invalid("checkpoint row without a genesis"))?,
        ),
        links: decode_links(frame.links)?,
        roster: decode_links(frame.roster)?,
    };
    Ok(CheckpointStream {
        view,
        chain,
        staged: decode_links(frame.staged)?,
        departed: frame.departed,
    })
}

fn encode(message: &impl Message, limit: usize) -> io::Result<Bytes> {
    let len = message.encoded_len();
    if len > limit {
        return Err(invalid("keeper message too large"));
    }
    let mut body = BytesMut::with_capacity(len);
    message.encode(&mut body).map_err(io::Error::other)?;
    Ok(body.freeze())
}

fn decode<M: Message + Default>(body: Bytes) -> io::Result<M> {
    if body.is_empty() || body.len() > MAX_FRAME_BYTES {
        return Err(invalid("invalid keeper message length"));
    }
    M::decode(body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn encode_id(id: u128) -> Bytes {
    Bytes::copy_from_slice(&encode_u128(id))
}

fn decode_digest(digest: &[u8]) -> io::Result<Digest> {
    digest
        .try_into()
        .map_err(|_| invalid("invalid digest length"))
}

fn decode_id(id: &[u8]) -> io::Result<u128> {
    Ok(decode_u128(
        id.try_into().map_err(|_| invalid("invalid ID length"))?,
    ))
}

fn encode_ensemble(ensemble: &[KeeperId; 3]) -> Vec<Bytes> {
    ensemble.iter().map(|id| encode_id(id.0)).collect()
}

fn decode_ensemble(ensemble: Vec<Bytes>) -> io::Result<[KeeperId; 3]> {
    let [a, b, c]: [Bytes; 3] = ensemble
        .try_into()
        .map_err(|_| invalid("invalid ensemble size"))?;
    Ok([
        KeeperId(decode_id(&a)?),
        KeeperId(decode_id(&b)?),
        KeeperId(decode_id(&c)?),
    ])
}

fn encode_view(view: &StreamView) -> View {
    View {
        promised: view
            .promised
            .as_ref()
            .map(|(epoch, identity, proposal)| Promise {
                epoch: epoch.0,
                identity: identity.as_str().to_owned(),
                proposal: encode_id(*proposal),
            }),
        synced: view.synced.map(|epoch| epoch.0),
        tail: view.tail.0,
        head: view.head.0,
        floor: view.floor.0,
        bookmark: view.bookmark.map(|lsn| lsn.0),
        replay: view.replay.map(ReplayFrame::from),
        retained_bytes: view.retained_bytes,
        chain_tail: view.chain_tail.0,
        chain_head: view.chain_head.0,
        certified: view.certified.as_ref().map(encode_certificate),
        ledger_complete: view.ledger_complete,
        idle_ms: view.idle_ms,
        can_finish_publication: view.can_finish_publication,
    }
}

fn decode_view(view: View) -> io::Result<StreamView> {
    Ok(StreamView {
        promised: view
            .promised
            .map(|promise| {
                decode_id(&promise.proposal).map(|proposal| {
                    (
                        Epoch(promise.epoch),
                        Identity::from(promise.identity),
                        proposal,
                    )
                })
            })
            .transpose()?,
        synced: view.synced.map(Epoch),
        tail: Lsn(view.tail),
        head: Lsn(view.head),
        floor: Lsn(view.floor),
        bookmark: view.bookmark.map(Lsn),
        replay: view.replay.map(ReplayBookmark::from),
        retained_bytes: view.retained_bytes,
        chain_tail: LinkIndex(view.chain_tail),
        chain_head: LinkIndex(view.chain_head),
        certified: view.certified.map(decode_certificate).transpose()?,
        ledger_complete: view.ledger_complete,
        idle_ms: view.idle_ms,
        can_finish_publication: view.can_finish_publication,
    })
}

fn encode_share(share: &Share) -> ShareFrame {
    ShareFrame {
        keeper: encode_id(share.keeper.0),
        round_size: share.round_size,
        index: share.index,
        path: share
            .path
            .iter()
            .map(|hash| Bytes::copy_from_slice(hash))
            .collect(),
        signature: Bytes::copy_from_slice(&share.signature),
    }
}

fn decode_share(share: ShareFrame) -> io::Result<Share> {
    Ok(Share {
        keeper: KeeperId(decode_id(&share.keeper)?),
        round_size: share.round_size,
        index: share.index,
        path: decode_path(share.path)?,
        signature: share.signature[..]
            .try_into()
            .map_err(|_| invalid("invalid share signature length"))?,
    })
}

fn encode_shares(shares: &[Share]) -> Vec<ShareFrame> {
    shares.iter().map(encode_share).collect()
}

fn decode_shares(shares: Vec<ShareFrame>) -> io::Result<Vec<Share>> {
    shares.into_iter().map(decode_share).collect()
}

fn encode_path(path: &[Digest]) -> Vec<Bytes> {
    path.iter()
        .map(|hash| Bytes::copy_from_slice(hash))
        .collect()
}

fn decode_path(path: Vec<Bytes>) -> io::Result<Vec<Digest>> {
    path.iter().map(|hash| decode_digest(hash)).collect()
}

fn encode_certificate(certificate: &Certificate) -> CertificateFrame {
    CertificateFrame {
        statement: Bytes::from(certificate.statement.bytes()),
        shares: encode_shares(&certificate.shares),
    }
}

fn decode_certificate(certificate: CertificateFrame) -> io::Result<Certificate> {
    Ok(Certificate {
        statement: Statement::decode(&certificate.statement)
            .map_err(|_| invalid("invalid certificate statement"))?,
        shares: decode_shares(certificate.shares)?,
    })
}

fn decode_certificates(certificates: Vec<CertificateFrame>) -> io::Result<Vec<Certificate>> {
    certificates.into_iter().map(decode_certificate).collect()
}

fn encode_link(link: &CertifiedLink) -> CertifiedLinkFrame {
    CertifiedLinkFrame {
        link: Bytes::from(link.link.bytes()),
        shares: encode_shares(&link.shares),
    }
}

fn decode_link(link: CertifiedLinkFrame) -> io::Result<CertifiedLink> {
    Ok(CertifiedLink {
        link: Link::decode(&link.link).map_err(|_| invalid("invalid link"))?,
        shares: decode_shares(link.shares)?,
    })
}

fn encode_links(links: &[CertifiedLink]) -> Vec<CertifiedLinkFrame> {
    links.iter().map(encode_link).collect()
}

fn decode_links(links: Vec<CertifiedLinkFrame>) -> io::Result<Vec<CertifiedLink>> {
    links.into_iter().map(decode_link).collect()
}

fn encode_certified(certified: &Option<Certified>) -> Option<CertifiedFrame> {
    certified.as_ref().map(|certified| CertifiedFrame {
        head: Some(encode_certificate(&certified.head)),
        links: encode_links(&certified.links),
    })
}

fn decode_certified(certified: Option<CertifiedFrame>) -> io::Result<Option<Certified>> {
    certified
        .map(|certified| {
            Ok(Certified {
                head: decode_certificate(
                    certified
                        .head
                        .ok_or_else(|| invalid("missing certified head"))?,
                )?,
                links: decode_links(certified.links)?,
            })
        })
        .transpose()
}

fn encode_authority(authority: &Authority) -> Option<AuthorityFrame> {
    Some(AuthorityFrame {
        journal: encode_links(&authority.journal),
        genesis: authority.genesis.as_bytes().clone(),
        links: encode_links(&authority.links),
    })
}

fn decode_authority(authority: Option<AuthorityFrame>) -> io::Result<Authority> {
    let authority = authority.ok_or_else(|| invalid("missing authority"))?;
    Ok(Authority {
        journal: decode_links(authority.journal)?,
        genesis: Genesis::new(authority.genesis),
        links: decode_links(authority.links)?,
    })
}

fn encode_leaf(leaf: &Leaf) -> LeafFrame {
    LeafFrame {
        stream: encode_id(leaf.stream.0),
        at: leaf.at.0,
        writer_epoch: leaf.writer_epoch.0,
        payload_sha256: Bytes::copy_from_slice(&leaf.payload_sha256),
        timing: leaf.timing.map(|timing| TimingFrame {
            exclusive_cutoff_micros: timing.exclusive_cutoff_micros,
            receiver_certificate_sha256: Bytes::copy_from_slice(
                &timing.receiver_certificate_sha256,
            ),
            quorum_sync_upper_micros: timing.quorum_sync_upper_micros,
            evidence_sha256: Bytes::copy_from_slice(&timing.evidence_sha256),
        }),
    }
}

fn decode_leaf(leaf: LeafFrame) -> io::Result<Leaf> {
    Ok(Leaf {
        stream: StreamId(decode_id(&leaf.stream)?),
        at: Lsn(leaf.at),
        writer_epoch: Epoch(leaf.writer_epoch),
        payload_sha256: decode_digest(&leaf.payload_sha256)?,
        timing: leaf
            .timing
            .map(|timing| {
                Ok::<_, io::Error>(Timing {
                    exclusive_cutoff_micros: timing.exclusive_cutoff_micros,
                    receiver_certificate_sha256: decode_digest(
                        &timing.receiver_certificate_sha256,
                    )?,
                    quorum_sync_upper_micros: timing.quorum_sync_upper_micros,
                    evidence_sha256: decode_digest(&timing.evidence_sha256)?,
                })
            })
            .transpose()?,
    })
}

fn encode_leaves(leaves: &[Leaf]) -> Vec<LeafFrame> {
    leaves.iter().map(encode_leaf).collect()
}

fn decode_leaves(leaves: Vec<LeafFrame>) -> io::Result<Vec<Leaf>> {
    leaves.into_iter().map(decode_leaf).collect()
}

fn encode_entry(entry: &Entry) -> EntryFrame {
    match entry {
        Entry::Records(records) => EntryFrame {
            records: records.clone(),
            ..EntryFrame::default()
        },
        Entry::Timed { evidence, payload } => EntryFrame {
            timed: Some(TimedReply {
                evidence: Bytes::copy_from_slice(&evidence.encode()),
                payload: payload.clone(),
            }),
            ..EntryFrame::default()
        },
        Entry::Link(link) => EntryFrame {
            link: Some(Bytes::from(link.bytes())),
            ..EntryFrame::default()
        },
    }
}

fn decode_entry(entry: EntryFrame) -> io::Result<Entry> {
    match entry {
        EntryFrame {
            records,
            timed: None,
            link: None,
        } if !records.is_empty() => Ok(Entry::Records(records)),
        EntryFrame {
            records,
            timed: Some(timed),
            link: None,
        } if records.is_empty() => Ok(Entry::Timed {
            evidence: Arc::new(
                TimedEvidence::decode(&timed.evidence)
                    .ok_or_else(|| invalid("invalid timed evidence"))?,
            ),
            payload: timed.payload,
        }),
        EntryFrame {
            records,
            timed: None,
            link: Some(link),
        } if records.is_empty() => Ok(Entry::Link(
            Link::decode(&link).map_err(|_| invalid("invalid link"))?,
        )),
        _ => Err(invalid("an entry holds exactly one kind")),
    }
}

fn encode_entries(entries: &[Entry]) -> Vec<EntryFrame> {
    entries.iter().map(encode_entry).collect()
}

fn decode_entries(entries: Vec<EntryFrame>) -> io::Result<Vec<Entry>> {
    entries.into_iter().map(decode_entry).collect()
}

#[derive(Clone, Message)]
struct Empty {}

#[derive(Clone, Message)]
struct Record {
    #[prost(fixed64, tag = "1")]
    lsn: u64,
    #[prost(bytes = "bytes", tag = "2")]
    payload: Bytes,
}

#[derive(Clone, Message)]
struct Promise {
    #[prost(fixed64, tag = "1")]
    epoch: u64,
    #[prost(string, tag = "2")]
    identity: String,
    #[prost(bytes = "bytes", tag = "3")]
    proposal: Bytes,
}

#[derive(Clone, Message)]
struct View {
    #[prost(message, optional, tag = "1")]
    promised: Option<Promise>,
    #[prost(fixed64, optional, tag = "2")]
    synced: Option<u64>,
    #[prost(fixed64, tag = "3")]
    tail: u64,
    #[prost(fixed64, tag = "4")]
    head: u64,
    #[prost(fixed64, tag = "5")]
    floor: u64,
    #[prost(fixed64, tag = "9")]
    chain_tail: u64,
    #[prost(fixed64, tag = "10")]
    chain_head: u64,
    #[prost(message, optional, tag = "11")]
    certified: Option<CertificateFrame>,
    #[prost(bool, tag = "12")]
    ledger_complete: bool,
    #[prost(uint64, tag = "13")]
    idle_ms: u64,
    #[prost(fixed64, optional, tag = "14")]
    bookmark: Option<u64>,
    #[prost(message, optional, tag = "15")]
    replay: Option<ReplayFrame>,
    #[prost(fixed64, optional, tag = "16")]
    retained_bytes: Option<u64>,
    #[prost(bool, tag = "17")]
    can_finish_publication: bool,
}

#[derive(Clone, Message)]
struct ReplayFrame {
    #[prost(fixed64, tag = "1")]
    through: u64,
    #[prost(fixed64, tag = "2")]
    at: u64,
}

impl From<ReplayBookmark> for ReplayFrame {
    fn from(mark: ReplayBookmark) -> Self {
        Self {
            through: mark.through.0,
            at: mark.at.0,
        }
    }
}

impl From<ReplayFrame> for ReplayBookmark {
    fn from(mark: ReplayFrame) -> Self {
        Self {
            through: Lsn(mark.through),
            at: Lsn(mark.at),
        }
    }
}

#[derive(Clone, Message)]
struct CheckpointFrame {
    #[prost(message, optional, tag = "1")]
    view: Option<View>,
    #[prost(bytes = "bytes", optional, tag = "2")]
    genesis: Option<Bytes>,
    #[prost(message, repeated, tag = "3")]
    links: Vec<CertifiedLinkFrame>,
    #[prost(message, repeated, tag = "4")]
    staged: Vec<CertifiedLinkFrame>,
    #[prost(bool, tag = "5")]
    departed: bool,
    #[prost(message, repeated, tag = "6")]
    roster: Vec<CertifiedLinkFrame>,
}

#[derive(Clone, Message)]
struct ShareFrame {
    #[prost(bytes = "bytes", tag = "1")]
    keeper: Bytes,
    #[prost(uint32, tag = "2")]
    round_size: u32,
    #[prost(uint32, tag = "3")]
    index: u32,
    #[prost(bytes = "bytes", repeated, tag = "4")]
    path: Vec<Bytes>,
    #[prost(bytes = "bytes", tag = "5")]
    signature: Bytes,
}

#[derive(Clone, Message)]
struct CertificateFrame {
    /// The statement's canonical bytes, as signed.
    #[prost(bytes = "bytes", tag = "1")]
    statement: Bytes,
    #[prost(message, repeated, tag = "2")]
    shares: Vec<ShareFrame>,
}

#[derive(Clone, Message)]
struct CertifiedLinkFrame {
    /// The link's canonical bytes, as hashed.
    #[prost(bytes = "bytes", tag = "1")]
    link: Bytes,
    #[prost(message, repeated, tag = "2")]
    shares: Vec<ShareFrame>,
}

#[derive(Clone, Message)]
struct CertifiedFrame {
    #[prost(message, optional, tag = "1")]
    head: Option<CertificateFrame>,
    #[prost(message, repeated, tag = "2")]
    links: Vec<CertifiedLinkFrame>,
}

#[derive(Clone, Message)]
struct AuthorityFrame {
    #[prost(message, repeated, tag = "1")]
    journal: Vec<CertifiedLinkFrame>,
    #[prost(bytes = "bytes", tag = "2")]
    genesis: Bytes,
    #[prost(message, repeated, tag = "3")]
    links: Vec<CertifiedLinkFrame>,
}

#[derive(Clone, Message)]
struct TimingFrame {
    #[prost(sfixed64, tag = "1")]
    exclusive_cutoff_micros: i64,
    #[prost(bytes = "bytes", tag = "2")]
    receiver_certificate_sha256: Bytes,
    #[prost(sfixed64, tag = "3")]
    quorum_sync_upper_micros: i64,
    #[prost(bytes = "bytes", tag = "4")]
    evidence_sha256: Bytes,
}

#[derive(Clone, Message)]
struct LeafFrame {
    #[prost(bytes = "bytes", tag = "1")]
    stream: Bytes,
    #[prost(fixed64, tag = "2")]
    at: u64,
    #[prost(fixed64, tag = "3")]
    writer_epoch: u64,
    #[prost(bytes = "bytes", tag = "4")]
    payload_sha256: Bytes,
    #[prost(message, optional, tag = "5")]
    timing: Option<TimingFrame>,
}

/// Exactly one of the three kinds is set.
#[derive(Clone, Message)]
struct EntryFrame {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    records: Vec<Bytes>,
    #[prost(message, optional, tag = "2")]
    timed: Option<TimedReply>,
    #[prost(bytes = "bytes", optional, tag = "3")]
    link: Option<Bytes>,
}

#[derive(Clone, Message)]
struct RequestFrame {
    #[prost(bytes = "bytes", tag = "1")]
    stream: Bytes,
    #[prost(
        oneof = "RequestBody",
        tags = "2, 3, 4, 5, 6, 7, 8, 9, 13, 17, 19, 20, 21, 22, 23, 24, 26, 27, 28, 29, 30, 31, 32, 33"
    )]
    body: Option<RequestBody>,
    /// A `Request::Envelope`. Exclusive with `stream` and `body`.
    #[prost(message, repeated, tag = "12")]
    envelope: Vec<RequestFrame>,
}

#[cfg(feature = "stream")]
pub(super) mod request_write;

// Each request schema declares its protobuf fields and their domain conversion
// together. `key` names the request field the frame's stream ID carries.
macro_rules! request_messages {
    ($($variant:ident [$key:ident] = $tag:literal {
        $($(#[$field_encoding:meta])* $field:ident: $wire_type:ty => $conversion:ident),* $(,)?
    }),+ $(,)?) => {
        mod request {
            use super::*;

            #[derive(Clone, Message)]
            pub(super) struct Create {
                #[prost(bytes = "bytes", tag = "1")]
                pub(super) genesis: Bytes,
                #[prost(message, repeated, tag = "2")]
                pub(super) roster: Vec<CertifiedLinkFrame>,
            }

            $(
                #[derive(Clone, Message)]
                pub(super) struct $variant {
                    $($(#[$field_encoding])* pub(super) $field: $wire_type,)*
                }
            )+
        }

        #[derive(Clone, prost::Oneof)]
        enum RequestBody {
            #[prost(message, tag = "2")]
            Create(request::Create),
            #[prost(message, tag = "26")]
            Enrollment(Empty),
            #[prost(message, tag = "27")]
            HeadShare(Empty),
            $(#[prost(message, tag = $tag)] $variant(request::$variant),)+
        }

        impl From<&Request> for RequestFrame {
            fn from(value: &Request) -> Self {
                let body = match value {
                    Request::Envelope(requests) => {
                        return Self {
                            stream: Bytes::new(),
                            body: None,
                            envelope: requests.iter().map(Self::from).collect(),
                        };
                    }
                    Request::Create { genesis, roster } => RequestBody::Create(request::Create {
                        genesis: genesis.as_bytes().clone(),
                        roster: encode_links(roster),
                    }),
                    Request::Enrollment => RequestBody::Enrollment(Empty {}),
                    Request::HeadShare { .. } => RequestBody::HeadShare(Empty {}),
                    $(Request::$variant { $key: _, $($field),* } =>
                        RequestBody::$variant(request::$variant {
                            $($field: request_field!(encode $conversion, $field),)*
                        }),)+
                };
                Self { stream: encode_id(stream(value).0), body: Some(body), envelope: Vec::new() }
            }
        }

        impl TryFrom<RequestFrame> for Request {
            type Error = io::Error;

            fn try_from(frame: RequestFrame) -> io::Result<Self> {
                if !frame.envelope.is_empty() {
                    if frame.body.is_some()
                        || !frame.stream.is_empty()
                        || frame.envelope.len() > MAX_ENVELOPE_REQUESTS
                        || frame.envelope.iter().any(|request| !request.envelope.is_empty())
                    {
                        return Err(invalid("malformed keeper envelope"));
                    }
                    return frame
                        .envelope
                        .into_iter()
                        .map(Self::try_from)
                        .collect::<io::Result<_>>()
                        .map(Self::Envelope);
                }
                let stream = StreamId(decode_id(&frame.stream)?);
                Ok(match frame.body.ok_or_else(|| invalid("missing keeper request variant"))? {
                    RequestBody::Create(body) => {
                        let genesis = Genesis::new(body.genesis);
                        if genesis.stream_id() != stream {
                            return Err(invalid("create names another stream"));
                        }
                        Self::Create { genesis, roster: decode_links(body.roster)? }
                    }
                    RequestBody::Enrollment(_) if stream == StreamId(0) => Self::Enrollment,
                    RequestBody::Enrollment(_) => {
                        return Err(invalid("an enrollment request names no stream"));
                    }
                    RequestBody::HeadShare(_) => Self::HeadShare { stream },
                    $(RequestBody::$variant(body) => Self::$variant {
                        $key: stream,
                        $($field: request_field!(decode $conversion, body.$field),)*
                    },)+
                })
            }
        }
    };
}

macro_rules! request_field {
    (encode original, $value:expr) => {
        Bytes::copy_from_slice(&$value.encode())
    };
    (decode original, $value:expr) => {
        TimedOriginal::decode(&$value).ok_or_else(|| invalid("invalid timed original"))?
    };
    (encode challenge, $value:expr) => {
        Bytes::copy_from_slice($value)
    };
    (decode challenge, $value:expr) => {
        <[u8; 32]>::try_from($value.as_ref()).map_err(|_| invalid("invalid clock challenge"))?
    };
    (encode copy, $value:expr) => {
        *$value
    };
    (encode clone, $value:expr) => {
        $value.clone()
    };
    (encode optional_position, $value:expr) => {
        $value.map(|lsn| lsn.0)
    };
    (encode replay, $value:expr) => {
        $value.map(ReplayFrame::from)
    };
    (decode replay, $value:expr) => {
        $value.map(ReplayBookmark::from)
    };
    (encode position, $value:expr) => {
        $value.0
    };
    (encode epoch, $value:expr) => {
        $value.0
    };
    (encode link_index, $value:expr) => {
        $value.0
    };
    (encode id, $value:expr) => {
        encode_id(*$value)
    };
    (encode keeper, $value:expr) => {
        encode_id($value.0)
    };
    (encode entries, $value:expr) => {
        encode_entries($value)
    };
    (encode leaves, $value:expr) => {
        encode_leaves($value)
    };
    (encode certified, $value:expr) => {
        encode_certified($value)
    };
    (encode certificate, $value:expr) => {
        Some(encode_certificate($value))
    };
    (decode certificate, $value:expr) => {
        decode_certificate($value.ok_or_else(|| invalid("missing publication statement"))?)?
    };
    (encode authority, $value:expr) => {
        encode_authority($value)
    };
    (decode keeper, $value:expr) => {
        KeeperId(decode_id(&$value)?)
    };
    (decode id, $value:expr) => {
        decode_id(&$value)?
    };
    (decode copy, $value:expr) => {
        $value
    };
    (decode clone, $value:expr) => {
        $value
    };
    (decode optional_position, $value:expr) => {
        $value.map(Lsn)
    };
    (decode position, $value:expr) => {
        Lsn($value)
    };
    (decode epoch, $value:expr) => {
        Epoch($value)
    };
    (decode link_index, $value:expr) => {
        LinkIndex($value)
    };
    (decode entries, $value:expr) => {
        decode_entries($value)?
    };
    (decode leaves, $value:expr) => {
        decode_leaves($value)?
    };
    (decode certified, $value:expr) => {
        decode_certified($value)?
    };
    (decode authority, $value:expr) => {
        decode_authority($value)?
    };
}

request_messages! {
    Seal [stream] = "3" {
        #[prost(fixed64, tag = "2")]
        epoch: u64 => epoch,
        #[prost(bytes = "bytes", tag = "3")]
        proposal: Bytes => id,
        #[prost(fixed64, tag = "4")]
        chain_head: u64 => link_index,
        #[prost(message, optional, tag = "5")]
        certified: Option<CertifiedFrame> => certified,
    },
    Prepare [stream] = "33" {
        #[prost(fixed64, tag = "2")]
        epoch: u64 => epoch,
        #[prost(bytes = "bytes", tag = "3")]
        proposal: Bytes => id,
        #[prost(fixed64, tag = "4")]
        chain_head: u64 => link_index,
        #[prost(message, optional, tag = "5")]
        certified: Option<CertifiedFrame> => certified,
    },
    Sync [stream] = "4" {
        #[prost(fixed64, tag = "1")]
        epoch: u64 => epoch,
        #[prost(fixed64, tag = "2")]
        floor: u64 => position,
        #[prost(fixed64, tag = "3")]
        from: u64 => position,
        #[prost(message, repeated, tag = "4")]
        entries: Vec<EntryFrame> => entries,
        #[prost(fixed64, tag = "6")]
        head: u64 => position,
        #[prost(bool, tag = "7")]
        complete: bool => copy,
        #[prost(message, repeated, tag = "8")]
        leaves: Vec<LeafFrame> => leaves,
        #[prost(fixed64, tag = "9")]
        chain_head: u64 => link_index,
        #[prost(message, optional, tag = "10")]
        certified: Option<CertifiedFrame> => certified,
        #[prost(fixed64, optional, tag = "11")]
        bookmark: Option<u64> => optional_position,
        #[prost(message, optional, tag = "12")]
        replay: Option<ReplayFrame> => replay,
    },
    Append [stream] = "5" {
        #[prost(fixed64, tag = "1")]
        epoch: u64 => epoch,
        #[prost(fixed64, tag = "2")]
        at: u64 => position,
        #[prost(message, repeated, tag = "3")]
        entries: Vec<EntryFrame> => entries,
        #[prost(fixed64, tag = "4")]
        head: u64 => position,
        #[prost(fixed64, tag = "5")]
        chain_head: u64 => link_index,
        #[prost(message, optional, tag = "6")]
        certified: Option<CertifiedFrame> => certified,
    },
    Trim [stream] = "6" {
        #[prost(fixed64, tag = "1")]
        epoch: u64 => epoch,
        #[prost(fixed64, tag = "2")]
        through: u64 => position,
        #[prost(fixed64, optional, tag = "3")]
        bookmark: Option<u64> => optional_position,
    },
    MarkReplay [stream] = "28" {
        #[prost(fixed64, tag = "1")]
        epoch: u64 => epoch,
        #[prost(fixed64, tag = "2")]
        through: u64 => position,
        #[prost(fixed64, tag = "3")]
        at: u64 => position,
    },
    Check [stream] = "7" {
        #[prost(fixed64, tag = "1")]
        epoch: u64 => epoch,
    },
    Recover [stream] = "8" {
        #[prost(fixed64, tag = "1")]
        epoch: u64 => epoch,
        #[prost(fixed64, tag = "2")]
        from: u64 => position,
        #[prost(uint32, tag = "3")]
        max: u32 => copy,
    },
    Read [stream] = "9" {
        #[prost(fixed64, tag = "1")]
        from: u64 => position,
        #[prost(uint32, tag = "2")]
        max: u32 => copy,
        #[prost(uint32, tag = "3")]
        wait_ms: u32 => copy,
    },
    StageOriginal [stream] = "13" {
        #[prost(bytes = "bytes", tag = "1")]
        original: Bytes => original,
        #[prost(bytes = "bytes", tag = "2")]
        payload: Bytes => clone,
    },
    SampleClock [stream] = "29" {
        #[prost(bytes = "bytes", tag = "1")]
        challenge: Bytes => challenge,
    },
    List [cursor] = "17" {
        #[prost(bytes = "bytes", tag = "1")]
        member: Bytes => keeper,
        #[prost(uint32, tag = "2")]
        max: u32 => copy,
    },
    Join [stream] = "19" {
        #[prost(message, optional, tag = "1")]
        authority: Option<AuthorityFrame> => authority,
    },
    Chain [stream] = "20" {
        #[prost(fixed64, tag = "1")]
        from: u64 => link_index,
    },
    Leaves [stream] = "21" {
        #[prost(fixed64, tag = "1")]
        from: u64 => position,
        #[prost(uint32, tag = "2")]
        max: u32 => copy,
    },
    Path [stream] = "22" {
        #[prost(fixed64, tag = "1")]
        at: u64 => position,
        #[prost(fixed64, tag = "2")]
        size: u64 => position,
    },
    Consistency [stream] = "23" {
        #[prost(fixed64, tag = "1")]
        earlier: u64 => position,
        #[prost(fixed64, tag = "2")]
        later: u64 => position,
    },
    Discard [stream] = "24" {
        #[prost(message, optional, tag = "1")]
        authority: Option<AuthorityFrame> => authority,
    },
    Damaged [cursor] = "30" {
        #[prost(uint32, tag = "1")]
        max: u32 => copy,
    },
    FinishPublication [stream] = "32" {
        #[prost(fixed64, tag = "1")]
        epoch: u64 => epoch,
        #[prost(bytes = "bytes", tag = "2")]
        proposal: Bytes => id,
        #[prost(message, optional, tag = "3")]
        published: Option<CertificateFrame> => certificate,
        #[prost(bytes = "bytes", repeated, tag = "4")]
        records: Vec<Bytes> => clone,
    },
    Restore [stream] = "31" {
        #[prost(fixed64, tag = "1")]
        at: u64 => position,
        #[prost(bytes = "bytes", tag = "2")]
        record: Bytes => clone,
    },
}

#[derive(Clone, Message)]
struct ReplyFrame {
    #[prost(
        oneof = "ReplyBody",
        tags = "1, 2, 3, 4, 5, 6, 7, 10, 12, 15, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28"
    )]
    body: Option<ReplyBody>,
    /// A `Reply::Envelope`. Exclusive with `body`.
    #[prost(message, repeated, tag = "11")]
    envelope: Vec<ReplyFrame>,
}

#[derive(Clone, prost::Oneof)]
enum ReplyBody {
    #[prost(message, tag = "1")]
    Created(Empty),
    #[prost(message, tag = "2")]
    Sealed(SealedFrame),
    #[prost(message, tag = "3")]
    Synced(SyncedFrame),
    #[prost(message, tag = "4")]
    Appended(AppendedFrame),
    #[prost(message, tag = "5")]
    Trimmed(TrimmedFrame),
    #[prost(message, tag = "6")]
    Checked(View),
    #[prost(message, tag = "7")]
    Records(ReplyRecords),
    #[prost(message, tag = "10")]
    Refused(RefusalFrame),
    #[prost(message, tag = "12")]
    OriginalSample(TimedReply),
    #[prost(message, tag = "15")]
    Listed(Listing),
    #[prost(message, tag = "17")]
    Joined(Empty),
    #[prost(message, tag = "18")]
    Entries(EntriesFrame),
    #[prost(message, tag = "19")]
    Chain(ChainFrame),
    #[prost(message, tag = "20")]
    Leaves(LeavesFrame),
    #[prost(message, tag = "21")]
    Path(PathFrame),
    #[prost(message, tag = "22")]
    Consistency(ConsistencyFrame),
    #[prost(message, tag = "23")]
    Discarded(Empty),
    #[prost(message, tag = "24")]
    Enrollment(EnrollmentFrame),
    #[prost(message, tag = "25")]
    HeadShare(CertificateFrame),
    #[prost(message, tag = "26")]
    ClockSample(ClockSampleFrame),
    #[prost(message, tag = "27")]
    Damaged(DamagedListing),
    #[prost(message, tag = "28")]
    Restored(Empty),
}

#[derive(Clone, Message)]
struct ClockSampleFrame {
    #[prost(bytes = "bytes", tag = "1")]
    sample: Bytes,
}

/// A keeper's roster entry and its admission over the member.
#[derive(Clone, Message)]
struct EnrollmentFrame {
    #[prost(bytes = "bytes", tag = "1")]
    keeper: Bytes,
    #[prost(bytes = "bytes", tag = "2")]
    key: Bytes,
    #[prost(bytes = "bytes", optional, tag = "3")]
    attestation: Option<Bytes>,
    #[prost(string, tag = "4")]
    zone: String,
    #[prost(message, optional, tag = "5")]
    admission: Option<ShareFrame>,
}

#[derive(Clone, Message)]
struct SealedFrame {
    #[prost(message, optional, tag = "1")]
    view: Option<View>,
    /// This keeper's share of each statement, with the statement.
    #[prost(message, repeated, tag = "2")]
    shares: Vec<CertificateFrame>,
}

#[derive(Clone, Message)]
struct SyncedFrame {
    #[prost(fixed64, tag = "1")]
    tail: u64,
    /// This keeper's share of each statement, with the statement.
    #[prost(message, repeated, tag = "2")]
    shares: Vec<CertificateFrame>,
    #[prost(message, optional, tag = "3")]
    admission: Option<ShareFrame>,
}

#[derive(Clone, Message)]
struct AppendedFrame {
    #[prost(fixed64, tag = "1")]
    tail: u64,
    #[prost(fixed64, tag = "2")]
    chain_tail: u64,
    /// This keeper's share of each statement, with the statement.
    #[prost(message, repeated, tag = "3")]
    shares: Vec<CertificateFrame>,
    #[prost(message, optional, tag = "4")]
    admission: Option<ShareFrame>,
}

#[derive(Clone, Message)]
struct EntriesFrame {
    #[prost(fixed64, tag = "1")]
    floor: u64,
    #[prost(message, repeated, tag = "2")]
    entries: Vec<EntryFrame>,
    #[prost(fixed64, tag = "3")]
    head: u64,
}

#[derive(Clone, Message)]
struct ChainFrame {
    #[prost(bytes = "bytes", tag = "1")]
    genesis: Bytes,
    #[prost(message, repeated, tag = "2")]
    links: Vec<CertifiedLinkFrame>,
    #[prost(message, repeated, tag = "3")]
    roster: Vec<CertifiedLinkFrame>,
}

#[derive(Clone, Message)]
struct LeavesFrame {
    #[prost(message, repeated, tag = "1")]
    leaves: Vec<LeafFrame>,
}

#[derive(Clone, Message)]
struct PathFrame {
    #[prost(message, optional, tag = "1")]
    leaf: Option<LeafFrame>,
    #[prost(bytes = "bytes", repeated, tag = "2")]
    path: Vec<Bytes>,
}

#[derive(Clone, Message)]
struct ConsistencyFrame {
    #[prost(bytes = "bytes", tag = "1")]
    root: Bytes,
    #[prost(bytes = "bytes", repeated, tag = "2")]
    path: Vec<Bytes>,
}

#[derive(Clone, Message)]
struct Listing {
    #[prost(message, repeated, tag = "1")]
    streams: Vec<Listed>,
}

#[derive(Clone, Message)]
struct Listed {
    #[prost(bytes = "bytes", tag = "1")]
    stream: Bytes,
    #[prost(bytes = "bytes", repeated, tag = "2")]
    ensemble: Vec<Bytes>,
}

#[derive(Clone, Message)]
struct DamagedListing {
    #[prost(message, repeated, tag = "1")]
    streams: Vec<DamagedStream>,
}

#[derive(Clone, Message)]
struct DamagedStream {
    #[prost(bytes = "bytes", tag = "1")]
    stream: Bytes,
    #[prost(fixed64, repeated, tag = "2")]
    positions: Vec<u64>,
}

#[derive(Clone, Message)]
struct TimedReply {
    #[prost(bytes = "bytes", tag = "1")]
    evidence: Bytes,
    #[prost(bytes = "bytes", tag = "2")]
    payload: Bytes,
}

#[derive(Clone, Message)]
struct Position {
    #[prost(fixed64, tag = "1")]
    lsn: u64,
}

#[derive(Clone, Message)]
struct TrimmedFrame {
    #[prost(fixed64, tag = "1")]
    floor: u64,
    #[prost(fixed64, optional, tag = "2")]
    bookmark: Option<u64>,
}

#[derive(Clone, Message)]
struct ReplyRecords {
    #[prost(fixed64, tag = "1")]
    floor: u64,
    #[prost(message, repeated, tag = "2")]
    records: Vec<Record>,
    #[prost(fixed64, tag = "3")]
    head: u64,
}

#[derive(Clone, Message)]
struct RefusalFrame {
    #[prost(
        oneof = "RefusalBody",
        tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15"
    )]
    body: Option<RefusalBody>,
}

#[derive(Clone, prost::Oneof)]
enum RefusalBody {
    #[prost(message, tag = "1")]
    Fenced(Position),
    #[prost(message, tag = "2")]
    NotSynced(Empty),
    #[prost(message, tag = "3")]
    Gap(Position),
    #[prost(message, tag = "4")]
    Conflict(Position),
    #[prost(message, tag = "5")]
    BelowFloor(Position),
    #[prost(message, tag = "6")]
    AboveHead(Position),
    #[prost(message, tag = "7")]
    Full(Position),
    #[prost(message, tag = "8")]
    TooLarge(RefusalTooLarge),
    #[prost(message, tag = "9")]
    NotFound(Empty),
    #[prost(message, tag = "10")]
    Deleted(Empty),
    #[prost(message, tag = "11")]
    Unauthorized(Empty),
    #[prost(message, tag = "13")]
    Stale(RefusalStale),
    #[prost(message, tag = "14")]
    Departed(Empty),
    #[prost(message, tag = "15")]
    Busy(Empty),
}

#[derive(Clone, Message)]
struct RefusalTooLarge {
    #[prost(uint32, tag = "1")]
    max: u32,
}

#[derive(Clone, Message)]
struct RefusalStale {
    #[prost(message, repeated, tag = "1")]
    links: Vec<CertifiedLinkFrame>,
}

impl From<&Reply> for ReplyFrame {
    fn from(value: &Reply) -> Self {
        let body = match value {
            Reply::Created => ReplyBody::Created(Empty {}),
            Reply::Joined => ReplyBody::Joined(Empty {}),
            Reply::Sealed { view, shares } => ReplyBody::Sealed(SealedFrame {
                view: Some(encode_view(view)),
                shares: shares.iter().map(encode_certificate).collect(),
            }),
            Reply::Synced {
                tail,
                shares,
                admission,
            } => ReplyBody::Synced(SyncedFrame {
                tail: tail.0,
                shares: shares.iter().map(encode_certificate).collect(),
                admission: admission.as_ref().map(encode_share),
            }),
            Reply::Appended {
                tail,
                chain_tail,
                shares,
                admission,
            } => ReplyBody::Appended(AppendedFrame {
                tail: tail.0,
                chain_tail: chain_tail.0,
                shares: shares.iter().map(encode_certificate).collect(),
                admission: admission.as_ref().map(encode_share),
            }),
            Reply::Trimmed { floor, bookmark } => ReplyBody::Trimmed(TrimmedFrame {
                floor: floor.0,
                bookmark: bookmark.map(|lsn| lsn.0),
            }),
            Reply::Checked(view) => ReplyBody::Checked(encode_view(view)),
            Reply::HeadShare(share) => ReplyBody::HeadShare(encode_certificate(share)),
            Reply::Records {
                floor,
                records,
                head,
            } => ReplyBody::Records(ReplyRecords {
                floor: floor.0,
                records: records
                    .iter()
                    .map(|(lsn, payload)| Record {
                        lsn: lsn.0,
                        payload: payload.clone(),
                    })
                    .collect(),
                head: head.0,
            }),
            Reply::Entries {
                floor,
                entries,
                head,
            } => ReplyBody::Entries(EntriesFrame {
                floor: floor.0,
                entries: encode_entries(entries),
                head: head.0,
            }),
            Reply::Chain {
                genesis,
                links,
                roster,
            } => ReplyBody::Chain(ChainFrame {
                genesis: genesis.as_bytes().clone(),
                links: encode_links(links),
                roster: encode_links(roster),
            }),
            Reply::Leaves { leaves } => ReplyBody::Leaves(LeavesFrame {
                leaves: encode_leaves(leaves),
            }),
            Reply::Path { leaf, path } => ReplyBody::Path(PathFrame {
                leaf: Some(encode_leaf(leaf)),
                path: encode_path(path),
            }),
            Reply::Consistency { root, path } => ReplyBody::Consistency(ConsistencyFrame {
                root: Bytes::copy_from_slice(root),
                path: encode_path(path),
            }),
            Reply::OriginalSample(sample) => ReplyBody::OriginalSample(TimedReply {
                evidence: Bytes::copy_from_slice(&sample.encode()),
                payload: Bytes::new(),
            }),
            Reply::ClockSample(sample) => ReplyBody::ClockSample(ClockSampleFrame {
                sample: Bytes::copy_from_slice(&sample.encode()),
            }),
            Reply::Discarded => ReplyBody::Discarded(Empty {}),
            Reply::Damaged { streams } => ReplyBody::Damaged(DamagedListing {
                streams: streams
                    .iter()
                    .map(|(stream, positions)| DamagedStream {
                        stream: encode_id(stream.0),
                        positions: positions.iter().map(|at| at.0).collect(),
                    })
                    .collect(),
            }),
            Reply::Restored => ReplyBody::Restored(Empty {}),
            Reply::Enrollment {
                enrolled,
                admission,
            } => ReplyBody::Enrollment(EnrollmentFrame {
                keeper: encode_id(enrolled.member.keeper.0),
                key: Bytes::copy_from_slice(&enrolled.member.key),
                attestation: enrolled
                    .member
                    .attestation
                    .map(|key| Bytes::copy_from_slice(&key)),
                zone: enrolled.zone.clone(),
                admission: Some(encode_share(admission)),
            }),
            Reply::Listed { streams } => ReplyBody::Listed(Listing {
                streams: streams
                    .iter()
                    .map(|(stream, ensemble)| Listed {
                        stream: encode_id(stream.0),
                        ensemble: encode_ensemble(ensemble),
                    })
                    .collect(),
            }),
            Reply::Refused(refusal) => ReplyBody::Refused(RefusalFrame::from(refusal)),
            Reply::Envelope(replies) => {
                return Self {
                    body: None,
                    envelope: replies.iter().map(Self::from).collect(),
                };
            }
        };
        Self {
            body: Some(body),
            envelope: Vec::new(),
        }
    }
}

impl TryFrom<ReplyFrame> for Reply {
    type Error = io::Error;

    fn try_from(frame: ReplyFrame) -> io::Result<Self> {
        if !frame.envelope.is_empty() {
            if frame.body.is_some()
                || frame
                    .envelope
                    .iter()
                    .any(|reply| !reply.envelope.is_empty())
            {
                return Err(invalid("malformed keeper envelope"));
            }
            return frame
                .envelope
                .into_iter()
                .map(Self::try_from)
                .collect::<io::Result<_>>()
                .map(Self::Envelope);
        }
        Ok(
            match frame
                .body
                .ok_or_else(|| invalid("missing keeper message variant"))?
            {
                ReplyBody::Created(_) => Self::Created,
                ReplyBody::Joined(_) => Self::Joined,
                ReplyBody::Sealed(body) => Self::Sealed {
                    view: decode_view(body.view.ok_or_else(|| invalid("missing sealed view"))?)?,
                    shares: decode_certificates(body.shares)?,
                },
                ReplyBody::Synced(body) => Self::Synced {
                    tail: Lsn(body.tail),
                    shares: decode_certificates(body.shares)?,
                    admission: body.admission.map(decode_share).transpose()?,
                },
                ReplyBody::Appended(body) => Self::Appended {
                    tail: Lsn(body.tail),
                    chain_tail: LinkIndex(body.chain_tail),
                    shares: decode_certificates(body.shares)?,
                    admission: body.admission.map(decode_share).transpose()?,
                },
                ReplyBody::Trimmed(body) => Self::Trimmed {
                    floor: Lsn(body.floor),
                    bookmark: body.bookmark.map(Lsn),
                },
                ReplyBody::Checked(body) => Self::Checked(decode_view(body)?),
                ReplyBody::HeadShare(body) => {
                    let share = decode_certificate(body)?;
                    if share.statement.head().is_none() || share.shares.len() != 1 {
                        return Err(invalid("expected one share of a published head"));
                    }
                    Self::HeadShare(share)
                }
                ReplyBody::Records(body) => Self::Records {
                    floor: Lsn(body.floor),
                    records: body
                        .records
                        .into_iter()
                        .map(|record| (Lsn(record.lsn), record.payload))
                        .collect(),
                    head: Lsn(body.head),
                },
                ReplyBody::Entries(body) => Self::Entries {
                    floor: Lsn(body.floor),
                    entries: decode_entries(body.entries)?,
                    head: Lsn(body.head),
                },
                ReplyBody::Chain(body) => Self::Chain {
                    genesis: Genesis::new(body.genesis),
                    links: decode_links(body.links)?,
                    roster: decode_links(body.roster)?,
                },
                ReplyBody::Leaves(body) => Self::Leaves {
                    leaves: decode_leaves(body.leaves)?,
                },
                ReplyBody::Path(body) => Self::Path {
                    leaf: decode_leaf(body.leaf.ok_or_else(|| invalid("missing path leaf"))?)?,
                    path: decode_path(body.path)?,
                },
                ReplyBody::Consistency(body) => Self::Consistency {
                    root: decode_digest(&body.root)?,
                    path: decode_path(body.path)?,
                },
                ReplyBody::OriginalSample(body) if body.payload.is_empty() => Self::OriginalSample(
                    TimedSample::decode(&body.evidence)
                        .ok_or_else(|| invalid("invalid timed sample"))?,
                ),
                ReplyBody::OriginalSample(_) => {
                    return Err(invalid("unexpected timed sample payload"));
                }
                ReplyBody::ClockSample(body) => Self::ClockSample(
                    ClockSample::decode(&body.sample)
                        .ok_or_else(|| invalid("invalid clock sample"))?,
                ),
                ReplyBody::Discarded(_) => Self::Discarded,
                ReplyBody::Damaged(body) => Self::Damaged {
                    streams: body
                        .streams
                        .into_iter()
                        .map(|damaged| {
                            if damaged.positions.len() > DAMAGED_PER_STREAM {
                                return Err(invalid("too many damaged positions"));
                            }
                            Ok((
                                StreamId(decode_id(&damaged.stream)?),
                                damaged.positions.into_iter().map(Lsn).collect(),
                            ))
                        })
                        .collect::<io::Result<_>>()?,
                },
                ReplyBody::Restored(_) => Self::Restored,
                ReplyBody::Enrollment(body) => {
                    let key = |bytes: &[u8]| -> io::Result<[u8; 32]> {
                        bytes
                            .try_into()
                            .map_err(|_| invalid("invalid enrollment key"))
                    };
                    let keeper = KeeperId(decode_id(&body.keeper)?);
                    if keeper.0 == 0 || body.zone.is_empty() || body.zone.len() > u8::MAX as usize {
                        return Err(invalid("invalid enrollment"));
                    }
                    Self::Enrollment {
                        enrolled: journal_history::Enrolled {
                            member: journal_history::Member {
                                keeper,
                                key: key(&body.key)?,
                                attestation: body.attestation.as_deref().map(key).transpose()?,
                            },
                            zone: body.zone,
                        },
                        admission: decode_share(
                            body.admission
                                .ok_or_else(|| invalid("missing enrollment admission"))?,
                        )?,
                    }
                }
                ReplyBody::Listed(body) => Self::Listed {
                    streams: body
                        .streams
                        .into_iter()
                        .map(|listed| {
                            Ok((
                                StreamId(decode_id(&listed.stream)?),
                                decode_ensemble(listed.ensemble)?,
                            ))
                        })
                        .collect::<io::Result<_>>()?,
                },
                ReplyBody::Refused(body) => Self::Refused(Refusal::try_from(body)?),
            },
        )
    }
}

impl From<&Refusal> for RefusalFrame {
    fn from(value: &Refusal) -> Self {
        let body = match value {
            Refusal::Fenced { promised } => RefusalBody::Fenced(Position { lsn: promised.0 }),
            Refusal::NotSynced => RefusalBody::NotSynced(Empty {}),
            Refusal::Gap { head } => RefusalBody::Gap(Position { lsn: head.0 }),
            Refusal::Conflict { head } => RefusalBody::Conflict(Position { lsn: head.0 }),
            Refusal::BelowFloor { floor } => RefusalBody::BelowFloor(Position { lsn: floor.0 }),
            Refusal::AboveHead { head } => RefusalBody::AboveHead(Position { lsn: head.0 }),
            Refusal::Full { floor } => RefusalBody::Full(Position { lsn: floor.0 }),
            Refusal::TooLarge { max } => RefusalBody::TooLarge(RefusalTooLarge { max: *max }),
            Refusal::NotFound => RefusalBody::NotFound(Empty {}),
            Refusal::Deleted => RefusalBody::Deleted(Empty {}),
            Refusal::Unauthorized => RefusalBody::Unauthorized(Empty {}),
            Refusal::Stale { links } => RefusalBody::Stale(RefusalStale {
                links: encode_links(links),
            }),
            Refusal::Departed => RefusalBody::Departed(Empty {}),
            Refusal::Busy => RefusalBody::Busy(Empty {}),
        };
        Self { body: Some(body) }
    }
}

impl TryFrom<RefusalFrame> for Refusal {
    type Error = io::Error;

    fn try_from(frame: RefusalFrame) -> io::Result<Self> {
        Ok(
            match frame
                .body
                .ok_or_else(|| invalid("missing keeper message variant"))?
            {
                RefusalBody::Fenced(body) => Self::Fenced {
                    promised: Epoch(body.lsn),
                },
                RefusalBody::NotSynced(_) => Self::NotSynced,
                RefusalBody::Gap(body) => Self::Gap {
                    head: Lsn(body.lsn),
                },
                RefusalBody::Conflict(body) => Self::Conflict {
                    head: Lsn(body.lsn),
                },
                RefusalBody::BelowFloor(body) => Self::BelowFloor {
                    floor: Lsn(body.lsn),
                },
                RefusalBody::AboveHead(body) => Self::AboveHead {
                    head: Lsn(body.lsn),
                },
                RefusalBody::Full(body) => Self::Full {
                    floor: Lsn(body.lsn),
                },
                RefusalBody::TooLarge(body) => Self::TooLarge { max: body.max },
                RefusalBody::NotFound(_) => Self::NotFound,
                RefusalBody::Deleted(_) => Self::Deleted,
                RefusalBody::Unauthorized(_) => Self::Unauthorized,
                RefusalBody::Stale(body) => Self::Stale {
                    links: decode_links(body.links)?,
                },
                RefusalBody::Departed(_) => Self::Departed,
                RefusalBody::Busy(_) => Self::Busy,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use journal_history::{LinkKind, Member, TreeHead};

    use super::*;
    use crate::stream::timed::TimedOrigin;

    fn share(keeper: u128) -> Share {
        Share {
            keeper: KeeperId(keeper),
            round_size: 3,
            index: 1,
            path: vec![[1; 32], [2; 32]],
            signature: [keeper as u8; 64],
        }
    }

    fn link(stream: StreamId) -> Link {
        Link {
            stream,
            index: LinkIndex(2),
            previous: [3; 32],
            epoch: Epoch(4),
            at: Lsn(5),
            kind: LinkKind::Reconfigure {
                slot: 1,
                member: Member {
                    keeper: KeeperId(9),
                    key: [9; 32],
                    attestation: Some([8; 32]),
                },
                admission: share(9),
            },
        }
    }

    fn certified_link(stream: StreamId) -> CertifiedLink {
        CertifiedLink {
            link: link(stream),
            shares: vec![share(1), share(2)],
        }
    }

    fn certificate(stream: StreamId) -> Certificate {
        Certificate {
            statement: Statement::Head(TreeHead {
                stream,
                size: 5,
                root: [4; 32],
                link: LinkIndex(2),
                digest: [5; 32],
            }),
            shares: vec![share(1), share(3)],
        }
    }

    /// One keeper's share of a head statement.
    fn signed(stream: StreamId, keeper: u128) -> Certificate {
        Certificate {
            shares: vec![share(keeper)],
            ..certificate(stream)
        }
    }

    fn authority(stream: StreamId) -> Authority {
        Authority {
            journal: vec![certified_link(StreamId(1))],
            genesis: Genesis::new(Bytes::from_static(b"genesis")),
            links: vec![certified_link(stream)],
        }
    }

    fn leaf(stream: StreamId, timed: bool) -> Leaf {
        Leaf {
            stream,
            at: Lsn(3),
            writer_epoch: Epoch(2),
            payload_sha256: [6; 32],
            timing: timed.then_some(Timing {
                exclusive_cutoff_micros: 20,
                receiver_certificate_sha256: [7; 32],
                quorum_sync_upper_micros: -1,
                evidence_sha256: [8; 32],
            }),
        }
    }

    fn evidence(stream: StreamId) -> Arc<TimedEvidence> {
        let sample = TimedSample {
            upper_micros: 10,
            signature: [1; 64],
        };
        Arc::new(TimedEvidence {
            origin: TimedOrigin {
                original: TimedOriginal {
                    stream,
                    epoch: Epoch(2),
                    at: Lsn(4),
                    payload_sha256: [2; 32],
                    exclusive_cutoff_micros: 20,
                    receiver_certificate_sha256: [3; 32],
                },
                staging: [KeeperId(1), KeeperId(2)],
            },
            samples: [sample, sample],
        })
    }

    fn view(stream: StreamId) -> StreamView {
        StreamView {
            promised: Some((
                Epoch(2),
                Identity::from_static("urn:logkeeper:client:1"),
                17,
            )),
            synced: Some(Epoch(2)),
            tail: Lsn(2),
            floor: Lsn(1),
            bookmark: Some(Lsn(1)),
            replay: Some(ReplayBookmark {
                through: Lsn(0),
                at: Lsn(1),
            }),
            retained_bytes: Some(51),
            head: Lsn(1),
            chain_tail: LinkIndex(3),
            chain_head: LinkIndex(2),
            certified: Some(certificate(stream)),
            ledger_complete: true,
            idle_ms: 1500,
            can_finish_publication: true,
        }
    }

    fn requests(stream: StreamId) -> Vec<Request> {
        let epoch = Epoch(2);
        let entries = vec![
            Entry::Records(vec![Bytes::new(), Bytes::from_static(b"record")]),
            Entry::Link(link(stream)),
            Entry::Timed {
                evidence: evidence(stream),
                payload: Bytes::from_static(b"timed"),
            },
        ];
        let certified = Some(Certified {
            head: certificate(stream),
            links: vec![certified_link(stream)],
        });
        let genesis = Genesis::new(Bytes::from_static(b"genesis bytes"));
        vec![
            Request::Create {
                genesis,
                roster: vec![certified_link(stream)],
            },
            Request::Join {
                stream,
                authority: authority(stream),
            },
            Request::Seal {
                stream,
                epoch,
                proposal: 17,
                chain_head: LinkIndex(2),
                certified: certified.clone(),
            },
            Request::Seal {
                stream,
                epoch,
                proposal: 17,
                chain_head: LinkIndex(0),
                certified: None,
            },
            Request::Prepare {
                stream,
                epoch,
                proposal: 17,
                chain_head: LinkIndex(2),
                certified: certified.clone(),
            },
            Request::Sync {
                stream,
                epoch,
                from: Lsn(1),
                floor: Lsn(1),
                bookmark: Some(Lsn(2)),
                replay: Some(ReplayBookmark {
                    through: Lsn(1),
                    at: Lsn(2),
                }),
                entries: entries.clone(),
                leaves: vec![leaf(stream, false), leaf(stream, true)],
                head: Lsn(2),
                chain_head: LinkIndex(1),
                complete: true,
                certified: certified.clone(),
            },
            Request::Append {
                stream,
                epoch,
                at: Lsn(1),
                entries,
                head: Lsn(1),
                chain_head: LinkIndex(1),
                certified,
            },
            Request::Append {
                stream,
                epoch,
                at: Lsn(3),
                entries: Vec::new(),
                head: Lsn(2),
                chain_head: LinkIndex(0),
                certified: None,
            },
            Request::Trim {
                stream,
                epoch,
                through: Lsn(1),
                bookmark: Some(Lsn(2)),
            },
            Request::Check { stream, epoch },
            Request::HeadShare { stream },
            Request::FinishPublication {
                stream,
                epoch,
                proposal: 7,
                published: signed(stream, 1),
                records: vec![Bytes::from_static(b"record")],
            },
            Request::Recover {
                stream,
                epoch,
                from: Lsn(1),
                max: 5,
            },
            Request::Read {
                stream,
                from: Lsn(1),
                max: 5,
                wait_ms: 10,
            },
            Request::Chain {
                stream,
                from: LinkIndex(1),
            },
            Request::Leaves {
                stream,
                from: Lsn(1),
                max: 64,
            },
            Request::Path {
                stream,
                at: Lsn(2),
                size: Lsn(5),
            },
            Request::Consistency {
                stream,
                earlier: Lsn(2),
                later: Lsn(5),
            },
            Request::StageOriginal {
                stream,
                original: evidence(stream).origin.original,
                payload: Bytes::from_static(b"timed"),
            },
            Request::SampleClock {
                stream,
                challenge: [9; 32],
            },
            Request::List {
                cursor: stream,
                member: KeeperId(3),
                max: 64,
            },
            Request::Discard {
                stream,
                authority: authority(stream),
            },
            Request::Damaged {
                cursor: stream,
                max: 64,
            },
            Request::Restore {
                stream,
                at: Lsn(4),
                record: Bytes::from_static(b"restored"),
            },
            Request::Enrollment,
        ]
    }

    fn replies(stream: StreamId) -> Vec<Reply> {
        vec![
            Reply::Created,
            Reply::Joined,
            Reply::Sealed {
                view: view(stream),
                shares: vec![signed(stream, 1)],
            },
            Reply::Synced {
                tail: Lsn(2),
                shares: vec![signed(stream, 1), signed(stream, 2)],
                admission: Some(share(4)),
            },
            Reply::Synced {
                tail: Lsn(2),
                shares: Vec::new(),
                admission: None,
            },
            Reply::Appended {
                tail: Lsn(2),
                chain_tail: LinkIndex(1),
                shares: vec![signed(stream, 2)],
                admission: Some(share(4)),
            },
            Reply::Trimmed {
                floor: Lsn(1),
                bookmark: Some(Lsn(2)),
            },
            Reply::Checked(view(stream)),
            Reply::HeadShare(signed(stream, 1)),
            Reply::Records {
                floor: Lsn(1),
                records: vec![(Lsn(1), Bytes::from_static(b"record"))],
                head: Lsn(1),
            },
            Reply::Entries {
                floor: Lsn(1),
                entries: vec![
                    Entry::Records(vec![Bytes::from_static(b"record")]),
                    Entry::Link(link(stream)),
                ],
                head: Lsn(1),
            },
            Reply::Chain {
                genesis: Genesis::new(Bytes::from_static(b"genesis")),
                links: vec![certified_link(stream)],
                roster: vec![certified_link(StreamId(0))],
            },
            Reply::Leaves {
                leaves: vec![leaf(stream, true)],
            },
            Reply::Path {
                leaf: leaf(stream, false),
                path: vec![[1; 32]],
            },
            Reply::Consistency {
                root: [2; 32],
                path: vec![[3; 32], [4; 32]],
            },
            Reply::OriginalSample(evidence(stream).samples[0]),
            Reply::Listed {
                streams: vec![(stream, [KeeperId(1), KeeperId(2), KeeperId(3)])],
            },
            Reply::ClockSample(ClockSample {
                lower_micros: 10,
                upper_micros: 12,
                signature: [8; 64],
            }),
            Reply::Discarded,
            Reply::Damaged {
                streams: vec![(stream, vec![Lsn(2), Lsn(9)]), (StreamId(7), vec![Lsn(1)])],
            },
            Reply::Restored,
            Reply::Enrollment {
                enrolled: journal_history::Enrolled {
                    member: journal_history::Member {
                        keeper: KeeperId(4),
                        key: [5; 32],
                        attestation: Some([6; 32]),
                    },
                    zone: "zone-a".to_owned(),
                },
                admission: share(4),
            },
        ]
    }

    fn refusals(stream: StreamId) -> Vec<Refusal> {
        vec![
            Refusal::Fenced { promised: Epoch(2) },
            Refusal::NotSynced,
            Refusal::Gap { head: Lsn(2) },
            Refusal::Conflict { head: Lsn(2) },
            Refusal::BelowFloor { floor: Lsn(1) },
            Refusal::AboveHead { head: Lsn(1) },
            Refusal::Full { floor: Lsn(1) },
            Refusal::TooLarge { max: 10 },
            Refusal::NotFound,
            Refusal::Deleted,
            Refusal::Unauthorized,
            Refusal::Stale {
                links: vec![certified_link(stream)],
            },
            Refusal::Departed,
            Refusal::Busy,
        ]
    }

    #[test]
    fn round_trips_every_keeper_message() {
        let stream = StreamId(6);
        for request in requests(stream) {
            let body = encode_request(&request).unwrap();
            assert_eq!(decode_request(body.clone()).unwrap(), request);
            assert_eq!(
                encode_wal_request_after(&request, |len| Ok(Vec::with_capacity(len))).unwrap(),
                body
            );
            assert_eq!(decode_wal_request(body.clone()).unwrap(), request);
            assert!(
                decode_request(body.slice(..body.len() - 1)).is_err(),
                "decoded a truncated {request:?}"
            );
        }
        for reply in replies(stream)
            .into_iter()
            .chain(refusals(stream).into_iter().map(Reply::Refused))
        {
            let body = encode_reply(&reply).unwrap();
            assert_eq!(decode_reply(body.clone()).unwrap(), reply);
            assert!(
                decode_reply(body.slice(..body.len() - 1)).is_err(),
                "decoded a truncated {reply:?}"
            );
        }
        let stored = CheckpointStream {
            view: view(stream),
            chain: CheckpointChain {
                genesis: Genesis::new(Bytes::from_static(b"genesis bytes")),
                links: vec![certified_link(stream)],
                roster: vec![certified_link(StreamId(0))],
            },
            staged: vec![certified_link(stream)],
            departed: true,
        };
        assert_eq!(
            decode_checkpoint_stream(encode_checkpoint_stream(&stored).unwrap()).unwrap(),
            stored
        );
        assert!(
            decode_reply(Bytes::from_static(&[0, 0])).is_err(),
            "accepted trailing reply bytes"
        );
    }

    #[test]
    fn a_checkpoint_row_requires_its_genesis() {
        let frame = CheckpointFrame {
            view: Some(encode_view(&view(StreamId(6)))),
            ..CheckpointFrame::default()
        };
        let body = encode(&frame, u32::MAX as usize).unwrap();
        let error = decode_checkpoint_stream(body).unwrap_err();
        assert_eq!(error.to_string(), "checkpoint row without a genesis");
    }

    #[test]
    fn a_create_names_its_genesis_stream() {
        let genesis = Genesis::new(Bytes::from_static(b"genesis bytes"));
        let request = Request::Create {
            genesis: genesis.clone(),
            roster: Vec::new(),
        };
        assert_eq!(stream(&request), genesis.stream_id());
        let mut frame = RequestFrame::from(&request);
        frame.stream = encode_id(genesis.stream_id().0 ^ 1);
        assert!(
            decode_request(encode(&frame, MAX_FRAME_BYTES).unwrap()).is_err(),
            "decoded a create whose frame names another stream"
        );
    }

    #[test]
    fn an_entry_holds_exactly_one_kind() {
        let stream = StreamId(6);
        let link = Bytes::from(link(stream).bytes());
        for entry in [
            EntryFrame::default(),
            EntryFrame {
                records: vec![Bytes::from_static(b"r")],
                link: Some(link.clone()),
                ..EntryFrame::default()
            },
            EntryFrame {
                link: Some(link.slice(1..)),
                ..EntryFrame::default()
            },
        ] {
            let frame = RequestFrame::from(&Request::Append {
                stream,
                epoch: Epoch(1),
                at: Lsn(1),
                entries: Vec::new(),
                head: Lsn(0),
                chain_head: LinkIndex(0),
                certified: None,
            });
            let Some(RequestBody::Append(mut body)) = frame.body.clone() else {
                unreachable!()
            };
            body.entries = vec![entry];
            let frame = RequestFrame {
                body: Some(RequestBody::Append(body)),
                ..frame
            };
            assert!(decode_request(encode(&frame, MAX_FRAME_BYTES).unwrap()).is_err());
        }
        // Wrong-length digests, signatures and IDs never decode.
        let mut reply = ReplyFrame::from(&Reply::Synced {
            tail: Lsn(1),
            shares: vec![signed(StreamId(1), 1)],
            admission: None,
        });
        if let Some(ReplyBody::Synced(body)) = &mut reply.body {
            body.shares[0].shares[0].signature = Bytes::from_static(&[0; 63]);
        }
        assert!(decode_reply(encode(&reply, MAX_FRAME_BYTES).unwrap()).is_err());
        let mut reply = ReplyFrame::from(&Reply::Consistency {
            root: [0; 32],
            path: Vec::new(),
        });
        if let Some(ReplyBody::Consistency(body)) = &mut reply.body {
            body.root = Bytes::from_static(&[0; 31]);
        }
        assert!(decode_reply(encode(&reply, MAX_FRAME_BYTES).unwrap()).is_err());
    }

    #[test]
    fn requires_a_proposal_id_on_seal_and_in_a_promise() {
        for proposal in [Bytes::new(), Bytes::from_static(b"short")] {
            let frame = RequestFrame {
                stream: encode_id(6),
                body: Some(RequestBody::Seal(request::Seal {
                    epoch: 2,
                    proposal: proposal.clone(),
                    chain_head: 0,
                    certified: None,
                })),
                envelope: Vec::new(),
            };
            let view = View {
                promised: Some(Promise {
                    epoch: 2,
                    identity: "urn:logkeeper:client:1".to_owned(),
                    proposal,
                }),
                floor: 1,
                ..View::default()
            };
            assert!(
                decode_request(encode(&frame, MAX_FRAME_BYTES).unwrap()).is_err(),
                "decoded a Seal without a valid proposal ID"
            );
            let reply = ReplyFrame {
                body: Some(ReplyBody::Checked(view.clone())),
                envelope: Vec::new(),
            };
            assert!(
                decode_reply(encode(&reply, MAX_FRAME_BYTES).unwrap()).is_err(),
                "decoded a reply promise without a valid proposal ID"
            );
            let row = CheckpointFrame {
                view: Some(view),
                ..CheckpointFrame::default()
            };
            assert!(
                decode_checkpoint_stream(encode(&row, MAX_FRAME_BYTES).unwrap()).is_err(),
                "decoded a checkpoint promise without a valid proposal ID"
            );
        }
    }

    #[test]
    fn envelopes_round_trip_and_reject_empty_or_nested() {
        let stream = StreamId(6);
        let check = Request::Check {
            stream,
            epoch: Epoch(1),
        };
        let append = Request::Append {
            stream: StreamId(7),
            epoch: Epoch(1),
            at: Lsn(1),
            entries: records_entries(vec![Bytes::from_static(b"record")]),
            head: Lsn(0),
            chain_head: LinkIndex(0),
            certified: None,
        };
        let envelope = Request::Envelope(vec![check.clone(), append]);
        let body = encode_request(&envelope).unwrap();
        assert_eq!(decode_request(body).unwrap(), envelope);
        let replies = Reply::Envelope(vec![
            Reply::Appended {
                tail: Lsn(1),
                chain_tail: LinkIndex(0),
                shares: Vec::new(),
                admission: None,
            },
            Reply::Refused(Refusal::NotFound),
        ]);
        assert_eq!(
            decode_reply(encode_reply(&replies).unwrap()).unwrap(),
            replies
        );
        for malformed in [
            Request::Envelope(Vec::new()),
            Request::Envelope(vec![Request::Envelope(vec![check.clone()])]),
        ] {
            assert!(encode_request(&malformed).is_err(), "encoded {malformed:?}");
        }
        assert!(
            encode_request(&Request::Envelope(vec![
                check.clone();
                MAX_ENVELOPE_REQUESTS + 1
            ]))
            .is_err()
        );
        assert!(encode_reply(&Reply::Envelope(Vec::new())).is_err());
        assert!(encode_reply(&Reply::Envelope(vec![replies.clone()])).is_err());
        // Hand-built frames that the encoder refuses must not decode either.
        let nested = RequestFrame {
            stream: Bytes::new(),
            body: None,
            envelope: vec![RequestFrame::from(&Request::Envelope(vec![check.clone()]))],
        };
        let mixed = RequestFrame {
            envelope: vec![RequestFrame::from(&check)],
            ..RequestFrame::from(&check)
        };
        let oversized = RequestFrame {
            stream: Bytes::new(),
            body: None,
            envelope: vec![RequestFrame::from(&check); MAX_ENVELOPE_REQUESTS + 1],
        };
        for frame in [nested, mixed, oversized] {
            assert!(decode_request(encode(&frame, MAX_FRAME_BYTES).unwrap()).is_err());
        }
        let nested = ReplyFrame {
            body: None,
            envelope: vec![ReplyFrame::from(&replies)],
        };
        assert!(decode_reply(encode(&nested, MAX_FRAME_BYTES).unwrap()).is_err());
        assert_eq!(
            enveloped_request_len(&check),
            encode_request(&Request::Envelope(vec![check.clone()]))
                .unwrap()
                .len()
        );
    }

    #[test]
    fn frames_are_limited() {
        let stream = StreamId(6);
        let oversized = Request::Append {
            stream,
            epoch: Epoch(1),
            at: Lsn(1),
            entries: records_entries(vec![Bytes::from(vec![0; MAX_FRAME_BYTES])]),
            head: Lsn(0),
            chain_head: LinkIndex(0),
            certified: None,
        };
        assert!(encode_request(&oversized).is_err());
        let oversized = Reply::Records {
            floor: Lsn(1),
            records: vec![(Lsn(1), Bytes::from(vec![0; MAX_FRAME_BYTES]))],
            head: Lsn(1),
        };
        assert!(encode_reply(&oversized).is_err());
        assert!(decode_request(Bytes::new()).is_err());
        assert!(decode_request(Bytes::from(vec![0; MAX_FRAME_BYTES + 1])).is_err());
        assert!(decode_reply(Bytes::new()).is_err());
    }

    #[tokio::test]
    async fn framing_rejects_an_oversized_length_before_reading_the_body() {
        use tokio::io::AsyncWriteExt;
        let (mut writer, mut reader) = tokio::io::duplex(64);
        writer.write_u32(MAX_FRAME_BYTES as u32 + 1).await.unwrap();
        assert_eq!(
            read_frame(&mut reader).await.unwrap_err().to_string(),
            "invalid keeper frame length"
        );
    }
}
