//! History proofs (r4): a record is in a database's history, checked
//! against the current head (CONTRACT §8, "History proofs (r4)").
//!
//! **The anchor** is the head register, read by a strongly consistent GET:
//! - `Hot`: its genesis, and through it the predecessor links back;
//! - `Cold`: the root, which carries the chain digest at `through`;
//! - `End` with a root: `end` and the root's chain digest.
//!
//! **The walk.** Each genesis names its predecessor: `Segment{id, end, chain,
//! seal, fence}` or `Root{through, chain}`. A segment id is the digest of
//! its genesis, so a verifier holding the head's genesis authenticates every
//! older genesis by walking these links. Each `Segment` link's `end` and
//! `chain` must be its fence certificate's: a quorum of the old segment's
//! members signed `accepted = end` at the max, with that chain. A `Cold` or
//! `End` head's root basis ([`journal_contract::next::log::RootBasis`]) is
//! checked against its `through` and `chain` (`Head::check_basis`), and so
//! is every `Predecessor::Root` the proof relies on: a stripped or orphan
//! root is refused.
//!
//! **A proof of the record at `p` in segment `S` is valid iff:**
//! - (a) its chain digest is covered by a batch seal of `S`'s writer: the
//!   chain steps from `p` reach the seal's `last` with the seal's `chain`,
//!   and the seal verifies under `S`'s genesis `segment_key` (the key the
//!   writer `genesis.writer` made for `S`); and
//! - (b) either [`Anchor::Segment`]: the walk from the head reaches `S`, and
//!   `p` is committed: `p ≤ E(S)` when `S` is not the head's own segment;
//!   when it is, `p ≤ seal.commit` (the writer's commit index when it
//!   signed), or `p ≤ E(S)` by a quorum fence certificate of `S` the proof
//!   carries once `S` is fenced; or [`Anchor::Root`]:
//!   the walk from the head reaches a root (the head's own `Cold`/`End`
//!   root, or a `Predecessor::Root` on the walk), `p ≤ through`, and the
//!   chain from `p` reaches the root's chain at `through`. A root the head
//!   does not reach (a losing parker's, or one abandoned before its CAS)
//!   vouches for nothing.
//!
//! The chain runs on across segments: a segment's chain starts at
//! `chain_base(id)`, and the id commits to the predecessor's chain at its
//! end. So a record below a root, in any older segment, reaches the root's
//! chain through [`Step::Genesis`] hops.

use journal_contract::next::log::{
    BatchSeal, DbRef, Digest32, FenceCertificate, FlushBasis, ForkFrom, Head, MAX_FORK_WALK, IdentityVerifier, Lsn, Predecessor, Record, RootBasis,
    SegmentGenesis, SegmentId, SegmentRef, chain_base, leaf_digest, root_digest,
};
use sha2::{Digest as _, Sha256};

use crate::verify_signature;

/// The tag of [`InclusionProof::bytes`].
pub const PROOF_TAG: &[u8] = b"logkeeper/proof/v10\0";

/// Most chain steps or walk entries one proof may carry.
pub const MAX_PROOF_ITEMS: usize = 1 << 20;

/// A record's leaf digest, the chain's leaf (CONTRACT §2):
/// `SHA-256("logkeeper/record/v1\0" ‖ masking u8 ‖ bytes)`.
pub fn record_digest(record: &Record) -> Digest32 {
    leaf_digest(record)
}

/// One step of a chain after the proven record.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// The next record's leaf digest: `chain(q) = SHA-256(chain(q − 1) ‖ leaf)`.
    Leaf(Digest32),
    /// The next segment of the history, whose predecessor ends exactly at
    /// the current position with the current chain digest (a
    /// `Predecessor::Segment` of the current segment, or a
    /// `Predecessor::Root` there). The chain continues at its
    /// `chain_base(id)`. Only an [`Anchor::Root`] proof crosses segments.
    Genesis(Box<SegmentGenesis>),
}

/// What makes the record's segment part of the current history.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    /// The walk from the head ends at the record's segment.
    Segment,
    /// The walk from the head ends at a root, and the steps reach its chain
    /// at its `through`.
    Root,
}

