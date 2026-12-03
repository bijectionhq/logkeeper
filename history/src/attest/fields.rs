//! Body layouts for authority values. Zone bytes are checked for UTF-8 by
//! the callers that construct String zones.

#[cfg(verus_keep_ghost)]
use super::body::{be_u16_bytes, be_u32_bytes, be_u64_bytes, be_u128_bytes};
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use crate::kernel::{Member, Params, Tenure};
use crate::{Digest, JournalId, KeeperId, LinkIndex, Lsn, StreamId};

use super::body::{
    Body, append, put_long, put_nonempty, put_u8, put_u16, put_u32, put_u64, put_u128,
};

#[cfg(verus_keep_ghost)]
verus! {

pub(super) open spec fn params_bytes(params: Params) -> Seq<u8> {
    seq![params.n] + be_u64_bytes(params.quiet_ms)
        + be_u64_bytes(params.quota_bytes)
        + be_u32_bytes(params.max_record_bytes)
        + be_u32_bytes(params.max_batch_bytes)
}

pub(super) open spec fn member_bytes(member: Member) -> Seq<u8> {
    be_u128_bytes(member.keeper.0) + member.key@
}

pub(super) open spec fn zone_bytes(zone: Seq<u8>) -> Seq<u8> {
    seq![zone.len() as u8] + zone
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + params_bytes(value)))]
pub(super) fn put_params(out: &mut Vec<u8>, value: Params) {
    put_u8(out, value.n);
    put_u64(out, value.quiet_ms);
    put_u64(out, value.quota_bytes);
    put_u32(out, value.max_record_bytes);
    put_u32(out, value.max_batch_bytes);
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (old(input)@.len() >= 25),
        out matches Some(value) ==> old(input)@ == params_bytes(value) + final(input)@,
))]
pub(super) fn take_params(input: &mut Body<'_>) -> Option<Params> {
    Some(Params {
        n: input.u8()?,
        quiet_ms: input.u64()?,
        quota_bytes: input.u64()?,
        max_record_bytes: input.u32()?,
        max_batch_bytes: input.u32()?,
    })
}

#[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + member_bytes(value)))]
pub(super) fn put_member(out: &mut Vec<u8>, value: Member) {
    put_u128(out, value.keeper.0);
    append(out, &value.key);
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (old(input)@.len() >= 48),
        out matches Some(value) ==> old(input)@ == member_bytes(value) + final(input)@,
))]
pub(super) fn take_member(input: &mut Body<'_>) -> Option<Member> {
    Some(Member {
        keeper: KeeperId(input.u128()?),
        key: input.array()?,
    })
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok == (0 < zone@.len() <= u8::MAX),
        ok ==> final(out)@ == old(out)@ + member_bytes(value) + zone_bytes(zone@),
))]
pub(super) fn put_member_zone(out: &mut Vec<u8>, value: Member, zone: &[u8]) -> bool {
    put_member(out, value);
    put_nonempty(out, zone)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some((member, zone)) ==> 0 < zone@.len() <= u8::MAX
        && old(input)@ == member_bytes(member) + zone_bytes(zone@) + final(input)@,
))]
pub(super) fn take_member_zone<'a>(input: &mut Body<'a>) -> Option<(Member, &'a [u8])> {
    Some((take_member(input)?, input.nonempty()?))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(value) ==> old(input)@ == digest_option_bytes(value) + final(input)@,
))]
pub(super) fn take_optional_digest(input: &mut Body<'_>) -> Option<Option<Digest>> {
    match input.u8()? {
        0 => Some(None),
        1 => Some(Some(input.array()?)),
        _ => None,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + digest_option_bytes(key)))]
pub(super) fn put_optional_digest(out: &mut Vec<u8>, key: Option<Digest>) {
    match key {
        None => put_u8(out, 0),
        Some(key) => {
            put_u8(out, 1);
            append(out, &key);
        }
    }
}

