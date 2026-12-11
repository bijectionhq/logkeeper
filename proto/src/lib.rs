//! Canonical segment and keeper WAL bodies, keeper placement hints, and the
//! signed pool directory protocol. The directory uses conditional object I/O
//! through the caller's store. Owner mutations require a keeper identity.

mod directory;
mod hint;
mod hint_trie;
mod objects;
mod owner;
mod segment;
pub mod wire;

pub use hint::{
    BucketMembers, BucketSummary, HINT_HASH_BITS, HintBucket, HintState, KeeperHint,
    MAX_BUCKET_MEMBERS, MAX_BUCKET_READS, MEMBERS_OBJECT, hint_bucket_prefix, hint_hash, hint_key,
    hint_members_key, hint_object_key, hint_prefix, hint_zone_prefix,
};
pub use hint_trie::{join_leaf, publish_hint, put_hint, walk_leaf};
pub use objects::{Condition, Objects, RegisterError, Tag, TaggedObject};
pub use owner::{OwnerHold, OwnerMutation, OwnerRefusal, OwnerReply, OwnerRequest};
pub use segment::{
    Event, Fencing, MAX_RECORDS, SegRefusal, SegReply, SegRequest, SegState, seal_verifies,
};

pub use directory::{
    KeeperLease, LeaseDirectory, RangeChange, RangeId, SignedView, ViewChanges, ViewDelta,
    ViewFollower, ViewLink, ViewSnapshot, ViewUpdate,
};

#[cfg(fuzzing)]
pub use directory::fuzz_lease_decoder;