/// A record's inclusion proof (format `logkeeper/proof/v10`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InclusionProof {
    /// The record's position.
    pub position: Lsn,
    pub record: Record,
    /// The genesis of the segment `S` that holds the record.
    pub segment: SegmentGenesis,
    /// `S`'s chain digest at `position − 1`.
    pub before: Digest32,
    /// The chain after the record, at least to `seal.last`, and for
    /// [`Anchor::Root`] on to the root's `through`.
    pub steps: Vec<Step>,
    /// `S`'s writer's seal of a batch ending at or after `position`.
    pub seal: BatchSeal,
    /// The geneses the walk reads below the head's segment, newest first:
    /// each one's id is the previous one's `Predecessor::Segment.id`
    /// (the first's is the head genesis's). Empty when the anchor is the
    /// head's own segment or root.
    pub walk: Vec<SegmentGenesis>,
    pub anchor: Anchor,
    /// A quorum fence certificate of `S`, for a record of the head's own
    /// segment above `seal.commit` once `S` is fenced: `p ≤ E(S)`, its max
    /// `accepted`. `None` otherwise.
    pub fence: Option<FenceCertificate>,
}

/// Why a proof was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofError {
    /// Malformed canonical bytes.
    Encoding,
    /// A genesis of the proof belongs to another database or is malformed.
    Genesis,
    /// The seal's signature does not verify under the segment's key: a
    /// forged seal, or another writer's.
    Seal,
    /// The steps do not reach the seal's chain or the root's chain, or a
    /// position is out of order.
    Chain,
    /// A walk link does not match: the record's segment, or the root, is not
    /// reachable from the head.
    Unreachable,
    /// The record is past its segment's recorded end `E`.
    BeyondEnd,
    /// The record of the head's own segment is not shown committed: above
    /// the seal's `commit`, and no quorum fence certificate of the segment
    /// reaches it.
    Uncommitted,
    /// A root's basis does not hold: a stripped basis, a re-root or fork
    /// whose `through` or `chain` is not its previous root's with the
    /// folded leaves on, an `End` whose `lost` disagrees with its basis or
    /// whose loss evidence does not cover a lost quorum, or a park's basis
    /// that names another segment.
    Basis,
    /// A recorded end's fence certificate does not hold: a forged or
    /// outside keeper signature, fewer than a quorum, or an `E` or chain
    /// other than the certificate's.
    Fence,
    /// The head has no anchor for this proof (`End` without a root, or a
    /// root anchor that the walk does not end at).
    NoAnchor,
    /// A fork's parent root does not match what the fork states (its
    /// digest, `through`, chain or basis), or more than [`D_FORK`] forks.
    ForkParent,
    /// The record is inherited through a fork and the parent root could not
    /// be fetched ([`RootFetch`]).
    RootUnavailable,
    /// The record is below the caller's read floor (`verify_with`'s
    /// `floor`): outside the history window, not provable.
    HistoryWindow,
    /// Below a flush root, more than [`MAX_FORK_WALK`] checkpoint roots in
    /// one database before the record's.
    ChainTooLong,
}

impl std::fmt::Display for ProofError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Encoding => "malformed proof encoding",
            Self::Genesis => "a genesis of another database, or malformed",
            Self::Seal => "the batch seal does not verify under the segment's key",
            Self::Chain => "the chain does not reach the anchor's digest",
            Self::Unreachable => "the segment is not reachable from the head",
            Self::BeyondEnd => "the record is past its segment's recorded end",
            Self::Uncommitted => "the record is not shown committed",
            Self::Basis => "a root's basis does not hold",
            Self::Fence => "a recorded end's fence certificate does not hold",
            Self::NoAnchor => "the head has no anchor for this proof",
            Self::ForkParent => "a fork's parent root is not the one it states",
            Self::RootUnavailable => "the parent root of an inherited record is unavailable",
            Self::HistoryWindow => "the record is below the caller's read floor",
            Self::ChainTooLong => "too many checkpoint roots below a flush root",
        })
    }
}

