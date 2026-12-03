//! Kernel protocol values: the only keeper wire (`docs/endgame/IMPLEMENTATION.md` §3).
//!
//! No message carries the caller's identity as proof. The keeper takes the
//! caller (`kernel::Caller`: key digest, role, scope) from the authenticated
//! mTLS peer and checks every ballot's `identity` against it.

use crate::stream::Body;
use bytes::Bytes;
use journal_contract::BoxFuture;
use journal_history::{
    Digest, KeeperId, LinkIndex, Lsn, StreamId,
    attest::{Certificate, Leaf, RosterEntry, stamp::Stamp},
    kernel::{Genesis, IdentityId, NodeId},
};

pub use super::keeper::kernel::{KReply, KRequest, Record};

pub mod codec;
mod frame;
mod layout;
mod values;

#[cfg(test)]
mod tests;

/// TLS protocol for the kernel wire.
pub const ALPN: &[u8] = b"logkeeper/kernel/2";

/// Maximum size of a physical frame, including its envelope.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
/// Most entries in one List reply.
pub const LIST_MAX: u32 = 4096;

pub use journal_history::attest::CertifiedLink;

/// The newest certified head and any link proofs supplied by the proposer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Certified {
    pub head: Certificate,
    pub links: Vec<CertifiedLink>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    Kernel {
        stream: StreamId,
        kernel: KRequest<Body>,
        /// The keeper shell stores this optional Accept attachment.
        certified: Option<Certified>,
    },
    Stamp {
        challenge: Digest,
    },
    List {
        /// Resume after this stream. None starts at the beginning.
        cursor: Option<StreamId>,
        /// KeeperId(0) lists all copies, including recorded losses.
        member: KeeperId,
        max: u32,
    },
    Enrollment,
    Read {
        stream: StreamId,
        from: Lsn,
        max: u32,
        wait_ms: u32,
    },
    Chain {
        stream: StreamId,
        from: LinkIndex,
    },
    Leaves {
        stream: StreamId,
        from: Lsn,
        max: u32,
    },
    Path {
        stream: StreamId,
        at: Lsn,
        size: Lsn,
    },
    /// Raise this keeper's `create_floor` to at least `to` (a journal
    /// position, compared with `genesis.roster_at`). Admitted for the
    /// keeper's journal's `Steward`; a drain raises it to the keeper's
    /// own `Retire` position. Idempotent and monotone.
    RaiseCreateFloor {
        to: Lsn,
    },
    /// Ask the keeper to forget what it may of `stream`: leaves below
    /// `min(floor, confirmed archive cut)` and, when `forget_segment_admits`
    /// holds on the facts the keeper gathers itself, the whole segment.
    /// The request carries no evidence; it only schedules the check.
    /// Admitted for the keeper's journal's `Steward` and the `Keeper` role.
    Forget {
        stream: StreamId,
    },
    /// Ask `stream`'s writer to extend it away from this keeper for
    /// `for_ms` (0 clears the mark). The keeper reports the mark as
    /// `Observed.overloaded`, which the live writer's placement watch reads
    /// as `Due::Overloaded`: a custody move of a hot segment, which the
    /// steward cannot claim, goes through the writer's own extend. Admitted
    /// for the keeper's journal's `Steward` and for stewards of its cell.
    /// Volatile on the keeper; the reconciler renews what it still wants.
    Shed {
        stream: StreamId,
        for_ms: u32,
    },
    /// `Join` of a log's first segment (`base = 0`, no `prev`), with the
    /// root decided by this keeper (I2 as revised in IMPLEMENTATION §8.7).
    /// A keeper with an archive store first writes the log's root attempt
    /// create-only through its own store: the latest attempt if none
    /// exists, the next one if `supersedes` names the latest attempt's
    /// segment (the creator saw a majority of it answer `Expired`, I7).
    /// When the root names another first segment the keeper answers
    /// `Rooted` and joins nothing; otherwise it joins as for `Join`. A
    /// keeper without an archive store only joins. Admitted as `Join`.
    Create {
        stream: StreamId,
        genesis: Genesis,
        supersedes: Option<StreamId>,
    },
    /// One request of the segment wire (SPEC r4 §2), in
    /// `log::wire` bytes. Admitted by the segment rules, from the peer's
    /// key and `{cell, pool}`.
    Segment {
        body: Bytes,
    },
}

