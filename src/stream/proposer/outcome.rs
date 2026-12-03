//! Decisive results from operation-specific evidence and one ensemble's replies.

use journal_history::{Lsn, kernel::Ballot};

use crate::stream::keeper::kernel::KReply;

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum Decision {
    Ok,
    Ended,
    Fenced,
    Unauthorized,
    Active,
    Unavailable,
}

/// A majority refuses and no lane could still commit the operation's entries.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (quorum > 0 && replies >= quorum && !held && !in_flight)
))]
pub(crate) fn definite(replies: usize, quorum: usize, held: bool, in_flight: bool) -> bool {
    quorum > 0 && replies >= quorum && !held && !in_flight
}

/// The request may still grant on any unanswered promise lane.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (quorum > 0 && active_or_fenced >= quorum && active && !grant_pending)
))]
pub(crate) fn reports_active(
    active_or_fenced: usize,
    quorum: usize,
    active: bool,
    grant_pending: bool,
) -> bool {
    quorum > 0 && active_or_fenced >= quorum && active && !grant_pending
}

/// Writer activity needs a majority of explicit activity replies. Custody
/// can also count fence witnesses toward its refusal majority.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if custody { active_or_fenced } else { active }
))]
fn activity_votes(custody: bool, active: usize, active_or_fenced: usize) -> usize {
    if custody { active_or_fenced } else { active }
}

/// Fold a reply into the fence hint, preserving the tenure of the selected epoch.
/// Equal epochs retain the first witness. Each pair is `(epoch, custody)`.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match previous {
        Some((epoch, custody)) => {
            if epoch >= reply.0 { (epoch, custody) } else { reply }
        },
        None => reply,
    }
))]
pub(crate) fn fenced_current(
    previous: Option<(u64, bool)>,
    reply: (u64, bool),
    _requested: u64,
) -> (u64, bool) {
    match previous {
        Some(witness) if witness.0 >= reply.0 => witness,
        _ => reply,
    }
}

/// A span is fenced by the ensemble governing its first entry.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == first))]
pub(crate) fn fence_position(first: u64, _last: u64) -> u64 {
    first
}

/// A link at an entry index is committed only when the cut covers the entry.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (position < cut)))]
pub(crate) fn end_committed_at(position: u64, cut: u64) -> bool {
    position < cut
}

