//! Pure sequential rules for the next journal contract.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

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

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq, Hash))]
pub enum Holder {
    Session(u128),
    Custody(u128),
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

/// Claim admission's third conjunct (CONTRACT §10): a claim that would
/// replace the current tenure is refused `Active{q_W}` unless that tenure
/// committed a release this caller may take, or was quiet for `q_W`.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if competing && !released && idle_ms < quiet_ms { Some(quiet_ms) } else { None }
))]
pub(crate) fn claim_refusal(
    competing: bool,
    released: bool,
    idle_ms: u64,
    quiet_ms: u64,
) -> Option<u64> {
    if competing && !released && idle_ms < quiet_ms {
        Some(quiet_ms)
    } else {
        None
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

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if refusal_count == 0 { Some(candidate) } else { None },
))]
pub(crate) fn finish_success<T>(refusal_count: usize, candidate: T) -> Option<T> {
    if may_commit(refusal_count) {
        Some(candidate)
    } else {
        None
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (left@ == right@)
))]
pub(crate) fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            index <= left@.len(),
            left@.len() == right@.len(),
            forall|i: int| 0 <= i < index ==> #[trigger] left@[i] == right@[i],
        decreases left@.len() - index,
    ))]
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(left@ =~= right@);
    }
    true
}

pub(crate) mod committed {
    #[cfg(verus_keep_ghost)]
    use vstd::prelude::*;

    #[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, PartialEq, Eq, Hash))]
    pub(crate) struct CommittedLog<T>(Vec<T>);

    #[cfg(verus_keep_ghost)]
    verus! {
        impl<T> View for CommittedLog<T> {
            type V = Seq<T>;
            closed spec fn view(&self) -> Seq<T> {
                self.0@
            }
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == Seq::<T>::empty()))]
    pub(crate) fn empty<T>() -> CommittedLog<T> {
        CommittedLog(Vec::new())
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == log@))]
    pub(crate) fn records<T>(log: &CommittedLog<T>) -> &[T] {
        log.0.as_slice()
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures out@ == {
            let first = if log@.len() > start as int { start as int } else { log@.len() as int };
            let last = if log@.len() > first + max as int {
                first + max as int
            } else {
                log@.len() as int
            };
            log@.subrange(first, last)
        },
    ))]
    pub(crate) fn slice<T>(log: &CommittedLog<T>, start: u64, max: usize) -> &[T] {
        let entries = records(log);
        let first = if start < entries.len() as u64 {
            start as usize
        } else {
            entries.len()
        };
        let available = entries.len() - first;
        let count = if max < available { max } else { available };
        &entries[first..first + count]
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures
            out == (terminal.is_none() && at as int == old(log)@.len() + 1
                && records@.len() > 0 && at as int + records@.len() <= u64::MAX),
            final(log)@ == if out { old(log)@ + records@ } else { old(log)@ },
    ))]
    pub(crate) fn append<T>(
        log: &mut CommittedLog<T>,
        terminal: Option<u64>,
        at: u64,
        mut records: Vec<T>,
    ) -> bool {
        let head = log.0.len() as u64;
        if terminal.is_some()
            || at <= head
            || at - head != 1
            || records.is_empty()
            || at.checked_add(records.len() as u64).is_none()
        {
            return false;
        }
        log.0.append(&mut records);
        true
    }
}

