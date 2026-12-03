//! Interpretation of an accepted entry prefix of one segment, and the pure
//! rules that join segments into a virtual log (annex 2 §2.2, read through
//! SPEC §16.2; `docs/endgame/IMPLEMENTATION.md` §4.1).
//!
//! A segment's records carry virtual positions `base + 1 ..= base + size`.
//! A segment ends with at most one terminal link, `Extend{next}` or `End`;
//! after it only a `Seal` at the same position is valid. Membership never
//! changes inside a segment: every change is an `Extend`.
//!
//! Tenure rules (SPEC P1 L1, OD-SP5, OD-SP11; CONTRACT §10): a `Seal` opens
//! a tenure of its kind. Every other link sits under the tenure in force, at
//! its epoch. `Release{to}` closes the tenure irrevocably: only a `Seal` at a
//! higher epoch follows it. A `Custody` tenure never appends a record, never
//! commits `Config` or `End`, and its `Extend` keeps the journal, both scopes,
//! `params`, durability and config, changing only members. Every `Extend`
//! carries the config in force and the log's fork basis into its successor.

use super::Entry;
#[cfg(not(verus_keep_ghost))]
use super::{
    Ensemble, ForkBasis, Genesis, Link, LinkKind, Member, NodeId, Params, Prev, Q_CELL_MS,
    StreamConfig, Tenure, Zone,
};
#[cfg(verus_keep_ghost)]
use crate::types::{
    Ensemble, ForkBasis, Genesis, Link, LinkKind, Member, NodeId, Params, Prev, Q_CELL_MS,
    StreamConfig, Tenure, Zone,
};
use crate::{LinkIndex, Lsn, StreamId};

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

/// The link rules that need no genesis: position, epoch and closure.
/// `closed` is a terminal link or a release of the tenure in force.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (at_head && match kind {
        LinkClass::Seal => !has_epoch || previous < epoch,
        LinkClass::Tenured => has_epoch && previous == epoch && !closed && binds,
    })
))]
pub(super) fn link_rules(
    kind: LinkClass,
    at_head: bool,
    has_epoch: bool,
    previous: u64,
    epoch: u64,
    closed: bool,
    binds: bool,
) -> bool {
    at_head
        && match kind {
            LinkClass::Seal => !has_epoch || previous < epoch,
            LinkClass::Tenured => {
                has_epoch && previous == epoch && record_allowed(closed, false) && binds
            }
        }
}

#[derive(Clone, Copy)]
pub(super) enum LinkClass {
    /// Opens a tenure.
    Seal,
    /// Under the tenure in force: `Release`, `Config`, `Extend` or `End`.
    Tenured,
}

