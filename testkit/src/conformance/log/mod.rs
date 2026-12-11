//! Conformance for the log contract (`logkeeper_contract`, `IDEAL.md` §0).
//!
//! Every check runs against a [`LogHarness`]: a source of handles that act
//! as distinct node keys of one `{cell, pool}`, plus one handle outside it.
//! Logkeeper runs the suite over its `Log` on in-process keepers; the
//! contract runs it over `MemoryLog`. A handle implements the role traits
//! `Heads`, `HeadReads`, `SegmentReads`, `Maintenance` and `Clock`; every append goes through
//! the `Writer` a `Next::Hot` seal returned (API-v1 §2.2).

mod advances;
mod annex;
mod checkpoint;
mod drop;
mod heads;
mod live_move;
mod reads;
mod seals;
mod split;
mod support;
mod terminal;
mod witness;
mod writer;

pub use advances::run_advances;
pub use support::LogHarness;

/// Runs every check.
pub async fn run<H: LogHarness>(harness: &H) {
    heads::create_is_create_only(harness).await;
    heads::head_versions_rise_by_one_per_cas(harness).await;
    reads::wake_append_query_read(harness).await;
    heads::seal_from_a_stale_version_conflicts(harness).await;
    heads::concurrent_seals_one_wins(harness).await;
    annex::annex_survives_seals_and_keeps_the_writer(harness).await;
    annex::a_seal_retries_after_an_annex_write(harness).await;
    annex::an_annex_write_retries_after_a_seal(harness).await;
    checkpoint::park_requires_through_equal_end(harness).await;
    writer::fence_is_seen_by_query(harness).await;
    writer::a_separate_handles_roll_retires_the_writer_epoch(harness).await;
    writer::pipelined_sends_claim_in_call_order_and_commit_in_order(harness).await;
    terminal::end_is_terminal(harness).await;
    writer::non_writer_fence_waits_for_silence(harness).await;
    heads::outsiders_are_refused(harness).await;
    reads::masking_survives_parking(harness).await;
    checkpoint::cold_reroots_move_strictly_forward_and_collapse(harness).await;
    checkpoint::a_pool_move_and_fork_use_one_checkpoint(harness).await;
    reads::predecessors_are_walkable(harness).await;
    heads::a_declared_loss_needs_evidence(harness).await;
    writer::fresh_genesis_and_reseal_through_the_api(harness).await;
    writer::handover_checkpoints_verify_before_fencing(harness).await;
    drop::drop_segment_requires_verified_covering_checkpoint(harness).await;
    writer::a_writer_checkpoints_a_cut_in_its_sealed_predecessor(harness).await;
    reads::a_feed_walks_down_to_the_history(harness).await;
    witness::a_witness_is_write_free_signed_and_nonce_bound(harness).await;
    terminal::a_terminal_seal_from_hot_records_the_final_cut(harness).await;
    terminal::a_terminal_seal_from_cold_records_the_parked_cut(harness).await;
    terminal::a_terminal_seal_with_another_end_is_refused_end_mismatch(harness).await;
    terminal::a_wake_of_a_terminal_head_is_refused_ended(harness).await;
    terminal::a_terminal_seal_disposes_of_nothing(harness).await;
    terminal::a_terminal_memo_over_the_limit_is_too_large(harness).await;
    split::a_hot_split_settles_and_closes_the_source(harness).await;
    split::a_parked_split_carries_the_exact_cut(harness).await;
    split::invalid_split_successors_are_refused_before_any_fence(harness).await;
    checkpoint::a_move_from_hot_needs_a_checkpoint_at_the_end(harness).await;
    checkpoint::park_with_another_chain_is_a_chain_mismatch(harness).await;
    writer::a_handover_whose_root_does_not_fetch_is_refused_before_fencing(harness).await;
    reads::reads_and_feeds_answer_at_the_final_cut(harness).await;
    heads::seal_of_an_absent_head_writes_nothing(harness).await;
    seals::latest_seal_on_empty_and_non_empty_segments(harness).await;
    seals::plaintext_commitments_verify_without_the_data_key(harness).await;
    seals::seals_after_pages_links_and_refuses_trimmed(harness).await;
    seals::the_seal_chain_restarts_in_each_segment(harness).await;
    seals::seal_holding_of_a_dropped_segment_is_punctured(harness).await;
}

