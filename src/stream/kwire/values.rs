use std::io;

use journal_history::{
    Digest, KeeperId, Lsn,
    kernel::{Ballot, Link, LinkKind, Member, Tenure},
};

use super::frame::{Decoder, Encoder, invalid};

pub(super) fn tenure_tag(tenure: Tenure) -> u8 {
    match tenure {
        Tenure::Writer => 0,
        Tenure::Custody => 1,
    }
}

pub(super) fn tenure(tag: u8) -> io::Result<Tenure> {
    match tag {
        0 => Ok(Tenure::Writer),
        1 => Ok(Tenure::Custody),
        _ => Err(invalid("invalid kwire tenure")),
    }
}

pub(super) fn write_ballot(out: &mut Encoder, ballot: &Ballot) -> io::Result<()> {
    out.u64(ballot.epoch)?;
    out.put(&ballot.identity)?;
    out.u128(ballot.proposal)?;
    out.u8(tenure_tag(ballot.tenure))
}

pub(super) fn read_ballot(input: &mut Decoder) -> io::Result<Ballot> {
    Ok(Ballot {
        epoch: input.u64()?,
        identity: input.fixed()?,
        proposal: input.u128()?,
        tenure: tenure(input.u8()?)?,
    })
}

pub(super) fn write_member(out: &mut Encoder, member: &Member) -> io::Result<()> {
    out.u128(member.keeper.0)?;
    out.put(&member.key)
}

pub(super) fn read_member(input: &mut Decoder) -> io::Result<Member> {
    Ok(Member {
        keeper: KeeperId(input.u128()?),
        key: input.fixed()?,
    })
}

pub(super) const LINK_MIN_BYTES: usize = 17;

pub(super) fn write_link(out: &mut Encoder, link: &Link) -> io::Result<()> {
    out.u64(link.epoch)?;
    out.u64(link.at.0)?;
    match &link.kind {
        LinkKind::Seal { proposal, tenure } => {
            out.u8(1)?;
            out.u128(*proposal)?;
            out.u8(tenure_tag(*tenure))
        }
        LinkKind::Reconfigure {
            slot,
            member,
            zone,
            roster_at,
        } => {
            out.u8(2)?;
            out.u8(*slot)?;
            write_member(out, member)?;
            out.blob(zone.as_bytes())?;
            out.u64(roster_at.0)
        }
        LinkKind::End => out.u8(3),
    }
}

pub(super) fn read_link(input: &mut Decoder) -> io::Result<Link> {
    let epoch = input.u64()?;
    let at = Lsn(input.u64()?);
    let kind = match input.u8()? {
        1 => LinkKind::Seal {
            proposal: input.u128()?,
            tenure: tenure(input.u8()?)?,
        },
        2 => LinkKind::Reconfigure {
            slot: input.u8()?,
            member: read_member(input)?,
            zone: input.string()?,
            roster_at: Lsn(input.u64()?),
        },
        3 => LinkKind::End,
        _ => return Err(invalid("invalid kwire link kind")),
    };
    Ok(Link { epoch, at, kind })
}

pub(super) fn write_digest(out: &mut Encoder, digest: &Digest) -> io::Result<()> {
    out.put(digest)
}
