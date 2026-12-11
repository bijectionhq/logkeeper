//! The head transition table (API-v1 §3, SPEC §9),
//! as one pure function over the shapes of the head, the requested next state
//! and what fencing the hot segment recovered. `logkeeper::Log::seal` and the
//! test kit's `MemoryLog::seal` decide through [`transition`] and only carry
//! out its effect; Verus proves it equal to the table and total
//! (`verification/verus/log_rules`).
//!
//! The law sees shapes, not values: positions as `u64`, chains as
//! `[u8; 32]`, and booleans for what it cannot compute itself (signatures,
//! SHA-256 folds, checkpoint verification).
//!
//! | Rule | Function |
//! | --- | --- |
//! | Seal table (§3.1 to §3.3) | [`transition`] |
//! | A given cut against the recovered end (Park, Moved from Hot) | `cut_at_end` |
//! | R88 live move: `Moved` from Hot without a checkpoint ends at the recovered end | `transition` |
//! | `base = end + 1` inside the position space | `install_at` |
//! | TERM-v1: the exact end | `terminal_end` |
//! | Split: the exact end with a distinct ending kind | `split_end` |
//! | Annex: keep an open head without fencing | `transition` with `SetAnnex` |
//! | Re-root (Cold → Cold), `RootBasis::fold`'s order | `reroot` |

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

use crate::acceptance::digest_eq;

/// Why a head ended.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum EndKind {
    Moved,
    Lost,
    Terminal,
    Split,
}

/// A position and the chain digest there.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct Cut {
    pub through: u64,
    pub chain: [u8; 32],
}

/// What the head register holds, as the law needs it.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum HeadShape {
    Hot,
    /// `checkpointed`: the basis has a checkpoint a re-root can fold onto
    /// (`Checkpoint`, `Reroot`, or `Lost` whose durable point is a
    /// checkpoint), exactly as `RootBasis::fold` admits.
    Cold { through: u64, checkpointed: bool },
    End { kind: EndKind, end: u64 },
}

/// The shape of a requested ending.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum EndingShape {
    /// `checkpoint`: the given checkpoint's cut, already verified by the caller.
    /// `None` from `Hot` is the R88 live move: fence, then end at `E`.
    Moved { checkpoint: Option<Cut> },
    /// `evidence_covers`: `LossEvidence::covers` over the hot segment's members.
    Lost { evidence_covers: bool },
    Terminal { expected_end: u64 },
    /// Only the cut enters the transition table. The contract checks successor
    /// identities and carries the host's opaque filter digests into the head.
    Split { expected_end: u64 },
}

/// The shape of the requested head operation.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum NextShape {
    /// `handover`: the handover checkpoint's `through`, already verified.
    Hot { handover: Option<u64> },
    Park { cut: Cut },
    /// `fold_matches`: `chain_fold_leaves(prev.chain, leaves) == chain`.
    Reroot { through: u64, leaves: u64, fold_matches: bool },
    End(EndingShape),
    SetAnnex,
}

/// What fencing the hot segment produced.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum Recovered {
    /// No fence ran (yet).
    NotRun,
    /// A quorum fenced: `E` and the chain at `E`, re-replicated to a quorum.
    Fenced(Cut),
    /// No quorum answered the fence.
    NoQuorum,
}

/// The one effect a head operation carries out. Effects decide nothing.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum Transition {
    /// Fence the hot segment, then call [`transition`] again with what it recovered.
    Fence,
    /// Prepare a segment at `base` (fresh `K_S`, writer key, keeper genesis), then CAS `Hot`.
    Install { base: u64 },
    /// CAS `Cold` at `through` with `RootBasis::Checkpoint(Sealed)` over the fence certificate.
    Park { through: u64 },
    /// CAS `Cold` at `through` with `RootBasis::fold`.
    Reroot { through: u64 },
    /// CAS `End { cause: kind, end }`.
    End { kind: EndKind, end: u64 },
    /// Resolve the durable point (`durable`, else the birth basis), then CAS
    /// `End { cause: Lost }` without a fence quorum.
    DeclareLoss,
    /// CAS the annex, preserving all head state without fencing.
    KeepHead,
}

