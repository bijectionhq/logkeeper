//! Apply a journal delta after the shell projects byte lengths from the payload.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use super::{
    CommittedLog, EndDecision, Holder, advances_floor, committed, decide_end, install_seal,
};

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, PartialEq, Eq, Hash))]
pub(crate) struct LiveState<P> {
    pub(crate) log: CommittedLog<(u64, P)>,
    pub(crate) floor: u64,
    pub(crate) seals: Vec<(u64, Holder)>,
    pub(crate) ended: Option<u64>,
    pub(crate) retained: u64,
}

pub(crate) enum LiveDelta<P> {
    Seal(u64, Holder),
    Append {
        at: u64,
        entries: Vec<(u64, P)>,
        bytes: u128,
    },
    Trim {
        floor: u64,
        removed: u64,
    },
    End(u64),
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(crate) struct Snapshot<P> {
        pub(crate) log: Seq<(u64, P)>,
        pub(crate) floor: u64,
        pub(crate) seals: Seq<(u64, Holder)>,
        pub(crate) ended: Option<u64>,
        pub(crate) retained: u64,
    }

    pub(crate) open spec fn snapshot<P>(state: &LiveState<P>) -> Snapshot<P> {
        Snapshot {
            log: state.log@,
            floor: state.floor,
            seals: state.seals@,
            ended: state.ended,
            retained: state.retained,
        }
    }

