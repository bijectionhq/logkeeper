//! The pool manager and the custodian of one journal (SPEC §5.3, §5.6;
//! annex 2 §2.8, §2.9; IMPLEMENTATION §4.5).
//!
//! Membership never changes inside a segment, so repair is not a mechanism
//! of its own: every move is a `StartExtend` onto a successor segment whose
//! ensemble `placement::next_ensemble` chooses. A live writer extends its
//! own streams when its `due` sees a cause. The custodian does the same for
//! parked and idle heads under a `Custody` tenure, and the pool manager
//! decides when keepers join, drain, are declared lost or breach a limit.
//!
//! - [`plan`]: every decision, as pure functions (`plan::plan` for the pool,
//!   `plan::candidates`, `plan::claim` and `plan::after_seal` for custody).
//!   The two reconcilers share nothing else, so they can be merged into one
//!   by composing their plans.
//! - `custodian`: event-driven sweeps, one per keeper and cause, that
//!   extend every affected segment at once under a global rate.
//! - `pool`: the tick that gathers facts and executes the pool's plan.
//! - `fleet`: instances, lifecycle hooks and discovery behind one program.
//! - `keepers`: keeper-level calls over the kernel wire.
//!
//! Nothing here is on the serving path, and nothing here decides safety:
//! keepers fence custody claims by epoch and quiet guard, admit successors
//! by `extend_ok`, refuse creates below their `create_floor`, and forget
//! only what `forget_segment_admits` allows.

pub(crate) mod plan;

#[cfg(feature = "stream")]
mod custodian;
#[cfg(feature = "stream")]
mod daemon;
#[cfg(feature = "stream")]
mod fleet;
#[cfg(feature = "stream")]
mod keepers;
#[cfg(feature = "stream")]
mod pool;

#[cfg(feature = "stream")]
pub use daemon::{Config, USAGE, command, run_pool_manager};
