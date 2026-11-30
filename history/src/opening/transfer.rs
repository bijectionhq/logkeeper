use sha2::{Digest as _, Sha256};

use crate::{
    Anchor, Digest, Genesis, Inclusion, Lsn, OpeningLookup, OpeningRange, OpeningRecord,
    ProofError, StreamGenesis, StreamId, StreamKey,
    encoding::{Take, put_long, put_u8, put_u16, put_u64, put_u128},
};

const SPLIT: &[u8] = b"logkeeper/namespace-split/v1\0";
const CHILD: &[u8] = b"logkeeper/namespace-child/v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrozenRoot {
    pub source: StreamId,
    pub root: Option<(Lsn, Digest)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpeningOwner {
    pub journal: u128,
    pub namespace: StreamId,
    pub range: OpeningRange,
    pub frozen: Vec<FrozenRoot>,
}

impl OpeningOwner {
    pub fn from_genesis(genesis: &Genesis) -> Result<Self, ProofError> {
        if !StreamGenesis::is_namespace(genesis) {
            return Err(ProofError::Genesis);
        }
        if let Some(keyed) = genesis.keyed() {
            let evidence = ChildEvidence::decode(keyed.opening)?;
            evidence.owner(&evidence.receipt.cut.authority.genesis)
        } else {
            Ok(Self {
                journal: StreamGenesis::parse(genesis)?.journal.0,
                namespace: genesis.stream_id(),
                range: OpeningRange::default(),
                frozen: Vec::new(),
            })
        }
    }

    pub fn owns(&self, key: StreamKey) -> bool {
        self.journal == key.journal()
            && self.namespace == key.namespace()
            && self.range.contains(key)
    }