#[cfg(verus_keep_ghost)]
verus! {
pub(super) open spec fn digest_option_bytes(key: Option<Digest>) -> Seq<u8> {
    match key {
        None => seq![0u8],
        Some(key) => seq![1u8] + key@,
    }
}
}

pub(super) struct LinkHeader {
    pub stream: StreamId,
    pub index: LinkIndex,
    pub previous: Digest,
    pub epoch: u64,
    pub at: Lsn,
}

#[cfg(verus_keep_ghost)]
verus! {
impl LinkHeader {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        be_u128_bytes(self.stream.0)
            + be_u64_bytes(self.index.0) + self.previous@
            + be_u64_bytes(self.epoch)
            + be_u64_bytes(self.at.0)
    }
}
}

impl LinkHeader {
    #[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + self.bytes()))]
    pub(super) fn put(&self, out: &mut Vec<u8>) {
        put_u128(out, self.stream.0);
        put_u64(out, self.index.0);
        append(out, &self.previous);
        put_u64(out, self.epoch);
        put_u64(out, self.at.0);
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (old(input)@.len() >= 72),
        out matches Some(value) ==> old(input)@ == value.bytes() + final(input)@,
))]
pub(super) fn take_link_header(input: &mut Body<'_>) -> Option<LinkHeader> {
    Some(LinkHeader {
        stream: StreamId(input.u128()?),
        index: LinkIndex(input.u64()?),
        previous: input.array()?,
        epoch: input.u64()?,
        at: Lsn(input.u64()?),
    })
}

/// A stream config as its fixed-width fields: share key, read fanout.
#[derive(Clone, Copy)]
pub(super) struct ConfigBody {
    pub share: u128,
    pub read_fanout: u16,
}

#[cfg(verus_keep_ghost)]
verus! {
pub(super) open spec fn config_bytes(config: ConfigBody) -> Seq<u8> {
    be_u128_bytes(config.share) + be_u16_bytes(config.read_fanout)
}

pub(super) open spec fn node_option_bytes(node: Option<u128>) -> Seq<u8> {
    match node {
        None => seq![0u8],
        Some(node) => seq![1u8] + be_u128_bytes(node),
    }
}
}

#[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + config_bytes(value)))]
pub(super) fn put_config(out: &mut Vec<u8>, value: ConfigBody) {
    put_u128(out, value.share);
    put_u16(out, value.read_fanout);
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (old(input)@.len() >= 18),
        out matches Some(value) ==> old(input)@ == config_bytes(value) + final(input)@,
))]
pub(super) fn take_config(input: &mut Body<'_>) -> Option<ConfigBody> {
    Some(ConfigBody {
        share: input.u128()?,
        read_fanout: input.u16()?,
    })
}

#[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + node_option_bytes(node)))]
fn put_optional_node(out: &mut Vec<u8>, node: Option<u128>) {
    match node {
        None => put_u8(out, 0),
        Some(node) => {
            put_u8(out, 1);
            put_u128(out, node);
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(value) ==> old(input)@ == node_option_bytes(value) + final(input)@,
))]
fn take_optional_node(input: &mut Body<'_>) -> Option<Option<u128>> {
    match input.u8()? {
        0 => Some(None),
        1 => Some(Some(input.u128()?)),
        _ => None,
    }
}

/// A history link's kind-specific body (`docs/endgame/IMPLEMENTATION.md`
/// §2.3, extended by SPEC P1 and CONTRACT §10).
pub(super) enum LinkBody<'a> {
    /// Kind 1: proposal, tenure (0 Writer, 1 Custody).
    Seal(u128, Tenure),
    /// Kind 2: the successor's canonical segment-genesis bytes.
    Extend(&'a [u8]),
    /// Kind 3: `dispose` (0 or 1).
    End(bool),
    /// Kind 4: the addressee's node id, if any.
    Release(Option<u128>),
    /// Kind 5: the new config.
    Config(ConfigBody),
}

