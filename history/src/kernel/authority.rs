//! Interpretation of an accepted entry prefix.
#![allow(unexpected_cfgs)]

use super::Entry;
#[cfg(not(verus_keep_ghost))]
use super::{Ensemble, Genesis, Link, LinkKind, Member, Params, QUIET_MIN_MS, Zone};
#[cfg(verus_keep_ghost)]
use crate::types::{Ensemble, Genesis, Link, LinkKind, Member, Params, QUIET_MIN_MS, Zone};
use crate::{LinkIndex, Lsn};

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(not(verus_keep_ghost))]
pub use chain::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (2 * count as int > n as int)))]
pub fn majority(n: u8, count: usize) -> bool {
    count > (n / 2) as usize
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (count <= f as usize)
))]
pub fn zone_count_ok(count: usize, f: u8) -> bool {
    count <= f as usize
}

#[cfg(verus_keep_ghost)]
verus! {
    pub type SameZone = spec_fn(int, int) -> bool;

    pub open spec fn zone_size(same: SameZone, zone: int, n: nat) -> nat
        decreases n,
    {
        if n == 0 { 0 }
        else { zone_size(same, zone, (n - 1) as nat) + if same(zone, n - 1) { 1nat } else { 0nat } }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        forall|i: usize, j: usize| i < n && j < n ==> #[trigger] call_requires(same, (i, j)),
        forall|i: usize, j: usize, r: bool| i < n && j < n && #[trigger] call_ensures(same, (i, j), r)
            ==> r == model@(i as int, j as int),
    ensures out == (forall|i: int| 0 <= i < n ==> #[trigger] zone_size(model@, i, n as nat) <= f),
))]
pub(super) fn domain_by(
    n: usize,
    f: u8,
    same: impl Fn(usize, usize) -> bool,
    #[cfg(verus_keep_ghost)] model: Ghost<SameZone>,
) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= n,
            forall|a: usize, b: usize| a < n && b < n ==> #[trigger] call_requires(same, (a, b)),
            forall|a: usize, b: usize, r: bool| a < n && b < n && #[trigger] call_ensures(same, (a, b), r)
                ==> r == model@(a as int, b as int),
            forall|a: int| 0 <= a < i ==> #[trigger] zone_size(model@, a, n as nat) <= f,
        decreases n - i,
    ))]
    while i < n {
        let mut count = 0;
        let mut j = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant
                i < n, count <= j <= n,
                count == zone_size(model@, i as int, j as nat),
                forall|b: usize| b < n ==> #[trigger] call_requires(same, (i, b)),
                forall|b: usize, r: bool| b < n && #[trigger] call_ensures(same, (i, b), r)
                    ==> r == model@(i as int, b as int),
            decreases n - j,
        ))]
        while j < n {
            if same(i, j) {
                count += 1;
            }
            j += 1;
        }
        if !zone_count_ok(count, f) {
            #[cfg(verus_keep_ghost)]
            proof! { assert(zone_size(model@, i as int, n as nat) > f); }
            return false;
        }
        i += 1;
    }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out@ == spec_voter_ensembles(outgoing, incoming),
))]
fn voter_ensembles<E>(outgoing: E, incoming: Option<E>) -> Vec<E> {
    let mut result = Vec::new();
    result.push(outgoing);
    if let Some(incoming) = incoming {
        result.push(incoming);
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(result@ =~= spec_voter_ensembles(outgoing, incoming)); }
    result
}

