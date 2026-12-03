//! Byte operations shared by the live Accept codec and the WAL replay codec.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const ACCEPT_TAG: u8 = 3;
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const ACCEPT_HEADER_BYTES: usize = 118;
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const SCALAR_BYTES: usize = 8;
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const ENTRY_HEADER_BYTES: usize = 5;
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const PAYLOAD_TAG: u8 = 1;
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const LEAF_TAG: u8 = 2;
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const LINK_TAG: u8 = 3;
/// A record body with the masking bit (CONTRACT §5a): the bit is the entry
/// tag, in clear in the entry header.
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const MASKING_PAYLOAD_TAG: u8 = 4;
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const LEAF_BYTES: usize = 32;

#[cfg_attr(verus_keep_ghost, verus_verify)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AcceptHeader {
    pub stream: [u8; 16],
    pub epoch: [u8; 8],
    pub identity: [u8; 32],
    pub node: [u8; 16],
    pub proposal: [u8; 16],
    pub tenure: u8,
    pub start: [u8; 8],
    pub cut: [u8; 8],
    pub floor: [u8; 8],
    pub count: [u8; 4],
}

#[cfg(verus_keep_ghost)]
verus! {

/// Accept tag, fixed fields in encode order (stream, epoch, identity, node,
/// proposal, tenure, start, cut, floor, count), then entry tags, size field
/// and leaf width.
pub(super) open spec fn accept_layout() -> Seq<nat> {
    seq![3nat, 16nat, 8nat, 32nat, 16nat, 16nat, 1nat, 8nat, 8nat, 8nat, 4nat,
         1nat, 2nat, 3nat, 4nat, 32nat]
}

pub(super) open spec fn header_wire(h: AcceptHeader) -> Seq<u8> {
    seq![accept_layout()[0] as u8] + h.stream@ + h.epoch@ + h.identity@ + h.node@
        + h.proposal@ + seq![h.tenure] + h.start@ + h.cut@ + h.floor@ + h.count@
}

pub(super) open spec fn tag_ok(tag: u8, len: nat) -> bool {
    tag == accept_layout()[11] || tag == 4u8 || tag == accept_layout()[13]
        || (tag == accept_layout()[12] && len == accept_layout()[15])
}

pub(super) open spec fn header_fields_fit(h: AcceptHeader) -> bool {
    h.stream@.len() == accept_layout()[1]
        && h.epoch@.len() == accept_layout()[2]
        && h.identity@.len() == accept_layout()[3]
        && h.node@.len() == accept_layout()[4]
        && h.proposal@.len() == accept_layout()[5]
        && 1 == accept_layout()[6]
        && h.start@.len() == accept_layout()[7]
        && h.cut@.len() == accept_layout()[8]
        && h.floor@.len() == accept_layout()[9]
        && h.count@.len() == accept_layout()[10]
}

pub(super) open spec fn header_size() -> nat {
    (1 + accept_layout()[1] + accept_layout()[2] + accept_layout()[3] + accept_layout()[4]
        + accept_layout()[5] + accept_layout()[6] + accept_layout()[7]
        + accept_layout()[8] + accept_layout()[9] + accept_layout()[10]) as nat
}

pub(super) proof fn header_wire_split(h: AcceptHeader, bytes: Seq<u8>, rest: Seq<u8>)
    requires bytes == header_wire(h) + rest,
    ensures
        bytes.len() == header_size() + rest.len(),
        bytes[0] == accept_layout()[0],
        bytes.subrange(1, 17) == h.stream@,
        bytes.subrange(17, 25) == h.epoch@,
        bytes.subrange(25, 57) == h.identity@,
        bytes.subrange(57, 73) == h.node@,
        bytes.subrange(73, 89) == h.proposal@,
        bytes[89] == h.tenure,
        bytes.subrange(90, 98) == h.start@,
        bytes.subrange(98, 106) == h.cut@,
        bytes.subrange(106, 114) == h.floor@,
        bytes.subrange(114, 118) == h.count@,
        bytes.skip(118) == rest,
{
    assert(bytes.subrange(1, 17) =~= h.stream@);
    assert(bytes.subrange(17, 25) =~= h.epoch@);
    assert(bytes.subrange(25, 57) =~= h.identity@);
    assert(bytes.subrange(57, 73) =~= h.node@);
    assert(bytes.subrange(73, 89) =~= h.proposal@);
    assert(bytes.subrange(90, 98) =~= h.start@);
    assert(bytes.subrange(98, 106) =~= h.cut@);
    assert(bytes.subrange(106, 114) =~= h.floor@);
    assert(bytes.subrange(114, 118) =~= h.count@);
    assert(bytes.skip(118) =~= rest);
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(ensures
    header_fields_fit(header),
    final(out)@ == old(out)@ + header_wire(header),
    final(out)@.len() == old(out)@.len() + header_size(),
))]
pub(super) fn write_accept_header(out: &mut Vec<u8>, header: AcceptHeader) {
    out.push(ACCEPT_TAG);
    out.extend_from_slice(&header.stream);
    write_scalar(out, header.epoch);
    out.extend_from_slice(&header.identity);
    out.extend_from_slice(&header.node);
    out.extend_from_slice(&header.proposal);
    out.push(header.tenure);
    write_scalar(out, header.start);
    write_scalar(out, header.cut);
    write_scalar(out, header.floor);
    out.extend_from_slice(&header.count);
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(out@ =~= old(out)@ + header_wire(header));
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + value@))]
pub(super) fn write_scalar(out: &mut Vec<u8>, value: [u8; 8]) {
    out.extend_from_slice(&value);
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some((header, rest)) => header_fields_fit(header)
            && bytes@ == header_wire(header) + rest@
            && bytes@.len() == header_size() + rest@.len(),
        None => bytes@.len() < header_size() || bytes@[0] != accept_layout()[0],
    }
))]
pub(super) fn read_accept_header(bytes: &[u8]) -> Option<(AcceptHeader, &[u8])> {
    if bytes.len() < ACCEPT_HEADER_BYTES {
        return None;
    }
    let ([tag], rest) = take(bytes)?;
    if tag != ACCEPT_TAG {
        return None;
    }
    let (stream, rest) = take(rest)?;
    let (epoch, rest) = take(rest)?;
    let (identity, rest) = take(rest)?;
    let (node, rest) = take(rest)?;
    let (proposal, rest) = take(rest)?;
    let ([tenure], rest) = take(rest)?;
    let (start, rest) = take(rest)?;
    let (cut, rest) = take(rest)?;
    let (floor, rest) = take::<8>(rest)?;
    let (count, rest) = take(rest)?;
    let header = AcceptHeader {
        stream,
        epoch,
        identity,
        node,
        proposal,
        tenure,
        start,
        cut,
        floor,
        count,
    };
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(bytes@ =~= header_wire(header) + rest@);
    }
    Some((header, rest))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some((field, rest)) => N <= bytes@.len()
            && field@ == bytes@.take(N as int) && rest@ == bytes@.skip(N as int),
        None => bytes@.len() < N,
    }
))]
pub(super) fn take<const N: usize>(bytes: &[u8]) -> Option<([u8; N], &[u8])> {
    let (field, rest) = bytes.split_at_checked(N)?;
    let mut value = [0; N];
    value.copy_from_slice(field);
    Some((value, rest))
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok => ensures ok == tag_ok(tag, len as nat)))]
fn valid_entry(tag: u8, len: usize) -> bool {
    tag == PAYLOAD_TAG
        || tag == MASKING_PAYLOAD_TAG
        || tag == LINK_TAG
        || (tag == LEAF_TAG && len == LEAF_BYTES)
}

