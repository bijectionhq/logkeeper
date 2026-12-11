//! A database's head register: the [`Head`] (hot, cold or ended) and why it
//! ended ([`EndCause`]), its [`HeadVersion`] and [`Versioned`] value, the
//! stored [`HeadRecord`], and the [`Next`] head a seal installs, with the
//! [`Ending`] it may request (API-v1 §2.2, TERM-v1).
//!
//! [`Head::check_basis`], [`Head::shape`], [`Next::shape`] and
//! [`Ending::settled_by`] read across the vocabulary and are in `crate::verify`.

use crate::feed_key::FeedKey;
use crate::basis::{LossEvidence, RootBasis};
use crate::checkpoint::{Checkpoint, CheckpointEvidence};
use crate::codec::{Cursor, put_bytes, put_db, put_str};
use crate::genesis::{SegmentGenesis, SegmentRef};
use crate::identity::{DbId, DbRef, KeyDigest, PoolId};
use crate::segment::{Digest32, EMPTY_CHAIN, LOG_FORMAT, Lsn, SegmentHeader, SegmentId};
use bytes::Bytes;

/// The head record's format tag, its first bytes ([`HeadRecord::bytes`]).
pub const HEAD_TAG: &[u8] = b"logkeeper/head/v21\0";
const RETIRED_UNBORN_TAG: &[u8] = b"logkeeper/retired-unborn/v1\0";

/// Maximum number of opaque, host-owned bytes in a head register annex.
pub const MAX_HEAD_ANNEX: usize = 256;

/// Most bytes a terminal seal's memo may carry ([`Ending::Terminal`]).
///
/// The memo is opaque to Logkeeper: stored in the head, never read or
/// interpreted. Because the head outlives the database's data, a memo may
/// hold only identifiers, cuts and digests, never names, labels or payloads.
/// When it is non-empty, its first byte is a memo version owned by the
/// caller (RTDB), not by Logkeeper.
pub const MAX_TERMINAL_MEMO: usize = 64;

/// Maximum number of successors that a split seal can name.
pub const MAX_SPLIT_SUCCESSORS: usize = 16;

pub(crate) fn distinct_split_successors(parent: &DbRef, successors: &[(DbRef, Digest32)]) -> bool {
    successors.iter().enumerate().all(|(i, (child, _))| {
        !child.same_database(parent)
            && !successors[..i].iter().any(|(earlier, _)| child.same_database(earlier))
    })
}

/// A position, its ciphertext-chain digest and the last masking record at that cut.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Cut {
    pub through: Lsn,
    pub chain: Digest32,
    pub last_masking: Lsn,
}

/// The root and evidence of a cold database at one cut.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ColdImage {
    pub root: Bytes,
    pub cut: Cut,
    pub basis: RootBasis,
}

impl ColdImage {
    pub fn empty(root: Bytes) -> Self {
        Self {
            root,
            cut: Cut { through: Lsn(0), chain: EMPTY_CHAIN, last_masking: Lsn(0) },
            basis: RootBasis::Empty,
        }
    }
}

/// A create-only publication of a cold head. `after` carries a source
/// register version across a pool move. The feed key survives later seals.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Birth {
    pub image: ColdImage,
    pub feed_key: FeedKey,
    pub after: HeadVersion,
}

impl Birth {
    pub fn empty(db: DbId, root: Bytes) -> Self {
        Self {
            image: ColdImage::empty(root),
            feed_key: FeedKey::for_database(db),
            after: HeadVersion(0),
        }
    }
}

/// The value of a database's head register (`head/<pool>/<hh>/<db>`).
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Head {
    /// Awake: one segment, one writer.
    Hot {
        segment: SegmentId,
        writer: KeyDigest,
        genesis: SegmentGenesis,
    },
    /// Parked: no keeper holds anything for the database.
    Cold(ColdImage),
    /// Ended, for good: every seal of it is refused `Ended` (TERM-v1).
    End {
        end: Lsn,
        root: Option<Bytes>,
        chain: Digest32,
        basis: RootBasis,
        /// Why it ended. `Lost` iff `basis` is `RootBasis::Lost`.
        cause: EndCause,
        last_masking: Lsn,
    },
}