#[cfg(verus_keep_ghost)]
verus! {
    pub open spec fn spec_voter_ensembles<E>(outgoing: E, incoming: Option<E>) -> Seq<E> {
        match incoming {
            Some(next) => Seq::new(2, |i: int| if i == 0 { outgoing } else { next }),
            None => Seq::new(1, |_: int| outgoing),
        }
    }

    pub open spec fn spec_govern_slot<E>(ensemble: Seq<E>, slot: usize, member: E) -> Seq<E> {
        Seq::new(ensemble.len(), |i: int| if i == slot as int { member } else { ensemble[i] })
    }

    pub open spec fn spec_note_named<E>(ensembles: Seq<E>, ensemble: E) -> Seq<E> {
        Seq::new(ensembles.len() + 1, |i: int| if i == ensembles.len() { ensemble } else { ensembles[i] })
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(
    requires slot < old(ensemble)@.len(),
    ensures
        final(ensemble)@ == spec_govern_slot(old(ensemble)@, slot, member),
        old(ensemble)@[slot as int] != member ==> exists|j: int| 0 <= j < final(ensemble)@.len()
            && final(ensemble)@[j] != old(ensemble)@[j]
            && (forall|k: int| 0 <= k < final(ensemble)@.len() && k != j
                ==> #[trigger] final(ensemble)@[k] == old(ensemble)@[k]),
))]
pub(super) fn set_slot<E>(ensemble: &mut Vec<E>, slot: usize, member: E) {
    ensemble[slot] = member;
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(ensemble@ =~= spec_govern_slot(old(ensemble)@, slot, member));
        if old(ensemble)@[slot as int] != member {
            assert(ensemble@[slot as int] != old(ensemble)@[slot as int]);
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(
    ensures final(named)@ == spec_note_named(old(named)@, ensemble),
))]
fn note_named<E>(named: &mut Vec<E>, ensemble: E) {
    named.push(ensemble);
    #[cfg(verus_keep_ghost)]
    proof! { assert(named@ =~= spec_note_named(old(named)@, ensemble)); }
}

#[cfg(verus_keep_ghost)]
verus! {
    type ReplyMove<E, L> = spec_fn(E, L) -> Option<E>;

    pub open spec fn named_suffix<E, L>(current: E, reply: Seq<L>,
        next: ReplyMove<E, L>) -> Seq<E>
        decreases reply.len(),
    {
        if reply.len() == 0 { Seq::empty() }
        else {
            match next(current, reply[0]) {
                Some(moved) => seq![moved] + named_suffix(moved, reply.drop_first(), next),
                None => named_suffix(current, reply.drop_first(), next),
            }
        }
    }
}

/// Start each reply at the same known ensemble and retain every move in order.
#[cfg_attr(verus_keep_ghost, verus_spec(
    requires
        old(named)@.len() > 0,
        forall|state: &E, link: &L| #[trigger] call_requires(next, (state, link)),
        forall|state: &E, link: &L, result: Option<E>| #[trigger] call_ensures(next, (state, link), result)
            ==> result == model@(*state, *link),
    ensures final(named)@ == old(named)@ + named_suffix(old(named)@[0], reply@, model@),
))]
pub(super) fn note_suffix<E, L>(
    named: &mut Vec<E>,
    reply: &[L],
    next: impl Fn(&E, &L) -> Option<E>,
    #[cfg(verus_keep_ghost)] model: Ghost<ReplyMove<E, L>>,
) {
    let mut i = 0;
    let mut current = 0;
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(reply@.skip(0) =~= reply@);
        assert(old(named)@ + Seq::<E>::empty() =~= old(named)@);
    }
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= reply.len(), current < named.len(),
            forall|state: &E, link: &L| #[trigger] call_requires(next, (state, link)),
            forall|state: &E, link: &L, result: Option<E>| #[trigger] call_ensures(next, (state, link), result)
                ==> result == model@(*state, *link),
            named@ + named_suffix(named@[current as int], reply@.skip(i as int), model@)
                == old(named)@ + named_suffix(old(named)@[0], reply@, model@),
        decreases reply.len() - i,
    ))]
    while i < reply.len() {
        #[cfg(verus_keep_ghost)]
        proof! {
            let rest = reply@.skip(i as int);
            assert(rest[0] == reply@[i as int]);
            assert(rest.drop_first() =~= reply@.skip(i as int + 1));
        }
        if let Some(moved) = next(&named[current], &reply[i]) {
            current = named.len();
            #[cfg(verus_keep_ghost)]
            proof_decl! { let ghost before = named@; }
            note_named(named, moved);
            #[cfg(verus_keep_ghost)]
            proof! {
                assert(named@ =~= before + seq![moved]);
                let suffix = named_suffix(moved, reply@.skip(i as int + 1), model@);
                assert(named@ + suffix =~= before + (seq![moved] + suffix));
            }
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(named@ + Seq::<E>::empty() =~= named@); }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (at_head && match kind {
        LinkClass::Seal => !has_epoch || previous < epoch,
        LinkClass::Reconfigure => has_epoch && previous == epoch && changed_ensemble,
        LinkClass::End => has_epoch && previous == epoch && !ended,
    })
))]
pub(super) fn link_rules(
    kind: LinkClass,
    at_head: bool,
    has_epoch: bool,
    previous: u64,
    epoch: u64,
    ended: bool,
    changed_ensemble: bool,
) -> bool {
    at_head
        && match kind {
            LinkClass::Seal => !has_epoch || previous < epoch,
            LinkClass::Reconfigure => has_epoch && previous == epoch && changed_ensemble,
            LinkClass::End => has_epoch && previous == epoch && record_allowed(ended),
        }
}

