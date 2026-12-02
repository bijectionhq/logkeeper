//! Body layouts of proof envelopes. Nested, length-delimited objects are
//! decoded by their own codecs after their containing body is read.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use crate::{Digest, KeeperId, Lsn, Share};

use super::body::{Body, append, put_long, put_u8, put_u32, put_u64, put_u128};
use super::framing::strip_tag;
use super::messages::{Leaf, decode_leaf};
use super::paths::{put_path, take_path};

#[cfg(verus_keep_ghost)]
use super::body::{be_u32_bytes, be_u64_bytes, be_u128_bytes};
#[cfg(verus_keep_ghost)]
use super::paths::path_bytes;

#[cfg(verus_keep_ghost)]
verus! {

pub(super) open spec fn blob(bytes: Seq<u8>) -> Seq<u8> {
    be_u32_bytes(bytes.len() as u32) + bytes
}

pub(super) open spec fn path_bytes_with_count(path: Seq<Digest>) -> Seq<u8> {
    seq![path.len() as u8] + path_bytes(path)
}

pub(super) open spec fn share_bytes(share: Share) -> Seq<u8> {
    be_u128_bytes(share.keeper.0) + be_u32_bytes(share.round_size) + be_u32_bytes(share.index)
        + path_bytes_with_count(share.path@) + share.signature@
}

pub(super) open spec fn share_bytes_list(shares: Seq<Share>) -> Seq<u8>
    decreases shares.len(),
{
    if shares.len() == 0 { Seq::empty() }
    else { share_bytes_list(shares.drop_last()) + share_bytes(shares.last()) }
}

pub(super) open spec fn shares_body(shares: Seq<Share>) -> Seq<u8> {
    seq![shares.len() as u8] + share_bytes_list(shares)
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + share_bytes(*share),
))]
fn put_share(out: &mut Vec<u8>, share: &Share, max_path: usize) -> bool {
    put_u128(out, share.keeper.0);
    put_u32(out, share.round_size);
    put_u32(out, share.index);
    if !put_path(out, &share.path, max_path) {
        return false;
    }
    append(out, &share.signature);
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(share) ==> old(input)@ == share_bytes(share) + final(input)@,
))]
fn take_share(input: &mut Body<'_>, max_path: usize) -> Option<Share> {
    Some(Share {
        keeper: KeeperId(input.u128()?),
        round_size: input.u32()?,
        index: input.u32()?,
        path: take_path(input, max_path)?,
        signature: input.array()?,
    })
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> shares@.len() <= u8::MAX
        && final(out)@ == old(out)@ + shares_body(shares@),
))]
fn put_shares(out: &mut Vec<u8>, shares: &[Share], max_path: usize) -> bool {
    if shares.len() > u8::MAX as usize {
        return false;
    }
    put_u8(out, shares.len() as u8);
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= shares.len(), shares.len() <= u8::MAX,
            out@ == old(out)@ + seq![shares@.len() as u8] + share_bytes_list(shares@.take(i as int)),
        decreases shares.len() - i,
    ))]
    while i < shares.len() {
        if !put_share(out, &shares[i], max_path) {
            return false;
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(shares@.take(i as int + 1).drop_last() =~= shares@.take(i as int));
            assert(shares@.take(i as int + 1).last() == shares@[i as int]);
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(shares@.take(i as int) =~= shares@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(shares) ==> shares@.len() <= u8::MAX
        && old(input)@ == shares_body(shares@) + final(input)@,
))]
fn take_shares(input: &mut Body<'_>, max_path: usize) -> Option<Vec<Share>> {
    let count = input.u8()?;
    let mut shares = Vec::new();
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= count, i == shares@.len(),
            old(input)@ == seq![count] + share_bytes_list(shares@) + input@,
        decreases count - i,
    ))]
    while i < count {
        #[cfg(verus_keep_ghost)]
        let before = verus_exec_expr!(Ghost(shares@));
        shares.push(take_share(input, max_path)?);
        #[cfg(verus_keep_ghost)]
        proof! { assert(shares@.drop_last() =~= before@); }
        i += 1;
    }
    Some(shares)
}

