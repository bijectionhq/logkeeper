use sha2::{Digest as _, Sha256};

use super::body::body;
use super::fields::{
    ConfigBody, ForkBody, GenesisBody, GenesisHeader, LinkBody, LinkHeader, PrevBody, RosterEntryBody,
    ScopeBody, put_genesis_body, put_link_body, take_genesis_body, take_link,
};
use super::framing::{GENESIS, LINK, finished, strip_tag};
use crate::kernel::{
    CellId, Durability, Ensemble, ForkBasis, Genesis, Link as EntryLink, LinkKind, NodeId, PoolId, Prev,
    Scope, ShareKey, StreamConfig, Zone,
};
use crate::{Digest, LinkIndex, ProofError, StreamId};

pub(super) fn valid_zone(zone: &str) -> bool {
    !zone.is_empty() && zone.len() <= usize::from(u8::MAX)
}

pub(super) fn decode_zone(bytes: &[u8]) -> Result<Zone, ProofError> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| ProofError::Encoding)
}

pub(super) fn scope_body(scope: &Scope) -> ScopeBody<'_> {
    ScopeBody {
        cell: scope.cell.as_str().as_bytes(),
        pool: scope.pool.as_str().as_bytes(),
    }
}

pub(super) fn decode_scope(body: ScopeBody<'_>) -> Result<Scope, ProofError> {
    let name = |bytes: &[u8]| {
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| ProofError::Encoding)
    };
    Ok(Scope {
        cell: CellId::new(name(body.cell)?).ok_or(ProofError::Encoding)?,
        pool: PoolId::new(name(body.pool)?).ok_or(ProofError::Encoding)?,
    })
}

pub(super) fn config_body(config: &StreamConfig) -> ConfigBody {
    ConfigBody {
        share: config.share.0,
        read_fanout: config.read_fanout,
    }
}

pub(super) fn decode_config(body: ConfigBody) -> StreamConfig {
    StreamConfig {
        share: ShareKey(body.share),
        read_fanout: body.read_fanout,
    }
}

fn slots(ensemble: &Ensemble) -> Vec<RosterEntryBody<'_>> {
    ensemble
        .iter()
        .map(|(member, zone)| RosterEntryBody {
            member: *member,
            zone: zone.as_bytes(),
            attestation: None,
        })
        .collect()
}

fn decode_slots(slots: Vec<RosterEntryBody<'_>>) -> Result<Ensemble, ProofError> {
    slots
        .into_iter()
        .map(|entry| Ok((entry.member, decode_zone(entry.zone)?)))
        .collect()
}

impl Genesis {
    /// Canonical segment-genesis bytes (`docs/endgame/IMPLEMENTATION.md`
    /// §2.2, then `config` as share key u128 and read fanout u16 after the
    /// durability byte, then the fork basis: u8 0, or 1 then parent u128,
    /// at u64, image 32 bytes). Fails if `members.len() != n`, a zone or scope name
    /// is empty or longer than 255 bytes, or `base` differs from
    /// `prev.base`.
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let body = GenesisBody {
            header: GenesisHeader {
                journal: self.journal,
                nonce: self.nonce,
                roster_at: self.roster_at,
                params: self.params,
                base: self.base,
            },
            members: slots(&self.members),
            prev: self.prev.as_ref().map(|prev| PrevBody {
                log: prev.log,
                stream: prev.stream,
                base: prev.base,
                epoch_floor: prev.epoch_floor,
                masking_base: prev.masking_base,
                ensemble: slots(&prev.ensemble),
                writer_scope: scope_body(&prev.writer_scope),
            }),
            writer_scope: scope_body(&self.writer_scope),
            reader_scope: scope_body(&self.reader_scope),
            durability: match self.durability {
                Durability::Quorum => 0,
                Durability::Archived => 1,
            },
            config: config_body(&self.config),
            fork: self.fork.map(|fork| ForkBody {
                parent: fork.parent,
                at: fork.at,
                image: fork.image,
                cap: fork.cap,
            }),
        };
        let mut out = GENESIS.to_vec();
        if !put_genesis_body(&mut out, &body) {
            return Err(ProofError::Encoding);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, GENESIS).ok_or(ProofError::Encoding)?);
        let genesis = take_genesis_body(&mut input).ok_or(ProofError::Encoding)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        let prev = match genesis.prev {
            None => None,
            Some(prev) => Some(Prev {
                log: prev.log,
                stream: prev.stream,
                base: prev.base,
                epoch_floor: prev.epoch_floor,
                masking_base: prev.masking_base,
                ensemble: decode_slots(prev.ensemble)?,
                writer_scope: decode_scope(prev.writer_scope)?,
            }),
        };
        let base_matches = match &prev {
            Some(prev) => prev.base == genesis.header.base,
            None => genesis.header.base.0 == 0,
        };
        if !base_matches {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            journal: genesis.header.journal,
            nonce: genesis.header.nonce,
            roster_at: genesis.header.roster_at,
            params: genesis.header.params,
            members: decode_slots(genesis.members)?,
            base: genesis.header.base,
            prev,
            writer_scope: decode_scope(genesis.writer_scope)?,
            reader_scope: decode_scope(genesis.reader_scope)?,
            durability: match genesis.durability {
                0 => Durability::Quorum,
                1 => Durability::Archived,
                _ => return Err(ProofError::Encoding),
            },
            config: decode_config(genesis.config),
            fork: genesis.fork.map(|fork| ForkBasis {
                parent: fork.parent,
                at: fork.at,
                image: fork.image,
                cap: fork.cap,
            }),
        })
    }

    pub fn digest(&self) -> Result<Digest, ProofError> {
        Ok(Sha256::digest(self.bytes()?).into())
    }

    /// `StreamId(segment) = SHA-256(bytes)[..16]`.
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
        let next;
        let body = match &self.entry.kind {
            LinkKind::Seal { proposal, tenure } => LinkBody::Seal(*proposal, *tenure),
            LinkKind::Release { to } => LinkBody::Release(to.map(|node| node.0)),
            LinkKind::Config { config } => LinkBody::Config(config_body(config)),
            LinkKind::Extend { next: successor } => {
                next = successor.bytes()?;
                LinkBody::Extend(&next)
            }
            LinkKind::End { dispose } => LinkBody::End(*dispose),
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
            LinkBody::Release(to) => LinkKind::Release { to: to.map(NodeId) },
            LinkBody::Config(config) => LinkKind::Config {
                config: decode_config(config),
            },
            LinkBody::Extend(next) => LinkKind::Extend {
                next: Box::new(Genesis::decode(next)?),
            },
            LinkBody::End(dispose) => LinkKind::End { dispose },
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
