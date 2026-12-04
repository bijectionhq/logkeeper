//! [`LogError`], the one error of the log API, and [`LogResult`].

use crate::checkpoint::CheckpointError;
use crate::head::{Head, Versioned};
use crate::segment::{Digest32, Lsn};
use std::fmt;

impl From<CheckpointError> for LogError {
    fn from(error: CheckpointError) -> Self {
        match error {
            CheckpointError::RootUnavailable => LogError::RootUnavailable,
            CheckpointError::BadQuorum => LogError::InvalidFence,
            _ => LogError::InvalidBasis,
        }
    }
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogError {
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
    FormatUnsupported,
    Moved {
        current: Box<Versioned<Head>>,
    },
    Ended,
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
    /// (some member accepted without a quorum) is `Unavailable` instead.
    Expired,
    TooLarge {
        max: usize,
    },
    /// The segment's data key `K_S` was deleted from the key home.
    Punctured,
    Busy,
    Unavailable,
    Corrupted,
}

impl fmt::Display for LogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogError::NotLost => formatter.write_str("not-lost: quorum reachable"),
            other => fmt::Debug::fmt(other, formatter),
        }
    }
}

impl std::error::Error for LogError {}

pub type LogResult<T> = std::result::Result<T, LogError>;
