use std::sync::Arc;

use sha2::{Digest as _, Sha256};

use crate::{
    Digest, Genesis, Lsn, ProofError, StreamKey,
    encoding::{Take, put_long, put_u8, put_u16, put_u64},
};

use super::OpeningClaim;

const RECORD: &[u8] = b"logkeeper/namespace-record/v1\0";

#[derive(Clone, Debug, Eq, PartialEq)]
struct Cursor {
    position: Lsn,
    slot: u16,
    digest: Digest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Fork {
    bit: u8,
    other: Cursor,
}

/// A selection and the path it replaces in the namespace's immutable trie.
#[derive(Clone, Debug)]
pub struct OpeningRecord {
    position: Lsn,
    claim: OpeningClaim,
    placement: Genesis,
    previous: Option<Digest>,
    forks: Vec<Fork>,
    digest: Digest,
    witnesses: Vec<OpeningWitness>,
}

pub type OpeningWitness = Vec<(Lsn, Vec<u8>)>;

impl OpeningRecord {
    pub fn decode(position: Lsn, bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        input.expect(RECORD)?;
        let key = StreamKey::from_bytes(input.array()?).ok_or(ProofError::Encoding)?;
        let placement = Genesis::new(input.long()?.to_vec().into());
        let previous = match input.u8()? {
            0 => None,
            1 => Some(input.array()?),
            _ => return Err(ProofError::Encoding),
        };
        let count = usize::from(input.u16()?);
        if count > 256 {
            return Err(ProofError::Encoding);
        }
        let mut forks = Vec::with_capacity(count);
        for _ in 0..count {
            forks.push(Fork {
                bit: input.u8()?,
                other: Cursor {
                    position: Lsn(input.u64()?),
                    slot: input.u16()?,
                    digest: input.array()?,
                },
            });
        }
        let commitment_len = bytes.len() - input.remaining();
        let mut witnesses = Vec::new();
        if input.remaining() != 0 {
            let count = usize::from(input.u16()?);
            if count == 0 || count > 256 {
                return Err(ProofError::Encoding);
            }
            for _ in 0..count {
                let count = usize::from(input.u16()?);
                if count > 257 {
                    return Err(ProofError::Encoding);
                }
                let mut witness = Vec::new();
                for _ in 0..count {
                    witness.push((Lsn(input.u64()?), input.long()?.to_vec()));
                }
                witnesses.push(witness);
            }
        }
        input.finish()?;
        if position.0 == 0
            || (position.0 == 1) != previous.is_none()
            || (position.0 == 1) != forks.is_empty()
            || forks
                .iter()
                .any(|fork| fork.other.position.0 == 0 || fork.other.position >= position)
            || !forks.windows(2).all(|pair| pair[0].bit < pair[1].bit)
        {
            return Err(ProofError::Path);
        }
        let claim = OpeningClaim::new(key, &placement)?;
        Ok(Self {
            position,
            claim,
            placement,
            previous,
            forks,
            digest: Sha256::digest(&bytes[..commitment_len]).into(),
            witnesses,
        })
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = self.commitment_bytes();
        if !self.witnesses.is_empty() {
            put_u16(&mut out, self.witnesses.len() as u16);
            for witness in &self.witnesses {
                put_u16(&mut out, witness.len() as u16);
                for (at, node) in witness {
                    put_u64(&mut out, at.0);
                    put_long(&mut out, node);
                }
            }
        }
        out
    }

    /// Trie edges authenticate the selection and sibling edges. Evidence for
    /// acceptance stays in the signed record and outside descendant paths.
    pub fn commitment_bytes(&self) -> Vec<u8> {
        let mut out = RECORD.to_vec();
        out.extend_from_slice(&self.claim.key.bytes());
        put_long(&mut out, self.placement.as_bytes());
        match self.previous {
            Some(digest) => {
                put_u8(&mut out, 1);
                out.extend_from_slice(&digest);
            }
            None => put_u8(&mut out, 0),
        }
        put_u16(
            &mut out,
            self.forks.len().try_into().expect("at most 256 forks"),
        );
        for fork in &self.forks {
            put_u8(&mut out, fork.bit);
            put_u64(&mut out, fork.other.position.0);
            put_u16(&mut out, fork.other.slot);
            out.extend_from_slice(&fork.other.digest);
        }
        out
    }

