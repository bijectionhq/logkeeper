//! Canonical segment and keeper WAL bodies, keeper placement hints, and the
//! signed pool directory protocol. The directory uses conditional object I/O
//! through the caller's store. Owner mutations require a keeper identity.

mod directory;
mod hint;
mod hint_trie;
mod member;
mod objects;
mod owner;
mod presence;
mod segment;
pub mod wire;

pub use hint::{
    BucketMembers, BucketSummary, HINT_HASH_BITS, HintBucket, HintState, KeeperHint,
    MAX_BUCKET_MEMBERS, MAX_BUCKET_READS, MAX_HINT_ADDRESSES, MEMBERS_OBJECT, addresses_encodable,
    canonical_addresses, hint_bucket_prefix, hint_hash, hint_members_key,
    hint_object_key, hint_prefix, hint_zone_prefix,
};
pub use hint_trie::{index_hint, join_leaf, walk_leaf};
pub use member::{MemberAddressError, member_address, member_endpoint};
pub use objects::{Bucket, Condition, Objects, RegisterError, Tag, TaggedObject, Versioning};
pub use owner::{OwnerHold, OwnerMutation, OwnerRefusal, OwnerReply, OwnerRequest};
pub use presence::KeeperPresence;
pub use segment::{
    Event, Fencing, MAX_RECORDS, SegRefusal, SegReply, SegRequest, SegState, seal_verifies,
};

pub use directory::{
    KeeperLease, LeaseDirectory, RangeChange, RangeId, SignedView, ViewChanges, ViewDelta,
    ViewFollower, ViewLink, ViewSnapshot, ViewUpdate,
};

#[cfg(fuzzing)]
pub use directory::fuzz_lease_decoder;