pub(super) struct CertificateBody<'a> {
    pub statement: &'a [u8],
    pub shares: Vec<Share>,
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + blob(statement@) + shares_body(shares@),
))]
pub(super) fn put_certificate(
    out: &mut Vec<u8>,
    statement: &[u8],
    shares: &[Share],
    max_path: usize,
) -> bool {
    put_long(out, statement) && put_shares(out, shares, max_path)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(cert) ==> old(input)@ == blob(cert.statement@) + shares_body(cert.shares@) + final(input)@,
))]
pub(super) fn take_certificate<'a>(
    input: &mut Body<'a>,
    max_path: usize,
) -> Option<CertificateBody<'a>> {
    Some(CertificateBody {
        statement: input.long()?,
        shares: take_shares(input, max_path)?,
    })
}

pub(super) struct CertifiedLinkBody<'a> {
    pub link: &'a [u8],
    pub root: Digest,
    pub shares: Vec<Share>,
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + blob(link@) + root@ + shares_body(shares@),
))]
pub(super) fn put_certified_link(
    out: &mut Vec<u8>,
    link: &[u8],
    root: &Digest,
    shares: &[Share],
    max_path: usize,
) -> bool {
    if !put_long(out, link) {
        return false;
    }
    append(out, root);
    put_shares(out, shares, max_path)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(entry) ==> old(input)@ == blob(entry.link@) + entry.root@ + shares_body(entry.shares@) + final(input)@,
))]
pub(super) fn take_certified_link<'a>(
    input: &mut Body<'a>,
    max_path: usize,
) -> Option<CertifiedLinkBody<'a>> {
    Some(CertifiedLinkBody {
        link: input.long()?,
        root: input.array()?,
        shares: take_shares(input, max_path)?,
    })
}

pub(super) struct CutBody<'a> {
    pub head: CertificateBody<'a>,
    pub end: Lsn,
    pub root: Digest,
    pub path: Vec<Digest>,
}

pub(super) struct CutFields<'a> {
    pub statement: Vec<u8>,
    pub shares: &'a [Share],
    pub end: Lsn,
    pub root: &'a Digest,
    pub path: &'a [Digest],
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + blob(fields.statement@) + shares_body(fields.shares@)
        + be_u64_bytes(fields.end.0) + fields.root@ + path_bytes_with_count(fields.path@),
))]
pub(super) fn put_certified_cut(out: &mut Vec<u8>, fields: CutFields<'_>, max_path: usize) -> bool {
    if !put_certificate(out, &fields.statement, fields.shares, max_path) {
        return false;
    }
    put_u64(out, fields.end.0);
    append(out, fields.root);
    put_path(out, fields.path, max_path)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(cut) ==> old(input)@ == blob(cut.head.statement@) + shares_body(cut.head.shares@)
        + be_u64_bytes(cut.end.0) + cut.root@ + path_bytes_with_count(cut.path@) + final(input)@,
))]
pub(super) fn take_certified_cut<'a>(input: &mut Body<'a>, max_path: usize) -> Option<CutBody<'a>> {
    Some(CutBody {
        head: take_certificate(input, max_path)?,
        end: Lsn(input.u64()?),
        root: input.array()?,
        path: take_path(input, max_path)?,
    })
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + blob(authority@) + blob(fields.statement@)
        + shares_body(fields.shares@) + be_u64_bytes(fields.end.0) + fields.root@ + path_bytes_with_count(fields.path@),
))]
pub(super) fn put_cut(
    out: &mut Vec<u8>,
    authority: &[u8],
    fields: CutFields<'_>,
    max_path: usize,
) -> bool {
    put_long(out, authority) && put_certified_cut(out, fields, max_path)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some((authority, cut)) ==> old(input)@ == blob(authority@) + blob(cut.head.statement@)
        + shares_body(cut.head.shares@) + be_u64_bytes(cut.end.0) + cut.root@ + path_bytes_with_count(cut.path@) + final(input)@,
))]
pub(super) fn take_cut<'a>(
    input: &mut Body<'a>,
    max_path: usize,
) -> Option<(&'a [u8], CutBody<'a>)> {
    Some((input.long()?, take_certified_cut(input, max_path)?))
}

