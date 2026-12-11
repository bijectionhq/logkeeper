//! The outcome of a log call at the type level (API-v1 §2.2, §5):
//! - [`Refusal`]: a definite refusal; the call changed nothing it was asked
//!   to change. Reads return [`ReadResult`].
//! - [`WriteError`]: a write's failure, [`WriteError::Definite`] (a
//!   [`Refusal`]) or [`WriteError::Unknown`] (it may have taken effect).
//!   Writes return [`WriteResult`].

use crate::advances::OwnerCursor;
use crate::checkpoint::CheckpointError;
use crate::head::{Head, UnbornFenceReceipt, Versioned};
use crate::segment::{BatchSeal, Digest32, Lsn};
use std::fmt;

impl From<CheckpointError> for Refusal {
    fn from(error: CheckpointError) -> Self {
        match error {
            CheckpointError::RootUnavailable => Refusal::RootUnavailable,
            CheckpointError::BadQuorum => Refusal::InvalidFence,
            _ => Refusal::InvalidBasis,
        }
    }
}

/// A definite refusal: the call changed nothing it was asked to change
/// (API-v1 §5.1 names the "nothing happened" test of each). A seal that
/// fenced and then refused is still definite: the head is unchanged, and the
/// fence is a liveness side effect after which the segment's writer reseals.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Refusal {
    Fenced,
    NotWriter,
    NotSilent {
        remaining_ms: u64,
    },
    NotInScope,
    Gap {
        accepted: Lsn,
    },
    Full,
    NotFound,
    Exists,
    /// An absent head was permanently retired, so it cannot be born or adopted.
    RetiredUnborn {
        receipt: Box<UnbornFenceReceipt>,
    },
    /// This head key was retired under a different reservation or decision.
    RetireUnbornConflict,
    FormatUnsupported,
    /// The head is no longer at the expected version (was `Moved`).
    HeadMoved {
        current: Box<Versioned<Head>>,
    },
    /// The head is `End`. A settled split also refuses appends and fences.
    Ended {
        current: Box<Versioned<Head>>,
    },
    TailBeyondRoot {
        end: Lsn,
    },
    RootBeyondTail {
        end: Lsn,
    },
    UnprovenLoss,
    NotLost,
    StaleRoot {
        through: Lsn,
    },
    ChainMismatch {
        chain: Digest32,
    },
    InvalidFence,
    InvalidBasis,
    ForkParent,
    RootUnavailable,
    /// The requested position is below the segment's lowest retained position `base`.
    Trimmed {
        base: Lsn,
    },
    NotFenced,
    Needed {
        through: Lsn,
    },
    /// From `append`: nothing of this batch was appended; retry on a new
    /// segment at the same position. An append whose outcome is unknown
    /// (some member accepted or never answered without a quorum) is
    /// `WriteError::Unknown` instead.
    Expired,
    TooLarge {
        max: usize,
    },
    /// Reconcile the named interval through the head feed, then resume at its exclusive floor.
    CursorExpired {
        floor: OwnerCursor,
    },
    /// The segment's data key `K_S` was deleted from the key home.
    Punctured,
    /// The segment key already exists.
    SegmentKeyConflict,
    /// The key-home request is invalid.
    InvalidSegmentKey,
    /// Try again later; nothing was done. From the register or key home:
    /// throttled. From `Writer::send`: the writer's pipeline already holds
    /// its bound of unresolved appends (`LogConfig::pipeline_depth`), so
    /// nothing was claimed or sent; `Writer::ready` waits for room.
    Busy,
    Corrupted,
    /// An owner-feed request (pool feed or replay) the owner keeper judged
    /// malformed. Nothing was done, and retrying the same request cannot
    /// succeed: a client/keeper disagreement, never a transient fault.
    /// Answered only on the single-owner feed paths; on quorum paths one
    /// member's `Malformed` counts as that member being unavailable.
    Malformed,
    /// The recovered (or parked) end differs from the terminal or split
    /// seal's `expected_end`. The head is unchanged.
    EndMismatch {
        actual: Lsn,
    },
    /// A new segment's `base` would reach `u64::MAX` or the head version
    /// cannot advance. The head is unchanged.
    Exhausted,
    /// TERM-v1: a terminal seal's memo is `len` bytes, more than
    /// `MAX_TERMINAL_MEMO`. Refused before any fence; the head is unchanged.
    MemoTooLarge {
        len: usize,
    },
    /// No quorum, register or key home answered, and **nothing was sent to
    /// any member**: a write is definite only when no request that could
    /// change state left this process. Any send, even an unacknowledged
    /// one, is `WriteError::Unknown` instead. Reads return `Unreachable`
    /// whenever they cannot reach a quorum.
    Unreachable,
    /// `checkpoint` / `committed_seal`: `through` is not committed yet
    /// (`commit` is the writer's commit).
    Uncommitted {
        commit: Lsn,
    },
    /// HEADS-v1, "Equivocation reaches the writer": from `append`, every
    /// member refused the batch, so none stored it from this call, and some
    /// answered `Equivocated`: another holder of the segment writer key
    /// signed a seal that disagrees with `sent`, the seal this writer sent.
    /// `held` is a keeper's evidence, kept only if it verifies under the
    /// segment key and `held.equivocates(&sent)`; `None` when no member gave
    /// such a seal (trimmed). The positions may already hold the other key
    /// holder's records. The writer is compromised: its later appends refuse
    /// `Fenced` before sending; reseal (or abandon) the segment and raise a
    /// key-compromise incident. Boxed, so `Refusal` stays small.
    /// On a read, `sent` may be the disputed seal whose plaintext root
    /// disagrees with stored commitments. Such a mismatch carries no second seal.
    Equivocated {
        held: Option<Box<BatchSeal>>,
        sent: Box<BatchSeal>,
    },
}

