use bytes::Bytes;

use crate::codec::Cursor;
use crate::identity::DbId;

/// Maximum size of a feed key or interval endpoint.
pub const MAX_FEED_KEY_BYTES: usize = 64;

/// Immutable, lexicographically ordered bytes assigned at database birth.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "Bytes", into = "Bytes"))]
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FeedKey(Bytes);

impl FeedKey {
    pub fn new(bytes: impl Into<Bytes>) -> Option<Self> {
        Self::try_from(bytes.into()).ok()
    }

    /// The key chosen by `Heads` when the caller uses its database-id placement.
    pub fn for_database(db: DbId) -> Self {
        Self(Bytes::copy_from_slice(&db.0.to_be_bytes()))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        out.push(self.0.len() as u8);
        out.extend_from_slice(&self.0);
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        let len = usize::from(input.u8()?);
        Self::new(Bytes::copy_from_slice(input.take(len)?))
    }
}

impl TryFrom<Bytes> for FeedKey {
    type Error = &'static str;

    fn try_from(bytes: Bytes) -> Result<Self, Self::Error> {
        if bytes.len() <= MAX_FEED_KEY_BYTES {
            Ok(Self(bytes))
        } else {
            Err("feed key exceeds 64 bytes")
        }
    }
}

impl From<FeedKey> for Bytes {
    fn from(key: FeedKey) -> Self {
        key.0
    }
}