impl Request {
    pub fn kernel(stream: StreamId, kernel: KRequest<Body>) -> Self {
        Self::Kernel {
            stream,
            kernel,
            certified: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyStatus {
    Live,
    Gone,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedStream {
    pub stream: StreamId,
    pub status: CopyStatus,
    pub ensemble: Vec<KeeperId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    NotFound,
    /// The authenticated caller's role or scope does not admit the request.
    Unauthorized,
    Busy,
    Trimmed { floor: Lsn },
    AboveHead { head: Lsn },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reply {
    Kernel {
        kernel: KReply<Body>,
        /// One-share certificates from the shell's durable signing round.
        shares: Vec<Certificate>,
    },
    Stamp(Stamp),
    Listed(Vec<ListedStream>),
    Enrollment {
        entry: RosterEntry,
        possession: [u8; 64],
    },
    Records {
        floor: Lsn,
        records: Vec<(Lsn, Bytes)>,
        head: Lsn,
        ended: bool,
    },
    Chain {
        genesis: Genesis,
        links: Vec<CertifiedLink>,
        certified: Option<Certificate>,
    },
    Leaves {
        leaves: Vec<Leaf>,
    },
    Path {
        leaf: Leaf,
        path: Vec<Digest>,
    },
    /// The keeper's `create_floor` after a `RaiseCreateFloor`.
    Floor {
        create_floor: Lsn,
    },
    /// What a `Forget` achieved: leaves are forgotten below
    /// `leaves_through`, and `segment` reports that the copy is now absent.
    Forgot {
        leaves_through: Lsn,
        segment: bool,
    },
    /// The remaining time of the segment's `Shed` mark; 0 when cleared or
    /// when the keeper's mark table is full.
    Shedding {
        for_ms: u32,
    },
    /// Definite answer to `Create`: the log's root names this other first
    /// segment. The creator joins it instead.
    Rooted {
        genesis: Genesis,
    },
    /// The answer to `Segment`, in `log::wire` bytes.
    Segment {
        body: Bytes,
    },
    Refused(Refusal),
}

impl Reply {
    pub fn kernel(kernel: KReply<Body>) -> Self {
        Self::Kernel {
            kernel,
            shares: Vec::new(),
        }
    }
}

/// A failed delivery may have taken effect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransportError {
    Unreachable,
    TimedOut,
    Protocol(String),
}

/// The client side of the keeper wire. Calls run on mTLS sessions opened
/// with the node's certificate; the keeper derives the `Caller` from them.
pub trait Transport: Send + Sync {
    /// This node's key digest: the `identity` of every ballot it proposes.
    fn identity_id(&self) -> IdentityId;

    /// The node UUID this node's certificate names: the `node` of every
    /// ballot it proposes (`holder_node`, OD-SP5).
    fn node_id(&self) -> NodeId;

    /// SPEC P6: swap this node's certificate chain for a renewed one over
    /// the same key. `identity` must name the same caller (key digest,
    /// node, cell, pool, role, journal), so `identity_id` and `node_id`
    /// never change and no ballot, tenure or session notices. Calls in
    /// flight drain on their connections; new connections use the new
    /// chain. Transports without a certificate refuse it.
    #[cfg(feature = "stream")]
    fn renew(&self, identity: crate::stream::transport::NodeIdentity) -> std::io::Result<()> {
        let _ = identity;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this transport has no renewable certificate",
        ))
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>>;
}
