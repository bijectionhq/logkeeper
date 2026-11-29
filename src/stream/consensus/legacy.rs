//! Interim: the journal contract surface the consensus keeper was built on.
//!
//! The writer-driven endgame cut `journal-contract` down to seven verbs. The
//! consensus keeper keeps its recovery fences, sessions, checkpoints, typed
//! recovery entries and its error and page types here, as inherent methods on
//! [`ConsensusJournal`](super::ConsensusJournal), until deletion step 5
//! removes the consensus keeper with this module.

use std::fmt;

use bytes::Bytes;

pub use journal_contract::{BoxFuture, Epoch, Identity, Journal, Lsn, StreamId};

/// The seal installed by one operator recovery and the head that survived it.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryFence {
    pub epoch: Epoch,
    pub head: Lsn,
}

/// Where a recovered history's last kept record came from.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecoverySource {
    /// The surviving voter's log.
    Survivor,
    /// The object store's committed run, longer than the survivor's log.
    ObjectStore,
}

/// The typed entry an operator recovery leaves in its stream: the first
/// entry of the recovered configuration epoch, at `fence.head + 1`.
///
/// The journal writes it when the recovery fence is cleared, by
/// `acknowledge_recovery` or `acknowledge_recovery_with_marker`, and only
/// then. It is never client data: no append can produce an entry of this
/// kind, whatever its bytes, so a reader that finds one in
/// [`Page::recoveries`] knows an operator recovery happened there. In
/// [`Page::records`] the same position holds the entry's canonical encoding
/// ([`RecoveryEntry::encode`]), so positions stay contiguous.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RecoveryEntry {
    /// The recovery fence this entry cleared. `fence.head` is the last
    /// record the recovery kept, and the entry sits right after it.
    pub fence: RecoveryFence,
    /// The configuration epoch the recovery installed.
    pub configuration_epoch: u64,
    /// The last record the recovered history kept, as the recovery reported
    /// it. Records a writer was acknowledged above it are lost.
    pub loss_point: Lsn,
    /// Whether `loss_point` is exact: the recovery knew the history's
    /// committed point. When false, records between it and `fence.head` may
    /// differ from what writers were acknowledged.
    pub exact: bool,
    pub source: RecoverySource,
    /// When the recovery was committed, in Unix milliseconds.
    pub time_unix_ms: u64,
    /// The consumer's marker, given to `acknowledge_recovery_with_marker`.
    pub marker: Option<Bytes>,
}

impl RecoveryEntry {
    const MAGIC: &'static [u8; 8] = b"LKRECOV1";
    /// The encoded size of an entry without its marker.
    pub const HEADER_BYTES: usize = 8 + 5 * 8 + 3;

    /// The entry's canonical encoding: what [`Page::records`] holds at its
    /// position and what a journal stores.
    pub fn encode(&self) -> Bytes {
        let marker = self.marker.as_deref().unwrap_or_default();
        let mut out = Vec::with_capacity(Self::HEADER_BYTES + marker.len());
        out.extend_from_slice(Self::MAGIC);
        for value in [
            self.fence.epoch.0,
            self.fence.head.0,
            self.configuration_epoch,
            self.loss_point.0,
            self.time_unix_ms,
        ] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        out.push(match self.source {
            RecoverySource::Survivor => 0,
            RecoverySource::ObjectStore => 1,
        });
        out.push(u8::from(self.exact));
        out.push(u8::from(self.marker.is_some()));
        out.extend_from_slice(marker);
        Bytes::from(out)
    }

