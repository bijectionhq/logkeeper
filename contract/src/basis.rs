//! What a segment or a cold head starts from: a segment's [`Predecessor`],
//! a root's [`RootBasis`] (empty, checkpoint, fork, reroot, lost), the
//! [`DurablePoint`] it names, the [`LossEvidence`] behind a lost basis, a
//! fork's [`ForkBasis`], and how a reader fetches a root ([`RootFetch`]).
//!
//! The basis checks ([`RootBasis::check`], [`RootBasis::fold`]) answer with a
//! `LogError` and are in `crate::verify`.

use crate::checkpoint::Checkpoint;
use crate::codec::{Cursor, put_bytes, put_members};
use crate::identity::{DbId, DbRef, KeeperId, Member};
use crate::segment::{BatchSeal, Digest32, FenceCertificate, Lsn, MEMBERS, QUORUM, SegmentId};
use bytes::Bytes;
use sha2::{Digest, Sha256};

/// Where a forked database starts: the parent database id, the parent
/// position it was forked at, and the digest of the parent's top page
/// (catalog root) at that position. RTDB carries it inside its opaque Cold
/// root (`ForkRoot`); Logkeeper does not interpret it.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ForkBasis {
    pub parent: DbId,
    pub at: Lsn,
    /// The parent's top-page (catalog root) digest at `at`.
    pub image: [u8; 32],
    /// A system-time cap in microseconds (RTDB's `Timestamp(i64)`); `None`
    /// is uncapped. Logkeeper only carries it: any value is well formed,
    /// with any `at`, and storage enforces what it means.
    pub cap: Option<i64>,
}

impl ForkBasis {
    /// The only check anyone but the forking caller makes: a nonzero parent
    /// id and a position naming a record (`at ≥ 1`).
    pub fn well_formed(&self) -> bool {
        self.parent.0 != 0 && self.at.0 >= 1
    }
}

/// What a segment continues (`IDEAL.md` §0.2).
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Predecessor {
    /// First segment of a database woken from `Cold{Empty}`.
    Empty,
    /// Waking from a parked `Cold` head whose basis is a [`Checkpoint`].
    Checkpoint(Box<Checkpoint>),
    /// Waking from a `Cold` head whose basis is `Fork`, `Reroot`, or `Lost`.
    Root {
        digest: Digest32,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
    },
    /// Continuing a sealed segment: `base = end + 1`. `checkpoint` is the
    /// optional handover checkpoint carried from `Next::Hot.checkpoint`.
    Segment {
        id: SegmentId,
        base: Lsn,
        end: Lsn,
        members: Vec<Member>,
        chain: Digest32,
        seal: Option<BatchSeal>,
        fence: FenceCertificate,
        checkpoint: Option<Box<Checkpoint>>,
    },
}

impl Predecessor {
    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            Predecessor::Empty => out.push(0),
            Predecessor::Checkpoint(cp) => {
                out.push(1);
                cp.put(out);
            }
            Predecessor::Root {
                digest,
                through,
                chain,
                basis,
            } => {
                out.push(2);
                out.extend_from_slice(digest);
                out.extend_from_slice(&through.0.to_be_bytes());
                out.extend_from_slice(chain);
                basis.put(out);
            }
            Predecessor::Segment {
                id,
                base,
                end,
                members,
                chain,
                seal,
                fence,
                checkpoint,
            } => {
                out.push(3);
                out.extend_from_slice(&id.0.to_be_bytes());
                out.extend_from_slice(&base.0.to_be_bytes());
                out.extend_from_slice(&end.0.to_be_bytes());
                put_members(out, members);
                out.extend_from_slice(chain);
                match seal {
                    None => out.push(0),
                    Some(seal) => {
                        out.push(1);
                        seal.put(out);
                    }
                }
                fence.put(out);
                match checkpoint {
                    None => out.push(0),
                    Some(cp) => {
                        out.push(1);
                        cp.put(out);
                    }
                }
            }
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.put(&mut out);
        out
    }

    pub fn digest(&self) -> Digest32 {
        Sha256::digest(self.bytes()).into()
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        match input.u8()? {
            0 => Some(Predecessor::Empty),
            1 => Some(Predecessor::Checkpoint(Box::new(Checkpoint::read(input)?))),
            2 => Some(Predecessor::Root {
                digest: input.array()?,
                through: Lsn(input.u64()?),
                chain: input.array()?,
                basis: RootBasis::read(input)?,
            }),
            3 => Some(Predecessor::Segment {
                id: SegmentId(input.u128()?),
                base: Lsn(input.u64()?),
                end: Lsn(input.u64()?),
                members: input.members()?,
                chain: input.array()?,
                seal: match input.u8()? {
                    0 => None,
                    1 => Some(BatchSeal::read(input)?),
                    _ => return None,
                },
                fence: FenceCertificate::read(input)?,
                checkpoint: match input.u8()? {
                    0 => None,
                    1 => Some(Box::new(Checkpoint::read(input)?)),
                    _ => return None,
                },
            }),
            _ => None,
        }
    }
}