pub(crate) use committed::CommittedLog;

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        head <= committed_head
            && 1 <= floor && floor <= committed_floor
            && floor as int <= head as int + 1
            && (!ended || terminal == Some(head))
    )
))]
pub(crate) fn shadow_bounds(
    committed_head: u64,
    committed_floor: u64,
    terminal: Option<u64>,
    head: u64,
    floor: u64,
    ended: bool,
) -> bool {
    head <= committed_head
        && floor >= 1
        && floor <= committed_floor
        && (floor <= head || floor - head == 1)
        && (!ended
            || match terminal {
                Some(size) => size == head,
                None => false,
            })
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (retained as int + added as int <= quota as int)
))]
pub(crate) fn quota_admits(retained: u64, added: u128, quota: u64) -> bool {
    retained <= quota && added <= (quota - retained) as u128
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        previous < next
            && next as int <= head as int + 1
    )
))]
pub(crate) fn advances_floor(previous: u64, next: u64, head: u64) -> bool {
    previous < next && (next <= head || next - head == 1)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (reported matches Some(bytes) && bytes as int == exact as int)
))]
pub(crate) fn permits_retained(reported: Option<u64>, exact: u128) -> bool {
    match reported {
        Some(bytes) => bytes as u128 == exact,
        None => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (header_matches
        && (!mine || (reported matches Some(bytes) && bytes == exact))),
))]
pub(crate) fn permits_linear_view(
    header_matches: bool,
    mine: bool,
    reported: Option<u64>,
    exact: u64,
) -> bool {
    header_matches && (!mine || permits_retained(reported, exact as u128))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out <= count,
        out as int == if count as int <= head as int - (if at == 0 { 0 } else { at as int - 1 }) {
            count as int
        } else if head as int >= (if at == 0 { 0 } else { at as int - 1 }) {
            head as int - (if at == 0 { 0 } else { at as int - 1 })
        } else {
            0
        },
))]
pub(crate) fn overlap_count(head: u64, at: u64, count: usize) -> usize {
    let present = head.saturating_sub(at.saturating_sub(1));
    if present >= count as u64 {
        count
    } else {
        present as usize
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() <==> (
            at as int + (if count == 0 { 0 } else { count as int - 1 }) < u64::MAX
        ),
        out matches Some(last) ==>
            last as int == at as int + (if count == 0 { 0 } else { count as int - 1 }),
))]
pub(crate) fn append_last(at: u64, count: usize) -> Option<u64> {
    let following = count.saturating_sub(1) as u64;
    let last = at.checked_add(following)?;
    if last < u64::MAX { Some(last) } else { None }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires head < u64::MAX,
    ensures out == (PutRefusals {
        fenced: !held,
        ended: ended && adds_records,
        trimmed: at < floor,
        conflict: at == 0 || at as int > head as int + 1 || (at <= head && !identical),
        full: adds_records && 0 < at && at as int <= head as int + 1 && !room,
    })
))]
#[allow(clippy::too_many_arguments)] // each argument is a distinct fact of the rule
pub(crate) fn append_state_refusals(
    held: bool,
    ended: bool,
    at: u64,
    floor: u64,
    head: u64,
    identical: bool,
    adds_records: bool,
    room: bool,
) -> PutRefusals {
    let placement = decide_put(held, ended, at, floor, head, identical, room);
    let extension = decide_put(held, ended, head + 1, floor, head, true, room);
    PutRefusals {
        fenced: placement.fenced,
        ended: adds_records && extension.ended,
        trimmed: placement.trimmed,
        conflict: placement.conflict,
        full: adds_records && at > 0 && at <= head + 1 && extension.full,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires from > 0,
    ensures
        out <= max,
        out as int == if from > head {
            0
        } else if max as int <= head as int + 1 - from as int {
            max as int
        } else {
            head as int + 1 - from as int
        },
))]
pub(crate) fn page_count(head: u64, from: u64, max: usize) -> usize {
    if from == 0 || from > head {
        return 0;
    }
    let available = head - from + 1;
    if max as u64 <= available {
        max
    } else {
        available as usize
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        reported@.len() == expected@.len()
            && forall|i: int| 0 <= i < expected@.len() ==>
                (#[trigger] reported@[i]).0 as int == from as int + i
                    && reported@[i].1@ == expected@[i]@
    ),
))]
pub(crate) fn matches_page(from: u64, expected: &[&[u8]], reported: &[(u64, &[u8])]) -> bool {
    if expected.len() != reported.len() {
        return false;
    }
    let mut index = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            index <= expected@.len(),
            expected@.len() == reported@.len(),
            forall|i: int| 0 <= i < index ==>
                (#[trigger] reported@[i]).0 as int == from as int + i
                    && reported@[i].1@ == expected@[i]@,
        decreases expected@.len() - index,
    ))]
    while index < expected.len() {
        let (position, bytes) = reported[index];
        if position < from || position - from != index as u64 || !same_bytes(bytes, expected[index])
        {
            return false;
        }
        index += 1;
    }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match (epoch, custody) {
        (None, None) => true,
        (Some(epoch), Some(custody)) => exists|i: int|
            0 <= i < seals@.len()
                && (#[trigger] seals@[i]).0 == epoch
                && (seals@[i].1 matches Holder::Custody(_)) == custody,
        _ => false,
    },
))]
pub(crate) fn witnessed_seal(
    seals: &[(u64, Holder)],
    epoch: Option<u64>,
    custody: Option<bool>,
) -> bool {
    let (Some(requested_epoch), Some(requested_custody)) = (epoch, custody) else {
        return epoch.is_none() && custody.is_none();
    };
    let mut index = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            index <= seals@.len(),
            epoch == Some(requested_epoch),
            custody == Some(requested_custody),
            forall|i: int| 0 <= i < index ==>
                (#[trigger] seals@[i]).0 != requested_epoch
                    || (seals@[i].1 matches Holder::Custody(_)) != requested_custody,
        decreases seals@.len() - index,
    ))]
    while index < seals.len() {
        let (sealed_epoch, holder) = seals[index];
        if sealed_epoch == requested_epoch
            && matches!(holder, Holder::Custody(_)) == requested_custody
        {
            #[cfg(verus_keep_ghost)]
            proof! {
                assert(seals@[index as int].0 == requested_epoch);
                assert((seals@[index as int].1 matches Holder::Custody(_)) == requested_custody);
                assert(exists|i: int|
                    0 <= i < seals@.len()
                        && (#[trigger] seals@[i]).0 == requested_epoch
                        && (seals@[i].1 matches Holder::Custody(_)) == requested_custody);
            }
            return true;
        }
        index += 1;
    }
    false
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out == (old(seals)@.len() == 0 || old(seals)@[old(seals)@.len() as int - 1].0 < epoch),
        final(seals)@ == if out { old(seals)@.push((epoch, holder)) } else { old(seals)@ },
))]
pub(crate) fn install_seal(seals: &mut Vec<(u64, Holder)>, epoch: u64, holder: Holder) -> bool {
    let len = seals.len();
    if len != 0 && seals[len - 1].0 >= epoch {
        return false;
    }
    seals.push((epoch, holder));
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (from < witnessed && witnessed <= committed),
))]
pub(crate) fn permits_trimmed(from: u64, witnessed: u64, committed: u64) -> bool {
    from < witnessed && witnessed <= committed
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if from < floor { Some(floor) } else { None },
))]
pub(crate) fn read_trimmed(from: u64, floor: u64) -> Option<u64> {
    if permits_trimmed(from, floor, floor) {
        Some(floor)
    } else {
        None
    }
}

#[path = "spec/delta.rs"]
mod delta;

#[path = "spec/decision.rs"]
mod decision;
#[path = "spec/effects.rs"]
mod effects_core;
#[path = "spec/observation.rs"]
mod observation;