    /// Decodes a canonical encoding. `None` for any other bytes.
    pub fn decode(bytes: &Bytes) -> Option<Self> {
        let header = bytes.get(..Self::HEADER_BYTES)?;
        if &header[..8] != Self::MAGIC {
            return None;
        }
        let word = |index: usize| {
            let at = 8 + index * 8;
            u64::from_be_bytes(header[at..at + 8].try_into().unwrap())
        };
        let source = match header[48] {
            0 => RecoverySource::Survivor,
            1 => RecoverySource::ObjectStore,
            _ => return None,
        };
        let exact = match header[49] {
            0 => false,
            1 => true,
            _ => return None,
        };
        let marker = match header[50] {
            0 if bytes.len() == Self::HEADER_BYTES => None,
            1 => Some(bytes.slice(Self::HEADER_BYTES..)),
            _ => return None,
        };
        Some(Self {
            fence: RecoveryFence {
                epoch: Epoch(word(0)),
                head: Lsn(word(1)),
            },
            configuration_epoch: word(2),
            loss_point: Lsn(word(3)),
            exact,
            time_unix_ms: word(4),
            source,
            marker,
        })
    }

    /// The entry's position: right after the last record kept.
    pub fn at(&self) -> Lsn {
        Lsn(self.fence.head.0.saturating_add(1))
    }
}

/// Identifies one writer process or session within its authenticated principal.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WriterSessionId(pub u128);

/// Authority for one writer session on one immutable history.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriterFence {
    pub stream: StreamId,
    pub writer_epoch: Epoch,
    pub writer_session_id: WriterSessionId,
}

/// The exact committed record that allows an application to discard a prefix.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointAnchor {
    pub announced_at: Lsn,
    pub covered_through: Lsn,
    pub record_sha256: [u8; 32],
}

/// The announcement to commit together with a new replay floor. The
/// authenticated application writer certifies that its dependencies exist
/// and stay retained for the lifetime of this selected checkpoint.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CheckpointInstallation {
    pub operation_id: u128,
    /// The expected next position, also used to authenticate the record.
    pub checkpoint_lsn: Lsn,
    pub covered_through_lsn: Lsn,
    pub record: Bytes,
}

/// The recovery base and first retained position selected in one decision.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointReceipt {
    pub checkpoint_lsn: Lsn,
    pub covered_through_lsn: Lsn,
    pub logical_floor_lsn: Lsn,
}

/// One recovery's custody of an exact selected checkpoint on its destination
/// stream. The installation digest binds the issuing authority and operation.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointHold {
    pub operation_id: u128,
    pub installation_sha256: [u8; 32],
    pub anchor: CheckpointAnchor,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointCustody {
    pub hold: CheckpointHold,
    pub released: bool,
}

/// The fence and the committed head chosen at the instant of sealing.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SealReceipt {
    pub fence: WriterFence,
    pub sealed_head_lsn: Lsn,
}

/// A page of committed records.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The first LSN retained at the source of this page.
    pub floor: Lsn,
    /// Committed records, in LSN order, contiguous from the requested start.
    pub records: Vec<(Lsn, Bytes)>,
    /// The committed position observed at the source of this page.
    pub head: Lsn,
    /// The typed recovery entries among `records`, in LSN order. Every other
    /// record is client data. Journals without operator recovery leave this
    /// empty.
    #[serde(default)]
    pub recoveries: Vec<(Lsn, RecoveryEntry)>,
}

impl Page {
    /// A page of client data only.
    pub fn new(floor: Lsn, records: Vec<(Lsn, Bytes)>, head: Lsn) -> Self {
        Self {
            floor,
            records,
            head,
            recoveries: Vec::new(),
        }
    }

    /// The recovery entry at `at`, when the record there is one.
    pub fn recovery(&self, at: Lsn) -> Option<&RecoveryEntry> {
        self.recoveries
            .binary_search_by_key(&at, |(lsn, _)| *lsn)
            .ok()
            .map(|index| &self.recoveries[index].1)
    }
}

