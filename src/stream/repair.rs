//! The Logkeeper reconciler (`logkeeper reconcile`, SPEC §5.11, OD-SP10,
//! OD-SP11): one loop per journal with four classes, run per cell for a data
//! journal and in region scope for the anchor journal.
//!
//! | Class | Acts | Replaces |
//! | --- | --- | --- |
//! | `roster` | ASG hooks, discovery, `Enroll`, `Retire`, `RaiseCreateFloor`, `Forget`, capacity, roster snapshots | the pool manager |
//! | `custody` | steward `claim(Custody)` → scope-preserving `extend` → `release(None)` | the custodian |
//! | `deploy` | pin one keeper's binary at a time; its host restarts it in place | instance replacement on deploy |
//! | `drill` | archive verification; seal-and-extend drills on idle, released logs | — |
//!
//! Membership never changes inside a segment, so repair is not a mechanism
//! of its own: every move is an `Extend` onto a successor segment whose
//! ensemble `placement::next_ensemble` chooses. A live holder extends its own
//! logs when its `due` sees a cause; the custody class does the same for
//! parked and holderless logs under a `Custody` tenure.
//!
//! - [`plan`]: every decision, as pure functions, and the declared act set
//!   (`plan::Act`).
//! - `budget`: one token bucket per class.
//! - `reconciler`: the loop: observe, plan, act.
//! - `custody`: background sweeps, one per keeper and cause.
//! - `steward`: the act port, the only module with effects, under the
//!   steward certificate.
//! - `fleet`: instances, lifecycle hooks, pins and replicas behind one
//!   program.
//! - `keepers`: keeper-level calls over the kernel wire.
//!
//! Nothing here is on the serving path, and nothing here decides safety:
//! keepers admit custody claims (released or quiet, steward of the genesis
//! cell), admit successors by `extend_ok` with scopes kept under `Custody`,
//! refuse creates below their `create_floor`, and forget only what
//! `forget_segment_admits` allows (R5, T12).

#[cfg(feature = "stream")]
pub(crate) mod plan;

#[cfg(feature = "stream")]
mod budget;
#[cfg(feature = "stream")]
mod custody;
#[cfg(feature = "stream")]
mod daemon;
#[cfg(feature = "stream")]
mod fleet;
#[cfg(feature = "stream")]
mod keepers;
#[cfg(feature = "stream")]
mod reconciler;
#[cfg(feature = "stream")]
mod steward;

#[cfg(feature = "stream")]
pub use budget::Budget;
#[cfg(feature = "stream")]
pub use daemon::{Budgets, Config, USAGE, command, run_reconciler};
