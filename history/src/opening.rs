use sha2::{Digest as _, Sha256};

use crate::{
    Anchor, Digest, Inclusion, ProofError, StreamGenesis, StreamKey,
    encoding::{Take, put_long},
};
use journal_contract::Genesis;

mod index;
mod transfer;
pub use index::{OpeningLookup, OpeningRange, OpeningRecord, OpeningWitness};
pub use transfer::{FrozenRoot, OpeningOwner, OpeningSplit, child_namespace_genesis};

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
        if fields.journal.0 != key.journal()
            || placement.keyed().is_some()
            || StreamGenesis::is_namespace(placement)
        {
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

pub fn keyed_genesis(
    anchor: &Anchor,
    record: &OpeningRecord,
    receipt: &Inclusion,
) -> Result<Genesis, ProofError> {
    let bytes = record.bytes();
    verify_record(anchor, record, &bytes, receipt)?;
    let mut evidence = Vec::new();
    put_long(&mut evidence, anchor.genesis().as_bytes());
    put_long(&mut evidence, &bytes);
    put_long(&mut evidence, &receipt.bytes());
    Genesis::from_opening(record.key(), record.placement(), &evidence).ok_or(ProofError::Encoding)
}

/// Verify that the keyed chain starts with the exact placement selected by its namespace.
pub fn verify_opening(
    genesis: &Genesis,
    expected_anchor: Option<&Anchor>,
) -> Result<(), ProofError> {
    let Some(parts) = genesis.keyed() else {
        return Ok(());
    };
    if parts.namespace {
        return transfer::verify_child(genesis, expected_anchor);
    }
    let mut evidence = Take::new(parts.opening);
    let anchor = Anchor::from_bytes(evidence.long()?)?;
    if expected_anchor.is_some_and(|expected| expected != &anchor) {
        return Err(ProofError::Anchor);
    }
    let record_bytes = evidence.long()?;
    let receipt = Inclusion::decode(evidence.long()?)?;
    evidence.finish()?;
    let record = OpeningRecord::decode(receipt.leaf.at, record_bytes)?;
    if record.key() != parts.key || record.placement().as_bytes().as_ref() != parts.placement {
        return Err(ProofError::Genesis);
    }
    verify_record(&anchor, &record, record_bytes, &receipt)
}

fn verify_record(
    anchor: &Anchor,
    record: &OpeningRecord,
    bytes: &[u8],
    receipt: &Inclusion,
) -> Result<(), ProofError> {
    if anchor.journal().0 != record.key().journal()
        || !StreamGenesis::is_namespace(&receipt.cut.authority.genesis)
    {
        return Err(ProofError::Genesis);
    }
    let leaf = receipt.verify(anchor)?;
    let owner = OpeningOwner::from_genesis(&receipt.cut.authority.genesis)?;
    if leaf.at != record.position()
        || leaf.payload_sha256 != Digest::from(Sha256::digest(bytes))
        || !owner.owns(record.key())
    {
        return Err(ProofError::Leaf);
    }
    owner.verify_witnesses(record)
}