/// Every way a journal call can fail.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum JournalError {
    /// A higher epoch has sealed the stream, or another identity sealed this epoch.
    Fenced { current: Epoch },
    /// `at` is not the next LSN, or a different record is committed at `at`.
    Conflict { head: Lsn },
    /// The requested start is unavailable and is below an observed retained floor.
    Trimmed { floor: Lsn },
    /// The payload exceeds the per-record limit.
    TooLarge { max: usize },
    /// The stream's byte quota is exhausted. `trim` frees space and never needs space.
    Full { floor: Lsn },
    /// The stream does not exist.
    NotFound,
    /// The stream was deleted. Its identity is never reused.
    Deleted,
    /// Retry. The outcome of a mutation may be unknown.
    Unavailable,
    /// An operator recovered the stream from a minority of its replicas
    /// after acknowledging data loss. The journal now holds `head`, which may
    /// be below positions it acknowledged before. Seals are refused until an
    /// administrator acknowledges the recovery; consumers must then rebuild
    /// from the journal instead of trusting their previous head. A retried
    /// append also returns it, with the loss point of a recovery that may
    /// have erased an earlier attempt that committed: its outcome is
    /// unknown, not refused.
    Recovered { head: Lsn },
    /// The target keeper or cluster version does not support this request or
    /// feature.
    Unsupported,
    /// A retained record or WAL segment slice failed its checksum on the
    /// replica, which has been durably quarantined.
    Corrupted,
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for JournalError {}

pub type Result<T> = std::result::Result<T, JournalError>;

impl From<JournalError> for journal_contract::JournalError {
    fn from(error: JournalError) -> Self {
        use journal_contract::JournalError as Contract;
        match error {
            JournalError::Fenced { current } => Contract::Fenced { current },
            JournalError::Conflict { head } => Contract::Conflict { head },
            JournalError::Trimmed { floor } => Contract::Trimmed { floor },
            JournalError::TooLarge { max } => Contract::TooLarge { max },
            JournalError::Full { floor } => Contract::Full { floor },
            JournalError::NotFound => Contract::NotFound,
            JournalError::Deleted => Contract::Deleted,
            JournalError::Corrupted => Contract::Corrupted,
            // The contract has no operator recovery and no feature negotiation.
            JournalError::Unavailable
            | JournalError::Recovered { .. }
            | JournalError::Unsupported => Contract::Unavailable,
        }
    }
}

impl From<Page> for journal_contract::Page {
    fn from(page: Page) -> Self {
        Self {
            floor: page.floor,
            records: page.records,
            head: page.head,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(marker: Option<&'static [u8]>) -> RecoveryEntry {
        RecoveryEntry {
            fence: RecoveryFence {
                epoch: Epoch(7),
                head: Lsn(41),
            },
            configuration_epoch: 3,
            loss_point: Lsn(41),
            exact: true,
            source: RecoverySource::ObjectStore,
            time_unix_ms: 1_795_000_000_000,
            marker: marker.map(Bytes::from_static),
        }
    }

    #[test]
    fn recovery_entries_round_trip_and_refuse_other_bytes() {
        for marker in [None, Some(&b""[..]), Some(&b"consumer marker"[..])] {
            let entry = entry(marker);
            let bytes = entry.encode();
            assert_eq!(
                bytes.len(),
                RecoveryEntry::HEADER_BYTES + marker.map_or(0, <[u8]>::len)
            );
            assert_eq!(RecoveryEntry::decode(&bytes), Some(entry.clone()));
            assert_eq!(entry.at(), Lsn(42));
        }
        let bytes = entry(None).encode();
        assert_eq!(RecoveryEntry::decode(&bytes.slice(..10)), None);
        let mut extended = bytes.to_vec();
        extended.push(0);
        assert_eq!(RecoveryEntry::decode(&Bytes::from(extended)), None);
        for (at, value) in [(48, 2), (49, 2), (50, 2)] {
            let mut damaged = bytes.to_vec();
            damaged[at] = value;
            assert_eq!(RecoveryEntry::decode(&Bytes::from(damaged)), None);
        }
        assert_eq!(
            RecoveryEntry::decode(&Bytes::from_static(b"client data")),
            None
        );
    }

    #[test]
    fn pages_find_their_recovery_entries() {
        let entry = entry(Some(b"m"));
        let page = Page {
            floor: Lsn(40),
            records: vec![
                (Lsn(41), Bytes::from_static(b"kept")),
                (Lsn(42), entry.encode()),
            ],
            head: Lsn(42),
            recoveries: vec![(Lsn(42), entry.clone())],
        };
        assert_eq!(page.recovery(Lsn(42)), Some(&entry));
        assert_eq!(page.recovery(Lsn(41)), None);
    }
}