/// Why a head ended.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EndCause {
    /// A pool move: the successor pool adopts `root` at `end`. `last` is the
    /// fenced final segment of an R88 live move (sealed from `Hot` without a
    /// checkpoint; the head is rootless and its basis is the fence's sealed
    /// checkpoint): the adopting pool's first segment continues it, and reads
    /// walk down from it. `None` for a move with a root (from `Cold`, or from
    /// `Hot` with an exact checkpoint).
    Moved {
        to: (PoolId, DbId),
        last: Option<Box<SegmentGenesis>>,
    },
    /// A declared loss. `basis` is `RootBasis::Lost`. `successor` names the
    /// database that continues the history, when there is one.
    Lost { successor: Option<(PoolId, DbId)> },
    /// The terminal seal. `last` is the fenced final segment when the head
    /// was `Hot` (reads walk down from it), `None` when it was `Cold`. `memo`
    /// is the caller's, at most [`MAX_TERMINAL_MEMO`] bytes, never
    /// interpreted (see [`MAX_TERMINAL_MEMO`] for what it may hold).
    Terminal {
        last: Option<Box<SegmentGenesis>>,
        memo: Bytes,
    },
    /// A split at the final cut. The successors and their host-supplied filter
    /// digests are recorded in caller order. A split from Hot is rootless,
    /// and the sealed checkpoint's evidence holds the final segment header.
    Split { successors: Vec<(DbRef, Digest32)> },
}

impl Head {
    pub fn hot(genesis: SegmentGenesis) -> Self {
        Head::Hot {
            segment: genesis.id(),
            writer: genesis.writer,
            genesis,
        }
    }

    pub fn segment(&self) -> Option<SegmentRef> {
        match self {
            Head::Hot { genesis, .. } => Some(SegmentRef::new(genesis.clone())),
            _ => None,
        }
    }

    /// The checkpoint recorded in a `Cold` or `End` head's basis, if any.
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            Head::Cold(image) => image.basis.checkpoint(),
            Head::End { basis, .. } => basis.checkpoint(),
            Head::Hot { .. } => None,
        }
    }

    /// The final segment of a split sealed from Hot, as bound by the fence.
    pub fn split_segment(&self) -> Option<&SegmentHeader> {
        if let Head::End {
            root: None,
            basis: RootBasis::Checkpoint(checkpoint),
            cause: EndCause::Split { .. },
            ..
        } = self
            && let CheckpointEvidence::Sealed { genesis, .. } = &checkpoint.evidence
        {
            Some(genesis)
        } else {
            None
        }
    }

    pub fn recorded(&self) -> Lsn {
        match self {
            Head::Hot { genesis, .. } => genesis.predecessor_end(),
            Head::Cold(image) => image.cut.through,
            Head::End { end, .. } => *end,
        }
    }
}

/// A head register version, strictly rising by one per CAS.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeadVersion(pub u64);

/// The canonical bytes stored in `head/<pool>/<hh>/<db>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HeadRecord {
    pub db: DbRef,
    pub feed_key: FeedKey,
    pub version: HeadVersion,
    /// Identifies the birth or seal that wrote `head`.
    pub nonce: u128,
    pub head: Head,
    pub annex: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RetireUnborn {
    pub child: DbRef,
    pub feed_key: FeedKey,
    pub reservation: Digest32,
    pub decision: Digest32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnbornFenceReceipt {
    pub child: DbRef,
    pub feed_key: FeedKey,
    pub reservation: Digest32,
    pub decision: Digest32,
    pub head_version: HeadVersion,
}

impl RetireUnborn {
    pub fn receipt(&self) -> UnbornFenceReceipt {
        UnbornFenceReceipt {
            child: self.child.clone(), feed_key: self.feed_key.clone(),
            reservation: self.reservation, decision: self.decision, head_version: HeadVersion(1),
        }
    }
}

impl UnbornFenceReceipt {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = RETIRED_UNBORN_TAG.to_vec();
        put_db(&mut out, &self.child);
        self.feed_key.put(&mut out);
        out.extend_from_slice(&self.reservation);
        out.extend_from_slice(&self.decision);
        out.extend_from_slice(&self.head_version.0.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes.strip_prefix(RETIRED_UNBORN_TAG)?);
        let receipt = Self {
            child: input.db()?, feed_key: FeedKey::read(&mut input)?,
            reservation: input.array()?, decision: input.array()?, head_version: HeadVersion(input.u64()?),
        };
        (receipt.head_version == HeadVersion(1) && input.0.is_empty()).then_some(receipt)
    }
}

