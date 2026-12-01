//! Leaves, authorities and the proofs built on certified tree heads (section 4.7).

use crate::{
    Anchor, CertifiedLink, Chain, Digest, Epoch, Genesis, JournalChain, JournalId, Lsn, ProofError,
    StreamId,
    encoding::{Take, put_long, put_path, put_u8, put_u32, put_u64, put_u128},
    genesis::genesis_journal,
    merkle::{self, MerkleLeaf, Tree},
    share::{Certificate, TreeHead},
};

const LEAF: &[u8] = b"logkeeper/leaf\0";

/// Evidence of a timed original write, copied from the keeper-signed stage
/// samples retained with the record.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Timing {
    pub exclusive_cutoff_micros: i64,
    pub receiver_certificate_sha256: Digest,
    /// The later of the two staging members' sync upper bounds.
    pub quorum_sync_upper_micros: i64,
    pub evidence_sha256: Digest,
}

/// One committed record. Every keeper holding the record derives the same leaf.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Leaf {
    pub stream: StreamId,
    pub at: Lsn,
    pub writer_epoch: Epoch,
    pub payload_sha256: Digest,
    pub timing: Option<Timing>,
}

impl Leaf {
    pub fn valid(&self) -> bool {
        self.at.0 != 0
            && self.writer_epoch.0 != 0
            && self.timing.is_none_or(|timing| {
                0 < timing.quorum_sync_upper_micros
                    && timing.quorum_sync_upper_micros < timing.exclusive_cutoff_micros
                    && timing.receiver_certificate_sha256 != [0; 32]
                    && timing.evidence_sha256 != [0; 32]
            })
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = LEAF.to_vec();
        put_u128(&mut out, self.stream.0);
        put_u64(&mut out, self.at.0);
        put_u64(&mut out, self.writer_epoch.0);
        out.extend_from_slice(&self.payload_sha256);
        match self.timing {
            None => put_u8(&mut out, 0),
            Some(timing) => {
                put_u8(&mut out, 1);
                put_u64(&mut out, timing.exclusive_cutoff_micros as u64);
                out.extend_from_slice(&timing.receiver_certificate_sha256);
                put_u64(&mut out, timing.quorum_sync_upper_micros as u64);
                out.extend_from_slice(&timing.evidence_sha256);
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        let leaf = Self::take(&mut input)?;
        input.finish()?;
        Ok(leaf)
    }

    fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        input.expect(LEAF)?;
        let stream = StreamId(input.u128()?);
        let at = Lsn(input.u64()?);
        let writer_epoch = Epoch(input.u64()?);
        let payload_sha256 = input.array()?;
        let timing = match input.u8()? {
            0 => None,
            1 => Some(Timing {
                exclusive_cutoff_micros: input.u64()? as i64,
                receiver_certificate_sha256: input.array()?,
                quorum_sync_upper_micros: input.u64()? as i64,
                evidence_sha256: input.array()?,
            }),
            _ => return Err(ProofError::Encoding),
        };
        Ok(Self {
            stream,
            at,
            writer_epoch,
            payload_sha256,
            timing,
        })
    }

    pub fn hash(&self) -> Digest {
        merkle::leaf_hash(&self.bytes())
    }
}

impl MerkleLeaf for Leaf {
    fn stream(&self) -> StreamId {
        self.stream
    }

    fn at(&self) -> Lsn {
        self.at
    }

    fn valid(&self) -> bool {
        Leaf::valid(self)
    }

    fn hash(&self) -> Digest {
        Leaf::hash(self)
    }
}

/// Most links one authority carries for each chain.
const MAX_LINKS: u32 = 1 << 20;

/// The chain a proof rests on: the journal links through the genesis's roster
/// link, the stream genesis, and the stream links through the head's link.
/// For the journal stream itself, `genesis` is the anchor's and `links` is
/// empty: its links are `journal`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Authority {
    pub journal: Vec<CertifiedLink>,
    pub genesis: Genesis,
    pub links: Vec<CertifiedLink>,
}

