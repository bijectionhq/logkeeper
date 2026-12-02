//! Pure sequential rules for the next journal contract.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(not(verus_keep_ghost))]
#[path = "spec/model.rs"]
mod model;
#[cfg(not(verus_keep_ghost))]
pub use model::*;

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Copy, Debug, PartialEq, Eq))]
pub enum SealDecision {
    Install,
    Same,
    Fenced,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Copy, Debug, PartialEq, Eq))]
pub struct ArgDecision {
    pub empty: bool,
    pub count: bool,
    pub record: bool,
    pub batch: bool,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Copy, Debug, PartialEq, Eq))]
pub struct PutRefusals {
    pub fenced: bool,
    pub ended: bool,
    pub trimmed: bool,
    pub conflict: bool,
    pub full: bool,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Copy, Debug, PartialEq, Eq))]
pub enum TrimDecision {
    Fenced,
    Conflict,
    Advance(u64),
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Copy, Debug, PartialEq, Eq))]
pub enum EndDecision {
    Fenced,
    Ended(u64),
    Conflict,
    Install,
    Same,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Copy, Debug, PartialEq, Eq))]
pub enum CreateDecision {
    Unauthorized,
    Ended(u64),
    Install,
    Same,
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (sealed matches Some((e, p)) && e == epoch && p == proposal)
))]
pub fn holds(sealed: Option<(u64, u128)>, epoch: u64, proposal: u128) -> bool {
    match sealed {
        Some((e, p)) => e == epoch && p == proposal,
        None => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match sealed {
        None => SealDecision::Install,
        Some((e, p)) =>
            if epoch > e { SealDecision::Install }
            else if epoch == e && proposal == p { SealDecision::Same }
            else { SealDecision::Fenced },
    }
))]
pub fn decide_seal(sealed: Option<(u64, u128)>, epoch: u64, proposal: u128) -> SealDecision {
    match sealed {
        Some((e, p)) if epoch <= e => {
            if epoch == e && proposal == p {
                SealDecision::Same
            } else {
                SealDecision::Fenced
            }
        }
        _ => SealDecision::Install,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (ArgDecision {
        empty: count == 0,
        count: count > 4096,
        record: any_record_too_large,
        batch: count > 1 && total as int > max_append_bytes as int,
    })
))]
pub fn arg_ok(
    count: usize,
    any_record_too_large: bool,
    total: u128,
    max_append_bytes: usize,
) -> ArgDecision {
    ArgDecision {
        empty: count == 0,
        count: count > 4096,
        record: any_record_too_large,
        batch: count > 1 && total > max_append_bytes as u128,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (PutRefusals {
        fenced: !held,
        ended: ended && at as int == head as int + 1,
        trimmed: at < floor,
        conflict: at == 0 || at as int > head as int + 1 || (at <= head && !identical),
        full: at as int == head as int + 1 && !room,
    })
))]
pub fn decide_put(
    held: bool,
    ended: bool,
    at: u64,
    floor: u64,
    head: u64,
    identical: bool,
    room: bool,
) -> PutRefusals {
    let extending = at > head && at - head == 1;
    PutRefusals {
        fenced: !held,
        ended: ended && extending,
        trimmed: at < floor,
        conflict: at == 0 || at > head && at - head > 1 || at <= head && !identical,
        full: extending && !room,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if !held { TrimDecision::Fenced }
        else if through > head { TrimDecision::Conflict }
        else if floor > through { TrimDecision::Advance(floor) }
        else if through < 18446744073709551615 { TrimDecision::Advance((through + 1) as u64) }
        else { TrimDecision::Conflict }
))]
pub fn decide_trim(held: bool, through: u64, floor: u64, head: u64) -> TrimDecision {
    if !held {
        TrimDecision::Fenced
    } else if through > head {
        TrimDecision::Conflict
    } else if through < floor {
        TrimDecision::Advance(floor)
    } else if through < u64::MAX {
        TrimDecision::Advance(through + 1)
    } else {
        TrimDecision::Conflict
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if !held { EndDecision::Fenced } else {
        match ended {
            Some(z) => if size == z { EndDecision::Same } else { EndDecision::Ended(z) },
            None => if size == head { EndDecision::Install } else { EndDecision::Conflict },
        }
    }
))]
pub fn decide_end(held: bool, ended: Option<u64>, size: u64, head: u64) -> EndDecision {
    if !held {
        return EndDecision::Fenced;
    }
    match ended {
        Some(z) if size == z => EndDecision::Same,
        Some(z) => EndDecision::Ended(z),
        None if size == head => EndDecision::Install,
        None => EndDecision::Conflict,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if !may_write { CreateDecision::Unauthorized } else {
        match ended {
            Some(z) => CreateDecision::Ended(z),
            None => if created { CreateDecision::Same } else { CreateDecision::Install },
        }
    }
))]
pub fn decide_create(may_write: bool, created: bool, ended: Option<u64>) -> CreateDecision {
    if !may_write {
        return CreateDecision::Unauthorized;
    }
    match ended {
        Some(z) => CreateDecision::Ended(z),
        None if created => CreateDecision::Same,
        None => CreateDecision::Install,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (stored_epoch == epoch && same_bytes)
))]
pub fn identical(stored_epoch: u64, epoch: u64, same_bytes: bool) -> bool {
    stored_epoch == epoch && same_bytes
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (refusal_count == 0)
))]
pub(crate) fn may_commit(refusal_count: usize) -> bool {
    refusal_count == 0
}
