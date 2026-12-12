//! Key wrapping for the two-bucket home.

use futures::future::BoxFuture;

use crate::{Error, Key32, Result};

/// Wraps and unwraps key material under one KMS key; `context` binds the wrapping to what it wraps.
pub trait Kms: Send + Sync {
    fn wrap<'a>(&'a self, context: &'a [u8], key: &'a Key32) -> BoxFuture<'a, Result<Vec<u8>>>;
    fn unwrap<'a>(&'a self, context: &'a [u8], wrapped: &'a [u8]) -> BoxFuture<'a, Result<Key32>>;
}

/// A KMS that wraps under a key held in memory, for tests and single-process tools.
pub struct MemoryKms(Key32);

impl MemoryKms {
    pub fn new(key: Key32) -> Self {
        Self(key)
    }
}

impl Kms for MemoryKms {
    fn wrap<'a>(&'a self, context: &'a [u8], key: &'a Key32) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move { crate::seal(&self.0, context, key.as_bytes()) })
    }

    fn unwrap<'a>(&'a self, context: &'a [u8], wrapped: &'a [u8]) -> BoxFuture<'a, Result<Key32>> {
        Box::pin(async move {
            let bytes = crate::open(&self.0, context, wrapped)?;
            Ok(Key32::new(bytes.try_into().map_err(|_| {
                Error::Corrupt("a wrapped key is not 32 bytes".into())
            })?))
        })
    }
}