pub(super) struct InclusionBody<'a> {
    pub cut: &'a [u8],
    pub at: Lsn,
    pub leaf: &'a [u8],
    pub path: Vec<Digest>,
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + blob(cut@) + be_u64_bytes(at.0) + blob(leaf@) + path_bytes_with_count(path@),
))]
pub(super) fn put_inclusion(
    out: &mut Vec<u8>,
    cut: &[u8],
    at: Lsn,
    leaf: &[u8],
    path: &[Digest],
    max_path: usize,
) -> bool {
    if !put_long(out, cut) {
        return false;
    }
    put_u64(out, at.0);
    put_long(out, leaf) && put_path(out, path, max_path)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(proof) ==> old(input)@ == blob(proof.cut@) + be_u64_bytes(proof.at.0)
        + blob(proof.leaf@) + path_bytes_with_count(proof.path@) + final(input)@,
))]
pub(super) fn take_inclusion<'a>(
    input: &mut Body<'a>,
    max_path: usize,
) -> Option<InclusionBody<'a>> {
    Some(InclusionBody {
        cut: input.long()?,
        at: Lsn(input.u64()?),
        leaf: input.long()?,
        path: take_path(input, max_path)?,
    })
}

#[cfg(verus_keep_ghost)]
verus! {

pub(super) open spec fn blobs(items: Seq<&[u8]>) -> Seq<u8>
    decreases items.len(),
{
    if items.len() == 0 { Seq::empty() } else {
        blobs(items.drop_last()) + blob(items.last()@)
    }
}

pub(super) open spec fn prefixed_blobs(items: Seq<&[u8]>) -> Seq<u8> {
    be_u32_bytes(items.len() as u32) + blobs(items)
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + prefixed_blobs(items@),
))]
fn put_blobs(out: &mut Vec<u8>, items: &[&[u8]]) -> bool {
    if items.len() > u32::MAX as usize {
        return false;
    }
    put_u32(out, items.len() as u32);
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= items.len(), items.len() <= u32::MAX,
            out@ == old(out)@ + be_u32_bytes(items@.len() as u32) + blobs(items@.take(i as int)),
        decreases items.len() - i,
    ))]
    while i < items.len() {
        if !put_long(out, items[i]) {
            return false;
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(items@.take(i as int + 1).drop_last() =~= items@.take(i as int));
            assert(items@.take(i as int + 1).last() == items@[i as int]);
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(items@.take(i as int) =~= items@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(items) ==> old(input)@ == prefixed_blobs(items@) + final(input)@,
))]
fn take_blobs<'a>(input: &mut Body<'a>) -> Option<Vec<&'a [u8]>> {
    let count = input.u32()?;
    let mut items = Vec::new();
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= count, i == items@.len(),
            old(input)@ == be_u32_bytes(count) + blobs(items@) + input@,
        decreases count - i,
    ))]
    while i < count {
        #[cfg(verus_keep_ghost)]
        let before = verus_exec_expr!(Ghost(items@));
        items.push(input.long()?);
        #[cfg(verus_keep_ghost)]
        proof! { assert(items@.drop_last() =~= before@); }
        i += 1;
    }
    Some(items)
}