/// R88 live cross-pool takeover and foreign endings, for an implementation
/// that offers [`crate::TakeOver`].
pub async fn run_live_move<H: LogHarness>(harness: &H)
where
    H::Log: crate::TakeOver,
{
    live_move::a_live_move_takes_a_hot_log_into_another_pool(harness).await;
    live_move::foreign_endings_stay_inside_the_storage_domain(harness).await;
}

/// Exercises equivocation against a segment whose signer belongs to the test.
pub async fn run_equivocation<H: LogHarness>(
    harness: &H,
    forge: impl Fn(&logkeeper_contract::SegmentRef),
) {
    writer::a_forged_resign_is_a_definite_equivocation(harness, &forge).await;
    seals::recovery_is_bounded_by_the_held_seal(harness, &forge).await;
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use logkeeper_contract::{CellId, DbId, DbRef, NoRoots, NodeId, PoolId, RootFetch};

    use super::{LogHarness, run, run_advances, run_equivocation, run_live_move};
    use crate::MemoryLog;

    struct Reference {
        world: Arc<Mutex<crate::MemoryLogWorld>>,
    }

    impl LogHarness for Reference {
        type Log = MemoryLog;
        fn node_with(&self, n: u8, roots: Arc<dyn RootFetch>) -> MemoryLog {
            MemoryLog::handle(
                &self.world,
                self.key(n),
                NodeId(u128::from(n)),
                CellId::new("cell").unwrap(),
                PoolId::new("pool").unwrap(),
                roots,
            )
        }
        fn node_in(&self, n: u8, pool: PoolId) -> MemoryLog {
            MemoryLog::handle(
                &self.world,
                self.key(n),
                NodeId(u128::from(n)),
                CellId::new("cell").unwrap(),
                pool,
                Arc::new(NoRoots),
            )
        }
        fn outsider(&self) -> MemoryLog {
            MemoryLog::handle(
                &self.world,
                [0xee; 32],
                NodeId(99),
                CellId::new("cell").unwrap(),
                PoolId::new("elsewhere").unwrap(),
                Arc::new(NoRoots),
            )
        }
        fn stranger(&self) -> MemoryLog {
            MemoryLog::handle_in(
                &self.world,
                [0xef; 32],
                NodeId(98),
                CellId::new("cell").unwrap(),
                logkeeper_contract::DomainId::new("other-domain").unwrap(),
                PoolId::new("strangers").unwrap(),
                Arc::new(NoRoots),
            )
        }
        fn db(&self, n: u128) -> DbRef {
            DbRef {
                cell: CellId::new("cell").unwrap(),
                pool: PoolId::new("pool").unwrap(),
                db: DbId(n),
            }
        }
        fn quiet(&self) -> Duration {
            Duration::from_secs(60)
        }
        fn key(&self, n: u8) -> [u8; 32] {
            [n; 32]
        }
        fn verifier(&self) -> Arc<dyn logkeeper_contract::IdentityVerifier> {
            self.world.lock().unwrap().identities()
        }
    }

    #[test]
    fn the_reference_pool_feed_conforms() {
        let world = MemoryLog::world(Duration::from_secs(60));
        let reference = Reference {
            world: Arc::clone(&world),
        };
        crate::test_support::block_on(run_advances(&reference));
    }

    #[test]
    fn the_reference_log_conforms() {
        let reference = Reference {
            world: MemoryLog::world(Duration::from_secs(60)),
        };
        crate::test_support::block_on(async {
            run(&reference).await;
            run_live_move(&reference).await;
            run_equivocation(&reference, |segment| {
                reference.world.lock().unwrap().forge_resign(segment.id);
            })
            .await;
        });
    }
}
