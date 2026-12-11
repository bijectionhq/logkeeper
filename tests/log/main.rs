//! The log over in-process keepers (`IDEAL.md` §0): the contract conformance
//! suite, per-segment keys, `D_seg` rolling, one `Checkpoint`, declared loss,
//! and keeper faults. An integration test because the in-process keepers come
//! from the dev-only `logkeeper-testkit`, which depends on this crate.

mod advances;
mod annex;
mod append_and_outcome;
mod checkpoint;
mod cross_pool_gc;
mod declared_loss;
mod drop_and_keys;
mod expiry;
mod fence_and_recovery;
mod genesis;
mod live_move;
mod orphan_gc;
mod pipeline;
mod placement_and_hints;
mod pool_move;
mod reads_and_feeds;
mod register;
mod seal_and_terminal;
mod support;
mod witness;

use logkeeper_testkit::conformance::run;

use support::{Q, World};

#[tokio::test(start_paused = true)]
async fn the_log_conforms_to_the_contract() {
    run(&World::new(Q)).await;
}
