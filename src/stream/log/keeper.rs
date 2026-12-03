//! A keeper's segments (SPEC r4 §2.2 to §2.8): the pure per-keeper state
//! machine behind the segment wire. The keeper shell (in-process or over
//! mTLS) derives the [`Caller`] from the authenticated peer, reads its own
//! monotonic clock, persists every [`Event`] before it replies, and replays
//! events on restart.
//!
//! Rules, each decided here and nowhere else:
//! - **Genesis**: an in-scope caller, a well-formed genesis (three members
//!   in three distinct zones), this keeper a member under its own zone.
//!   A tombstoned or fenced id refuses (`Fenced`), so a late genesis for a
//!   segment already fenced or dropped never revives it (Q2).
//! - **Append**: only the genesis writer's key, never after `fenced`, at
//!   `accepted + 1` (a retry of held positions must carry the same bytes).
//! - **Fence**: the writer at any time; any in-scope caller once the writer
//!   has been silent for `q` here, or once the segment is already fenced.
//!   Permanent.
//! - **Repair**: only on a fenced segment, as a continuation of this
//!   keeper's own prefix; held positions must match, and the records are
//!   accepted only up to a batch the writer signed ([`BatchSeal`] under the
//!   genesis's segment key) whose chain digest this keeper's own chain
//!   reaches. A fencer or repairer cannot inject a record the writer never
//!   wrote, nor flip a masking bit (the leaf digest binds it).
//! - **Seals**: every append batch carries the writer's [`BatchSeal`]; a
//!   keeper verifies it before it stores anything, keeps it with the batch,
//!   and serves it with reads, fences and queries.
//! - **Epochs** (SPEC r4 §2.9): every stored record is labelled with the
//!   keeper's day when it stored it ([`Segments::set_day`]), under whose
//!   epoch key the store seals it at rest. A record whose epoch key was
//!   forgotten is held without its bytes and refused `Punctured`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use super::epoch::EpochScope;
use super::rules;

use std::sync::Arc;

use super::identity::IdentitySignature;

use journal_contract::next::log::{
    BatchSeal, CellId, Digest32, IdentitySigner, IdentityVerifier, KeeperId,
    KeyDigest, Lsn, PoolId, Predecessor, Record, RootBasis, SegmentGenesis, SegmentId, SegmentRef, Signature,
    SignedFenced, Signer, chain_base, chain_step, verify_signature,
};

/// The writer's signed trim (SPEC r4 §2.9): under the segment key, over
/// `"logkeeper/trim/v1\0" ‖ segment u128 ‖ through u64 ‖ chain(through)`.
///
/// The writer signs it only once the Announce naming a root that covers
/// `through` is committed (its precondition for any trim), so a valid
/// `TrimSeal` attests that every record of the segment at or below
/// `through` is durable in a root. It is the only coverage fact the
/// cell-wide epoch forget accepts: a keeper cannot make one up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrimSeal {
    pub through: Lsn,
    pub chain: Digest32,
    pub signature: Signature,
}

/// The size of a [`TrimSeal`]'s canonical bytes.
pub const TRIM_SEAL_BYTES: usize = 8 + 32 + 64;

const TRIM_TAG: &[u8] = b"logkeeper/trim/v1\0";

impl TrimSeal {
    /// The signed message.
    pub fn message(segment: SegmentId, through: Lsn, chain: &Digest32) -> Vec<u8> {
        let mut out = TRIM_TAG.to_vec();
        out.extend_from_slice(&segment.0.to_be_bytes());
        out.extend_from_slice(&through.0.to_be_bytes());
        out.extend_from_slice(chain);
        out
    }

    /// The writer's seal of a trim through `through`, where the chain is
    /// `chain`.
    pub fn sign(signer: &Signer, segment: SegmentId, through: Lsn, chain: Digest32) -> Self {
        Self {
            through,
            chain,
            signature: Signature(signer.sign(&Self::message(segment, through, &chain))),
        }
    }

    /// Whether the writer of `genesis` signed this for `segment` (the
    /// genesis's own id).
    pub fn verifies(&self, genesis: &SegmentGenesis, segment: SegmentId) -> bool {
        genesis.id() == segment
            && verify_signature(
                &genesis.segment_key,
                &Self::message(segment, self.through, &self.chain),
                &self.signature.0,
            )
    }

    /// Canonical bytes: through u64, chain 32 bytes, signature 64 bytes.
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.through.0.to_be_bytes());
        out.extend_from_slice(&self.chain);
        out.extend_from_slice(&self.signature.0);
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != TRIM_SEAL_BYTES {
            return None;
        }
        Some(Self {
            through: Lsn(u64::from_be_bytes(bytes[..8].try_into().ok()?)),
            chain: bytes[8..40].try_into().ok()?,
            signature: Signature(bytes[40..].try_into().ok()?),
        })
    }
}

/// The context under which an in-scope node signs a [`FloorProof::Node`].
pub const TRIM_NODE_CONTEXT: &[u8] = b"logkeeper/trim-node/v1\0";

/// The context under which a successor's writer node co-signs a
/// [`FloorProof::Successor`].
pub const TRIM_SUCCESSOR_CONTEXT: &[u8] = b"logkeeper/trim-successor/v1\0";

/// The tag of a [`FloorProof::Parked`] signature's message.
const TRIM_PARKED_TAG: &[u8] = b"logkeeper/trim-parked/v1\0";

/// Most successor geneses a [`FloorProof::Successor`] walk may carry.
pub const MAX_WALK: usize = 16;

/// A coverage fact (SPEC r4 §2.9): every record of the segment at or below
/// `through`, whose chain digest is `chain`, is durable in a root, as
/// `proof` attests. No keeper can make one up.
///
/// Every proof but [`FloorProof::Writer`] also proves the segment
/// **sealed** at exactly `through` ([`FloorSeal::seals`]): nothing above
/// it was committed (T1(c)), so the floor covers a keeper's copies above
/// `through` too. A writer's own trim never does, even at the segment's
/// current end: the writer may still append.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FloorSeal {
    pub through: Lsn,
    pub chain: Digest32,
    pub proof: FloorProof,
}

/// Who attests a [`FloorSeal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FloorProof {
    /// The segment's own writer: a [`TrimSeal`] signature under its
    /// segment key, made once the Announce naming the root is committed.
    Writer(Signature),
    /// A successor's writer, once it has an announced, committed root at
    /// or beyond `through`: the [`TrimSeal`] message, signed under the
    /// segment key of `walk[0]`. `walk` is that successor's predecessor
    /// walk, newest first: each genesis's `Predecessor::Segment` names the
    /// next one (the last names the segment itself, at exactly `through`
    /// with `chain`), and its fence certificate admits that end on the
    /// named genesis. A keeper checks the walk without reading the head.
    ///
    /// A genesis is not signed, so anyone holding a fence certificate
    /// could make up a `walk[0]` under a key of its own: `identity` binds
    /// it to its writer, the identity signature of the node
    /// `walk[0].writer_node` names (node role, in the segment's scope)
    /// under [`TRIM_SUCCESSOR_CONTEXT`] over [`FloorSeal::node_message`]
    /// at `signed_at_ms`. No keeper can make one.
    Successor {
        walk: Vec<SegmentGenesis>,
        signature: Signature,
        signed_at_ms: u64,
        identity: IdentitySignature,
    },
    /// An in-scope node that read a parked head (`Cold` or `End`) whose
    /// [`RootBasis`] names the segment: `basis` is that head's, a
    /// `Segment` basis whose quorum certificate admits exactly `through`
    /// and `chain`, or a `Lost` one at `base − 1` with the base chain; and
    /// `signature` the node's identity signature under
    /// [`TRIM_NODE_CONTEXT`] over [`FloorSeal::node_message`] at
    /// `signed_at_ms`.
    Node {
        node: KeeperId,
        signed_at_ms: u64,
        basis: RootBasis,
        signature: IdentitySignature,
    },
    /// The segment's own writer right after its parking CAS: `signature`
    /// under its segment key over [`FloorSeal::parked_message`], and
    /// `basis` the parked head's, checked as for [`FloorProof::Node`].
    Parked {
        signature: Signature,
        basis: RootBasis,
    },
}

impl From<TrimSeal> for FloorSeal {
    fn from(seal: TrimSeal) -> Self {
        Self {
            through: seal.through,
            chain: seal.chain,
            proof: FloorProof::Writer(seal.signature),
        }
    }
}

impl FloorSeal {
    /// Whether this floor proves the segment sealed at exactly `through`
    /// (every proof but the writer's ordinary trim), so it covers every
    /// position of the segment, above `through` included.
    pub fn seals(&self) -> bool {
        !matches!(self.proof, FloorProof::Writer(_))
    }

    /// What a parking writer signs: `"logkeeper/trim-parked/v1\0" ‖
    /// segment u128 ‖ through u64 ‖ chain 32 bytes`.
    pub fn parked_message(segment: SegmentId, through: Lsn, chain: &Digest32) -> Vec<u8> {
        let mut out = TRIM_PARKED_TAG.to_vec();
        out.extend_from_slice(&segment.0.to_be_bytes());
        out.extend_from_slice(&through.0.to_be_bytes());
        out.extend_from_slice(chain);
        out
    }

    /// A parking writer's seal of its segment at the end `basis` (its
    /// winning head's) recorded.
    pub fn parked(signer: &Signer, segment: SegmentId, through: Lsn, chain: Digest32, basis: RootBasis) -> Self {
        Self {
            through,
            chain,
            proof: FloorProof::Parked {
                signature: Signature(signer.sign(&Self::parked_message(segment, through, &chain))),
                basis,
            },
        }
    }

    /// Whether `basis` names `genesis` and records exactly `through` with
    /// `chain` there, its certificate (and loss evidence) checking.
    fn basis_seals(&self, basis: &RootBasis, genesis: &SegmentGenesis, verifier: &dyn IdentityVerifier) -> bool {
        Self::sealed_by(basis) == Some((genesis.id(), self.through))
            && basis.names(genesis)
            && basis.check(self.through, &self.chain, verifier).is_ok()
    }

    /// What a node signs: segment u128, through u64, chain 32 bytes,
    /// signed_at_ms u64.
    pub fn node_message(segment: SegmentId, through: Lsn, chain: &Digest32, signed_at_ms: u64) -> Vec<u8> {
        let mut out = segment.0.to_be_bytes().to_vec();
        out.extend_from_slice(&through.0.to_be_bytes());
        out.extend_from_slice(chain);
        out.extend_from_slice(&signed_at_ms.to_be_bytes());
        out
    }