#[derive(Clone, Copy)]
pub(super) enum LinkClass {
    Seal,
    Reconfigure,
    End,
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == !ended))]
pub(super) fn record_allowed(ended: bool) -> bool {
    !ended
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (in_range && lower_fits && upper_fits)
))]
fn cut_bounds(in_range: bool, lower_fits: bool, upper_fits: bool) -> bool {
    in_range && lower_fits && upper_fits
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (epoch, len)))]
pub(super) fn epoch_rank(epoch: Option<u64>, len: u64) -> (Option<u64>, u64) {
    (epoch, len)
}

#[cfg(verus_keep_ghost)]
verus! {
    pub open spec fn spec_epoch_at(ats: Seq<Lsn>, epochs: Seq<u64>, at: Lsn) -> Option<u64>
        decreases ats.len(),
    {
        if ats.len() == 0 || epochs.len() == 0 || ats[0].0 >= at.0 {
            None
        } else {
            match spec_epoch_at(ats.drop_first(), epochs.drop_first(), at) {
                Some(e) => Some(e),
                None => Some(epochs[0]),
            }
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (link_at.0 < at.0)))]
fn before_record(link_at: Lsn, at: Lsn) -> bool {
    link_at.0 < at.0
}

/// A link at `at` governs following records, including when several links
/// share that head.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_epoch_at(ats@, epochs@, at)))]
pub fn epoch_at(ats: &[Lsn], epochs: &[u64], at: Lsn) -> Option<u64> {
    let mut i = 0;
    let mut previous = None;
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(ats@.skip(0) =~= ats@);
        assert(epochs@.skip(0) =~= epochs@);
    }
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= ats.len(), i <= epochs.len(),
            spec_epoch_at(ats@, epochs@, at) ==
                match spec_epoch_at(ats@.skip(i as int), epochs@.skip(i as int), at) {
                    Some(e) => Some(e),
                    None => previous,
                },
        decreases ats.len() - i,
    ))]
    while i < ats.len() && i < epochs.len() && before_record(ats[i], at) {
        previous = Some(epochs[i]);
        #[cfg(verus_keep_ghost)]
        proof! {
            let a = ats@.skip(i as int);
            let e = epochs@.skip(i as int);
            assert(a[0] == ats@[i as int]);
            assert(e[0] == epochs@[i as int]);
            assert(a.drop_first() =~= ats@.skip(i as int + 1));
            assert(e.drop_first() =~= epochs@.skip(i as int + 1));
        }
        i += 1;
    }
    previous
}

#[cfg(verus_keep_ghost)]
verus! {
    pub open spec fn link_count<P>(log: Seq<Entry<P>>) -> nat
        decreases log.len(),
    {
        if log.len() == 0 { 0 }
        else { (if log[0] is Link { 1nat } else { 0nat }) + link_count(log.drop_first()) }
    }

    pub open spec fn spec_cut_ok(ats: Seq<Lsn>, size: int, link: int) -> bool {
        0 <= link <= ats.len()
            && (link == 0 || ats[link - 1].0 <= size)
            && (link == ats.len() || size <= ats[link].0)
    }

    pub proof fn link_count_bounded<P>(log: Seq<Entry<P>>)
        ensures link_count(log) <= log.len(),
        decreases log.len(),
    {
        if log.len() > 0 { link_count_bounded(log.drop_first()); }
    }
}