/// What survived a declared loss (Design Partner Ruling 5): the database's
/// newest [`Checkpoint`], or—if the database never produced a checkpoint—its
/// birth basis (`Empty` for a created database, or `Fork` for a fork child).
/// Declared loss is never refused for being unrooted.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DurablePoint {
    /// Created empty, lost before any checkpoint.
    Empty,
    /// Fork child, lost before any checkpoint of its own.
    Fork { parent: Box<Checkpoint>, cap: Lsn },
    /// Newest durable checkpoint of the database before the loss.
    Checkpoint(Box<Checkpoint>),
}

impl DurablePoint {
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            DurablePoint::Checkpoint(cp) => Some(cp),
            _ => None,
        }
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            DurablePoint::Empty => out.push(0),
            DurablePoint::Fork { parent, cap } => {
                out.push(1);
                parent.put(out);
                out.extend_from_slice(&cap.0.to_be_bytes());
            }
            DurablePoint::Checkpoint(cp) => {
                out.push(2);
                cp.put(out);
            }
        }
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        match input.u8()? {
            0 => Some(DurablePoint::Empty),
            1 => Some(DurablePoint::Fork {
                parent: Box::new(Checkpoint::read(input)?),
                cap: Lsn(input.u64()?),
            }),
            2 => Some(DurablePoint::Checkpoint(Box::new(Checkpoint::read(input)?))),
            _ => None,
        }
    }
}

/// Every root carries a non-optional basis (`IDEAL.md` §0.2, Ruling 4):
/// `Empty`, `Checkpoint`, `Fork`, `Reroot`, or `Lost`. Nothing else.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RootBasis {
    /// `create`'s empty root only: `through = 0`, [`EMPTY_CHAIN`], `last_masking = 0`.
    Empty,
    /// A root backed by one [`Checkpoint`] (parked or ended head, or flush root).
    Checkpoint(Box<Checkpoint>),
    /// A fork child's root (Rulings 1 & 2): `through = cap <= parent.through`,
    /// `chain = fork_chain(parent, cap)`, `last_masking = min(parent.last_masking, cap)`.
    Fork { parent: Box<Checkpoint>, cap: Lsn },
    /// Cold-to-cold re-root folding `>= 1` leaf onto `prev`. Repeated cold
    /// re-roots append leaves onto the same `prev` checkpoint without nesting.
    Reroot {
        prev: Box<Checkpoint>,
        leaves: Vec<Digest32>,
    },
    /// Declared loss (`End { cause: EndCause::Lost { .. } }` and any pool-move successor adopting
    /// it): the durable point that survived (newest checkpoint, or birth basis
    /// `Empty`/`Fork` if never flushed, Ruling 5) plus operator [`LossEvidence`].
    Lost {
        durable: DurablePoint,
        evidence: LossEvidence,
    },
}

/// Whether `evidence` names more than `MEMBERS − QUORUM` distinct keepers,
/// so no quorum can still answer.
pub(crate) fn has_quorum_loss(evidence: &LossEvidence) -> bool {
    evidence.has_quorum_loss()
}

impl RootBasis {
    pub fn is_lost(&self) -> bool {
        matches!(self, RootBasis::Lost { .. })
    }

