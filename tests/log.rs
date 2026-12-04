//! The log over in-process keepers (`IDEAL.md` §0): the contract conformance
//! suite, per-segment keys, `D_seg` rolling, one `Checkpoint`, declared loss,
//! and keeper faults. An integration test because the in-process keepers come
//! from the dev-only `logkeeper-testkit`, which depends on this crate.

#[path = "log/append_and_outcome.rs"]
mod append_and_outcome;
#[path = "log/checkpoint.rs"]
mod checkpoint;
#[path = "log/declared_loss.rs"]
mod declared_loss;
#[path = "log/drop_and_keys.rs"]
mod drop_and_keys;
#[path = "log/expiry.rs"]
mod expiry;
#[path = "log/fence_and_recovery.rs"]
mod fence_and_recovery;
#[path = "log/genesis.rs"]
mod genesis;
#[path = "log/placement_and_hints.rs"]
mod placement_and_hints;
#[path = "log/pool_move.rs"]
mod pool_move;
#[path = "log/reads_and_feeds.rs"]
mod reads_and_feeds;
#[path = "log/register.rs"]
mod register;
#[path = "log/seal_and_terminal.rs"]
mod seal_and_terminal;
#[path = "log/support.rs"]
mod support;
#[path = "log/witness.rs"]
mod witness;

use logkeeper_testkit::conformance::run;

use support::{Q, World};

#[tokio::test(start_paused = true)]
async fn the_log_conforms_to_the_contract() {
    run(&World::new(Q)).await;
}
