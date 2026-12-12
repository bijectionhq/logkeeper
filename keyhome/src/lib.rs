//! The key home: the one place key material exists (IDEAL L6, §0.1, §6.1).
//!
//! - [`KeyHome`] keeps unversioned key objects in two buckets under `keys/<domain>/`.
//!   A successful change is present at the primary revision or later in both buckets.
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
mod envelope;
mod error;
#[cfg(feature = "local")]
mod files;
mod home;
mod kms;
mod leases;
mod segment;

#[cfg(feature = "aws")]
pub use aws_kms::AwsKms;
pub use bucket::MemoryKeyBucket;
pub use clock::{BootClock, LeaseClock};
pub use envelope::{open, seal};
pub use error::{Error, Result};
#[cfg(feature = "local")]
pub use files::{FileKeyBucket, FileKms};
pub use home::{KeyHome, StoredKey};
pub use kms::{Kms, MemoryKms};
pub use logkeeper_contract::{Key32, L_KEY};
pub use segment::SegmentKeys;
