//! The deterministic transition for one keeper's copy of a stream.

use journal_history::kernel::{
    Ballot, Entry, Genesis, Guard, IdentityId, Link, LinkKind, Member, Tenure, Zone,
};
use journal_history::{KeeperId, LinkIndex, Lsn};

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(not(verus_keep_ghost))]
pub use transition::{LogEntry, LogView, step_from_view as step};

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub enum IdentityClass {
    Client,
    Writer,
    Repairer,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub enum JoinRole {
    Create,
    Learn,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub struct Ctx {
    pub identity: IdentityId,
    pub class: IdentityClass,
    pub keeper: KeeperId,
    pub key: [u8; 32],
    pub idle_ms: u64,
    pub below_reserve: bool,
}

impl Ctx {
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out.keeper == self.keeper && out.key@ == self.key@))]
    fn member(&self) -> Member {
        Member {
            keeper: self.keeper,
            key: self.key,
        }
    }
}

/// A keeper's durable metadata. The log lives behind `LogView`.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub struct Sigma {
    pub genesis: Genesis,
    pub promised: Option<Ballot>,
    pub synced: Option<Ballot>,
    pub cut: u64,
    pub floor: Lsn,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub struct DepartedChain {
    pub links: Vec<Link>,
    pub committed_links: LinkIndex,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub enum Life {
    Absent,
    Live(Sigma),
    Departed(DepartedChain),
    Gone,
}

/// At and above the transmitted floor a record carries its body. Below
/// that floor the keeper only needs the leaf for its durable history.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub enum Record<P> {
    Payload(P),
    Leaf([u8; 32]),
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub enum KRequest<P> {
    Join {
        genesis: Genesis,
        role: JoinRole,
    },
    Promise {
        b: Ballot,
        guard: Guard,
    },
    Accept {
        b: Ballot,
        start: u64,
        entries: Vec<Entry<Record<P>>>,
        cut: u64,
        floor: Lsn,
    },
    Fetch {
        b: Ballot,
        from: u64,
        max: u64,
    },
    Trim {
        b: Ballot,
        through: Lsn,
    },
    Observe {
        b: Option<Ballot>,
        after_link: LinkIndex,
    },
    Discard {
        b: Ballot,
    },
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub enum KReply<P> {
    Joined,
    Promised {
        synced: Option<Ballot>,
        len: u64,
        cut: u64,
        floor: Lsn,
    },
    Accepted {
        len: u64,
    },
    Entries {
        from: u64,
        entries: Vec<Entry<Record<P>>>,
    },
    Trimmed {
        floor: Lsn,
    },
    Observed {
        len: u64,
        cut: u64,
        floor: Lsn,
        promised: Option<Ballot>,
        synced: Option<Ballot>,
        ended: bool,
        retained_bytes: u64,
        idle_ms: u64,
        links: Vec<Link>,
    },
    Fenced {
        promised: Option<Ballot>,
    },
    Active {
        quiet_ms: u64,
    },
    Unauthorized,
    NotMember,
    Departed,
    Gone,
    Conflict {
        cut: u64,
    },
    InvalidLink,
    Ended {
        size: Lsn,
    },
    Busy,
}

/// Apply an `Accept` by retaining `log[..start]` and installing `entries`
/// after it. Trimming and departure also change what the shell stores.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub enum Delta<P> {
    None,
    Join(Sigma),
    Promise(Ballot),
    Accept {
        start: u64,
        entries: Vec<Entry<Record<P>>>,
        synced: Option<Ballot>,
        cut: u64,
        floor: Lsn,
    },
    Trim {
        floor: Lsn,
    },
    Depart {
        promised: Ballot,
        chain: DepartedChain,
    },
}

type Step<P> = (Delta<P>, KReply<P>, bool);

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (Delta::<P>::None, reply, false),
))]
fn unchanged<P>(reply: KReply<P>) -> Step<P> {
    (Delta::None, reply, false)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == ((class == IdentityClass::Writer && tenure == Tenure::Writer)
        || (class == IdentityClass::Repairer && tenure == Tenure::Custody))
))]
pub fn role_allows(class: IdentityClass, tenure: Tenure) -> bool {
    matches!(
        (class, tenure),
        (IdentityClass::Writer, Tenure::Writer) | (IdentityClass::Repairer, Tenure::Custody)
    )
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (left@ == right@)))]
fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            left.len() == right.len(), i <= left.len(),
            forall|j: int| 0 <= j < i ==> left@[j] == right@[j],
        decreases left.len() - i,
    ))]
    while i < left.len() {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(left@ =~= right@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (left@ == right@)))]
fn same_identity(left: &IdentityId, right: &IdentityId) -> bool {
    same_bytes(left.as_slice(), right.as_slice())
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    exists|i: int| 0 <= i < ensemble@.len() &&
        (#[trigger] ensemble@[i]).0.keeper.0 == member.keeper.0 && ensemble@[i].0.key@ == member.key@
)))]
fn names(ensemble: &[(Member, Zone)], member: Member) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= ensemble.len(),
            forall|j: int| 0 <= j < i ==>
                (#[trigger] ensemble@[j]).0.keeper.0 != member.keeper.0 || ensemble@[j].0.key@ != member.key@,
        decreases ensemble.len() - i,
    ))]
    while i < ensemble.len() {
        let candidate = ensemble[i].0;
        if candidate.keeper.0 == member.keeper.0 && same_identity(&candidate.key, &member.key) {
            return true;
        }
        i += 1;
    }
    false
}

#[cfg(verus_keep_ghost)]
verus! {
    pub open spec fn spec_same_ballot(left: Ballot, right: Ballot) -> bool {
        left.epoch == right.epoch && left.identity@ == right.identity@
            && left.proposal == right.proposal && left.tenure == right.tenure
    }

    pub open spec fn spec_promised_matches(promised: Option<Ballot>, b: Ballot) -> bool {
        match promised {
            Some(p) => spec_same_ballot(p, b),
            None => false,
        }
    }

    pub open spec fn spec_role_allows(class: IdentityClass, tenure: Tenure) -> bool {
        (class == IdentityClass::Writer && tenure == Tenure::Writer)
            || (class == IdentityClass::Repairer && tenure == Tenure::Custody)
    }

    pub open spec fn spec_authorized(ctx: Ctx, b: Ballot) -> bool {
        b.identity@ == ctx.identity@ && spec_role_allows(ctx.class, b.tenure)
    }

    pub open spec fn spec_fence_admits(promised: Option<Ballot>, b: Ballot) -> bool {
        match promised {
            None => true,
            Some(p) => p.epoch < b.epoch || spec_same_ballot(p, b),
        }
    }

    pub open spec fn spec_guard_duration(guard: Guard) -> Option<u64> {
        match guard {
            Guard::None => None,
            Guard::Quiet { ms } => Some(ms),
        }
    }

    pub open spec fn spec_writer_guard(guard: Option<u64>, idle_ms: u64) -> bool {
        match guard {
            None => true,
            Some(ms) => idle_ms >= ms,
        }
    }

    pub open spec fn spec_guard_admits(promised: Option<Ballot>, b: Ballot, guard: Option<u64>, idle_ms: u64, quiet_ms: u64) -> bool {
        promised.is_none() || spec_promised_matches(promised, b)
            || (b.tenure == Tenure::Writer && spec_writer_guard(guard, idle_ms))
            || idle_ms >= quiet_ms
    }

    pub open spec fn spec_promise_admits(promised: Option<Ballot>, b: Ballot, guard: Option<u64>, ctx: Ctx, quiet_ms: u64) -> bool {
        spec_authorized(ctx, b) && spec_fence_admits(promised, b) && spec_guard_admits(promised, b, guard, ctx.idle_ms, quiet_ms)
    }

    pub open spec fn spec_fetch_admits(promised: Option<Ballot>, b: Ballot, ctx: Ctx) -> bool {
        spec_authorized(ctx, b) && spec_promised_matches(promised, b)
    }

}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_same_ballot(left, right)))]
fn same_ballot(left: Ballot, right: Ballot) -> bool {
    left.epoch == right.epoch
        && same_identity(&left.identity, &right.identity)
        && left.proposal == right.proposal
        && matches!(
            (left.tenure, right.tenure),
            (Tenure::Writer, Tenure::Writer) | (Tenure::Custody, Tenure::Custody)
        )
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    spec_authorized(ctx, b)
)))]
pub fn authorized(ctx: Ctx, b: Ballot) -> bool {
    same_identity(&b.identity, &ctx.identity) && role_allows(ctx.class, b.tenure)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_promised_matches(promised, b)))]
