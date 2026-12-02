use super::layout::*;
use vstd::prelude::*;

verus! {

fn accept_header_round_trip(header: AcceptHeader) {
    let mut bytes = Vec::new();
    write_accept_header(&mut bytes, header);
    proof! {
        assert(bytes@ == header_wire(header) + Seq::<u8>::empty());
        header_wire_split(header, bytes@, Seq::empty());
    }
    let parsed = read_accept_header(bytes.as_slice());
    assert(parsed.is_some());
    let (decoded, tail) = parsed.unwrap();
    proof! { header_wire_split(decoded, bytes@, tail@); }
    assert(tail@.len() == 0);
    assert(decoded.stream@ == header.stream@);
    assert(decoded.epoch@ == header.epoch@);
    assert(decoded.identity@ == header.identity@);
    assert(decoded.proposal@ == header.proposal@);
    assert(decoded.tenure == header.tenure);
    assert(decoded.start@ == header.start@);
    assert(decoded.cut@ == header.cut@);
    assert(decoded.floor@ == header.floor@);
    assert(decoded.count@ == header.count@);
}

fn accept_entry_round_trip(tag: u8, body: &[u8])
    requires
        body@.len() <= u32::MAX,
        tag_ok(tag, body@.len()),
{
    let mut bytes = Vec::new();
    let written = write_entry(&mut bytes, tag, body);
    assert(written);
    proof! {
        let size = body@.len() as u32;
        assert(bytes@.subrange(1, 5) =~= length_wire(size));
        length_inverse(size, bytes@.subrange(1, 5));
    }
    let parsed = read_entry(bytes.as_slice());
    assert(parsed.is_some());
    let (decoded_tag, decoded, tail) = parsed.unwrap();
    proof! {
        let size = decoded@.len() as u32;
        assert(bytes@.subrange(1, 5) =~= length_wire(size));
        length_inverse(size, bytes@.subrange(1, 5));
        assert(decoded@ =~= bytes@.skip(5));
        assert(body@ =~= bytes@.skip(5));
        assert(decoded@ =~= body@);
        assert(bytes@[0] == tag);
        assert(bytes@[0] == decoded_tag);
    }
    assert(tail@.len() == 0);
    assert(decoded_tag == tag);
    assert(decoded@ == body@);
}

fn measured_scalar_size_matches_emission(value: [u8; 8]) {
    let mut out = Vec::new();
    write_scalar(&mut out, value);
    assert(out@.len() == SCALAR_BYTES);
}

fn measured_record_size_matches_emission(tag: u8, body: &[u8])
    requires
        body@.len() <= u32::MAX,
        body@.len() + 1 + accept_layout()[13] <= usize::MAX,
        tag_ok(tag, body@.len()),
{
    let size = entry_size(body.len()).unwrap();
    let mut out = Vec::new();
    let written = write_entry(&mut out, tag, body);
    assert(written && out@.len() == size);
}

fn reject_torn_or_corrupt_frame(declared: u32, actual: usize, stored: u32, computed: u32)
    requires declared as nat != actual as nat || stored != computed,
{
    let length_ok = length_matches(declared, actual);
    let crc_ok = checksum_matches(stored, computed);
    assert(!(length_ok && crc_ok));
}

}