/// A retired unborn slot occupies the head key without carrying database history.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadSlot {
    Head(HeadRecord),
    RetiredUnborn(UnbornFenceReceipt),
}

impl HeadSlot {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(RETIRED_UNBORN_TAG) {
            UnbornFenceReceipt::decode(bytes).map(Self::RetiredUnborn)
        } else {
            HeadRecord::decode(bytes).map(Self::Head)
        }
    }

    pub fn database(&self) -> &DbRef {
        match self {
            Self::Head(record) => &record.db,
            Self::RetiredUnborn(receipt) => &receipt.child,
        }
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetireUnbornOutcome {
    RetiredUnborn(UnbornFenceReceipt),
    Occupied(HeadRecord),
}

impl HeadRecord {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = HEAD_TAG.to_vec();
        out.extend_from_slice(&LOG_FORMAT.to_be_bytes());
        put_db(&mut out, &self.db);
        self.feed_key.put(&mut out);
        out.extend_from_slice(&self.version.0.to_be_bytes());
        out.extend_from_slice(&self.nonce.to_be_bytes());
        match &self.head {
            Head::Hot {
                writer, genesis, ..
            } => {
                out.push(1);
                put_bytes(&mut out, &genesis.bytes());
                out.extend_from_slice(writer);
            }
            Head::Cold(ColdImage {
                root,
                basis,
                cut: Cut { through, chain, last_masking },
            }) => {
                out.push(2);
                put_bytes(&mut out, root);
                out.extend_from_slice(&through.0.to_be_bytes());
                out.extend_from_slice(chain);
                basis.put(&mut out);
                out.extend_from_slice(&last_masking.0.to_be_bytes());
            }
            Head::End {
                end,
                root,
                chain,
                basis,
                cause,
                last_masking,
            } => {
                out.push(3);
                out.extend_from_slice(&end.0.to_be_bytes());
                match root {
                    None => out.push(0),
                    Some(root) => {
                        out.push(1);
                        put_bytes(&mut out, root);
                    }
                }
                out.extend_from_slice(chain);
                basis.put(&mut out);
                match cause {
                    EndCause::Moved { to: (pool, db), last } => {
                        out.push(1);
                        put_str(&mut out, pool.as_str());
                        out.extend_from_slice(&db.0.to_be_bytes());
                        match last {
                            None => out.push(0),
                            Some(genesis) => {
                                out.push(1);
                                put_bytes(&mut out, &genesis.bytes());
                            }
                        }
                    }
                    EndCause::Lost { successor } => {
                        out.push(2);
                        match successor {
                            None => out.push(0),
                            Some((pool, db)) => {
                                out.push(1);
                                put_str(&mut out, pool.as_str());
                                out.extend_from_slice(&db.0.to_be_bytes());
                            }
                        }
                    }
                    EndCause::Terminal { last, memo } => {
                        out.push(3);
                        match last {
                            None => out.push(0),
                            Some(genesis) => {
                                out.push(1);
                                put_bytes(&mut out, &genesis.bytes());
                            }
                        }
                        let len = memo.len().min(MAX_TERMINAL_MEMO);
                        out.extend_from_slice(&(len as u16).to_be_bytes());
                        out.extend_from_slice(&memo[..len]);
                    }
                    EndCause::Split { successors } => {
                        out.push(4);
                        out.push(u8::try_from(successors.len()).unwrap_or(u8::MAX));
                        for (child, filter_digest) in successors {
                            put_db(&mut out, child);
                            out.extend_from_slice(filter_digest);
                        }
                    }
                }
                out.extend_from_slice(&last_masking.0.to_be_bytes());
            }
        }
        put_bytes(&mut out, &self.annex);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes.strip_prefix(HEAD_TAG)?);
        if input.u16()? != LOG_FORMAT {
            return None;
        }
        let db = input.db()?;
        let feed_key = FeedKey::read(&mut input)?;
        let version = HeadVersion(input.u64()?);
        let nonce = input.u128()?;
        let head = match input.u8()? {
            1 => {
                let len = input.u32()? as usize;
                let genesis = SegmentGenesis::decode(input.take(len)?)?;
                let writer: KeyDigest = input.array()?;
                if writer != genesis.writer || db != genesis.db || feed_key != genesis.feed_key {
                    return None;
                }
                Head::hot(genesis)
            }
            2 => {
                let len = input.u32()? as usize;
                let root = Bytes::copy_from_slice(input.take(len)?);
                let through = Lsn(input.u64()?);
                let chain = input.array()?;
                let basis = RootBasis::read(&mut input)?;
                let last_masking = Lsn(input.u64()?);
                Head::Cold(ColdImage { root, cut: Cut { through, chain, last_masking }, basis })
            }
            3 => {
                let end = Lsn(input.u64()?);
                let root = match input.u8()? {
                    0 => None,
                    1 => {
                        let len = input.u32()? as usize;
                        Some(Bytes::copy_from_slice(input.take(len)?))
                    }
                    _ => return None,
                };
                let chain = input.array()?;
                let basis = RootBasis::read(&mut input)?;
                let cause = match input.u8()? {
                    1 => {
                        let to = (PoolId::new(input.string()?)?, DbId(input.u128()?));
                        let last = match input.u8()? {
                            0 => None,
                            1 => {
                                let len = input.u32()? as usize;
                                let genesis = SegmentGenesis::decode(input.take(len)?)?;
                                // A live move continues this database's own
                                // final segment, in another pool of its cell.
                                if genesis.db != db || feed_key != genesis.feed_key
                                    || genesis.base.0 > end.0.saturating_add(1)
                                    || to.1 != db.db || to.0 == db.pool || root.is_some() {
                                    return None;
                                }
                                Some(Box::new(genesis))
                            }
                            _ => return None,
                        };
                        EndCause::Moved { to, last }
                    }
                    2 => EndCause::Lost {
                        successor: match input.u8()? {
                            0 => None,
                            1 => Some((PoolId::new(input.string()?)?, DbId(input.u128()?))),
                            _ => return None,
                        },
                    },
                    3 => {
                        let last = match input.u8()? {
                            0 => None,
                            1 => {
                                let len = input.u32()? as usize;
                                let genesis = SegmentGenesis::decode(input.take(len)?)?;
                                // The final segment is this database's and
                                // starts at or below the end it seals.
                                if genesis.db != db || feed_key != genesis.feed_key
                                    || genesis.base.0 > end.0.saturating_add(1) {
                                    return None;
                                }
                                Some(Box::new(genesis))
                            }
                            _ => return None,
                        };
                        let len = usize::from(input.u16()?);
                        if len > MAX_TERMINAL_MEMO {
                            return None;
                        }
                        EndCause::Terminal {
                            last,
                            memo: Bytes::copy_from_slice(input.take(len)?),
                        }
                    }
                    4 => {
                        let count = usize::from(input.u8()?);
                        if count > MAX_SPLIT_SUCCESSORS {
                            return None;
                        }
                        let mut successors = Vec::with_capacity(count);
                        for _ in 0..count {
                            let child = input.db()?;
                            let filter_digest: Digest32 = input.array()?;
                            successors.push((child, filter_digest));
                        }
                        if !distinct_split_successors(&db, &successors) {
                            return None;
                        }
                        EndCause::Split { successors }
                    }
                    _ => return None,
                };
                Head::End {
                    end,
                    root,
                    chain,
                    basis,
                    cause,
                    last_masking: Lsn(input.u64()?),
                }
            }
            _ => return None,
        };
        let len = input.u32()? as usize;
        if len > MAX_HEAD_ANNEX {
            return None;
        }
        let annex = Bytes::copy_from_slice(input.take(len)?);
        input.0.is_empty().then_some(Self {
            db,
            feed_key,
            version,
            nonce,
            head,
            annex,
        })
    }
}