#[cfg(verus_keep_ghost)]
verus! {
impl LinkBody<'_> {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        match self {
            Self::Seal(proposal, tenure) => seq![1u8] + be_u128_bytes(proposal)
                + seq![match tenure { Tenure::Writer => 0u8, Tenure::Custody => 1u8 }],
            Self::Extend(next) => seq![2u8] + be_u32_bytes(next@.len() as u32) + next@,
            Self::End(dispose) => seq![3u8, if dispose { 1u8 } else { 0u8 }],
            Self::Release(to) => seq![4u8] + node_option_bytes(to),
            Self::Config(config) => seq![5u8] + config_bytes(config),
        }
    }
}
}

impl<'a> LinkBody<'a> {
    #[cfg_attr(verus_keep_ghost, verus_spec(ok =>
        ensures ok ==> final(out)@ == old(out)@ + self.bytes(),
    ))]
    pub(super) fn put(&self, out: &mut Vec<u8>) -> bool {
        match self {
            Self::Seal(proposal, tenure) => {
                put_u8(out, 1);
                put_u128(out, *proposal);
                put_u8(
                    out,
                    match tenure {
                        Tenure::Writer => 0,
                        Tenure::Custody => 1,
                    },
                );
            }
            Self::Extend(next) => {
                put_u8(out, 2);
                if !put_long(out, next) {
                    return false;
                }
            }
            Self::End(dispose) => {
                put_u8(out, 3);
                put_u8(out, u8::from(*dispose));
            }
            Self::Release(to) => {
                put_u8(out, 4);
                put_optional_node(out, *to);
            }
            Self::Config(config) => {
                put_u8(out, 5);
                put_config(out, *config);
            }
        }
        true
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(value) ==> old(input)@ == value.bytes() + final(input)@,
))]
pub(super) fn take_link_body<'a>(input: &mut Body<'a>) -> Option<LinkBody<'a>> {
    match input.u8()? {
        1 => {
            let proposal = input.u128()?;
            let tenure = match input.u8()? {
                0 => Tenure::Writer,
                1 => Tenure::Custody,
                _ => return None,
            };
            Some(LinkBody::Seal(proposal, tenure))
        }
        2 => Some(LinkBody::Extend(input.long()?)),
        3 => match input.u8()? {
            0 => Some(LinkBody::End(false)),
            1 => Some(LinkBody::End(true)),
            _ => None,
        },
        4 => Some(LinkBody::Release(take_optional_node(input)?)),
        5 => Some(LinkBody::Config(take_config(input)?)),
        _ => None,
    }
}

/// The fixed-width head of a segment genesis.
pub(super) struct GenesisHeader {
    pub journal: JournalId,
    pub nonce: u128,
    pub roster_at: Lsn,
    pub params: Params,
    pub base: Lsn,
}

#[cfg(verus_keep_ghost)]
verus! {
impl GenesisHeader {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        be_u128_bytes(self.journal.0)
            + be_u128_bytes(self.nonce)
            + be_u64_bytes(self.roster_at.0) + params_bytes(self.params)
            + be_u64_bytes(self.base.0)
    }
}
}

impl GenesisHeader {
    #[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + self.bytes()))]
    pub(super) fn put(&self, out: &mut Vec<u8>) {
        put_u128(out, self.journal.0);
        put_u128(out, self.nonce);
        put_u64(out, self.roster_at.0);
        put_params(out, self.params);
        put_u64(out, self.base.0);
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (old(input)@.len() >= 73),
        out matches Some(value) ==> old(input)@ == value.bytes() + final(input)@,
))]
pub(super) fn take_genesis_header(input: &mut Body<'_>) -> Option<GenesisHeader> {
    Some(GenesisHeader {
        journal: JournalId(input.u128()?),
        nonce: input.u128()?,
        roster_at: Lsn(input.u64()?),
        params: take_params(input)?,
        base: Lsn(input.u64()?),
    })
}