    pub fn verify_witnesses(&self, record: &OpeningRecord) -> Result<(), ProofError> {
        if self.frozen.len() != record.witnesses().len() {
            return Err(ProofError::Path);
        }
        for (frozen, witness) in self.frozen.iter().zip(record.witnesses()) {
            OpeningLookup::verify_absence(record.key(), frozen.root, witness)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpeningSplit {
    pub source: StreamId,
    pub namespace: StreamId,
    pub range: OpeningRange,
    pub journal: u128,
    pub root: Option<(Lsn, Digest)>,
    pub placements: [Genesis; 2],
}

impl OpeningSplit {
    pub fn is_record(bytes: &[u8]) -> bool {
        bytes.starts_with(SPLIT)
    }

    pub fn decode(bytes: &[u8]) -> Result<Option<Self>, ProofError> {
        if !Self::is_record(bytes) {
            return Ok(None);
        }
        let mut input = Take::new(bytes);
        input.expect(SPLIT)?;
        let source = StreamId(input.u128()?);
        let namespace = StreamId(input.u128()?);
        let range = OpeningRange::from_prefix(input.array()?, input.u16()?)?;
        let journal = input.u128()?;
        let root = match input.u8()? {
            0 => None,
            1 => Some((Lsn(input.u64()?), input.array()?)),
            _ => return Err(ProofError::Encoding),
        };
        let placements = [
            Genesis::new(input.long()?.to_vec().into()),
            Genesis::new(input.long()?.to_vec().into()),
        ];
        input.finish()?;
        let split = Self {
            source,
            namespace,
            range,
            journal,
            root,
            placements,
        };
        split.validate()?;
        Ok(Some(split))
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes = SPLIT.to_vec();
        put_u128(&mut bytes, self.source.0);
        put_u128(&mut bytes, self.namespace.0);
        let (prefix, depth) = self.range.parts();
        bytes.extend_from_slice(&prefix);
        put_u16(&mut bytes, depth);
        put_u128(&mut bytes, self.journal);
        match self.root {
            Some((head, digest)) => {
                put_u8(&mut bytes, 1);
                put_u64(&mut bytes, head.0);
                bytes.extend_from_slice(&digest);
            }
            None => put_u8(&mut bytes, 0),
        }
        for placement in &self.placements {
            put_long(&mut bytes, placement.as_bytes());
        }
        bytes
    }

    fn validate(&self) -> Result<(), ProofError> {
        self.range.children()?;
        if self.source.0 == 0
            || self.namespace.0 == 0
            || self.journal == 0
            || self.root.is_some_and(|(at, _)| at.0 == 0)
            || self.placements[0] == self.placements[1]
        {
            return Err(ProofError::Genesis);
        }
        for placement in &self.placements {
            if placement.keyed().is_some()
                || !StreamGenesis::is_namespace(placement)
                || StreamGenesis::parse(placement)?.journal.0 != self.journal
            {
                return Err(ProofError::Genesis);
            }
        }
        Ok(())
    }

    pub fn matches(
        &self,
        source: StreamId,
        owner: &OpeningOwner,
        root: Option<(Lsn, Digest)>,
    ) -> bool {
        self.source == source
            && self.namespace == owner.namespace
            && self.journal == owner.journal
            && self.range == owner.range
            && self.root == root
    }

    fn child_key(&self, side: usize) -> Result<StreamKey, ProofError> {
        let child = *self
            .range
            .children()?
            .get(side)
            .ok_or(ProofError::Genesis)?;
        let (bits, depth) = child.parts();
        let mut hash = Sha256::new();
        hash.update(CHILD);
        hash.update(bits);
        hash.update(depth.to_be_bytes());
        StreamKey::new(self.journal, self.namespace, hash.finalize().into())
            .ok_or(ProofError::Genesis)
    }
}

pub fn child_namespace_genesis(
    anchor: &Anchor,
    split: &OpeningSplit,
    receipt: &Inclusion,
    side: usize,
) -> Result<Genesis, ProofError> {
    let evidence = ChildEvidence {
        anchor: anchor.clone(),
        split: split.clone(),
        receipt: receipt.clone(),
        side,
    };
    evidence.verify(Some(anchor))?;
    let placement = &split.placements[side];
    Genesis::from_namespace_opening(split.child_key(side)?, placement, &evidence.bytes())
        .ok_or(ProofError::Encoding)
}

pub(super) fn verify_child(
    genesis: &Genesis,
    expected_anchor: Option<&Anchor>,
) -> Result<(), ProofError> {
    let keyed = genesis.keyed().ok_or(ProofError::Genesis)?;
    let evidence = ChildEvidence::decode(keyed.opening)?;
    if evidence.split.child_key(evidence.side)? != keyed.key
        || evidence.split.placements[evidence.side].as_bytes().as_ref() != keyed.placement
    {
        return Err(ProofError::Genesis);
    }
    evidence.verify(expected_anchor)
}

struct ChildEvidence {
    anchor: Anchor,
    split: OpeningSplit,
    receipt: Inclusion,
    side: usize,
}

impl ChildEvidence {
    fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        input.expect(CHILD)?;
        let anchor = Anchor::from_bytes(input.long()?)?;
        let split = OpeningSplit::decode(input.long()?)?.ok_or(ProofError::Genesis)?;
        let receipt = Inclusion::decode(input.long()?)?;
        let side = usize::from(input.u8()?);
        input.finish()?;
        if side > 1 {
            return Err(ProofError::Genesis);
        }
        Ok(Self {
            anchor,
            split,
            receipt,
            side,
        })
    }

    fn bytes(&self) -> Vec<u8> {
        let mut bytes = CHILD.to_vec();
        put_long(&mut bytes, self.anchor.genesis().as_bytes());
        put_long(&mut bytes, &self.split.bytes());
        put_long(&mut bytes, &self.receipt.bytes());
        put_u8(&mut bytes, self.side as u8);
        bytes
    }

    fn owner(&self, parent: &Genesis) -> Result<OpeningOwner, ProofError> {
        self.valid_parent(parent)?;
        let mut owner = OpeningOwner::from_genesis(parent)?;
        if parent.stream_id() != self.split.source
            || self.split.namespace != owner.namespace
            || self.split.range != owner.range
            || self.split.journal != owner.journal
        {
            return Err(ProofError::Genesis);
        }
        owner.range = owner.range.children()?[self.side];
        owner.frozen.push(FrozenRoot {
            source: self.split.source,
            root: self.split.root,
        });
        Ok(owner)
    }

    fn verify(&self, expected_anchor: Option<&Anchor>) -> Result<(), ProofError> {
        self.split.validate()?;
        if self.side > 1
            || expected_anchor.is_some_and(|anchor| anchor != &self.anchor)
            || self.anchor.journal().0 != self.split.journal
        {
            return Err(ProofError::Genesis);
        }
        let parent = &self.receipt.cut.authority.genesis;
        self.valid_parent(parent)?;
        let leaf = self.receipt.verify(&self.anchor)?;
        let next = self
            .split
            .root
            .map_or(0, |(at, _)| at.0)
            .checked_add(1)
            .ok_or(ProofError::Position)?;
        if leaf.stream != self.split.source
            || leaf.at != Lsn(next)
            || leaf.payload_sha256 != Digest::from(Sha256::digest(self.split.bytes()))
        {
            return Err(ProofError::Leaf);
        }
        self.owner(parent)?;
        Ok(())
    }

    fn valid_parent(&self, parent: &Genesis) -> Result<(), ProofError> {
        if !StreamGenesis::is_namespace(parent) {
            return Err(ProofError::Genesis);
        }
        let (_, depth) = self.split.range.parts();
        match parent.keyed() {
            Some(keyed) => {
                let earlier = Self::decode(keyed.opening)?;
                if earlier.split.range.parts().1.checked_add(1) != Some(depth) {
                    return Err(ProofError::Genesis);
                }
            }
            None if depth != 0 => return Err(ProofError::Genesis),
            None => (),
        }
        Ok(())
    }
}