/// The caller supplies distinct reply counts for one required ensemble and
/// evidence from the whole operation for `ready`, `held`, and `in_flight`.
/// An `End` witness must come from a committed prefix.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        if ready { Decision::Ok }
        else if committed_end && !held && !in_flight { Decision::Ended }
        else if quorum > 0 && fenced >= quorum && !held && !in_flight { Decision::Fenced }
        else if quorum > 0 && active_or_fenced >= quorum && active && !grant_pending
            && !held && !in_flight { Decision::Active }
        else if quorum > 0 && unauthorized >= quorum && !held && !in_flight { Decision::Unauthorized }
        else { Decision::Unavailable }
    )
))]
pub(crate) fn classify(
    ready: bool,
    committed_end: bool,
    quorum: usize,
    fenced: usize,
    unauthorized: usize,
    active_or_fenced: usize,
    active: bool,
    grant_pending: bool,
    held: bool,
    in_flight: bool,
) -> Decision {
    if ready {
        Decision::Ok
    } else if committed_end && !held && !in_flight {
        Decision::Ended
    } else if definite(fenced, quorum, held, in_flight) {
        Decision::Fenced
    } else if !held && !in_flight && reports_active(active_or_fenced, quorum, active, grant_pending)
    {
        Decision::Active
    } else if definite(unauthorized, quorum, held, in_flight) {
        Decision::Unauthorized
    } else {
        Decision::Unavailable
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum Vote {
    Ok,
    Fenced(Ballot),
    Active { quiet_ms: u64 },
    Unauthorized,
    Ended(Lsn),
    Missing,
    Unavailable,
}

impl Vote {
    #[cfg(not(verus_keep_ghost))]
    pub(crate) fn refusal<P>(reply: &KReply<P>) -> Self {
        vote_refusal(reply)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    (*reply is Busy || *reply is NotMember) ==> out is Unavailable,
    (*reply is Expired || *reply is Gone) ==> out is Missing,
))]
pub(crate) fn vote_refusal<P>(reply: &KReply<P>) -> Vote {
    match reply {
        KReply::Fenced {
            promised: Some(ballot),
        } => Vote::Fenced(*ballot),
        KReply::Active { quiet_ms, .. } => Vote::Active {
            quiet_ms: *quiet_ms,
        },
        KReply::Unauthorized => Vote::Unauthorized,
        KReply::Ended { size } => Vote::Ended(*size),
        KReply::Gone | KReply::Expired => Vote::Missing,
        KReply::Busy | KReply::NotMember => Vote::Unavailable,
        _ => Vote::Unavailable,
    }
}

#[cfg(not(verus_keep_ghost))]
pub(crate) use replies::*;

#[cfg(not(verus_keep_ghost))]
mod replies {
    use journal_history::{
        KeeperId, Lsn,
        kernel::{Ballot, Ensemble, Tenure, authority::majority},
    };

    use super::{Decision, Vote, activity_votes, classify, fenced_current};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum Failure {
        Fenced(Ballot),
        Active { quiet_ms: u64 },
        Unauthorized,
        Ended { size: Lsn },
        Conflict { head: Lsn },
        Trimmed { floor: Lsn },
        TooLarge { max: u64 },
        Full,
        /// A majority of a successor's members refused its `Join` below their
        /// create floor. The shell re-places and mints a fresh genesis (I7);
        /// this never reaches RTDB.
        Expired,
        Unavailable,
    }

    pub(crate) fn has_majority(ensemble: &Ensemble, voted: impl Fn(KeeperId) -> bool) -> bool {
        let count = keepers(ensemble).filter(|keeper| voted(*keeper)).count();
        majority(ensemble.len() as u8, count)
    }

    fn keepers(ensemble: &Ensemble) -> impl Iterator<Item = KeeperId> {
        ensemble
            .iter()
            .enumerate()
            .filter_map(|(index, (member, _))| {
                ensemble[..index]
                    .iter()
                    .all(|(other, _)| other.keeper != member.keeper)
                    .then_some(member.keeper)
            })
    }

    pub(crate) fn missing_majority(
        ensemble: &Ensemble,
        vote: impl Fn(KeeperId) -> Option<Vote>,
    ) -> bool {
        has_majority(ensemble, |keeper| vote(keeper) == Some(Vote::Missing))
    }

    /// Evidence of possible acceptance comes from every lane, including any
    /// outgoing members that could have received part of the operation.
    pub(crate) fn blocked(
        ensemble: &Ensemble,
        requested: Ballot,
        vote: impl Fn(KeeperId) -> Option<Vote>,
        allow_ended: bool,
        held: bool,
        in_flight: bool,
    ) -> Failure {
        let mut fenced = 0;
        let mut active = 0;
        let mut active_quiet_ms = None::<u64>;
        let mut unauthorized = 0;
        let mut pending = false;
        let mut end = None;
        let mut maximum: Option<Ballot> = None;
        for keeper in keepers(ensemble) {
            match vote(keeper) {
                Some(Vote::Fenced(promise))
                    if promise.epoch >= requested.epoch && promise != requested =>
                {
                    fenced += 1;
                    let previous = maximum.map(|b| (b.epoch, b.tenure == Tenure::Custody));
                    let (epoch, _) = fenced_current(
                        previous,
                        (promise.epoch, promise.tenure == Tenure::Custody),
                        requested.epoch,
                    );
                    if maximum.is_none_or(|b| b.epoch < epoch) {
                        maximum = Some(promise);
                    }
                }
                Some(Vote::Active { quiet_ms }) => {
                    active += 1;
                    active_quiet_ms = Some(active_quiet_ms.map_or(quiet_ms, |ms| ms.max(quiet_ms)));
                }
                Some(Vote::Unauthorized) => unauthorized += 1,
                Some(Vote::Ended(size)) if allow_ended => {
                    end.get_or_insert(size);
                }
                None => pending = true,
                _ => {}
            }
        }
        let quorum = if ensemble.is_empty() {
            0
        } else {
            ensemble.len() / 2 + 1
        };
        match classify(
            false,
            end.is_some(),
            quorum,
            fenced,
            unauthorized,
            activity_votes(requested.tenure == Tenure::Custody, active, active + fenced),
            active_quiet_ms.is_some(),
            pending,
            held,
            in_flight,
        ) {
            Decision::Ended => end.map_or(Failure::Unavailable, |size| Failure::Ended { size }),
            Decision::Fenced => maximum.map_or(Failure::Unavailable, Failure::Fenced),
            Decision::Active => active_quiet_ms.map_or(Failure::Unavailable, |quiet_ms| {
                Failure::Active { quiet_ms }
            }),
            Decision::Unauthorized => Failure::Unauthorized,
            _ => Failure::Unavailable,
        }
    }
}

#[cfg(test)]
mod tests {
    use journal_history::{
        KeeperId,
        kernel::{Ballot, Tenure},
    };

    use crate::stream::{
        keeper::kernel::KReply,
        proposer::seal::machine_tests::{ballot, genesis},
    };

    use super::*;

    #[test]
    fn refuses_only_with_a_majority_and_no_possible_acceptance() {
        assert!(!definite(1, 2, false, false));
        assert!(!definite(2, 2, true, false));
        assert!(!definite(2, 2, false, true));
        assert!(definite(3, 3, false, false));
        assert!(!reports_active(3, 3, true, true));
        assert!(reports_active(3, 3, true, false));
        assert!(!reports_active(3, 3, false, false));
    }

    #[test]
    fn takes_tenure_from_the_highest_witnessed_fence() {
        let current = fenced_current(None, (9, true), 4);
        let current = fenced_current(Some(current), (6, false), 4);
        assert_eq!(current, (9, true));
        assert_eq!(fenced_current(Some(current), (10, false), 4), (10, false));
    }

    #[test]
    fn classifies_committed_end_and_quorate_unauthorized() {
        assert!(!end_committed_at(6, 6));
        assert!(end_committed_at(6, 7));
        assert_eq!(
            classify(false, true, 3, 0, 0, 0, false, false, false, false),
            Decision::Ended,
        );
        assert_eq!(
            classify(false, false, 3, 0, 3, 0, false, false, false, false),
            Decision::Unauthorized,
        );
        for (held, in_flight) in [(true, false), (false, true), (true, true)] {
            assert_eq!(
                classify(false, false, 3, 0, 3, 0, false, false, held, in_flight),
                Decision::Unavailable,
            );
        }
    }

    #[test]
    fn writer_activity_preserves_the_duration_and_requires_explicit_votes() {
        let ensemble = genesis().members;
        let writer = ballot(1);
        let custody = Ballot {
            tenure: Tenure::Custody,
            ..writer
        };
        let activity = |quiet_ms| Vote::refusal(&KReply::<()>::Active {
            quiet_ms,
            holder_node: None,
        });
        let busy = Vote::refusal(&KReply::<()>::Busy);
        let classify_votes = |requested, votes: [Option<Vote>; 3]| {
            blocked(
                &ensemble,
                requested,
                |KeeperId(id)| votes[id as usize - 1],
                false,
                false,
                false,
            )
        };

        let mixed = [
            Some(activity(14_000)),
            Some(Vote::Fenced(ballot(2))),
            Some(busy),
        ];
        assert_eq!(classify_votes(writer, mixed), Failure::Unavailable);
        assert_eq!(
            classify_votes(custody, mixed),
            Failure::Active { quiet_ms: 14_000 }
        );

        let active = [Some(activity(14_000)), Some(activity(18_000)), Some(busy)];
        assert_eq!(
            classify_votes(writer, active),
            Failure::Active { quiet_ms: 18_000 }
        );
        assert_eq!(
            classify_votes(writer, [active[0], active[1], None]),
            Failure::Unavailable
        );
    }
}