    pub fn digest(&self) -> Digest {
        self.digest
    }

    pub fn witnesses(&self) -> &[OpeningWitness] {
        &self.witnesses
    }

    pub fn key(&self) -> StreamKey {
        self.claim.key
    }

    pub fn placement(&self) -> &Genesis {
        &self.placement
    }

    pub fn position(&self) -> Lsn {
        self.position
    }

    fn cursor(&self, slot: u16) -> Cursor {
        Cursor {
            position: self.position,
            slot,
            digest: self.digest,
        }
    }
}

#[derive(Clone)]
struct Step {
    here: Cursor,
    bit: u8,
    other: Cursor,
}

/// Point lookup or first insertion into one observed namespace head.
/// The caller supplies only the exact records named by `next`.
pub struct OpeningLookup {
    key: StreamKey,
    head: Lsn,
    root: Option<Digest>,
    next: Option<Cursor>,
    steps: Vec<Step>,
    leaf: Option<(Arc<OpeningRecord>, u16)>,
}

/// A canonical prefix of the same key digest the opening trie uses.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OpeningRange {
    bits: Digest,
    depth: u16,
}

impl OpeningRange {
    pub fn from_prefix(bits: Digest, depth: u16) -> Result<Self, ProofError> {
        if depth > 256 || (depth..256).any(|position| bit(&bits, position as u8)) {
            return Err(ProofError::Path);
        }
        Ok(Self { bits, depth })
    }

    pub fn parts(self) -> (Digest, u16) {
        (self.bits, self.depth)
    }

    pub fn children(self) -> Result<[Self; 2], ProofError> {
        let position = u8::try_from(self.depth).map_err(|_| ProofError::Path)?;
        let mut high = self.bits;
        high[usize::from(position / 8)] |= 1 << (7 - position % 8);
        Ok([
            Self {
                bits: self.bits,
                depth: self.depth + 1,
            },
            Self {
                bits: high,
                depth: self.depth + 1,
            },
        ])
    }

    pub fn contains(self, key: StreamKey) -> bool {
        let digest = key_digest(key);
        (0..self.depth)
            .all(|position| bit(&self.bits, position as u8) == bit(&digest, position as u8))
    }
}

impl OpeningLookup {
    /// Certify absence starting at an exact authenticated frozen root.
    /// Witnesses include the head record and only the records its path names.
    pub fn verify_absence<B: AsRef<[u8]>>(
        key: StreamKey,
        root: Option<(Lsn, Digest)>,
        witness: &[(Lsn, B)],
    ) -> Result<(), ProofError> {
        let Some((head, digest)) = root else {
            return if witness.is_empty() {
                Ok(())
            } else {
                Err(ProofError::Path)
            };
        };
        let Some((position, bytes)) = witness.first() else {
            return Err(ProofError::Path);
        };
        if head.0 == 0
            || witness.len() > 257
            || *position != head
            || Digest::from(Sha256::digest(bytes.as_ref())) != digest
        {
            return Err(ProofError::Path);
        }
        let mut lookup = Self::new(key, head);
        for (position, bytes) in witness {
            if lookup.next_position() != Some(*position) {
                return Err(ProofError::Path);
            }
            if !OpeningRecord::decode(*position, bytes.as_ref())?
                .witnesses()
                .is_empty()
            {
                return Err(ProofError::Path);
            }
            lookup.read(bytes.as_ref())?;
        }
        if lookup.existing()?.is_some() {
            return Err(ProofError::Genesis);
        }
        Ok(())
    }

    pub fn new(key: StreamKey, head: Lsn) -> Self {
        Self {
            key,
            head,
            root: None,
            next: None,
            steps: Vec::new(),
            leaf: None,
        }
    }

    pub fn next_position(&self) -> Option<Lsn> {
        self.next
            .as_ref()
            .map(|cursor| cursor.position)
            .or_else(|| (self.head.0 != 0 && self.root.is_none()).then_some(self.head))
    }