impl std::error::Error for ProofError {}

/// What a valid proof established.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Verified {
    pub position: Lsn,
    pub segment: SegmentId,
    pub anchor: Anchor,
}

/// The leaf steps of `records`, in order.
pub fn leaf_steps<'a>(records: impl IntoIterator<Item = &'a Record>) -> Vec<Step> {
    records
        .into_iter()
        .map(|record| Step::Leaf(leaf_digest(record)))
        .collect()
}

fn step(chain: &Digest32, leaf: &Digest32) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(chain);
    hasher.update(leaf);
    hasher.finalize().into()
}

/// A root the anchor may name: its `through`, its chain digest there and
/// its basis.
#[derive(Clone, Copy)]
struct RootAt<'a> {
    through: Lsn,
    chain: Digest32,
    basis: &'a RootBasis,
}

/// Most fork links a proof follows to the parent root an inherited record
/// is under (`D_fork`).
pub const D_FORK: usize = 8;

/// The parent-root hook and what it returns live in the contract (`Log`
/// checks forks through them too); re-exported here.
pub use journal_contract::next::log::{FetchedRoot, NoRoots, RootFetch};

/// A root's `through` and its chain there: what a proof's chain must reach.
type Anchored = (Lsn, Digest32);

/// The ancestor databases whose segments may hold the inherited record at
/// `p` under `basis`, and the innermost root reached (its `through` and
/// chain): the anchor the record's chain must reach.
///
/// For each `Fork` whose cap covers `p` (`p ≤ cap`), the parent root is
/// fetched and must be the one the fork names (the parent's, its digest,
/// `through`, chain and basis), and its own basis holds; then on into that
/// basis (a `Reroot` covering `p` is followed too). A fork from an awake
/// parent's flush root (`ForkFrom::Flush`) is proved by the parent
/// segment's writer seal, so its fetch is a cross-check (database, digest,
/// `through`, chain). Below a flush root, the descent goes on into its
/// `prior` root's basis when that covers `p`, or, where the continuity
/// ended at a checkpoint and the record's database `owner` is not reached
/// yet, fetches that checkpoint root, which must be its database's, digest
/// to the checkpoint, sit at its `through` and chain, and carry a
/// [`FlushBasis`] of the checkpoint's segment that holds; then on into it.
/// An inherited record above the first fork's cap is not inherited
/// (`BeyondEnd`). At most [`D_FORK`] forks, and at most [`MAX_FORK_WALK`]
/// checkpoint roots within one database (`ChainTooLong`).
fn fork_ancestors(
    basis: &RootBasis,
    position: Lsn,
    owner: &DbRef,
    roots: &dyn RootFetch,
    verifier: &dyn IdentityVerifier,
) -> Result<(Vec<DbRef>, Option<Anchored>), ProofError> {
    let mut out: Vec<DbRef> = Vec::new();
    let mut target = None;
    let mut hops = 0;
    let mut current = basis.clone();
    loop {
        // A flush root's continuity to follow down.
        let below: FlushBasis = match current {
            RootBasis::Reroot { prev } if position <= prev.through => {
                current = prev.basis;
                continue;
            }
            RootBasis::Fork { cap, .. } if position > cap && out.is_empty() => {
                return Err(ProofError::BeyondEnd);
            }
            RootBasis::Fork { parent, from, cap } if position <= cap => {
                if out.len() == D_FORK {
                    return Err(ProofError::ForkParent);
                }
                hops = 0;
                match from {
                    ForkFrom::Root(prev) => {
                        let fetched = roots
                            .fetch_root(&parent, &prev.root)
                            .ok_or(ProofError::RootUnavailable)?;
                        if fetched.db != parent
                            || root_digest(&fetched.bytes) != prev.root
                            || fetched.through != prev.through
                            || fetched.chain != prev.chain
                            || fetched.basis != prev.basis
                        {
                            return Err(ProofError::ForkParent);
                        }
                        root_basis(&fetched.basis, fetched.through, &fetched.chain, verifier)?;
                        out.push(parent);
                        target = Some((fetched.through, fetched.chain));
                        current = fetched.basis;
                        continue;
                    }
                    ForkFrom::Flush {
                        durable,
                        segment,
                        walk,
                        prior,
                    } => {
                        if let Some(fetched) = roots.fetch_root(&parent, &durable.root)
                            && (fetched.db != parent
                                || root_digest(&fetched.bytes) != durable.root
                                || fetched.through != durable.through
                                || fetched.chain != durable.chain)
                        {
                            return Err(ProofError::ForkParent);
                        }
                        out.push(parent);
                        target = Some((durable.through, durable.chain));
                        FlushBasis {
                            segment,
                            seal: durable.seal,
                            walk,
                            prior,
                        }
                    }
                }
            }
            // A checkpoint root's own basis, reached below a flush root.
            RootBasis::Flush(flush) => *flush,
            _ => return Ok((out, target)),
        };
        if let Some(prior) = &below.prior {
            if position > prior.through {
                return Ok((out, target));
            }
            current = prior.basis.clone();
            continue;
        }
        // The continuity ended at a checkpoint. A record of this database
        // needs nothing below it: its chain reaches the root above.
        let Some((segment, checkpoint)) = below.checkpoint() else {
            return Ok((out, target));
        };
        let db = &below.segment.db;
        if db == owner || position > checkpoint.root.through {
            return Ok((out, target));
        }
        hops += 1;
        if hops > MAX_FORK_WALK {
            return Err(ProofError::ChainTooLong);
        }
        let digest = checkpoint.root.root;
        let fetched = roots
            .fetch_root(db, &digest)
            .ok_or(ProofError::RootUnavailable)?;
        let of_segment = matches!(
            &fetched.basis,
            RootBasis::Flush(flush) if flush.segment.id() == segment && flush.segment.db == *db
        );
        if fetched.db != *db
            || root_digest(&fetched.bytes) != digest
            || fetched.through != checkpoint.root.through
            || fetched.chain != checkpoint.root.chain
            || !of_segment
        {
            return Err(ProofError::ForkParent);
        }
        root_basis(&fetched.basis, fetched.through, &fetched.chain, verifier)?;
        target = Some((fetched.through, fetched.chain));
        current = fetched.basis;
    }
}

