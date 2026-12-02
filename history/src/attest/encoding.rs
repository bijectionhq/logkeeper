use sha2::{Digest as _, Sha256};

use super::body::body;
use super::fields::{
    GenesisHeader, LinkBody, LinkHeader, RosterEntryBody, put_genesis_body, put_link_body,
    take_genesis_body, take_link,
};
use super::framing::{GENESIS, LINK, finished, strip_tag};
use crate::kernel::{Genesis, Link as EntryLink, LinkKind, Zone};
use crate::{Digest, LinkIndex, ProofError, StreamId};

pub(super) fn valid_zone(zone: &str) -> bool {
    !zone.is_empty() && zone.len() <= usize::from(u8::MAX)
}

pub(super) fn decode_zone(bytes: &[u8]) -> Result<Zone, ProofError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| ProofError::Encoding)
}

impl Genesis {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        if self.members.len() != usize::from(self.params.n) {
            return Err(ProofError::Encoding);
        }
        let mut out = GENESIS.to_vec();
        let header = GenesisHeader {
            journal: self.journal,
            creator: self.creator,
            nonce: self.nonce,
            roster_at: self.roster_at,
            params: self.params,
        };
        let members: Vec<_> = self
            .members
            .iter()
            .map(|(member, zone)| RosterEntryBody {
                member: *member,
                zone: zone.as_bytes(),
                attestation: None,
            })
            .collect();
        if !put_genesis_body(&mut out, &header, &members) {
            return Err(ProofError::Encoding);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, GENESIS).ok_or(ProofError::Encoding)?);
        let (header, members) = take_genesis_body(&mut input).ok_or(ProofError::Encoding)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        let members = members
            .into_iter()
            .map(|entry| Ok((entry.member, decode_zone(entry.zone)?)))
            .collect::<Result<_, ProofError>>()?;
        Ok(Self {
            journal: header.journal,
            creator: header.creator,
            nonce: header.nonce,
            roster_at: header.roster_at,
            params: header.params,
            members,
        })
    }

    pub fn digest(&self) -> Result<Digest, ProofError> {
        Ok(Sha256::digest(self.bytes()?).into())
    }

    pub fn stream_id(&self) -> Result<StreamId, ProofError> {
        Ok(stream_id(self.digest()?))
    }
}

pub(super) fn stream_id(digest: Digest) -> StreamId {
    StreamId(u128::from_be_bytes(
        digest[..16].try_into().expect("digest is 32 bytes"),
    ))
}

/// The signed history envelope for one shared kernel link.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Link {
    pub stream: StreamId,
    pub index: LinkIndex,
    pub previous: Digest,
    pub entry: EntryLink,
}

impl Link {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = LINK.to_vec();
        let header = LinkHeader {
            stream: self.stream,
            index: self.index,
            previous: self.previous,
            epoch: self.entry.epoch,
            at: self.entry.at,
        };
        let body = match &self.entry.kind {
            LinkKind::Seal { proposal, tenure } => LinkBody::Seal(*proposal, *tenure),
            LinkKind::Reconfigure {
                slot,
                member,
                zone,
                roster_at,
            } => LinkBody::Reconfigure(*slot, *member, zone.as_bytes(), *roster_at),
            LinkKind::End => LinkBody::End,
        };
        if !put_link_body(&mut out, &header, &body) {
            return Err(ProofError::Encoding);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, LINK).ok_or(ProofError::Encoding)?);
        let (header, link) = take_link(&mut input).ok_or(ProofError::Encoding)?;
        let kind = match link {
            LinkBody::Seal(proposal, tenure) => LinkKind::Seal { proposal, tenure },
            LinkBody::Reconfigure(slot, member, zone, roster_at) => LinkKind::Reconfigure {
                slot,
                member,
                zone: decode_zone(zone)?,
                roster_at,
            },
            LinkBody::End => LinkKind::End,
        };
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            stream: header.stream,
            index: header.index,
            previous: header.previous,
            entry: EntryLink {
                epoch: header.epoch,
                at: header.at,
                kind,
            },
        })
    }

    pub fn digest(&self) -> Result<Digest, ProofError> {
        Ok(Sha256::digest(self.bytes()?).into())
    }
}
