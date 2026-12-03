use std::io;

use journal_history::{
    Digest, KeeperId, Lsn,
    kernel::{Ballot, Genesis, Link, LinkKind, Member, NodeId, ShareKey, StreamConfig, Tenure},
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
    out.u128(ballot.node.0)?;
    out.u128(ballot.proposal)?;
    out.u8(tenure_tag(ballot.tenure))
}

pub(super) fn read_ballot(input: &mut Decoder) -> io::Result<Ballot> {
    Ok(Ballot {
        epoch: input.u64()?,
        identity: input.fixed()?,
        node: NodeId(input.u128()?),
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
        LinkKind::Extend { next } => {
            out.u8(2)?;
            write_genesis(out, next)
        }
        LinkKind::End { dispose } => {
            out.u8(3)?;
            out.u8(u8::from(*dispose))
        }
        LinkKind::Release { to } => {
            out.u8(4)?;
            out.option(to.as_ref(), write_node)
        }
        LinkKind::Config { config } => {
            out.u8(5)?;
            write_config(out, config)
        }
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
        2 => LinkKind::Extend {
            next: Box::new(read_genesis(input)?),
        },
        3 => LinkKind::End {
            dispose: input.flag()?,
        },
        4 => LinkKind::Release {
            to: input.option(read_node)?,
        },
        5 => LinkKind::Config {
            config: read_config(input)?,
        },
        _ => return Err(invalid("invalid kwire link kind")),
    };
    Ok(Link { epoch, at, kind })
}

pub(super) fn write_digest(out: &mut Encoder, digest: &Digest) -> io::Result<()> {
    out.put(digest)
}

/// A genesis is its canonical history encoding (`Genesis::bytes`), length-prefixed.
pub(super) fn write_genesis(out: &mut Encoder, genesis: &Genesis) -> io::Result<()> {
    out.blob(
        &genesis
            .bytes()
            .map_err(|_| invalid("invalid kwire genesis"))?,
    )
}

pub(super) fn read_genesis(input: &mut Decoder) -> io::Result<Genesis> {
    Genesis::decode(&input.blob()?).map_err(|_| invalid("invalid kwire genesis"))
}

/// A node id is the certificate's `urn:logkeeper:node` UUID, as u128.
pub(super) fn write_node(out: &mut Encoder, node: &NodeId) -> io::Result<()> {
    out.u128(node.0)
}

pub(super) fn read_node(input: &mut Decoder) -> io::Result<NodeId> {
    Ok(NodeId(input.u128()?))
}

/// `StreamConfig`: the DRR share key (u128) and the read fan-out (u16).
pub(super) fn write_config(out: &mut Encoder, config: &StreamConfig) -> io::Result<()> {
    out.u128(config.share.0)?;
    out.u16(config.read_fanout)
}

pub(super) fn read_config(input: &mut Decoder) -> io::Result<StreamConfig> {
    Ok(StreamConfig {
        share: ShareKey(input.u128()?),
        read_fanout: input.u16()?,
    })
}