/// A scope as its cell and pool name bytes.
#[derive(Clone, Copy)]
pub(super) struct ScopeBody<'a> {
    pub cell: &'a [u8],
    pub pool: &'a [u8],
}

#[cfg(verus_keep_ghost)]
verus! {
impl ScopeBody<'_> {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        zone_bytes(self.cell@) + zone_bytes(self.pool@)
    }
}
}

impl ScopeBody<'_> {
    #[cfg_attr(verus_keep_ghost, verus_spec(ok =>
        ensures ok == (0 < self.cell@.len() <= u8::MAX && 0 < self.pool@.len() <= u8::MAX),
            ok ==> final(out)@ == old(out)@ + self.bytes(),
    ))]
    pub(super) fn put(&self, out: &mut Vec<u8>) -> bool {
        if self.cell.is_empty()
            || self.cell.len() > usize::from(u8::MAX)
            || self.pool.is_empty()
            || self.pool.len() > usize::from(u8::MAX)
        {
            return false;
        }
        put_nonempty(out, self.cell) && put_nonempty(out, self.pool)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(value) ==> old(input)@ == value.bytes() + final(input)@,
))]
pub(super) fn take_scope<'a>(input: &mut Body<'a>) -> Option<ScopeBody<'a>> {
    Some(ScopeBody {
        cell: input.nonempty()?,
        pool: input.nonempty()?,
    })
}

/// The predecessor binding of a later segment.
pub(super) struct PrevBody<'a> {
    pub log: StreamId,
    pub stream: StreamId,
    pub base: Lsn,
    pub epoch_floor: u64,
    pub masking_base: Lsn,
    pub ensemble: Vec<RosterEntryBody<'a>>,
    pub writer_scope: ScopeBody<'a>,
}

/// A fork basis as its fixed-width fields (SPEC §5.7): parent log id,
/// parent position, parent top-page digest.
#[derive(Clone, Copy)]
pub(super) struct ForkBody {
    pub parent: StreamId,
    pub at: Lsn,
    pub image: Digest,
    pub cap: Option<i64>,
}

/// u8 0, or 1 then parent u128, at u64, image 32 bytes, then the cap (u8 0,
/// or 1 then i64 big-endian): the same field as the root genesis
/// (`journal_contract::put_fork`).
fn put_optional_fork(out: &mut Vec<u8>, fork: Option<ForkBody>) {
    match fork {
        None => put_u8(out, 0),
        Some(fork) => {
            put_u8(out, 1);
            put_u128(out, fork.parent.0);
            put_u64(out, fork.at.0);
            append(out, &fork.image);
            match fork.cap {
                None => put_u8(out, 0),
                Some(cap) => {
                    put_u8(out, 1);
                    put_u64(out, cap as u64);
                }
            }
        }
    }
}

fn take_optional_fork(input: &mut Body<'_>) -> Option<Option<ForkBody>> {
    match input.u8()? {
        0 => Some(None),
        1 => Some(Some(ForkBody {
            parent: StreamId(input.u128()?),
            at: Lsn(input.u64()?),
            image: input.array()?,
            cap: match input.u8()? {
                0 => None,
                1 => Some(input.u64()? as i64),
                _ => return None,
            },
        })),
        _ => None,
    }
}

/// A segment genesis (`docs/endgame/IMPLEMENTATION.md` §2.2).
pub(super) struct GenesisBody<'a> {
    pub header: GenesisHeader,
    pub members: Vec<RosterEntryBody<'a>>,
    pub prev: Option<PrevBody<'a>>,
    pub writer_scope: ScopeBody<'a>,
    pub reader_scope: ScopeBody<'a>,
    /// 0 `Quorum`, 1 `Archived`.
    pub durability: u8,
    /// The config in force at the segment's start.
    pub config: ConfigBody,
    /// The log's fork basis, carried unchanged by every segment.
    pub fork: Option<ForkBody>,
}