    /// The checkpoint carried directly by this basis, if any.
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            RootBasis::Checkpoint(cp) => Some(cp),
            RootBasis::Lost {
                durable: DurablePoint::Checkpoint(cp),
                ..
            } => Some(cp),
            _ => None,
        }
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            RootBasis::Empty => out.push(0),
            RootBasis::Checkpoint(cp) => {
                out.push(1);
                cp.put(out);
            }
            RootBasis::Fork { parent, cap } => {
                out.push(2);
                parent.put(out);
                out.extend_from_slice(&cap.0.to_be_bytes());
            }
            RootBasis::Reroot { prev, leaves } => {
                out.push(3);
                prev.put(out);
                out.extend_from_slice(
                    &u32::try_from(leaves.len())
                        .unwrap_or(u32::MAX)
                        .to_be_bytes(),
                );
                for leaf in leaves {
                    out.extend_from_slice(leaf);
                }
            }
            RootBasis::Lost { durable, evidence } => {
                out.push(4);
                durable.put(out);
                out.push(u8::try_from(evidence.keepers.len()).unwrap_or(u8::MAX));
                for keeper in evidence.keepers.iter().take(usize::from(u8::MAX)) {
                    out.extend_from_slice(&keeper.0.to_be_bytes());
                }
                put_bytes(out, &evidence.statement);
            }
        }
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        match input.u8()? {
            0 => Some(RootBasis::Empty),
            1 => Some(RootBasis::Checkpoint(Box::new(Checkpoint::read(input)?))),
            2 => Some(RootBasis::Fork {
                parent: Box::new(Checkpoint::read(input)?),
                cap: Lsn(input.u64()?),
            }),
            3 => {
                let prev = Box::new(Checkpoint::read(input)?);
                let count = input.u32()? as usize;
                if count > input.0.len() / 32 {
                    return None;
                }
                let leaves = (0..count).map(|_| input.array()).collect::<Option<_>>()?;
                Some(RootBasis::Reroot { prev, leaves })
            }
            4 => {
                let durable = DurablePoint::read(input)?;
                let count = usize::from(input.u8()?);
                let keepers = (0..count)
                    .map(|_| Some(KeeperId(input.u128()?)))
                    .collect::<Option<_>>()?;
                let len = input.u32()? as usize;
                let evidence = LossEvidence {
                    keepers,
                    statement: Bytes::copy_from_slice(input.take(len)?),
                };
                Some(RootBasis::Lost { durable, evidence })
            }
            _ => None,
        }
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let basis = Self::read(&mut input)?;
        input.0.is_empty().then_some(basis)
    }

    pub fn decode_prefix(bytes: &[u8]) -> Option<(Self, &[u8])> {
        let mut input = Cursor(bytes);
        let basis = Self::read(&mut input)?;
        Some((basis, input.0))
    }
}

/// An immutable root fetched through [`RootFetch`]: its reference bytes
/// (digesting to the checkpoint's `root`), and decoded by the caller: its
/// `db`, `through`, `chain`, and `basis`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedRoot {
    pub bytes: Bytes,
    pub db: DbRef,
    pub through: Lsn,
    pub chain: Digest32,
    pub basis: RootBasis,
}

/// Fetches an immutable root object by `(db, root_digest)` for
/// [`Checkpoint::verify`]. Synchronous: backed by a cache or blocking read.
pub trait RootFetch: Send + Sync {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot>;
}

/// Fetches nothing: every [`Checkpoint::verify`] fails closed with `RootUnavailable`.
pub struct NoRoots;

impl RootFetch for NoRoots {
    fn fetch_root(&self, _db: &DbRef, _digest: &[u8; 32]) -> Option<FetchedRoot> {
        None
    }
}

/// Termination evidence for a declared loss: the keepers the operator
/// declares destroyed, and an opaque record of why.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LossEvidence {
    pub keepers: Vec<KeeperId>,
    pub statement: Bytes,
}

impl LossEvidence {
    /// Whether the evidence names at least `MEMBERS - QUORUM + 1` distinct
    /// members of `members`.
    pub fn covers(&self, members: &[Member]) -> bool {
        let named: std::collections::BTreeSet<KeeperId> = self
            .keepers
            .iter()
            .copied()
            .filter(|k| members.iter().any(|m| m.keeper == *k))
            .collect();
        named.len() > MEMBERS - QUORUM
    }

    /// Whether the evidence names at least `MEMBERS - QUORUM + 1` distinct keepers.
    pub fn has_quorum_loss(&self) -> bool {
        let distinct: std::collections::BTreeSet<KeeperId> = self.keepers.iter().copied().collect();
        distinct.len() > MEMBERS - QUORUM
    }
}
