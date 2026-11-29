use std::collections::{BTreeMap, BTreeSet};

use crate::stream::consensus::legacy::StreamId;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Hash, ProofError, SignedHead};
use crate::stream::consensus::{CATALOG_STREAM, MAX_VOTERS};

type Keys = BTreeMap<Uuid, [u8; 32]>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CatalogRoot(pub Hash);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QuorumSignature {
    pub keeper: Uuid,
    pub signature: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum VoterKeys {
    Stable(Keys),
    Joint { previous: Keys, next: Keys },
}

impl VoterKeys {
    pub fn key(&self, keeper: Uuid) -> Option<&[u8; 32]> {
        match self {
            Self::Stable(keys) => keys.get(&keeper),
            Self::Joint { previous, next } => previous.get(&keeper).or_else(|| next.get(&keeper)),
        }
    }

    pub fn keepers(&self) -> Vec<Uuid> {
        match self {
            Self::Stable(keys) => keys.keys().copied().collect(),
            Self::Joint { previous, next } => previous
                .keys()
                .chain(next.keys())
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        }
    }

    /// The roster that runs the stream once any joint change settles: the
    /// stable roster, or the side a joint change departs from.
    fn settled(&self) -> &Keys {
        match self {
            Self::Stable(keys) | Self::Joint { previous: keys, .. } => keys,
        }
    }

    /// The settled side as a stable roster.
    pub fn settled_roster(&self) -> VoterKeys {
        Self::Stable(self.settled().clone())
    }

    /// A joint roster moving from this roster's settled side to `target`.
    pub fn joining(&self, target: &VoterKeys) -> VoterKeys {
        Self::Joint {
            previous: self.settled().clone(),
            next: target.settled().clone(),
        }
    }

    /// The stable roster that completes this joint change, or abandons it,
    /// once `keepers` alone run the stream.
    pub fn settles_to(&self, keepers: &[Uuid]) -> Option<VoterKeys> {
        let Self::Joint { previous, next } = self else {
            return None;
        };
        [next, previous]
            .into_iter()
            .find(|keys| keys.keys().copied().eq(keepers.iter().copied()))
            .map(|keys| Self::Stable(keys.clone()))
    }

    pub fn valid(&self) -> bool {
        let unique_keys = |keys: &Keys| {
            keys.iter().all(|(id, key)| !id.is_nil() && *key != [0; 32])
                && keys.values().collect::<BTreeSet<_>>().len() == keys.len()
        };
        let valid_size = |keys: &Keys| matches!(keys.len(), 3 | 5);
        match self {
            Self::Stable(keys) => valid_size(keys) && unique_keys(keys),
            Self::Joint { previous, next } => {
                if !valid_size(previous) || !valid_size(next) {
                    return false;
                }
                let mut combined = previous.clone();
                for (id, key) in next {
                    if combined.insert(*id, *key).is_some_and(|old| old != *key) {
                        return false;
                    }
                }
                unique_keys(&combined)
            }
        }
    }

    fn encode(&self, bytes: &mut Vec<u8>) {
        let encode_roster = |bytes: &mut Vec<u8>, keys: &Keys| {
            bytes.extend_from_slice(&(keys.len() as u64).to_be_bytes());
            for (keeper, key) in keys {
                bytes.extend_from_slice(keeper.as_bytes());
                bytes.extend_from_slice(key);
            }
        };
        match self {
            Self::Stable(keys) => {
                bytes.push(0);
                encode_roster(bytes, keys);
            }
            Self::Joint { previous, next } => {
                bytes.push(1);
                encode_roster(bytes, previous);
                encode_roster(bytes, next);
            }
        }
    }

    pub fn verify(
        &self,
        statement: &[u8],
        signatures: &[QuorumSignature],
    ) -> Result<(), ProofError> {
        if signatures.len() > 2 * MAX_VOTERS || !self.valid() {
            return Err(ProofError::Signature);
        }
        let mut signers = BTreeSet::new();
        for signature in signatures {
            let key = self.key(signature.keeper).ok_or(ProofError::Signature)?;
            if !signers.insert(signature.keeper) {
                return Err(ProofError::Signature);
            }
            UnparsedPublicKey::new(&ED25519, key)
                .verify(statement, &signature.signature)
                .map_err(|_| ProofError::Signature)?;
        }
        let quorum = |keys: &Keys| {
            signers.iter().filter(|id| keys.contains_key(id)).count() > keys.len() / 2
        };
        let valid = match self {
            Self::Stable(keys) => quorum(keys),
            Self::Joint { previous, next } => quorum(previous) && quorum(next),
        };
        if !valid {
            return Err(ProofError::Signature);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CatalogAuthority {
    pub catalog: Uuid,
    pub revision: u64,
    pub predecessor_sha256: Option<Hash>,
    pub catalog_voters: VoterKeys,
}

impl CatalogAuthority {
    pub fn statement(&self) -> Vec<u8> {
        let mut bytes = b"logkeeper/authenticated/catalog-authority/v2\0".to_vec();
        bytes.extend_from_slice(self.catalog.as_bytes());
        bytes.extend_from_slice(&self.revision.to_be_bytes());
        encode_predecessor(&mut bytes, self.predecessor_sha256);
        self.catalog_voters.encode(&mut bytes);
        bytes
    }

    pub fn digest(&self) -> Hash {
        Sha256::digest(self.statement()).into()
    }

    pub fn root(&self) -> CatalogRoot {
        CatalogRoot(self.digest())
    }

    pub fn valid(&self) -> bool {
        !self.catalog.is_nil()
            && (self.revision == 0) == self.predecessor_sha256.is_none()
            && self.catalog_voters.valid()
    }

    /// The roster whose quorum signs `next`. A transition out of a joint
    /// catalog roster is signed by the side it keeps, so either side can
    /// settle the change without the other.
    pub fn successor_signers(&self, next: &CatalogAuthority) -> Option<VoterKeys> {
        let VoterKeys::Joint { previous, next: target } = &self.catalog_voters else {
            return Some(self.catalog_voters.clone());
        };
        let kept = next.catalog_voters.settled();
        [target, previous]
            .into_iter()
            .find(|keys| *keys == kept)
            .map(|keys| VoterKeys::Stable(keys.clone()))
    }
}

fn encode_predecessor(bytes: &mut Vec<u8>, predecessor: Option<Hash>) {
    match predecessor {
        None => bytes.push(0),
        Some(predecessor) => {
            bytes.push(1);
            bytes.extend_from_slice(&predecessor);
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SignedAuthority {
    pub authority: CatalogAuthority,
    pub signatures: Vec<QuorumSignature>,
}

impl SignedAuthority {
    pub fn verify(&self, previous: &CatalogAuthority) -> Result<(), ProofError> {
        let authority = &self.authority;
        if !authority.valid()
            || authority.catalog != previous.catalog
            || previous.revision.checked_add(1) != Some(authority.revision)
            || authority.predecessor_sha256 != Some(previous.digest())
        {
            return Err(ProofError::CatalogHistory);
        }
        previous
            .successor_signers(authority)
            .ok_or(ProofError::CatalogHistory)?
            .verify(&authority.statement(), &self.signatures)
    }
}

/// One revision of a stream's signing roster, certified by the catalog
/// roster of the catalog revision it names.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StreamAuthority {
    pub catalog: Uuid,
    pub stream: StreamId,
    pub revision: u64,
    pub predecessor_sha256: Option<Hash>,
    pub catalog_sha256: Hash,
    pub voters: VoterKeys,
}

impl StreamAuthority {
    pub fn statement(&self) -> Vec<u8> {
        let mut bytes = b"logkeeper/authenticated/stream-authority/v1\0".to_vec();
        bytes.extend_from_slice(self.catalog.as_bytes());
        bytes.extend_from_slice(&self.stream.0.to_be_bytes());
        bytes.extend_from_slice(&self.revision.to_be_bytes());
        encode_predecessor(&mut bytes, self.predecessor_sha256);
        bytes.extend_from_slice(&self.catalog_sha256);
        self.voters.encode(&mut bytes);
        bytes
    }

    pub fn digest(&self) -> Hash {
        Sha256::digest(self.statement()).into()
    }

    pub fn valid(&self) -> bool {
        !self.catalog.is_nil()
            && self.stream.0 != 0
            && self.stream != CATALOG_STREAM
            && (self.revision == 0) == self.predecessor_sha256.is_none()
            && self.voters.valid()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SignedStreamAuthority {
    pub authority: StreamAuthority,
    pub signatures: Vec<QuorumSignature>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CatalogHistory {
    pub genesis: CatalogAuthority,
    pub transitions: Vec<SignedAuthority>,
}

impl CatalogHistory {
    pub fn latest(&self) -> &CatalogAuthority {
        self.transitions
            .last()
            .map_or(&self.genesis, |transition| &transition.authority)
    }

    pub fn verify(&self, root: CatalogRoot) -> Result<(), ProofError> {
        if !self.genesis.valid() || self.genesis.revision != 0 || self.genesis.root() != root {
            return Err(ProofError::CatalogHistory);
        }
        let mut previous = &self.genesis;
        for transition in &self.transitions {
            transition.verify(previous)?;
            previous = &transition.authority;
        }
        Ok(())
    }

    fn authorities(&self) -> impl DoubleEndedIterator<Item = &CatalogAuthority> {
        std::iter::once(&self.genesis).chain(
            self.transitions
                .iter()
                .map(|transition| &transition.authority),
        )
    }

    /// The position of the catalog revision with `digest` in this history.
    fn position(&self, digest: Hash) -> Option<usize> {
        self.authorities()
            .collect::<Vec<_>>()
            .iter()
            .rposition(|authority| authority.digest() == digest)
    }

    fn catalog_roster(&self, digest: Hash) -> Option<(&VoterKeys, bool)> {
        let authorities = self.authorities().collect::<Vec<_>>();
        let index = self.position(digest)?;
        let voters = &authorities[index].catalog_voters;
        let replaced = authorities[index + 1..]
            .iter()
            .any(|later| &later.catalog_voters != voters);
        Some((voters, replaced))
    }

    /// Whether the catalog roster of revision `digest` still signs.
    pub fn catalog_roster_current(&self, digest: Hash) -> bool {
        self.catalog_roster(digest).is_some_and(|(_, replaced)| !replaced)
    }

    /// Verifies `chain` as `stream`'s authority history: each revision links
    /// to its predecessor and is signed by the roster of a catalog revision no
    /// earlier than the one its predecessor names.
    pub fn verify_stream(
        &self,
        stream: StreamId,
        chain: &[SignedStreamAuthority],
    ) -> Result<(), ProofError> {
        let mut previous: Option<(&StreamAuthority, usize)> = None;
        for (revision, signed) in chain.iter().enumerate() {
            let authority = &signed.authority;
            let index = self
                .position(authority.catalog_sha256)
                .ok_or(ProofError::CatalogHistory)?;
            if !authority.valid()
                || authority.catalog != self.genesis.catalog
                || authority.stream != stream
                || authority.revision != revision as u64
                || authority.predecessor_sha256 != previous.map(|(prior, _)| prior.digest())
                || previous.is_some_and(|(_, prior)| index < prior)
            {
                return Err(ProofError::CatalogHistory);
            }
            self.authorities()
                .nth(index)
                .ok_or(ProofError::CatalogHistory)?
                .catalog_voters
                .verify(&authority.statement(), &signed.signatures)?;
            previous = Some((authority, index));
        }
        Ok(())
    }

    /// Verifies a head signed by its stream's current roster: a roster
    /// replaced later in the presented authority signs nothing, so retired
    /// keys cannot certify a head.
    pub fn verify_head(
        &self,
        root: CatalogRoot,
        signed: &SignedHead,
        chain: &[SignedStreamAuthority],
    ) -> Result<(), ProofError> {
        self.verify_signed_head(root, signed, chain, false)
    }

    /// Verifies a head whose prefix a current head proves, so its roster may
    /// have been replaced since.
    pub(super) fn verify_earlier_head(
        &self,
        root: CatalogRoot,
        signed: &SignedHead,
        chain: &[SignedStreamAuthority],
    ) -> Result<(), ProofError> {
        self.verify_signed_head(root, signed, chain, true)
    }

    fn verify_signed_head(
        &self,
        root: CatalogRoot,
        signed: &SignedHead,
        chain: &[SignedStreamAuthority],
        allow_replaced: bool,
    ) -> Result<(), ProofError> {
        let head = signed.head;
        if !head.valid() || head.catalog != self.genesis.catalog {
            return Err(ProofError::Head);
        }
        self.verify(root)?;
        let voters = if head.stream == CATALOG_STREAM {
            match self.catalog_roster(head.authority_sha256) {
                Some((voters, replaced)) if chain.is_empty() && (allow_replaced || !replaced) => voters,
                _ => return Err(ProofError::CatalogHistory),
            }
        } else {
            self.verify_stream(head.stream, chain)?;
            let index = chain
                .iter()
                .position(|signed| signed.authority.digest() == head.authority_sha256)
                .ok_or(ProofError::CatalogHistory)?;
            let authority = &chain[index].authority;
            let current = index + 1 == chain.len() && self.catalog_roster_current(authority.catalog_sha256);
            if !allow_replaced && !current {
                return Err(ProofError::CatalogHistory);
            }
            &authority.voters
        };
        voters.verify(&head.statement(), &signed.signatures)
    }
}