/// No record follows a terminal link or a release, and a Custody tenure
/// never appends one.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (!closed && !custody)))]
pub(super) fn record_allowed(closed: bool, custody: bool) -> bool {
    !closed && !custody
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
/// share that head. `ats` and `at` are virtual positions.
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

/// Convert an entry count into the segment's local record count and link
/// count. Add the segment's `base` for the virtual size ([`virtual_cut`]).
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

/// The virtual size and link count of the first `i` entries of a segment
/// whose first record is `base + 1`.
pub fn virtual_cut<P>(base: Lsn, log: &[Entry<P>], i: u64) -> (Lsn, LinkIndex) {
    let (records, links) = cut_of(log, i);
    (Lsn(base.0.saturating_add(records.0)), links)
}

/// Check a history cut relative to its segment chain. `ats` begins at link
/// 1; `ats` and `size` are virtual positions.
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
        params.n >= 3 && params.n % 2 == 1 && params.quiet_ms >= Q_CELL_MS
    }

    pub open spec fn spec_config_ok(config: StreamConfig) -> bool {
        config.read_fanout >= 1
    }

    pub open spec fn spec_fork_ok(fork: Option<ForkBasis>) -> bool {
        match fork {
            None => true,
            Some(basis) => basis.parent.0 != 0 && basis.at.0 >= 1,
        }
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

    pub open spec fn spec_base(genesis: Genesis) -> Lsn {
        match genesis.prev { Some(prev) => prev.base, None => Lsn(0) }
    }

    pub open spec fn spec_genesis_ok(genesis: Genesis) -> bool {
        spec_params_ok(genesis.params) && genesis.members@.len() == genesis.params.n
            && spec_ensemble_ok(genesis.members@, genesis.params.n / 2)
            && genesis.base == spec_base(genesis)
            && spec_config_ok(genesis.config)
            && spec_fork_ok(genesis.fork)
    }

    pub open spec fn spec_epoch_floor(genesis: Genesis) -> u64 {
        match genesis.prev { Some(prev) => prev.epoch_floor, None => 0 }
    }

    /// The successor binding of annex 2 §2.2 (VS0), one definition for the
    /// keeper and the verifier.
    pub open spec fn spec_extend_ok(g: Genesis, log: StreamId, self_id: StreamId,
        link: Link, next: Genesis) -> bool
    {
        next.prev == Some(Prev {
            log,
            stream: self_id,
            base: link.at,
            epoch_floor: link.epoch,
            ensemble: g.members,
            writer_scope: g.writer_scope,
        })
            && next.base == link.at
            && next.params == g.params
            && next.durability == g.durability
            && next.fork == g.fork
            && spec_genesis_ok(next)
    }

    /// A Custody extend changes only members (OD-SP5, R-BREAK-4).
    pub open spec fn spec_scopes_kept(g: Genesis, next: Genesis) -> bool {
        next.journal == g.journal
            && next.writer_scope == g.writer_scope
            && next.reader_scope == g.reader_scope
    }

    pub struct PrefixState {
        pub head: int,
        pub epoch: Option<u64>,
        pub terminal: Option<Lsn>,
        pub tenure: Option<Tenure>,
        pub released: bool,
        pub released_to: Option<NodeId>,
        pub config: StreamConfig,
        pub genesis: Genesis,
        pub log: StreamId,
        pub stream: StreamId,
    }

    pub open spec fn spec_genesis_prefix(genesis: Genesis, stream: StreamId, log: StreamId) -> PrefixState {
        PrefixState {
            head: genesis.base.0 as int,
            epoch: None,
            terminal: None,
            tenure: None,
            released: false,
            released_to: None,
            config: genesis.config,
            genesis,
            log,
            stream,
        }
    }

    pub open spec fn spec_record_open(prefix: PrefixState) -> bool {
        prefix.terminal.is_none() && !prefix.released && prefix.tenure != Some(Tenure::Custody)
    }

    /// A link under the tenure in force: its epoch, not closed.
    pub open spec fn spec_held(prefix: PrefixState, epoch: u64) -> bool {
        prefix.epoch == Some(epoch) && prefix.terminal.is_none() && !prefix.released
    }

    /// What a successor must keep beyond `spec_extend_ok`: the config in
    /// force, and under a Custody tenure the journal and both scopes.
    pub open spec fn spec_successor_keeps(prefix: PrefixState, next: Genesis) -> bool {
        next.config == prefix.config
            && (prefix.tenure == Some(Tenure::Custody) ==> spec_scopes_kept(prefix.genesis, next))
    }

    pub open spec fn spec_record_prefix(prefix: PrefixState) -> PrefixState {
        PrefixState { head: prefix.head + 1, ..prefix }
    }

    pub open spec fn spec_link_prefix(prefix: PrefixState, link: Link) -> PrefixState {
        let prefix = PrefixState { epoch: Some(link.epoch), ..prefix };
        match link.kind {
            LinkKind::Seal { tenure, .. } => PrefixState {
                tenure: Some(tenure),
                released: false,
                released_to: None,
                ..prefix
            },
            LinkKind::Release { to } => PrefixState { released: true, released_to: to, ..prefix },
            LinkKind::Config { config } => PrefixState { config, ..prefix },
            _ => PrefixState { terminal: Some(link.at), ..prefix },
        }
    }

    pub open spec fn spec_valid_next(prefix: PrefixState, link: Link) -> bool {
        link.at.0 == prefix.head && match link.kind {
            LinkKind::Seal { .. } => match prefix.epoch { Some(prev) => prev < link.epoch, None => true },
            LinkKind::Release { .. } => spec_held(prefix, link.epoch),
            LinkKind::Config { config } => spec_held(prefix, link.epoch)
                && prefix.tenure == Some(Tenure::Writer) && spec_config_ok(config),
            LinkKind::Extend { next } => spec_held(prefix, link.epoch)
                && spec_extend_ok(prefix.genesis, prefix.log, prefix.stream, link, *next)
                && spec_successor_keeps(prefix, *next),
            LinkKind::End { .. } => spec_held(prefix, link.epoch)
                && prefix.tenure == Some(Tenure::Writer),
        }
    }

    pub open spec fn spec_extend_prefix<P>(prefix: PrefixState, entry: Entry<P>) -> PrefixState {
        match entry {
            Entry::Record(_) => spec_record_prefix(prefix),
            Entry::Link(link) => spec_link_prefix(prefix, link),
        }
    }

    #[verifier::opaque]
    pub open spec fn spec_prefix<P>(genesis: Genesis, stream: StreamId, log: StreamId,
        prior: Seq<Entry<P>>) -> PrefixState
        decreases prior.len(),
    {
        if prior.len() == 0 { spec_genesis_prefix(genesis, stream, log) }
        else { spec_extend_prefix(spec_prefix(genesis, stream, log, prior.drop_last()), prior.last()) }
    }

    pub proof fn prefix_after<P>(genesis: Genesis, stream: StreamId, log: StreamId,
        prior: Seq<Entry<P>>, entry: Entry<P>)
        ensures spec_prefix(genesis, stream, log, prior.push(entry))
            == spec_extend_prefix(spec_prefix(genesis, stream, log, prior), entry),
    {
        reveal_with_fuel(spec_prefix, 2);
        assert(prior.push(entry).drop_last() =~= prior);
    }
}