/// Writes the genesis body. Fails if `members` is not `n` long, a zone or
/// scope name is empty or longer than 255 bytes, the predecessor ensemble
/// has more than 255 members, the durability is unknown, `base` differs
/// from `prev.base` (or from 0 for a first segment), or `prev.masking_base`
/// lies above `base`.
pub(super) fn put_genesis_body(out: &mut Vec<u8>, genesis: &GenesisBody<'_>) -> bool {
    let header = &genesis.header;
    let base_matches = match &genesis.prev {
        Some(prev) => prev.base == header.base && prev.masking_base <= prev.base,
        None => header.base.0 == 0,
    };
    if genesis.members.len() != usize::from(header.params.n)
        || !base_matches
        || genesis.durability > 1
    {
        return false;
    }
    header.put(out);
    if !put_slots(out, &genesis.members, false) {
        return false;
    }
    match &genesis.prev {
        None => put_u8(out, 0),
        Some(prev) => {
            let Ok(count) = u8::try_from(prev.ensemble.len()) else {
                return false;
            };
            put_u8(out, 1);
            put_u128(out, prev.log.0);
            put_u128(out, prev.stream.0);
            put_u64(out, prev.base.0);
            put_u64(out, prev.epoch_floor);
            put_u64(out, prev.masking_base.0);
            put_u8(out, count);
            if !put_slots(out, &prev.ensemble, false) || !prev.writer_scope.put(out) {
                return false;
            }
        }
    }
    if !genesis.writer_scope.put(out) || !genesis.reader_scope.put(out) {
        return false;
    }
    put_u8(out, genesis.durability);
    put_config(out, genesis.config);
    put_optional_fork(out, genesis.fork);
    true
}

/// Reads a genesis body written by [`put_genesis_body`]; the caller checks
/// that the input is finished.
pub(super) fn take_genesis_body<'a>(input: &mut Body<'a>) -> Option<GenesisBody<'a>> {
    let header = take_genesis_header(input)?;
    let members = take_slots(input, header.params.n, false)?;
    let prev = match input.u8()? {
        0 => None,
        1 => {
            let log = StreamId(input.u128()?);
            let stream = StreamId(input.u128()?);
            let base = Lsn(input.u64()?);
            let epoch_floor = input.u64()?;
            let masking_base = Lsn(input.u64()?);
            if masking_base > base {
                return None;
            }
            let count = input.u8()?;
            let ensemble = take_slots(input, count, false)?;
            let writer_scope = take_scope(input)?;
            Some(PrevBody {
                log,
                stream,
                base,
                epoch_floor,
                masking_base,
                ensemble,
                writer_scope,
            })
        }
        _ => return None,
    };
    let writer_scope = take_scope(input)?;
    let reader_scope = take_scope(input)?;
    let durability = input.u8()?;
    if durability > 1 {
        return None;
    }
    let config = take_config(input)?;
    let fork = take_optional_fork(input)?;
    Some(GenesisBody {
        header,
        members,
        prev,
        writer_scope,
        reader_scope,
        durability,
        config,
        fork,
    })
}

pub(super) struct RosterEntryBody<'a> {
    pub member: Member,
    pub zone: &'a [u8],
    pub attestation: Option<Digest>,
}

pub(super) enum RosterRecordBody<'a> {
    Enroll(RosterEntryBody<'a>),
    Retire(KeeperId),
    Rotate(RosterEntryBody<'a>),
    /// The whole active roster restated, in keeper order (roster class,
    /// SPEC §5.10): the first record of a journal-log segment.
    Snapshot(Vec<RosterEntryBody<'a>>),
}

#[cfg(verus_keep_ghost)]
verus! {
impl RosterEntryBody<'_> {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        member_bytes(self.member) + zone_bytes(self.zone@) + digest_option_bytes(self.attestation)
    }
}

impl RosterRecordBody<'_> {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        match self {
            Self::Enroll(entry) => seq![1u8] + entry.bytes(),
            Self::Retire(keeper) => seq![2u8] + be_u128_bytes(keeper.0),
            Self::Rotate(entry) => seq![3u8] + entry.bytes(),
            Self::Snapshot(entries) => seq![4u8] + be_u16_bytes(entries.len() as u16)
                + roster_entries_bytes(entries@),
        }
    }
}

