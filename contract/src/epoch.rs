//! The key home as Logkeeper sees it (SPEC r4 §2.9, IDEAL §2.1): keepers
//! seal the records they store under a daily key per `{cell, pool}`, which
//! the key home holds and forgets.
//!
//! This is the interface a key home implements: the `keyhome` crate in this
//! workspace (`KeyHomeEpochKeys`, its `logkeeper` feature) and Logkeeper's
//! own `MemoryEpochKeys` and `LocalEpochKeys`. Logkeeper re-exports it at
//! `logkeeper::stream::log::epoch`.

use std::fmt;
use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroize;

use crate::BoxFuture;

/// Whose epoch key: a `{cell, pool}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EpochScope {
    pub cell: String,
    pub pool: String,
}

/// 32 bytes of key material, zeroed when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Key32([u8; 32]);

impl Key32 {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn random() -> Result<Self, EpochKeyError> {
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| EpochKeyError::Unavailable("no system randomness".into()))?;
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Key32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key32(..)")
    }
}

impl Drop for Key32 {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// An epoch key as the key home hands it out: the key, and how long it may
/// still be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpochKey {
    pub key: Key32,
    /// The time left on the key home's own lease of the key, at most
    /// `L_key`: a caller uses the key at most this long after receiving it,
    /// so a forgotten key is usable for at most one `L_key` in all.
    pub valid_for: Duration,
}

/// Why an epoch key could not be had.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EpochKeyError {
    /// The epoch was forgotten: its key is gone for good and is never
    /// created again.
    Punctured,
    /// The key home or KMS could not be reached; the call may have taken
    /// effect.
    Unavailable(String),
    /// Throttled: nothing happened; retry later.
    Busy(String),
    /// Stored key material does not decode or authenticate.
    Corrupt(String),
    /// A scope or day the key home cannot name.
    Invalid(String),
}

impl fmt::Display for EpochKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Punctured => f.write_str("the epoch key was forgotten"),
            Self::Unavailable(m) => write!(f, "epoch key unavailable: {m}"),
            Self::Busy(m) => write!(f, "epoch key home busy: {m}"),
            Self::Corrupt(m) => write!(f, "epoch key corrupt: {m}"),
            Self::Invalid(m) => write!(f, "epoch key request invalid: {m}"),
        }
    }
}

impl std::error::Error for EpochKeyError {}

/// The key home's daily epoch keys, as keepers use them. The
/// `keyhome` crate's `KeyHomeEpochKeys` implements this over its inherent
/// `epoch_key(cell, pool, day)` and `forget_epoch(cell, pool, day)`.
pub trait EpochKeys: Send + Sync {
    /// The key of `(scope, day)`, creating it if no one has: create-only,
    /// so the first creator's key wins. A forgotten epoch refuses
    /// [`EpochKeyError::Punctured`]. An implementation may cache a key for
    /// at most `L_key`; `valid_for` is what is left of that lease (`L_key`
    /// for a key read from the source of truth), and the caller uses the
    /// key no longer than that.
    fn epoch_key<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<EpochKey, EpochKeyError>>;

    /// Deletes the key of `(scope, day)` for every keeper of the scope.
    /// Idempotent; every later `epoch_key` of it refuses `Punctured`.
    fn forget_epoch<'a>(
        &'a self,
        scope: &'a EpochScope,
        day: u32,
    ) -> BoxFuture<'a, Result<(), EpochKeyError>>;
}