/// `n` odd and at least 3, and `q_W ≥ Q_cell` (SPEC P1, R-BREAK-4).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_params_ok(params)))]
pub fn params_ok(params: Params) -> bool {
    params.n >= 3 && params.n % 2 == 1 && params.quiet_ms >= Q_CELL_MS
}

/// A config reaches at least one reader.
#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_config_ok(*config)))]
pub fn config_ok(config: &StreamConfig) -> bool {
    config.read_fanout >= 1
}

/// The fork basis's shape (SPEC §5.7): absent, or a nonzero parent and a
/// position naming a record. Keepers never read the parent; the basis is
/// bound by the log id, which the forking caller computed.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_fork_ok(*fork)))]
pub fn fork_ok(fork: &Option<ForkBasis>) -> bool {
    match fork {
        None => true,
        Some(basis) => basis.parent.0 != 0 && basis.at.0 >= 1,
    }
}

/// `base(g)`: the virtual position before the segment's first record.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_base(*genesis)))]
pub fn base_of(genesis: &Genesis) -> Lsn {
    match &genesis.prev {
        Some(prev) => prev.base,
        None => Lsn(0),
    }
}

/// `params_ok ∧ members.len() == n ∧ domain_ok(zones, n/2) ∧ distinct
/// members ∧ base == prev.map_or(0, |p| p.base) ∧ config_ok ∧ fork_ok`. Scope names
/// are valid by construction of `CellId` and `PoolId`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_genesis_ok(*genesis)))]
pub fn genesis_ok(genesis: &Genesis) -> bool {
    params_ok(genesis.params)
        && genesis.members.len() == usize::from(genesis.params.n)
        && ensemble_ok(&genesis.members, genesis.params.n / 2)
        && genesis.base.0 == base_of(genesis).0
        && config_ok(&genesis.config)
        && fork_ok(&genesis.fork)
}