fn promised_matches(promised: Option<Ballot>, b: Ballot) -> bool {
    match promised {
        Some(p) => same_ballot(p, b),
        None => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    spec_fence_admits(promised, b)
)))]
fn fence_admits(promised: Option<Ballot>, b: Ballot) -> bool {
    match promised {
        None => true,
        Some(p) => p.epoch < b.epoch || same_ballot(p, b),
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    spec_writer_guard(spec_guard_duration(guard), idle_ms)
)))]
fn writer_guard_admits(guard: Guard, idle_ms: u64) -> bool {
    match guard {
        Guard::None => true,
        Guard::Quiet { ms } => idle_ms >= ms,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_guard_admits(promised, b, spec_guard_duration(guard), idle_ms, quiet_ms)))]
pub fn guard_admits(
    promised: Option<Ballot>,
    b: Ballot,
    guard: Guard,
    idle_ms: u64,
    quiet_ms: u64,
) -> bool {
    matches!(promised, None)
        || promised_matches(promised, b)
        || (matches!(b.tenure, Tenure::Writer) && writer_guard_admits(guard, idle_ms))
        || idle_ms >= quiet_ms
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (!custody || !sealed || reconfigure)))]
fn tenure_admits(custody: bool, sealed: bool, reconfigure: bool) -> bool {
    !custody || !sealed || reconfigure
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    spec_authorized(ctx, b) && spec_fence_admits(promised, b) && !member
)))]
pub fn discard_admits(b: Ballot, promised: Option<Ballot>, member: bool, ctx: Ctx) -> bool {
    authorized(ctx, b) && fence_admits(promised, b) && !member
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    ctx.class != IdentityClass::Client && match b {
        Some(b) => spec_promised_matches(promised, b) && b.identity@ == ctx.identity@,
        None => false,
    }
)))]
fn observe_activity(b: Option<Ballot>, promised: Option<Ballot>, ctx: Ctx) -> bool {
    match b {
        Some(b) => {
            !matches!(ctx.class, IdentityClass::Client)
                && promised_matches(promised, b)
                && same_identity(&b.identity, &ctx.identity)
        }
        None => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    class == IdentityClass::Writer || class == IdentityClass::Repairer
)))]
fn join_role_allows(class: IdentityClass) -> bool {
    matches!(class, IdentityClass::Writer | IdentityClass::Repairer)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (role == JoinRole::Learn || member)))]
fn absent_join_admits(role: JoinRole, member: bool) -> bool {
    matches!(role, JoinRole::Learn) || member
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (tenure == Tenure::Writer)))]
fn trim_tenure_allows(tenure: Tenure) -> bool {
    matches!(tenure, Tenure::Writer)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (start <= stable && (installed || end >= stable))))]
fn accepts_span(start: u64, end: u64, stable: u64, installed: bool) -> bool {
    start <= stable && (installed || end >= stable)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires cut <= len, start <= end,
    ensures match out {
        Some((keep, overlap, next_len)) =>
            cut <= keep <= len && keep <= next_len && start <= keep && overlap <= end - start &&
            (installed ==> keep == len) && (!installed ==> keep == cut && end >= cut) &&
            overlap as int == (if keep - start < end - start { keep as int - start } else { end as int - start }) &&
            next_len as int == keep as int + (end as int - start as int - overlap as int),
        None => if installed { len < start } else { cut < start || end < cut },
    },
))]
pub(super) fn accept_plan(
    installed: bool,
    len: u64,
    cut: u64,
    start: u64,
    end: u64,
) -> Option<(u64, u64, u64)> {
    let keep = if installed { len } else { cut };
    if !accepts_span(start, end, keep, installed) {
        return None;
    }
    Some((keep, (keep - start).min(end - start), keep.max(end)))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (!adds_record || !below_reserve)))]
fn reserve_admits(adds_record: bool, below_reserve: bool) -> bool {
    !adds_record || !below_reserve
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == if old >= requested { old } else { requested }))]
pub(super) fn accepted_floor(old: u64, requested: u64) -> u64 {
    if old >= requested { old } else { requested }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if departed { KReply::<P>::Departed } else { KReply::<P>::Gone }
))]
fn non_live_reply<P>(departed: bool) -> KReply<P> {
    if departed {
        KReply::Departed
    } else {
        KReply::Gone
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.is_none() == spec_fetch_admits(promised, b, ctx),
    out == (
    if !spec_authorized(ctx, b) { Some(KReply::<P>::Unauthorized) }
    else if !spec_promised_matches(promised, b) { Some(KReply::<P>::Fenced { promised }) }
    else { None }
    ),
))]
fn ballot_refusal<P>(promised: Option<Ballot>, b: Ballot, ctx: Ctx) -> Option<KReply<P>> {
    if !authorized(ctx, b) {
        Some(KReply::Unauthorized)
    } else if !promised_matches(promised, b) {
        Some(KReply::Fenced { promised })
    } else {
        None
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.is_none() == spec_promise_admits(promised, b, spec_guard_duration(guard), ctx, quiet_ms),
    out == (
    if !spec_authorized(ctx, b) { Some(KReply::<P>::Unauthorized) }
    else if !spec_fence_admits(promised, b) { Some(KReply::<P>::Fenced { promised }) }
    else if !spec_guard_admits(promised, b, spec_guard_duration(guard), ctx.idle_ms, quiet_ms) {
        if b.tenure == Tenure::Writer { Some(KReply::<P>::Busy) } else { Some(KReply::<P>::Active { quiet_ms }) }
    }
    else { None }
    ),
))]
fn promise_refusal<P>(
    promised: Option<Ballot>,
    b: Ballot,
    guard: Guard,
    ctx: Ctx,
    quiet_ms: u64,
) -> Option<KReply<P>> {
    if !authorized(ctx, b) {
        Some(KReply::Unauthorized)
    } else if !fence_admits(promised, b) {
        Some(KReply::Fenced { promised })
    } else if !guard_admits(promised, b, guard, ctx.idle_ms, quiet_ms) {
        Some(match b.tenure {
            Tenure::Writer => KReply::Busy,
            Tenure::Custody => KReply::Active { quiet_ms },
        })
    } else {
        None
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires old <= len,
    ensures
        old <= out <= len,
        out == if old >= requested { old } else if requested <= len { requested } else { len },
))]
pub(super) fn accepted_cut(old: u64, requested: u64, len: u64) -> u64 {
    let bounded = if requested <= len { requested } else { len };
    if old >= bounded { old } else { bounded }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out as int == if len as int <= from as int + max as int { len as int } else { from as int + max as int }
))]
fn fetch_end(from: u64, max: u64, len: u64) -> u64 {
    from.saturating_add(max).min(len)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    through <= head && synced && tenure == Tenure::Writer
)))]
fn trim_admits(through: u64, head: u64, synced: bool, tenure: Tenure) -> bool {
    through <= head && synced && trim_tenure_allows(tenure)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (through.0 <= head.0 && through.0 < u64::MAX &&
            spec_promised_matches(synced, b) && b.tenure == Tenure::Writer),
        out.is_some() ==> old.0 <= out.unwrap().0 &&
            out.unwrap().0 == if old.0 > through.0 { old.0 as int } else { through.0 as int + 1 },
        out.is_some() && old.0 as int <= head.0 as int + 1
            ==> out.unwrap().0 as int <= head.0 as int + 1,
))]
fn trimmed_floor(
    old: Lsn,
    through: Lsn,
    head: Lsn,
    synced: Option<Ballot>,
    b: Ballot,
) -> Option<Lsn> {
    if !trim_admits(through.0, head.0, promised_matches(synced, b), b.tenure) {
        return None;
    }
    let next = through.0.checked_add(1)?;
    Some(Lsn(accepted_floor(old.0, next)))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (requested.0 > 0 && floor.0 > 0 && floor.0 as int <= head.0 as int + 1 &&
        (!installed || tenure == Tenure::Writer || floor.0 <= old.0)),
))]
fn accept_floor_admits(
    requested: Lsn,
    floor: Lsn,
    old: Lsn,
    head: Lsn,
    installed: bool,
    tenure: Tenure,
) -> bool {
    requested.0 > 0
        && floor.0 > 0
        && floor.0 - 1 <= head.0
        && (!installed || trim_tenure_allows(tenure) || floor.0 <= old.0)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (sealed || old.is_none()),
        out.is_some() ==> out.unwrap() == if sealed { Some(b) } else { None },
))]
fn accepted_vote(old: Option<Ballot>, b: Ballot, sealed: bool) -> Option<Option<Ballot>> {
    if sealed {
        Some(Some(b))
    } else if old.is_some() {
        None
    } else {
        Some(None)
    }
}

mod rules {
    use super::*;

    /// Facts obtained by reading a prefix in the caller's log representation.
    pub(super) struct PrefixView {
        pub(super) head: Lsn,
        pub(super) ended: bool,
        pub(super) retained_bytes: u64,
        pub(super) ensemble: Vec<(Member, Zone)>,
    }

