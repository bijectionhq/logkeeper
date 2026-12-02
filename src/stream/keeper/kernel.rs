//! The deterministic transition for one keeper's copy of a stream.

use journal_history::kernel::{
    Ballot, Entry, Genesis, Guard, IdentityId, Link, Member, Tenure, Zone,
};
use journal_history::{KeeperId, LinkIndex, Lsn};

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(not(verus_keep_ghost))]
pub use transition::{LogEntry, LogView, step};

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
    #[cfg(not(verus_keep_ghost))]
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
            cut <= keep <= next_len && start <= keep && overlap <= end - start &&
            (installed ==> keep == len) && (!installed ==> keep == cut && end >= cut) &&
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
    ensures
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

#[cfg(not(verus_keep_ghost))]
mod transition {
    use super::*;
    use journal_history::kernel::{
        LinkKind,
        authority::{Prefix, genesis_ok},
    };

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

    fn own_seal(link: &Link, b: Ballot) -> bool {
        link.epoch == b.epoch
            && matches!(link.kind, LinkKind::Seal { proposal, tenure } if proposal == b.proposal && tenure == b.tenure)
    }

    pub fn step<L: LogView + ?Sized>(
        life: &Life,
        log: &L,
        req: KRequest<L::Payload>,
        ctx: Ctx,
    ) -> Step<L::Payload> {
        if let KRequest::Join { genesis, role } = req {
            return join_case(life, log, genesis, role, ctx);
        }
        let Life::Live(state) = life else {
            return unchanged(non_live_reply(matches!(life, Life::Departed(_))));
        };

        match req {
            KRequest::Join { .. } => unreachable!(),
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
                let mut entries = Vec::new();
                for index in from..end {
                    match log.entry_at(index) {
                        Some(LogEntry::Record(record)) => {
                            entries.push(Entry::Record(record.clone()))
                        }
                        Some(LogEntry::Link(link)) => entries.push(Entry::Link(link.clone())),
                        None => return unchanged(KReply::InvalidLink),
                    }
                }
                unchanged(KReply::Entries { from, entries })
            }
            KRequest::Trim { b, through } => {
                if !trim_tenure_allows(b.tenure) {
                    return unchanged(KReply::Unauthorized);
                }
                if let Some(reply) = ballot_refusal(state.promised, b, ctx) {
                    return unchanged(reply);
                }
                let Some(committed) = scan(state, log, state.cut, state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                let Some(floor) =
                    trimmed_floor(state.floor, through, committed.prefix.head, state.synced, b)
                else {
                    return unchanged(KReply::Conflict { cut: state.cut });
                };
                (Delta::Trim { floor }, KReply::Trimmed { floor }, false)
            }
            KRequest::Observe { b, after_link } => {
                let Some(committed) = scan(state, log, state.cut, state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                let Some(links) = departing_chain(log, state.cut) else {
                    return unchanged(KReply::InvalidLink);
                };
                let skip = usize::try_from(after_link.0).unwrap_or(usize::MAX);
                (
                    Delta::None,
                    KReply::Observed {
                        len: log.len(),
                        cut: state.cut,
                        floor: state.floor,
                        promised: state.promised,
                        synced: state.synced,
                        ended: committed.prefix.ended.is_some(),
                        retained_bytes: u64::try_from(committed.bytes).unwrap_or(u64::MAX),
                        idle_ms: ctx.idle_ms,
                        links: links.links.into_iter().skip(skip).collect(),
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
                let Some(accepted) = scan(state, log, log.len(), state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                if !discard_admits(
                    b,
                    state.promised,
                    names(&accepted.prefix.ensemble, ctx.member()),
                    ctx,
                ) {
                    return unchanged(KReply::InvalidLink);
                }
                let Some(chain) = departing_chain(log, state.cut) else {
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

    fn join_case<L: LogView + ?Sized>(
        life: &Life,
        log: &L,
        genesis: Genesis,
        role: JoinRole,
        ctx: Ctx,
    ) -> Step<L::Payload> {
        if !join_role_allows(ctx.class) {
            return unchanged(KReply::Unauthorized);
        }
        match life {
            Life::Gone => unchanged(KReply::Gone),
            Life::Departed(chain) => {
                let committed = usize::try_from(chain.committed_links.0).unwrap_or(usize::MAX);
                let end = chain
                    .links
                    .iter()
                    .take(committed)
                    .find(|link| matches!(link.kind, LinkKind::End));
                unchanged(end.map_or(KReply::Departed, |link| KReply::Ended { size: link.at }))
            }
            Life::Live(state) => {
                if role == JoinRole::Create {
                    if let Some(end) = committed_end(log, state.cut) {
                        return unchanged(KReply::Ended { size: end });
                    }
                }
                unchanged(KReply::Joined)
            }
            Life::Absent => {
                if !absent_join_admits(role, names(&genesis.members, ctx.member())) {
                    return unchanged(KReply::NotMember);
                }
                if !genesis_ok(&genesis) {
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

    fn accept<L: LogView + ?Sized>(
        state: &Sigma,
        log: &L,
        b: Ballot,
        start: u64,
        mut entries: Vec<Entry<Record<L::Payload>>>,
        requested_cut: u64,
        requested_floor: Lsn,
        below_reserve: bool,
    ) -> Step<L::Payload> {
        if state.cut > log.len() {
            return unchanged(KReply::InvalidLink);
        }
        let installed = state.synced == Some(b);
        let conflict = || unchanged(KReply::Conflict { cut: state.cut });
        let Some(end) = start.checked_add(entries.len() as u64) else {
            return conflict();
        };
        let Some((stable, overlap_len, new_len)) =
            accept_plan(installed, log.len(), state.cut, start, end)
        else {
            return conflict();
        };
        let floor = Lsn(accepted_floor(state.floor.0, requested_floor.0));
        let Some(mut history) = scan(state, log, stable, floor) else {
            return unchanged(KReply::InvalidLink);
        };
        let Some(mut overlap) = scan(state, log, start, floor).map(|scan| scan.prefix.head) else {
            return unchanged(KReply::InvalidLink);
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
                                    return conflict();
                                }
                            }
                        }
                        Record::Payload(next) if overlap >= requested_floor => {
                            if overlap < state.floor {
                                return unchanged(KReply::Trimmed { floor: state.floor });
                            }
                            if !log.same_payload(i, next.as_ref()) {
                                return conflict();
                            }
                        }
                        _ => return unchanged(KReply::InvalidLink),
                    }
                }
                _ => return conflict(),
            }
        }

        let cut = accepted_cut(state.cut, requested_cut, new_len);
        let mut cut_head = if cut < stable {
            let Some(committed) = scan(state, log, cut, floor) else {
                return unchanged(KReply::InvalidLink);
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
                return unchanged(KReply::InvalidLink);
            }
            match entry {
                Entry::Record(record) => {
                    if !history.prefix.push_record() {
                        return unchanged(
                            committed_end(log, state.cut)
                                .map_or(KReply::InvalidLink, |size| KReply::Ended { size }),
                        );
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
                        _ => return unchanged(KReply::InvalidLink),
                    }
                }
                Entry::Link(link) => {
                    let wrong_seal = link.epoch == b.epoch
                        && matches!(link.kind, LinkKind::Seal { .. })
                        && !own_seal(link, b);
                    if link.epoch > b.epoch || wrong_seal || !history.prefix.push_link(link) {
                        return unchanged(KReply::InvalidLink);
                    }
                }
            }
            if stable + offset as u64 + 1 <= cut {
                cut_head = history.prefix.head;
            }
        }

        // A learner can import the chosen floor before it installs the ballot.
        // Only an installed Writer can advance the floor on its own ballot.
        if !accept_floor_admits(
            requested_floor,
            floor,
            state.floor,
            cut_head,
            installed,
            b.tenure,
        ) {
            return unchanged(KReply::InvalidLink);
        }
        let Some(synced) = accepted_vote(state.synced, b, history.prefix.epoch == Some(b.epoch))
        else {
            return conflict();
        };
        if !reserve_admits(adds_record, below_reserve)
            || (adds_record
                && (oversized || history.bytes > u128::from(state.genesis.params.quota_bytes)))
        {
            return unchanged(KReply::Busy);
        }
        entries.drain(..overlap_len);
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

    #[cfg(test)]
    mod tests {
        use super::*;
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
