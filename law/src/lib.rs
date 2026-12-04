//! Logkeeper's pure safety rules (`IDEAL.md` §0, SPEC §1 to §5), the one
//! copy the keeper, the writer and the contract decide through, and the
//! one copy Verus proves (`verification/verus/log_rules` includes these
//! source files as they ship).
//!
//! Every rule is a function over scalars: positions are the `u64` inside
//! `Lsn`, and what a rule cannot see (record bytes, chain digests,
//! signatures) reaches it as the boolean or byte the caller computed. The
//! crate has no dependencies, no async and no I/O (CRATE-GRAPH rule R3).
//!
//! - `segment`: the keeper's step and the writer (K1 to K7, Q, W1 to W3,
//!   witness time);
//! - `acceptance`: the contract's acceptance rules (checkpoint, fence
//!   certificate, drop, roll, masking binding, witness inliers);
//! - `head`: the seal table (API-v1 §3): which transition a `seal` carries
//!   out, [`transition`];
//! - `scale`: SCALE-v1's bounded-cost decisions (rendezvous rank, placement
//!   choice, witness reuse).
//!
//! The modules are private and re-exported whole here, so a caller names
//! `logkeeper_law::installs`: every rule is the crate's API.

mod acceptance;
mod head;
mod scale;
mod segment;

pub use acceptance::*;
pub use head::*;
pub use scale::*;
pub use segment::*;
