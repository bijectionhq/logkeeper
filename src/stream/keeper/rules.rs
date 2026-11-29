//! Keeper decisions. Disk reads needed to compare a retry are supplied in the view.
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == !deleted))]
pub(crate) fn live(deleted: bool) -> bool {
    !deleted
}

/// Create admits a genesis member under a history key it holds, and never
/// over a tombstone or a departed copy (section 4.2).
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (named && key_held && !deleted && !departed)
))]
pub(crate) fn may_create(named: bool, key_held: bool, deleted: bool, departed: bool) -> bool {
    named && key_held && !deleted && !departed
}

/// Discard drops a copy only when the verified tip excludes this keeper and
/// covers its committed chain (section 5.7).
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (!member_of_tip && authority_links >= committed)
))]
pub(crate) fn may_discard(member_of_tip: bool, authority_links: u64, committed: u64) -> bool {
    !member_of_tip && authority_links >= committed
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (!has_promise || current < epoch || (current == epoch && same_identity))
))]
pub(crate) fn may_seal(has_promise: bool, current: u64, epoch: u64, same_identity: bool) -> bool {
    !has_promise || current < epoch || (current == epoch && same_identity)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (same_owner && stored == requested)
))]
pub(super) fn seal_matches(same_owner: bool, stored: u128, requested: u128) -> bool {
    same_owner && stored == requested
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (epoch <= promised && first == next && first <= last && last <= tail)
))]
pub(super) fn valid_epoch_run(
    epoch: u64,
    promised: u64,
    first: u64,
    last: u64,
    next: u64,
    tail: u64,
) -> bool {
    epoch <= promised && first == next && first <= last && last <= tail
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if len == 0 { 1 } else { len as u64 }
))]
pub(crate) fn record_charge(len: usize) -> u64 {
    len.max(1) as u64
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if used as int + charge as int > 18446744073709551615 {
        18446744073709551615u64
    } else {
        (used as int + charge as int) as u64
    }
))]
pub(super) fn add_charge(used: u64, charge: u64) -> u64 {
    used.saturating_add(charge)
}

/// A cut in the records, clipped to either end of the retained range.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if at < floor { 0 }
        else if at as int - floor as int > count as int { count }
        else { (at as int - floor as int) as usize }
))]
pub(super) fn retained_offset(floor: u64, count: usize, at: u64) -> usize {
    at.saturating_sub(floor).min(count as u64) as usize
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if floor <= at && (at as int - floor as int) < count as int {
        Some((at as int - floor as int) as usize)
    } else {
        None
    }
))]
pub(super) fn retained_index(floor: u64, count: usize, at: u64) -> Option<usize> {
    if at < floor {
        return None;
    }
    let index = retained_offset(floor, count, at);
    if index < count { Some(index) } else { None }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (first <= at && at <= last)))]
pub(super) fn epoch_run_contains(first: u64, last: u64, at: u64) -> bool {
    first <= at && at <= last
}

/// The first incoming position that can replace local history.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if head >= from && head >= requested_floor && head >= floor {
        if head == 18446744073709551615 { head } else { (head as int + 1) as u64 }
    } else if from >= requested_floor && from >= floor { from }
    else if requested_floor >= floor { requested_floor } else { floor }
))]
pub(super) fn sync_start(from: u64, requested_floor: u64, floor: u64, head: u64) -> u64 {
    from.max(requested_floor)
        .max(floor)
        .max(head.saturating_add(1))
}