/// The voters of a segment: its members. An ensemble never changes inside
/// a segment.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == genesis.members@))]
pub fn voters(genesis: &Genesis) -> &Ensemble {
    &genesis.members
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

/// `extend_ok(g, self, link, next)` (annex 2 §2.2, VS0): `next.prev` binds
/// this segment, the link's position and epoch, this segment's members and
/// writer scope; `next` starts at the link's position, keeps `params`,
/// durability and the fork basis, carries a `masking_base` between this
/// segment's and the link's position (CONTRACT §5a: never lowered), and is
/// itself well formed. This is the part checkable from
/// `g` alone; [`valid_next`] adds [`successor_keeps`] from the prefix (the
/// config in force, and scopes and journal under a Custody tenure). Under
/// a Writer tenure scopes and journal may change (a pool, cell or journal
/// move); the roster binding of `next.members` is a verifier rule
/// (`attest::chain_link_ok`).
#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == spec_extend_ok(*g, log, self_id, *link, *next)
))]
pub fn extend_ok_in(
    g: &Genesis,
    log: StreamId,
    self_id: StreamId,
    link: &Link,
    next: &Genesis,
) -> bool {
    let binds = match &next.prev {
        Some(Prev {
            log: prev_log,
            stream,
            base,
            epoch_floor,
            masking_base,
            ensemble,
            writer_scope,
        }) => {
            *prev_log == log
                && *stream == self_id
                && *base == link.at
                && *epoch_floor == link.epoch
                && g.masking_base() <= *masking_base
                && *masking_base <= link.at
                && *ensemble == g.members
                && *writer_scope == g.writer_scope
        }
        None => false,
    };
    binds
        && next.base == link.at
        && next.params == g.params
        && next.durability == g.durability
        && next.fork == g.fork
        && genesis_ok(next)
}

/// A Custody extend changes only members: the journal and both scopes are
/// kept (SPEC P1, OD-SP5, R-BREAK-4). `params` and durability are kept by
/// every extend ([`extend_ok_in`]).
#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_scopes_kept(*g, *next)))]
pub fn scopes_kept(g: &Genesis, next: &Genesis) -> bool {
    next.journal == g.journal
        && next.writer_scope == g.writer_scope
        && next.reader_scope == g.reader_scope
}

/// What a successor keeps beyond [`extend_ok_in`]: `config` is the config
/// in force at the `Extend`, and under a Custody tenure [`scopes_kept`].
#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_successor_keeps(prefix@, *next)))]
pub fn successor_keeps(prefix: &Prefix, next: &Genesis) -> bool {
    next.config == prefix.config
        && (!matches!(prefix.tenure, Some(Tenure::Custody)) || scopes_kept(&prefix.genesis, next))
}

/// The release disjunct of claim admission (SPEC P1 L1, OD-SP5; CONTRACT
/// §10): the tenure in force committed a release addressed to `claimer` or
/// to nobody. `claimer` is the node id of the caller's certificate.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (released && match released_to { Some(to) => to.0 == claimer.0, None => true })
))]
pub fn release_admits(released: bool, released_to: Option<NodeId>, claimer: NodeId) -> bool {
    released
        && match released_to {
            Some(to) => to.0 == claimer.0,
            None => true,
        }
}

/// The tenure part of claim admission, decided by each keeper atomically
/// with its promise, beside the fence and [`Genesis::admits_claim`]: the
/// tenure in force released to this claimer or to anyone, or it has been
/// quiet at this keeper for the genesis's `q_W` (`params.quiet_ms`, at least
/// `Q_cell`). `quiet_for_ms` is the keeper-local monotonic time since the
/// last activity of the tenure in force (`u64::MAX` when the segment never
/// had one). `released` and `released_to` come from the keeper's own
/// [`Prefix`]. Refused claims answer `Active{quiet_ms}`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == ((released && match released_to { Some(to) => to.0 == claimer.0, None => true })
        || quiet_for_ms >= q_w_ms)
))]
pub fn tenure_admits(
    released: bool,
    released_to: Option<NodeId>,
    claimer: NodeId,
    quiet_for_ms: u64,
    q_w_ms: u64,
) -> bool {
    release_admits(released, released_to, claimer) || quiet_for_ms >= q_w_ms
}