#[cfg(verus_keep_ghost)]
verus! {

pub(super) open spec fn leaf_bytes_list(leaves: Seq<Leaf>, tag: Seq<u8>) -> Seq<u8>
    decreases leaves.len(),
{
    if leaves.len() == 0 { Seq::empty() } else {
        leaf_bytes_list(leaves.drop_last(), tag) + blob(tag + leaves.last().payload_sha256@)
    }
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + blob(cut@) + be_u32_bytes(leaves@.len() as u32)
        + leaf_bytes_list(leaves@, leaf_tag@),
))]
pub(super) fn put_archive(out: &mut Vec<u8>, cut: &[u8], leaves: &[Leaf], leaf_tag: &[u8]) -> bool {
    if leaves.len() > u32::MAX as usize
        || leaf_tag.len() > u32::MAX as usize - 32
        || !put_long(out, cut)
    {
        return false;
    }
    let leaf_len = leaf_tag.len() as u32 + 32;
    put_u32(out, leaves.len() as u32);
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= leaves.len(), leaves.len() <= u32::MAX,
            leaf_len as int == leaf_tag@.len() + 32,
            out@ == old(out)@ + blob(cut@) + be_u32_bytes(leaves@.len() as u32)
                + leaf_bytes_list(leaves@.take(i as int), leaf_tag@),
        decreases leaves.len() - i,
    ))]
    while i < leaves.len() {
        put_u32(out, leaf_len);
        append(out, leaf_tag);
        leaves[i].put_body(out);
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(leaves@.take(i as int + 1).drop_last() =~= leaves@.take(i as int));
            assert(leaves@.take(i as int + 1).last() == leaves@[i as int]);
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(leaves@.take(i as int) =~= leaves@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some((cut, leaves)) ==> old(input)@ == blob(cut@) + be_u32_bytes(leaves@.len() as u32)
       + leaf_bytes_list(leaves@, leaf_tag@) + final(input)@,
))]
pub(super) fn take_archive<'a>(
    input: &mut Body<'a>,
    leaf_tag: &[u8],
) -> Option<(&'a [u8], Vec<Leaf>)> {
    let cut = input.long()?;
    let count = input.u32()?;
    let mut leaves = Vec::new();
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= count, i == leaves@.len(),
            old(input)@ == blob(cut@) + be_u32_bytes(count) + leaf_bytes_list(leaves@, leaf_tag@) + input@,
        decreases count - i,
    ))]
    while i < count {
        #[cfg(verus_keep_ghost)]
        let before = verus_exec_expr!(Ghost(leaves@));
        let framed = input.long()?;
        let bytes = strip_tag(framed, leaf_tag)?;
        leaves.push(decode_leaf(bytes)?);
        #[cfg(verus_keep_ghost)]
        proof! { assert(leaves@.drop_last() =~= before@); }
        i += 1;
    }
    Some((cut, leaves))
}

pub(super) struct LinkFields<'a> {
    pub link: Vec<u8>,
    pub root: &'a Digest,
    pub shares: &'a [Share],
}

#[cfg(verus_keep_ghost)]
verus! {

pub(super) open spec fn links_bytes(links: Seq<(Seq<u8>, Seq<u8>, Seq<Share>)>) -> Seq<u8>
    decreases links.len(),
{
    if links.len() == 0 { Seq::empty() } else {
        let (link, root, shares) = links.last();
        links_bytes(links.drop_last()) + blob(link) + root + shares_body(shares)
    }
}

pub(super) open spec fn write_link_model(links: Seq<LinkFields<'_>>) -> Seq<(Seq<u8>, Seq<u8>, Seq<Share>)> {
    links.map_values(|link: LinkFields<'_>| (link.link@, link.root@, link.shares@))
}

pub(super) open spec fn read_link_model(links: Seq<CertifiedLinkBody<'_>>) -> Seq<(Seq<u8>, Seq<u8>, Seq<Share>)> {
    links.map_values(|link: CertifiedLinkBody<'_>| (link.link@, link.root@, link.shares@))
}

pub(super) open spec fn prefixed_links(links: Seq<(Seq<u8>, Seq<u8>, Seq<Share>)>) -> Seq<u8> {
    be_u32_bytes(links.len() as u32) + links_bytes(links)
}

pub(super) open spec fn cut_model(fields: CutFields<'_>) -> Seq<u8> {
    blob(fields.statement@) + shares_body(fields.shares@)
        + be_u64_bytes(fields.end.0) + fields.root@ + path_bytes_with_count(fields.path@)
}

pub(super) open spec fn parsed_cut_model(cut: CutBody<'_>) -> Seq<u8> {
    blob(cut.head.statement@) + shares_body(cut.head.shares@)
        + be_u64_bytes(cut.end.0) + cut.root@ + path_bytes_with_count(cut.path@)
}



}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + prefixed_links(write_link_model(links@)),
))]
fn put_links(out: &mut Vec<u8>, links: &[LinkFields<'_>], max_path: usize) -> bool {
    if links.len() > u32::MAX as usize {
        return false;
    }
    put_u32(out, links.len() as u32);
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= links.len(), links.len() <= u32::MAX,
            out@ == old(out)@ + be_u32_bytes(links@.len() as u32) + links_bytes(write_link_model(links@).take(i as int)),
        decreases links.len() - i,
    ))]
    while i < links.len() {
        let link = &links[i];
        if !put_certified_link(out, &link.link, link.root, link.shares, max_path) {
            return false;
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            let full = write_link_model(links@);
            let extended = full.take(i as int + 1);
            assert(extended.drop_last() =~= full.take(i as int));
            assert(extended.last() == (link.link@, link.root@, link.shares@));
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(write_link_model(links@).take(i as int) =~= write_link_model(links@)); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(links) ==> old(input)@ == prefixed_links(read_link_model(links@)) + final(input)@,
))]
fn take_links<'a>(input: &mut Body<'a>, max_path: usize) -> Option<Vec<CertifiedLinkBody<'a>>> {
    let count = input.u32()?;
    let mut links = Vec::new();
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= count, i == links@.len(),
            old(input)@ == be_u32_bytes(count) + links_bytes(read_link_model(links@)) + input@,
        decreases count - i,
    ))]
    while i < count {
        #[cfg(verus_keep_ghost)]
        let before = verus_exec_expr!(Ghost(links@));
        links.push(take_certified_link(input, max_path)?);
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(links@.drop_last() =~= before@);
            assert(read_link_model(links@).drop_last() =~= read_link_model(before@));
        }
        i += 1;
    }
    Some(links)
}

