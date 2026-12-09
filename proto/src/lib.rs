//! Logkeeper's wire (CRATE-GRAPH §10): what a writer and a keeper say to each
//! other, and the bytes that carry it. The modules `segment` and `hint` are
//! private and re-exported here; the two codecs are deliberate namespaces,
//! because their functions share names (`encode_request` is a segment-wire
//! body in [`wire`] and a keeper frame in [`kwire`]):
//!
//! - the segment-wire vocabulary: [`SegRequest`], [`SegReply`],
//!   [`SegRefusal`], [`SegState`], [`Fencing`], [`Event`], [`seal_verifies`];
//! - the keeper hint record keepers publish and clients read: [`KeeperHint`],
//!   [`HintState`], the per-bucket summary [`BucketSummary`] over the
//!   extendible-hash bucket trie ([`HintBucket`], [`walk_leaf`],
//!   [`join_leaf`], [`MAX_BUCKET_MEMBERS`]), and their keys ([`hint_key`],
//!   [`hint_members_key`]);
//! - [`wire`]: the segment wire's canonical bytes, also the keeper WAL's
//!   event bytes;
//! - [`kwire`]: the keeper frame that carries one segment-wire body, its
//!   codec and frame layer, and its version (`ALPN`, the frame magic).
//!
//! Codecs are pure. Hint traversal and publication run over the caller's
//! [`Objects`] port. The crate supplies no runtime or storage backend.

mod hint;
mod hint_trie;
pub mod kwire;
mod objects;
mod segment;
mod view;
mod view_chain;
mod view_lease;
pub mod wire;

pub use hint::{
    BucketMembers, BucketSummary, HINT_HASH_BITS, HintBucket, HintState, KeeperHint,
    MAX_BUCKET_MEMBERS, MAX_BUCKET_READS, MEMBERS_OBJECT, hint_bucket_prefix, hint_hash, hint_key,
    hint_members_key, hint_object_key, hint_prefix, hint_zone_prefix,
};
pub use hint_trie::{join_leaf, publish_hint, put_hint, walk_leaf};
pub use objects::{Condition, ConditionalObjects, Objects, RegisterError, Tag, TaggedObject};
pub use segment::{
    AdvanceHold, Event, Fencing, MAX_RECORDS, OwnerMutation, SegRefusal, SegReply, SegRequest, SegState, seal_verifies,
};

pub use view::{RangeChange, RangeId, SignedView, ViewChanges, ViewDelta, ViewLink, ViewSnapshot};
pub use view_chain::{ViewFollower, ViewUpdate};

pub use view_lease::{KeeperLease, LeaseDirectory};