/// Why a seal changes nothing.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum Refusal {
    Ended { kind: EndKind },
    InvalidBasis,
    TailBeyondRoot { end: u64 },
    RootBeyondTail { end: u64 },
    ChainMismatch,
    StaleRoot { through: u64 },
    UnprovenLoss,
    NotLost,
    EndMismatch { actual: u64 },
    /// The fence reached no quorum and the next is not a declared loss.
    Unreachable,
    /// `base = end + 1` would leave the position space (`base < u64::MAX`).
    Exhausted,
    /// A fence result for a head that is not hot: a caller bug, never a panic.
    Inconsistent,
}

/// §3.2: a cut given with `Park` or `Moved` from `Hot` against the recovered
/// `E`: below it is `TailBeyondRoot`, above it `RootBeyondTail`, at it with
/// another chain `ChainMismatch`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    if given.through < recovered.through {
        out == Err::<(), Refusal>(Refusal::TailBeyondRoot { end: recovered.through })
    } else if given.through > recovered.through {
        out == Err::<(), Refusal>(Refusal::RootBeyondTail { end: recovered.through })
    } else if given.chain@ != recovered.chain@ {
        out == Err::<(), Refusal>(Refusal::ChainMismatch)
    } else {
        out == Ok::<(), Refusal>(())
    }
))]
fn cut_at_end(given: Cut, recovered: Cut) -> Result<(), Refusal> {
    if given.through < recovered.through {
        Err(Refusal::TailBeyondRoot { end: recovered.through })
    } else if given.through > recovered.through {
        Err(Refusal::RootBeyondTail { end: recovered.through })
    } else if !digest_eq(&given.chain, &recovered.chain) {
        Err(Refusal::ChainMismatch)
    } else {
        Ok(())
    }
}

/// §3.2, §3.3: a new segment after `end` starts at `end + 1`, which must stay
/// below `u64::MAX`; otherwise the position space is exhausted.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    if end >= u64::MAX - 1 {
        out == Err::<Transition, Refusal>(Refusal::Exhausted)
    } else {
        out == Ok::<Transition, Refusal>(Transition::Install { base: (end + 1) as u64 })
    }
))]
fn install_at(end: u64) -> Result<Transition, Refusal> {
    if end >= u64::MAX - 1 {
        Err(Refusal::Exhausted)
    } else {
        Ok(Transition::Install { base: end + 1 })
    }
}

/// TERM-v1: a terminal seal ends exactly at the end the caller expected.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    if expected_end != end {
        out == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: end })
    } else {
        out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Terminal, end: end })
    }
))]
fn terminal_end(expected_end: u64, end: u64) -> Result<Transition, Refusal> {
    if expected_end != end {
        Err(Refusal::EndMismatch { actual: end })
    } else {
        Ok(Transition::End { kind: EndKind::Terminal, end })
    }
}

/// A split closes at the same exact cut as a terminal seal.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    if expected_end != end {
        out == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: end })
    } else {
        out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Split, end: end })
    }
))]
fn split_end(expected_end: u64, end: u64) -> Result<Transition, Refusal> {
    match terminal_end(expected_end, end) {
        Ok(_) => Ok(Transition::End { kind: EndKind::Split, end }),
        Err(refusal) => Err(refusal),
    }
}

/// §3.3: a re-root of a cold head at `cold` to `through`, in
/// `RootBasis::fold`'s order: stale, leaf count, chain, basis.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    if through <= cold {
        out == Err::<Transition, Refusal>(Refusal::StaleRoot { through: cold })
    } else if leaves as int != through as int - cold as int {
        out == Err::<Transition, Refusal>(Refusal::InvalidBasis)
    } else if !fold_matches {
        out == Err::<Transition, Refusal>(Refusal::ChainMismatch)
    } else if !checkpointed {
        out == Err::<Transition, Refusal>(Refusal::InvalidBasis)
    } else {
        out == Ok::<Transition, Refusal>(Transition::Reroot { through: through })
    }
))]
fn reroot(cold: u64, checkpointed: bool, through: u64, leaves: u64, fold_matches: bool) -> Result<Transition, Refusal> {
    if through <= cold {
        Err(Refusal::StaleRoot { through: cold })
    } else if leaves != through - cold {
        Err(Refusal::InvalidBasis)
    } else if !fold_matches {
        Err(Refusal::ChainMismatch)
    } else if !checkpointed {
        Err(Refusal::InvalidBasis)
    } else {
        Ok(Transition::Reroot { through })
    }
}

