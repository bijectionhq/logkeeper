use super::production::*;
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

fn encodings_are_injective(tag: &[u8], a: &[u8], b: &[u8]) {
    let first = frame(tag, a);
    let second = frame(tag, b);
    assert(first@ == second@ ==> a@ == b@) by {
        if first@ == second@ {
            assert(first@.skip(tag@.len() as int) =~= a@);
            assert(second@.skip(tag@.len() as int) =~= b@);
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
