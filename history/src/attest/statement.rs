use sha2::{Digest as _, Sha256};

use crate::{Digest, KeeperId, ProofError, Share, Signer, verify_signature};

use super::framing::{COMMITTED, LEAF, RECORD, ROUND, frame, strip_tag};
use super::merkle::{self, Hasher, Sha256Tree};

pub use super::messages::{Committed, Leaf, Round};
use super::messages::{decode_committed, decode_leaf, decode_round};

/// A record's leaf digest: `SHA-256(RECORD tag | masking u8 | bytes)`. The
/// masking class is bound into the digest (CONTRACT §5a), so a copy that
/// clears or sets the bit no longer matches the certified tree.
pub fn record_digest(bytes: &[u8], masking: bool) -> Digest {
    let mut digest = Sha256::new();
    digest.update(RECORD);
    digest.update([u8::from(masking)]);
    digest.update(bytes);
    digest.finalize().into()
}

/// The bytes [`record_digest`] hashes.
pub(crate) fn record_encoding(bytes: &[u8], masking: bool) -> Vec<u8> {
    let mut out = frame(RECORD, &[u8::from(masking)]);
    out.extend_from_slice(bytes);
    out
}

impl Leaf {
    /// The leaf of one record, over its bytes and its masking class.
    pub fn new(bytes: &[u8], masking: bool) -> Self {
        Self {
            payload_sha256: record_digest(bytes, masking),
        }
    }

    /// [`Leaf::new`] under the verifier's hash.
    pub(crate) fn of<H: Hasher>(bytes: &[u8], masking: bool) -> Self {
        Self {
            payload_sha256: H::hash(&record_encoding(bytes, masking)),
        }
    }

    /// Whether this leaf commits to `bytes` with class `masking`.
    pub fn commits(&self, bytes: &[u8], masking: bool) -> bool {
        self.payload_sha256 == record_digest(bytes, masking)
    }

    pub fn hash(&self) -> Digest {
        Sha256Tree::leaf(&self.bytes())
    }
}

macro_rules! framed_message {
    ($message:ty, $domain:ident, $decode:ident) => {
        impl $message {
            pub fn bytes(&self) -> Vec<u8> {
                let mut out = frame($domain, &[]);
                self.put_body(&mut out);
                out
            }

            pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
                let body = strip_tag(bytes, $domain).ok_or(ProofError::Encoding)?;
                $decode(body).ok_or(ProofError::Encoding)
            }
        }
    };
}

framed_message!(Committed, COMMITTED, decode_committed);
framed_message!(Leaf, LEAF, decode_leaf);
framed_message!(Round, ROUND, decode_round);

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