    pub fn read(&mut self, bytes: &[u8]) -> Result<(), ProofError> {
        let position = self.next_position().ok_or(ProofError::Position)?;
        let record = Arc::new(OpeningRecord::decode(position, bytes)?);
        if record.key().journal() != self.key.journal()
            || record.key().namespace() != self.key.namespace()
        {
            return Err(ProofError::Genesis);
        }
        let mut slot = if let Some(cursor) = &self.next {
            if cursor.digest != record.digest {
                return Err(ProofError::Path);
            }
            cursor.slot
        } else {
            self.root = Some(record.digest);
            0
        };
        let target = key_digest(self.key);
        let actual = key_digest(record.key());
        if self
            .steps
            .iter()
            .any(|step| bit(&target, step.bit) != bit(&actual, step.bit))
        {
            return Err(ProofError::Path);
        }
        while let Some(fork) = record.forks.get(usize::from(slot)) {
            if self.steps.last().is_some_and(|step| step.bit >= fork.bit) {
                return Err(ProofError::Path);
            }
            let here = record.cursor(slot);
            slot += 1;
            if bit(&target, fork.bit) == bit(&actual, fork.bit) {
                self.steps.push(Step {
                    here,
                    bit: fork.bit,
                    other: fork.other.clone(),
                });
            } else {
                self.steps.push(Step {
                    here,
                    bit: fork.bit,
                    other: record.cursor(slot),
                });
                self.next = Some(fork.other.clone());
                return Ok(());
            }
        }
        if usize::from(slot) != record.forks.len() {
            return Err(ProofError::Path);
        }
        self.next = None;
        self.leaf = Some((record, slot));
        Ok(())
    }

    pub fn existing(&self) -> Result<Option<&OpeningRecord>, ProofError> {
        if self.next_position().is_some() {
            return Err(ProofError::Path);
        }
        Ok(self
            .leaf
            .as_ref()
            .filter(|(record, _)| record.key() == self.key)
            .map(|(record, _)| record.as_ref()))
    }

    pub fn insert(&self, placement: Genesis) -> Result<OpeningRecord, ProofError> {
        self.insert_with_witnesses(placement, Vec::new())
    }

    pub fn insert_with_witnesses(
        &self,
        placement: Genesis,
        witnesses: Vec<OpeningWitness>,
    ) -> Result<OpeningRecord, ProofError> {
        if witnesses.len() > 256 || witnesses.iter().any(|witness| witness.len() > 257) {
            return Err(ProofError::Path);
        }
        if self.existing()?.is_some() {
            return Err(ProofError::Genesis);
        }
        let position = Lsn(self.head.0.checked_add(1).ok_or(ProofError::Position)?);
        let mut forks = Vec::new();
        if let Some((leaf, slot)) = &self.leaf {
            let bit = first_difference(key_digest(self.key), key_digest(leaf.key()))
                .ok_or(ProofError::Path)?;
            let branch = self.steps.partition_point(|step| step.bit < bit);
            forks.extend(self.steps[..branch].iter().map(|step| Fork {
                bit: step.bit,
                other: step.other.clone(),
            }));
            let other = self
                .steps
                .get(branch)
                .map_or_else(|| leaf.cursor(*slot), |step| step.here.clone());
            forks.push(Fork { bit, other });
        }
        let claim = OpeningClaim::new(self.key, &placement)?;
        let mut record = OpeningRecord {
            position,
            claim,
            placement,
            previous: self.root,
            forks,
            digest: [0; 32],
            witnesses,
        };
        record.digest = Sha256::digest(record.commitment_bytes()).into();
        Ok(record)
    }
}

fn key_digest(key: StreamKey) -> Digest {
    Sha256::digest(key.bytes()).into()
}

fn bit(key: &Digest, bit: u8) -> bool {
    key[usize::from(bit / 8)] & (1 << (7 - bit % 8)) != 0
}

fn first_difference(left: Digest, right: Digest) -> Option<u8> {
    let (index, difference) = left
        .into_iter()
        .zip(right)
        .map(|(left, right)| left ^ right)
        .enumerate()
        .find(|(_, difference)| *difference != 0)?;
    Some((index * 8 + difference.leading_zeros() as usize) as u8)
}