/// Convert an entry count into the history layer's record and link counts.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.1.0 == link_count(log@.take(if i <= log@.len() { i as int } else { log@.len() as int })),
    out.0.0 as int + out.1.0 as int == if i <= log@.len() { i as int } else { log@.len() as int },
))]
pub fn cut_of<P>(log: &[Entry<P>], i: u64) -> (Lsn, LinkIndex) {
    let end = index(i).min(log.len());
    let mut links = 0;
    let mut j = 0;
    #[cfg(verus_keep_ghost)]
    proof! { assert(log@.take(end as int).skip(0) =~= log@.take(end as int)); }
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            j <= end <= log.len(), links <= j,
            end as int == if i <= log@.len() { i as int } else { log@.len() as int },
            links + link_count(log@.take(end as int).skip(j as int)) == link_count(log@.take(end as int)),
        decreases end - j,
    ))]
    while j < end {
        #[cfg(verus_keep_ghost)]
        proof! {
            let rest = log@.take(end as int).skip(j as int);
            assert(rest[0] == log@[j as int]);
            assert(rest.drop_first() =~= log@.take(end as int).skip(j as int + 1));
        }
        if matches!(log[j], Entry::Link(_)) {
            links += 1;
        }
        j += 1;
    }
    (Lsn((end - links) as u64), LinkIndex(links as u64))
}

/// Check a history cut relative to its chain. `ats` begins at link 1.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == spec_cut_ok(ats@, size.0 as int, link.0 as int),
))]
pub fn cut_ok(ats: &[Lsn], size: Lsn, link: LinkIndex) -> bool {
    let i = index(link.0);
    if i as u128 != link.0 as u128 || i > ats.len() {
        return false;
    }
    cut_bounds(
        true,
        i == 0 || ats[i - 1].0 <= size.0,
        i == ats.len() || size.0 <= ats[i].0,
    )
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out as int == if i <= usize::MAX { i as int } else { usize::MAX as int }
))]
fn index(i: u64) -> usize {
    if i as u128 <= usize::MAX as u128 {
        i as usize
    } else {
        usize::MAX
    }
}

#[cfg(verus_keep_ghost)]
verus! {
    pub open spec fn spec_params_ok(params: Params) -> bool {
        params.n >= 3 && params.n % 2 == 1 && params.quiet_ms >= QUIET_MIN_MS
    }

    pub open spec fn spec_distinct(ensemble: Seq<(Member, Zone)>) -> bool {
        forall|i: int, j: int| 0 <= j < i < ensemble.len() ==>
            (#[trigger] ensemble[i]).0.keeper != (#[trigger] ensemble[j]).0.keeper
            && ensemble[i].0.key@ != ensemble[j].0.key@
    }

    pub open spec fn spec_ensemble_ok(ensemble: Seq<(Member, Zone)>, f: u8) -> bool {
        let same = |a: int, b: int| ensemble[a].1@ == ensemble[b].1@;
        spec_distinct(ensemble) && forall|i: int| 0 <= i < ensemble.len() ==>
            #[trigger] zone_size(same, i, ensemble.len()) <= f
    }

    pub open spec fn spec_genesis_ok(genesis: Genesis) -> bool {
        spec_params_ok(genesis.params) && genesis.members@.len() == genesis.params.n
            && spec_ensemble_ok(genesis.members@, genesis.params.n / 2)
    }

    pub open spec fn spec_slot_changes(ensemble: Seq<(Member, Zone)>, slot: u8, member: Member, zone: Zone) -> bool {
        slot < ensemble.len() && {
            let current = ensemble[slot as int];
            current.0.keeper != member.keeper || current.0.key@ != member.key@ || current.1@ != zone@
        }
    }

    pub struct PrefixState {
        pub head: int,
        pub epoch: Option<u64>,
        pub ended: Option<Lsn>,
        pub ensemble: Seq<(Member, Zone)>,
        pub f: u8,
    }

    pub open spec fn spec_genesis_prefix(genesis: Genesis) -> PrefixState {
        PrefixState { head: 0, epoch: None, ended: None, ensemble: genesis.members@, f: genesis.params.n / 2 }
    }

    pub open spec fn spec_record_prefix(prefix: PrefixState) -> PrefixState {
        PrefixState { head: prefix.head + 1, ..prefix }
    }

    pub open spec fn spec_moved(ensemble: Seq<(Member, Zone)>, link: Link) -> Seq<(Member, Zone)> {
        match link.kind {
            LinkKind::Reconfigure { slot, member, zone, .. } if spec_slot_changes(ensemble, slot, member, zone) =>
                spec_govern_slot(ensemble, slot as usize, (member, zone)),
            _ => ensemble,
        }
    }

    pub open spec fn spec_link_prefix(prefix: PrefixState, link: Link) -> PrefixState {
        PrefixState {
            epoch: Some(link.epoch),
            ended: if link.kind is End { Some(link.at) } else { prefix.ended },
            ensemble: spec_moved(prefix.ensemble, link),
            ..prefix
        }
    }

    pub open spec fn spec_valid_next(prefix: PrefixState, link: Link) -> bool {
        link.at.0 == prefix.head && match link.kind {
            LinkKind::Seal { .. } => match prefix.epoch { Some(prev) => prev < link.epoch, None => true },
            LinkKind::Reconfigure { slot, member, zone, .. } => prefix.epoch == Some(link.epoch)
                && spec_slot_changes(prefix.ensemble, slot, member, zone)
                && spec_ensemble_ok(spec_moved(prefix.ensemble, link), prefix.f),
            LinkKind::End => prefix.epoch == Some(link.epoch) && prefix.ended.is_none(),
        }
    }

    pub open spec fn spec_extend_prefix<P>(prefix: PrefixState, entry: Entry<P>) -> PrefixState {
        match entry {
            Entry::Record(_) => spec_record_prefix(prefix),
            Entry::Link(link) => spec_link_prefix(prefix, link),
        }
    }

    #[verifier::opaque]
    pub open spec fn spec_prefix<P>(genesis: Genesis, prior: Seq<Entry<P>>) -> PrefixState
        decreases prior.len(),
    {
        if prior.len() == 0 { spec_genesis_prefix(genesis) }
        else { spec_extend_prefix(spec_prefix(genesis, prior.drop_last()), prior.last()) }
    }

    pub proof fn prefix_after<P>(genesis: Genesis, prior: Seq<Entry<P>>, entry: Entry<P>)
        ensures spec_prefix(genesis, prior.push(entry)) == spec_extend_prefix(spec_prefix(genesis, prior), entry),
    {
        reveal_with_fuel(spec_prefix, 2);
        assert(prior.push(entry).drop_last() =~= prior);
    }

}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_params_ok(params)))]
pub fn params_ok(params: Params) -> bool {
    params.n >= 3 && params.n % 2 == 1 && params.quiet_ms >= QUIET_MIN_MS
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_genesis_ok(*genesis)))]
pub fn genesis_ok(genesis: &Genesis) -> bool {
    params_ok(genesis.params)
        && genesis.members.len() == usize::from(genesis.params.n)
        && ensemble_ok(&genesis.members, genesis.params.n / 2)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (left@ == right@)))]