pub(super) open spec fn roster_entries_bytes(entries: Seq<RosterEntryBody<'_>>) -> Seq<u8>
    decreases entries.len(),
{
    if entries.len() == 0 {
        Seq::empty()
    } else {
        entries[0].bytes() + roster_entries_bytes(entries.drop_first())
    }
}
}

impl RosterEntryBody<'_> {
    #[cfg_attr(verus_keep_ghost, verus_spec(ok =>
        ensures ok == (0 < self.zone@.len() <= u8::MAX),
            ok ==> final(out)@ == old(out)@ + self.bytes(),
    ))]
    pub(super) fn put(&self, out: &mut Vec<u8>) -> bool {
        if !put_member_zone(out, self.member, self.zone) {
            return false;
        }
        put_optional_digest(out, self.attestation);
        true
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(value) ==> old(input)@ == value.bytes() + final(input)@,
))]
pub(super) fn take_roster_entry<'a>(input: &mut Body<'a>) -> Option<RosterEntryBody<'a>> {
    let (member, zone) = take_member_zone(input)?;
    Some(RosterEntryBody {
        member,
        zone,
        attestation: take_optional_digest(input)?,
    })
}

impl RosterRecordBody<'_> {
    #[cfg_attr(verus_keep_ghost, verus_spec(ok =>
        ensures ok ==> final(out)@ == old(out)@ + self.bytes(),
    ))]
    pub(super) fn put(&self, out: &mut Vec<u8>) -> bool {
        match self {
            Self::Enroll(entry) => {
                put_u8(out, 1);
                entry.put(out)
            }
            Self::Retire(keeper) => {
                put_u8(out, 2);
                put_u128(out, keeper.0);
                true
            }
            Self::Rotate(entry) => {
                put_u8(out, 3);
                entry.put(out)
            }
            Self::Snapshot(entries) => {
                let Ok(count) = u16::try_from(entries.len()) else {
                    return false;
                };
                put_u8(out, 4);
                put_u16(out, count);
                entries.iter().all(|entry| entry.put(out))
            }
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(value) ==> old(input)@ == value.bytes() + final(input)@,
))]
pub(super) fn take_roster_record<'a>(input: &mut Body<'a>) -> Option<RosterRecordBody<'a>> {
    match input.u8()? {
        1 => Some(RosterRecordBody::Enroll(take_roster_entry(input)?)),
        2 => Some(RosterRecordBody::Retire(KeeperId(input.u128()?))),
        3 => Some(RosterRecordBody::Rotate(take_roster_entry(input)?)),
        4 => {
            let count = input.u16()?;
            let mut entries = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                entries.push(take_roster_entry(input)?);
            }
            Some(RosterRecordBody::Snapshot(entries))
        }
        _ => None,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(
    ensures final(out)@ == old(out)@ + be_u128_bytes(journal.0) + params_bytes(params),
))]
pub(super) fn put_anchor_header(out: &mut Vec<u8>, journal: JournalId, params: Params) {
    put_u128(out, journal.0);
    put_params(out, params);
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (old(input)@.len() >= 41),
        out matches Some((journal, params)) ==> old(input)@ ==
            be_u128_bytes(journal.0) + params_bytes(params) + final(input)@,
))]
pub(super) fn take_anchor_header(input: &mut Body<'_>) -> Option<(JournalId, Params)> {
    Some((JournalId(input.u128()?), take_params(input)?))
}

