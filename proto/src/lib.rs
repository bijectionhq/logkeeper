//! Logkeeper's wire (CRATE-GRAPH §10): what a writer and a keeper say to each
//! other, and the bytes that carry it. The modules `segment` and `hint` are
//! private and re-exported here; the two codecs are deliberate namespaces,
//! because their functions share names (`encode_request` is a segment-wire
//! body in [`wire`] and a keeper frame in [`kwire`]):
//!
//! - the segment-wire vocabulary: [`SegRequest`], [`SegReply`],
//!   [`SegRefusal`], [`SegState`], [`Event`], [`seal_verifies`];
//! - the keeper hint record keepers publish and clients read: [`KeeperHint`],
//!   [`HintState`], the per-bucket summary [`BucketSummary`] over the
//!   extendible-hash bucket trie ([`HintBucket`], [`bucket_step`],
//!   [`leaf_write`], [`MAX_BUCKET_MEMBERS`]), and their keys ([`hint_key`],
//!   [`hint_members_key`]);
//! - [`wire`]: the segment wire's canonical bytes, also the keeper WAL's
//!   event bytes;
//! - [`kwire`]: the keeper frame that carries one segment-wire body, its
//!   codec and frame layer, and its version (`ALPN`, the frame magic).
//!
//! Pure encode and decode over the contract's vocabulary: no tokio, no async
//! and no I/O. `logkeeper-net` reads and writes these frames on sockets.

mod hint;
pub mod kwire;
mod segment;
pub mod wire;

pub use hint::{
    BucketMembers, BucketStep, BucketSummary, HINT_HASH_BITS, HintBucket, HintState, KeeperHint,
    LeafWrite, MAX_BUCKET_MEMBERS, MAX_BUCKET_READS, MEMBERS_OBJECT, bucket_step, hint_bucket_prefix, hint_hash, hint_key, hint_object_key,
    hint_members_key, hint_prefix, hint_zone_prefix, leaf_write,
};
pub use segment::{
    Event, MAX_RECORDS, SegRefusal, SegReply, SegRequest, SegState, seal_verifies,
};