fn key_equal(left: &[u8; 32], right: &[u8; 32]) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= 32, forall|j: int| 0 <= j < i ==> left@[j] == right@[j],
        decreases 32 - i,
    ))]
    while i < 32 {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(left@ =~= right@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_ensemble_ok(ensemble@, f)))]
fn ensemble_ok(ensemble: &[(Member, Zone)], f: u8) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= ensemble.len(),
            forall|a: int, b: int| 0 <= b < a < i ==>
                (#[trigger] ensemble@[a]).0.keeper != (#[trigger] ensemble@[b]).0.keeper
                    && ensemble@[a].0.key@ != ensemble@[b].0.key@,
        decreases ensemble.len() - i,
    ))]
    while i < ensemble.len() {
        let mut j = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant j <= i < ensemble.len(),
                forall|a: int, b: int| 0 <= b < a < i ==>
                    (#[trigger] ensemble@[a]).0.keeper != (#[trigger] ensemble@[b]).0.keeper
                        && ensemble@[a].0.key@ != ensemble@[b].0.key@,
                forall|b: int| 0 <= b < j ==> (#[trigger] ensemble@[b]).0.keeper != ensemble@[i as int].0.keeper
                    && ensemble@[b].0.key@ != ensemble@[i as int].0.key@,
            decreases i - j,
        ))]
        while j < i {
            let member = ensemble[i].0;
            let other = ensemble[j].0;
            if member.keeper.0 == other.keeper.0 || key_equal(&member.key, &other.key) {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    #[cfg(not(verus_keep_ghost))]
    let same_zone = |i: usize, j: usize| ensemble[i].1 == ensemble[j].1;
    #[cfg(verus_keep_ghost)]
    let same_zone = verus_exec_expr!(|i: usize, j: usize| -> (out: bool)
        requires i < ensemble.len(), j < ensemble.len(),
        ensures out == (ensemble@[i as int].1@ == ensemble@[j as int].1@),
        { ensemble[i].1 == ensemble[j].1 }
    );
    #[cfg(verus_keep_ghost)]
    proof_decl! { let ghost model = |i: int, j: int| ensemble@[i].1@ == ensemble@[j].1@; }
    domain_by(
        ensemble.len(),
        f,
        same_zone,
        #[cfg(verus_keep_ghost)]
        verus_exec_expr!(Ghost(model)),
    )
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == ensemble@))]
fn copy_ensemble(ensemble: &[(Member, Zone)]) -> Ensemble {
    let mut copy = Vec::with_capacity(ensemble.len());
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= ensemble.len(), copy@ == ensemble@.take(i as int),
        decreases ensemble.len() - i,
    ))]
    while i < ensemble.len() {
        copy.push((ensemble[i].0, ensemble[i].1.clone()));
        i += 1;
        #[cfg(verus_keep_ghost)]
        proof! { assert(copy@ =~= ensemble@.take(i as int)); }
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(copy@ =~= ensemble@); }
    copy
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == spec_slot_changes(old(ensemble)@, slot, member, *zone),
    final(ensemble)@ == if out { spec_govern_slot(old(ensemble)@, slot as usize, (member, *zone)) }
                       else { old(ensemble)@ },
))]
fn replace_slot(ensemble: &mut Ensemble, slot: u8, member: Member, zone: &Zone) -> bool {
    let index = usize::from(slot);
    if index >= ensemble.len() {
        return false;
    }
    let current = &ensemble[index];
    if current.0.keeper.0 == member.keeper.0
        && key_equal(&current.0.key, &member.key)
        && current.1 == *zone
    {
        return false;
    }
    set_slot(ensemble, index, (member, zone.clone()));
    true
}