#[cfg(verus_keep_ghost)]
verus! {

pub(super) open spec fn length_wire(value: u32) -> Seq<u8> {
    seq![(value >> 24) as u8, (value >> 16) as u8, (value >> 8) as u8, value as u8]
}

pub(super) open spec fn length_value(bytes: Seq<u8>) -> u32 {
    ((bytes[0] as u32) << 24) | ((bytes[1] as u32) << 16)
        | ((bytes[2] as u32) << 8) | bytes[3] as u32
}

pub(super) proof fn length_inverse(value: u32, bytes: Seq<u8>)
    requires bytes.len() == 4,
    ensures length_value(length_wire(value)) == value,
        length_wire(length_value(bytes)) == bytes,
{
    assert(value == ((((value >> 24) as u8) as u32) << 24)
        | ((((value >> 16) as u8) as u32) << 16)
        | ((((value >> 8) as u8) as u32) << 8)
        | ((value as u8) as u32)) by (bit_vector);
    let b0 = bytes[0];
    let b1 = bytes[1];
    let b2 = bytes[2];
    let b3 = bytes[3];
    let word = length_value(bytes);
    assert(b0 == (word >> 24) as u8 && b1 == (word >> 16) as u8
        && b2 == (word >> 8) as u8 && b3 == word as u8)
        by (bit_vector)
        requires word == ((b0 as u32) << 24) | ((b1 as u32) << 16)
            | ((b2 as u32) << 8) | b3 as u32;
    assert(length_wire(word) =~= bytes);
}

pub(super) open spec fn entry_wire(tag: u8, body: Seq<u8>) -> Seq<u8> {
    seq![tag] + length_wire(body.len() as u32) + body
}

}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == length_wire(value)))]
fn write_length(value: u32) -> [u8; 4] {
    let bytes = [
        (value >> 24) as u8,
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    ];
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(bytes@ =~= length_wire(value));
    }
    bytes
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == length_value(bytes@)))]
fn read_length(bytes: [u8; 4]) -> u32 {
    ((bytes[0] as u32) << 24)
        | ((bytes[1] as u32) << 16)
        | ((bytes[2] as u32) << 8)
        | bytes[3] as u32
}