    /// The validated suffix of an Accept. The view reader checks overlap, link
    /// interpretation, record representation and byte lengths while it has access
    /// to the original payload representation.
    pub(super) struct SuffixView {
        pub(super) cut_head: Lsn,
        pub(super) sealed: bool,
        pub(super) adds_record: bool,
        pub(super) oversized: bool,
        pub(super) retained_bytes: u128,
    }

    #[cfg(not(verus_keep_ghost))]
    pub(super) trait StepLog<P>: Sized {
        fn len(&self) -> u64;
        fn genesis_valid(&self, genesis: &Genesis) -> bool;
        fn committed_end(&self, cut: u64) -> Option<Lsn>;
        fn prefix(&self, state: &Sigma, end: u64, floor: Lsn) -> Option<PrefixView>;
        fn entries(&self, from: u64, end: u64) -> Option<Vec<Entry<Record<P>>>>;
        fn links(&self, cut: u64, after_link: LinkIndex) -> Option<DepartedChain>;
        fn check_suffix(
            &self,
            state: &Sigma,
            b: Ballot,
            start: u64,
            stable: u64,
            overlap: u64,
            entries: &[Entry<Record<P>>],
            cut: u64,
            requested_floor: Lsn,
            floor: Lsn,
        ) -> Result<SuffixView, KReply<P>>;
    }