    /// A successor's seal of `segment` at its recorded end `through`:
    /// `signer` holds the segment key of `walk[0]`, and `identity` is the
    /// identity of the node that writes it.
    pub fn successor(
        signer: &Signer,
        identity: &dyn IdentitySigner,
        segment: SegmentId,
        through: Lsn,
        chain: Digest32,
        walk: Vec<SegmentGenesis>,
        signed_at_ms: u64,
    ) -> std::io::Result<Self> {
        let message = Self::node_message(segment, through, &chain, signed_at_ms);
        Ok(Self {
            through,
            chain,
            proof: FloorProof::Successor {
                walk,
                signature: Signature(signer.sign(&TrimSeal::message(segment, through, &chain))),
                signed_at_ms,
                identity: identity.sign_identity(TRIM_SUCCESSOR_CONTEXT, &message)?,
            },
        })
    }

    /// The segment a root's basis sealed and the end it recorded there:
    /// a `Segment` basis's `end`, or a `Lost` one's durable root's
    /// `through` (`base − 1` without one).
    pub fn sealed_by(basis: &RootBasis) -> Option<(SegmentId, Lsn)> {
        basis.sealed_at()
    }

    /// An in-scope node's seal of the segment a parked head's `basis`
    /// sealed, at exactly its recorded end `through` (with the head's
    /// `chain` there).
    pub fn node(
        identity: &dyn IdentitySigner,
        basis: &RootBasis,
        through: Lsn,
        chain: Digest32,
        signed_at_ms: u64,
    ) -> std::io::Result<Self> {
        let segment = Self::sealed_by(basis).map_or(SegmentId(0), |(segment, _)| segment);
        let message = Self::node_message(segment, through, &chain, signed_at_ms);
        Ok(Self {
            through,
            chain,
            proof: FloorProof::Node {
                node: identity.keeper(),
                signed_at_ms,
                basis: basis.clone(),
                signature: identity.sign_identity(TRIM_NODE_CONTEXT, &message)?,
            },
        })
    }

    /// Whether `proof` attests this floor for the segment of `genesis`;
    /// `verifier` checks a successor's and a node's identities (the cell
    /// CA) and the fence certificates they rest on.
    pub fn verifies(&self, genesis: &SegmentGenesis, verifier: &dyn IdentityVerifier) -> bool {
        let segment = genesis.id();
        let message = || TrimSeal::message(segment, self.through, &self.chain);
        match &self.proof {
            FloorProof::Writer(signature) => {
                verify_signature(&genesis.segment_key, &message(), &signature.0)
            }
            FloorProof::Successor {
                walk,
                signature,
                signed_at_ms,
                identity,
            } => {
                walk.first().is_some_and(|first| {
                    verify_signature(&first.segment_key, &message(), &signature.0)
                        && verifier.verify_node(
                            KeeperId(first.writer_node.0),
                            &genesis.db.cell,
                            &genesis.db.pool,
                            *signed_at_ms,
                            TRIM_SUCCESSOR_CONTEXT,
                            &Self::node_message(segment, self.through, &self.chain, *signed_at_ms),
                            identity,
                        )
                }) && walk_reaches(walk, genesis, self.through, &self.chain, verifier)
            }
            FloorProof::Node {
                node,
                signed_at_ms,
                basis,
                signature,
            } => {
                // Exactly the end the basis recorded, on this very segment.
                self.basis_seals(basis, genesis, verifier)
                    && verifier.verify_node(
                        *node,
                        &genesis.db.cell,
                        &genesis.db.pool,
                        *signed_at_ms,
                        TRIM_NODE_CONTEXT,
                        &Self::node_message(segment, self.through, &self.chain, *signed_at_ms),
                        signature,
                    )
            }
            FloorProof::Parked { signature, basis } => {
                verify_signature(
                    &genesis.segment_key,
                    &Self::parked_message(segment, self.through, &self.chain),
                    &signature.0,
                ) && self.basis_seals(basis, genesis, verifier)
            }
        }
    }

    /// Canonical bytes: through u64, chain 32 bytes, then a u8 tag and
    /// the proof: 0 the writer's signature (64 bytes); 1 the successor's
    /// signature (64 bytes), signed_at_ms u64, the identity signature
    /// (`IdentitySignature::put`), a u8 count and each walk genesis (u32
    /// length, `SegmentGenesis::bytes`); 2 node u128, signed_at_ms u64,
    /// the root basis (`RootBasis::put`) and the identity signature
    /// (`IdentitySignature::put`); 3 the parking writer's signature (64
    /// bytes) and the root basis.
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.through.0.to_be_bytes());
        out.extend_from_slice(&self.chain);
        match &self.proof {
            FloorProof::Writer(signature) => {
                out.push(0);
                out.extend_from_slice(&signature.0);
            }
            FloorProof::Successor {
                walk,
                signature,
                signed_at_ms,
                identity,
            } => {
                out.push(1);
                out.extend_from_slice(&signature.0);
                out.extend_from_slice(&signed_at_ms.to_be_bytes());
                identity.put(out);
                out.push(u8::try_from(walk.len()).unwrap_or(u8::MAX));
                for genesis in walk.iter().take(usize::from(u8::MAX)) {
                    let bytes = genesis.bytes();
                    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(0).to_be_bytes());
                    out.extend_from_slice(&bytes);
                }
            }
            FloorProof::Node {
                node,
                signed_at_ms,
                basis,
                signature,
            } => {
                out.push(2);
                out.extend_from_slice(&node.0.to_be_bytes());
                out.extend_from_slice(&signed_at_ms.to_be_bytes());
                basis.put(out);
                signature.put(out);
            }
            FloorProof::Parked { signature, basis } => {
                out.push(3);
                out.extend_from_slice(&signature.0);
                basis.put(out);
            }
        }
    }

    /// Reads one from the front of `bytes` ([`Self::put`]'s bytes),
    /// returning the rest.
    pub fn take(bytes: &[u8]) -> Option<(Self, &[u8])> {
        fn split<const N: usize>(bytes: &[u8]) -> Option<([u8; N], &[u8])> {
            let (head, rest) = bytes.split_at_checked(N)?;
            Some((head.try_into().ok()?, rest))
        }
        let (through, rest) = split::<8>(bytes)?;
        let (chain, rest) = split::<32>(rest)?;
        let (&tag, rest) = rest.split_first()?;
        let (proof, rest) = match tag {
            0 => {
                let (signature, rest) = split::<64>(rest)?;
                (FloorProof::Writer(Signature(signature)), rest)
            }
            1 => {
                let (signature, rest) = split::<64>(rest)?;
                let (signed_at_ms, rest) = split::<8>(rest)?;
                let (identity, rest) = IdentitySignature::take(rest)?;
                let (&count, mut rest) = rest.split_first()?;
                if usize::from(count) > MAX_WALK {
                    return None;
                }
                let mut walk = Vec::with_capacity(usize::from(count));
                for _ in 0..count {
                    let (len, tail) = split::<4>(rest)?;
                    let (genesis, tail) = tail.split_at_checked(u32::from_be_bytes(len) as usize)?;
                    walk.push(SegmentGenesis::decode(genesis)?);
                    rest = tail;
                }
                let proof = FloorProof::Successor {
                    walk,
                    signature: Signature(signature),
                    signed_at_ms: u64::from_be_bytes(signed_at_ms),
                    identity,
                };
                (proof, rest)
            }
            2 => {
                let (node, rest) = split::<16>(rest)?;
                let (signed_at_ms, rest) = split::<8>(rest)?;
                let (basis, rest) = RootBasis::decode_prefix(rest)?;
                let (signature, rest) = IdentitySignature::take(rest)?;
                let proof = FloorProof::Node {
                    node: KeeperId(u128::from_be_bytes(node)),
                    signed_at_ms: u64::from_be_bytes(signed_at_ms),
                    basis,
                    signature,
                };
                (proof, rest)
            }
            3 => {
                let (signature, rest) = split::<64>(rest)?;
                let (basis, rest) = RootBasis::decode_prefix(rest)?;
                let signature = Signature(signature);
                (FloorProof::Parked { signature, basis }, rest)
            }
            _ => return None,
        };
        Some((
            Self {
                through: Lsn(u64::from_be_bytes(through)),
                chain,
                proof,
            },
            rest,
        ))
    }
}

/// Whether `walk` (newest first) is a predecessor walk that reaches
/// `genesis` at exactly `end` with `chain`: every link a
/// `Predecessor::Segment` of the same database naming the next genesis
/// by id, whose fence certificate (a quorum's) admits its recorded end on
/// that genesis.
fn walk_reaches(
    walk: &[SegmentGenesis],
    genesis: &SegmentGenesis,
    end: Lsn,
    chain: &Digest32,
    verifier: &dyn IdentityVerifier,
) -> bool {
    if walk.is_empty() || walk.len() > MAX_WALK {
        return false;
    }
    walk.iter().enumerate().all(|(i, successor)| {
        let next = walk.get(i + 1).unwrap_or(genesis);
        let last = i + 1 == walk.len();
        match &successor.predecessor {
            Predecessor::Segment {
                id,
                end: recorded,
                chain: at,
                fence,
                ..
            } => {
                successor.db == genesis.db
                    && *id == next.id()
                    && (!last || (recorded == &end && at == chain))
                    && fence
                        .admits(&SegmentRef::new(next.clone()), *recorded, at, false, verifier)
                        .is_ok()
            }
            _ => false,
        }
    })
}

/// A coverage fact a keeper publishes: the newest [`FloorSeal`] of a
/// segment, with the genesis it verifies against, and every epoch the
/// keeper stored records of the segment under (for compaction).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedFloor {
    pub genesis: SegmentGenesis,
    pub seal: FloorSeal,
    pub touched: BTreeSet<u32>,
}

/// Whether `seal` is the segment writer's signature for `segment`.
pub fn seal_verifies(genesis: &SegmentGenesis, segment: SegmentId, seal: &BatchSeal) -> bool {
    journal_history::verify_signature(
        &genesis.segment_key,
        &BatchSeal::message(segment, seal.last, &seal.chain, seal.commit),
        &seal.signature.0,
    )
}

/// Who is calling, from the authenticated peer: its key and the `{cell,
/// pool}` its certificate names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub key: KeyDigest,
    pub cell: CellId,
    pub pool: PoolId,
}

/// One request on the segment wire.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegRequest {
    Genesis {
        genesis: SegmentGenesis,
    },
    Append {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The writer's signature of the batch: its last position, the
        /// chain digest there, and the writer's commit index (piggybacked).
        seal: BatchSeal,
    },
    /// The writer's commit index alone, signed at its last position; also
    /// proves the writer is alive.
    Beacon {
        segment: SegmentId,
        seal: BatchSeal,
    },
    Fence {
        segment: SegmentId,
    },
    Repair {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The writer's seals of the batches the records belong to, as the
        /// source keeper holds them.
        seals: Vec<BatchSeal>,
    },
    Query {
        segment: SegmentId,
    },
    Read {
        segment: SegmentId,
        from: Lsn,
        max: u32,
    },
    /// The segment's genesis, for walking predecessors.
    Describe {
        segment: SegmentId,
    },
    /// Keepers may forget records at or below `through`. `seal`, the
    /// writer's [`TrimSeal`] at or below `through`, is kept and published
    /// as a coverage fact; a trim without one trims locally only.
    Trim {
        segment: SegmentId,
        through: Lsn,
        seal: Option<TrimSeal>,
    },
    /// A coverage fact for the segment from someone other than its writer
    /// (or its writer after a park): a successor's writer, or an in-scope
    /// node that read a parked head ([`FloorProof`]). Verified, then kept
    /// and published like a writer's trim seal, and the keeper trims
    /// through it. Refused `Forged` unless it verifies.
    Floor {
        segment: SegmentId,
        seal: FloorSeal,
    },
    Drop {
        segment: SegmentId,
    },
}