#[cfg(not(verus_keep_ghost))]
mod model {
    use super::{
        Holder, advances_floor, append_last, arg_ok, claim_refusal, committed, decision,
        delta::{self, LiveDelta, LiveState},
        effects_core, identical, observation, overlap_count, read_trimmed, same_bytes,
    };
    use crate::next::{
        Epoch, Genesis, GenesisSpec, JournalError, JournalId, KeyDigest, Lsn, MAX_APPEND_RECORDS,
        Mode, NodeId, Page, Placement, Record, Result, Scope, StreamId, Tenure, View,
    };

    /// The quiet period of the conformance fixtures' geneses.
    pub(crate) const REFERENCE_QUIET_MS: u64 = 10_000;

    /// A retained retry matches a record only with the same bytes and the
    /// same masking bit (CONTRACT §5a).
    fn same_record(left: &Record, right: &Record) -> bool {
        left.masking == right.masking && same_bytes(&left.bytes, &right.bytes)
    }

    /// One handle's session: a fresh proposal, and what its certificate
    /// names: the node key that authenticates it, the node id, the scope,
    /// and whether its role is steward (CONTRACT §5, §10).
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct Session {
        pub proposal: u128,
        pub key: KeyDigest,
        pub node: NodeId,
        pub scope: Scope,
        /// Role steward: may claim Custody tenures in its cell.
        pub steward: bool,
    }

    impl Holder {
        pub fn tenure(self) -> Tenure {
            match self {
                Self::Session(_) => Tenure::Writer,
                Self::Custody(_) => Tenure::Custody,
            }
        }

        pub fn proposal(self) -> u128 {
            match self {
                Self::Session(proposal) | Self::Custody(proposal) => proposal,
            }
        }
    }

    impl Session {
        /// The session's Writer holder.
        pub fn holder(&self) -> Holder {
            Holder::Session(self.proposal)
        }

        /// The session's holder for a claim of `kind`.
        pub fn holder_of(&self, kind: Tenure) -> Holder {
            match kind {
                Tenure::Writer => Holder::Session(self.proposal),
                Tenure::Custody => Holder::Custody(self.proposal),
            }
        }

        /// The holder this session acts as for `mutation` on `stream`: the
        /// claimed kind for a claim, else the tenure it currently holds.
        pub fn acting(&self, stream: &Stream, mutation: &Mut) -> Holder {
            if let Mut::Claim(_, kind) = mutation {
                return self.holder_of(*kind);
            }
            stream
                .live()
                .and_then(Live::sealed)
                .map(|(_, holder)| holder)
                .filter(|holder| holder.proposal() == self.proposal)
                .unwrap_or_else(|| self.holder())
        }

        /// A steward of `scope`'s cell.
        fn stewards(&self, scope: &Scope) -> bool {
            self.steward && self.scope.cell == scope.cell
        }
    }