impl Authority {
    /// Walks anchor → journal chain → genesis → stream chain.
    pub fn verify(&self, anchor: &Anchor, stream: StreamId) -> Result<Chain, ProofError> {
        let mut journal = JournalChain::new(anchor);
        for link in &self.journal {
            journal.extend(link)?;
        }
        if stream == anchor.stream() {
            if self.genesis != *anchor.genesis() || !self.links.is_empty() {
                return Err(ProofError::Genesis);
            }
            return Ok(journal.chain().clone());
        }
        let mut chain = journal.genesis(stream, &self.genesis)?;
        for link in &self.links {
            chain.extend(link)?;
        }
        Ok(chain)
    }

    pub fn stream(&self) -> StreamId {
        self.genesis.stream_id()
    }

    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        put_links(out, &self.journal);
        put_long(out, self.genesis.as_bytes());
        put_links(out, &self.links);
    }

    pub(crate) fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            journal: take_links(input)?,
            genesis: Genesis::new(input.long()?.to_vec().into()),
            links: take_links(input)?,
        })
    }
}

fn put_links(out: &mut Vec<u8>, links: &[CertifiedLink]) {
    put_u32(out, links.len().try_into().expect("links fit u32"));
    for link in links {
        link.put(out);
    }
}

fn take_links(input: &mut Take<'_>) -> Result<Vec<CertifiedLink>, ProofError> {
    let len = input.u32()?;
    if len > MAX_LINKS {
        return Err(ProofError::Encoding);
    }
    (0..len).map(|_| CertifiedLink::take(input)).collect()
}

/// A verified prefix of a stream: its first `end` records have root `root`,
/// shown consistent with a certified head at or above `end`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cut {
    pub head: Certificate,
    pub end: Lsn,
    pub root: Digest,
    /// Consistency path from `end` to the head's size. Empty when they are equal.
    pub path: Vec<Digest>,
    pub authority: Authority,
}

impl Cut {
    pub fn verify(&self, anchor: &Anchor) -> Result<(), ProofError> {
        self.verified(anchor).map(drop)
    }

    /// Verifies the cut and returns its stream's verified chain.
    pub fn verified(&self, anchor: &Anchor) -> Result<Chain, ProofError> {
        let chain = self.authority.verify(anchor, self.stream())?;
        let head: TreeHead = chain.verify_head(&self.head)?;
        if self.end.0 > head.size {
            return Err(ProofError::Position);
        }
        if self.end.0 == head.size {
            if self.root != head.root || !self.path.is_empty() {
                return Err(ProofError::Path);
            }
        } else {
            merkle::verify_consistency(self.end.0, head.size, self.root, head.root, &self.path)?;
        }
        Ok(chain)
    }

    /// The journal the cut's genesis names.
    pub fn journal(&self) -> JournalId {
        genesis_journal(&self.authority.genesis).unwrap_or(JournalId(0))
    }

    pub fn stream(&self) -> StreamId {
        self.authority.stream()
    }

    pub fn end(&self) -> Lsn {
        self.end
    }

    pub fn root(&self) -> Digest {
        self.root
    }

    /// Whether both cuts describe the same prefix of the same stream.
    pub fn same_prefix(&self, other: &Self) -> bool {
        self.stream() == other.stream() && self.end == other.end && self.root == other.root
    }

    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        self.head.put(out);
        put_u64(out, self.end.0);
        out.extend_from_slice(&self.root);
        put_path(out, &self.path);
        self.authority.put(out);
    }

    pub(crate) fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            head: Certificate::take(input)?,
            end: Lsn(input.u64()?),
            root: input.array()?,
            path: input.path()?,
            authority: Authority::take(input)?,
        })
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.put(&mut out);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        let cut = Self::take(&mut input)?;
        input.finish()?;
        Ok(cut)
    }
}

// Each record belongs to the writer of the last link before it.
fn check_epoch(chain: &Chain, leaf: &Leaf) -> Result<(), ProofError> {
    if chain.epoch_of(leaf.at) != Some(leaf.writer_epoch) {
        return Err(ProofError::Leaf);
    }
    Ok(())
}