/// Number of existing staged records to keep when replacing the suffix at `start`.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if from <= start && start as int - from as int <= count as int {
        Some((start as int - from as int) as usize)
    } else {
        None
    }
))]
pub(super) fn staged_prefix(from: u64, count: usize, start: u64) -> Option<usize> {
    let keep = start.checked_sub(from)?;
    if keep <= count as u64 {
        Some(keep as usize)
    } else {
        None
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (from > head || identical)))]
pub(crate) fn preserves_head(from: u64, head: u64, identical: bool) -> bool {
    from > head || identical
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (promised && synced)))]
pub(crate) fn may_append(promised: bool, synced: bool) -> bool {
    promised && synced
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (through <= head)))]
pub(crate) fn may_trim(through: u64, head: u64) -> bool {
    through <= head
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == current))]
pub(crate) fn checked_tail(current: u64, _request_epoch: u64) -> u64 {
    current
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == head))]
pub(crate) fn read_head(head: u64, _accepted: u64) -> u64 {
    head
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (deleted || deleting)))]
pub(crate) fn tombstone(deleted: bool, deleting: bool) -> bool {
    deleted || deleting
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (current <= next && next <= tail && 0 < floor && floor as int <= next as int + 1)
))]
pub(crate) fn sync_head_valid(current: u64, next: u64, tail: u64, floor: u64) -> bool {
    current <= next && next <= tail && floor > 0 && floor - 1 <= next
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (nonempty && last <= tail && identical)))]
pub(crate) fn append_retry(nonempty: bool, last: u64, tail: u64, identical: bool) -> bool {
    nonempty && last <= tail && identical
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (floor <= from)))]
pub(crate) fn may_read(floor: u64, from: u64) -> bool {
    floor <= from
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (current && synced && member && changed == 1)))]
pub(crate) fn may_replace(current: bool, synced: bool, member: bool, changed: usize) -> bool {
    current && synced && member && changed == 1
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (first != 0 && second != 0 && third != 0
        && first != second && first != third && second != third)
))]
pub(crate) fn valid_ensemble_ids(first: u128, second: u128, third: u128) -> bool {
    first != 0 && second != 0 && third != 0 && first != second && first != third && second != third
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (to, false)))]
pub(crate) fn install_ensemble<T>(to: T) -> (T, bool) {
    (to, false)
}

pub(crate) enum ReplaceDecision {
    Fenced,
    NotSynced,
    Replaced,
    WrongEnsemble,
    Unauthorized,
    Persist,
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out ==
    if !promised { ReplaceDecision::Fenced }
    else if !synced { ReplaceDecision::NotSynced }
    else if installed { ReplaceDecision::Replaced }
    else if !current { ReplaceDecision::WrongEnsemble }
    else if valid && member && changed == 1 { ReplaceDecision::Persist }
    else { ReplaceDecision::Unauthorized }
))]
pub(crate) fn decide_replace(
    promised: bool,
    synced: bool,
    installed: bool,
    current: bool,
    valid: bool,
    member: bool,
    changed: usize,
) -> ReplaceDecision {
    if !promised {
        ReplaceDecision::Fenced
    } else if !synced {
        ReplaceDecision::NotSynced
    } else if installed {
        ReplaceDecision::Replaced
    } else if !current {
        ReplaceDecision::WrongEnsemble
    } else if valid && may_replace(current, synced, member, changed) {
        ReplaceDecision::Persist
    } else {
        ReplaceDecision::Unauthorized
    }
}

#[cfg(not(verus_keep_ghost))]
pub use implementation::Limits;
#[cfg(not(verus_keep_ghost))]
pub(super) use implementation::{
    Decision, Plan, StreamView, decide, installs_floor, last, promised, valid_limits, valid_runs,
};

