//! Kernel protocol values, separate from the legacy stream transport.

use bytes::Bytes;
use journal_contract::BoxFuture;
use journal_history::{
    Digest, KeeperId, LinkIndex, Lsn, StreamId,
    attest::{Certificate, Leaf, RosterEntry, stamp::Stamp},
    kernel::{Genesis, IdentityId},
};

pub use super::keeper::kernel::{JoinRole, KReply, KRequest, Record};

pub mod codec;
mod frame;
mod layout;
mod values;

#[cfg(test)]
mod tests;

/// TLS protocol for the kernel wire.
pub const ALPN: &[u8] = b"logkeeper/kernel/1";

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
        kernel: KRequest<Bytes>,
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
}

impl Request {
    pub fn kernel(stream: StreamId, kernel: KRequest<Bytes>) -> Self {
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
    Departed,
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
    Unauthorized,
    Busy,
    Trimmed { floor: Lsn },
    AboveHead { head: Lsn },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reply {
    Kernel {
        kernel: KReply<Bytes>,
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
    Refused(Refusal),
}

impl Reply {
    pub fn kernel(kernel: KReply<Bytes>) -> Self {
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

pub trait Transport: Send + Sync {
    fn identity_id(&self) -> IdentityId;

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>>;
}