/// One leaf under a cut.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Inclusion {
    pub leaf: Leaf,
    pub path: Vec<Digest>,
    pub cut: Cut,
}

impl Inclusion {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_long(&mut out, &self.leaf.bytes());
        put_path(&mut out, &self.path);
        self.cut.put(&mut out);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        let leaf = Leaf::decode(input.long()?)?;
        let path = input.path()?;
        let cut = Cut::take(&mut input)?;
        input.finish()?;
        Ok(Self { leaf, path, cut })
    }

    pub fn verify(&self, anchor: &Anchor) -> Result<&Leaf, ProofError> {
        let chain = self.cut.verified(anchor)?;
        if self.leaf.stream != self.cut.stream() || !self.leaf.valid() {
            return Err(ProofError::Leaf);
        }
        merkle::verify_inclusion(
            self.leaf.at.0,
            self.leaf.hash(),
            self.cut.end.0,
            self.cut.root,
            &self.path,
        )?;
        check_epoch(&chain, &self.leaf)?;
        Ok(&self.leaf)
    }

    pub fn cut(&self) -> &Cut {
        &self.cut
    }
}

/// The later cut extends the earlier one. The cuts may rest on different
/// links, so a proof crosses reconfigurations with no extra rule.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Consistency {
    pub earlier: Cut,
    pub later: Cut,
    pub path: Vec<Digest>,
}

impl Consistency {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.earlier.put(&mut out);
        self.later.put(&mut out);
        put_path(&mut out, &self.path);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        let proof = Self {
            earlier: Cut::take(&mut input)?,
            later: Cut::take(&mut input)?,
            path: input.path()?,
        };
        input.finish()?;
        Ok(proof)
    }

    pub fn verify(&self, anchor: &Anchor) -> Result<(), ProofError> {
        self.earlier.verify(anchor)?;
        self.later.verify(anchor)?;
        if self.earlier.stream() != self.later.stream() {
            return Err(ProofError::Head);
        }
        merkle::verify_consistency(
            self.earlier.end.0,
            self.later.end.0,
            self.earlier.root,
            self.later.root,
            &self.path,
        )
    }
}

/// Every leaf through a cut, enough to produce proofs offline after the
/// records are trimmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archive {
    pub cut: Cut,
    pub tree: Tree<Leaf>,
}

impl Archive {
    /// Verifies the cut, the root over the leaves, and one writer at a time:
    /// each leaf's epoch is that of the seal interval containing it.
    pub fn verify(&self, anchor: &Anchor) -> Result<(), ProofError> {
        let chain = self.cut.verified(anchor)?;
        if self.tree.size() != self.cut.end.0
            || self.tree.root() != self.cut.root
            || self
                .tree
                .stream()
                .is_some_and(|stream| stream != self.cut.stream())
        {
            return Err(ProofError::Head);
        }
        for leaf in self.tree.leaves() {
            check_epoch(&chain, &leaf.map_err(|_| ProofError::Leaf)?)?;
        }
        Ok(())
    }

    pub fn cut(&self) -> &Cut {
        &self.cut
    }

    pub fn inclusion(&self, at: Lsn) -> Result<Inclusion, ProofError> {
        let leaf = self
            .tree
            .leaf(at)
            .map_err(|_| ProofError::Position)?
            .ok_or(ProofError::Position)?;
        let path = self
            .tree
            .inclusion(at, self.cut.end.0)
            .map_err(|_| ProofError::Position)?;
        Ok(Inclusion {
            leaf,
            path,
            cut: self.cut.clone(),
        })
    }
}

pub(crate) fn take_leaf(input: &mut Take<'_>) -> Result<Leaf, ProofError> {
    Leaf::take(input)
}

impl TreeHead {
    /// The head of an empty stream under its genesis.
    pub fn empty(stream: StreamId, genesis: &Genesis) -> Self {
        Self {
            stream,
            size: 0,
            root: merkle::empty_root(),
            link: crate::LinkIndex(0),
            digest: crate::chain::genesis_digest(genesis),
        }
    }
}
