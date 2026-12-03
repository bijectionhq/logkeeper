//! Fold uncertain batch effects over the admitted per-record decisions.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use super::{
    append_last, arg_ok,
    decision::{Caller, Change, Limits, Mutation, State, decide},
};

#[derive(Clone, Copy)]
pub(crate) struct Record {
    pub(crate) bytes: u64,
    pub(crate) matches_original: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Batch<'a> {
    pub(crate) epoch: u64,
    pub(crate) at: u64,
    pub(crate) records: &'a [Record],
    pub(crate) any_record_too_large: bool,
    pub(crate) total: u128,
}

#[cfg(verus_keep_ghost)]
verus! {
    use super::decision::{last, spec_decide};

    pub(crate) struct Run {
        pub(crate) state: State,
        pub(crate) open: bool,
        pub(crate) placed: Seq<usize>,
    }

    pub(crate) open spec fn spec_mutation(batch: Batch, index: usize) -> Mutation {
        let record = batch.records@[index as int];
        Mutation::Append {
            epoch: batch.epoch,
            at: (batch.at as int + index as int) as u64,
            count: 1,
            any_record_too_large: false,
            total_bytes: record.bytes as u128,
            matching: record.matches_original,
            added_bytes: record.bytes as u128,
        }
    }

    pub(crate) open spec fn step(limits: Limits, caller: Caller, batch: Batch, run: Run, index: usize) -> Run {
        if !run.open {
            run
        } else {
            let plan = spec_decide(limits, Some(run.state), caller, spec_mutation(batch, index));
            match plan.success {
                None => Run { open: false, ..run },
                Some(success) => match success.change {
                    Some(Change::Append { from, .. }) => Run {
                        state: State {
                            head: from,
                            retained: (run.state.retained as int + batch.records@[index as int].bytes as int) as u64,
                            ..run.state
                        },
                        placed: run.placed.push(index),
                        ..run
                    },
                    _ => run,
                },
            }
        }
    }

    pub(crate) open spec fn run_prefix(limits: Limits, state: State, caller: Caller, batch: Batch, count: nat) -> Run
        decreases count,
    {
        if count == 0 {
            Run { state, open: true, placed: Seq::empty() }
        } else {
            step(limits, caller, batch, run_prefix(limits, state, caller, batch, (count - 1) as nat),
                (count - 1) as usize)
        }
    }

    pub(crate) open spec fn spec_effects(
        limits: Limits,
        state: Option<State>,
        caller: Caller,
        batch: Batch,
    ) -> Seq<usize> {
        match state {
            Some(state) if batch.records@.len() > 0
                && batch.records@.len() <= 4096
                && !batch.any_record_too_large
                && (batch.records@.len() == 1 || batch.total as int <= limits.max_batch as int)
                && last(batch.at, batch.records@.len() as usize).is_some() =>
                    run_prefix(limits, state, caller, batch, batch.records@.len()).placed,
            _ => Seq::empty(),
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires state matches Some(live) ==> live.head < u64::MAX,
    ensures out@ == spec_effects(limits, state, caller, batch),
))]
pub(crate) fn append(
    limits: Limits,
    state: Option<State>,
    caller: Caller,
    batch: Batch<'_>,
) -> Vec<usize> {
    let mut placed = Vec::new();
    let Some(initial) = state else { return placed };
    let count = batch.records.len();
    let args = arg_ok(
        count,
        batch.any_record_too_large,
        batch.total,
        limits.max_batch,
    );
    if args.empty || args.count || args.record || args.batch {
        return placed;
    }
    let Some(_final_position) = append_last(batch.at, count) else {
        return placed;
    };

    let mut current = initial;
    let mut open = true;
    let mut index = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            0 < count <= 4096,
            count == batch.records@.len(),
            !batch.any_record_too_large,
            count == 1 || batch.total as int <= limits.max_batch as int,
            _final_position as int == batch.at as int + count as int - 1,
            _final_position < u64::MAX,
            index <= count,
            current.head < u64::MAX,
            current == run_prefix(limits, initial, caller, batch, index as nat).state,
            open == run_prefix(limits, initial, caller, batch, index as nat).open,
            placed@ == run_prefix(limits, initial, caller, batch, index as nat).placed,
        decreases count - index,
    ))]
    while index < count {
        if open {
            let record = batch.records[index];
            let mutation = Mutation::Append {
                epoch: batch.epoch,
                at: batch.at + index as u64,
                count: 1,
                any_record_too_large: false,
                total_bytes: record.bytes as u128,
                matching: record.matches_original,
                added_bytes: record.bytes as u128,
            };
            let plan = decide(limits, Some(current), caller, mutation);
            match plan.success {
                None => open = false,
                Some(success) => {
                    if let Some(Change::Append { from, .. }) = success.change {
                        #[cfg(verus_keep_ghost)]
                        proof! {
                            assert(from == batch.at + index as u64);
                            assert(current.retained as int + record.bytes as int <= limits.quota as int);
                        }
                        current.head = from;
                        current.retained += record.bytes;
                        placed.push(index);
                    }
                }
            }
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            reveal_with_fuel(run_prefix, 2);
            assert(current == run_prefix(limits, initial, caller, batch, (index as nat + 1)).state);
            assert(open == run_prefix(limits, initial, caller, batch, (index as nat + 1)).open);
            assert(placed@ == run_prefix(limits, initial, caller, batch, (index as nat + 1)).placed);
        }
        index += 1;
    }
    placed
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires state matches Some(live) ==> live.head < u64::MAX,
    ensures out == match spec_decide(limits, state, caller, mutation).success {
        Some(success) => success.change,
        None => None,
    },
))]
pub(crate) fn single(
    limits: Limits,
    state: Option<State>,
    caller: Caller,
    mutation: Mutation,
) -> Option<Change> {
    match decide(limits, state, caller, mutation).success {
        Some(success) => success.change,
        None => None,
    }
}