    #[cfg(verus_keep_ghost)]
    verus! {
        pub(super) trait StepLog<P>: Sized {
            spec fn history(&self) -> Seq<Entry<Record<P>>>;
            spec fn valid_genesis(&self, genesis: Genesis) -> bool;
            spec fn valid_link(&self, genesis: Genesis, prior: Seq<Entry<Record<P>>>, link: Link) -> bool;
            spec fn end_at(&self, cut: u64) -> Option<Lsn>;
            spec fn prefix_at(&self, state: Sigma, end: u64, floor: Lsn) -> Option<PrefixView>;
            spec fn links_after(&self, cut: u64, after_link: LinkIndex) -> Option<DepartedChain>;
            spec fn suffix_at(&self, state: Sigma, b: Ballot, start: u64, stable: u64, overlap: u64,
                entries: Seq<Entry<Record<P>>>, cut: u64, requested_floor: Lsn, floor: Lsn)
                -> Result<SuffixView, KReply<P>>;

            fn len(&self) -> (out: u64)
                ensures out == self.history().len();
            fn genesis_valid(&self, genesis: &Genesis) -> (out: bool)
                ensures out == self.valid_genesis(*genesis);
            fn committed_end(&self, cut: u64) -> (out: Option<Lsn>)
                ensures out == self.end_at(cut);
            fn prefix(&self, state: &Sigma, end: u64, floor: Lsn) -> (out: Option<PrefixView>)
                ensures out == self.prefix_at(*state, end, floor);
            fn entries(&self, from: u64, end: u64) -> (out: Option<Vec<Entry<Record<P>>>>)
                requires end <= self.history().len(),
                ensures out.is_some() ==> out.unwrap()@ ==
                    if from >= end { Seq::empty() } else { self.history().subrange(from as int, end as int) };
            fn links(&self, cut: u64, after_link: LinkIndex) -> (out: Option<DepartedChain>)
                ensures out == self.links_after(cut, after_link);
            fn check_suffix(
                &self, state: &Sigma, b: Ballot, start: u64, stable: u64, overlap: u64,
                entries: &[Entry<Record<P>>], cut: u64, requested_floor: Lsn, floor: Lsn,
            ) -> (out: Result<SuffixView, KReply<P>>)
                requires overlap <= entries@.len(),
                ensures
                    out == self.suffix_at(*state, b, start, stable, overlap, entries@, cut, requested_floor, floor),
                    out matches Ok(suffix) ==> suffix.adds_record ==
                        (exists|i: int| overlap <= i < entries@.len() && (#[trigger] entries@[i]) is Record),
                    out is Ok ==> suffix_rules(self.history(), b, stable, entries@.skip(overlap as int), requested_floor,
                        |before: Seq<Entry<Record<P>>>, link: Link| self.valid_link(state.genesis, before, link)),
                    out matches Err(reply) ==> reply is Conflict || reply is InvalidLink || reply is Ended || reply is Trimmed;
        }
    }

    #[cfg(verus_keep_ghost)]
    verus! {
        spec fn spec_member(ctx: Ctx, ensemble: Seq<(Member, Zone)>) -> bool {
            exists|i: int| 0 <= i < ensemble.len()
                && (#[trigger] ensemble[i]).0.keeper.0 == ctx.keeper.0
                && ensemble[i].0.key@ == ctx.key@
        }

        spec fn spec_unchanged<P>(reply: KReply<P>) -> Step<P> {
            (Delta::None, reply, false)
        }

        spec fn spec_join<P, L: StepLog<P>>(life: Life, log: &L, genesis: Genesis, role: JoinRole, ctx: Ctx) -> Step<P> {
            if ctx.class == IdentityClass::Client { spec_unchanged(KReply::Unauthorized) }
            else {
                match life {
                    Life::Gone => spec_unchanged(KReply::Gone),
                    Life::Departed(chain) => match spec_departed_end(chain.links@, chain.committed_links.0 as int) {
                        Some(size) => spec_unchanged(KReply::Ended { size }),
                        None => spec_unchanged(KReply::Departed),
                    },
                    Life::Live(state) => {
                        match log.end_at(state.cut) {
                            Some(size) if role == JoinRole::Create => spec_unchanged(KReply::Ended { size }),
                            _ => spec_unchanged(KReply::Joined),
                        }
                    },
                    Life::Absent => {
                        if role == JoinRole::Create && !spec_member(ctx, genesis.members@) {
                            spec_unchanged(KReply::NotMember)
                        } else if !log.valid_genesis(genesis) {
                            spec_unchanged(KReply::InvalidLink)
                        } else {
                            (Delta::Join(Sigma { genesis, promised: None, synced: None, cut: 0, floor: Lsn(1) }),
                             KReply::Joined, false)
                        }
                    },
                }
            }
        }

        spec fn has_end<P>(log: Seq<Entry<Record<P>>>) -> bool {
            exists|i: int| 0 <= i < log.len() && match (#[trigger] log[i]) {
                Entry::Link(link) => link.kind is End,
                _ => false,
            }
        }

        spec fn has_seal<P>(log: Seq<Entry<Record<P>>>, b: Ballot) -> bool {
            exists|i: int| 0 <= i < log.len() && match (#[trigger] log[i]) {
                Entry::Link(link) => link.epoch == b.epoch && match link.kind {
                    LinkKind::Seal { proposal, tenure } => proposal == b.proposal && tenure == b.tenure,
                    _ => false,
                },
                _ => false,
            }
        }

        // KK6, KK8, KK20. The view reader establishes interpretation and storage
        // facts for each entry, in the order in which the delta installs them.
        pub(super) closed spec fn suffix_rules<P>(
            history: Seq<Entry<Record<P>>>, b: Ballot, stable: u64, suffix: Seq<Entry<Record<P>>>, floor: Lsn,
            valid_link: spec_fn(Seq<Entry<Record<P>>>, Link) -> bool,
        ) -> bool {
            forall|i: int| 0 <= i < suffix.len() ==> {
                let before = history.take(stable as int) + suffix.take(i);
                match (#[trigger] suffix[i]) {
                    Entry::Record(record) =>
                        !has_end(before)
                        && (b.tenure == Tenure::Custody ==> !has_seal(before, b))
                        && (before.filter(|entry: Entry<Record<P>>| entry is Record).len() + 1 < floor.0
                            ==> record is Leaf),
                    Entry::Link(link) => valid_link(before, link)
                        && link.epoch <= b.epoch
                        && (b.tenure == Tenure::Custody && has_seal(before, b) ==> link.kind is Reconfigure),
                }
            }
        }

        // KK4, KK5, KK6, KK8, KK11, KK15, KK19 and KK20. A delta retains the exact
        // prefix selected by start, so it cannot change anything below the old cut.
        spec fn spec_accept_step<P, L: StepLog<P>>(
            state: Sigma, log: &L, b: Ballot, start: u64, supplied: Seq<Entry<Record<P>>>,
            requested_cut: u64, requested_floor: Lsn, below_reserve: bool, out: Step<P>,
        ) -> bool {
            match out.0 {
                Delta::Accept { start: keep, entries, synced, cut, floor } => {
                    let installed = spec_promised_matches(state.synced, b);
                    let overlap = supplied.len() - entries@.len();
                    let next_len = keep as int + entries@.len();
                    let checked = log.suffix_at(state, b, start, keep, overlap as u64, supplied, cut, requested_floor, floor);
                    state.cut <= keep <= log.history().len() && start <= keep
                        && state.cut <= cut <= next_len
                        && cut as int == (if requested_cut <= state.cut { state.cut as int }
                                         else if requested_cut <= next_len { requested_cut as int }
                                         else { next_len })
                        && (installed ==> keep == log.history().len())
                        && entries@.len() <= supplied.len()
                        && entries@ == supplied.skip(overlap)
                        && suffix_rules(log.history(), b, keep, entries@, requested_floor,
                            |before: Seq<Entry<Record<P>>>, link: Link| log.valid_link(state.genesis, before, link))
                        && floor.0 == (if state.floor.0 >= requested_floor.0 { state.floor.0 } else { requested_floor.0 })
                        && 0 < requested_floor.0 && 0 < floor.0
                        && (installed && b.tenure == Tenure::Custody ==> floor.0 == state.floor.0)
                        && (checked matches Ok(suffix) && floor.0 as int <= suffix.cut_head.0 as int + 1
                            && (suffix.sealed ==> synced == Some(b))
                            && (!suffix.sealed ==> synced.is_none() && state.synced.is_none())
                            && (suffix.adds_record ==> !below_reserve && !suffix.oversized &&
                                suffix.retained_bytes <= state.genesis.params.quota_bytes))
                        && (out.1 matches KReply::Accepted { len } && len == next_len)
                        && out.2 == (entries@.len() != 0)
                },
                Delta::None => !out.2 && (out.1 is Conflict || out.1 is InvalidLink || out.1 is Ended || out.1 is Trimmed
                    || (out.1 is Busy && exists|i: int| 0 <= i < supplied.len() && (#[trigger] supplied[i]) is Record)),
                _ => false,
            }
        }

        spec fn spec_observe_confirmation(ctx: Ctx, promised: Option<Ballot>, b: Option<Ballot>) -> bool {
            match b {
                Some(ballot) => ctx.class != IdentityClass::Client && spec_promised_matches(promised, ballot)
                    && ballot.identity@ == ctx.identity@,
                None => false,
            }
        }

        spec fn spec_ballot_refusal<P>(state: Sigma, b: Ballot, ctx: Ctx) -> Step<P> {
            if !spec_authorized(ctx, b) { spec_unchanged(KReply::Unauthorized) }
            else { spec_unchanged(KReply::Fenced { promised: state.promised }) }
        }

        // KK1, KK2, KK11, KK12, KK13. Guard evaluation can only replace an admitted
        // unguarded Promise with an unchanged refusal.
        spec fn spec_promise<P>(state: Sigma, b: Ballot, guard: Guard, ctx: Ctx, len: u64) -> Step<P> {
            if !spec_authorized(ctx, b) { spec_unchanged(KReply::Unauthorized) }
            else if !spec_fence_admits(state.promised, b) { spec_unchanged(KReply::Fenced { promised: state.promised }) }
            else if !spec_guard_admits(state.promised, b, spec_guard_duration(guard), ctx.idle_ms, state.genesis.params.quiet_ms) {
                if b.tenure == Tenure::Writer { spec_unchanged(KReply::Busy) }
                else { spec_unchanged(KReply::Active { quiet_ms: state.genesis.params.quiet_ms }) }
            } else {
                (Delta::Promise(b), KReply::Promised { synced: state.synced, len, cut: state.cut, floor: state.floor }, true)
            }
        }

        spec fn spec_live_step<P, L: StepLog<P>>(state: Sigma, log: &L, req: KRequest<P>, ctx: Ctx, out: Step<P>) -> bool {
            match req {
                KRequest::Join { genesis, role } => out == spec_join(Life::Live(state), log, genesis, role, ctx),
                KRequest::Promise { b, guard } => {
                    out == spec_promise(state, b, guard, ctx, log.history().len() as u64)
                        && (out.0 is Promise && state.promised.is_some() ==> state.promised.unwrap().epoch <= b.epoch)
                        && (out.0 is Promise && state.promised.is_some() && state.promised.unwrap().epoch == b.epoch
                            ==> spec_same_ballot(state.promised.unwrap(), b))
                },
                KRequest::Accept { b, start, entries, cut, floor } => {
                    if spec_fetch_admits(state.promised, b, ctx) {
                        spec_accept_step(state, log, b, start, entries@, cut, floor, ctx.below_reserve, out)
                    } else { out == spec_ballot_refusal(state, b, ctx) }
                },
                // KK9. An inconsistent physical view can fail closed with InvalidLink.
                KRequest::Fetch { b, from, max } => {
                    if !spec_fetch_admits(state.promised, b, ctx) { out == spec_ballot_refusal(state, b, ctx) }
                    else {
                        let end = if log.history().len() <= from as int + max as int {
                            log.history().len() as int
                        } else { from as int + max as int };
                        out.0 is None && !out.2 && match out.1 {
                            KReply::Entries { from: actual, entries } => actual == from && entries@ ==
                                if from >= end { Seq::empty() } else { log.history().subrange(from as int, end) },
                            KReply::InvalidLink => true,
                            _ => false,
                        }
                    }
                },
                // KK8, KK10, KK17, KK19.
                KRequest::Trim { b, through } => {
                    if b.tenure != Tenure::Writer { out == spec_unchanged(KReply::Unauthorized) }
                    else if !spec_fetch_admits(state.promised, b, ctx) { out == spec_ballot_refusal(state, b, ctx) }
                    else {
                        match log.prefix_at(state, state.cut, state.floor) {
                            None => out == spec_unchanged(KReply::InvalidLink),
                            Some(view) => {
                                if !spec_promised_matches(state.synced, b) || through.0 > view.head.0 || through.0 == u64::MAX {
                                    out == spec_unchanged(KReply::Conflict { cut: state.cut })
                                } else {
                                    match out.0 {
                                        Delta::Trim { floor } => out.1 == (KReply::Trimmed { floor }) && !out.2
                                            && floor.0 as int == (if through.0 >= state.floor.0 { through.0 as int + 1 } else { state.floor.0 as int })
                                            && (state.floor.0 as int <= view.head.0 as int + 1 ==> floor.0 as int <= view.head.0 as int + 1),
                                        _ => false,
                                    }
                                }
                            },
                        }
                    }
                },
                KRequest::Observe { b, after_link } => {
                    match (log.prefix_at(state, state.cut, state.floor), log.links_after(state.cut, after_link)) {
                        (Some(view), Some(chain)) => out == (Delta::None, KReply::Observed {
                            len: log.history().len() as u64, cut: state.cut, floor: state.floor,
                            promised: state.promised, synced: state.synced, ended: view.ended,
                            retained_bytes: view.retained_bytes, idle_ms: ctx.idle_ms, links: chain.links,
                        }, spec_observe_confirmation(ctx, state.promised, b)),
                        _ => out == spec_unchanged(KReply::InvalidLink),
                    }
                },
                // KK17, KK18, KK19.
                KRequest::Discard { b } => {
                    if !spec_authorized(ctx, b) || !spec_fence_admits(state.promised, b) {
                        out == spec_ballot_refusal(state, b, ctx)
                    } else {
                        match (log.prefix_at(state, log.history().len() as u64, state.floor), log.links_after(state.cut, LinkIndex(0))) {
                            (Some(view), Some(chain)) if !spec_member(ctx, view.ensemble@) =>
                                out == (Delta::Depart { promised: b, chain }, KReply::Departed, false),
                            _ => out == spec_unchanged(KReply::InvalidLink),
                        }
                    }
                },
            }
        }

        pub open spec fn spec_step<R>(join: bool, live: bool, departed: bool,
            on_join: R, on_live: R, on_departed: R, on_gone: R) -> R
        {
            if join { on_join } else if live { on_live } else if departed { on_departed } else { on_gone }
        }

        pub(super) closed spec fn spec_keeper_step<P, L: StepLog<P>>(life: Life, log: &L, req: KRequest<P>, ctx: Ctx, out: Step<P>) -> bool {
            let join = match req {
                KRequest::Join { genesis, role } => out == spec_join(life, log, genesis, role, ctx),
                _ => false,
            };
            let live = match life {
                Life::Live(state) => spec_live_step(state, log, req, ctx, out),
                _ => false,
            };
            // KK7 and KK16. Join has precedence over all life-state refusals.
            spec_step(req is Join, life is Live, life is Departed, join, live,
                out == spec_unchanged(KReply::Departed), out == spec_unchanged(KReply::Gone))
        }
    }

    #[cfg(verus_keep_ghost)]
    verus! {
        spec fn spec_departed_end(links: Seq<Link>, limit: int) -> Option<Lsn>
            decreases links.len(),
        {
            if limit <= 0 || links.len() == 0 { None }
            else if links[0].kind is End { Some(links[0].at) }
            else { spec_departed_end(links.drop_first(), limit - 1) }
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        out == spec_departed_end(chain.links@, chain.committed_links.0 as int),
    ))]
    fn departed_end(chain: &DepartedChain) -> Option<Lsn> {
        let mut i = 0;
        #[cfg(verus_keep_ghost)]
        proof! { assert(chain.links@.skip(0) =~= chain.links@); }
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant
                i <= chain.links.len(),
                spec_departed_end(chain.links@, chain.committed_links.0 as int) ==
                    spec_departed_end(chain.links@.skip(i as int), chain.committed_links.0 as int - i as int),
            decreases chain.links.len() - i,
        ))]
        while i < chain.links.len() && (i as u64) < chain.committed_links.0 {
            #[cfg(verus_keep_ghost)]
            proof! {
                let rest = chain.links@.skip(i as int);
                assert(rest[0] == chain.links@[i as int]);
                assert(rest.drop_first() =~= chain.links@.skip(i as int + 1));
            }
            let link = &chain.links[i];
            if matches!(link.kind, LinkKind::End) {
                return Some(link.at);
            }
            i += 1;
        }
        None
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        requires count <= entries@.len(),
        ensures out@ == entries@.skip(count as int),
    ))]
    fn drop_overlap<T>(mut entries: Vec<T>, count: u64) -> Vec<T> {
        if count == 0 {
            #[cfg(verus_keep_ghost)]
            proof! { assert(entries@.skip(0) =~= entries@); }
            entries
        } else {
            #[cfg(verus_keep_ghost)]
            let len = entries.len();
            #[cfg(verus_keep_ghost)]
            proof_decl! { let ghost original = entries@; }
            #[cfg(verus_keep_ghost)]
            proof! { assert(count <= len); }
            let suffix = entries.split_off(count as usize);
            #[cfg(verus_keep_ghost)]
            proof! { assert(suffix@ =~= original.skip(count as int)); }
            suffix
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures
            out == spec_promise(*state, b, guard, ctx, len),
            out.2 == spec_promise_admits(state.promised, b, spec_guard_duration(guard), ctx, state.genesis.params.quiet_ms),
            out.2 ==> out.0 == Delta::<P>::Promise(b) && out.1 == (KReply::<P>::Promised {
                synced: state.synced, len, cut: state.cut, floor: state.floor,
            }),
            !out.2 ==> out.0 == Delta::<P>::None,
            out.2 && state.promised.is_some() ==> state.promised.unwrap().epoch <= b.epoch,
            out.2 && state.promised.is_some() && state.promised.unwrap().epoch == b.epoch
                ==> spec_same_ballot(state.promised.unwrap(), b),
    ))]
    fn promise_effect<P>(state: &Sigma, b: Ballot, guard: Guard, ctx: Ctx, len: u64) -> Step<P> {
        if let Some(reply) =
            promise_refusal(state.promised, b, guard, ctx, state.genesis.params.quiet_ms)
        {
            return unchanged(reply);
        }
        (
            Delta::Promise(b),
            KReply::Promised {
                synced: state.synced,
                len,
                cut: state.cut,
                floor: state.floor,
            },
            true,
        )
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures spec_keeper_step(*life, log, req, ctx, out)))]
    pub(super) fn step<P>(
        life: &Life,
        log: &impl StepLog<P>,
        req: KRequest<P>,
        ctx: Ctx,
    ) -> Step<P> {
        let req = match req {
            KRequest::Join { genesis, role } => return join_case(life, log, genesis, role, ctx),
            other => other,
        };
        let Life::Live(state) = life else {
            return unchanged(non_live_reply(matches!(life, Life::Departed(_))));
        };

        match req {
            KRequest::Join { genesis, role } => join_case(life, log, genesis, role, ctx),
            KRequest::Promise { b, guard } => promise_effect(state, b, guard, ctx, log.len()),
            KRequest::Accept {
                b,
                start,
                entries,
                cut,
                floor,
            } => {
                if let Some(reply) = ballot_refusal(state.promised, b, ctx) {
                    return unchanged(reply);
                }
                accept(state, log, b, start, entries, cut, floor, ctx.below_reserve)
            }
            KRequest::Fetch { b, from, max } => {
                if let Some(reply) = ballot_refusal(state.promised, b, ctx) {
                    return unchanged(reply);
                }
                let end = fetch_end(from, max, log.len());
                let Some(entries) = log.entries(from, end) else {
                    return unchanged(KReply::InvalidLink);
                };
                unchanged(KReply::Entries { from, entries })
            }
            KRequest::Trim { b, through } => {
                if !trim_tenure_allows(b.tenure) {
                    return unchanged(KReply::Unauthorized);
                }
                if let Some(reply) = ballot_refusal(state.promised, b, ctx) {
                    return unchanged(reply);
                }
                let Some(committed) = log.prefix(state, state.cut, state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                let Some(floor) =
                    trimmed_floor(state.floor, through, committed.head, state.synced, b)
                else {
                    return unchanged(KReply::Conflict { cut: state.cut });
                };
                (Delta::Trim { floor }, KReply::Trimmed { floor }, false)
            }
            KRequest::Observe { b, after_link } => {
                let Some(committed) = log.prefix(state, state.cut, state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                let Some(links) = log.links(state.cut, after_link) else {
                    return unchanged(KReply::InvalidLink);
                };
                (
                    Delta::None,
                    KReply::Observed {
                        len: log.len(),
                        cut: state.cut,
                        floor: state.floor,
                        promised: state.promised,
                        synced: state.synced,
                        ended: committed.ended,
                        retained_bytes: committed.retained_bytes,
                        idle_ms: ctx.idle_ms,
                        links: links.links,
                    },
                    observe_activity(b, state.promised, ctx),
                )
            }
            KRequest::Discard { b } => {
                if !authorized(ctx, b) {
                    return unchanged(KReply::Unauthorized);
                }
                if !fence_admits(state.promised, b) {
                    return unchanged(KReply::Fenced {
                        promised: state.promised,
                    });
                }
                let Some(accepted) = log.prefix(state, log.len(), state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                if !discard_admits(
                    b,
                    state.promised,
                    names(&accepted.ensemble, ctx.member()),
                    ctx,
                ) {
                    return unchanged(KReply::InvalidLink);
                }
                let Some(chain) = log.links(state.cut, LinkIndex(0)) else {
                    return unchanged(KReply::InvalidLink);
                };
                (
                    Delta::Depart { promised: b, chain },
                    KReply::Departed,
                    false,
                )
            }
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_join(*life, log, genesis, role, ctx)))]
    fn join_case<P>(
        life: &Life,
        log: &impl StepLog<P>,
        genesis: Genesis,
        role: JoinRole,
        ctx: Ctx,
    ) -> Step<P> {
        if !join_role_allows(ctx.class) {
            return unchanged(KReply::Unauthorized);
        }
        match life {
            Life::Gone => unchanged(KReply::Gone),
            Life::Departed(chain) => unchanged(match departed_end(chain) {
                Some(size) => KReply::Ended { size },
                None => KReply::Departed,
            }),
            Life::Live(state) => {
                if matches!(role, JoinRole::Create) {
                    if let Some(end) = log.committed_end(state.cut) {
                        return unchanged(KReply::Ended { size: end });
                    }
                }
                unchanged(KReply::Joined)
            }
            Life::Absent => {
                if !absent_join_admits(role, names(&genesis.members, ctx.member())) {
                    return unchanged(KReply::NotMember);
                }
                if !log.genesis_valid(&genesis) {
                    return unchanged(KReply::InvalidLink);
                }
                (
                    Delta::Join(Sigma {
                        genesis,
                        promised: None,
                        synced: None,
                        cut: 0,
                        floor: Lsn(1),
                    }),
                    KReply::Joined,
                    false,
                )
            }
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        spec_accept_step(*state, log, b, start, entries@, requested_cut, requested_floor, below_reserve, out),
    ))]
    fn accept<P>(
        state: &Sigma,
        log: &impl StepLog<P>,
        b: Ballot,
        start: u64,
        entries: Vec<Entry<Record<P>>>,
        requested_cut: u64,
        requested_floor: Lsn,
        below_reserve: bool,
    ) -> Step<P> {
        if state.cut > log.len() {
            return unchanged(KReply::InvalidLink);
        }
        let installed = promised_matches(state.synced, b);

        let Some(end) = start.checked_add(entries.len() as u64) else {
            return unchanged(KReply::Conflict { cut: state.cut });
        };
        let Some((stable, overlap_len, new_len)) =
            accept_plan(installed, log.len(), state.cut, start, end)
        else {
            return unchanged(KReply::Conflict { cut: state.cut });
        };
        let floor = Lsn(accepted_floor(state.floor.0, requested_floor.0));
        let cut = accepted_cut(state.cut, requested_cut, new_len);
        let suffix = match log.check_suffix(
            state,
            b,
            start,
            stable,
            overlap_len,
            &entries,
            cut,
            requested_floor,
            floor,
        ) {
            Ok(suffix) => suffix,
            Err(reply) => return unchanged(reply),
        };
        // A learner can import the chosen floor before it installs the ballot.
        // Only an installed Writer can advance the floor on its own ballot.
        if !accept_floor_admits(
            requested_floor,
            floor,
            state.floor,
            suffix.cut_head,
            installed,
            b.tenure,
        ) {
            return unchanged(KReply::InvalidLink);
        }
        let Some(synced) = accepted_vote(state.synced, b, suffix.sealed) else {
            return unchanged(KReply::Conflict { cut: state.cut });
        };
        if !reserve_admits(suffix.adds_record, below_reserve)
            || (suffix.adds_record
                && (suffix.oversized
                    || suffix.retained_bytes > state.genesis.params.quota_bytes as u128))
        {
            return unchanged(KReply::Busy);
        }
        let entries = drop_overlap(entries, overlap_len);
        let activity = !entries.is_empty();
        (
            Delta::Accept {
                start: stable,
                entries,
                synced,
                cut,
                floor,
            },
            KReply::Accepted { len: new_len },
            activity,
        )
    }
}

