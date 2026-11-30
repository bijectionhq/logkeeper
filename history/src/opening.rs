use sha2::{Digest as _, Sha256};

use crate::{Anchor, Digest, Inclusion, ProofError, StreamGenesis, StreamKey, encoding::Take};
use journal_contract::Genesis;

const CLAIM: &[u8] = b"logkeeper/opening-claim/v1\0";

/// A commissioned namespace's choice of the initial ensemble for one key.
/// The claim commits to the complete placement descriptor. The stream ID
/// derives from the key alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpeningClaim {
    pub key: StreamKey,
    placement_digest: Digest,
}

impl OpeningClaim {
    pub fn new(key: StreamKey, placement: &Genesis) -> Result<Self, ProofError> {
        let fields = StreamGenesis::parse(placement)?;
        if fields.journal.0 != key.journal() {
            return Err(ProofError::Genesis);
        }
        Ok(Self {
            key,
            placement_digest: Sha256::digest(placement.as_bytes()).into(),
        })
    }

    pub fn bytes(self) -> Vec<u8> {
        let mut bytes = CLAIM.to_vec();
        bytes.extend_from_slice(&self.key.bytes());
        bytes.extend_from_slice(&self.placement_digest);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        input.expect(CLAIM)?;
        let key = StreamKey::from_bytes(input.array()?).ok_or(ProofError::Encoding)?;
        let placement_digest = input.array()?;
        input.finish()?;
        Ok(Self {
            key,
            placement_digest,
        })
    }

    /// Verify the signed receipt for this exact choice under the named
    /// namespace. Opening must enforce uniqueness before signing a claim.
    pub fn verify(
        self,
        anchor: &Anchor,
        placement: &Genesis,
        receipt: &Inclusion,
    ) -> Result<(), ProofError> {
        if Self::new(self.key, placement)? != self || anchor.journal().0 != self.key.journal() {
            return Err(ProofError::Genesis);
        }
        let leaf = receipt.verify(anchor)?;
        if leaf.stream != self.key.namespace()
            || leaf.payload_sha256 != Digest::from(Sha256::digest(self.bytes()))
        {
            return Err(ProofError::Leaf);
        }
        Ok(())
    }
}