/// Syntactic facts about the entries of one segment before the next entry
/// to be checked. `head` is the virtual record head.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub struct Prefix {
    pub head: Lsn,
    pub epoch: Option<u64>,
    /// Where the terminal link (`Extend` or `End`) sits, once accepted.
    pub terminal: Option<Lsn>,
    /// The kind of the tenure in force: the newest `Seal`'s.
    pub tenure: Option<Tenure>,
    /// The tenure in force committed (or, over accepted entries, accepted)
    /// a `Release`. Cleared by the next `Seal`.
    pub released: bool,
    /// That release's addressee, if any.
    pub released_to: Option<NodeId>,
    /// The config in force: the genesis's, then each `Config` link's.
    #[cfg(not(verus_keep_ghost))]
    config: StreamConfig,
    #[cfg(verus_keep_ghost)]
    pub config: StreamConfig,
    #[cfg(not(verus_keep_ghost))]
    genesis: Genesis,
    #[cfg(verus_keep_ghost)]
    pub genesis: Genesis,
    #[cfg(not(verus_keep_ghost))]
    log: StreamId,
    #[cfg(verus_keep_ghost)]
    pub log: StreamId,
    #[cfg(not(verus_keep_ghost))]
    stream: StreamId,
    #[cfg(verus_keep_ghost)]
    pub stream: StreamId,
}

#[cfg(verus_keep_ghost)]
verus! {
    impl View for Prefix {
        type V = PrefixState;

        open spec fn view(&self) -> PrefixState {
            PrefixState {
                    head: self.head.0 as int,
                    epoch: self.epoch,
                    terminal: self.terminal,
                    tenure: self.tenure,
                    released: self.released,
                    released_to: self.released_to,
                    config: self.config,
                    genesis: self.genesis,
                    log: self.log,
                    stream: self.stream,
                }
        }
    }
}

/// The prefix of an empty segment. `stream` is the segment's own id and
/// `log` the virtual log's id (`Genesis::log_id`).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == spec_genesis_prefix(*genesis, stream, log)))]
pub fn genesis_prefix(genesis: &Genesis, stream: StreamId, log: StreamId) -> Prefix {
    Prefix {
        head: genesis.base,
        epoch: None,
        terminal: None,
        tenure: None,
        released: false,
        released_to: None,
        config: genesis.config,
        genesis: genesis.clone(),
        log,
        stream,
    }
}

impl Prefix {
    /// The prefix of an empty segment `genesis` whose id is `self_id`.
    #[cfg(not(verus_keep_ghost))]
    pub fn from_genesis(genesis: &Genesis, self_id: StreamId) -> Self {
        genesis_prefix(genesis, self_id, genesis.log_id())
    }

    #[cfg(not(verus_keep_ghost))]
    pub fn genesis(&self) -> &Genesis {
        &self.genesis
    }

    /// The config in force: what an `Extend` must carry into its successor,
    /// and what install serves (`share`, `read_fanout`).
    #[cfg(not(verus_keep_ghost))]
    pub fn config(&self) -> &StreamConfig {
        &self.config
    }

    /// Whether the tenure in force may append a record: no terminal, not
    /// released, and not a Custody tenure.
    #[cfg(not(verus_keep_ghost))]
    pub fn record_open(&self) -> bool {
        record_allowed(
            self.terminal.is_some() || self.released,
            matches!(self.tenure, Some(Tenure::Custody)),
        )
    }

    /// This segment's id.
    #[cfg(not(verus_keep_ghost))]
    pub fn stream(&self) -> StreamId {
        self.stream
    }

    /// The virtual log's id.
    #[cfg(not(verus_keep_ghost))]
    pub fn log(&self) -> StreamId {
        self.log
    }

