//! Body layouts for authority values. Zone bytes are checked for UTF-8 by
//! the callers that construct String zones.

#[cfg(verus_keep_ghost)]
use super::body::{be_u32_bytes, be_u64_bytes, be_u128_bytes};
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use crate::kernel::{Member, Params, Tenure};
use crate::{Digest, JournalId, KeeperId, LinkIndex, Lsn, StreamId};

use super::body::{Body, append, put_nonempty, put_u8, put_u32, put_u64, put_u128};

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

pub(super) enum LinkBody<'a> {
    Seal(u128, Tenure),
    Reconfigure(u8, Member, &'a [u8], Lsn),
    End,
}

#[cfg(verus_keep_ghost)]
verus! {
impl LinkBody<'_> {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        match self {
            Self::Seal(proposal, tenure) => seq![1u8] + be_u128_bytes(proposal)
                + seq![match tenure { Tenure::Writer => 0u8, Tenure::Custody => 1u8 }],
            Self::Reconfigure(slot, member, zone, at) => seq![2u8, slot]
                + member_bytes(member) + zone_bytes(zone@) + be_u64_bytes(at.0),
            Self::End => seq![3u8],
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
            Self::Reconfigure(slot, member, zone, at) => {
                put_u8(out, 2);
                put_u8(out, *slot);
                if !put_member_zone(out, *member, zone) {
                    return false;
                }
                put_u64(out, at.0);
            }
            Self::End => put_u8(out, 3),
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
        2 => {
            let slot = input.u8()?;
            let (member, zone) = take_member_zone(input)?;
            Some(LinkBody::Reconfigure(slot, member, zone, Lsn(input.u64()?)))
        }
        3 => Some(LinkBody::End),
        _ => None,
    }
}

pub(super) struct GenesisHeader {
    pub journal: JournalId,
    pub creator: Digest,
    pub nonce: u128,
    pub roster_at: Lsn,
    pub params: Params,
}

#[cfg(verus_keep_ghost)]
verus! {
impl GenesisHeader {
    pub(super) open spec fn bytes(self) -> Seq<u8> {
        be_u128_bytes(self.journal.0) + self.creator@
            + be_u128_bytes(self.nonce)
            + be_u64_bytes(self.roster_at.0) + params_bytes(self.params)
    }
}
}

impl GenesisHeader {
    #[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + self.bytes()))]
    pub(super) fn put(&self, out: &mut Vec<u8>) {
        put_u128(out, self.journal.0);
        append(out, &self.creator);
        put_u128(out, self.nonce);
        put_u64(out, self.roster_at.0);
        put_params(out, self.params);
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (old(input)@.len() >= 97),
        out matches Some(value) ==> old(input)@ == value.bytes() + final(input)@,
))]
pub(super) fn take_genesis_header(input: &mut Body<'_>) -> Option<GenesisHeader> {
    Some(GenesisHeader {
        journal: JournalId(input.u128()?),
        creator: input.array()?,
        nonce: input.u128()?,
        roster_at: Lsn(input.u64()?),
        params: take_params(input)?,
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
        }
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
    ensures ok ==> members@.len() == header.params.n
        && final(out)@ == old(out)@ + header.bytes() + slots_bytes(members@, false),
))]
pub(super) fn put_genesis_body(
    out: &mut Vec<u8>,
    header: &GenesisHeader,
    members: &[RosterEntryBody<'_>],
) -> bool {
    if members.len() != usize::from(header.params.n) {
        return false;
    }
    header.put(out);
    put_slots(out, members, false)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some((header, members)) ==> members@.len() == header.params.n
        && old(input)@ == header.bytes() + slots_bytes(members@, false) + final(input)@,
))]
pub(super) fn take_genesis_body<'a>(
    input: &mut Body<'a>,
) -> Option<(GenesisHeader, Vec<RosterEntryBody<'a>>)> {
    let header = take_genesis_header(input)?;
    let members = take_slots(input, header.params.n, false)?;
    Some((header, members))
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> initial@.len() == params.n && final(out)@ == old(out)@ + be_u128_bytes(journal.0)
        + params_bytes(params) + slots_bytes(initial@, true),
))]
pub(super) fn put_anchor_body(
    out: &mut Vec<u8>,
    journal: JournalId,
    params: Params,
    initial: &[RosterEntryBody<'_>],
) -> bool {
    if initial.len() != usize::from(params.n) {
        return false;
    }
    put_anchor_header(out, journal, params);
    put_slots(out, initial, true)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some((journal, params, initial)) ==> initial@.len() == params.n
        && old(input)@ == be_u128_bytes(journal.0) + params_bytes(params)
             + slots_bytes(initial@, true) + final(input)@,
))]
pub(super) fn take_anchor_body<'a>(
    input: &mut Body<'a>,
) -> Option<(JournalId, Params, Vec<RosterEntryBody<'a>>)> {
    let (journal, params) = take_anchor_header(input)?;
    let initial = take_slots(input, params.n, true)?;
    Some((journal, params, initial))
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