    /// Payload limits of one log, fixed by its root genesis.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Limits {
        pub max_record_bytes: usize,
        pub max_append_bytes: usize,
        pub quota_bytes: u64,
    }

    impl Default for Limits {
        fn default() -> Self {
            Self {
                max_record_bytes: 32 * 1024 * 1024,
                max_append_bytes: 4 * 1024 * 1024,
                quota_bytes: 8 * 1024 * 1024 * 1024,
            }
        }
    }

    impl Limits {
        /// The limits a genesis spec fixes.
        pub fn of(spec: &GenesisSpec) -> Self {
            Self {
                max_record_bytes: usize::try_from(spec.max_record_bytes).unwrap_or(usize::MAX),
                max_append_bytes: usize::try_from(spec.max_batch_bytes).unwrap_or(usize::MAX),
                quota_bytes: spec.quota_bytes,
            }
        }
    }

    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Mut {
        Create(Genesis),
        Claim(Epoch, Tenure),
        Append(Epoch, Lsn, Vec<Record>),
        Release(Epoch, Option<NodeId>),
        Trim(Epoch, Lsn),
        /// `end(size, dispose)`.
        End(Epoch, Lsn, bool),
        Extend(Epoch, Placement),
    }

    impl Mut {
        pub fn epoch(&self) -> Option<Epoch> {
            match *self {
                Self::Create(_) => None,
                Self::Claim(epoch, _)
                | Self::Append(epoch, ..)
                | Self::Release(epoch, _)
                | Self::Trim(epoch, ..)
                | Self::End(epoch, ..)
                | Self::Extend(epoch, ..) => Some(epoch),
            }
        }

        /// The epoch a claim requests.
        pub fn claim(&self) -> Option<Epoch> {
            match *self {
                Self::Claim(epoch, _) => Some(epoch),
                _ => None,
            }
        }
    }

    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Obs {
        Head(Mode),
        Read(Lsn, usize),
    }

    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, PartialEq, Eq)]
    #[allow(clippy::large_enum_variant)] // plain data values, moved rarely; boxing would diverge from the Verus-mirrored shapes
    pub enum Value {
        Unit,
        Stream(StreamId),
        Position(Lsn),
        View(View),
        Page(Page),
    }

    /// One segment of a virtual log as the contract sees it: where it starts
    /// and who may claim, write and read it.
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct Segment {
        /// The virtual position before the segment's first record.
        pub base: Lsn,
        pub journal: JournalId,
        pub writer_scope: Scope,
        pub reader_scope: Scope,
        /// The epoch of the `Extend` that started it (0 for the first).
        pub epoch_floor: u64,
        /// The predecessor's writer scope: its mover may claim at exactly
        /// `epoch_floor` (IMPLEMENTATION I4).
        pub prev_writer_scope: Option<Scope>,
    }

    impl Segment {
        fn first(root: &Genesis) -> Self {
            Self {
                base: Lsn(0),
                journal: root.journal(),
                writer_scope: root.spec().writer_scope.clone(),
                reader_scope: root.spec().reader_scope.clone(),
                epoch_floor: 0,
                prev_writer_scope: None,
            }
        }

        fn readable(&self, session: &Session) -> bool {
            self.writer_scope == session.scope
                || self.reader_scope == session.scope
                || session.stewards(&self.writer_scope)
        }

        /// `admits_claim` for a Writer ballot at `epoch`.
        fn claimable(&self, scope: &Scope, epoch: Epoch) -> bool {
            self.writer_scope == *scope
                || (epoch.0 == self.epoch_floor && self.prev_writer_scope.as_ref() == Some(scope))
        }

        /// `admits_claim` for a ballot of the session's `holder` kind.
        fn admits(&self, session: &Session, holder: Holder, epoch: Epoch) -> bool {
            match holder {
                Holder::Session(_) => self.claimable(&session.scope, epoch),
                Holder::Custody(_) => session.stewards(&self.writer_scope),
            }
        }
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
    #[allow(clippy::large_enum_variant)] // plain data values, moved rarely; boxing would diverge from the Verus-mirrored shapes
    pub enum Stream {
        #[default]
        Absent,
        Live(Live),
    }

    /// A live virtual log: the committed state of its records and claims,
    /// its segments in order, who claimed each tenure, and the current
    /// tenure's release.
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct Live {
        pub(super) state: LiveState<Record>,
        root: Genesis,
        segments: Vec<Segment>,
        keys: Vec<(Holder, KeyDigest, NodeId)>,
        /// The committed release of the tenure at that epoch.
        released: Option<(Epoch, Option<NodeId>)>,
        /// `End` carried the final deletion grant.
        disposed: bool,
        /// The least archive cut any observation may report: the highest
        /// position acknowledged under `Durability::Archived`.
        acked: u64,
    }

    impl Live {
        fn new(root: Genesis) -> Self {
            Self {
                state: delta::create(),
                segments: vec![Segment::first(&root)],
                root,
                keys: Vec::new(),
                released: None,
                disposed: false,
                acked: 0,
            }
        }

        pub fn root(&self) -> &Genesis {
            &self.root
        }

        pub fn limits(&self) -> Limits {
            Limits::of(self.root.spec())
        }

        pub fn segments(&self) -> &[Segment] {
            &self.segments
        }

        pub fn tail(&self) -> &Segment {
            self.segments.last().expect("a live log has a segment")
        }

        /// The segment holding virtual position `at`, or the tail.
        pub fn segment_of(&self, at: Lsn) -> &Segment {
            let index = self.segments.partition_point(|segment| segment.base < at);
            &self.segments[index.saturating_sub(1)]
        }

        pub fn head(&self) -> Lsn {
            Lsn(committed::records(&self.state.log).len() as u64)
        }

        pub fn floor(&self) -> Lsn {
            Lsn(self.state.floor)
        }

        pub fn ended(&self) -> Option<Lsn> {
            self.state.ended.map(Lsn)
        }

        /// Whether `End` carried the deletion grant.
        pub fn disposed(&self) -> bool {
            self.disposed
        }

        pub fn sealed(&self) -> Option<(Epoch, Holder)> {
            self.state
                .seals
                .last()
                .map(|&(epoch, holder)| (Epoch(epoch), holder))
        }

        /// The key that claimed the current tenure.
        pub fn writer(&self) -> Option<KeyDigest> {
            let (_, holder) = self.sealed()?;
            self.claimer(holder).map(|(key, _)| key)
        }

        /// The node id that claimed the current tenure.
        pub fn holder_node(&self) -> Option<NodeId> {
            let (_, holder) = self.sealed()?;
            self.claimer(holder).map(|(_, node)| node)
        }

        /// `Some(to)` when the current tenure committed a release to `to`.
        pub fn released(&self) -> Option<Option<NodeId>> {
            let (epoch, _) = self.sealed()?;
            self.released
                .filter(|(released, _)| *released == epoch)
                .map(|(_, to)| to)
        }

        /// Whether the current tenure's release lets `session` claim at once.
        pub fn released_for(&self, session: &Session) -> bool {
            self.released()
                .is_some_and(|to| to.is_none_or(|node| node == session.node))
        }

        fn claimer(&self, holder: Holder) -> Option<(KeyDigest, NodeId)> {
            self.keys
                .iter()
                .rev()
                .find(|(sealed, ..)| *sealed == holder)
                .map(|&(_, key, node)| (key, node))
        }

        /// CONTRACT §5a: the highest position `<= at` whose committed record
        /// has the masking bit; `Lsn(0)` if none. Trim never lowers it: the
        /// model keeps every committed record.
        pub fn last_masking(&self, at: Lsn) -> Lsn {
            let records = committed::records(&self.state.log);
            let count = (at.0 as usize).min(records.len());
            records[..count]
                .iter()
                .rposition(|(_, record)| record.masking)
                .map_or(Lsn(0), |index| Lsn(index as u64 + 1))
        }

        /// The archive cut a reference journal reports: it has no colder
        /// tier, so every committed position is durable once committed.
        pub fn archived(&self) -> Lsn {
            self.head()
        }

        #[cfg(feature = "conformance")]
        pub(crate) fn was_sealed(&self, epoch: Epoch, holder: Holder) -> bool {
            self.state.seals.contains(&(epoch.0, holder))
        }

        #[cfg(feature = "conformance")]
        pub(crate) fn note_archived(&mut self, last: Lsn) {
            self.acked = self.acked.max(last.0);
        }

        pub(crate) fn acked(&self) -> Lsn {
            Lsn(self.acked)
        }

        fn holds(&self, holder: Holder, epoch: Epoch) -> bool {
            self.sealed() == Some((epoch, holder))
        }

        /// Read admission: `writer_scope ∪ reader_scope` of every segment
        /// from the one holding `from` to the tail (stewards of the cell
        /// included), or the session holding the current tenure.
        pub fn may_read(&self, session: &Session, from: Option<Lsn>) -> bool {
            if self
                .sealed()
                .is_some_and(|(_, holder)| holder.proposal() == session.proposal)
            {
                return true;
            }
            let start = match from {
                Some(from) => self.segments.partition_point(|segment| segment.base < from),
                None => self.segments.len(),
            };
            self.segments[start.saturating_sub(1)..]
                .iter()
                .all(|segment| segment.readable(session))
        }

        pub fn page(&self, from: Lsn, max: usize) -> Page {
            let records = committed::slice(&self.state.log, from.0.saturating_sub(1), max)
                .iter()
                .enumerate()
                .map(|(offset, (_, record))| (Lsn(from.0 + offset as u64), record.bytes.clone()))
                .collect();
            Page {
                floor: self.floor(),
                head: self.head(),
                ended: self.state.ended.is_some(),
                records,
            }
        }
    }

    impl Stream {
        pub fn live(&self) -> Option<&Live> {
            match self {
                Self::Absent => None,
                Self::Live(live) => Some(live),
            }
        }

        #[cfg(feature = "conformance")]
        pub(crate) fn live_mut(&mut self) -> Option<&mut Live> {
            match self {
                Self::Absent => None,
                Self::Live(live) => Some(live),
            }
        }
    }

    /// Only committed changes are persisted. Idempotent successes carry no delta.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Delta {
        Created(Genesis),
        /// A claim, and the key and node id of the session that made it.
        Claimed(Epoch, Holder, KeyDigest, NodeId),
        Appended(Lsn, Vec<(Epoch, Record)>),
        /// The tenure at this epoch committed its release.
        Released(Epoch, Option<NodeId>),
        Floor(Lsn),
        /// `End` at this size, with or without the deletion grant.
        Ended(Lsn, bool),
        /// The log continues on a new segment starting at its head.
        Extended(Segment),
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Decision {
        pub refusals: Vec<JournalError>,
        pub success: Option<(Value, Option<Delta>)>,
    }

    impl Decision {
        fn add(&mut self, error: JournalError) {
            if !self.refusals.contains(&error) {
                self.refusals.push(error);
            }
        }

        fn refuse(&mut self, error: JournalError) {
            self.add(error);
            self.success = None;
        }
    }

    pub(crate) fn unknown(error: &JournalError) -> bool {
        matches!(error, JournalError::Unavailable | JournalError::Corrupted)
    }

    /// All legal replies and the effect of success. Decisions never change
    /// the input state. Claim admission's release-or-quiet conjunct depends
    /// on keeper clocks, so it is applied by [`decide_reference`] and allowed
    /// by [`permits_active`].
    pub fn decide(stream: &Stream, caller: &Session, mutation: &Mut) -> Decision {
        decide_as(stream, caller, caller.acting(stream, mutation), mutation, None)
    }

    /// Selects the reference's first witnessed refusal or its successful change.
    /// `idle_ms` is how long the current tenure has been quiet.
    pub(crate) fn decide_reference(
        stream: &Stream,
        caller: &Session,
        mutation: &Mut,
        idle_ms: u64,
    ) -> Result<(Value, Option<Delta>)> {
        let decision = decide(stream, caller, mutation);
        let sealed = stream.live().and_then(Live::sealed);
        let Some((value, change)) = decision.success else {
            // Only a claim installed by the reference can witness Fenced.
            let refusal = decision.refusals.into_iter().find(|error| {
                !matches!(error, JournalError::Fenced { current, tenure }
                    if !sealed.is_some_and(|(epoch, holder)| epoch == *current && holder.tenure() == *tenure))
            });
            return Err(refusal.unwrap_or(JournalError::Unavailable));
        };
        if let Some(live) = stream.live() {
            let competing = sealed.is_some() && matches!(change, Some(Delta::Claimed(..)));
            let quiet_ms = live.root().spec().quiet_ms;
            if let Some(quiet_ms) =
                claim_refusal(competing, live.released_for(caller), idle_ms, quiet_ms)
            {
                return Err(JournalError::Active { quiet_ms });
            }
        }
        Ok((value, change))
    }

    /// Histories omit keeper clocks: a claim that would replace a tenure
    /// not released to its caller may be refused `Active` with the genesis
    /// `q_W`, after any quiet.
    #[cfg(feature = "conformance")]
    pub(crate) fn permits_active(
        stream: &Stream,
        caller: &Session,
        decision: &Decision,
        quiet_ms: u64,
    ) -> bool {
        let Some(live) = stream.live() else {
            return false;
        };
        let installs = matches!(decision.success, Some((_, Some(Delta::Claimed(..)))));
        let competing = installs && live.sealed().is_some();
        let genesis_quiet = live.root().spec().quiet_ms;
        quiet_ms == genesis_quiet
            && claim_refusal(competing, live.released_for(caller), 0, genesis_quiet)
                == Some(quiet_ms)
    }

    pub(crate) fn read_start<'a>(
        stream: &'a Stream,
        session: &Session,
        from: Lsn,
    ) -> Result<&'a Live> {
        let live = stream.live().ok_or(JournalError::NotFound)?;
        if !live.may_read(session, Some(from)) {
            return Err(JournalError::Unauthorized);
        }
        // The model has no archive tier, so its floor stands for the
        // archive's own floor: an implementation serves positions between
        // it and the keeper floor from the archive (CONTRACT §6, O7), and a
        // node without an archive store has the two floors equal.
        if let Some(floor) = read_trimmed(from.0, live.floor().0) {
            return Err(JournalError::Trimmed { floor: Lsn(floor) });
        }
        Ok(live)
    }

    pub(crate) fn observe_head(stream: &Stream, caller: &Session, mode: Mode) -> Result<View> {
        let live = stream.live().ok_or(JournalError::NotFound)?;
        if !live.may_read(caller, None) {
            return Err(JournalError::Unauthorized);
        }
        let mut current = view(stream, caller).ok_or(JournalError::NotFound)?;
        if mode == Mode::Acknowledged {
            current.mine = false;
        }
        Ok(current)
    }

    /// Who may attempt the mutation at all (SPEC P1, CONTRACT §5, §10). A
    /// refusal here is `Unauthorized`, which is definite.
    ///
    /// - `create`: a node in the root's `writer_scope`, with a fork basis
    ///   that is absent or well formed (its shape only; SPEC §5.7).
    /// - `claim`: `admits_claim` on the tail segment: Writer in
    ///   `writer_scope` (or the predecessor's at `epoch_floor`), Custody for
    ///   a steward of the tail's cell.
    /// - `append`, `trim`, `end`: a Writer tenure only; the session holding
    ///   it, or a node that could claim the tail (who then sees `Fenced`).
    /// - `release`: the holding session of either kind, or a node that could
    ///   claim that kind.
    /// - `extend`: as `release`. A Writer caller must lie in the tail's or
    ///   the new `writer_scope`; a Custody extend keeps the journal and both
    ///   scopes.
    fn authorized(
        stream: &Stream,
        caller: &Session,
        holder: Holder,
        mutation: &Mut,
        adopted: Option<Epoch>,
    ) -> bool {
        if let Mut::Create(genesis) = mutation {
            return genesis.spec().writer_scope == caller.scope
                && crate::next::fork_well_formed(&genesis.spec().fork);
        }
        let Some(live) = stream.live() else {
            return true;
        };
        let tail = live.tail();
        let custody = matches!(holder, Holder::Custody(_));
        let reaches =
            |epoch: Epoch| adopted == Some(epoch) || live.holds(holder, epoch) || tail.admits(caller, holder, epoch);
        match mutation {
            Mut::Create(_) => unreachable!(),
            Mut::Claim(epoch, _) => tail.admits(caller, holder, *epoch),
            Mut::Append(epoch, ..) | Mut::Trim(epoch, _) | Mut::End(epoch, ..) => {
                !custody && reaches(*epoch)
            }
            Mut::Release(epoch, _) => reaches(*epoch),
            Mut::Extend(epoch, to) => {
                reaches(*epoch)
                    && if custody {
                        to.journal == tail.journal
                            && to.writer_scope == tail.writer_scope
                            && to.reader_scope == tail.reader_scope
                    } else {
                        tail.writer_scope == caller.scope || to.writer_scope == caller.scope
                    }
            }
        }
    }

    /// Evaluates a mutation as `holder`, or adoption under a previously
    /// installed claim.
    pub(crate) fn decide_as(
        stream: &Stream,
        caller: &Session,
        holder: Holder,
        mutation: &Mut,
        adopted: Option<Epoch>,
    ) -> Decision {
        let limits = match (stream.live(), mutation) {
            (Some(live), _) => live.limits(),
            (None, Mut::Create(genesis)) => Limits::of(genesis.spec()),
            (None, _) => Limits::default(),
        };
        let plan = decision::decide(
            plan_limits(&limits),
            stream.live().map(plan_state),
            plan_caller(
                authorized(stream, caller, holder, mutation, adopted),
                holder,
                adopted,
            ),
            plan_mutation(&limits, stream, holder, mutation),
        );
        let mut decision = Decision {
            refusals: Vec::new(),
            success: plan.success.map(|success| {
                let value = match success.value {
                    decision::Value::Unit => Value::Unit,
                    decision::Value::Stream(id) => Value::Stream(StreamId(id)),
                    decision::Value::Position(position) => Value::Position(Lsn(position)),
                };
                (
                    value,
                    success
                        .change
                        .map(|change| delta_from_plan(stream, caller, mutation, change)),
                )
            }),
        };
        for error in plan.refusals {
            use decision::Refusal;
            let error = match error {
                Refusal::Unauthorized => JournalError::Unauthorized,
                Refusal::NotFound => JournalError::NotFound,
                Refusal::Fenced { epoch, custody } => JournalError::Fenced {
                    current: Epoch(epoch),
                    tenure: if custody {
                        Tenure::Custody
                    } else {
                        Tenure::Writer
                    },
                },
                Refusal::Ended(size) => JournalError::Ended { size: Lsn(size) },
                Refusal::Full => JournalError::Full,
                Refusal::Trimmed(floor) => JournalError::Trimmed { floor: Lsn(floor) },
                Refusal::Conflict(head) => JournalError::Conflict { head: Lsn(head) },
                Refusal::RecordCount => JournalError::TooLarge {
                    max: MAX_APPEND_RECORDS,
                },
                Refusal::RecordBytes => JournalError::TooLarge {
                    max: limits.max_record_bytes,
                },
                Refusal::BatchBytes => JournalError::TooLarge {
                    max: limits.max_append_bytes,
                },
            };
            decision.add(error);
        }
        if let Some(live) = stream.live() {
            tenure_rules(live, holder, mutation, adopted, &mut decision);
        }
        decision
    }

    /// The rules the shared plan does not model: a released tenure is over,
    /// and `End`'s deletion grant is part of the terminal.
    fn tenure_rules(
        live: &Live,
        holder: Holder,
        mutation: &Mut,
        adopted: Option<Epoch>,
        decision: &mut Decision,
    ) {
        let released_here = |epoch: Epoch| {
            live.released.filter(|(released, _)| *released == epoch)
        };
        match mutation {
            // A released tenure serves again only through a new claim.
            Mut::Claim(epoch, _)
                if live.holds(holder, *epoch) && released_here(*epoch).is_some() =>
            {
                decision.refuse(JournalError::Fenced {
                    current: *epoch,
                    tenure: holder.tenure(),
                });
            }
            Mut::Release(epoch, to) if live.holds(holder, *epoch) => {
                match released_here(*epoch) {
                    // Irrevocable: repeating the same release is idempotent.
                    Some((_, previous)) if previous == *to => {
                        if let Some((_, delta)) = &mut decision.success {
                            *delta = None;
                        }
                    }
                    Some(_) => decision.refuse(JournalError::Fenced {
                        current: *epoch,
                        tenure: holder.tenure(),
                    }),
                    None => {}
                }
            }
            Mut::Append(epoch, ..)
            | Mut::Trim(epoch, _)
            | Mut::End(epoch, ..)
            | Mut::Extend(epoch, _)
                if (adopted == Some(*epoch) || live.holds(holder, *epoch))
                    && released_here(*epoch).is_some() =>
            {
                decision.refuse(JournalError::Fenced {
                    current: *epoch,
                    tenure: holder.tenure(),
                });
            }
            _ => {}
        }
        if let Mut::End(_, size, dispose) = mutation
            && live.ended() == Some(*size)
            && live.disposed != *dispose
        {
            decision.refuse(JournalError::Ended { size: *size });
        }
    }

    fn plan_limits(limits: &Limits) -> decision::Limits {
        decision::Limits {
            max_batch: limits.max_append_bytes,
            quota: limits.quota_bytes,
        }
    }

    fn plan_caller(authorized: bool, holder: Holder, adopted: Option<Epoch>) -> decision::Caller {
        decision::Caller {
            authorized,
            holder,
            adopted: adopted.map(|epoch| epoch.0),
        }
    }

    fn plan_state(live: &Live) -> decision::State {
        decision::State {
            head: live.head().0,
            floor: live.state.floor,
            sealed: live.state.seals.last().copied(),
            ended: live.state.ended,
            retained: live.state.retained,
        }
    }

    fn plan_mutation(
        limits: &Limits,
        stream: &Stream,
        holder: Holder,
        mutation: &Mut,
    ) -> decision::Mutation {
        use decision::Mutation;
        match mutation {
            Mut::Create(genesis) => Mutation::Create(genesis.stream_id().0),
            Mut::Claim(epoch, _) => Mutation::Claim {
                epoch: epoch.0,
                holder,
            },
            Mut::Append(epoch, at, records) => {
                let (matches, skip) = match stream.live() {
                    Some(live) => {
                        let head = live.head().0;
                        let skip = overlap_count(head, at.0, records.len());
                        let original =
                            committed::slice(&live.state.log, at.0.saturating_sub(1), skip);
                        let matches = records[..skip].iter().zip(original).all(
                            |(record, (old_epoch, old))| {
                                identical(*old_epoch, epoch.0, same_record(record, old))
                            },
                        );
                        (matches, skip)
                    }
                    None => (true, 0),
                };
                Mutation::Append {
                    epoch: epoch.0,
                    at: at.0,
                    count: records.len(),
                    any_record_too_large: records.iter().any(|r| r.len() > limits.max_record_bytes),
                    total_bytes: records.iter().map(|r| r.len() as u128).sum(),
                    matching: matches,
                    added_bytes: records[skip..].iter().map(|r| r.len() as u128).sum(),
                }
            }
            Mut::Release(epoch, _) => Mutation::Release { epoch: epoch.0 },
            Mut::Trim(epoch, through) => Mutation::Trim {
                epoch: epoch.0,
                through: through.0,
            },
            Mut::End(epoch, size, _) => Mutation::End {
                epoch: epoch.0,
                size: size.0,
            },
            Mut::Extend(epoch, _) => Mutation::Extend { epoch: epoch.0 },
        }
    }

    fn delta_from_plan(
        stream: &Stream,
        caller: &Session,
        mutation: &Mut,
        change: decision::Change,
    ) -> Delta {
        use decision::Change;
        match change {
            Change::Create => {
                let Mut::Create(genesis) = mutation else {
                    unreachable!()
                };
                Delta::Created(genesis.clone())
            }
            Change::Claim(epoch, holder) => {
                Delta::Claimed(Epoch(epoch), holder, caller.key, caller.node)
            }
            Change::Append { from, skip, epoch } => {
                let Mut::Append(_, _, records) = mutation else {
                    unreachable!()
                };
                Delta::Appended(
                    Lsn(from),
                    records[skip..]
                        .iter()
                        .cloned()
                        .map(|bytes| (Epoch(epoch), bytes))
                        .collect(),
                )
            }
            Change::Release(epoch) => {
                let Mut::Release(_, to) = mutation else {
                    unreachable!()
                };
                Delta::Released(Epoch(epoch), *to)
            }
            Change::Trim(floor) => Delta::Floor(Lsn(floor)),
            Change::End(size) => {
                let Mut::End(_, _, dispose) = mutation else {
                    unreachable!()
                };
                Delta::Ended(Lsn(size), *dispose)
            }
            Change::Extend(head) => {
                let Mut::Extend(epoch, to) = mutation else {
                    unreachable!()
                };
                let tail = stream.live().expect("an extend needs a live log").tail();
                Delta::Extended(Segment {
                    base: Lsn(head),
                    journal: to.journal,
                    writer_scope: to.writer_scope.clone(),
                    reader_scope: to.reader_scope.clone(),
                    epoch_floor: epoch.0,
                    prev_writer_scope: Some(tail.writer_scope.clone()),
                })
            }
        }
    }

    /// Applies a committed delta. Returns false for a delta inconsistent with the prefix.
    pub fn apply(stream: &mut Stream, delta: Delta) -> bool {
        if let Stream::Absent = stream {
            let Delta::Created(genesis) = delta else {
                return false;
            };
            *stream = Stream::Live(Live::new(genesis));
            return true;
        }

        let Stream::Live(live) = stream else {
            unreachable!()
        };
        let change = match delta {
            Delta::Created(_) => return false,
            Delta::Claimed(epoch, holder, key, node) => {
                if !delta::apply(&mut live.state, LiveDelta::Seal(epoch.0, holder)) {
                    return false;
                }
                live.keys.push((holder, key, node));
                return true;
            }
            Delta::Released(epoch, to) => {
                if live.state.ended.is_some()
                    || live.sealed().map(|(sealed, _)| sealed) != Some(epoch)
                    || live.released().is_some()
                {
                    return false;
                }
                live.released = Some((epoch, to));
                return true;
            }
            Delta::Extended(segment) => {
                if live.state.ended.is_some()
                    || segment.base != live.head()
                    || segment.epoch_floor < live.tail().epoch_floor
                {
                    return false;
                }
                live.segments.push(segment);
                return true;
            }
            Delta::Appended(at, entries) => {
                let bytes = entries.iter().map(|(_, record)| record.len() as u128).sum();
                let entries = entries
                    .into_iter()
                    .map(|(epoch, record)| (epoch.0, record))
                    .collect();
                LiveDelta::Append {
                    at: at.0,
                    entries,
                    bytes,
                }
            }
            Delta::Floor(floor) => {
                if !advances_floor(live.state.floor, floor.0, live.head().0) {
                    return false;
                }
                let removed = committed::records(&live.state.log)
                    [(live.state.floor - 1) as usize..(floor.0 - 1) as usize]
                    .iter()
                    .map(|(_, record)| record.len() as u64)
                    .sum();
                LiveDelta::Trim {
                    floor: floor.0,
                    removed,
                }
            }
            Delta::Ended(size, dispose) => {
                if !delta::apply(&mut live.state, LiveDelta::End(size.0)) {
                    return false;
                }
                live.disposed = dispose;
                return true;
            }
        };
        delta::apply(&mut live.state, change)
    }

    pub fn view(stream: &Stream, caller: &Session) -> Option<View> {
        observation::projected::view(stream, caller)
    }

    pub fn permits(stream: &Stream, caller: &Session, obs: &Obs, reply: &Result<Value>) -> bool {
        observation::projected::permits(stream, caller, obs, reply)
    }

    struct AppendArguments {
        last: Option<Lsn>,
        empty: bool,
        too_large: [Option<usize>; 3],
    }

    fn append_arguments(limits: &Limits, at: Lsn, records: &[Record]) -> AppendArguments {
        let args = arg_ok(
            records.len(),
            records.iter().any(|r| r.len() > limits.max_record_bytes),
            records.iter().map(|r| r.len() as u128).sum(),
            limits.max_append_bytes,
        );
        let last = append_last(at.0, records.len()).map(Lsn);
        AppendArguments {
            last,
            empty: args.empty,
            too_large: [
                args.count.then_some(MAX_APPEND_RECORDS),
                args.record.then_some(limits.max_record_bytes),
                args.batch.then_some(limits.max_append_bytes),
            ],
        }
    }

    pub(crate) fn valid_batch(limits: &Limits, at: Lsn, records: &[Record]) -> Option<Lsn> {
        let args = append_arguments(limits, at, records);
        if args.empty || args.too_large.iter().any(Option::is_some) {
            return None;
        }
        args.last
    }

    /// Deltas for successive admissible prefix effects. Apply zero or more in order.
    pub fn effects(stream: &Stream, caller: &Session, mutation: &Mut) -> Vec<Delta> {
        let live = stream.live();
        let limits = live.map_or_else(Limits::default, Live::limits);
        let state = live.map(plan_state);
        let holder = caller.acting(stream, mutation);
        let Mut::Append(epoch, at, records) = mutation else {
            return decide_as(stream, caller, holder, mutation, None)
                .success
                .and_then(|(_, delta)| delta)
                .into_iter()
                .collect();
        };
        let Some(live) = live else { return Vec::new() };
        if live.released().is_some() && live.holds(holder, *epoch) {
            return Vec::new();
        }
        let projected = plan_caller(
            authorized(stream, caller, holder, mutation, None),
            holder,
            None,
        );
        let skip = overlap_count(live.head().0, at.0, records.len());
        let original = committed::slice(&live.state.log, at.0.saturating_sub(1), skip);
        let facts: Vec<_> = records
            .iter()
            .enumerate()
            .map(|(index, record)| {
                let matches_original = original.get(index).is_none_or(|(old_epoch, bytes)| {
                    identical(*old_epoch, epoch.0, same_record(bytes, record))
                });
                effects_core::Record {
                    bytes: record.len() as u64,
                    matches_original,
                }
            })
            .collect();
        let batch = effects_core::Batch {
            epoch: epoch.0,
            at: at.0,
            records: &facts,
            any_record_too_large: facts
                .iter()
                .any(|r| r.bytes > limits.max_record_bytes as u64),
            total: facts.iter().map(|r| r.bytes as u128).sum(),
        };
        effects_core::append(plan_limits(&limits), state, projected, batch)
            .into_iter()
            .map(|index| {
                Delta::Appended(
                    Lsn(at.0 + index as u64),
                    vec![(*epoch, records[index].clone())],
                )
            })
            .collect()
    }
}