/// A head value and its host-owned annex, observed at one register version.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Versioned<T> {
    pub value: T,
    pub version: HeadVersion,
    pub annex: Bytes,
}

impl From<HeadRecord> for Versioned<Head> {
    fn from(record: HeadRecord) -> Self {
        Self {
            value: record.head,
            version: record.version,
            annex: record.annex,
        }
    }
}

impl Versioned<Head> {
    /// Compare observations of the same database register. A different version
    /// with the same open head means only annex writes intervened, even if they
    /// left identical bytes. A stale seal may retry at the newer version.
    pub fn differs_only_by_annex(&self, other: &Self) -> bool {
        self.version != other.version
            && !matches!(self.value, Head::End { .. })
            && self.value == other.value
    }
}

/// What a seal installs (`IDEAL.md` §0.2, Rulings 3 & 5; API-v1 §3).
/// `logkeeper_law::transition` decides which `Next` a head admits.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Next {
    /// A new segment, `base = E + 1`, written by the sealer (from `Cold`, a
    /// wake: `base = through + 1`). `checkpoint` (from `Hot` only, Ruling 3)
    /// is the handover [`Checkpoint`], verified by `Checkpoint::verify` with
    /// `checkpoint.db.same_database(db)` and `checkpoint.through <= E`.
    Hot { checkpoint: Option<Checkpoint> },
    /// `Hot -> Cold`: `through == E`, `chain` the chain at `E`. The basis
    /// becomes `RootBasis::Checkpoint(Sealed)` over the fence certificate.
    Park {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        last_masking: Lsn,
    },
    /// `Cold -> Cold`: folds `leaves` (at least one) onto the cold head's
    /// checkpoint; the basis becomes `RootBasis::Reroot`.
    Reroot {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        leaves: Vec<Digest32>,
        last_masking: Lsn,
    },
    /// Ends the head for good ([`Ending`]).
    End(Ending),
}

