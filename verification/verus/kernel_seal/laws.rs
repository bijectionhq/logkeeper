use crate::production::*;
use journal_history::{Lsn, kernel::{Ballot, Entry, Link, LinkKind}};
use vstd::prelude::*;

verus! {

pub fn seal_requires_the_majorities_of_every_named_ensemble(ensembles: &[bool], index: usize)
    requires index < ensembles@.len(),
{
    let quorate = promises_cover(ensembles);
    let phase = phase_next(quorate, true);
    assert(phase is Install ==> ensembles@[index as int]);
}

pub fn a_seal_does_not_install_without_a_fetched_history(quorate: bool) {
    let phase = phase_next(quorate, false);
    assert(!(phase is Install));
}

pub fn seal_selects_a_maximal_rank<T>(copies: &[((Option<u64>, u64), T)], contender: usize)
    requires contender < copies@.len(),
{
    let selected = winner_index(copies);
    assert(selected matches Some(winner)
        && rank_le(copies@[contender as int].0, copies@[winner as int].0));
}

pub fn seal_follows_the_adopted_chain<T>(adopted: &mut Vec<Entry<T>>, head: Lsn, ballot: Ballot)
    ensures final(adopted)@ == old(adopted)@.push(Entry::Link(Link {
        at: head,
        epoch: ballot.epoch,
        kind: LinkKind::Seal { proposal: ballot.proposal, tenure: ballot.tenure },
    })),
{
    let seal = seal_link(head, ballot);
    append_seal(adopted, seal);
}

pub fn no_definitive_seal_refusal_after_accept(accept_sent: bool) {
    let may_report = may_report_refusal(accept_sent);
    assert(may_report ==> !accept_sent);
}

pub fn own_reseal_is_publication_only() {
    let own = seal_route(false, true);
    assert(own is Publish);
    let retired = seal_route(true, false);
    assert(retired is Retired);
}

}