impl InclusionProof {
    /// Checks the proof against `head`, the value of `db`'s head register
    /// read by a strongly consistent GET. Fence replies are checked with
    /// `verifier`: each signer's certificate must chain to the cell CA at
    /// the reply's keeper-witnessed signing time (`SignedFenced.at_ms`).
    pub fn verify(
        &self,
        db: &DbRef,
        head: &Head,
        verifier: &dyn IdentityVerifier,
    ) -> Result<Verified, ProofError> {
        self.verify_with(db, head, verifier, &NoRoots, Lsn(0))
    }

    /// [`InclusionProof::verify`], with `roots` to fetch the parent roots of
    /// a record a fork child inherited: when the anchor root's basis is a
    /// `Fork` (directly, or under re-roots) whose cap covers `p` (`p ≤
    /// cap`; an inherited record above it is refused, `BeyondEnd`), the
    /// parent root is fetched and checked against the fork, recursively up
    /// to [`D_FORK`] forks, and the record's segments may then be the
    /// parent's (or an older ancestor's). Its chain must then reach the
    /// innermost fetched parent root's chain at that root's `through`.
    pub fn verify_with(
        &self,
        db: &DbRef,
        head: &Head,
        verifier: &dyn IdentityVerifier,
        roots: &dyn RootFetch,
        floor: Lsn,
    ) -> Result<Verified, ProofError> {
        // The caller's history window: nothing below its read floor.
        if self.position < floor {
            return Err(ProofError::HistoryWindow);
        }
        let segment = self.segment.id();
        if !self.segment.well_formed() {
            return Err(ProofError::Genesis);
        }
        // (a) The seal is the segment writer's.
        let message =
            BatchSeal::message(segment, self.seal.last, &self.seal.chain, self.seal.commit);
        if !verify_signature(&self.segment.segment_key, &message, &self.seal.signature.0) {
            return Err(ProofError::Seal);
        }
        if self.position < self.segment.base || self.seal.last < self.position {
            return Err(ProofError::Chain);
        }
        // (b) The walk from the head.
        let (end, root) = self.walk(db, head, segment, verifier)?;
        // An inherited record's segments are an ancestor's, reached through
        // the parent roots its forks name.
        // Its chain reaches the innermost parent root it is under, not the
        // child's: a fork carries no leaves, so the child's chain at its
        // cap is not checked against the parent's (CONTRACT §8).
        let (ancestors, target) = match root {
            Some(root) if self.segment.db != *db => {
                let (ancestors, parent) = fork_ancestors(root.basis, self.position, &self.segment.db, roots, verifier)?;
                (ancestors, parent.or(Some((root.through, root.chain))))
            }
            _ => (Vec::new(), root.map(|r| (r.through, r.chain))),
        };
        let ours = |of: &DbRef| of == db || ancestors.contains(of);
        if !ours(&self.segment.db) {
            return Err(ProofError::Genesis);
        }
        if let Some(end) = end
            && self.position > end
        {
            return Err(ProofError::BeyondEnd);
        }
        // The head's own segment: only committed positions. The writer's
        // signed commit index covers `p`, or a quorum fenced `S` at or
        // above it (the recovered end `E` holds every acknowledged append).
        if end.is_none() && root.is_none() && self.position > self.seal.commit {
            let fenced = self.fence.as_ref().is_some_and(|fence| {
                matches!(
                    fence.check(&SegmentRef::new(self.segment.clone()), verifier),
                    Ok((e, _, true)) if self.position <= e
                )
            });
            if !fenced {
                return Err(ProofError::Uncommitted);
            }
        }
        // The chain from the record, through the seal, to the root.
        let mut chain = step(&self.before, &leaf_digest(&self.record));
        let mut at = self.position;
        let mut current = segment;
        let mut current_genesis = &self.segment;
        let mut sealed = self.seal.last == at && self.seal.chain == chain;
        let mut rooted = target == Some((at, chain));
        for next in &self.steps {
            match next {
                Step::Leaf(leaf) => {
                    at = Lsn(at.0.checked_add(1).ok_or(ProofError::Chain)?);
                    chain = step(&chain, leaf);
                }
                Step::Genesis(genesis) => {
                    if root.is_none() || !sealed {
                        return Err(ProofError::Chain);
                    }
                    if !ours(&genesis.db) || !genesis.well_formed() {
                        return Err(ProofError::Genesis);
                    }
                    let continues = match &genesis.predecessor {
                        Predecessor::Segment {
                            id,
                            base,
                            end,
                            chain: c,
                            fence,
                            ..
                        } => {
                            if *id == current
                                && *base == current_genesis.base
                                && *end == at
                                && *c == chain
                            {
                                fenced(fence, current_genesis, *end, c, verifier)?;
                                true
                            } else {
                                false
                            }
                        }
                        Predecessor::Root {
                            through,
                            chain: c,
                            basis,
                            ..
                        } => {
                            if *through == at && *c == chain {
                                root_basis(basis, *through, c, verifier)?;
                                // A park's basis names the segment it sealed.
                                if matches!(
                                    basis,
                                    RootBasis::Segment { .. } | RootBasis::Lost { .. }
                                ) && !basis.names(current_genesis)
                                {
                                    return Err(ProofError::Basis);
                                }
                                true
                            } else {
                                false
                            }
                        }
                        Predecessor::Empty => false,
                    };
                    if !continues {
                        return Err(ProofError::Chain);
                    }
                    current = genesis.id();
                    current_genesis = genesis;
                    chain = chain_base(current);
                }
            }
            if current == segment && self.seal.last == at {
                sealed = self.seal.chain == chain;
                if !sealed {
                    return Err(ProofError::Chain);
                }
            }
            if target == Some((at, chain)) {
                rooted = true;
            }
        }
        if !sealed || (target.is_some() && !rooted) {
            return Err(ProofError::Chain);
        }
        Ok(Verified {
            position: self.position,
            segment,
            anchor: self.anchor,
        })
    }

