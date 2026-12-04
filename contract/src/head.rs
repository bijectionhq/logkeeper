//! A database's head register: the [`Head`] (hot, cold or ended), its
//! [`HeadVersion`] and [`Versioned`] value, the stored [`HeadRecord`], and the
//! [`Next`] head a seal installs.
//!
//! [`Head::check_basis`] answers with a `LogError` and is in `crate::verify`.

use crate::basis::{LossEvidence, RootBasis};
use crate::checkpoint::Checkpoint;
use crate::codec::{Cursor, put_bytes, put_db, put_str};
use crate::genesis::{SegmentGenesis, SegmentRef};
use crate::identity::{DbId, DbRef, KeyDigest, PoolId};
use crate::segment::{Digest32, LOG_FORMAT, Lsn, SegmentId};
use bytes::Bytes;

/// The head record's format tag, its first bytes ([`HeadRecord::bytes`]).
pub const HEAD_TAG: &[u8] = b"logkeeper/head/v13\0";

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
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
    },
    /// Terminal.
    End {
        end: Lsn,
        root: Option<Bytes>,
        chain: Digest32,
        basis: RootBasis,
        successor: Option<(PoolId, DbId)>,
        lost: bool,
        last_masking: Lsn,
    },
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
            Head::Cold { basis, .. } | Head::End { basis, .. } => basis.checkpoint(),
            Head::Hot { .. } => None,
        }
    }

    pub fn recorded(&self) -> Lsn {
        match self {
            Head::Hot { genesis, .. } => genesis.predecessor_end(),
            Head::Cold { through, .. } => *through,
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
    pub version: HeadVersion,
    pub nonce: u128,
    pub head: Head,
}

impl HeadRecord {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = HEAD_TAG.to_vec();
        out.extend_from_slice(&LOG_FORMAT.to_be_bytes());
        put_db(&mut out, &self.db);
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
            Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking,
            } => {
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
                successor,
                lost,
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
                match successor {
                    None => out.push(0),
                    Some((pool, db)) => {
                        out.push(1);
                        put_str(&mut out, pool.as_str());
                        out.extend_from_slice(&db.0.to_be_bytes());
                    }
                }
                out.push(u8::from(*lost));
                out.extend_from_slice(&last_masking.0.to_be_bytes());
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes.strip_prefix(HEAD_TAG)?);
        if input.u16()? != LOG_FORMAT {
            return None;
        }
        let db = input.db()?;
        let version = HeadVersion(input.u64()?);
        let nonce = input.u128()?;
        let head = match input.u8()? {
            1 => {
                let len = input.u32()? as usize;
                let genesis = SegmentGenesis::decode(input.take(len)?)?;
                let writer: KeyDigest = input.array()?;
                if writer != genesis.writer {
                    return None;
                }
                Head::hot(genesis)
            }
            2 => {
                let len = input.u32()? as usize;
                Head::Cold {
                    root: Bytes::copy_from_slice(input.take(len)?),
                    through: Lsn(input.u64()?),
                    chain: input.array()?,
                    basis: RootBasis::read(&mut input)?,
                    last_masking: Lsn(input.u64()?),
                }
            }
            3 => Head::End {
                end: Lsn(input.u64()?),
                root: match input.u8()? {
                    0 => None,
                    1 => {
                        let len = input.u32()? as usize;
                        Some(Bytes::copy_from_slice(input.take(len)?))
                    }
                    _ => return None,
                },
                chain: input.array()?,
                basis: RootBasis::read(&mut input)?,
                successor: match input.u8()? {
                    0 => None,
                    1 => Some((PoolId::new(input.string()?)?, DbId(input.u128()?))),
                    _ => return None,
                },
                lost: match input.u8()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                },
                last_masking: Lsn(input.u64()?),
            },
            _ => return None,
        };
        input.0.is_empty().then_some(Self {
            db,
            version,
            nonce,
            head,
        })
    }
}

/// A value with the register version it was read or written at.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Versioned<T> {
    pub value: T,
    pub version: HeadVersion,
}

/// What a seal installs (`IDEAL.md` §0.2, Rulings 3 & 5).
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Next {
    /// A new segment with `base = E + 1`. `checkpoint` (from `Hot` only,
    /// Ruling 3) is the handover [`Checkpoint`] verified by `Checkpoint::verify`
    /// with `checkpoint.db.same_database(db)` and `checkpoint.through <= E`.
    Hot {
        writer: KeyDigest,
        checkpoint: Option<Checkpoint>,
    },
    /// Park (`Hot -> Cold`: `through == E`, `chain == recovered_chain`,
    /// `leaves` empty; basis becomes `RootBasis::Checkpoint(Sealed)`), or
    /// cold re-root (`Cold -> Cold`: `leaves` non-empty folded onto previous
    /// checkpoint; basis becomes `RootBasis::Reroot`).
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        leaves: Vec<Digest32>,
        last_masking: Lsn,
    },
    /// Terminal. For declared loss (`lost: true`), `evidence` must cover a
    /// lost quorum; if fence reaches a quorum, refused `NotLost`. `durable`
    /// is the newest [`Checkpoint`] if any; if `None`, the loss resolves to
    /// the database's prior checkpoint or birth basis (`Empty` or `Fork`,
    /// Ruling 5) — declared loss is never refused for being unrooted.
    End {
        root: Option<Bytes>,
        successor: Option<(PoolId, DbId)>,
        lost: bool,
        evidence: Option<LossEvidence>,
        durable: Option<Checkpoint>,
    },
}