#[cfg(not(verus_keep_ghost))]
mod transition {
    use super::rules::{PrefixView, StepLog, SuffixView};
    use super::*;
    use journal_history::kernel::authority::{Prefix, genesis_ok};

    pub enum LogEntry<'a, P> {
        Record(&'a Record<P>),
        Link(&'a Link),
    }

    /// Entries are contiguous at zero-based indices. Records at or above the
    /// keeper's floor have a body and can be compared byte by byte. Records
    /// below the keeper's floor are exposed as leaves.
    pub trait LogView {
        type Payload: AsRef<[u8]> + Clone;

        fn len(&self) -> u64;
        fn entry_at(&self, index: u64) -> Option<LogEntry<'_, Self::Payload>>;

        fn is_empty(&self) -> bool {
            self.len() == 0
        }

        fn same_payload(&self, index: u64, bytes: &[u8]) -> bool {
            matches!(self.entry_at(index), Some(LogEntry::Record(Record::Payload(p))) if same_bytes(p.as_ref(), bytes))
        }
    }

    impl<P: AsRef<[u8]> + Clone> LogView for [Entry<Record<P>>] {
        type Payload = P;

        fn len(&self) -> u64 {
            <[Entry<Record<P>>]>::len(self) as u64
        }

        fn entry_at(&self, index: u64) -> Option<LogEntry<'_, P>> {
            match self.get(usize::try_from(index).ok()?)? {
                Entry::Record(record) => Some(LogEntry::Record(record)),
                Entry::Link(link) => Some(LogEntry::Link(link)),
            }
        }
    }

