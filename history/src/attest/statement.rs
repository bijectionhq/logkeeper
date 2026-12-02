use sha2::{Digest as _, Sha256};

use crate::encoding::Take;
use crate::{Digest, KeeperId, LinkIndex, ProofError, Share, Signer, StreamId, verify_signature};

use super::framing::{COMMITTED, LEAF, ROUND, finished, frame, strip_tag};
use super::merkle::{self, Hasher, Sha256Tree};

/// A committed record root and link digest at one entry cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Committed {
    pub stream: StreamId,
    pub size: u64,
    pub root: Digest,
    pub link: LinkIndex,
    pub digest: Digest,
}

impl Committed {
    pub fn bytes(&self) -> Vec<u8> {
        let mut body = [0; 96];
        body[..16].copy_from_slice(&self.stream.0.to_be_bytes());
        body[16..24].copy_from_slice(&self.size.to_be_bytes());
        body[24..56].copy_from_slice(&self.root);
        body[56..64].copy_from_slice(&self.link.0.to_be_bytes());
        body[64..].copy_from_slice(&self.digest);
        frame(COMMITTED, &body)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, COMMITTED).ok_or(ProofError::Encoding)?);
        let statement = Self {
            stream: StreamId(input.u128()?),
            size: input.u64()?,
            root: input.array()?,
            link: LinkIndex(input.u64()?),
            digest: input.array()?,
        };
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(statement)
    }
}

/// A record leaf commits to the payload bytes. Its position comes from the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Leaf {
    pub payload_sha256: Digest,
}

impl Leaf {
    pub fn new(payload: &[u8]) -> Self {
        Self {
            payload_sha256: Sha256::digest(payload).into(),
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        frame(LEAF, &self.payload_sha256)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, LEAF).ok_or(ProofError::Encoding)?);
        let leaf = Self {
            payload_sha256: input.array()?,
        };
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(leaf)
    }

    pub fn hash(&self) -> Digest {
        Sha256Tree::leaf(&self.bytes())
    }
}

/// The signed message that binds a keeper to its batch of statements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Round {
    pub keeper: KeeperId,
    pub size: u32,
    pub root: Digest,
}

impl Round {
    pub fn bytes(&self) -> Vec<u8> {
        let mut body = [0; 52];
        body[..16].copy_from_slice(&self.keeper.0.to_be_bytes());
        body[16..20].copy_from_slice(&self.size.to_be_bytes());
        body[20..].copy_from_slice(&self.root);
        frame(ROUND, &body)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, ROUND).ok_or(ProofError::Encoding)?);
        let message = Self {
            keeper: KeeperId(input.u128()?),
            size: input.u32()?,
            root: input.array()?,
        };
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Certificate {
    pub statement: Committed,
    pub shares: Vec<Share>,
}

/// Signs once, returning a proof for each statement in the supplied order.
pub fn sign_round(signer: &Signer, keeper: KeeperId, statements: &[Committed]) -> Vec<Share> {
    sign_round_with::<Sha256Tree>(signer, keeper, statements)
}

#[doc(hidden)]
pub fn sign_round_with<H: Hasher>(
    signer: &Signer,
    keeper: KeeperId,
    statements: &[Committed],
) -> Vec<Share> {
    let hashes: Vec<_> = statements
        .iter()
        .map(|statement| H::leaf(&statement.bytes()))
        .collect();
    let size = u32::try_from(hashes.len()).expect("a round fits u32 statements");
    let signature = signer.sign(
        &Round {
            keeper,
            size,
            root: merkle::root::<H>(&hashes),
        }
        .bytes(),
    );
    hashes
        .iter()
        .enumerate()
        .map(|(index, _)| Share {
            keeper,
            round_size: size,
            index: index as u32,
            path: merkle::path::<H>(&hashes, index).expect("index is present"),
            signature,
        })
        .collect()
}

pub(crate) fn share_valid<H: Hasher>(share: &Share, statement: &Committed, key: &Digest) -> bool {
    merkle::root_from_path::<H>(
        u64::from(share.index) + 1,
        H::leaf(&statement.bytes()),
        u64::from(share.round_size),
        &share.path,
    )
    .is_ok_and(|root| {
        let message = Round {
            keeper: share.keeper,
            size: share.round_size,
            root,
        };
        verify_signature(key, &message.bytes(), &share.signature)
    })
}