    pub(crate) open spec fn ordered(seals: Seq<(u64, Holder)>) -> bool {
        forall|i: int, j: int| 0 <= i < j < seals.len() ==>
            (#[trigger] seals[i]).0 < (#[trigger] seals[j]).0
    }

    pub(crate) open spec fn writer_sealed(seals: Seq<(u64, Holder)>, epoch: u64) -> bool {
        exists|i: int| 0 <= i < seals.len()
            && (#[trigger] seals[i]).0 == epoch && seals[i].1 matches Holder::Session(_)
    }

    pub(crate) open spec fn spec_apply<P>(
        old: Snapshot<P>,
        change: &LiveDelta<P>,
    ) -> Option<Snapshot<P>> {
        match change {
            LiveDelta::Seal(epoch, holder) =>
                if old.seals.len() == 0 || old.seals[old.seals.len() as int - 1].0 < *epoch {
                    Some(Snapshot { seals: old.seals.push((*epoch, *holder)), ..old })
                } else {
                    None
                },
            LiveDelta::Append { at, entries, bytes } =>
                if old.ended.is_none()
                    && *at as int == old.log.len() + 1
                    && entries@.len() > 0
                    && *at as int + entries@.len() <= u64::MAX
                    && old.retained as int + *bytes as int <= u64::MAX
                    && (forall|i: int| 0 <= i < entries@.len() ==>
                        writer_sealed(old.seals, (#[trigger] entries@[i]).0))
                {
                    Some(Snapshot {
                        log: old.log + entries@,
                        retained: (old.retained as int + *bytes as int) as u64,
                        ..old
                    })
                } else {
                    None
                },
            LiveDelta::Trim { floor, removed } =>
                if old.floor < *floor
                    && *floor as int <= old.log.len() + 1
                    && *removed <= old.retained
                {
                    Some(Snapshot { floor: *floor, retained: (old.retained - *removed) as u64, ..old })
                } else {
                    None
                },
            LiveDelta::End(size) =>
                if old.ended.is_none() && *size as int == old.log.len() {
                    Some(Snapshot { ended: Some(*size), ..old })
                } else {
                    None
                },
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.log@ == Seq::<(u64, P)>::empty(),
        out.floor == 1,
        out.seals@ == Seq::<(u64, Holder)>::empty(),
        out.ended.is_none(),
        out.retained == 0,
))]
pub(crate) fn create<P>() -> LiveState<P> {
    LiveState {
        log: committed::empty(),
        floor: 1,
        seals: Vec::new(),
        ended: None,
        retained: 0,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires ordered(old(state).seals@), old(state).log@.len() < u64::MAX,
    ensures
        out == spec_apply(snapshot(old(state)), &change).is_some(),
        snapshot(final(state)) == match spec_apply(snapshot(old(state)), &change) {
            Some(next) => next,
            None => snapshot(old(state)),
        },
        ordered(final(state).seals@),
        final(state).log@.len() < u64::MAX,
        final(state).log@.take(old(state).log@.len() as int) == old(state).log@,
))]
pub(crate) fn apply<P>(state: &mut LiveState<P>, change: LiveDelta<P>) -> bool {
    let head = committed::records(&state.log).len() as u64;
    match change {
        LiveDelta::Seal(epoch, holder) => {
            #[cfg(verus_keep_ghost)]
            proof_decl! { let ghost before = state.seals@; }
            let installed = install_seal(&mut state.seals, epoch, holder);
            #[cfg(verus_keep_ghost)]
            proof! {
                if installed {
                    assert forall|i: int, j: int| 0 <= i < j < state.seals@.len() implies
                        (#[trigger] state.seals@[i]).0 < (#[trigger] state.seals@[j]).0 by {
                            if j == before.len() {
                                assert(state.seals@[j] == (epoch, holder));
                                assert(state.seals@[i] == before[i]);
                                if i < j - 1 {
                                    assert(before[i].0 < before[j - 1].0);
                                }
                            } else {
                                assert(state.seals@[i] == before[i]);
                                assert(state.seals@[j] == before[j]);
                            }
                        };
                }
            }
            installed
        }
        LiveDelta::Append { at, entries, bytes } => {
            if bytes > (u64::MAX - state.retained) as u128
                || !entries_have_writer_seals(&state.seals, &entries)
            {
                return false;
            }
            #[cfg(verus_keep_ghost)]
            proof_decl! { let ghost before = state.log@; }
            if !committed::append(&mut state.log, state.ended, at, entries) {
                return false;
            }
            #[cfg(verus_keep_ghost)]
            proof! {
                assert(state.log@.take(before.len() as int) =~= before);
            }
            state.retained += bytes as u64;
            true
        }
        LiveDelta::Trim { floor, removed } => {
            if !advances_floor(state.floor, floor, head) || removed > state.retained {
                return false;
            }
            state.floor = floor;
            state.retained -= removed;
            true
        }
        LiveDelta::End(size) => {
            if !matches!(
                decide_end(true, state.ended, size, head),
                EndDecision::Install
            ) {
                return false;
            }
            state.ended = Some(size);
            true
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires ordered(seals@),
    ensures
        out == (forall|i: int| 0 <= i < entries@.len() ==>
            writer_sealed(seals@, (#[trigger] entries@[i]).0)),
))]
fn entries_have_writer_seals<P>(seals: &[(u64, Holder)], entries: &[(u64, P)]) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= entries@.len(),
            ordered(seals@),
            forall|k: int| 0 <= k < i ==> writer_sealed(seals@, (#[trigger] entries@[k]).0),
        decreases entries@.len() - i,
    ))]
    while i < entries.len() {
        let epoch = entries[i].0;
        if !has_writer_seal(seals, epoch) {
            #[cfg(verus_keep_ghost)]
            proof! {
                assert(!writer_sealed(seals@, entries@[i as int].0));
            }
            return false;
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(writer_sealed(seals@, entries@[i as int].0));
        }
        i += 1;
    }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires ordered(seals@),
    ensures out == writer_sealed(seals@, epoch),
))]
fn has_writer_seal(seals: &[(u64, Holder)], epoch: u64) -> bool {
    let mut low = 0;
    let mut high = seals.len();
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            low <= high <= seals@.len(),
            ordered(seals@),
            forall|i: int| 0 <= i < low ==> (#[trigger] seals@[i]).0 < epoch,
            forall|i: int| high <= i < seals@.len() ==> (#[trigger] seals@[i]).0 > epoch,
        decreases high - low,
    ))]
    while low < high {
        let middle = low + (high - low) / 2;
        let (candidate, holder) = seals[middle];
        if candidate < epoch {
            #[cfg(verus_keep_ghost)]
            proof! {
                assert forall|i: int| 0 <= i <= middle implies (#[trigger] seals@[i]).0 < epoch by {
                    if i < middle {
                        assert(seals@[i].0 < seals@[middle as int].0);
                    }
                };
            }
            low = middle + 1;
        } else if candidate > epoch {
            #[cfg(verus_keep_ghost)]
            proof! {
                assert forall|i: int| middle <= i < seals@.len() implies (#[trigger] seals@[i]).0 > epoch by {
                    if i > middle {
                        assert(seals@[middle as int].0 < seals@[i].0);
                    }
                };
            }
            high = middle;
        } else {
            #[cfg(verus_keep_ghost)]
            proof! {
                assert forall|i: int| 0 <= i < seals@.len() && (#[trigger] seals@[i]).0 == epoch
                    implies i == middle by {
                        if i < middle {
                            assert(seals@[i].0 < seals@[middle as int].0);
                        } else if i > middle {
                            assert(seals@[middle as int].0 < seals@[i].0);
                        }
                    };
                if holder matches Holder::Session(_) {
                    assert(exists|i: int| 0 <= i < seals@.len()
                        && (#[trigger] seals@[i]).0 == epoch && seals@[i].1 matches Holder::Session(_));
                }
            }
            return matches!(holder, Holder::Session(_));
        }
    }
    false
}