#[cfg_attr(verus_keep_ghost, verus_spec(size => ensures
    match size {
        Some(size) => len <= u32::MAX && size as nat == len as nat + 1 + accept_layout()[14],
        None => len > u32::MAX || len as nat + 1 + accept_layout()[14] > usize::MAX,
    },
))]
pub(super) fn entry_size(len: usize) -> Option<usize> {
    if len > u32::MAX as usize || len > usize::MAX - ENTRY_HEADER_BYTES {
        None
    } else {
        Some(len + ENTRY_HEADER_BYTES)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok => ensures
    ok == (body@.len() <= u32::MAX && tag_ok(tag, body@.len())),
    ok ==> final(out)@ == old(out)@ + entry_wire(tag, body@),
    ok ==> final(out)@.len() == old(out)@.len() + 1 + accept_layout()[14] + body@.len(),
    !ok ==> final(out)@ == old(out)@,
))]
pub(super) fn write_entry(out: &mut Vec<u8>, tag: u8, body: &[u8]) -> bool {
    if !valid_entry(tag, body.len()) || body.len() > u32::MAX as usize {
        return false;
    }
    let len = write_length(body.len() as u32);
    out.push(tag);
    out.extend_from_slice(&len);
    out.extend_from_slice(body);
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(out@ =~= old(out)@ + entry_wire(tag, body@));
    }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some((tag, body, rest)) => tag_ok(tag, body@.len())
            && body@.len() <= u32::MAX
            && bytes@ == entry_wire(tag, body@) + rest@,
        None => bytes@.len() < 5
            || {
                let len = length_value(bytes@.subrange(1, 5)) as nat;
                !tag_ok(bytes@[0], len) || bytes@.len() < 5 + len
            },
    }
))]
pub(super) fn read_entry(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    if bytes.len() < ENTRY_HEADER_BYTES {
        return None;
    }
    let ([tag], rest) = take(bytes)?;
    let (len_bytes, rest) = take(rest)?;
    let len = read_length(len_bytes) as usize;
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(len_bytes@ =~= bytes@.subrange(1, 5));
    }
    if !valid_entry(tag, len) {
        return None;
    }
    let (body, remaining) = rest.split_at_checked(len)?;
    #[cfg(verus_keep_ghost)]
    proof! {
        length_inverse(len as u32, len_bytes@);
        assert(bytes@ =~= entry_wire(tag, body@) + remaining@);
    }
    Some((tag, body, remaining))
}

#[cfg_attr(verus_keep_ghost, verus_spec(accepted => ensures
    accepted == (declared as nat == actual as nat)
))]
pub(super) fn length_matches(declared: u32, actual: usize) -> bool {
    declared as usize == actual
}

#[cfg_attr(verus_keep_ghost, verus_spec(accepted => ensures
    accepted == (committed_crc == computed_crc)
))]
pub(super) fn checksum_matches(committed_crc: u32, computed_crc: u32) -> bool {
    committed_crc == computed_crc
}