    /// Walks from the head. Returns `S`'s recorded end (`None` for the
    /// head's own segment) for [`Anchor::Segment`], or the root for
    /// [`Anchor::Root`].
    fn walk<'a>(
        &'a self,
        db: &DbRef,
        head: &'a Head,
        segment: SegmentId,
        verifier: &dyn IdentityVerifier,
    ) -> Result<(Option<Lsn>, Option<RootAt<'a>>), ProofError> {
        let top = match head {
            Head::Hot { genesis, .. } => genesis,
            Head::Cold {
                through,
                chain,
                basis,
                ..
            } => {
                head.check_basis(verifier).map_err(basis_error)?;
                return match (self.anchor, self.walk.is_empty()) {
                    (Anchor::Root, true) => Ok((
                        None,
                        Some(RootAt {
                            through: *through,
                            chain: *chain,
                            basis,
                        }),
                    )),
                    _ => Err(ProofError::Unreachable),
                };
            }
            Head::End {
                end,
                root: Some(_),
                chain,
                basis,
                ..
            } => {
                head.check_basis(verifier).map_err(basis_error)?;
                return match (self.anchor, self.walk.is_empty()) {
                    (Anchor::Root, true) => Ok((
                        None,
                        Some(RootAt {
                            through: *end,
                            chain: *chain,
                            basis,
                        }),
                    )),
                    _ => Err(ProofError::Unreachable),
                };
            }
            Head::End { root: None, .. } => return Err(ProofError::NoAnchor),
        };
        if top.db != *db {
            return Err(ProofError::Genesis);
        }
        // Follow the links: each walk entry is the previous genesis's
        // predecessor segment, authenticated by its id.
        let mut current = top;
        let mut end = None;
        for genesis in &self.walk {
            let Predecessor::Segment {
                id,
                base,
                end: e,
                chain,
                fence,
                ..
            } = &current.predecessor
            else {
                return Err(ProofError::Unreachable);
            };
            if genesis.id() != *id || genesis.base != *base {
                return Err(ProofError::Unreachable);
            }
            if genesis.db != *db {
                return Err(ProofError::Genesis);
            }
            // The recorded end is the fence quorum's max `accepted`.
            fenced(fence, genesis, *e, chain, verifier)?;
            end = Some(*e);
            current = genesis;
        }
        match self.anchor {
            Anchor::Segment => {
                if current.id() == segment {
                    Ok((end, None))
                } else {
                    Err(ProofError::Unreachable)
                }
            }
            Anchor::Root => match &current.predecessor {
                Predecessor::Root {
                    through,
                    chain,
                    basis,
                    ..
                } => {
                    root_basis(basis, *through, chain, verifier)?;
                    Ok((
                        None,
                        Some(RootAt {
                            through: *through,
                            chain: *chain,
                            basis,
                        }),
                    ))
                }
                _ => Err(ProofError::NoAnchor),
            },
        }
    }

    /// Canonical bytes (big-endian): the tag `"logkeeper/proof/v10\0"`,
    /// position u64, masking u8, record u32 length and bytes, the segment
    /// genesis u32 length and bytes, before 32 bytes, the seal (112 bytes),
    /// steps (u32 count; each u8 0 and a leaf digest 32 bytes, or u8 1 and
    /// a genesis u32 length and bytes), walk (u32 count; each a genesis u32
    /// length and bytes), anchor u8 (0 Segment, 1 Root), fence u8 0, or 1
    /// and a fence certificate.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = PROOF_TAG.to_vec();
        out.extend_from_slice(&self.position.0.to_be_bytes());
        out.push(u8::from(self.record.masking));
        put_bytes(&mut out, &self.record.bytes);
        put_bytes(&mut out, &self.segment.bytes());
        out.extend_from_slice(&self.before);
        self.seal.put(&mut out);
        put_len(&mut out, self.steps.len());
        for step in &self.steps {
            match step {
                Step::Leaf(leaf) => {
                    out.push(0);
                    out.extend_from_slice(leaf);
                }
                Step::Genesis(genesis) => {
                    out.push(1);
                    put_bytes(&mut out, &genesis.bytes());
                }
            }
        }
        put_len(&mut out, self.walk.len());
        for genesis in &self.walk {
            put_bytes(&mut out, &genesis.bytes());
        }
        out.push(match self.anchor {
            Anchor::Segment => 0,
            Anchor::Root => 1,
        });
        match &self.fence {
            None => out.push(0),
            Some(fence) => {
                out.push(1);
                fence.put(&mut out);
            }
        }
        out
    }

    /// Decodes exactly [`InclusionProof::bytes`].
    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Input(bytes.strip_prefix(PROOF_TAG).ok_or(ProofError::Encoding)?);
        let proof = Self::read(&mut input).ok_or(ProofError::Encoding)?;
        if input.0.is_empty() {
            Ok(proof)
        } else {
            Err(ProofError::Encoding)
        }
    }

    fn read(input: &mut Input<'_>) -> Option<Self> {
        let position = Lsn(u64::from_be_bytes(input.array()?));
        let masking = match input.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let record = Record {
            bytes: bytes::Bytes::copy_from_slice(input.sized()?),
            masking,
        };
        let segment = SegmentGenesis::decode(input.sized()?)?;
        let before = input.array()?;
        let seal = BatchSeal::decode(input.take(journal_contract::next::log::BATCH_SEAL_BYTES)?)?;
        let steps = (0..input.count()?)
            .map(|_| match input.u8()? {
                0 => Some(Step::Leaf(input.array()?)),
                1 => Some(Step::Genesis(Box::new(SegmentGenesis::decode(
                    input.sized()?,
                )?))),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let walk = (0..input.count()?)
            .map(|_| SegmentGenesis::decode(input.sized()?))
            .collect::<Option<Vec<_>>>()?;
        let anchor = match input.u8()? {
            0 => Anchor::Segment,
            1 => Anchor::Root,
            _ => return None,
        };
        let fence = match input.u8()? {
            0 => None,
            1 => {
                let (fence, rest) = FenceCertificate::decode_prefix(input.0)?;
                input.0 = rest;
                Some(fence)
            }
            _ => return None,
        };
        Some(Self {
            position,
            record,
            segment,
            before,
            steps,
            seal,
            walk,
            anchor,
            fence,
        })
    }
}

/// A root's basis against its `through` and `chain`.
fn root_basis(
    basis: &RootBasis,
    through: Lsn,
    chain: &Digest32,
    verifier: &dyn IdentityVerifier,
) -> Result<(), ProofError> {
    basis.check(through, chain, verifier).map_err(basis_error)
}

fn basis_error(error: journal_contract::next::log::LogError) -> ProofError {
    match error {
        journal_contract::next::log::LogError::InvalidFence => ProofError::Fence,
        _ => ProofError::Basis,
    }
}

/// A link's recorded `end` and `chain` against its fence certificate over
/// the sealed segment `genesis`.
fn fenced(
    fence: &FenceCertificate,
    genesis: &SegmentGenesis,
    end: Lsn,
    chain: &Digest32,
    verifier: &dyn IdentityVerifier,
) -> Result<(), ProofError> {
    fence
        .admits(&SegmentRef::new(genesis.clone()), end, chain, false, verifier)
        .map_err(|_| ProofError::Fence)
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_len(out, bytes.len());
    out.extend_from_slice(bytes);
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    fn len(&mut self) -> Option<usize> {
        usize::try_from(u32::from_be_bytes(self.array()?)).ok()
    }
    fn sized(&mut self) -> Option<&'a [u8]> {
        let len = self.len()?;
        self.take(len)
    }
    fn count(&mut self) -> Option<usize> {
        self.len().filter(|n| *n <= MAX_PROOF_ITEMS)
    }
}

#[cfg(test)]
mod tests;