#[cfg(verus_keep_ghost)]
verus! {
    pub type Lengths = spec_fn(int) -> nat;

    pub(super) open spec fn quota_total(lengths: spec_fn(int) -> nat, count: nat) -> nat
        decreases count,
    {
        if count == 0 {
            0
        } else {
            let last = lengths(count as int - 1);
            quota_total(lengths, (count - 1) as nat) + if last == 0 { 1 } else { last }
        }
    }

    pub(super) open spec fn clamp_quota(total: nat) -> nat {
        if total > u64::MAX as nat { u64::MAX as nat } else { total }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        forall|i: usize| i < count ==> #[trigger] call_requires(length, (i,)),
        forall|i: usize, n: usize| i < count && #[trigger] call_ensures(length, (i,), n)
            ==> n as nat == lengths@(i as int),
    ensures out as nat == clamp_quota(quota_total(lengths@, count as nat)),
))]
pub(super) fn quota_charge(
    count: usize,
    length: impl Fn(usize) -> usize,
    #[cfg(verus_keep_ghost)] lengths: Ghost<Lengths>,
) -> u64 {
    let mut used = 0;
    let mut index = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            index <= count,
            forall|i: usize| i < count ==> #[trigger] call_requires(length, (i,)),
            forall|i: usize, n: usize| i < count && #[trigger] call_ensures(length, (i,), n)
                ==> n as nat == lengths@(i as int),
            used as nat == clamp_quota(quota_total(lengths@, index as nat)),
        decreases count - index,
    ))]
    while index < count {
        let charge = record_charge(length(index));
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(quota_total(lengths@, (index + 1) as nat)
                == quota_total(lengths@, index as nat) + charge as nat);
        }
        used = add_charge(used, charge);
        index += 1;
    }
    used
}

#[cfg(not(verus_keep_ghost))]
mod implementation {
    use super::*;
    use crate::stream::{
        codec::PAGE_BYTES,
        wire::{self, *},
    };

