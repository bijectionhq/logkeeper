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

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match guard_ms {
        Some(ms) if competing && idle_ms < ms && idle_ms < genesis_quiet_ms => Some(ms),
        _ => None,
    }
))]
pub(crate) fn guard_refusal(
    competing: bool,
    guard_ms: Option<u64>,
    idle_ms: u64,
    genesis_quiet_ms: u64,
) -> Option<u64> {
    match guard_ms {
        Some(ms) if competing && idle_ms < ms && idle_ms < genesis_quiet_ms => Some(ms),
        _ => None,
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
            || records.len() == 0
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
    let Some(last) = at.checked_add(following) else {
        return None;
    };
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
        Holder, advances_floor, append_last, arg_ok, committed, decision,
        delta::{self, LiveDelta, LiveState},
        effects_core, guard_refusal, identical, observation, overlap_count, read_trimmed,
        same_bytes,
    };
    use crate::next::{
        Epoch, Guard, JournalError, Lsn, MAX_APPEND_RECORDS, Mode, Page, Result, StreamId, Tenure,
        View,
    };
    use bytes::Bytes;

    // The reference fixtures use opaque genesis bytes and one quiet period.
    pub(crate) const REFERENCE_QUIET_MS: u64 = 10_000;

    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct Session {
        pub proposal: u128,
        pub may_write: bool,
    }

    impl Holder {
        pub fn tenure(self) -> Tenure {
            match self {
                Self::Session(_) => Tenure::Writer,
                Self::Custody(_) => Tenure::Custody,
            }
        }
    }

    impl Session {
        pub fn holder(self) -> Holder {
            Holder::Session(self.proposal)
        }
    }

    /// Payload limits from the stream genesis. The reference fixtures fix these at open.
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

    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Mut {
        Create(StreamId),
        Seal(Epoch, Guard),
        Append(Epoch, Lsn, Vec<Bytes>),
        Trim(Epoch, Lsn),
        End(Epoch, Lsn),
    }

    impl Mut {
        pub fn epoch(&self) -> Option<Epoch> {
            match *self {
                Self::Create(_) => None,
                Self::Seal(epoch, _)
                | Self::Append(epoch, ..)
                | Self::Trim(epoch, ..)
                | Self::End(epoch, ..) => Some(epoch),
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
    pub enum Value {
        Unit,
        Stream(StreamId),
        Position(Lsn),
        View(View),
        Page(Page),
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
    pub enum Stream {
        #[default]
        Absent,
        Live(Live),
    }

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct Live {
        pub(super) state: LiveState<Bytes>,
    }

    impl Live {
        pub fn head(&self) -> Lsn {
            Lsn(committed::records(&self.state.log).len() as u64)
        }

        pub fn floor(&self) -> Lsn {
            Lsn(self.state.floor)
        }

        pub fn ended(&self) -> Option<Lsn> {
            self.state.ended.map(Lsn)
        }

        pub fn sealed(&self) -> Option<(Epoch, Holder)> {
            self.state
                .seals
                .last()
                .map(|&(epoch, holder)| (Epoch(epoch), holder))
        }

        #[cfg(feature = "conformance")]
        pub(crate) fn was_sealed(&self, epoch: Epoch, holder: Holder) -> bool {
            self.state.seals.contains(&(epoch.0, holder))
        }

        pub fn page(&self, from: Lsn, max: usize) -> Page {
            let records = committed::slice(&self.state.log, from.0.saturating_sub(1), max)
                .iter()
                .enumerate()
                .map(|(offset, (_, bytes))| (Lsn(from.0 + offset as u64), bytes.clone()))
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
    }

    /// Only committed changes are persisted. Idempotent successes carry no delta.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Delta {
        Created,
        Sealed(Epoch, Holder),
        Appended(Lsn, Vec<(Epoch, Bytes)>),
        Floor(Lsn),
        Ended(Lsn),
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
    }

    pub(crate) fn unknown(error: &JournalError) -> bool {
        matches!(error, JournalError::Unavailable | JournalError::Corrupted)
    }

    /// All legal replies and the effect of success. Decisions never change the input state.
    pub fn decide(limits: &Limits, stream: &Stream, caller: &Session, mutation: &Mut) -> Decision {
        decide_as(limits, stream, *caller, caller.holder(), mutation, None)
    }

    fn seal_guard(mutation: &Mut) -> Option<u64> {
        match mutation {
            Mut::Seal(_, Guard::Quiet { ms }) => Some(*ms),
            _ => None,
        }
    }

    /// Selects the reference's first witnessed refusal or its successful change.
    pub(crate) fn decide_reference(
        limits: &Limits,
        stream: &Stream,
        caller: &Session,
        mutation: &Mut,
        idle_ms: u64,
    ) -> Result<(Value, Option<Delta>)> {
        let decision = decide(limits, stream, caller, mutation);
        let sealed = stream.live().and_then(Live::sealed);
        let Some((value, change)) = decision.success else {
            // Only a seal installed by the reference can witness Fenced.
            let refusal = decision.refusals.into_iter().find(|error| {
                !matches!(error, JournalError::Fenced { current, tenure }
                    if !sealed.is_some_and(|(epoch, holder)| epoch == *current && holder.tenure() == *tenure))
            });
            return Err(refusal.unwrap_or(JournalError::Unavailable));
        };
        let competing = sealed.is_some() && matches!(change, Some(Delta::Sealed(..)));
        if let Some(quiet_ms) =
            guard_refusal(competing, seal_guard(mutation), idle_ms, REFERENCE_QUIET_MS)
        {
            return Err(JournalError::Active { quiet_ms });
        }
        Ok((value, change))
    }

    /// Histories omit keeper promises and clocks. A competing promise may
    /// already exist when no seal has committed, with as little as zero idle time.
    #[cfg(feature = "conformance")]
    pub(crate) fn permits_active(mutation: &Mut, decision: &Decision, quiet_ms: u64) -> bool {
        let installs = matches!(decision.success, Some((_, Some(Delta::Sealed(..)))));
        guard_refusal(installs, seal_guard(mutation), 0, u64::MAX) == Some(quiet_ms)
    }

    pub(crate) fn read_start(stream: &Stream, from: Lsn) -> Result<&Live> {
        let live = stream.live().ok_or(JournalError::NotFound)?;
        if let Some(floor) = read_trimmed(from.0, live.floor().0) {
            return Err(JournalError::Trimmed { floor: Lsn(floor) });
        }
        Ok(live)
    }

    pub(crate) fn observe_head(stream: &Stream, caller: &Session, mode: Mode) -> Result<View> {
        let mut current = view(stream, caller).ok_or(JournalError::NotFound)?;
        if mode == Mode::Acknowledged {
            current.mine = false;
        }
        Ok(current)
    }

    /// Evaluates an external custody seal, or adoption under a previously installed writer seal.
    pub(crate) fn decide_as(
        limits: &Limits,
        stream: &Stream,
        caller: Session,
        holder: Holder,
        mutation: &Mut,
        adopted: Option<Epoch>,
    ) -> Decision {
        let plan = decision::decide(
            plan_limits(limits),
            stream.live().map(plan_state),
            plan_caller(caller, adopted),
            plan_mutation(limits, stream, holder, mutation),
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
                        .map(|change| delta_from_plan(mutation, change)),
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
        decision
    }

    fn plan_limits(limits: &Limits) -> decision::Limits {
        decision::Limits {
            max_batch: limits.max_append_bytes,
            quota: limits.quota_bytes,
        }
    }

    fn plan_caller(session: Session, adopted: Option<Epoch>) -> decision::Caller {
        decision::Caller {
            authorized: session.may_write,
            proposal: session.proposal,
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
            Mut::Create(id) => Mutation::Create(id.0),
            Mut::Seal(epoch, _) => Mutation::Seal {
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
                                identical(*old_epoch, epoch.0, same_bytes(record, old))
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
            Mut::Trim(epoch, through) => Mutation::Trim {
                epoch: epoch.0,
                through: through.0,
            },
            Mut::End(epoch, size) => Mutation::End {
                epoch: epoch.0,
                size: size.0,
            },
        }
    }

    fn delta_from_plan(mutation: &Mut, change: decision::Change) -> Delta {
        use decision::Change;
        match change {
            Change::Create => Delta::Created,
            Change::Seal(epoch, holder) => Delta::Sealed(Epoch(epoch), holder),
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
            Change::Trim(floor) => Delta::Floor(Lsn(floor)),
            Change::End(size) => Delta::Ended(Lsn(size)),
        }
    }

    /// Applies a committed delta. Returns false for a delta inconsistent with the prefix.
    pub fn apply(stream: &mut Stream, delta: Delta) -> bool {
        if let Stream::Absent = stream {
            if !matches!(delta, Delta::Created) {
                return false;
            }
            *stream = Stream::Live(Live {
                state: delta::create(),
            });
            return true;
        }

        let Stream::Live(live) = stream else {
            unreachable!()
        };
        let change = match delta {
            Delta::Created => return false,
            Delta::Sealed(epoch, holder) => LiveDelta::Seal(epoch.0, holder),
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
            Delta::Ended(size) => LiveDelta::End(size.0),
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

    fn append_arguments(limits: &Limits, at: Lsn, records: &[Bytes]) -> AppendArguments {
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

    pub(crate) fn valid_batch(limits: &Limits, at: Lsn, records: &[Bytes]) -> Option<Lsn> {
        let args = append_arguments(limits, at, records);
        if args.empty || args.too_large.iter().any(Option::is_some) {
            return None;
        }
        args.last
    }

    /// Deltas for successive admissible prefix effects. Apply zero or more in order.
    pub fn effects(
        limits: &Limits,
        stream: &Stream,
        caller: &Session,
        mutation: &Mut,
    ) -> Vec<Delta> {
        let live = stream.live();
        let state = live.map(plan_state);
        let projected = plan_caller(*caller, None);
        let Mut::Append(epoch, at, records) = mutation else {
            return effects_core::single(
                plan_limits(limits),
                state,
                projected,
                plan_mutation(limits, stream, caller.holder(), mutation),
            )
            .map(|change| delta_from_plan(mutation, change))
            .into_iter()
            .collect();
        };
        let Some(live) = live else { return Vec::new() };
        let skip = overlap_count(live.head().0, at.0, records.len());
        let original = committed::slice(&live.state.log, at.0.saturating_sub(1), skip);
        let facts: Vec<_> = records
            .iter()
            .enumerate()
            .map(|(index, record)| {
                let matches_original = original.get(index).is_none_or(|(old_epoch, bytes)| {
                    identical(*old_epoch, epoch.0, same_bytes(bytes, record))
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
        effects_core::append(plan_limits(limits), state, projected, batch)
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
