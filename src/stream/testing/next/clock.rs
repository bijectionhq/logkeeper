//! Adjustable per-keeper clock bounds for the stamp fixture.

use std::{
    sync::atomic::{AtomicI64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use parking_lot::Mutex;
use tokio::time::Instant;

use crate::stream::testing::BOUND_ERROR_MICROS;

#[derive(Default)]
pub(super) struct StampClock {
    offset_micros: AtomicI64,
    late_upper: Mutex<Option<i64>>,
    virtual_origin: Option<Instant>,
}

impl StampClock {
    pub(super) fn scheduled(virtual_origin: Instant) -> Self {
        Self {
            virtual_origin: Some(virtual_origin),
            ..Self::default()
        }
    }

    /// Moves this keeper's reported clock by a signed offset.
    pub(super) fn shift(&self, micros: i64) -> bool {
        self.offset_micros
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |offset| {
                offset.checked_add(micros)
            })
            .is_ok()
    }

    /// Extends the next stamp's upper bound to reach the exclusive cutoff.
    pub(super) fn late_stamp(&self, cutoff_micros: i64) {
        *self.late_upper.lock() = Some(cutoff_micros);
    }

    /// Sample at stamp dispatch, leaving the signature to the real keeper.
    pub(super) fn bounds(&self) -> Option<(i64, i64)> {
        let micros = if let Some(origin) = self.virtual_origin {
            // Fixed UNIX epoch sample plus elapsed time from the shared clock.
            1_767_225_600_000_000u128.checked_add(origin.elapsed().as_micros())?
        } else {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_micros()
        };
        self.bounds_at(i64::try_from(micros).ok()?)
    }

    fn bounds_at(&self, micros: i64) -> Option<(i64, i64)> {
        let now = micros.checked_add(self.offset_micros.load(Ordering::Relaxed))?;
        let lower = now.checked_sub(BOUND_ERROR_MICROS)?;
        let upper = now.checked_add(BOUND_ERROR_MICROS)?;
        let upper = self
            .late_upper
            .lock()
            .take()
            .map_or(upper, |cutoff| upper.max(cutoff));
        Some((lower, upper))
    }
}