/// Syntactic facts about the entries before the next entry to be checked.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub struct Prefix {
    pub head: Lsn,
    pub epoch: Option<u64>,
    pub ended: Option<Lsn>,
    pub ensemble: Ensemble,
    #[cfg(not(verus_keep_ghost))]
    f: u8,
    #[cfg(verus_keep_ghost)]
    pub f: u8,
}

#[cfg(verus_keep_ghost)]
verus! {
    impl View for Prefix {
        type V = PrefixState;

        open spec fn view(&self) -> PrefixState {
            PrefixState { head: self.head.0 as int, epoch: self.epoch, ended: self.ended, ensemble: self.ensemble@, f: self.f }
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == spec_genesis_prefix(*genesis)))]
pub fn genesis_prefix(genesis: &Genesis) -> Prefix {
    Prefix {
        head: Lsn(0),
        epoch: None,
        ended: None,
        ensemble: copy_ensemble(&genesis.members),
        f: genesis.params.n / 2,
    }
}

impl Prefix {
    #[cfg(not(verus_keep_ghost))]
    pub fn from_genesis(genesis: &Genesis) -> Self {
        genesis_prefix(genesis)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        out == (old(self)@.ended.is_none() && old(self)@.head < u64::MAX),
        final(self)@ == if out { spec_record_prefix(old(self)@) } else { old(self)@ },
    ))]
    pub fn push_record(&mut self) -> bool {
        if !record_allowed(self.ended.is_some()) || self.head.0 == u64::MAX {
            return false;
        }
        self.head.0 += 1;
        true
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        out == spec_valid_next(old(self)@, *link),
        final(self)@ == if out { spec_link_prefix(old(self)@, *link) } else { old(self)@ },
    ))]
    pub fn push_link(&mut self, link: &Link) -> bool {
        if !valid_next(self, link) {
            return false;
        }
        if let LinkKind::Reconfigure {
            slot, member, zone, ..
        } = &link.kind
        {
            replace_slot(&mut self.ensemble, *slot, *member, zone);
        }
        self.epoch = Some(link.epoch);
        if matches!(link.kind, LinkKind::End) {
            self.ended = Some(link.at);
        }
        true
    }
}

