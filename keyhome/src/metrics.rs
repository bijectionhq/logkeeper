//! Process-wide counters a host registers in its own metrics registry, re-exported at the crate root. The crate
//! exports nothing itself; each event is also logged through `tracing`.

use std::sync::atomic::{AtomicU64, Ordering};

static SECONDARY_REPAIR_STUCK: AtomicU64 = AtomicU64::new(0);

/// The Prometheus name of [`secondary_repair_stuck`], a counter.
pub const SECONDARY_REPAIR_STUCK_TOTAL: &str = "keyhome_secondary_repair_stuck_total";

/// How many repairs of a corrupt secondary copy a secondary bucket refused in this process, over every key home: each
/// needs an operator to replace the copy. [`crate::KeyHome::stuck_secondary_repairs`] counts one home's.
pub fn secondary_repair_stuck() -> u64 { SECONDARY_REPAIR_STUCK.load(Ordering::Relaxed) }

pub(crate) fn count_secondary_repair_stuck() { SECONDARY_REPAIR_STUCK.fetch_add(1, Ordering::Relaxed); }