impl SegRequest {
    /// The segment a request names (its genesis's id for `Genesis`).
    pub fn segment(&self) -> SegmentId {
        match self {
            SegRequest::Genesis { genesis } => genesis.id(),
            SegRequest::Append { segment, .. }
            | SegRequest::Beacon { segment, .. }
            | SegRequest::Fence { segment }
            | SegRequest::Repair { segment, .. }
            | SegRequest::Query { segment }
            | SegRequest::Read { segment, .. }
            | SegRequest::Describe { segment }
            | SegRequest::Trim { segment, .. }
            | SegRequest::Floor { segment, .. }
            | SegRequest::Drop { segment } => *segment,
        }
    }
}

/// A keeper's view of one segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegState {
    pub fenced: bool,
    pub accepted: Lsn,
    pub commit: Lsn,
    pub last_masking: Lsn,
    pub floor: Lsn,
    /// The writer's seal of the batch ending at `accepted` (`None` while
    /// the segment is empty here).
    pub tip: Option<BatchSeal>,
    /// The writer-signed seal with the highest commit index seen here.
    pub signed: Option<BatchSeal>,
    /// On a `Fenced` reply: this keeper's signed fence reply over
    /// `accepted` and the chain digest there ([`SignedFenced`]), under its
    /// CA-bound identity. `None` on other replies, from a keeper without an
    /// identity signer, and on a tombstone whose chain is unknown.
    pub fence: Option<SignedFenced>,
}

impl SegState {
    /// The signed fence reply of `keeper`, if this state carries one for
    /// its own `accepted`.
    pub fn signed_fenced(&self, keeper: KeeperId) -> Option<SignedFenced> {
        self.fence
            .clone()
            .filter(|f| f.keeper == keeper && f.accepted == self.accepted)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegReply {
    Created,
    Accepted {
        accepted: Lsn,
        /// This keeper's wall clock when it acknowledged, µs since the Unix
        /// epoch. Witness only: it decides nothing.
        witnessed_us: i64,
    },
    /// The fence took (or had taken) effect here.
    Fenced(SegState),
    State(SegState),
    Records {
        state: SegState,
        /// The chain digest just below the first record.
        chain: Digest32,
        records: Vec<(Lsn, Record)>,
        /// The writer's seals of batches ending within the page.
        seals: Vec<BatchSeal>,
    },
    Described {
        genesis: SegmentGenesis,
    },
    Refused(SegRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegRefusal {
    Fenced,
    NotWriter,
    NotSilent {
        remaining_ms: u64,
    },
    NotInScope,
    NotMember,
    Malformed,
    FormatUnsupported,
    Gap {
        accepted: Lsn,
    },
    /// Different bytes at a position this keeper holds.
    Conflict {
        at: Lsn,
    },
    /// Repair asked of a segment this keeper has not seen fenced.
    NotFenced,
    Full,
    NotFound,
    /// A read below the trim floor: `floor` is the highest trimmed
    /// position, the first readable one is `floor + 1`.
    Trimmed {
        floor: Lsn,
    },
    /// A batch whose seal does not verify under the segment key or does not
    /// match the chain, repair records no writer seal covers, or a genesis
    /// whose predecessor does not hold: a `Segment` link whose fence
    /// certificate is not a quorum's admitting its `end` and `chain`, or a
    /// `Root` whose basis does not admit its `through` and `chain`.
    Forged,
    /// An append or beacon to a segment this keeper dropped (keeper expiry,
    /// or `Drop` after a fence).
    Expired,
    /// The record was sealed at rest under the epoch key of `day`, which
    /// was forgotten: its bytes are gone here.
    Punctured {
        day: u32,
    },
}

/// A durable change. The shell persists it before replying.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Created {
        genesis: SegmentGenesis,
    },
    Accepted {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The verified writer seals of batches ending within the records.
        seals: Vec<BatchSeal>,
        /// This keeper's wall clock when it stored them (audit only).
        witnessed_us: i64,
        /// The keeper's epoch when it stored them: the store seals the
        /// records under that day's key.
        day: u32,
    },
    Fenced {
        segment: SegmentId,
    },
    Trimmed {
        segment: SegmentId,
        through: Lsn,
        /// The chain digest at `through`, so a replay whose trimmed records
        /// were punctured still knows the chain at the floor.
        chain: Option<Digest32>,
        /// The verified floor seal, when newer than the one held.
        seal: Option<FloorSeal>,
    },
    Dropped {
        segment: SegmentId,
    },
}

/// The masking bits of an `Accepted` event whose records could not be
/// opened at replay (their epoch was forgotten).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable {
    pub segment: SegmentId,
    pub at: Lsn,
    pub masking: Vec<bool>,
    pub seals: Vec<BatchSeal>,
    pub day: u32,
}

/// One held position.
struct Held {
    /// `None` once the record's epoch key is forgotten.
    record: Option<Record>,
    masking: bool,
    /// The keeper's epoch when it stored the record.
    day: u32,
}

struct Live {
    id: SegmentId,
    genesis: SegmentGenesis,
    /// Records `(floor, accepted]`.
    records: VecDeque<Held>,
    /// The chain digest at each held position, beside `records`; `None`
    /// inside a punctured batch replayed without its bytes.
    chains: VecDeque<Option<Digest32>>,
    /// The chain digest at `floor`.
    floor_chain: Option<Digest32>,
    /// Records held per epoch.
    days: BTreeMap<u32, u64>,
    /// Every epoch records of this segment were stored under here, trimmed
    /// or not.
    touched: BTreeSet<u32>,
    /// The newest verified floor seal received.
    trim_seal: Option<FloorSeal>,
    /// Writer seals of batches ending in `(floor, accepted]`.
    seals: BTreeMap<Lsn, BatchSeal>,
    tip: Option<BatchSeal>,
    signed: Option<BatchSeal>,
    floor: Lsn,
    accepted: Lsn,
    commit: Lsn,
    fenced: bool,
    last_masking: Lsn,
    /// This keeper's monotonic milliseconds at the writer's last message.
    last_heard: u64,
    /// This keeper's monotonic milliseconds at genesis (or at replay).
    created: u64,
}

impl Live {
    fn state(&self) -> SegState {
        SegState {
            fenced: self.fenced,
            accepted: self.accepted,
            commit: self.commit,
            last_masking: self.last_masking,
            floor: self.floor,
            tip: self.tip,
            signed: self.signed,
            fence: None,
        }
    }

    fn chain_at(&self, at: Lsn) -> Option<Digest32> {
        if at == self.floor {
            return self.floor_chain;
        }
        if at < self.floor || at > self.accepted {
            return None;
        }
        self.chains.get((at.0 - self.floor.0 - 1) as usize).copied().flatten()
    }

    fn scope(&self) -> EpochScope {
        scope_of(&self.genesis)
    }

    fn verifies(&self, seal: &BatchSeal) -> bool {
        seal_verifies(&self.genesis, self.id, seal)
    }

    /// Notes a verified seal's commit index.
    fn note(&mut self, seal: &BatchSeal) {
        if seal.commit > self.commit || self.signed.is_none() {
            self.commit = Lsn(rules::commit_after(self.commit.0, seal.commit.0));
            self.signed = Some(*seal);
        }
    }

    /// The chain digests of `records` laid after `accepted`, or `None` if
    /// the chain at `accepted` is unknown here (never in a replay of this
    /// keeper's own events: every batch ends at a writer seal's chain).
    fn chains_after(&self, records: &[Record]) -> Option<Vec<Digest32>> {
        let mut chain = self.chain_at(self.accepted)?;
        Some(
            records
                .iter()
                .map(|record| {
                    chain = chain_step(&chain, record);
                    chain
                })
                .collect(),
        )
    }

    fn trim(&mut self, through: Lsn, chain: Option<Digest32>) {
        let through = through.min(self.accepted);
        while self.floor < through {
            let held = self.records.pop_front().expect("a record per position");
            self.forget_day(held.day);
            self.floor_chain = self.chains.pop_front().expect("a chain per record");
            self.floor = Lsn(self.floor.0 + 1);
        }
        if self.floor == through && chain.is_some() {
            self.floor_chain = chain;
        }
        let floor = self.floor;
        self.seals.retain(|last, _| *last > floor);
    }

    /// Whether `seal` should replace the floor seal held: one that proves
    /// the seal replaces one that does not; otherwise a higher one of the
    /// same kind. A sealing floor is never replaced: it covers everything.
    fn newer(&self, seal: &FloorSeal) -> bool {
        self.trim_seal.as_ref().is_none_or(|held| {
            !held.seals() && (seal.seals() || seal.through > held.through)
        })
    }

    /// Keeps `seal` if it is newer than the floor seal held.
    fn note_trim_seal(&mut self, seal: Option<FloorSeal>) {
        if let Some(seal) = seal
            && self.newer(&seal)
        {
            self.trim_seal = Some(seal);
        }
    }

    /// The coverage fact this segment publishes (a tombstone keeps it).
    fn signed_floor(&self) -> Option<Box<SignedFloor>> {
        self.trim_seal.clone().map(|seal| {
            Box::new(SignedFloor {
                genesis: self.genesis.clone(),
                seal,
                touched: self.touched.clone(),
            })
        })
    }

    fn forget_day(&mut self, day: u32) {
        if let Some(count) = self.days.get_mut(&day) {
            *count -= 1;
            if *count == 0 {
                self.days.remove(&day);
            }
        }
    }

    fn held(&self, at: Lsn) -> Option<&Held> {
        if at <= self.floor || at > self.accepted {
            return None;
        }
        self.records.get((at.0 - self.floor.0 - 1) as usize)
    }

    /// Checks `records` at `at` against held positions and returns the
    /// suffix that extends `accepted`, or a refusal.
    fn extension(&self, at: Lsn, records: &[Record]) -> Result<usize, SegRefusal> {
        let Some(held) = rules::held_prefix(self.accepted.0, at.0, records.len() as u64) else {
            return Err(SegRefusal::Gap {
                accepted: self.accepted,
            });
        };
        if at < self.genesis.base {
            return Err(SegRefusal::Malformed);
        }
        let held = usize::try_from(held).expect("at most records.len()");
        for (i, record) in records.iter().take(held).enumerate() {
            let position = Lsn(at.0 + i as u64);
            match self.held(position) {
                Some(Held {
                    record: Some(mine), ..
                }) if mine != record => return Err(SegRefusal::Conflict { at: position }),
                Some(Held {
                    record: None, day, ..
                }) => return Err(SegRefusal::Punctured { day: *day }),
                _ => {}
            }
        }
        Ok(held)
    }