    /// `f`, the number of member failures the segment tolerates.
    #[cfg(not(verus_keep_ghost))]
    pub fn f(&self) -> u8 {
        self.genesis.params.n / 2
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        out == (spec_record_open(old(self)@) && old(self)@.head < u64::MAX),
        final(self)@ == if out { spec_record_prefix(old(self)@) } else { old(self)@ },
    ))]
    pub fn push_record(&mut self) -> bool {
        let custody = matches!(self.tenure, Some(Tenure::Custody));
        if !record_allowed(self.terminal.is_some() || self.released, custody)
            || self.head.0 == u64::MAX
        {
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
        self.epoch = Some(link.epoch);
        match &link.kind {
            LinkKind::Seal { tenure, .. } => {
                self.tenure = Some(*tenure);
                self.released = false;
                self.released_to = None;
            }
            LinkKind::Release { to } => {
                self.released = true;
                self.released_to = *to;
            }
            LinkKind::Config { config } => self.config = *config,
            LinkKind::Extend { .. } | LinkKind::End { .. } => self.terminal = Some(link.at),
        }
        true
    }
}

/// `valid_next(prefix, link)` (annex 2 §2.2; SPEC P1 L1, OD-SP5):
/// 1. every link sits at the virtual record head;
/// 2. a `Seal` raises the epoch (a segment starts with no epoch) and opens a
///    tenure of its kind;
/// 3. `Release`, `Config`, `Extend` and `End` keep the epoch of the tenure in
///    force, and need it neither terminated nor released;
/// 4. after a terminal or a release, only a `Seal` at the same position
///    (rule 1 with no records after either);
/// 5. `Config` and `End` need a Writer tenure; `Config` needs `config_ok`;
/// 6. `Extend{next}` needs `extend_ok` and [`successor_keeps`]: the config
///    in force, and under a Custody tenure the journal and both scopes.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_valid_next(prefix@, *link)))]
pub fn valid_next(prefix: &Prefix, link: &Link) -> bool {
    if link.at.0 != prefix.head.0 {
        return false;
    }
    let writer = matches!(prefix.tenure, Some(Tenure::Writer));
    let (kind, binds) = match &link.kind {
        LinkKind::Seal { .. } => (LinkClass::Seal, true),
        LinkKind::Release { .. } => (LinkClass::Tenured, true),
        LinkKind::Config { config } => (LinkClass::Tenured, writer && config_ok(config)),
        LinkKind::Extend { next } => (
            LinkClass::Tenured,
            extend_ok_in(&prefix.genesis, prefix.log, prefix.stream, link, next)
                && successor_keeps(prefix, next),
        ),
        LinkKind::End { .. } => (LinkClass::Tenured, writer),
    };
    link_rules(
        kind,
        true,
        prefix.epoch.is_some(),
        prefix.epoch.unwrap_or(0),
        link.epoch,
        prefix.terminal.is_some() || prefix.released,
        binds,
    )
}

#[cfg(not(verus_keep_ghost))]
mod chain {
    use super::super::{Ballot, Genesis, Link, LinkKind};
    use super::{domain_by, epoch_rank, extend_ok_in};
    use crate::StreamId;

    /// No zone may contain more than `f` entries.
    pub fn domain_ok<Z: Eq>(zones: &[Z], f: u8) -> bool {
        domain_by(zones.len(), f, |i, j| zones[i] == zones[j])
    }

    pub fn rank(synced: Option<Ballot>, len: u64) -> (Option<u64>, u64) {
        epoch_rank(synced.map(|b| b.epoch), len)
    }

    /// `extend_ok(g, self_id, link, next)`: [`super::extend_ok_in`] under
    /// `g`'s own log id.
    pub fn extend_ok(g: &Genesis, self_id: StreamId, link: &Link, next: &Genesis) -> bool {
        matches!(link.kind, LinkKind::Extend { .. })
            && extend_ok_in(g, g.log_id(), self_id, link, next)
    }