/// How a seal ends a head.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ending {
    /// A pool move. From `Hot` with a `checkpoint`, it must be exact at `E`;
    /// the head's `root` is the bytes its verification fetched. From `Hot`
    /// without one it is the R88 live move: only to `(the sealer's own pool,
    /// the same database)` in another pool of the same storage domain; the
    /// head ends rootless at the fenced `E` with `EndCause::Moved { last }`,
    /// and [`crate::Heads`]' adopter continues that segment
    /// (`Log::take_over`). From `Cold` it must be `None`, and the cold root
    /// and basis carry over.
    Moved {
        to: (PoolId, DbId),
        checkpoint: Option<Checkpoint>,
    },
    /// A declared loss, only from `Hot` and only when the fence reaches no
    /// quorum (else `NotLost`). `evidence` must cover a lost quorum of the
    /// hot segment's members. `durable` is the newest checkpoint, or `None`
    /// for the database's prior checkpoint or birth basis (Ruling 5): a
    /// declared loss is never refused for being unrooted.
    Lost {
        evidence: LossEvidence,
        durable: Option<Checkpoint>,
        successor: Option<(PoolId, DbId)>,
    },
    /// TERM-v1: the terminal seal, exactly at `expected_end` (else
    /// `EndMismatch { actual }`). `memo` is stored and never interpreted;
    /// see [`MAX_TERMINAL_MEMO`].
    Terminal { expected_end: Lsn, memo: Bytes },
    /// End exactly at `expected_end` and record the ordered successors, each
    /// paired with an opaque, host-supplied filter digest. The host owns the
    /// digest derivation and the filter itself. The list is bounded by
    /// [`MAX_SPLIT_SUCCESSORS`]. Successor identities (cell and database id)
    /// must be distinct from each other and the parent. See [`Ending::check_metadata`].
    Split { successors: Vec<(DbRef, Digest32)>, expected_end: Lsn },
}