    /// Lays `records` after `accepted`, stored on `day`, with the seals of
    /// their batches (already verified against these records' chain).
    fn extend(&mut self, records: Vec<Record>, seals: &[BatchSeal], day: u32) {
        let chains = self
            .chains_after(&records)
            .expect("the chain at accepted is held");
        let held = records
            .into_iter()
            .map(|record| Held {
                masking: record.masking,
                record: Some(record),
                day,
            })
            .collect();
        self.lay(held, chains.into_iter().map(Some).collect(), seals);
    }

    fn lay(&mut self, held: Vec<Held>, chains: Vec<Option<Digest32>>, seals: &[BatchSeal]) {
        for (held, chain) in held.into_iter().zip(chains) {
            self.last_masking = Lsn(rules::masking_step(
                self.last_masking.0,
                self.accepted.0,
                held.masking,
            ));
            self.accepted = Lsn(self.accepted.0 + 1);
            *self.days.entry(held.day).or_default() += 1;
            self.touched.insert(held.day);
            self.records.push_back(held);
            self.chains.push_back(chain);
        }
        for seal in seals {
            if seal.last > self.floor && seal.last <= self.accepted {
                self.seals.insert(seal.last, *seal);
            }
            self.note(seal);
        }
        self.tip = self.seals.get(&self.accepted).copied().or(self.tip);
    }
}

enum Slot {
    Live(Box<Live>),
    /// A dropped segment: kept so a late append or genesis refuses (Q2).
    /// `chain` is the chain digest at `accepted`, when it was known.
    /// `commit` and `last_masking` are the live segment's when dropped, so
    /// no scalar a keeper reports ever decreases across a drop (K4, K7).
    /// `floor`: the newest writer-signed trim it held, still published (a
    /// drop itself covers nothing, SPEC r4 §2.9).
    Tombstone {
        accepted: Lsn,
        chain: Option<Digest32>,
        floor: Option<Box<SignedFloor>>,
        commit: Lsn,
        last_masking: Lsn,
    },
}

/// Every segment one keeper holds.
pub struct Segments {
    keeper: KeeperId,
    zone: String,
    /// `q`: writer silence before a non-writer fence is admitted.
    quiet_ms: u64,
    /// Most live segments (`Full` beyond).
    capacity: usize,
    /// Keeper expiry (SPEC r4 §5.5): an empty segment with no append since
    /// genesis for this long is dropped to a tombstone.
    expiry_ms: u64,
    /// Segments that were empty when created, oldest first: the expiry
    /// sweep looks only at their front, so its cost follows geneses (L9).
    young: VecDeque<(u64, SegmentId)>,
    slots: HashMap<SegmentId, Slot>,
    /// The epoch records stored now are labelled with.
    day: u32,
    /// This keeper's CA-bound identity (its TLS key): it signs every
    /// `Fenced` reply ([`SignedFenced`]) under `"logkeeper/fenced/v1\0"`.
    /// Without one, fence replies are unsigned and count toward no fence
    /// certificate.
    identity: Option<Arc<dyn IdentitySigner>>,
    /// Checks the fence certificates and root bases a genesis's
    /// predecessor carries (SPEC r4 §3.2). Without one, only a predecessor
    /// needing no signature (`Empty`, or `create`'s empty root) is taken.
    verifier: Option<Arc<dyn IdentityVerifier>>,
}

/// Trusts no identity: a keeper without a verifier takes no certificate.
struct NoIdentities;

impl IdentityVerifier for NoIdentities {
    fn verify_identity(
        &self,
        _keeper: KeeperId,
        _at_ms: u64,
        _context: &[u8],
        _message: &[u8],
        _signature: &journal_contract::next::log::IdentitySignature,
    ) -> bool {
        false
    }
}

/// SPEC r4 §3.2: whether a genesis's predecessor holds. A `Segment` link's
/// fence certificate must be a quorum of the old members, CA-signed,
/// whose max `accepted` is the link's `end` with its `chain`; a minority
/// certificate never qualifies (a declared loss continues through a
/// `Root` whose basis is `Lost`). A `Root`'s basis must admit its
/// `through` and `chain`. The link names the old segment's `base`, so the
/// replies are checked against its floor `base − 1` exactly; contiguity
/// (`base − 1 ≤ end`, `end + 1` the new base, a seal unless empty) is the
/// genesis's shape ([`SegmentGenesis::well_formed`]).
pub fn predecessor_holds(genesis: &SegmentGenesis, verifier: &dyn IdentityVerifier) -> bool {
    match &genesis.predecessor {
        Predecessor::Empty => true,
        Predecessor::Segment {
            id,
            base,
            end,
            members,
            chain,
            fence,
            ..
        } => {
            base.0 >= 1
                && base.0 - 1 <= end.0
                && fence
                    .admits_for(*id, Lsn(base.0 - 1), members, *end, chain, false, verifier)
                    .is_ok()
        }
        Predecessor::Root {
            through,
            chain,
            basis,
            ..
        } => basis.check(*through, chain, verifier).is_ok(),
    }
}

/// The default keeper expiry: six hours.
pub const DEFAULT_EXPIRY_MS: u64 = 6 * 60 * 60 * 1000;

/// The least expiry allowed, in multiples of `q`: expiry must be ≫ `q`.
pub const MIN_EXPIRY_QUIETS: u64 = 60;

fn tombstone(accepted: Lsn, commit: Lsn, last_masking: Lsn) -> SegState {
    SegState {
        fenced: true,
        accepted,
        commit,
        last_masking,
        floor: accepted,
        tip: None,
        signed: None,
        fence: None,
    }
}

fn in_scope(caller: &Caller, genesis: &SegmentGenesis) -> bool {
    caller.cell == genesis.db.cell && caller.pool == genesis.db.pool
}

/// The epoch-key scope of a segment: its database's `{cell, pool}`.
pub fn scope_of(genesis: &SegmentGenesis) -> EpochScope {
    EpochScope {
        cell: genesis.db.cell.to_string(),
        pool: genesis.db.pool.to_string(),
    }
}

impl Segments {
    pub fn new(keeper: KeeperId, zone: impl Into<String>, quiet_ms: u64, capacity: usize) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            quiet_ms,
            capacity,
            expiry_ms: DEFAULT_EXPIRY_MS.max(quiet_ms.saturating_mul(MIN_EXPIRY_QUIETS)),
            young: VecDeque::new(),
            slots: HashMap::new(),
            day: 0,
            identity: None,
            verifier: None,
        }
    }

    /// Sets the verifier of the keepers' CA-bound identities this keeper
    /// checks a genesis's predecessor with (the cell CA).
    pub fn with_verifier(mut self, verifier: Arc<dyn IdentityVerifier>) -> Self {
        self.verifier = Some(verifier);
        self
    }

    /// Sets the identity this keeper signs fence replies with: its
    /// CA-bound TLS identity, whose certificate names this keeper.
    pub fn with_identity(mut self, identity: Arc<dyn IdentitySigner>) -> Self {
        self.identity = Some(identity);
        self
    }

    /// A state as a `Fenced` reply, signed over `accepted`, `chain` (the
    /// chain digest there) and the keeper's wall clock `wall_us` when the
    /// keeper has an identity and knows the chain.
    fn fenced(
        identity: Option<&dyn IdentitySigner>,
        id: SegmentId,
        mut state: SegState,
        chain: Option<Digest32>,
        wall_us: i64,
    ) -> SegReply {
        if let (Some(identity), Some(chain)) = (identity, chain) {
            let at_ms = u64::try_from(wall_us / 1000).unwrap_or(0);
            state.fence = SignedFenced::sign(identity, id, state.accepted, chain, at_ms).ok();
        }
        SegReply::Fenced(state)
    }

    /// Sets the epoch the next stored records are labelled with: the
    /// keeper's own day, from its clock.
    pub fn set_day(&mut self, day: u32) {
        self.day = day;
    }

    pub fn day(&self) -> u32 {
        self.day
    }

    /// The oldest epoch any record held here belongs to, per scope (Q20):
    /// a day absent from every scope's answer may be forgotten by this
    /// keeper.
    pub fn oldest_epochs(&self) -> BTreeMap<EpochScope, u32> {
        let mut oldest: BTreeMap<EpochScope, u32> = BTreeMap::new();
        for slot in self.slots.values() {
            if let Slot::Live(live) = slot
                && let Some(day) = live.days.keys().next()
            {
                let entry = oldest.entry(live.scope()).or_insert(*day);
                *entry = (*entry).min(*day);
            }
        }
        oldest
    }

    /// The day-`day` manifest of `cell` (SPEC r4 §2.9): for every live
    /// segment of the cell holding a record stored on `day`, its pool and
    /// the highest such position.
    pub fn manifest(&self, cell: &str, day: u32) -> Vec<(String, SegmentId, Lsn)> {
        let mut entries: Vec<(String, SegmentId, Lsn)> = self
            .slots
            .values()
            .filter_map(|slot| match slot {
                Slot::Live(live)
                    if live.days.contains_key(&day) && live.genesis.db.cell.to_string() == cell =>
                {
                    let last = live.records.iter().rposition(|held| held.day == day)?;
                    Some((
                        live.genesis.db.pool.to_string(),
                        live.id,
                        Lsn(live.floor.0 + 1 + last as u64),
                    ))
                }
                _ => None,
            })
            .collect();
        entries.sort();
        entries
    }

    /// This keeper's coverage facts: the newest writer-signed trim of
    /// every segment, live or dropped, that it received one for.
    pub fn floors(&self) -> Vec<SignedFloor> {
        let mut floors: Vec<SignedFloor> = self
            .slots
            .values()
            .filter_map(|slot| match slot {
                Slot::Live(live) => live.signed_floor().map(|floor| *floor),
                Slot::Tombstone { floor, .. } => floor.as_deref().cloned(),
            })
            .collect();
        floors.sort_by_key(|floor| floor.genesis.id());
        floors
    }

    /// The scope of a live segment.
    pub fn scope(&self, segment: SegmentId) -> Option<EpochScope> {
        self.genesis_of(segment).map(scope_of)
    }

    /// Drops from memory the bytes of every record of `scope` stored on
    /// `day`: its epoch key was forgotten. Returns how many were dropped.
    pub fn puncture(&mut self, scope: &EpochScope, day: u32) -> usize {
        let mut dropped = 0;
        for slot in self.slots.values_mut() {
            if let Slot::Live(live) = slot
                && live.days.contains_key(&day)
                && live.scope() == *scope
            {
                for held in live.records.iter_mut().filter(|h| h.day == day) {
                    if held.record.take().is_some() {
                        dropped += 1;
                    }
                }
            }
        }
        dropped
    }

    /// Re-applies an `Accepted` event whose records could not be opened:
    /// positions, masking bits, seals and epochs are known, the bytes are
    /// not. The chain is known at the batch's end (its seal), not inside.
    pub fn replay_unreadable(&mut self, event: Unreadable, now_ms: u64) {
        let Some(Slot::Live(live)) = self.slots.get_mut(&event.segment) else {
            return;
        };
        if event.at != Lsn(live.accepted.0 + 1) || event.masking.is_empty() {
            return;
        }
        let last = Lsn(event.at.0 + event.masking.len() as u64 - 1);
        let end_chain = event.seals.iter().find(|s| s.last == last).map(|s| s.chain);
        let count = event.masking.len();
        let held = event
            .masking
            .into_iter()
            .map(|masking| Held {
                record: None,
                masking,
                day: event.day,
            })
            .collect();
        let mut chains = vec![None; count];
        chains[count - 1] = end_chain;
        live.lay(held, chains, &event.seals);
        live.last_heard = now_ms;
    }

    /// Sets the keeper expiry, which must be at least
    /// [`MIN_EXPIRY_QUIETS`] × `q`.
    pub fn with_expiry(mut self, expiry_ms: u64) -> Result<Self, String> {
        if expiry_ms < self.quiet_ms.saturating_mul(MIN_EXPIRY_QUIETS) || expiry_ms == 0 {
            return Err(format!(
                "segment expiry {expiry_ms} ms must be at least {MIN_EXPIRY_QUIETS} × q ({} ms)",
                self.quiet_ms
            ));
        }
        self.expiry_ms = expiry_ms;
        Ok(self)
    }

    /// Keeper expiry (SPEC r4 §5.5): drops every segment created at least
    /// `expiry` ago that still holds no record (no append since genesis),
    /// leaving a tombstone `{fenced, accepted: base − 1}`. Keeper-local: no
    /// head is read. Returns the events to persist.
    pub fn expire(&mut self, now_ms: u64) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some((created, id)) = self.young.front().copied() {
            if now_ms.saturating_sub(created) < self.expiry_ms {
                break;
            }
            self.young.pop_front();
            if let Some(Slot::Live(live)) = self.slots.get(&id)
                && rules::expires(
                    now_ms,
                    created,
                    self.expiry_ms,
                    live.created == created,
                    live.accepted.0,
                    live.genesis.floor().0,
                )
            {
                let accepted = live.accepted;
                let chain = live.chain_at(accepted);
                let (commit, last_masking) = (live.commit, live.last_masking);
                let floor = live.signed_floor();
                self.slots.insert(
                    id,
                    Slot::Tombstone {
                        accepted,
                        chain,
                        floor,
                        commit,
                        last_masking,
                    },
                );
                events.push(Event::Dropped { segment: id });
            }
        }
        events
    }

    pub fn keeper(&self) -> KeeperId {
        self.keeper
    }

    pub fn quiet_ms(&self) -> u64 {
        self.quiet_ms
    }

    /// Live segments held.
    pub fn live(&self) -> usize {
        self.slots
            .values()
            .filter(|slot| matches!(slot, Slot::Live(_)))
            .count()
    }

    /// The keeper's view of `segment`, for tests and inspection.
    pub fn state(&self, segment: SegmentId) -> Option<SegState> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(live.state()),
            Slot::Tombstone {
                accepted,
                commit,
                last_masking,
                ..
            } => Some(tombstone(*accepted, *commit, *last_masking)),
        }
    }

    /// Every segment held, with its state.
    pub fn list(&self) -> Vec<(SegmentId, SegState)> {
        self.slots
            .keys()
            .filter_map(|id| Some((*id, self.state(*id)?)))
            .collect()
    }

    /// A live segment's genesis.
    pub fn genesis_of(&self, segment: SegmentId) -> Option<&SegmentGenesis> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(&live.genesis),
            Slot::Tombstone { .. } => None,
        }
    }

    /// Re-applies a persisted event on restart. Silence restarts at `now`:
    /// a keeper never reports a writer silent across its own restart.
    pub fn replay(&mut self, event: Event, now_ms: u64) {
        match event {
            Event::Created { genesis } => {
                let id = genesis.id();
                self.slots.entry(id).or_insert_with(|| {
                    let base = genesis.base;
                    let masking = genesis.masking_base;
                    Slot::Live(Box::new(Live {
                        id,
                        genesis,
                        records: VecDeque::new(),
                        chains: VecDeque::new(),
                        floor_chain: Some(chain_base(id)),
                        days: BTreeMap::new(),
                        touched: BTreeSet::new(),
                        trim_seal: None,
                        seals: BTreeMap::new(),
                        tip: None,
                        signed: None,
                        floor: Lsn(base.0 - 1),
                        accepted: Lsn(base.0 - 1),
                        commit: Lsn(base.0 - 1),
                        fenced: false,
                        last_masking: masking,
                        last_heard: now_ms,
                        created: now_ms,
                    }))
                });
                if let Some(Slot::Live(live)) = self.slots.get(&id)
                    && live.created == now_ms
                    && live.accepted == live.genesis.floor()
                {
                    self.young.push_back((now_ms, id));
                }
            }
            Event::Accepted {
                segment,
                at,
                records,
                seals,
                day,
                ..
            } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment)
                    && let Ok(skip) = live.extension(at, &records)
                {
                    let new: Vec<Record> = records.into_iter().skip(skip).collect();
                    if live.chains_after(&new).is_some() {
                        live.extend(new, &seals, day);
                        live.last_heard = now_ms;
                    }
                }
            }
            Event::Fenced { segment } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    live.fenced = true;
                }
            }
            Event::Trimmed {
                segment,
                through,
                chain,
                seal,
            } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    live.trim(through, chain);
                    live.note_trim_seal(seal);
                }
            }
            Event::Dropped { segment } => {
                let tombstone = match self.slots.remove(&segment) {
                    Some(Slot::Live(live)) => Slot::Tombstone {
                        accepted: live.accepted,
                        chain: live.chain_at(live.accepted),
                        floor: live.signed_floor(),
                        commit: live.commit,
                        last_masking: live.last_masking,
                    },
                    Some(tombstone @ Slot::Tombstone { .. }) => tombstone,
                    None => Slot::Tombstone {
                        accepted: Lsn(0),
                        chain: None,
                        floor: None,
                        commit: Lsn(0),
                        last_masking: Lsn(0),
                    },
                };
                self.slots.insert(segment, tombstone);
            }
        }
    }

    /// [`Segments::step_witnessed`] with a wall clock at zero.
    pub fn step(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        request: SegRequest,
    ) -> (SegReply, Vec<Event>) {
        self.step_witnessed(caller, now_ms, 0, request)
    }

    /// Decides one request. Returns the reply and the events to persist
    /// (already applied to the state) before the reply is sent. `now_ms`
    /// is the keeper's monotonic clock (silence); `wall_us` its wall clock,
    /// which an append ack and its event carry as a witness and nothing
    /// else reads.
    pub fn step_witnessed(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        wall_us: i64,
        request: SegRequest,
    ) -> (SegReply, Vec<Event>) {
        let expired = self.expire(now_ms);
        let (reply, mut events) = self.decide(caller, now_ms, wall_us, request);
        if !expired.is_empty() {
            events.splice(0..0, expired);
        }
        (reply, events)
    }

    fn decide(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        wall_us: i64,
        request: SegRequest,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        if let SegRequest::Genesis { genesis } = request {
            return self.genesis(caller, now_ms, genesis);
        }
        let id = request.segment();
        let live = match self.slots.get_mut(&id) {
            None => return refused(SegRefusal::NotFound),
            Some(Slot::Tombstone {
                accepted,
                chain,
                commit,
                last_masking,
                ..
            }) => {
                let chain = *chain;
                let state = tombstone(*accepted, *commit, *last_masking);
                return match request {
                    SegRequest::Fence { .. } => (
                        Self::fenced(self.identity.as_deref(), id, state, chain, wall_us),
                        Vec::new(),
                    ),
                    SegRequest::Query { .. } | SegRequest::Drop { .. } => {
                        (SegReply::Fenced(state), Vec::new())
                    }
                    SegRequest::Append { .. } | SegRequest::Beacon { .. } => {
                        refused(SegRefusal::Expired)
                    }
                    _ => refused(SegRefusal::Fenced),
                };
            }
            Some(Slot::Live(live)) => live,
        };
        let writer = caller.key == live.genesis.writer;
        let scoped = in_scope(caller, &live.genesis);
        match request {
            SegRequest::Genesis { .. } => unreachable!("handled above"),
            SegRequest::Append {
                at, records, seal, ..
            } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                if !rules::may_store(false, live.fenced) {
                    return refused(SegRefusal::Fenced);
                }
                live.last_heard = now_ms;
                if records.is_empty() || seal.last.0 != at.0 + records.len() as u64 - 1 {
                    return refused(SegRefusal::Malformed);
                }
                let skip = match live.extension(at, &records) {
                    Ok(skip) => skip,
                    Err(refusal) => return refused(refusal),
                };
                if skip == records.len() {
                    // A retry of held positions: nothing new is stored.
                    if live.chain_at(seal.last) == Some(seal.chain) && live.verifies(&seal) {
                        live.note(&seal);
                    }
                    return (
                        SegReply::Accepted {
                            accepted: live.accepted,
                            witnessed_us: wall_us,
                        },
                        Vec::new(),
                    );
                }
                let new: Vec<Record> = records.into_iter().skip(skip).collect();
                let Some(chains) = live.chains_after(&new) else {
                    return refused(SegRefusal::Forged);
                };
                let from = Lsn(at.0 + skip as u64);
                let chain_extends = chains.last() == Some(&seal.chain);
                let seal_valid = chain_extends && live.verifies(&seal);
                if !rules::admits_append(
                    writer,
                    live.fenced,
                    live.accepted.0,
                    from.0,
                    chain_extends,
                    seal_valid,
                ) {
                    return refused(SegRefusal::Forged);
                }
                live.extend(new.clone(), &[seal], self.day);
                (
                    SegReply::Accepted {
                        accepted: live.accepted,
                        witnessed_us: wall_us,
                    },
                    vec![Event::Accepted {
                        segment: id,
                        at: from,
                        records: new,
                        seals: vec![seal],
                        witnessed_us: wall_us,
                        day: self.day,
                    }],
                )
            }
            SegRequest::Beacon { seal, .. } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                if live.fenced {
                    return refused(SegRefusal::Fenced);
                }
                live.last_heard = now_ms;
                if !live.verifies(&seal) {
                    return refused(SegRefusal::Forged);
                }
                live.note(&seal);
                (SegReply::State(live.state()), Vec::new())
            }
            SegRequest::Fence { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                let silent = now_ms.saturating_sub(live.last_heard);
                let wait = rules::fence_wait(writer, live.fenced, silent, self.quiet_ms);
                if wait > 0 {
                    return refused(SegRefusal::NotSilent { remaining_ms: wait });
                }
                let was = live.fenced;
                live.fenced = rules::fenced_after(was, true);
                let events = if was {
                    Vec::new()
                } else {
                    vec![Event::Fenced { segment: id }]
                };
                let state = live.state();
                let chain = live.chain_at(state.accepted);
                (
                    Self::fenced(self.identity.as_deref(), id, state, chain, wall_us),
                    events,
                )
            }
            SegRequest::Repair {
                at, records, seals, ..
            } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !rules::may_store(true, live.fenced) {
                    return refused(SegRefusal::NotFenced);
                }
                let skip = match live.extension(at, &records) {
                    Ok(skip) => skip,
                    Err(refusal) => return refused(refusal),
                };
                if skip == records.len() {
                    return (SegReply::State(live.state()), Vec::new());
                }
                let mut new: Vec<Record> = records.into_iter().skip(skip).collect();
                // Only records some writer seal covers: the seal's chain
                // digest must be what this keeper's own chain reaches.
                let Some(chains) = live.chains_after(&new) else {
                    return refused(SegRefusal::Forged);
                };
                let from = Lsn(at.0 + skip as u64);
                let len = new.len() as u64;
                let covered: Vec<BatchSeal> = seals
                    .into_iter()
                    .filter(|seal| {
                        let chain_matches = seal.last >= from
                            && chains.get((seal.last.0 - from.0) as usize) == Some(&seal.chain);
                        let seal_valid = chain_matches && live.verifies(seal);
                        rules::seal_covers(from.0, len, seal.last.0, chain_matches, seal_valid)
                    })
                    .collect();
                let top = covered.iter().map(|seal| seal.last.0).max();
                let Some(kept) = rules::repair_keeps(live.fenced, live.accepted.0, from.0, len, top)
                else {
                    return refused(SegRefusal::Forged);
                };
                new.truncate(kept as usize);
                live.extend(new.clone(), &covered, self.day);
                (
                    SegReply::State(live.state()),
                    vec![Event::Accepted {
                        segment: id,
                        at: from,
                        records: new,
                        seals: covered,
                        witnessed_us: wall_us,
                        day: self.day,
                    }],
                )
            }
            SegRequest::Query { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                (SegReply::State(live.state()), Vec::new())
            }
            SegRequest::Read { from, max, .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if from <= live.floor && from >= live.genesis.base {
                    return refused(SegRefusal::Trimmed { floor: live.floor });
                }
                let start = from.max(live.genesis.base).max(Lsn(live.floor.0 + 1));
                let mut records: Vec<(Lsn, Record)> = Vec::new();
                for at in (start.0..=live.accepted.0).take(max.min(super::wire::MAX_RECORDS) as usize) {
                    match live.held(Lsn(at)) {
                        Some(Held {
                            record: Some(record),
                            ..
                        }) => records.push((Lsn(at), record.clone())),
                        // A punctured record ends the page; first, it refuses.
                        Some(Held { day, .. }) if records.is_empty() => {
                            return refused(SegRefusal::Punctured { day: *day });
                        }
                        _ => break,
                    }
                }
                let chain = match live.chain_at(Lsn(start.0 - 1)) {
                    Some(chain) => chain,
                    None if records.is_empty() => Digest32::default(),
                    // The chain below the page sits inside a punctured batch.
                    None => {
                        let day = live.held(Lsn(start.0 - 1)).map_or(0, |h| h.day);
                        return refused(SegRefusal::Punctured { day });
                    }
                };
                let end = records.last().map_or(live.floor, |(at, _)| *at);
                // An empty page past `accepted` (or of an empty segment) has
                // `end < start`: no seals, and no inverted range.
                let seals = if start <= end {
                    live.seals.range(start..=end).map(|(_, s)| *s).collect()
                } else {
                    Vec::new()
                };
                (
                    SegReply::Records {
                        state: live.state(),
                        // Past `accepted` the page is empty and the chain moot.
                        chain,
                        records,
                        seals,
                    },
                    Vec::new(),
                )
            }
            SegRequest::Describe { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                (
                    SegReply::Described {
                        genesis: live.genesis.clone(),
                    },
                    Vec::new(),
                )
            }
            SegRequest::Trim { through, seal, .. } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                if let Some(seal) = &seal
                    && (seal.through > through
                        || !seal.verifies(&live.genesis, id)
                        || live.chain_at(seal.through).is_some_and(|c| c != seal.chain))
                {
                    return refused(SegRefusal::Forged);
                }
                let seal = seal.map(FloorSeal::from).filter(|s| live.newer(s));
                let local = rules::trim_floor(live.floor.0, live.accepted.0, through.0).map(Lsn);
                let Some(through) = local.or(seal.as_ref().map(|_| live.floor)) else {
                    return (SegReply::State(live.state()), Vec::new());
                };
                let chain = live.chain_at(through);
                live.trim(through, chain);
                live.note_trim_seal(seal.clone());
                (
                    SegReply::State(live.state()),
                    vec![Event::Trimmed {
                        segment: id,
                        through,
                        chain,
                        seal,
                    }],
                )
            }
            SegRequest::Floor { seal, .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !seal.verifies(&live.genesis, self.verifier.as_deref().unwrap_or(&NoIdentities))
                    || live.chain_at(seal.through).is_some_and(|c| c != seal.chain)
                {
                    return refused(SegRefusal::Forged);
                }
                if !live.newer(&seal) {
                    return (SegReply::State(live.state()), Vec::new());
                }
                // Every record at or below `seal.through` is in a root: the
                // keeper may forget them, as a writer's trim lets it.
                let through = rules::trim_floor(live.floor.0, live.accepted.0, seal.through.0)
                    .map_or(live.floor, Lsn);
                let chain = live.chain_at(through);
                live.trim(through, chain);
                live.note_trim_seal(Some(seal.clone()));
                (
                    SegReply::State(live.state()),
                    vec![Event::Trimmed {
                        segment: id,
                        through,
                        chain,
                        seal: Some(seal),
                    }],
                )
            }
            SegRequest::Drop { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !live.fenced {
                    return refused(SegRefusal::NotFenced);
                }
                let state = live.state();
                let chain = live.chain_at(state.accepted);
                let floor = live.signed_floor();
                self.slots.insert(
                    id,
                    Slot::Tombstone {
                        accepted: state.accepted,
                        chain,
                        floor,
                        commit: state.commit,
                        last_masking: state.last_masking,
                    },
                );
                (
                    SegReply::Fenced(state),
                    vec![Event::Dropped { segment: id }],
                )
            }
        }
    }

    fn genesis(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        genesis: SegmentGenesis,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        if !in_scope(caller, &genesis) {
            return refused(SegRefusal::NotInScope);
        }
        if genesis.format != journal_contract::next::log::LOG_FORMAT {
            return refused(SegRefusal::FormatUnsupported);
        }
        if !genesis.well_formed() {
            return refused(SegRefusal::Malformed);
        }
        // SPEC r4 §3.2: a successor is created only over a predecessor that
        // holds, so a forged or minority link never gets a quorum.
        let verifier: &dyn IdentityVerifier = match &self.verifier {
            Some(verifier) => verifier.as_ref(),
            None => &NoIdentities,
        };
        if !predecessor_holds(&genesis, verifier) {
            return refused(SegRefusal::Forged);
        }
        // Q6(d): this keeper is a member under the zone its own certificate names.
        if !genesis
            .members
            .iter()
            .any(|m| m.keeper == self.keeper && m.zone == self.zone)
        {
            return refused(SegRefusal::NotMember);
        }
        let id = genesis.id();
        match self.slots.get(&id) {
            Some(Slot::Live(live)) if !live.fenced => return (SegReply::Created, Vec::new()),
            Some(_) => return refused(SegRefusal::Fenced),
            None => {}
        }
        if self.live() >= self.capacity {
            return refused(SegRefusal::Full);
        }
        let event = Event::Created { genesis };
        self.replay(event.clone(), now_ms);
        (SegReply::Created, vec![event])
    }
}