    /// A successor named by some reply's `Extend` link.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Named {
        pub next: Genesis,
        /// The `Extend` lies in some reply's committed prefix (`log[..cut]`).
        pub committed: bool,
    }

    /// The `next` of every `Extend` in any reply, accepted ones included, in
    /// first-seen order and without duplicates. Each reply is the links an
    /// `Observe` returned and how many of them lie in that keeper's
    /// `log[..cut]` (links are returned in chain order, so the committed ones
    /// are a prefix). One function for `ChainSeal` and `ChainObserve`.
    pub fn named_segments(replies: &[(&[Link], u64)]) -> Vec<Named> {
        let mut named: Vec<Named> = Vec::new();
        for (links, committed_links) in replies {
            for (index, link) in links.iter().enumerate() {
                let LinkKind::Extend { next } = &link.kind else {
                    continue;
                };
                let committed = (index as u64) < *committed_links;
                match named.iter_mut().find(|known| known.next == **next) {
                    Some(known) => known.committed |= committed,
                    None => named.push(Named {
                        next: (**next).clone(),
                        committed,
                    }),
                }
            }
        }
        named
    }

    /// `on_chain(g, replies)`: the first segment, or some keeper of `g`
    /// accepted an entry. Sound because no `Accept` reaches a successor
    /// before its `Extend` is chosen (H1, VS4), and a chain seal commits an
    /// adopted `Extend` before any `Accept` on its successor.
    pub fn on_chain(g: &Genesis, accepted_lens: &[u64]) -> bool {
        g.prev.is_none() || accepted_lens.iter().any(|&len| len > 0)
    }

    /// `orphaned(pred_links, s)` over the predecessor's committed links as
    /// its keepers report them: the committed terminal names another
    /// segment, or a `Seal` above `s.prev.epoch_floor` is committed with no
    /// `Extend{s}` before it. (An `Extend{s}` can only carry epoch
    /// `s.prev.epoch_floor`, by `extend_ok`.) A first segment is never an
    /// orphan.
    pub fn orphaned(pred_committed: &[Link], s: &Genesis, s_id: StreamId) -> bool {
        let Some(prev) = &s.prev else {
            return false;
        };
        for link in pred_committed {
            match &link.kind {
                LinkKind::Extend { next } => {
                    return next.stream_id().ok() != Some(s_id);
                }
                LinkKind::End { .. } => return true,
                LinkKind::Seal { .. } if link.epoch > prev.epoch_floor => return true,
                // A release or config change under a tenure at or below
                // `epoch_floor` names no other successor.
                LinkKind::Seal { .. } | LinkKind::Release { .. } | LinkKind::Config { .. } => {}
            }
        }
        false
    }

    #[cfg(test)]
    mod tests {
        use super::super::{cut_of, cut_ok, epoch_at, params_ok};
        use super::*;
        use crate::{
            JournalId, KeeperId, LinkIndex, Lsn,
            kernel::{
                CellId, Durability, Entry, Member, Params, PoolId, Q_CELL_MS, Scope,
                ShareKey, StreamConfig, Tenure,
            },
        };

        fn member(id: u8) -> Member {
            Member {
                keeper: KeeperId(u128::from(id)),
                key: [id; 32],
            }
        }

        fn scope(pool: &str) -> Scope {
            Scope {
                cell: CellId::new("cell").unwrap(),
                pool: PoolId::new(pool).unwrap(),
            }
        }

        fn genesis() -> Genesis {
            Genesis {
                journal: JournalId(1),
                nonce: 0,
                roster_at: Lsn(0),
                params: Params {
                    n: 3,
                    quiet_ms: Q_CELL_MS,
                    quota_bytes: 50,
                    max_record_bytes: 10,
                    max_batch_bytes: 10,
                },
                members: (1..=3).map(|id| (member(id), id.to_string())).collect(),
                base: Lsn(0),
                prev: None,
                writer_scope: scope("pool"),
                reader_scope: scope("pool"),
                durability: Durability::Quorum,
                config: StreamConfig {
                    share: ShareKey(1),
                    read_fanout: 1,
                },
                fork: None,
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

        #[test]
        fn params_ok_requires_at_least_three_odd_members_and_the_quiet_floor() {
            let params = genesis().params;
            for n in [0, 1, 2, 4, 6, 254] {
                assert!(!params_ok(Params { n, ..params }), "accepted n={n}");
            }
            for n in [3, 5, 255] {
                assert!(params_ok(Params { n, ..params }), "refused n={n}");
            }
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
    }
}
