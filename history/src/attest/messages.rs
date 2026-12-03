#[cfg(verus_keep_ghost)]
use super::body::{be_u32_bytes, be_u64_bytes, be_u128_bytes};
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use crate::{Digest, KeeperId, LinkIndex, StreamId};

use super::body::{append, body, put_u32, put_u64, put_u128};

/// A committed record root and link digest at one entry cut.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq, Hash))]
pub struct Committed {
    pub stream: StreamId,
    pub size: u64,
    pub root: Digest,
    pub link: LinkIndex,
    pub digest: Digest,
}

/// A record leaf commits to the record's bytes and its masking class
/// (CONTRACT §5a). `payload_sha256` is `SHA-256(RECORD tag | masking u8 |
/// bytes)` ([`super::record_digest`]), not the hash of the bytes alone. Its
/// position comes from the tree.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq, Hash))]
pub struct Leaf {
    pub payload_sha256: Digest,
}

/// The signed message that binds a keeper to its batch of statements.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq, Hash))]
pub struct Round {
    pub keeper: KeeperId,
    pub size: u32,
    pub root: Digest,
}

#[cfg(verus_keep_ghost)]
verus! {
impl Committed {
    pub(super) open spec fn body(self) -> Seq<u8> {
        be_u128_bytes(self.stream.0)
            + be_u64_bytes(self.size)
            + self.root@
            + be_u64_bytes(self.link.0)
            + self.digest@
    }
}

impl Round {
    pub(super) open spec fn body(self) -> Seq<u8> {
        be_u128_bytes(self.keeper.0)
            + be_u32_bytes(self.size)
            + self.root@
    }
}
}

impl Committed {
    #[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + self.body()))]
    pub(super) fn put_body(&self, out: &mut Vec<u8>) {
        put_u128(out, self.stream.0);
        put_u64(out, self.size);
        append(out, &self.root);
        put_u64(out, self.link.0);
        append(out, &self.digest);
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (bytes@.len() == 96),
        out matches Some(value) ==> bytes@ == value.body(),
))]
pub(super) fn decode_committed(bytes: &[u8]) -> Option<Committed> {
    if bytes.len() != 96 {
        return None;
    }
    let mut input = body(bytes);
    Some(Committed {
        stream: StreamId(input.u128()?),
        size: input.u64()?,
        root: input.array()?,
        link: LinkIndex(input.u64()?),
        digest: input.array()?,
    })
}

impl Leaf {
    #[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + self.payload_sha256@))]
    pub(super) fn put_body(&self, out: &mut Vec<u8>) {
        append(out, &self.payload_sha256);
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (bytes@.len() == 32),
        out matches Some(value) ==> bytes@ == value.payload_sha256@,
))]
pub(super) fn decode_leaf(bytes: &[u8]) -> Option<Leaf> {
    if bytes.len() != 32 {
        return None;
    }
    let mut input = body(bytes);
    Some(Leaf {
        payload_sha256: input.array()?,
    })
}

impl Round {
    #[cfg_attr(verus_keep_ghost, verus_spec(ensures final(out)@ == old(out)@ + self.body()))]
    pub(super) fn put_body(&self, out: &mut Vec<u8>) {
        put_u128(out, self.keeper.0);
        put_u32(out, self.size);
        append(out, &self.root);
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (bytes@.len() == 52),
        out matches Some(value) ==> bytes@ == value.body(),
))]
pub(super) fn decode_round(bytes: &[u8]) -> Option<Round> {
    if bytes.len() != 52 {
        return None;
    }
    let mut input = body(bytes);
    Some(Round {
        keeper: KeeperId(input.u128()?),
        size: input.u32()?,
        root: input.array()?,
    })
}