/// A test writer: a segment key and the chain it signs (phase 2 step 0).
#[cfg(test)]
pub(crate) struct TestWriter {
    signer: journal_history::Signer,
    segment: SegmentId,
    chain: Digest32,
    last: Lsn,
}

#[cfg(test)]
impl TestWriter {
    /// The public segment key of `seed`, for a genesis.
    pub(crate) fn key(seed: u8) -> [u8; 32] {
        journal_history::Signer::from_seed(&[seed; 32]).public_key()
    }

    /// The writer of `genesis`, whose `segment_key` is `key(seed)`.
    pub(crate) fn new(seed: u8, genesis: &SegmentGenesis) -> Self {
        let segment = genesis.id();
        Self {
            signer: journal_history::Signer::from_seed(&[seed; 32]),
            segment,
            chain: chain_base(segment),
            last: genesis.floor(),
        }
    }

    pub(crate) fn seal(&self, last: Lsn, chain: Digest32, commit: Lsn) -> BatchSeal {
        super::sign_seal(&self.signer, self.segment, last, chain, commit)
    }

    /// A durable seal (a flush root's) at `last`.
    pub(crate) fn durable(&self, last: Lsn, chain: Digest32, commit: Lsn) -> BatchSeal {
        super::sign_durable_seal(&self.signer, self.segment, last, chain, commit)
    }

