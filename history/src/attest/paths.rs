//! Byte layout of a length-prefixed Merkle path.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use crate::Digest;

use super::body::{Body, append, put_u8};

#[cfg(verus_keep_ghost)]
verus! {
pub(super) open spec fn path_bytes(path: Seq<Digest>) -> Seq<u8>
    decreases path.len(),
{
    if path.len() == 0 { Seq::empty() } else {
        path_bytes(path.drop_last()) + path.last()@
    }
}
}

#[cfg_attr(verus_keep_ghost, verus_spec(ok =>
    ensures ok == (path@.len() <= max && path@.len() <= u8::MAX),
        ok ==> final(out)@ == old(out)@ + seq![path@.len() as u8] + path_bytes(path@),
))]
pub(super) fn put_path(out: &mut Vec<u8>, path: &[Digest], max: usize) -> bool {
    if path.len() > max || path.len() > u8::MAX as usize {
        return false;
    }
    put_u8(out, path.len() as u8);
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= path@.len(), path@.len() <= max, path@.len() <= u8::MAX,
            out@ == old(out)@ + seq![path@.len() as u8] + path_bytes(path@.take(i as int)),
        decreases path.len() - i,
    ))]
    while i < path.len() {
        append(out, &path[i]);
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(path@.take(i as int + 1).drop_last() =~= path@.take(i as int));
            assert(path@.take(i as int + 1).last() == path@[i as int]);
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(path@.take(i as int) =~= path@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out matches Some(path) ==> path@.len() <= max && path@.len() <= u8::MAX
        && old(input)@ == seq![path@.len() as u8] + path_bytes(path@) + final(input)@,
))]
pub(super) fn take_path(input: &mut Body<'_>, max: usize) -> Option<Vec<Digest>> {
    let count = input.u8()? as usize;
    if count > max {
        return None;
    }
    let mut path = Vec::new();
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i == path@.len(), i <= count, count <= max, count <= u8::MAX,
            old(input)@ == seq![count as u8] + path_bytes(path@) + input@,
        decreases count - i,
    ))]
    while i < count {
        #[cfg(verus_keep_ghost)]
        let before = verus_exec_expr!(Ghost(path@));
        let digest = input.array()?;
        path.push(digest);
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(path@.drop_last() =~= before@);
            assert(path@.last() == digest);
        }
        i += 1;
    }
    Some(path)
}
