use super::body::{
    be_u32_bytes, be_u64_bytes, be_u128_bytes, u32_bytes_injective, u64_bytes_injective,
    u128_bytes_injective,
};
use super::framing::*;
use super::messages::{Committed, Round, decode_committed};
use vstd::prelude::*;

verus! {

fn encodings_round_trip(tag: &[u8], body: &[u8]) {
    let encoded = frame(tag, body);
    let bytes = encoded.as_slice();
    proof {
        assert(bytes@.len() == tag@.len() + body@.len());
        assert(bytes@.take(tag@.len() as int) =~= tag@);
    }
    let decoded = strip_tag(bytes, tag);
    assert(decoded.is_some());
    let payload = decoded.unwrap();
    proof {
        assert(bytes@.skip(tag@.len() as int) =~= body@);
        assert(bytes@.skip(tag@.len() as int) =~= payload@);
    }
    assert(payload@ == body@);
}

fn frames_are_injective(tag: &[u8], a: &[u8], b: &[u8]) {
    let first = frame(tag, a);
    let second = frame(tag, b);
    assert(first@ == second@ ==> a@ == b@) by {
        if first@ == second@ {
            assert(first@.skip(tag@.len() as int) =~= a@);
            assert(second@.skip(tag@.len() as int) =~= b@);
        }
    }
}

fn committed_body_round_trips(value: Committed) {
    let mut encoded = Vec::new();
    value.put_body(&mut encoded);
    let decoded = decode_committed(encoded.as_slice());
    assert(decoded.is_some());
    let actual = decoded.unwrap();
    proof {


        let bytes = value.body();
        assert(bytes.take(16) =~= be_u128_bytes(value.stream.0));
        assert(bytes.take(16) =~= be_u128_bytes(actual.stream.0));
        assert(bytes.skip(16).take(8) =~= be_u64_bytes(value.size));
        assert(bytes.skip(16).take(8) =~= be_u64_bytes(actual.size));
        assert(bytes.skip(24).take(32) =~= value.root@);
        assert(bytes.skip(24).take(32) =~= actual.root@);
        assert(bytes.skip(56).take(8) =~= be_u64_bytes(value.link.0));
        assert(bytes.skip(56).take(8) =~= be_u64_bytes(actual.link.0));
        assert(bytes.skip(64) =~= value.digest@);
        assert(bytes.skip(64) =~= actual.digest@);
        u128_bytes_injective(value.stream.0, actual.stream.0);
        u64_bytes_injective(value.size, actual.size);
        u64_bytes_injective(value.link.0, actual.link.0);
    }
    assert(actual.stream.0 == value.stream.0 && actual.size == value.size
        && actual.root@ == value.root@ && actual.link.0 == value.link.0
        && actual.digest@ == value.digest@);
}

fn encodings_are_injective(a: Round, b: Round) {
    let mut first = Vec::new();
    let mut second = Vec::new();
    a.put_body(&mut first);
    b.put_body(&mut second);
    proof {
        if first@ == second@ {


            assert(first@.take(16) =~= be_u128_bytes(a.keeper.0));
            assert(second@.take(16) =~= be_u128_bytes(b.keeper.0));
            assert(first@.skip(16).take(4) =~= be_u32_bytes(a.size)
                && second@.skip(16).take(4) =~= be_u32_bytes(b.size));
            assert(first@.skip(20) =~= a.root@);
            assert(second@.skip(20) =~= b.root@);
            u128_bytes_injective(a.keeper.0, b.keeper.0);
            u32_bytes_injective(a.size, b.size);
            assert(a.keeper.0 == b.keeper.0 && a.size == b.size && a.root@ == b.root@);
        }
    }
}

fn decode_refuses_trailing_bytes(n: usize) {
    let valid = finished(n);
    assert(valid == (n == 0));
}

proof fn domains_are_prefix_free(a: Seq<u8>, b: Seq<u8>, i: int)
    requires 0 <= i < a.len(), i < b.len(), a[i] != b[i],
    ensures !a.is_prefix_of(b), !b.is_prefix_of(a),
{
    if a.is_prefix_of(b) {
        assert(b.take(a.len() as int)[i] == b[i]);
    }
    if b.is_prefix_of(a) {
        assert(a.take(b.len() as int)[i] == a[i]);
    }
}

}