/// A link must sit at the current record head and follow the authority history.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_valid_next(prefix@, *link)))]
pub fn valid_next(prefix: &Prefix, link: &Link) -> bool {
    if link.at.0 != prefix.head.0 {
        return false;
    }
    let (kind, moved) = match &link.kind {
        LinkKind::Seal { .. } => (LinkClass::Seal, false),
        LinkKind::Reconfigure {
            slot, member, zone, ..
        } => {
            let mut next = copy_ensemble(&prefix.ensemble);
            (
                LinkClass::Reconfigure,
                replace_slot(&mut next, *slot, *member, zone) && ensemble_ok(&next, prefix.f),
            )
        }
        LinkKind::End => (LinkClass::End, false),
    };
    link_rules(
        kind,
        true,
        prefix.epoch.is_some(),
        prefix.epoch.unwrap_or(0),
        link.epoch,
        prefix.ended.is_some(),
        moved,
    )
}

#[cfg(not(verus_keep_ghost))]
mod chain {
    use super::super::{Ballot, Ensemble, Entry, Genesis, Link, LinkKind};
    use super::{domain_by, epoch_rank, index, note_suffix, replace_slot, voter_ensembles};
    /// No zone may contain more than `f` entries.
    pub fn domain_ok<Z: Eq>(zones: &[Z], f: u8) -> bool {
        domain_by(zones.len(), f, |i, j| zones[i] == zones[j])
    }

    fn apply_move(ensemble: &mut Ensemble, link: &Link) {
        if let LinkKind::Reconfigure {
            slot, member, zone, ..
        } = &link.kind
        {
            replace_slot(ensemble, *slot, *member, zone);
        }
    }

    /// Ensemble in force immediately before entry `i`. Genesis is implicit.
    pub fn gov<P>(genesis: &Genesis, log: &[Entry<P>], i: u64) -> Ensemble {
        let mut ensemble = genesis.members.clone();
        for entry in log.iter().take(index(i)) {
            if let Entry::Link(link) = entry {
                apply_move(&mut ensemble, link);
            }
        }
        ensemble
    }

    /// The ensemble before entry `i`, plus the incoming one when `i` is a move.
    pub fn voters<P>(genesis: &Genesis, log: &[Entry<P>], i: u64) -> Vec<Ensemble> {
        let outgoing = gov(genesis, log, i);
        if let Some(Entry::Link(link)) = log.get(index(i)) {
            if matches!(link.kind, LinkKind::Reconfigure { .. }) {
                let mut incoming = outgoing.clone();
                apply_move(&mut incoming, link);
                return voter_ensembles(outgoing, Some(incoming));
            }
        }
        voter_ensembles(outgoing, None)
    }

    pub fn rank(synced: Option<Ballot>, len: u64) -> (Option<u64>, u64) {
        epoch_rank(synced.map(|b| b.epoch), len)
    }

