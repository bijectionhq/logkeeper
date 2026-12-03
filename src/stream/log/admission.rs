//! Admission and pacing (IDEAL §9, L9): every shared external resource is
//! reached through a limiter. An [`Admission`] admits callers at most
//! `rate` per second (a token bucket of `burst`) and at most `in_flight` at
//! once. Callers past either bound wait in line: pacing queues, it never
//! refuses.
//!
//! Uses: epoch-key unwraps (the key home, `epoch`), and the reseal storm
//! after a zone loss (`recovery`).

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// How an [`Admission`] paces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pacing {
    /// Admissions per second; `0.0` is unpaced.
    pub rate: f64,
    /// Admissions allowed back to back after an idle spell (at least 1).
    pub burst: u32,
    /// Most admitted callers at once (at least 1).
    pub in_flight: usize,
}

impl Pacing {
    /// Unpaced, with `in_flight` at once.
    pub fn concurrent(in_flight: usize) -> Self {
        Self {
            rate: 0.0,
            burst: 1,
            in_flight,
        }
    }

    /// `rate` per second, one at a time beyond `burst`.
    pub fn per_second(rate: f64, burst: u32, in_flight: usize) -> Self {
        Self {
            rate,
            burst,
            in_flight,
        }
    }
}

struct Bucket {
    tokens: f64,
    refilled: Instant,
}

struct Inner {
    pacing: Pacing,
    slots: Arc<Semaphore>,
    bucket: Mutex<Bucket>,
}

/// A rate and concurrency limiter. Cheap to clone; clones share limits.
#[derive(Clone)]
pub struct Admission {
    inner: Arc<Inner>,
}

/// Holds one in-flight slot until dropped.
pub struct Admitted {
    _slot: OwnedSemaphorePermit,
}

impl Admission {
    pub fn new(pacing: Pacing) -> Self {
        let pacing = Pacing {
            rate: if pacing.rate.is_finite() && pacing.rate > 0.0 {
                pacing.rate
            } else {
                0.0
            },
            burst: pacing.burst.max(1),
            in_flight: pacing.in_flight.max(1),
        };
        Self {
            inner: Arc::new(Inner {
                slots: Arc::new(Semaphore::new(pacing.in_flight)),
                bucket: Mutex::new(Bucket {
                    tokens: f64::from(pacing.burst),
                    refilled: Instant::now(),
                }),
                pacing,
            }),
        }
    }

    pub fn pacing(&self) -> Pacing {
        self.inner.pacing
    }

    /// Waits for a token and a slot.
    pub async fn admit(&self) -> Admitted {
        let slot = Arc::clone(&self.inner.slots)
            .acquire_owned()
            .await
            .expect("the semaphore is never closed");
        if self.inner.pacing.rate > 0.0 {
            loop {
                let wait = {
                    let mut bucket = self.inner.bucket.lock();
                    let now = Instant::now();
                    let earned = now.duration_since(bucket.refilled).as_secs_f64()
                        * self.inner.pacing.rate;
                    bucket.tokens =
                        (bucket.tokens + earned).min(f64::from(self.inner.pacing.burst));
                    bucket.refilled = now;
                    if bucket.tokens >= 1.0 {
                        bucket.tokens -= 1.0;
                        break;
                    }
                    Duration::from_secs_f64((1.0 - bucket.tokens) / self.inner.pacing.rate)
                };
                tokio::time::sleep(wait).await;
            }
        }
        Admitted { _slot: slot }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn admission_paces_to_its_rate_after_the_burst() {
        let admission = Admission::new(Pacing::per_second(10.0, 2, 8));
        let start = Instant::now();
        for _ in 0..12 {
            drop(admission.admit().await);
        }
        // Two from the burst, then ten at 100 ms each.
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(990), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(1100), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn admission_bounds_callers_in_flight() {
        let admission = Admission::new(Pacing::concurrent(2));
        let first = admission.admit().await;
        let _second = admission.admit().await;
        let third = tokio::time::timeout(Duration::from_millis(10), admission.admit()).await;
        assert!(third.is_err(), "a third caller waits");
        drop(first);
        let _third = admission.admit().await;
    }
}