    /// A trim through the last append, with the writer's seal there.
    pub(crate) fn trim(&self) -> SegRequest {
        SegRequest::Trim {
            segment: self.segment,
            through: self.last,
            seal: Some(TrimSeal::sign(&self.signer, self.segment, self.last, self.chain)),
        }
    }

    /// The next append of `records`, signed.
    pub(crate) fn append(&mut self, records: Vec<Record>, commit: Lsn) -> SegRequest {
        let at = Lsn(self.last.0 + 1);
        self.chain = records
            .iter()
            .fold(self.chain, |chain, record| chain_step(&chain, record));
        self.last = Lsn(self.last.0 + records.len() as u64);
        SegRequest::Append {
            segment: self.segment,
            at,
            records,
            seal: self.seal(self.last, self.chain, commit),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use journal_contract::next::log::{DbId, DbRef, LOG_FORMAT, Member, NodeId};

    fn caller(key: u8) -> Caller {
        Caller {
            key: [key; 32],
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
        }
    }

    fn genesis(nonce: u128) -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(1),
            },
            writer: [1; 32],
            writer_node: NodeId(1),
            segment_key: TestWriter::key(1),
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: ["a", "b", "c"]
                .iter()
                .zip(1..)
                .map(|(zone, k)| Member {
                    keeper: KeeperId(k),
                    zone: (*zone).to_owned(),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce,
        }
    }

    fn rec(b: &'static [u8]) -> Record {
        Record::plain(Bytes::from_static(b))
    }

    /// SPEC r4 §3.2: a keeper creates a successor only over a predecessor
    /// that holds. A `Segment` link needs a CA-signed quorum certificate
    /// admitting its `end` and `chain` (a forged reply, a minority, another
    /// `end`, an impostor's key are refused); a `Root` needs a basis that
    /// admits it (a stripped basis is refused). A keeper without a verifier
    /// takes only predecessors that need no signature.
    #[test]
    fn a_keeper_refuses_a_genesis_whose_predecessor_does_not_hold() {
        use journal_contract::next::log::{
            EMPTY_CHAIN, FenceCertificate, RootBasis, identity::TestIdentities,
        };
        let ids = Arc::new(TestIdentities::new());
        // The old segment: base 4, empty (its floor 3 is its end).
        let mut old = genesis(1);
        old.base = Lsn(4);
        let old_id = old.id();
        let chain = chain_base(old_id);
        let reply = |k: u128, accepted: u64, chain| {
            SignedFenced::sign(&ids.issue(KeeperId(k)), old_id, Lsn(accepted), chain, 1_000).unwrap()
        };
        let quorum = FenceCertificate {
            replies: vec![reply(1, 3, chain), reply(2, 3, chain)],
        };
        let successor = |nonce, predecessor| {
            let mut g = genesis(nonce);
            g.base = Lsn(4);
            g.predecessor = predecessor;
            g
        };
        let link_at = |base: u64, end: u64, fence: FenceCertificate| Predecessor::Segment {
            id: old_id,
            base: Lsn(base),
            end: Lsn(end),
            members: old.members.clone(),
            chain,
            seal: None,
            fence,
            checkpoint: None,
        };
        let link = |end: u64, fence| link_at(4, end, fence);
        let create = |keeper: &mut Segments, g: SegmentGenesis| {
            keeper.step(&caller(1), 0, SegRequest::Genesis { genesis: g }).0
        };
        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16).with_verifier(ids.clone());
        let mut forged = quorum.clone();
        forged.replies[1].signature.signature[0] ^= 1;
        let mut minority = quorum.clone();
        minority.replies.truncate(1);
        let mut impostor = quorum.clone();
        impostor.replies[1] =
            SignedFenced::sign(&TestIdentities::untrusted(KeeperId(2), 9), old_id, Lsn(3), chain, 1_000)
                .unwrap();
        for (nonce, bad) in [
            (10, link(3, forged)),
            (11, link(3, minority)),
            // A link claiming a later base: the replies sit below its
            // floor, which the keeper now knows exactly.
            (12, link_at(5, 4, quorum.clone())),
            (13, link(3, impostor)),
            (
                14,
                Predecessor::Root {
                    digest: [0; 32],
                    through: Lsn(3),
                    chain,
                    basis: RootBasis::Empty,
                },
            ),
        ] {
            let mut g = successor(nonce, bad);
            if let Predecessor::Segment { end, .. } = &g.predecessor {
                g.base = Lsn(end.0 + 1);
            }
            assert_eq!(create(&mut keeper, g), SegReply::Refused(SegRefusal::Forged), "nonce {nonce}");
        }
        // Not contiguous: an end below the old floor, or an unsealed end
        // above it, is not a genesis's shape.
        for (nonce, bad) in [(15, link(2, quorum.clone())), (16, link_at(2, 3, quorum.clone()))] {
            let mut g = successor(nonce, bad);
            if let Predecessor::Segment { end, .. } = &g.predecessor {
                g.base = Lsn(end.0 + 1);
            }
            assert_eq!(create(&mut keeper, g), SegReply::Refused(SegRefusal::Malformed), "nonce {nonce}");
        }
        assert_eq!(create(&mut keeper, successor(20, link(3, quorum.clone()))), SegReply::Created);
        let mut first = genesis(21);
        first.predecessor = Predecessor::Root {
            digest: [0; 32],
            through: Lsn(0),
            chain: EMPTY_CHAIN,
            basis: RootBasis::Empty,
        };
        assert_eq!(create(&mut keeper, first.clone()), SegReply::Created);
        // No verifier: no certificate is taken; create's root still is.
        let mut blind = Segments::new(KeeperId(1), "a", 1000, 16);
        assert_eq!(
            create(&mut blind, successor(30, link(3, quorum))),
            SegReply::Refused(SegRefusal::Forged)
        );
        assert_eq!(create(&mut blind, first), SegReply::Created);
    }

