//! One token bucket per reconciler class (OD-SP10, C-SIMPLICITY-20).
//!
//! Each act costs one token of its class. Roster, deploy and drill acts that
//! find their bucket empty are skipped and planned again on the next tick
//! (every plan is a function of the observation, so nothing is lost).
//! Custody acts wait for a token: they run in background sweeps behind live
//! segments, at the stated rate.

use std::{sync::Arc, time::Duration};

use parking_lot::Mutex;
use tokio::time::Instant;

use super::plan::Class;

/// A class's rate and burst.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// Tokens added per second.
    pub per_sec: f64,
    /// Most tokens held at once.
    pub burst: u32,
}

impl Budget {
    pub(crate) fn valid(&self) -> bool {
        self.per_sec.is_finite() && self.per_sec > 0.0 && self.burst >= 1
    }
}

/// The tokens after `elapsed` at `per_sec`, capped at `burst`. Pure.
pub(crate) fn refill(tokens: f64, elapsed: Duration, budget: Budget) -> f64 {
    (tokens + elapsed.as_secs_f64() * budget.per_sec).min(f64::from(budget.burst))
}

pub(crate) struct Bucket {
    budget: Budget,
    state: Mutex<(f64, Instant)>,
}

impl Bucket {
    pub(crate) fn new(budget: Budget) -> Self {
        Self {
            budget,
            state: Mutex::new((f64::from(budget.burst), Instant::now())),
        }
    }

    /// Take one token if there is one.
    pub(crate) fn try_take(&self) -> bool {
        self.take_or_wait().is_none()
    }

    /// Take one token, waiting for it.
    pub(crate) async fn take(&self) {
        while let Some(wait) = self.take_or_wait() {
            tokio::time::sleep(wait).await;
        }
    }

    /// `None` when a token was taken, else how long until one is due.
    fn take_or_wait(&self) -> Option<Duration> {
        let mut state = self.state.lock();
        let now = Instant::now();
        let tokens = refill(state.0, now.saturating_duration_since(state.1), self.budget);
        *state = (tokens, now);
        if tokens >= 1.0 {
            state.0 -= 1.0;
            return None;
        }
        Some(Duration::from_secs_f64((1.0 - tokens) / self.budget.per_sec))
    }
}

/// The four buckets.
pub(crate) struct Buckets {
    roster: Arc<Bucket>,
    custody: Arc<Bucket>,
    deploy: Arc<Bucket>,
    drill: Arc<Bucket>,
}

impl Buckets {
    pub(crate) fn new(roster: Budget, custody: Budget, deploy: Budget, drill: Budget) -> Self {
        Self {
            roster: Arc::new(Bucket::new(roster)),
            custody: Arc::new(Bucket::new(custody)),
            deploy: Arc::new(Bucket::new(deploy)),
            drill: Arc::new(Bucket::new(drill)),
        }
    }

    pub(crate) fn of(&self, class: Class) -> &Arc<Bucket> {
        match class {
            Class::Roster => &self.roster,
            Class::Custody => &self.custody,
            Class::Deploy => &self.deploy,
            Class::Drill => &self.drill,
        }
    }
}
