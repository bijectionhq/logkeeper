//! Canonical tag and body boundaries used by the history decoders.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (bytes@.len() >= tag@.len() && bytes@.take(tag@.len() as int) == tag@),
        out matches Some(body) ==> bytes@ == tag@ + body@,
))]
pub(crate) fn strip_tag<'a>(bytes: &'a [u8], tag: &[u8]) -> Option<&'a [u8]> {
    let (prefix, body) = bytes.split_at_checked(tag.len())?;
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            tag@.len() <= bytes@.len(),
            prefix@ == bytes@.take(tag@.len() as int),
            body@ == bytes@.skip(tag@.len() as int),
            prefix.len() == tag.len(),
            i <= tag.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] prefix@[j] == tag@[j],
        decreases tag.len() - i
    ))]
    while i < tag.len() {
        if prefix[i] != tag[i] {
            return None;
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(prefix@ =~= tag@);
        assert(bytes@ =~= prefix@ + body@);
    }
    Some(body)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (remaining == 0)))]
pub(crate) fn finished(remaining: usize) -> bool {
    remaining == 0
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == tag@ + body@))]
pub(crate) fn frame(tag: &[u8], body: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= tag.len(), encoded@ == tag@.take(i as int)
        decreases tag.len() - i
    ))]
    while i < tag.len() {
        encoded.push(tag[i]);
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(encoded@ =~= tag@);
    }
    let mut j = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant j <= body.len(), encoded@ == tag@ + body@.take(j as int)
        decreases body.len() - j
    ))]
    while j < body.len() {
        encoded.push(body[j]);
        j += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(j == body.len());
        assert(body@.take(j as int) =~= body@);
        assert(encoded@ =~= tag@ + body@);
    }

    encoded
}

#[cfg(not(verus_keep_ghost))]
pub(crate) const COMMITTED: &[u8] = b"logkeeper/committed\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const LEAF: &[u8] = b"logkeeper/leaf/v2\0";
/// Domain tag of a record's leaf digest: `SHA-256(RECORD | masking u8 | bytes)`
/// (CONTRACT §5a: the masking class is bound into the leaf).
#[cfg(not(verus_keep_ghost))]
pub(crate) const RECORD: &[u8] = b"logkeeper/record/v1\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const ROUND: &[u8] = b"logkeeper/round\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const GENESIS: &[u8] = b"logkeeper/genesis/v6\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const LINK: &[u8] = b"logkeeper/link/v3\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const ANCHOR: &[u8] = b"logkeeper/journal/v2\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const ROSTER: &[u8] = b"logkeeper/roster\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const CERTIFICATE: &[u8] = b"logkeeper/certificate/v1\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const CERTIFIED_LINK: &[u8] = b"logkeeper/certified-link/v1\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const AUTHORITY: &[u8] = b"logkeeper/authority/v1\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const CUT: &[u8] = b"logkeeper/cut/v1\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const INCLUSION: &[u8] = b"logkeeper/inclusion/v1\0";
#[cfg(not(verus_keep_ghost))]
pub(crate) const ARCHIVE: &[u8] = b"logkeeper/archive/v1\0";

#[cfg(not(verus_keep_ghost))]
pub(crate) const STAMP: &[u8] = b"logkeeper/stamp/v1\0";
