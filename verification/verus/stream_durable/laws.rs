use super::{
    gate::{completion_step, cover_published, gate_halt},
    plan::{leaves_cover, ledger_complete, reserve_admits},
    sigma::{activity_next, record_material_present},
    wal_replay::{entry_complete, gone_after},
};
use vstd::prelude::*;

verus! {
    fn release_requires_published_cover(sequence: u64, end: u64, pub_seq: u64, pub_end: u64) {
        let release = cover_published(sequence, end, pub_seq, pub_end);
        assert(release ==> sequence < pub_seq || sequence == pub_seq && end <= pub_end);
    }

    fn a_published_group_covers_its_reply_dependency(
        reads_seq: u64, reads_end: u64, held_seq: u64, held_end: u64,
        published_seq: u64, published_end: u64,
    ) {
        let covers_read = cover_published(reads_seq, reads_end, held_seq, held_end);
        let covers_reply = cover_published(held_seq, held_end, published_seq, published_end);
        let durable = cover_published(reads_seq, reads_end, published_seq, published_end);
        assert(covers_read && covers_reply ==> durable);
    }

    fn published_after_synced_and_renamed(stage: u8, event: u8, target_matches: bool) {
        let next = completion_step(stage, event, target_matches);
        assert(next == Some(0u8) <==> stage == 4 && event == 4 && target_matches);
        assert(next == Some(4u8) <==> stage == 3 && event == 3 && target_matches);
        assert(next == Some(3u8) <==> stage == 2 && event == 2 && target_matches);
        assert(next == Some(2u8) <==> stage == 1 && event == 1 && target_matches);
    }

    fn halt_is_absorbing(event_fails: bool) {
        let after_failure = gate_halt(false, true);
        let halted = gate_halt(after_failure, event_fails);
        assert(halted);
    }

    fn plan_last_fragment_applies(first: bool, last: bool) {
        let applies = entry_complete(first, last);
        assert(applies <==> first && last);
    }

    fn life_fold_gone_absorbing(operation_is_lose: bool) {
        let gone = gone_after(false, true);
        let still_gone = gone_after(gone, operation_is_lose);
        assert(still_gone);
    }

    fn may_discard_needs_durable_leaves(through: u64, leaves_durable: u64) {
        let allowed = leaves_cover(through, leaves_durable);
        assert(allowed <==> through <= leaves_durable);
    }

    fn accepted_reply_needs_complete_ledger(gap: u64, floor: u64) {
        let covered = ledger_complete(gap, floor);
        assert(covered ==> gap >= floor);
    }

    fn admitted_records_at_or_above_floor_have_bytes(at: u64, floor: u64, bytes: bool) {
        let represented = record_material_present(at, floor, bytes);
        assert(represented && at >= floor ==> bytes);
    }

    fn guard_sees_prior_activity(previous: u64, now: u64)
        requires previous <= now,
    {
        let touched = activity_next(previous, now, true);
        assert(touched == now);
        assert(now - touched == 0);
    }

    fn reserve_admits_record_free(free: u64, reserve: u64, bytes: u64) {
        let allowed = reserve_admits(false, free, reserve, bytes);
        assert(allowed);
    }
}
