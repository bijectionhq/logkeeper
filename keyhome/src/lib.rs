//! The key home: the one place key material exists (IDEAL L6, §0.1, §6.1).
//!
//! - [`KeyHome`] keeps key objects in two unversioned buckets under `keys/<domain>/`; an operation succeeds only once
//!   the secondary holds the primary's revision of what it changed, or found already changed, and nothing else holds a
//!   copy. [`Keyrings::settle`] confirms it for a keyring, so an erase can wait for both buckets.
//! - [`LineageSecrets`]: one key per fork family, wrapped by KMS and cached per process for at most [`L_KEY`], and the
//!   lineage secret derived from it.
//! - [`Keyring`]: one per publication, sealed under its lineage key: a GGM seed tree over `(object, page)` leaves, the
//!   successors that replace erased pages, and the punctures that make an erased page's key underivable.
//! - Custody group keys, stored under their fork family's lineage and sealed under its lineage key; revocation
//!   tombstones a group's key.
//! - [`SegmentKeys`]: per-segment log data keys at `keys/<domain>/db/<db>/seg/<segment>`, wrapped under a cached pool KEK
//!   (`keys/<domain>/kek/<pool>`).
//! - `FileKeyBucket` and `FileKms`: a key home on the local filesystem, for standalone and development use only.
//!   The `local` feature supplies file storage for local development and measurement. Hosted key custody uses
//!   deployment-provided S3 and KMS.
//!
//! The modules are private; this root is the API.

#[cfg(feature = "aws")]
mod aws_kms;
mod bucket;
mod clock;
mod custody;
mod error;
#[cfg(feature = "local")]
mod files;
mod ggm;
mod home;
mod keyring;
mod leases;
mod lineage;
#[cfg(feature = "object-store")]
mod object_store_bucket;
mod page;
mod segment;

#[cfg(feature = "aws")]
pub use aws_kms::AwsKms;
pub use bucket::{KeyBucket, MemoryKeyBucket, Precondition, Tag, Versioning};
pub use clock::{BootClock, LeaseClock};
pub use error::{Error, Result};
#[cfg(feature = "local")]
pub use files::{FileKeyBucket, FileKms};
pub use ggm::{Leaf, OBJECT_BITS, PAGE_BITS};
pub use home::KeyHome;
pub use keyring::{KEYRING_FORMAT, Keyring, KeyringName, Keyrings, Settled, Successor};
pub use lineage::{Kms, LineageId, LineageSecrets, MemoryKms};
pub use logkeeper_contract::{Key32, L_KEY};
#[cfg(feature = "object-store")]
pub use object_store_bucket::ObjectStoreBucket;
pub use page::{PageKey, open, seal};
pub use segment::SegmentKeys;