    /// A keeper creates a successor whose link carries a checkpoint only
    /// when the checkpoint holds: the old key and genesis digest recompute
    /// the old id, the seal at exactly `through` (with `commit ≥ through`)
    /// verifies under that key, and `through ≤ end`. A forged checkpoint is
    /// refused at genesis (`Malformed`: it is part of the genesis's shape).
    #[test]
    fn a_forged_checkpoint_is_refused_at_genesis() {
        use journal_contract::next::log::{
            Checkpoint, DurableRoot, FenceCertificate, SignedFenced, chain_fold,
            identity::TestIdentities, root_digest,
        };
        let ids = Arc::new(TestIdentities::new());
        // The old segment: base 4, records at 4 and 5, flushed at 5.
        let mut old = genesis(1);
        old.base = Lsn(4);
        let old_id = old.id();
        let records = [rec(b"a"), rec(b"b")];
        let chain = chain_fold(chain_base(old_id), &records);
        let writer = TestWriter::new(1, &old);
        let durable = DurableRoot {
            root: root_digest(b"F"),
            through: Lsn(5),
            chain,
            seal: writer.durable(Lsn(5), chain, Lsn(5)),
            last_masking: Lsn(0),
        };
        let reply = |k: u128| {
            SignedFenced::sign(&ids.issue(KeeperId(k)), old_id, Lsn(5), chain, 1_000).unwrap()
        };
        let link = |checkpoint| Predecessor::Segment {
            id: old_id,
            base: Lsn(4),
            end: Lsn(5),
            members: old.members.clone(),
            chain,
            seal: Some(writer.seal(Lsn(5), chain, Lsn(5))),
            fence: FenceCertificate {
                replies: vec![reply(1), reply(2)],
            },
            checkpoint,
        };
        let successor = |nonce, checkpoint| {
            let mut g = genesis(nonce);
            g.base = Lsn(6);
            g.predecessor = link(checkpoint);
            g
        };
        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16).with_verifier(ids.clone());
        let mut create = |g: SegmentGenesis| keeper.step(&caller(1), 0, SegRequest::Genesis { genesis: g }).0;
        let good = Checkpoint::of(durable, &old);
        let stranger = TestWriter::new(9, &old);
        let mut low = durable;
        low.seal = writer.durable(Lsn(5), chain, Lsn(4));
        let mut other_key = Checkpoint::of(
            DurableRoot {
                seal: stranger.durable(Lsn(5), chain, Lsn(5)),
                ..durable
            },
            &old,
        );
        other_key.segment_key = TestWriter::key(9);
        for (nonce, bad) in [
            (
                10,
                Checkpoint {
                    root: DurableRoot {
                        seal: stranger.durable(Lsn(5), chain, Lsn(5)),
                        ..durable
                    },
                    ..good
                },
            ),
            (11, other_key),
            (12, Checkpoint::of(low, &old)),
            // A batch seal at the same position is no durable seal.
            (
                14,
                Checkpoint {
                    root: DurableRoot {
                        seal: writer.seal(Lsn(5), chain, Lsn(5)),
                        ..durable
                    },
                    ..good
                },
            ),
            (
                13,
                Checkpoint {
                    genesis_digest: [0; 32],
                    ..good
                },
            ),
        ] {
            assert_eq!(
                create(successor(nonce, Some(Box::new(bad)))),
                SegReply::Refused(SegRefusal::Malformed),
                "nonce {nonce}"
            );
        }
        assert_eq!(create(successor(20, Some(Box::new(good)))), SegReply::Created);
        assert_eq!(create(successor(21, None)), SegReply::Created);
    }

    #[test]
    fn a_read_larger_than_one_wire_page_leaves_the_suffix_for_the_next_read() {
        use super::super::wire::{MAX_RECORDS, decode_reply, encode_reply};

        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16);
        let genesis = genesis(1);
        let segment = genesis.id();
        let writer = caller(1);
        let mut signer = TestWriter::new(1, &genesis);
        assert_eq!(
            keeper.step(&writer, 0, SegRequest::Genesis { genesis }).0,
            SegReply::Created
        );
        let last = u64::from(MAX_RECORDS) + 1;
        let mut next = 1;
        while next <= last {
            let count = (last - next + 1).min(journal_contract::MAX_APPEND_RECORDS as u64);
            let accepted = Lsn(next + count - 1);
            let request = signer.append(vec![rec(b"r"); count as usize], Lsn(0));
            assert_eq!(
                keeper.step(&writer, 0, request).0,
                SegReply::Accepted {
                    accepted,
                    witnessed_us: 0
                }
            );
            next = accepted.0 + 1;
        }

        let read = |from| SegRequest::Read {
            segment,
            from,
            max: MAX_RECORDS + 1,
        };
        let page = keeper.step(&writer, 0, read(Lsn(1))).0;
        assert_eq!(decode_reply(&encode_reply(&page)), Some(page.clone()));
        let SegReply::Records { records, seals, .. } = page else {
            panic!("expected a read page")
        };
        assert!(
            !seals.is_empty(),
            "a page carries the seals of the batches it ends"
        );
        assert_eq!(records.len(), MAX_RECORDS as usize);
        assert_eq!(
            records.last().map(|(at, _)| *at),
            Some(Lsn(u64::from(MAX_RECORDS)))
        );

        let tail = keeper.step(&writer, 0, read(Lsn(last))).0;
        let SegReply::Records { records, .. } = tail else {
            panic!("expected the remaining record")
        };
        assert_eq!(records, vec![(Lsn(last), rec(b"r"))]);
    }

    /// A read at or past `accepted + 1` answers an empty page; it once
    /// panicked on an inverted seal range (found by `law_tests`).
    #[test]
    fn a_read_past_accepted_answers_an_empty_page() {
        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16);
        let g = genesis(10);
        let id = g.id();
        let mut writer = TestWriter::new(1, &g);
        keeper.step(&caller(1), 0, SegRequest::Genesis { genesis: g });
        let read = |from| SegRequest::Read {
            segment: id,
            from: Lsn(from),
            max: 8,
        };
        for from in [1, 2] {
            let SegReply::Records { records, seals, .. } = keeper.step(&caller(1), 0, read(from)).0
            else {
                panic!("expected a page")
            };
            assert!(records.is_empty() && seals.is_empty());
        }
        keeper.step(&caller(1), 0, writer.append(vec![rec(b"a")], Lsn(0)));
        let SegReply::Records { records, seals, .. } = keeper.step(&caller(1), 0, read(2)).0 else {
            panic!("expected a page")
        };
        assert!(records.is_empty() && seals.is_empty());
    }

    #[test]
    fn appends_come_only_from_the_writer_and_stop_at_the_fence() {
        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16);
        let g = genesis(1);
        let id = g.id();
        let writer = TestWriter::new(1, &g);
        assert_eq!(
            keeper
                .step(&caller(1), 0, SegRequest::Genesis { genesis: g })
                .0,
            SegReply::Created
        );
        // Signed as the first batch, whatever its position.
        let append = |at: u64, r: Record| {
            let chain = chain_step(&chain_base(id), &r);
            SegRequest::Append {
                segment: id,
                at: Lsn(at),
                seal: writer.seal(Lsn(at), chain, Lsn(0)),
                records: vec![r],
            }
        };
        assert_eq!(
            keeper.step(&caller(2), 0, append(1, rec(b"x"))).0,
            SegReply::Refused(SegRefusal::NotWriter)
        );
        assert_eq!(
            keeper.step(&caller(1), 0, append(1, rec(b"a"))).0,
            SegReply::Accepted {
                accepted: Lsn(1),
                witnessed_us: 0
            }
        );
        // A retry with the same bytes is idempotent; other bytes conflict.
        assert_eq!(
            keeper.step(&caller(1), 0, append(1, rec(b"a"))).0,
            SegReply::Accepted {
                accepted: Lsn(1),
                witnessed_us: 0
            }
        );
        assert_eq!(
            keeper.step(&caller(1), 0, append(1, rec(b"z"))).0,
            SegReply::Refused(SegRefusal::Conflict { at: Lsn(1) })
        );
        assert_eq!(
            keeper.step(&caller(1), 0, append(3, rec(b"c"))).0,
            SegReply::Refused(SegRefusal::Gap { accepted: Lsn(1) })
        );
        // A seal that does not match the chain is refused.
        assert_eq!(
            keeper.step(&caller(1), 0, append(2, rec(b"b"))).0,
            SegReply::Refused(SegRefusal::Forged)
        );
        // A non-writer must wait for silence; the writer may fence at once.
        assert_eq!(
            keeper
                .step(&caller(2), 500, SegRequest::Fence { segment: id })
                .0,
            SegReply::Refused(SegRefusal::NotSilent { remaining_ms: 500 })
        );
        let (reply, events) = keeper.step(&caller(2), 1000, SegRequest::Fence { segment: id });
        assert!(matches!(
            reply,
            SegReply::Fenced(SegState {
                fenced: true,
                accepted: Lsn(1),
                ..
            })
        ));
        assert_eq!(events, vec![Event::Fenced { segment: id }]);
        assert_eq!(
            keeper.step(&caller(1), 1000, append(1, rec(b"b"))).0,
            SegReply::Refused(SegRefusal::Fenced)
        );
        // Anyone in scope may fence a fenced segment again (no-op).
        assert!(matches!(
            keeper
                .step(&caller(3), 1000, SegRequest::Fence { segment: id })
                .0,
            SegReply::Fenced(_)
        ));
    }

    #[test]
    fn a_dropped_segment_leaves_a_tombstone() {
        let mut keeper = Segments::new(KeeperId(1), "a", 0, 16);
        let g = genesis(2);
        let id = g.id();
        let mut writer = TestWriter::new(1, &g);
        keeper.step(&caller(1), 0, SegRequest::Genesis { genesis: g.clone() });
        assert_eq!(
            keeper
                .step(&caller(2), 0, SegRequest::Drop { segment: id })
                .0,
            SegReply::Refused(SegRefusal::NotFenced)
        );
        keeper.step(&caller(1), 0, SegRequest::Fence { segment: id });
        assert!(matches!(
            keeper
                .step(&caller(2), 0, SegRequest::Drop { segment: id })
                .0,
            SegReply::Fenced(_)
        ));
        assert_eq!(
            keeper
                .step(&caller(1), 0, SegRequest::Genesis { genesis: g })
                .0,
            SegReply::Refused(SegRefusal::Fenced)
        );
        assert_eq!(
            keeper
                .step(&caller(1), 0, writer.append(vec![rec(b"late")], Lsn(0)))
                .0,
            SegReply::Refused(SegRefusal::Expired)
        );
    }

    #[test]
    fn genesis_needs_three_zones_and_this_keepers_own_zone() {
        let mut keeper = Segments::new(KeeperId(1), "a", 0, 16);
        let mut g = genesis(3);
        g.members[2].zone = "b".to_owned();
        assert_eq!(
            keeper
                .step(&caller(1), 0, SegRequest::Genesis { genesis: g })
                .0,
            SegReply::Refused(SegRefusal::Malformed)
        );
        let mut elsewhere = Segments::new(KeeperId(1), "z", 0, 16);
        assert_eq!(
            elsewhere
                .step(
                    &caller(1),
                    0,
                    SegRequest::Genesis {
                        genesis: genesis(4)
                    }
                )
                .0,
            SegReply::Refused(SegRefusal::NotMember)
        );
    }

    #[test]
    fn repair_extends_only_a_fenced_prefix_and_replay_restores_state() {
        let mut keeper = Segments::new(KeeperId(1), "a", 0, 16);
        let g = genesis(5);
        let id = g.id();
        let writer = TestWriter::new(1, &g);
        let mut log = Vec::new();
        let mut run = |keeper: &mut Segments, who: u8, request| {
            let (reply, events) = keeper.step(&caller(who), 0, request);
            log.extend(events);
            reply
        };
        run(&mut keeper, 1, SegRequest::Genesis { genesis: g.clone() });
        let records = vec![rec(b"a"), Record::masking(Bytes::from_static(b"m"))];
        let chain = records
            .iter()
            .fold(chain_base(id), |c, r| chain_step(&c, r));
        let repair = SegRequest::Repair {
            segment: id,
            at: Lsn(1),
            records,
            seals: vec![writer.seal(Lsn(2), chain, Lsn(2))],
        };
        assert_eq!(
            run(&mut keeper, 2, repair.clone()),
            SegReply::Refused(SegRefusal::NotFenced)
        );
        run(&mut keeper, 2, SegRequest::Fence { segment: id });
        assert!(matches!(
            run(&mut keeper, 2, repair),
            SegReply::State(SegState {
                accepted: Lsn(2),
                last_masking: Lsn(2),
                commit: Lsn(2),
                ..
            })
        ));
        let mut restarted = Segments::new(KeeperId(1), "a", 0, 16);
        for event in log {
            restarted.replay(event, 0);
        }
        assert_eq!(restarted.state(id), keeper.state(id));
    }

    /// Step 0: a repairer cannot inject a record the writer never wrote,
    /// nor flip a masking bit, nor pass off unsealed records.
    #[test]
    fn repair_refuses_records_no_writer_seal_covers() {
        let mut keeper = Segments::new(KeeperId(1), "a", 0, 16);
        let g = genesis(6);
        let id = g.id();
        let mut writer = TestWriter::new(1, &g);
        keeper.step(&caller(1), 0, SegRequest::Genesis { genesis: g.clone() });
        // The writer's batch [1, 2], which this keeper never received.
        let written = vec![rec(b"a"), rec(b"b")];
        let SegRequest::Append { seal, .. } = writer.append(written.clone(), Lsn(0)) else {
            unreachable!()
        };
        keeper.step(&caller(2), 0, SegRequest::Fence { segment: id });
        let repair = |records: Vec<Record>, seals: Vec<BatchSeal>| SegRequest::Repair {
            segment: id,
            at: Lsn(1),
            records,
            seals,
        };
        // A forged record under the writer's genuine seal.
        let forged = vec![rec(b"a"), rec(b"evil")];
        assert_eq!(
            keeper
                .step(&caller(2), 0, repair(forged.clone(), vec![seal]))
                .0,
            SegReply::Refused(SegRefusal::Forged)
        );
        // A forged record with a seal the repairer signed with its own key.
        let chain = forged.iter().fold(chain_base(id), |c, r| chain_step(&c, r));
        let impostor = TestWriter::new(9, &g).seal(Lsn(2), chain, Lsn(2));
        assert_eq!(
            keeper.step(&caller(2), 0, repair(forged, vec![impostor])).0,
            SegReply::Refused(SegRefusal::Forged)
        );
        // A masking bit flipped on a genuine record.
        let flipped = vec![rec(b"a"), Record::masking(Bytes::from_static(b"b"))];
        assert_eq!(
            keeper.step(&caller(2), 0, repair(flipped, vec![seal])).0,
            SegReply::Refused(SegRefusal::Forged)
        );
        // Genuine records without their seal.
        assert_eq!(
            keeper
                .step(&caller(2), 0, repair(written.clone(), Vec::new()))
                .0,
            SegReply::Refused(SegRefusal::Forged)
        );
        assert_eq!(keeper.state(id).unwrap().accepted, Lsn(0));
        // Genuine records with a forged tail past the seal: only the sealed
        // prefix is accepted.
        let mut longer = written;
        longer.push(rec(b"tail"));
        assert!(matches!(
            keeper.step(&caller(2), 0, repair(longer, vec![seal])).0,
            SegReply::State(SegState {
                accepted: Lsn(2),
                ..
            })
        ));
    }

    #[test]
    fn expiry_tombstones_only_old_empty_segments_and_is_bounded() {
        assert!(
            Segments::new(KeeperId(1), "a", 1000, 16)
                .with_expiry(59_000)
                .is_err()
        );
        let mut keeper = Segments::new(KeeperId(1), "a", 1000, 16)
            .with_expiry(60_000)
            .unwrap();
        let (empty, full, young) = (genesis(7), genesis(8), genesis(9));
        let mut writer = TestWriter::new(1, &full);
        keeper.step(
            &caller(1),
            0,
            SegRequest::Genesis {
                genesis: empty.clone(),
            },
        );
        keeper.step(
            &caller(1),
            0,
            SegRequest::Genesis {
                genesis: full.clone(),
            },
        );
        keeper.step(
            &caller(1),
            30_000,
            SegRequest::Genesis {
                genesis: young.clone(),
            },
        );
        keeper.step(&caller(1), 1, writer.append(vec![rec(b"r")], Lsn(0)));
        assert!(keeper.expire(59_999).is_empty());
        assert_eq!(
            keeper.expire(60_000),
            vec![Event::Dropped {
                segment: empty.id()
            }]
        );
        assert_eq!(keeper.state(empty.id()).unwrap().accepted, Lsn(0));
        assert!(keeper.state(empty.id()).unwrap().fenced);
        assert!(!keeper.state(full.id()).unwrap().fenced);
        assert!(!keeper.state(young.id()).unwrap().fenced);
        // The writer's append to the expired segment is refused as expired.
        assert_eq!(
            keeper
                .step(
                    &caller(1),
                    60_001,
                    TestWriter::new(1, &empty).append(vec![rec(b"x")], Lsn(0))
                )
                .0,
            SegReply::Refused(SegRefusal::Expired)
        );
        assert_eq!(
            keeper.expire(90_000),
            vec![Event::Dropped {
                segment: young.id()
            }]
        );
        assert!(keeper.young.is_empty());
    }
}