#[cfg(verus_keep_ghost)]
verus! {

pub(super) open spec fn slots_bytes(entries: Seq<RosterEntryBody<'_>>, attested: bool) -> Seq<u8>
    decreases entries.len(),
{
    if entries.len() == 0 { Seq::empty() } else {
        let entry = entries.last();
        slots_bytes(entries.drop_last(), attested) + if attested { entry.bytes() } else {
            member_bytes(entry.member) + zone_bytes(entry.zone@)
        }
    }
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + slots_bytes(entries@, attested),
))]
fn put_slots(out: &mut Vec<u8>, entries: &[RosterEntryBody<'_>], attested: bool) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= entries.len(),
            out@ == old(out)@ + slots_bytes(entries@.take(i as int), attested),
        decreases entries.len() - i,
    ))]
    while i < entries.len() {
        let entry = &entries[i];
        let ok = if attested {
            entry.put(out)
        } else {
            put_member_zone(out, entry.member, entry.zone)
        };
        if !ok {
            return false;
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(entries@.take(i as int + 1).drop_last() =~= entries@.take(i as int));
            assert(entries@.take(i as int + 1).last() == entries@[i as int]);
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(entries@.take(i as int) =~= entries@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(entries) ==> entries@.len() == count
        && old(input)@ == slots_bytes(entries@, attested) + final(input)@,
))]
fn take_slots<'a>(
    input: &mut Body<'a>,
    count: u8,
    attested: bool,
) -> Option<Vec<RosterEntryBody<'a>>> {
    let mut entries = Vec::new();
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i == entries@.len(), i <= count,
            old(input)@ == slots_bytes(entries@, attested) + input@,
        decreases count - i,
    ))]
    while i < count {
        #[cfg(verus_keep_ghost)]
        let before = verus_exec_expr!(Ghost(entries@));
        let entry = if attested {
            take_roster_entry(input)?
        } else {
            let (member, zone) = take_member_zone(input)?;
            RosterEntryBody {
                member,
                zone,
                attestation: None,
            }
        };
        entries.push(entry);
        #[cfg(verus_keep_ghost)]
        proof! { assert(entries@.drop_last() =~= before@); }
        i += 1;
    }
    Some(entries)
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> initial@.len() == params.n && final(out)@ == old(out)@ + be_u128_bytes(journal.0)
        + params_bytes(params) + scope.bytes() + slots_bytes(initial@, true),
))]
pub(super) fn put_anchor_body(
    out: &mut Vec<u8>,
    journal: JournalId,
    params: Params,
    scope: ScopeBody<'_>,
    initial: &[RosterEntryBody<'_>],
) -> bool {
    if initial.len() != usize::from(params.n) {
        return false;
    }
    put_anchor_header(out, journal, params);
    scope.put(out) && put_slots(out, initial, true)
}

/// The anchor body: journal, parameters, the journal stream's scope, and
/// the initial roster.
pub(super) type AnchorBody<'a> = (JournalId, Params, ScopeBody<'a>, Vec<RosterEntryBody<'a>>);

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some((journal, params, scope, initial)) ==> initial@.len() == params.n
        && old(input)@ == be_u128_bytes(journal.0) + params_bytes(params) + scope.bytes()
             + slots_bytes(initial@, true) + final(input)@,
))]
pub(super) fn take_anchor_body<'a>(input: &mut Body<'a>) -> Option<AnchorBody<'a>> {
    let (journal, params) = take_anchor_header(input)?;
    let scope = take_scope(input)?;
    let initial = take_slots(input, params.n, true)?;
    Some((journal, params, scope, initial))
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + header.bytes() + link.bytes(),
))]
pub(super) fn put_link_body(out: &mut Vec<u8>, header: &LinkHeader, link: &LinkBody<'_>) -> bool {
    header.put(out);
    link.put(out)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some((header, link)) ==> old(input)@ == header.bytes() + link.bytes() + final(input)@,
))]
pub(super) fn take_link<'a>(input: &mut Body<'a>) -> Option<(LinkHeader, LinkBody<'a>)> {
    Some((take_link_header(input)?, take_link_body(input)?))
}