/// The head transition table (API-v1 §3). Total: every input is a transition or a
/// refusal, with no panic and no overflow. Each `ensures` clause is one
/// section of the table, its rows in order (the first matching row wins).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    // §3.1: an `End` head refuses every next, a wake of a terminal end included.
    match head {
        HeadShape::End { kind, end: _ } => out == Err::<Transition, Refusal>(Refusal::Ended { kind: kind }),
        _ => true,
    },
    // §3.2: a `Hot` head.
    match head {
        HeadShape::Hot => match next {
            NextShape::SetAnnex => match recovered {
                Recovered::NotRun => out == Ok::<Transition, Refusal>(Transition::KeepHead),
                _ => out == Err::<Transition, Refusal>(Refusal::Inconsistent),
            },
            NextShape::Reroot { .. } => out == Err::<Transition, Refusal>(Refusal::InvalidBasis),
            NextShape::End(EndingShape::Lost { evidence_covers }) => if !evidence_covers {
                out == Err::<Transition, Refusal>(Refusal::UnprovenLoss)
            } else {
                match recovered {
                    Recovered::NotRun => out == Ok::<Transition, Refusal>(Transition::Fence),
                    Recovered::NoQuorum => out == Ok::<Transition, Refusal>(Transition::DeclareLoss),
                    Recovered::Fenced(_) => out == Err::<Transition, Refusal>(Refusal::NotLost),
                }
            },
            NextShape::End(EndingShape::Split { expected_end }) => match recovered {
                Recovered::NotRun => out == Ok::<Transition, Refusal>(Transition::Fence),
                Recovered::NoQuorum => out == Err::<Transition, Refusal>(Refusal::Unreachable),
                Recovered::Fenced(e) => if expected_end != e.through {
                    out == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: e.through })
                } else {
                    out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Split, end: e.through })
                },
            },
            _ => match recovered {
                Recovered::NotRun => out == Ok::<Transition, Refusal>(Transition::Fence),
                Recovered::NoQuorum => out == Err::<Transition, Refusal>(Refusal::Unreachable),
                Recovered::Fenced(e) => match next {
                    NextShape::Hot { handover } => if match handover {
                        Some(t) => t > e.through,
                        None => false,
                    } {
                        out == Err::<Transition, Refusal>(Refusal::InvalidBasis)
                    } else if e.through >= u64::MAX - 1 {
                        out == Err::<Transition, Refusal>(Refusal::Exhausted)
                    } else {
                        out == Ok::<Transition, Refusal>(Transition::Install { base: (e.through + 1) as u64 })
                    },
                    NextShape::Park { cut } => if cut.through < e.through {
                        out == Err::<Transition, Refusal>(Refusal::TailBeyondRoot { end: e.through })
                    } else if cut.through > e.through {
                        out == Err::<Transition, Refusal>(Refusal::RootBeyondTail { end: e.through })
                    } else if cut.chain@ != e.chain@ {
                        out == Err::<Transition, Refusal>(Refusal::ChainMismatch)
                    } else {
                        out == Ok::<Transition, Refusal>(Transition::Park { through: e.through })
                    },
                    NextShape::End(EndingShape::Moved { checkpoint: Some(cut) }) => if cut.through < e.through {
                        out == Err::<Transition, Refusal>(Refusal::TailBeyondRoot { end: e.through })
                    } else if cut.through > e.through {
                        out == Err::<Transition, Refusal>(Refusal::RootBeyondTail { end: e.through })
                    } else if cut.chain@ != e.chain@ {
                        out == Err::<Transition, Refusal>(Refusal::ChainMismatch)
                    } else {
                        out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Moved, end: e.through })
                    },
                    // R88 live move: rootless, at the recovered end.
                    NextShape::End(EndingShape::Moved { checkpoint: None }) =>
                        out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Moved, end: e.through }),
                    NextShape::End(EndingShape::Terminal { expected_end }) => if expected_end != e.through {
                        out == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: e.through })
                    } else {
                        out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Terminal, end: e.through })
                    },
                    // The preceding rows handle the remaining shapes.
                    _ => out == Err::<Transition, Refusal>(Refusal::InvalidBasis),
                },
            },
        },
        _ => true,
    },
    // §3.3: a `Cold` head at `through`.
    match head {
        HeadShape::Cold { through, checkpointed } => match recovered {
            Recovered::NotRun => match next {
                NextShape::SetAnnex => out == Ok::<Transition, Refusal>(Transition::KeepHead),
                NextShape::Hot { handover } => match handover {
                    Some(_) => out == Err::<Transition, Refusal>(Refusal::InvalidBasis),
                    None => if through >= u64::MAX - 1 {
                        out == Err::<Transition, Refusal>(Refusal::Exhausted)
                    } else {
                        out == Ok::<Transition, Refusal>(Transition::Install { base: (through + 1) as u64 })
                    },
                },
                NextShape::Park { .. } => out == Err::<Transition, Refusal>(Refusal::InvalidBasis),
                NextShape::Reroot { through: to, leaves, fold_matches } => if to <= through {
                    out == Err::<Transition, Refusal>(Refusal::StaleRoot { through: through })
                } else if leaves as int != to as int - through as int {
                    out == Err::<Transition, Refusal>(Refusal::InvalidBasis)
                } else if !fold_matches {
                    out == Err::<Transition, Refusal>(Refusal::ChainMismatch)
                } else if !checkpointed {
                    out == Err::<Transition, Refusal>(Refusal::InvalidBasis)
                } else {
                    out == Ok::<Transition, Refusal>(Transition::Reroot { through: to })
                },
                NextShape::End(ending) => match ending {
                    EndingShape::Moved { checkpoint } => match checkpoint {
                        Some(_) => out == Err::<Transition, Refusal>(Refusal::InvalidBasis),
                        None => out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Moved, end: through }),
                    },
                    EndingShape::Lost { .. } => out == Err::<Transition, Refusal>(Refusal::UnprovenLoss),
                    EndingShape::Terminal { expected_end } => if expected_end != through {
                        out == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: through })
                    } else {
                        out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Terminal, end: through })
                    },
                    EndingShape::Split { expected_end } => if expected_end != through {
                        out == Err::<Transition, Refusal>(Refusal::EndMismatch { actual: through })
                    } else {
                        out == Ok::<Transition, Refusal>(Transition::End { kind: EndKind::Split, end: through })
                    },
                },
            },
            // A cold head has no segment to fence.
            _ => out == Err::<Transition, Refusal>(Refusal::Inconsistent),
        },
        _ => true,
    },
))]
pub fn transition(head: HeadShape, next: NextShape, recovered: Recovered) -> Result<Transition, Refusal> {
    match head {
        HeadShape::End { kind, .. } => Err(Refusal::Ended { kind }),
        HeadShape::Hot => match next {
            NextShape::SetAnnex => match recovered {
                Recovered::NotRun => Ok(Transition::KeepHead),
                _ => Err(Refusal::Inconsistent),
            },
            // Refusals that need no `E` come before the fence (§3.4).
            NextShape::Reroot { .. } => Err(Refusal::InvalidBasis),
            NextShape::End(EndingShape::Lost { evidence_covers }) => {
                if !evidence_covers {
                    Err(Refusal::UnprovenLoss)
                } else {
                    match recovered {
                        Recovered::NotRun => Ok(Transition::Fence),
                        Recovered::NoQuorum => Ok(Transition::DeclareLoss),
                        Recovered::Fenced(_) => Err(Refusal::NotLost),
                    }
                }
            }
            NextShape::End(EndingShape::Split { expected_end }) => match recovered {
                Recovered::NotRun => Ok(Transition::Fence),
                Recovered::NoQuorum => Err(Refusal::Unreachable),
                Recovered::Fenced(e) => split_end(expected_end, e.through),
            },
            _ => match recovered {
                Recovered::NotRun => Ok(Transition::Fence),
                Recovered::NoQuorum => Err(Refusal::Unreachable),
                Recovered::Fenced(e) => match next {
                    NextShape::Hot { handover: Some(t) } => {
                        if t > e.through {
                            Err(Refusal::InvalidBasis)
                        } else {
                            install_at(e.through)
                        }
                    }
                    NextShape::Hot { handover: None } => install_at(e.through),
                    NextShape::Park { cut } => match cut_at_end(cut, e) {
                        Ok(()) => Ok(Transition::Park { through: e.through }),
                        Err(refusal) => Err(refusal),
                    },
                    NextShape::End(EndingShape::Moved { checkpoint: Some(cut) }) => match cut_at_end(cut, e) {
                        Ok(()) => Ok(Transition::End { kind: EndKind::Moved, end: e.through }),
                        Err(refusal) => Err(refusal),
                    },
                    // R88 live move: the head ends rootless at the recovered
                    // end, and the adopting pool continues the fenced segment.
                    NextShape::End(EndingShape::Moved { checkpoint: None }) => {
                        Ok(Transition::End { kind: EndKind::Moved, end: e.through })
                    }
                    NextShape::End(EndingShape::Terminal { expected_end }) => terminal_end(expected_end, e.through),
                    _ => Err(Refusal::InvalidBasis),
                },
            },
        },
        HeadShape::Cold { through, checkpointed } => match recovered {
            Recovered::NotRun => match next {
                NextShape::Hot { handover: Some(_) } => Err(Refusal::InvalidBasis),
                NextShape::Hot { handover: None } => install_at(through),
                NextShape::SetAnnex => Ok(Transition::KeepHead),
                NextShape::Park { .. } => Err(Refusal::InvalidBasis),
                NextShape::Reroot { through: to, leaves, fold_matches } => {
                    reroot(through, checkpointed, to, leaves, fold_matches)
                }
                NextShape::End(EndingShape::Moved { checkpoint: Some(_) }) => Err(Refusal::InvalidBasis),
                NextShape::End(EndingShape::Moved { checkpoint: None }) => {
                    Ok(Transition::End { kind: EndKind::Moved, end: through })
                }
                NextShape::End(EndingShape::Lost { .. }) => Err(Refusal::UnprovenLoss),
                NextShape::End(EndingShape::Terminal { expected_end }) => terminal_end(expected_end, through),
                NextShape::End(EndingShape::Split { expected_end }) => split_end(expected_end, through),
            },
            _ => Err(Refusal::Inconsistent),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: u64 = 40;
    const T: u64 = 30;
    const CHAIN: [u8; 32] = [7; 32];
    const OTHER: [u8; 32] = [9; 32];

    fn at(through: u64, chain: [u8; 32]) -> Cut {
        Cut { through, chain }
    }

    fn fenced() -> Recovered {
        Recovered::Fenced(at(E, CHAIN))
    }

    fn cold(checkpointed: bool) -> HeadShape {
        HeadShape::Cold { through: T, checkpointed }
    }

    fn moved(checkpoint: Option<Cut>) -> NextShape {
        NextShape::End(EndingShape::Moved { checkpoint })
    }

    fn lost(evidence_covers: bool) -> NextShape {
        NextShape::End(EndingShape::Lost { evidence_covers })
    }

    fn terminal(expected_end: u64) -> NextShape {
        NextShape::End(EndingShape::Terminal { expected_end })
    }

    fn split(expected_end: u64) -> NextShape {
        NextShape::End(EndingShape::Split { expected_end })
    }

    fn reroot_to(through: u64, leaves: u64, fold_matches: bool) -> NextShape {
        NextShape::Reroot { through, leaves, fold_matches }
    }

    fn all_nexts() -> Vec<NextShape> {
        vec![
            NextShape::Hot { handover: None },
            NextShape::Hot { handover: Some(E) },
            NextShape::Hot { handover: Some(E + 1) },
            NextShape::Park { cut: at(E, CHAIN) },
            NextShape::Park { cut: at(E, OTHER) },
            NextShape::Park { cut: at(E - 1, CHAIN) },
            reroot_to(T + 2, 2, true),
            reroot_to(T, 0, true),
            moved(None),
            moved(Some(at(E, CHAIN))),
            lost(true),
            lost(false),
            terminal(E),
            terminal(T),
            terminal(0),
            split(E),
            split(T),
            split(0),
            NextShape::SetAnnex,
        ]
    }

    fn all_recovered() -> Vec<Recovered> {
        vec![Recovered::NotRun, fenced(), Recovered::Fenced(at(T, OTHER)), Recovered::NoQuorum]
    }

    #[test]
    fn annex_is_a_self_transition_on_open_heads_without_a_fence() {
        for head in [HeadShape::Hot, cold(true), cold(false)] {
            for recovered in all_recovered() {
                let expected = match recovered {
                    Recovered::NotRun => Ok(Transition::KeepHead),
                    _ => Err(Refusal::Inconsistent),
                };
                assert_eq!(transition(head, NextShape::SetAnnex, recovered), expected);
            }
        }
        for kind in [EndKind::Moved, EndKind::Lost, EndKind::Terminal, EndKind::Split] {
            let ended = HeadShape::End { kind, end: E };
            for recovered in all_recovered() {
                assert_eq!(
                    transition(ended, NextShape::SetAnnex, recovered),
                    Err(Refusal::Ended { kind })
                );
            }
        }
    }

    #[test]
    fn split_matches_terminal_admission_and_is_irrevocable() {
        for head in [HeadShape::Hot, cold(true), cold(false)] {
            for recovered in all_recovered() {
                for expected in [0, T - 1, T, E, E + 1, u64::MAX] {
                    let expected_transition = transition(head, terminal(expected), recovered)
                        .map(|effect| match effect {
                            Transition::End { kind: EndKind::Terminal, end } => {
                                Transition::End { kind: EndKind::Split, end }
                            }
                            other => other,
                        });
                    assert_eq!(transition(head, split(expected), recovered), expected_transition);
                }
            }
        }
        let ended = HeadShape::End { kind: EndKind::Split, end: E };
        for next in all_nexts() {
            for recovered in all_recovered() {
                assert_eq!(transition(ended, next, recovered), Err(Refusal::Ended { kind: EndKind::Split }));
            }
        }
    }

    #[test]
    fn transition_matches_the_api_v1_table() {
        use super::{Refusal as R, Transition as X};
        let hot = HeadShape::Hot;
        let rows: Vec<(HeadShape, NextShape, Recovered, Result<Transition, Refusal>)> = vec![
            // §3.2, in order.
            (hot, reroot_to(E + 1, 1, true), Recovered::NotRun, Err(R::InvalidBasis)),
            (hot, reroot_to(E + 1, 1, true), fenced(), Err(R::InvalidBasis)),
            (hot, moved(None), Recovered::NotRun, Ok(X::Fence)),
            (hot, moved(None), Recovered::NoQuorum, Err(R::Unreachable)),
            (hot, moved(None), fenced(), Ok(X::End { kind: EndKind::Moved, end: E })),
            (hot, lost(false), Recovered::NotRun, Err(R::UnprovenLoss)),
            (hot, lost(false), Recovered::NoQuorum, Err(R::UnprovenLoss)),
            (hot, NextShape::Hot { handover: None }, Recovered::NotRun, Ok(X::Fence)),
            (hot, NextShape::Park { cut: at(E, CHAIN) }, Recovered::NotRun, Ok(X::Fence)),
            (hot, moved(Some(at(E, CHAIN))), Recovered::NotRun, Ok(X::Fence)),
            (hot, lost(true), Recovered::NotRun, Ok(X::Fence)),
            (hot, terminal(E), Recovered::NotRun, Ok(X::Fence)),
            (hot, lost(true), Recovered::NoQuorum, Ok(X::DeclareLoss)),
            (hot, NextShape::Hot { handover: None }, Recovered::NoQuorum, Err(R::Unreachable)),
            (hot, NextShape::Park { cut: at(E, CHAIN) }, Recovered::NoQuorum, Err(R::Unreachable)),
            (hot, terminal(E), Recovered::NoQuorum, Err(R::Unreachable)),
            (hot, moved(Some(at(E, CHAIN))), Recovered::NoQuorum, Err(R::Unreachable)),
            (hot, lost(true), fenced(), Err(R::NotLost)),
            (hot, NextShape::Hot { handover: Some(E + 1) }, fenced(), Err(R::InvalidBasis)),
            (hot, NextShape::Hot { handover: Some(E) }, fenced(), Ok(X::Install { base: E + 1 })),
            (hot, NextShape::Hot { handover: None }, fenced(), Ok(X::Install { base: E + 1 })),
            (hot, NextShape::Park { cut: at(E - 1, CHAIN) }, fenced(), Err(R::TailBeyondRoot { end: E })),
            (hot, NextShape::Park { cut: at(E + 1, CHAIN) }, fenced(), Err(R::RootBeyondTail { end: E })),
            (hot, NextShape::Park { cut: at(E, OTHER) }, fenced(), Err(R::ChainMismatch)),
            (hot, NextShape::Park { cut: at(E, CHAIN) }, fenced(), Ok(X::Park { through: E })),
            (hot, moved(Some(at(E - 1, CHAIN))), fenced(), Err(R::TailBeyondRoot { end: E })),
            (hot, moved(Some(at(E + 1, CHAIN))), fenced(), Err(R::RootBeyondTail { end: E })),
            (hot, moved(Some(at(E, OTHER))), fenced(), Err(R::ChainMismatch)),
            (hot, moved(Some(at(E, CHAIN))), fenced(), Ok(X::End { kind: EndKind::Moved, end: E })),
            (hot, terminal(E - 1), fenced(), Err(R::EndMismatch { actual: E })),
            (hot, terminal(E), fenced(), Ok(X::End { kind: EndKind::Terminal, end: E })),
            // §3.3, in order.
            (cold(true), NextShape::Hot { handover: None }, fenced(), Err(R::Inconsistent)),
            (cold(true), terminal(T), Recovered::NoQuorum, Err(R::Inconsistent)),
            (cold(true), NextShape::Hot { handover: Some(T) }, Recovered::NotRun, Err(R::InvalidBasis)),
            (cold(true), NextShape::Hot { handover: None }, Recovered::NotRun, Ok(X::Install { base: T + 1 })),
            (cold(true), NextShape::Park { cut: at(T, CHAIN) }, Recovered::NotRun, Err(R::InvalidBasis)),
            (cold(true), reroot_to(T, 0, true), Recovered::NotRun, Err(R::StaleRoot { through: T })),
            (cold(true), reroot_to(T - 1, 0, true), Recovered::NotRun, Err(R::StaleRoot { through: T })),
            (cold(true), reroot_to(T + 2, 1, true), Recovered::NotRun, Err(R::InvalidBasis)),
            (cold(true), reroot_to(T + 2, 2, false), Recovered::NotRun, Err(R::ChainMismatch)),
            (cold(false), reroot_to(T + 2, 2, true), Recovered::NotRun, Err(R::InvalidBasis)),
            (cold(true), reroot_to(T + 2, 2, true), Recovered::NotRun, Ok(X::Reroot { through: T + 2 })),
            (cold(true), moved(Some(at(T, CHAIN))), Recovered::NotRun, Err(R::InvalidBasis)),
            (cold(true), moved(None), Recovered::NotRun, Ok(X::End { kind: EndKind::Moved, end: T })),
            (cold(true), lost(true), Recovered::NotRun, Err(R::UnprovenLoss)),
            (cold(true), terminal(T + 1), Recovered::NotRun, Err(R::EndMismatch { actual: T })),
            (cold(true), terminal(T), Recovered::NotRun, Ok(X::End { kind: EndKind::Terminal, end: T })),
        ];
        for (head, next, recovered, expected) in rows {
            assert_eq!(transition(head, next, recovered), expected, "{head:?} x {next:?} x {recovered:?}");
        }
    }

    #[test]
    fn every_end_head_refuses_every_next() {
        for kind in [EndKind::Moved, EndKind::Lost, EndKind::Terminal] {
            for end in [0, E, u64::MAX] {
                for next in all_nexts() {
                    for recovered in all_recovered() {
                        assert_eq!(
                            transition(HeadShape::End { kind, end }, next, recovered),
                            Err(Refusal::Ended { kind })
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_terminal_head_refuses_a_wake() {
        let head = HeadShape::End { kind: EndKind::Terminal, end: E };
        for handover in [None, Some(E)] {
            assert_eq!(
                transition(head, NextShape::Hot { handover }, Recovered::NotRun),
                Err(Refusal::Ended { kind: EndKind::Terminal })
            );
        }
    }

    #[test]
    fn a_terminal_seal_needs_the_exact_end() {
        for expected_end in [0, E - 1, E + 1, u64::MAX] {
            assert_eq!(
                transition(HeadShape::Hot, terminal(expected_end), fenced()),
                Err(Refusal::EndMismatch { actual: E })
            );
            if expected_end != T {
                assert_eq!(
                    transition(cold(true), terminal(expected_end), Recovered::NotRun),
                    Err(Refusal::EndMismatch { actual: T })
                );
            }
        }
        assert_eq!(
            transition(HeadShape::Hot, terminal(E), fenced()),
            Ok(Transition::End { kind: EndKind::Terminal, end: E })
        );
        for checkpointed in [false, true] {
            assert_eq!(
                transition(cold(checkpointed), terminal(T), Recovered::NotRun),
                Ok(Transition::End { kind: EndKind::Terminal, end: T })
            );
        }
    }

    #[test]
    fn refusals_that_need_no_end_come_before_the_fence() {
        // With no fence run yet, these refuse instead of asking for one.
        assert_eq!(
            transition(HeadShape::Hot, reroot_to(E + 1, 1, true), Recovered::NotRun),
            Err(Refusal::InvalidBasis)
        );
        // R88: a live move fences like any other ending.
        assert_eq!(transition(HeadShape::Hot, moved(None), Recovered::NotRun), Ok(Transition::Fence));
        assert_eq!(transition(HeadShape::Hot, lost(false), Recovered::NotRun), Err(Refusal::UnprovenLoss));
        // A seal that isn't refused early asks for a fence. Annex writes
        // preserve the head and skip the fence entirely.
        for next in all_nexts() {
            let skips_fence = matches!(
                next,
                NextShape::SetAnnex
                    | NextShape::Reroot { .. }
                    | NextShape::End(EndingShape::Lost { evidence_covers: false })
            );
            let out = transition(HeadShape::Hot, next, Recovered::NotRun);
            assert_eq!(out == Ok(Transition::Fence), !skips_fence, "{next:?}");
        }
    }

    #[test]
    fn position_space_exhaustion_is_refused_not_overflowed() {
        for end in [u64::MAX - 1, u64::MAX] {
            let recovered = Recovered::Fenced(at(end, CHAIN));
            assert_eq!(
                transition(HeadShape::Hot, NextShape::Hot { handover: None }, recovered),
                Err(Refusal::Exhausted)
            );
            assert_eq!(
                transition(HeadShape::Hot, NextShape::Hot { handover: Some(end) }, recovered),
                Err(Refusal::Exhausted)
            );
            assert_eq!(
                transition(
                    HeadShape::Cold { through: end, checkpointed: true },
                    NextShape::Hot { handover: None },
                    Recovered::NotRun
                ),
                Err(Refusal::Exhausted)
            );
        }
        let last = u64::MAX - 2;
        assert_eq!(
            transition(HeadShape::Hot, NextShape::Hot { handover: None }, Recovered::Fenced(at(last, CHAIN))),
            Ok(Transition::Install { base: u64::MAX - 1 })
        );
        // A re-root to the top of the space computes its leaf count without overflow.
        assert_eq!(
            transition(cold(true), reroot_to(u64::MAX, u64::MAX - T, true), Recovered::NotRun),
            Ok(Transition::Reroot { through: u64::MAX })
        );
    }

    #[test]
    fn a_fence_result_for_a_cold_head_is_inconsistent() {
        for checkpointed in [false, true] {
            for next in all_nexts() {
                for recovered in [fenced(), Recovered::NoQuorum] {
                    assert_eq!(transition(cold(checkpointed), next, recovered), Err(Refusal::Inconsistent));
                }
            }
        }
    }
}