    /// Byte limits are per stream. The request limit bounds each round queue.
    #[derive(Clone, Copy, Debug)]
    #[cfg_attr(
        feature = "stream",
        derive(serde::Deserialize),
        serde(deny_unknown_fields)
    )]
    pub struct Limits {
        pub stream_quota_bytes: u64,
        pub max_record_bytes: u32,
        pub round_bytes_per_stream: usize,
        pub round_requests: usize,
    }

    impl Default for Limits {
        fn default() -> Self {
            Self {
                stream_quota_bytes: 8 * 1024 * 1024 * 1024,
                max_record_bytes: 32 * 1024 * 1024,
                round_bytes_per_stream: 4 * 1024 * 1024,
                round_requests: 64,
            }
        }
    }

    /// What an Append's or Sync's entries do to the held history, found by
    /// comparing them with the retained records and the chain.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct Plan {
        /// The record tail after an Append, or the last record of a Sync.
        pub tail: Lsn,
        /// The chain tail after the request.
        pub chain_tail: LinkIndex,
        /// Whether an Append extends the held entries.
        pub extends: bool,
        /// The stored lengths of the new records of an Append, or of every
        /// record of a Sync.
        pub lens: Vec<usize>,
        /// Whether a Sync's records at or below the compared bound equal the held ones.
        pub identical: bool,
        /// Whether the request's `(head, chain_head)` is a publication cut.
        pub cut: bool,
        /// Whether a Sync's links are all held, for a retry at the synced epoch.
        pub synced_links: bool,
    }

    /// A projection of the stream plus facts obtained by comparing retained payloads.
    pub(crate) struct StreamView<'a> {
        pub keeper: KeeperId,
        pub durable: Option<&'a wire::StreamView>,
        pub deleted: bool,
        /// The floor and tail of an incomplete Sync's history.
        pub staged: Option<(Lsn, Lsn)>,
        pub identity: &'a Identity,
        pub seal_allowed: bool,
        pub identical: bool,
        pub retained_bytes: u64,
        /// An Append's or Sync's entries checked against the held history.
        pub plan: Option<Result<Plan, Refusal>>,
        /// For a Seal, the links this keeper committed after the caller's chain head.
        pub stale: Option<Vec<CertifiedLink>>,
        /// The request carries a certificate this keeper does not hold.
        pub certified: bool,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Decision {
        Reply(Reply),
        Persist,
        Page { through: Lsn },
    }

    fn refuse(refusal: Refusal) -> Decision {
        Decision::Reply(Reply::Refused(refusal))
    }

    fn fenced(state: &wire::StreamView) -> Decision {
        refuse(Refusal::Fenced {
            promised: state
                .promised
                .as_ref()
                .map_or(Epoch(0), |(epoch, ..)| *epoch),
        })
    }

    fn wrong_ensemble(state: &wire::StreamView) -> Decision {
        refuse(Refusal::WrongEnsemble {
            ensemble: state.ensemble,
        })
    }

    fn valid_ensemble(ensemble: &[KeeperId; 3]) -> bool {
        let [KeeperId(first), KeeperId(second), KeeperId(third)] = *ensemble;
        valid_ensemble_ids(first, second, third)
    }

    fn synced(tail: Lsn) -> Decision {
        Decision::Reply(Reply::Synced {
            tail,
            shares: Vec::new(),
            admission: None,
        })
    }

    fn appended(state: &wire::StreamView) -> Decision {
        Decision::Reply(Reply::Appended {
            tail: state.tail,
            chain_tail: state.chain_tail,
            shares: Vec::new(),
            admission: None,
        })
    }

    // Reserve one LSN to represent the floor of a fully trimmed stream.
    pub(crate) fn last(from: Lsn, count: usize) -> Option<Lsn> {
        from.0
            .checked_sub(1)?
            .checked_add(count as u64)
            .filter(|tail| *tail != u64::MAX)
            .map(Lsn)
    }

    fn capacity(lens: &[usize], retained: u64, floor: Lsn, limits: &Limits) -> Option<Decision> {
        if lens.iter().any(|len| *len > limits.max_record_bytes as usize) {
            return Some(refuse(Refusal::TooLarge {
                max: limits.max_record_bytes,
            }));
        }
        let bytes = add_charge(retained, quota_charge(lens.len(), |i| lens[i]));
        (bytes > limits.stream_quota_bytes).then(|| refuse(Refusal::Full { floor }))
    }

    pub(crate) fn valid_runs(epoch: Epoch, from: Lsn, tail: Lsn, runs: &[EpochRun]) -> bool {
        let mut next = from.0;
        for run in runs {
            if !valid_epoch_run(run.epoch.0, epoch.0, run.first.0, run.last.0, next, tail.0) {
                return false;
            }
            next = run.last.0 + 1;
        }
        next == tail.0 + 1
    }

    pub(crate) fn installs_floor(state: &wire::StreamView, request: &Request) -> bool {
        matches!(request, Request::Sync {
            epoch, floor, from, entries, runs, head, complete: false, ..
        } if state.synced == Some(*epoch)
            && floor == from && floor.0.checked_sub(1) == Some(head.0)
            && entries.is_empty() && runs.is_empty())
    }

    pub(crate) fn promised(state: &wire::StreamView, epoch: Epoch, identity: &Identity) -> bool {
        state
            .promised
            .as_ref()
            .is_some_and(|(current, owner, _)| *current == epoch && owner == identity)
    }

    /// The checked entries of an Append or Sync whose promise and floor passed.
    fn plan<'a>(view: &'a StreamView<'_>, state: &wire::StreamView) -> Result<&'a Plan, Decision> {
        match &view.plan {
            Some(Ok(plan)) => Ok(plan),
            Some(Err(refusal)) => Err(refuse(refusal.clone())),
            None => Err(refuse(Refusal::Conflict { head: state.head })),
        }
    }

    pub(crate) fn decide(view: &StreamView<'_>, request: &Request, limits: &Limits) -> Decision {
        if let Request::Delete { ensemble, .. } = request {
            if let Some(state) = view.durable {
                if *ensemble != state.ensemble {
                    return wrong_ensemble(state);
                }
            }
            if view.deleted {
                return Decision::Reply(Reply::Deleted);
            }
            if !valid_ensemble(ensemble) || !ensemble.contains(&view.keeper) {
                return refuse(Refusal::Unauthorized);
            }
            return if tombstone(view.deleted, true) {
                Decision::Persist
            } else {
                Decision::Reply(Reply::Deleted)
            };
        }
        if !live(view.deleted) {
            return refuse(Refusal::Deleted);
        }
        if let Request::CreateCopy { ensemble, .. } = request {
            if view.durable.is_some() {
                return Decision::Reply(Reply::Created);
            }
            if !valid_ensemble(ensemble) {
                return refuse(Refusal::Unauthorized);
            }
            return Decision::Persist;
        }
        let Some(state) = view.durable else {
            return refuse(Refusal::NotFound);
        };
        let promised = |epoch| promised(state, epoch, view.identity);

        match request {
            Request::Seal {
                epoch,
                ensemble,
                proposal,
                ..
            } => {
                if !view.seal_allowed {
                    return refuse(Refusal::Unauthorized);
                }
                if *ensemble != state.ensemble {
                    return wrong_ensemble(state);
                }
                if let Some(links) = &view.stale {
                    return refuse(Refusal::Stale {
                        links: links.clone(),
                    });
                }
                let current = state.promised.as_ref().map_or(0, |(current, ..)| current.0);
                let identical = state.promised.as_ref().is_some_and(|(current, owner, id)| {
                    seal_matches(current == epoch && owner == view.identity, *id, *proposal)
                });
                if !may_seal(state.promised.is_some(), current, epoch.0, identical) {
                    return fenced(state);
                }
                if identical && !view.certified {
                    Decision::Reply(Reply::Sealed {
                        view: state.clone(),
                        shares: Vec::new(),
                    })
                } else {
                    Decision::Persist
                }
            }
            Request::Sync {
                epoch,
                floor,
                from,
                head,
                complete,
                ..
            } => {
                if !promised(*epoch) {
                    return fenced(state);
                }
                // A synced replica can skip a prefix that the writer has already trimmed.
                // This Sync form never replaces the retained suffix or lowers the head.
                if installs_floor(state, request) {
                    return if *floor > state.floor || view.certified {
                        Decision::Persist
                    } else {
                        synced(state.tail)
                    };
                }
                let (floor, image_tail) =
                    view.staged.map_or((*floor, state.tail), |(staged, tail)| {
                        (staged.max(*floor), tail)
                    });
                if floor.0 == 0 || floor > *from || *from < state.floor {
                    return refuse(Refusal::BelowFloor { floor: state.floor });
                }
                let plan = match plan(view, state) {
                    Ok(plan) => plan,
                    Err(refusal) => return refusal,
                };
                let tail = plan.tail;
                if !sync_head_valid(state.head.0, head.0, tail.0, floor.0) || !plan.cut {
                    return refuse(Refusal::AboveHead { head: state.head });
                }
                if *from > Lsn(image_tail.0 + 1) && *from != floor {
                    return refuse(Refusal::Gap { head: state.head });
                }
                if !preserves_head(from.0, state.head.0, view.identical) {
                    return refuse(Refusal::Conflict { head: state.head });
                }
                if state.synced == Some(*epoch) {
                    return if *complete
                        && view.identical
                        && plan.synced_links
                        && tail <= state.tail
                        && *head == state.head
                        && floor <= state.floor
                    {
                        synced(state.tail)
                    } else {
                        refuse(Refusal::Conflict { head: state.head })
                    };
                }
                let start = sync_start(from.0, floor.0, state.floor.0, state.head.0);
                let skip = retained_offset(from.0, plan.lens.len(), start);
                capacity(&plan.lens[skip..], view.retained_bytes, state.floor, limits)
                    .unwrap_or(Decision::Persist)
            }
            Request::Append {
                epoch,
                at,
                head,
                chain_head,
                ..
            } => {
                // A synced learner accepts; the proposer decides what counts.
                if !may_append(promised(*epoch), state.synced == Some(*epoch)) {
                    return if promised(*epoch) {
                        refuse(Refusal::NotSynced)
                    } else {
                        fenced(state)
                    };
                }
                if *at < state.floor {
                    return refuse(Refusal::BelowFloor { floor: state.floor });
                }
                let plan = match plan(view, state) {
                    Ok(plan) => plan,
                    Err(refusal) => return refusal,
                };
                if *head > plan.tail || !plan.cut {
                    return refuse(Refusal::AboveHead { head: state.head });
                }
                if !plan.extends {
                    return if *head > state.head || *chain_head > state.chain_head || view.certified
                    {
                        Decision::Persist
                    } else {
                        appended(state)
                    };
                }
                capacity(&plan.lens, view.retained_bytes, state.floor, limits)
                    .unwrap_or(Decision::Persist)
            }
            Request::Trim { epoch, through, .. } => {
                if !promised(*epoch) {
                    return fenced(state);
                }
                if state.synced != Some(*epoch) {
                    return refuse(Refusal::NotSynced);
                }
                if !may_trim(through.0, state.head.0) {
                    return refuse(Refusal::AboveHead { head: state.head });
                }
                if *through < state.floor {
                    Decision::Reply(Reply::Trimmed { floor: state.floor })
                } else {
                    Decision::Persist
                }
            }
            Request::Check { epoch, .. } => {
                let mut checked = state.clone();
                checked.tail = Lsn(checked_tail(state.tail.0, epoch.0));
                Decision::Reply(Reply::Checked(checked))
            }
            Request::Read { from, .. } if !may_read(state.floor.0, from.0) => {
                refuse(Refusal::BelowFloor { floor: state.floor })
            }
            Request::Read { .. } => Decision::Page {
                through: Lsn(read_head(state.head.0, state.tail.0)),
            },
            Request::Recover { epoch, from, .. } => {
                if !promised(*epoch) {
                    return fenced(state);
                }
                if !may_read(state.floor.0, from.0) {
                    return refuse(Refusal::BelowFloor { floor: state.floor });
                }
                Decision::Page {
                    through: state.tail,
                }
            }
            Request::Replace {
                epoch, from, to, ..
            } => {
                let changed = from.iter().zip(to).filter(|(a, b)| a != b).count();
                match decide_replace(
                    promised(*epoch),
                    state.synced == Some(*epoch),
                    state.ensemble == *to,
                    state.ensemble == *from,
                    valid_ensemble(to),
                    to.contains(&view.keeper),
                    changed,
                ) {
                    ReplaceDecision::Fenced => fenced(state),
                    ReplaceDecision::NotSynced => refuse(Refusal::NotSynced),
                    ReplaceDecision::Replaced => Decision::Reply(Reply::Replaced),
                    ReplaceDecision::WrongEnsemble => wrong_ensemble(state),
                    ReplaceDecision::Unauthorized => refuse(Refusal::Unauthorized),
                    ReplaceDecision::Persist => Decision::Persist,
                }
            }
            // The keeper decides the chain requests from the chain, serves the
            // proof reads from its ledger, and splits envelopes and answers
            // listings before any per-stream decision.
            Request::Envelope(_)
            | Request::Create { .. }
            | Request::Join { .. }
            | Request::Discard { .. }
            | Request::Chain { .. }
            | Request::Leaves { .. }
            | Request::Path { .. }
            | Request::Consistency { .. }
            | Request::List { .. }
            | Request::Authenticated { .. }
            | Request::StageOriginal { .. }
            | Request::AppendOriginal { .. }
            | Request::SyncOriginal { .. }
            | Request::ProveOriginal { .. } => refuse(Refusal::Unauthorized),
            Request::CreateCopy { .. } | Request::Delete { .. } => unreachable!(),
        }
    }

    pub(crate) fn valid_limits(limits: &Limits) -> bool {
        // Leave room for one recovery record, its epoch run, and the Sync header.
        (limits.max_record_bytes as usize) <= PAGE_BYTES - 128
    }
}