    struct View<'a, L: ?Sized>(&'a L);

    impl<L: LogView + ?Sized> StepLog<L::Payload> for View<'_, L> {
        fn len(&self) -> u64 {
            self.0.len()
        }

        fn genesis_valid(&self, genesis: &Genesis) -> bool {
            genesis_ok(genesis)
        }

        fn committed_end(&self, cut: u64) -> Option<Lsn> {
            committed_end(self.0, cut)
        }

        fn prefix(&self, state: &Sigma, end: u64, floor: Lsn) -> Option<PrefixView> {
            let read = scan(state, self.0, end, floor)?;
            Some(PrefixView {
                head: read.prefix.head,
                ended: read.prefix.ended.is_some(),
                retained_bytes: u64::try_from(read.bytes).unwrap_or(u64::MAX),
                ensemble: read.prefix.ensemble,
            })
        }

        fn entries(&self, from: u64, end: u64) -> Option<Vec<Entry<Record<L::Payload>>>> {
            let mut entries = Vec::new();
            for i in from..end {
                entries.push(match self.0.entry_at(i)? {
                    LogEntry::Record(record) => Entry::Record(record.clone()),
                    LogEntry::Link(link) => Entry::Link(link.clone()),
                });
            }
            Some(entries)
        }

        fn links(&self, cut: u64, after_link: LinkIndex) -> Option<DepartedChain> {
            let mut chain = departing_chain(self.0, cut)?;
            if after_link.0 != 0 {
                let skip = usize::try_from(after_link.0).unwrap_or(usize::MAX);
                chain.links = chain.links.into_iter().skip(skip).collect();
            }
            Some(chain)
        }

        fn check_suffix(
            &self,
            state: &Sigma,
            b: Ballot,
            start: u64,
            stable: u64,
            overlap: u64,
            entries: &[Entry<Record<L::Payload>>],
            cut: u64,
            requested_floor: Lsn,
            floor: Lsn,
        ) -> Result<SuffixView, KReply<L::Payload>> {
            check_suffix(
                state,
                self.0,
                b,
                start,
                stable,
                overlap,
                entries,
                cut,
                requested_floor,
                floor,
            )
        }
    }

    fn own_seal(link: &Link, b: Ballot) -> bool {
        link.epoch == b.epoch
            && matches!(link.kind, LinkKind::Seal { proposal, tenure } if proposal == b.proposal && tenure == b.tenure)
    }

    pub fn step_from_view<L: LogView + ?Sized>(
        life: &Life,
        log: &L,
        req: KRequest<L::Payload>,
        ctx: Ctx,
    ) -> Step<L::Payload> {
        rules::step(life, &View(log), req, ctx)
    }

    fn committed_end(log: &(impl LogView + ?Sized), cut: u64) -> Option<Lsn> {
        (0..cut.min(log.len())).find_map(|i| match log.entry_at(i) {
            Some(LogEntry::Link(link)) if matches!(link.kind, LinkKind::End) => Some(link.at),
            _ => None,
        })
    }

    fn departing_chain(log: &(impl LogView + ?Sized), cut: u64) -> Option<DepartedChain> {
        let mut links = Vec::new();
        let mut committed_links = 0;
        for i in 0..log.len() {
            if let LogEntry::Link(link) = log.entry_at(i)? {
                links.push(link.clone());
                committed_links += u64::from(i < cut);
            }
        }
        Some(DepartedChain {
            links,
            committed_links: LinkIndex(committed_links),
        })
    }

    struct Scan {
        prefix: Prefix,
        bytes: u128,
    }

    fn scan(state: &Sigma, log: &(impl LogView + ?Sized), end: u64, floor: Lsn) -> Option<Scan> {
        if end > log.len() {
            return None;
        }
        let mut scan = Scan {
            prefix: Prefix::from_genesis(&state.genesis),
            bytes: 0,
        };
        for i in 0..end {
            match log.entry_at(i)? {
                LogEntry::Record(record) => {
                    if !scan.prefix.push_record() {
                        return None;
                    }
                    if scan.prefix.head >= floor {
                        match record {
                            Record::Payload(bytes) => scan.bytes += bytes.as_ref().len() as u128,
                            Record::Leaf(_) => return None,
                        }
                    }
                }
                LogEntry::Link(link) => {
                    if !scan.prefix.push_link(link) {
                        return None;
                    }
                }
            }
        }
        Some(scan)
    }

    fn check_suffix<L: LogView + ?Sized>(
        state: &Sigma,
        log: &L,
        b: Ballot,
        start: u64,
        stable: u64,
        overlap_len: u64,
        entries: &[Entry<Record<L::Payload>>],
        cut: u64,
        requested_floor: Lsn,
        floor: Lsn,
    ) -> Result<SuffixView, KReply<L::Payload>> {
        let Some(mut history) = scan(state, log, stable, floor) else {
            return Err(KReply::InvalidLink);
        };
        let Some(mut overlap) = scan(state, log, start, floor).map(|scan| scan.prefix.head) else {
            return Err(KReply::InvalidLink);
        };
        let overlap_len = overlap_len as usize;
        for (offset, entry) in entries[..overlap_len].iter().enumerate() {
            let i = start + offset as u64;
            match (entry, log.entry_at(i)) {
                (Entry::Link(next), Some(LogEntry::Link(old))) if next == old => {}
                (Entry::Record(record), Some(LogEntry::Record(old))) => {
                    overlap.0 += 1;
                    match record {
                        Record::Leaf(next) if overlap < requested_floor => {
                            if let Record::Leaf(old) = old {
                                if next != old {
                                    return Err(KReply::Conflict { cut: state.cut });
                                }
                            }
                        }
                        Record::Payload(next) if overlap >= requested_floor => {
                            if overlap < state.floor {
                                return Err(KReply::Trimmed { floor: state.floor });
                            }
                            if !log.same_payload(i, next.as_ref()) {
                                return Err(KReply::Conflict { cut: state.cut });
                            }
                        }
                        _ => return Err(KReply::InvalidLink),
                    }
                }
                _ => return Err(KReply::Conflict { cut: state.cut }),
            }
        }

        let mut cut_head = if cut < stable {
            let Some(committed) = scan(state, log, cut, floor) else {
                return Err(KReply::InvalidLink);
            };
            committed.prefix.head
        } else {
            history.prefix.head
        };
        let mut adds_record = false;
        let mut oversized = false;
        for (offset, entry) in entries[overlap_len..].iter().enumerate() {
            if !tenure_admits(
                b.tenure == Tenure::Custody,
                history.prefix.epoch == Some(b.epoch),
                matches!(
                    entry,
                    Entry::Link(Link {
                        kind: LinkKind::Reconfigure { .. },
                        ..
                    })
                ),
            ) {
                return Err(KReply::InvalidLink);
            }
            match entry {
                Entry::Record(record) => {
                    if !history.prefix.push_record() {
                        return Err(committed_end(log, state.cut)
                            .map_or(KReply::InvalidLink, |size| KReply::Ended { size }));
                    }
                    adds_record = true;
                    match record {
                        Record::Leaf(_) if history.prefix.head < requested_floor => {}
                        Record::Payload(payload) if history.prefix.head >= requested_floor => {
                            let bytes = payload.as_ref().len() as u64;
                            if history.prefix.head >= floor {
                                oversized |=
                                    bytes > u64::from(state.genesis.params.max_record_bytes);
                                history.bytes += u128::from(bytes);
                            }
                        }
                        _ => return Err(KReply::InvalidLink),
                    }
                }
                Entry::Link(link) => {
                    let wrong_seal = link.epoch == b.epoch
                        && matches!(link.kind, LinkKind::Seal { .. })
                        && !own_seal(link, b);
                    if link.epoch > b.epoch || wrong_seal || !history.prefix.push_link(link) {
                        return Err(KReply::InvalidLink);
                    }
                }
            }
            if stable + offset as u64 + 1 <= cut {
                cut_head = history.prefix.head;
            }
        }

        Ok(SuffixView {
            cut_head,
            sealed: history.prefix.epoch == Some(b.epoch),
            adds_record,
            oversized,
            retained_bytes: history.bytes,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::{step_from_view as step, *};
        use journal_history::{
            JournalId,
            kernel::{Params, QUIET_MIN_MS},
        };

        type TestEntry = Entry<Record<Vec<u8>>>;

        fn ctx(class: IdentityClass) -> Ctx {
            Ctx {
                identity: [2; 32],
                class,
                keeper: KeeperId(1),
                key: [1; 32],
                idle_ms: 0,
                below_reserve: false,
            }
        }

        fn genesis() -> Genesis {
            Genesis {
                journal: JournalId(1),
                creator: [2; 32],
                nonce: 3,
                roster_at: Lsn(0),
                params: Params {
                    n: 3,
                    quiet_ms: QUIET_MIN_MS,
                    quota_bytes: 5,
                    max_record_bytes: 4,
                    max_batch_bytes: 6,
                },
                members: (1u8..=3)
                    .map(|id| {
                        (
                            Member {
                                keeper: KeeperId(id as u128),
                                key: [id; 32],
                            },
                            id.to_string(),
                        )
                    })
                    .collect(),
            }
        }

        fn ballot(epoch: u64, tenure: Tenure) -> Ballot {
            Ballot {
                epoch,
                tenure,
                identity: [2; 32],
                proposal: 4,
            }
        }

        fn state(promised: Option<Ballot>, synced: Option<Ballot>, cut: u64) -> Life {
            Life::Live(Sigma {
                genesis: genesis(),
                promised,
                synced,
                cut,
                floor: Lsn(1),
            })
        }

        fn input(
            entries: &[TestEntry],
            b: Ballot,
            start: u64,
            cut: u64,
            floor: u64,
        ) -> KRequest<Vec<u8>> {
            KRequest::Accept {
                b,
                start,
                entries: entries.to_vec(),
                cut,
                floor: Lsn(floor),
            }
        }

        fn seal(b: Ballot, at: u64) -> TestEntry {
            Entry::Link(Link {
                epoch: b.epoch,
                at: Lsn(at),
                kind: LinkKind::Seal {
                    proposal: b.proposal,
                    tenure: b.tenure,
                },
            })
        }

        fn record(bytes: &[u8]) -> TestEntry {
            Entry::Record(Record::Payload(bytes.to_vec()))
        }

        #[test]
        fn promise_uses_identity_role_epoch_and_quiet_time() {
            let w = ballot(1, Tenure::Writer);
            let c = ballot(2, Tenure::Custody);
            let writer = ctx(IdentityClass::Writer);
            let repairer = ctx(IdentityClass::Repairer);
            let old = state(Some(w), None, 0);
            let log: &[TestEntry] = &[];
            let invoke = |life: &Life, b, ctx| {
                step(
                    life,
                    log,
                    KRequest::Promise {
                        b,
                        guard: Guard::None,
                    },
                    ctx,
                )
            };
            assert_eq!(invoke(&old, c, writer).1, KReply::Unauthorized);
            assert_eq!(
                invoke(&old, c, repairer).1,
                KReply::Active {
                    quiet_ms: QUIET_MIN_MS
                }
            );
            assert_eq!(
                invoke(&old, Ballot { proposal: 5, ..w }, writer).1,
                KReply::Fenced { promised: Some(w) }
            );
            assert_eq!(
                invoke(
                    &old,
                    Ballot {
                        identity: [1; 32],
                        ..w
                    },
                    writer
                )
                .1,
                KReply::Unauthorized
            );
            assert_eq!(
                invoke(
                    &old,
                    c,
                    Ctx {
                        idle_ms: QUIET_MIN_MS,
                        ..repairer
                    }
                )
                .0,
                Delta::Promise(c)
            );
            assert_eq!(
                invoke(&state(Some(c), None, 0), c, repairer).0,
                Delta::Promise(c)
            );
            assert_eq!(
                invoke(&state(None, None, 0), c, repairer).0,
                Delta::Promise(c)
            );
            assert_eq!(invoke(&Life::Gone, c, repairer).1, KReply::Gone);
        }

        #[test]
        fn a_guarded_writer_waits_and_an_identical_retry_is_unguarded() {
            let old = ballot(1, Tenure::Writer);
            let next = ballot(2, Tenure::Writer);
            let log: &[TestEntry] = &[];
            let writer = ctx(IdentityClass::Writer);
            let current = state(Some(old), None, 0);
            let invoke = |b, guard, idle_ms| {
                step(
                    &current,
                    log,
                    KRequest::Promise { b, guard },
                    Ctx { idle_ms, ..writer },
                )
            };
            assert_eq!(invoke(next, Guard::Quiet { ms: 100 }, 99).1, KReply::Busy);
            assert_eq!(
                invoke(next, Guard::Quiet { ms: 100 }, 100).0,
                Delta::Promise(next)
            );
            assert_eq!(
                invoke(old, Guard::Quiet { ms: 100 }, 0).0,
                Delta::Promise(old)
            );
            assert_eq!(invoke(next, Guard::None, 0).0, Delta::Promise(next));
        }

        #[test]
        fn genesis_quiet_period_caps_a_guarded_writer_wait() {
            let old = ballot(1, Tenure::Writer);
            let next = ballot(2, Tenure::Writer);
            let current = state(Some(old), None, 0);
            let log: &[TestEntry] = &[];
            let writer = ctx(IdentityClass::Writer);
            let guard = Guard::Quiet { ms: u64::MAX };
            let invoke = |idle_ms| {
                step(
                    &current,
                    log,
                    KRequest::Promise { b: next, guard },
                    Ctx { idle_ms, ..writer },
                )
            };
            assert_eq!(invoke(QUIET_MIN_MS - 1), (Delta::None, KReply::Busy, false));
            assert_eq!(invoke(QUIET_MIN_MS).0, Delta::Promise(next));
        }

        #[test]
        fn accept_compares_bodies_and_never_replaces_committed_entries() {
            let old = ballot(1, Tenure::Writer);
            let next = ballot(2, Tenure::Writer);
            let log = [seal(old, 0), record(b"one"), record(b"old")];
            let switching = state(Some(next), Some(old), 2);
            let writer = ctx(IdentityClass::Writer);
            assert_eq!(
                step(
                    &switching,
                    log.as_slice(),
                    input(&[record(b"two")], next, 1, 2, 1),
                    writer
                )
                .1,
                KReply::Conflict { cut: 2 }
            );
            assert_eq!(
                step(
                    &switching,
                    log.as_slice(),
                    input(&[], next, 3, 2, 1),
                    writer
                )
                .1,
                KReply::Conflict { cut: 2 }
            );
            let new_seal = seal(next, 1);
            let (delta, reply, activity) = step(
                &switching,
                log.as_slice(),
                input(&[record(b"one"), new_seal.clone()], next, 1, 4, 1),
                writer,
            );
            assert_eq!(
                delta,
                Delta::Accept {
                    start: 2,
                    entries: vec![new_seal],
                    synced: Some(next),
                    cut: 3,
                    floor: Lsn(1)
                }
            );
            assert_eq!(reply, KReply::Accepted { len: 3 });
            assert!(activity);
            let current = state(Some(old), Some(old), 2);
            assert_eq!(
                step(
                    &current,
                    log.as_slice(),
                    input(&[record(b"one")], old, 1, 3, 1),
                    writer
                ),
                (
                    Delta::Accept {
                        start: 3,
                        entries: vec![],
                        synced: Some(old),
                        cut: 3,
                        floor: Lsn(1)
                    },
                    KReply::Accepted { len: 3 },
                    false
                )
            );
        }

        #[test]
        fn reserve_accepts_links_and_publication_when_records_are_blocked() {
            let w = ballot(1, Tenure::Writer);
            let context = Ctx {
                below_reserve: true,
                ..ctx(IdentityClass::Writer)
            };
            let log = [seal(w, 0), record(b"one")];
            let current = state(Some(w), Some(w), 1);
            let invoke = |req| step(&current, log.as_slice(), req, context);
            assert_eq!(invoke(input(&[record(b"x")], w, 2, 1, 1)).1, KReply::Busy);
            assert_eq!(
                invoke(input(&[], w, 2, 2, 1)).1,
                KReply::Accepted { len: 2 }
            );
            let end = Entry::Link(Link {
                epoch: 1,
                at: Lsn(1),
                kind: LinkKind::End,
            });
            assert_eq!(
                invoke(input(&[end], w, 2, 3, 1)).1,
                KReply::Accepted { len: 3 }
            );
            assert_eq!(
                invoke(KRequest::Promise {
                    b: w,
                    guard: Guard::None
                })
                .0,
                Delta::Promise(w)
            );
            assert_eq!(
                invoke(KRequest::Trim {
                    b: w,
                    through: Lsn(0)
                })
                .1,
                KReply::Trimmed { floor: Lsn(1) }
            );
        }

        #[test]
        fn a_partial_seed_does_not_rank_a_learner_or_replace_an_incumbent_vote() {
            let old = ballot(1, Tenure::Writer);
            let next = ballot(2, Tenure::Writer);
            let writer = ctx(IdentityClass::Writer);
            let seed = [seal(old, 0), record(b"log")];
            let empty: &[TestEntry] = &[];
            let learner = state(Some(next), None, 0);
            assert!(matches!(
                step(&learner, empty, input(&seed, next, 0, 2, 1), writer),
                (
                    Delta::Accept { synced: None, .. },
                    KReply::Accepted { len: 2 },
                    true
                )
            ));
            let incumbent = state(Some(next), Some(old), 2);
            assert_eq!(
                step(
                    &incumbent,
                    seed.as_slice(),
                    input(&seed, next, 0, 2, 1),
                    writer
                ),
                (Delta::None, KReply::Conflict { cut: 2 }, false)
            );
        }

        #[test]
        fn custody_learner_imports_floor_and_rejects_own_records_and_trim() {
            let c = ballot(2, Tenure::Custody);
            let w = ballot(1, Tenure::Writer);
            let repairer = ctx(IdentityClass::Repairer);
            let mut entries = vec![seal(w, 0), Entry::Record(Record::Leaf([1; 32])), seal(c, 1)];
            let log: &[TestEntry] = &[];
            let initial = state(Some(c), None, 0);
            assert!(matches!(
                step(&initial, log, input(&entries, c, 0, 3, 2), repairer),
                (
                    Delta::Accept { floor: Lsn(2), .. },
                    KReply::Accepted { len: 3 },
                    true
                )
            ));
            assert_eq!(
                step(&initial, log, input(&entries, c, 0, 3, 1), repairer).1,
                KReply::InvalidLink
            );
            assert_eq!(
                step(&initial, log, input(&entries, c, 0, 1, 2), repairer).1,
                KReply::InvalidLink
            );
            let installed = state(Some(c), Some(c), 3);
            let retained = [seal(w, 0), record(b"x"), seal(c, 1)];
            assert_eq!(
                step(
                    &installed,
                    retained.as_slice(),
                    input(&[], c, 3, 3, 2),
                    repairer
                )
                .1,
                KReply::InvalidLink
            );
            entries.push(record(b"x"));
            assert_eq!(
                step(&initial, log, input(&entries, c, 0, 4, 2), repairer).1,
                KReply::InvalidLink
            );
            assert_eq!(
                step(
                    &initial,
                    log,
                    KRequest::Trim {
                        b: c,
                        through: Lsn(0)
                    },
                    repairer
                )
                .1,
                KReply::Unauthorized
            );
        }

        #[test]
        fn observe_keeps_accepted_moves_and_confirms_only_the_holder() {
            let b = ballot(1, Tenure::Writer);
            let movement = Link {
                epoch: 1,
                at: Lsn(1),
                kind: LinkKind::Reconfigure {
                    slot: 0,
                    member: Member {
                        keeper: KeeperId(4),
                        key: [4; 32],
                    },
                    zone: "4".into(),
                    roster_at: Lsn(1),
                },
            };
            let log = [seal(b, 0), record(b"log"), Entry::Link(movement.clone())];
            let current = state(Some(b), Some(b), 2);
            let writer = ctx(IdentityClass::Writer);
            let observe = |ctx| {
                step(
                    &current,
                    log.as_slice(),
                    KRequest::Observe {
                        b: Some(b),
                        after_link: LinkIndex(1),
                    },
                    ctx,
                )
            };
            assert_eq!(
                observe(writer),
                (
                    Delta::None,
                    KReply::Observed {
                        len: 3,
                        cut: 2,
                        floor: Lsn(1),
                        promised: Some(b),
                        synced: Some(b),
                        ended: false,
                        retained_bytes: 3,
                        idle_ms: 0,
                        links: vec![movement]
                    },
                    true
                )
            );
            assert!(!observe(ctx(IdentityClass::Client)).2);
            assert!(
                !observe(Ctx {
                    identity: [1; 32],
                    ..writer
                })
                .2
            );
            assert!(matches!(
                step(&current, log.as_slice(), KRequest::Discard { b }, writer),
                (
                    Delta::Depart {
                        chain: DepartedChain {
                            committed_links: LinkIndex(1),
                            ..
                        },
                        ..
                    },
                    KReply::Departed,
                    false
                )
            ));
            let names_self = &log[..2];
            assert_eq!(
                step(&current, names_self, KRequest::Discard { b }, writer).1,
                KReply::InvalidLink
            );
        }

        #[test]
        fn join_checks_member_key_and_never_reports_an_uncommitted_end() {
            let b = ballot(1, Tenure::Writer);
            let writer = ctx(IdentityClass::Writer);
            let repairer = ctx(IdentityClass::Repairer);
            let end = Link {
                epoch: 1,
                at: Lsn(0),
                kind: LinkKind::End,
            };
            let log = [seal(b, 0), Entry::Link(end.clone())];
            let join = |life: &Life, role, ctx| {
                step(
                    life,
                    log.as_slice(),
                    KRequest::Join {
                        genesis: genesis(),
                        role,
                    },
                    ctx,
                )
            };
            assert_eq!(
                join(
                    &Life::Absent,
                    JoinRole::Create,
                    Ctx {
                        key: [0; 32],
                        ..writer
                    }
                )
                .1,
                KReply::NotMember
            );
            assert_eq!(
                join(&Life::Absent, JoinRole::Learn, ctx(IdentityClass::Client)).1,
                KReply::Unauthorized
            );
            assert!(matches!(
                join(&Life::Absent, JoinRole::Learn, repairer),
                (Delta::Join(_), KReply::Joined, false)
            ));
            let live = state(Some(b), Some(b), 2);
            assert_eq!(
                join(&live, JoinRole::Create, writer).1,
                KReply::Ended { size: Lsn(0) }
            );
            assert_eq!(join(&live, JoinRole::Learn, repairer).1, KReply::Joined);
            let departed = Life::Departed(DepartedChain {
                links: vec![end],
                committed_links: LinkIndex(0),
            });
            assert_eq!(
                join(&departed, JoinRole::Create, writer).1,
                KReply::Departed
            );
        }
    }
}
