use super::{
    gate::{Cover, GateInput, GateState, Stage, advance_spec, all_covered, completion_step, cover_le,
        cover_published, gate_halt, ready_spec, release_spec, stage_code},
    plan::{leaves_cover, ledger_complete, reserve_admits},
    sigma::{activity_next, record_material_present},
    wal_replay::{CONTEXT_BYTES, OPERATION_TAG, encode_logged, entry_complete, gone_after,
        operation_body, split_logged},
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

    // A halted gate has no in-flight phase. Keep its last physical positions
    // in the proof history, as in the Lean gate's absorbing stopped state.
    struct Positions {
        published: Cover,
        pending: Cover,
        synced: Cover,
        written: Cover,
    }

    spec fn positions(state: GateState) -> Positions {
        let stage = stage_code(state.stage);
        Positions {
            published: state.published,
            pending: if stage == 4 { state.target } else { state.published },
            synced: if 3 <= stage <= 4 { state.target } else { state.published },
            written: if 2 <= stage <= 4 { state.target } else { state.published },
        }
    }

    spec fn valid_target(state: GateState) -> bool {
        cover_le(state.published, state.target)
            && all_covered(state.held, state.target)
            && (state.stage == Stage::Ready ==> state.target == state.published)
    }

    proof fn recovered_positions(published: Cover)
        ensures valid_target(ready_spec(published)),
    {}

    proof fn release_keeps_positions(state: GateState)
        ensures release_spec(state).0.held.len() == 0,
            release_spec(state).0.target == state.target,
            release_spec(state).0.published == state.published,
            release_spec(state).0.stage == state.stage
                || release_spec(state).0.stage == Stage::Halted,
            all_covered(state.held, state.published) ==> release_spec(state).0.stage == state.stage,
    {}

    proof fn positions_monotone(state: GateState, event: GateInput)
        requires valid_target(state),
        ensures
            ({
                let next = advance_spec(state, event).0;
                let before = positions(state);
                let after = if next.stage == Stage::Halted { before } else { positions(next) };
                valid_target(next)
                    && after.published == next.published
                    && cover_le(before.published, after.published)
                    && cover_le(before.pending, after.pending)
                    && cover_le(before.synced, after.synced)
                    && cover_le(before.written, after.written)
                    && cover_le(after.published, after.pending)
                    && cover_le(after.pending, after.synced)
                    && cover_le(after.synced, after.written)
            }),
    {
        match event {
            GateInput::Planned(end, held) => {
                release_keeps_positions(GateState {
                    stage: state.stage, target: end, published: state.published, held,
                });
            },
            GateInput::Written(_) => (),
            GateInput::Synced(_) => (),
            GateInput::Renamed(_) => (),
            GateInput::Published(end) => {
                release_keeps_positions(GateState {
                    stage: Stage::Ready, target: state.target, published: end, held: state.held,
                });
            },
            GateInput::Failed => (),
        }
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

    fn plan_applies_decoded_log_entry(context: &[u8; CONTEXT_BYTES], request: &[u8])
        requires request@.len() > 0,
    {
        let encoded = encode_logged(context, request);
        let bytes = encoded.as_slice();
        assert(bytes@[0] == OPERATION_TAG);
        assert(bytes@.skip(1) =~= context@ + request@);
        let body = operation_body(bytes).unwrap();
        let (decoded_context, decoded_request) = split_logged(body).unwrap();
        assert(decoded_context@ =~= context@);
        assert(decoded_request@ =~= request@);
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
