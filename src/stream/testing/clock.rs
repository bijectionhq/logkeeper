//! A commissioned test clock for timed originals (H4).

use std::sync::{
    Arc,
    atomic::{AtomicI64, AtomicU32, Ordering},
};

use ring::signature::{Ed25519KeyPair, KeyPair as _};

use crate::stream::{
    timed::{TimedOriginal, TimedOriginalClock},
    wire::StreamId,
};

/// The error each test keeper claims around its clock sample.
pub const BOUND_ERROR_MICROS: i64 = 1_000;

/// What every keeper's clock of one cluster shares: the receiver certificate
/// it authorizes, the offset added to wall time, and late samples to come.
pub(super) struct Shared {
    pub certificate: [u8; 32],
    pub offset: AtomicI64,
    pub late: AtomicU32,
}

/// One keeper's clock, signing with its attestation key.
pub(super) struct Clock {
    pub key: Ed25519KeyPair,
    pub shared: Arc<Shared>,
}

impl Clock {
    pub(super) fn public_key(&self) -> [u8; 32] {
        self.key
            .public_key()
            .as_ref()
            .try_into()
            .expect("an Ed25519 public key")
    }
}

impl TimedOriginalClock for Clock {
    fn authorize(&self, original: &TimedOriginal) -> bool {
        original.receiver_certificate_sha256 == self.shared.certificate
    }

    fn sync_upper_micros(&self, original: &TimedOriginal) -> Option<i64> {
        // A late sample lands on the cutoff, which an original must precede.
        let late = self
            .shared
            .late
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |late| {
                late.checked_sub(1)
            })
            .is_ok();
        if late {
            return Some(original.exclusive_cutoff_micros);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_micros();
        i64::try_from(now)
            .ok()?
            .checked_add(self.shared.offset.load(Ordering::SeqCst))
    }

    fn bounds_micros(&self, _: StreamId, _: &[u8; 32]) -> Option<(i64, i64)> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_micros();
        let now = i64::try_from(now)
            .ok()?
            .checked_add(self.shared.offset.load(Ordering::SeqCst))?;
        Some((now - BOUND_ERROR_MICROS, now + BOUND_ERROR_MICROS))
    }

    fn sign(&self, statement: &[u8]) -> Option<[u8; 64]> {
        self.key.sign(statement).as_ref().try_into().ok()
    }
}