pub(super) struct AuthorityFields<'a> {
    pub journal_links: &'a [LinkFields<'a>],
    pub cut: Option<CutFields<'a>>,
    pub roster: &'a [&'a [u8]],
    pub genesis: &'a [u8],
    pub stream_links: &'a [LinkFields<'a>],
}

pub(super) struct AuthorityBody<'a> {
    pub journal_links: Vec<CertifiedLinkBody<'a>>,
    pub cut: Option<CutBody<'a>>,
    pub roster: Vec<&'a [u8]>,
    pub genesis: &'a [u8],
    pub stream_links: Vec<CertifiedLinkBody<'a>>,
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok ==> final(out)@ == old(out)@ + prefixed_links(write_link_model(fields.journal_links@))
        + (match fields.cut { Some(cut) => seq![1u8] + cut_model(cut), None => seq![0u8] }) + prefixed_blobs(fields.roster@)
        + blob(fields.genesis@) + prefixed_links(write_link_model(fields.stream_links@)),
))]
pub(super) fn put_authority(
    out: &mut Vec<u8>,
    fields: AuthorityFields<'_>,
    max_path: usize,
) -> bool {
    if !put_links(out, fields.journal_links, max_path) {
        return false;
    }
    match fields.cut {
        None => put_u8(out, 0),
        Some(cut) => {
            put_u8(out, 1);
            if !put_certified_cut(out, cut, max_path) {
                return false;
            }
        }
    }
    put_blobs(out, fields.roster)
        && put_long(out, fields.genesis)
        && put_links(out, fields.stream_links, max_path)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(authority) ==> old(input)@ == prefixed_links(read_link_model(authority.journal_links@))
        + (match authority.cut { Some(cut) => seq![1u8] + parsed_cut_model(cut), None => seq![0u8] }) + prefixed_blobs(authority.roster@)
        + blob(authority.genesis@) + prefixed_links(read_link_model(authority.stream_links@)) + final(input)@,
))]
pub(super) fn take_authority<'a>(
    input: &mut Body<'a>,
    max_path: usize,
) -> Option<AuthorityBody<'a>> {
    let journal_links = take_links(input, max_path)?;
    let cut = match input.u8()? {
        0 => None,
        1 => Some(take_certified_cut(input, max_path)?),
        _ => return None,
    };
    Some(AuthorityBody {
        journal_links,
        cut,
        roster: take_blobs(input)?,
        genesis: input.long()?,
        stream_links: take_links(input, max_path)?,
    })
}