/// A write's failure: definite, or unknown.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WriteError {
    /// Nothing the call was asked to do took effect (API-v1 §5.1 names the
    /// test for each refusal).
    Definite(Refusal),
    /// The call may or may not have taken effect. API-v1 §5.3 gives the
    /// replay rule: an append resolves by `reseal` (the batch `[at, last]`
    /// landed iff the recovered `E >= last`); a seal, create or adopt by
    /// re-reading the head (`Ending::settled_by` for an ending).
    Unknown(Unknown),
}

/// The outcome is unknown whatever the cause. The cause is diagnostics,
/// except [`UnknownCause::Equivocated`], which carries evidence to act on.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Unknown {
    pub cause: UnknownCause,
}

/// Why a write's outcome is unknown.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnknownCause {
    /// An append was sent, no quorum acknowledged it, and a member may hold it.
    Append,
    /// The register put timed out or failed ambiguously, and re-reading did
    /// not settle it.
    Register,
    /// A keeper act (fence, genesis, trim, keeper drop) was sent and reached
    /// no quorum.
    Keepers,
    /// HEADS-v1, "Equivocation reaches the writer": an append was sent, no
    /// quorum acknowledged it, some member answered `Equivocated` and another
    /// accepted or never answered, so it may hold the batch. `held` and
    /// `sent` as in [`Refusal::Equivocated`]. The writer is compromised as
    /// there: its later appends refuse `Fenced`. Whether the batch landed is
    /// told as for [`UnknownCause::Append`] (a reseal recovers `E`).
    Equivocated {
        held: Option<Box<BatchSeal>>,
        sent: Box<BatchSeal>,
    },
}

impl WriteError {
    /// An unknown outcome of `cause`.
    pub fn unknown(cause: UnknownCause) -> Self {
        WriteError::Unknown(Unknown { cause })
    }

    /// The refusal, when the failure is definite.
    pub fn definite(&self) -> Option<&Refusal> {
        match self {
            WriteError::Definite(refusal) => Some(refusal),
            WriteError::Unknown(_) => None,
        }
    }

    /// API-v1 §5.4: the outcome of a later append of the same writer that
    /// was sent to the members while this earlier append's failure was
    /// undecided. Later appends that were never sent fail definitely with the
    /// writer's own refusal instead, since nothing of them left the process.
    ///
    /// - **Definite stays definite.** No member can ever hold the earlier batch.
    ///   A keeper accepts a batch only contiguous with what it holds and
    ///   chained onto it (K1, K8), so no member can hold a later batch either.
    ///   The refusal carries over, and `Equivocated` becomes `Fenced`, which
    ///   is how the writer refuses after one.
    /// - **Unknown stays unknown.** The earlier batch may be held, and so the
    ///   later one may be too: `Unknown(Append)`, never a definite failure and
    ///   never committed. A reseal settles both: each batch landed iff the
    ///   recovered `E` reaches its `last`.
    pub fn for_later_append(&self) -> WriteError {
        match self {
            WriteError::Definite(Refusal::Equivocated { .. }) => {
                WriteError::Definite(Refusal::Fenced)
            }
            WriteError::Definite(refusal) => WriteError::Definite(refusal.clone()),
            WriteError::Unknown(_) => WriteError::unknown(UnknownCause::Append),
        }
    }
}

impl From<Refusal> for WriteError {
    fn from(refusal: Refusal) -> Self {
        WriteError::Definite(refusal)
    }
}

impl From<CheckpointError> for WriteError {
    fn from(error: CheckpointError) -> Self {
        WriteError::Definite(error.into())
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NotLost => formatter.write_str("not-lost: quorum reachable"),
            other => fmt::Debug::fmt(other, formatter),
        }
    }
}

impl std::error::Error for Refusal {}

impl fmt::Display for WriteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Definite(refusal) => fmt::Display::fmt(refusal, formatter),
            WriteError::Unknown(unknown) => {
                write!(formatter, "outcome unknown ({:?})", unknown.cause)
            }
        }
    }
}

impl std::error::Error for WriteError {}

/// A read's result: a definite refusal is its only failure.
pub type ReadResult<T> = std::result::Result<T, Refusal>;
/// A write's result: definite or unknown.
pub type WriteResult<T> = std::result::Result<T, WriteError>;
