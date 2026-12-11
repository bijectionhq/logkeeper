//! Signed keeper pool views and lease admission over conditional objects.

mod view;
mod view_chain;
mod view_lease;

pub use view::{RangeChange, RangeId, SignedView, ViewChanges, ViewDelta, ViewLink, ViewSnapshot};
pub use view_chain::{ViewFollower, ViewUpdate};
pub use view_lease::{KeeperLease, LeaseDirectory};

#[cfg(fuzzing)]
pub fn fuzz_lease_decoder(bytes: &[u8]) {
    view_lease::fuzz_lease(bytes);
}
