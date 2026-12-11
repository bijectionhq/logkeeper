//! Forwarding's timing and concurrency bounds, and the boundary wake-ups the
//! run loop and its routes share. They live below `forwarding` so its routes
//! name them without naming `forwarding` itself (crate-graph R8b, zero module
//! cycles).

use std::{collections::HashMap, sync::Arc, time::Duration};

use logkeeper_contract::{AdvanceStream, KeeperId};
use tokio::sync::Notify;

pub(super) const TURN: Duration = Duration::from_secs(3);
const _: () = assert!(TURN.as_millis() < logkeeper_contract::MAX_ADVANCE_HOLD_MS as u128);
pub(super) const RETRY: Duration = Duration::from_millis(250);
pub(super) const MAX_RETRY: Duration = Duration::from_secs(30);
pub(super) const CATCHUP_INTERVAL: Duration = Duration::from_secs(2);
pub(super) const HANDOFF_GRACE: Duration = Duration::from_secs(60);
pub(super) const CONCURRENT: usize = 32;

pub(super) type BoundaryWakeups = HashMap<(AdvanceStream, KeeperId), Vec<Arc<Notify>>>;
