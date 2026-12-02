use sha2::{Digest as _, Sha256};

use super::framing::{GENESIS, LINK, finished, strip_tag};
use crate::encoding::{Take, put_u8, put_u32, put_u64, put_u128};
use crate::kernel::{Genesis, Link as EntryLink, LinkKind, Member, Params, Tenure, Zone};
use crate::{Digest, JournalId, KeeperId, LinkIndex, Lsn, ProofError, StreamId};

pub(super) fn put_params(out: &mut Vec<u8>, params: Params) {
    put_u8(out, params.n);
    put_u64(out, params.quiet_ms);
    put_u64(out, params.quota_bytes);
    put_u32(out, params.max_record_bytes);
    put_u32(out, params.max_batch_bytes);
}

pub(super) fn take_params(input: &mut Take<'_>) -> Result<Params, ProofError> {
    Ok(Params {
        n: input.u8()?,
        quiet_ms: input.u64()?,
        quota_bytes: input.u64()?,
        max_record_bytes: input.u32()?,
        max_batch_bytes: input.u32()?,
    })
}

pub(super) fn put_member(out: &mut Vec<u8>, member: &Member) {
    put_u128(out, member.keeper.0);
    out.extend_from_slice(&member.key);
}

pub(super) fn take_member(input: &mut Take<'_>) -> Result<Member, ProofError> {
    Ok(Member {
        keeper: KeeperId(input.u128()?),
        key: input.array()?,
    })
}

pub(super) fn valid_zone(zone: &str) -> bool {
    !zone.is_empty() && zone.len() <= usize::from(u8::MAX)
}

pub(super) fn put_zone(out: &mut Vec<u8>, zone: &str) -> Result<(), ProofError> {
    if !valid_zone(zone) {
        return Err(ProofError::Encoding);
    }
    put_u8(out, zone.len() as u8);
    out.extend_from_slice(zone.as_bytes());
    Ok(())
}

pub(super) fn take_zone(input: &mut Take<'_>) -> Result<Zone, ProofError> {
    let len = input.u8()?;
    if len == 0 {
        return Err(ProofError::Encoding);
    }
    let bytes = input.bytes(len.into())?;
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
        put_u128(&mut out, self.journal.0);
        out.extend_from_slice(&self.creator);
        put_u128(&mut out, self.nonce);
        put_u64(&mut out, self.roster_at.0);
        put_params(&mut out, self.params);
        for (member, zone) in &self.members {
            put_member(&mut out, member);
            put_zone(&mut out, zone)?;
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, GENESIS).ok_or(ProofError::Encoding)?);
        let journal = JournalId(input.u128()?);
        let creator = input.array()?;
        let nonce = input.u128()?;
        let roster_at = Lsn(input.u64()?);
        let params = take_params(&mut input)?;
        let members = (0..params.n)
            .map(|_| Ok((take_member(&mut input)?, take_zone(&mut input)?)))
            .collect::<Result<_, ProofError>>()?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            journal,
            creator,
            nonce,
            roster_at,
            params,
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
        put_u128(&mut out, self.stream.0);
        put_u64(&mut out, self.index.0);
        out.extend_from_slice(&self.previous);
        put_u64(&mut out, self.entry.epoch);
        put_u64(&mut out, self.entry.at.0);
        match &self.entry.kind {
            LinkKind::Seal { proposal, tenure } => {
                put_u8(&mut out, 1);
                put_u128(&mut out, *proposal);
                put_u8(
                    &mut out,
                    match tenure {
                        Tenure::Writer => 0,
                        Tenure::Custody => 1,
                    },
                );
            }
            LinkKind::Reconfigure {
                slot,
                member,
                zone,
                roster_at,
            } => {
                put_u8(&mut out, 2);
                put_u8(&mut out, *slot);
                put_member(&mut out, member);
                put_zone(&mut out, zone)?;
                put_u64(&mut out, roster_at.0);
            }
            LinkKind::End => put_u8(&mut out, 3),
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, LINK).ok_or(ProofError::Encoding)?);
        let stream = StreamId(input.u128()?);
        let index = LinkIndex(input.u64()?);
        let previous = input.array()?;
        let epoch = input.u64()?;
        let at = Lsn(input.u64()?);
        let kind = match input.u8()? {
            1 => LinkKind::Seal {
                proposal: input.u128()?,
                tenure: match input.u8()? {
                    0 => Tenure::Writer,
                    1 => Tenure::Custody,
                    _ => return Err(ProofError::Encoding),
                },
            },
            2 => LinkKind::Reconfigure {
                slot: input.u8()?,
                member: take_member(&mut input)?,
                zone: take_zone(&mut input)?,
                roster_at: Lsn(input.u64()?),
            },
            3 => LinkKind::End,
            _ => return Err(ProofError::Encoding),
        };
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            stream,
            index,
            previous,
            entry: EntryLink { epoch, at, kind },
        })
    }

    pub fn digest(&self) -> Result<Digest, ProofError> {
        Ok(Sha256::digest(self.bytes()?).into())
    }
}