    /// Discover every incoming ensemble named by the reply suffixes. Each reply
    /// supplies links strictly beyond the known chain, in chain order.
    pub fn named_ensembles<'a>(
        genesis: &Genesis,
        known: &[Link],
        replies: impl IntoIterator<Item = &'a [Link]>,
    ) -> Vec<Ensemble> {
        let mut initial = genesis.members.clone();
        for link in known {
            apply_move(&mut initial, link);
        }
        let mut named = vec![initial];
        for reply in replies {
            note_suffix(&mut named, reply, |current, link| {
                if matches!(link.kind, LinkKind::Reconfigure { .. }) {
                    let mut moved = current.clone();
                    apply_move(&mut moved, link);
                    Some(moved)
                } else {
                    None
                }
            });
        }
        named
    }

    #[cfg(test)]
    mod tests {
        use super::super::{Prefix, cut_of, cut_ok, epoch_at, genesis_ok, params_ok};
        use super::*;
        use crate::{
            JournalId, KeeperId, LinkIndex, Lsn,
            kernel::{Member, Params, QUIET_MIN_MS, Tenure},
        };

        fn member(id: u8) -> Member {
            Member {
                keeper: KeeperId(u128::from(id)),
                key: [id; 32],
            }
        }

        fn genesis() -> Genesis {
            Genesis {
                journal: JournalId(1),
                creator: [0; 32],
                nonce: 0,
                roster_at: Lsn(0),
                params: Params {
                    n: 5,
                    quiet_ms: QUIET_MIN_MS,
                    quota_bytes: 50,
                    max_record_bytes: 10,
                    max_batch_bytes: 10,
                },
                members: (1..=5)
                    .map(|id| (member(id), (id / 2).to_string()))
                    .collect(),
            }
        }

        fn seal(epoch: u64, at: u64) -> Link {
            Link {
                epoch,
                at: Lsn(at),
                kind: LinkKind::Seal {
                    proposal: 1,
                    tenure: Tenure::Writer,
                },
            }
        }

        fn reconfigure(slot: u8, id: u8, zone: &str) -> Link {
            Link {
                epoch: 1,
                at: Lsn(0),
                kind: LinkKind::Reconfigure {
                    slot,
                    member: member(id),
                    zone: zone.into(),
                    roster_at: Lsn(1),
                },
            }
        }

        #[test]
        fn params_ok_requires_at_least_three_odd_members_and_the_quiet_floor() {
            let params = genesis().params;
            for n in [0, 1, 2, 4, 6, 254] {
                assert!(!params_ok(Params { n, ..params }), "accepted n={n}");
            }
            for n in [3, 5, 255] {
                assert!(params_ok(Params { n, ..params }), "refused n={n}");
            }
            assert!(!params_ok(Params {
                quiet_ms: QUIET_MIN_MS - 1,
                ..params
            }));
        }

        #[test]
        fn a_move_requires_both_ensembles_and_preserves_domains() {
            let g = genesis();
            assert!(genesis_ok(&g));
            let mut prefix = Prefix::from_genesis(&g);
            assert!(prefix.push_link(&seal(1, 0)));
            assert!(!prefix.push_link(&reconfigure(0, 6, "1")));
            assert!(!prefix.push_link(&reconfigure(0, 2, "3")));
            assert!(!prefix.push_link(&reconfigure(0, 1, "0")));
            assert!(!prefix.push_link(&reconfigure(5, 6, "3")));
            let moved = reconfigure(0, 6, "3");
            assert!(prefix.push_link(&moved));
            let log = [Entry::<()>::Link(seal(1, 0)), Entry::Link(moved)];
            assert_eq!(
                voters(&g, &log, 1),
                vec![g.members.clone(), prefix.ensemble.clone()]
            );
            assert_eq!(gov(&g, &log, 2), prefix.ensemble);
        }

        #[test]
        fn end_allows_only_seals_and_moves_at_its_size() {
            let mut prefix = Prefix::from_genesis(&genesis());
            assert!(prefix.push_link(&seal(1, 0)));
            assert!(prefix.push_record());
            let end = Link {
                epoch: 1,
                at: Lsn(1),
                kind: LinkKind::End,
            };
            assert!(prefix.push_link(&end));
            assert!(!prefix.push_link(&end));
            assert!(!prefix.push_record());
            assert!(!prefix.push_link(&seal(1, 1)));
            assert!(!prefix.push_link(&seal(2, 2)));
            assert!(prefix.push_link(&seal(2, 1)));
            assert!(prefix.push_link(&Link {
                epoch: 2,
                at: Lsn(1),
                ..reconfigure(0, 6, "3")
            }));
        }

        #[test]
        fn links_can_share_the_same_record_position_during_publication() {
            let log = [
                Entry::Link(seal(1, 0)),
                Entry::Record(()),
                Entry::Link(seal(2, 1)),
                Entry::Link(seal(3, 1)),
            ];
            let ats = [Lsn(0), Lsn(1), Lsn(1)];
            for i in 0..=log.len() as u64 {
                let (size, links) = cut_of(&log, i);
                assert!(cut_ok(&ats, size, links));
                assert_eq!(size.0 + links.0, i);
            }
            assert!(!cut_ok(&ats, Lsn(2), LinkIndex(2)));
            assert_eq!(epoch_at(&ats, &[1, 2, 3], Lsn(1)), Some(1));
            assert_eq!(epoch_at(&ats, &[1, 2, 3], Lsn(2)), Some(3));
        }

        #[test]
        fn every_reply_suffix_starts_from_the_known_ensemble() {
            let g = genesis();
            let known = [reconfigure(0, 6, "3")];
            let a = [reconfigure(1, 7, "4")];
            let b = [reconfigure(2, 8, "5")];
            let ensembles = named_ensembles(&g, &known, [a.as_slice(), b.as_slice()]);
            assert_eq!(ensembles.len(), 3);
            assert_eq!(ensembles[0][0].0, member(6));
            assert_eq!(ensembles[1][1].0, member(7));
            assert_eq!(ensembles[2][1].0, member(2));
            assert_eq!(ensembles[2][2].0, member(8));
        }
    }
}
