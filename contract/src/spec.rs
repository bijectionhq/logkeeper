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

#[cfg(not(verus_keep_ghost))]
mod model {
    use super::{
        CommittedLog, CreateDecision, EndDecision, Holder, SealDecision, TrimDecision,
        advances_floor, append_last, append_state_refusals, arg_ok, committed, decide_create,
        decide_end, decide_seal, decide_trim, finish_success, holds, identical, install_seal,
        matches_page, overlap_count, page_count, permits_linear_view, permits_retained,
        permits_trimmed, quota_admits, same_bytes, shadow_bounds, witnessed_seal,
    };
    use crate::next::{
        Epoch, Guard, JournalError, Lsn, MAX_APPEND_RECORDS, Mode, Page, Result, StreamId, Tenure,
        View,
    };
    use bytes::Bytes;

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
        log: CommittedLog<(Epoch, Bytes)>,
        floor: Lsn,
        seals: Vec<(u64, Holder)>,
        ended: Option<Lsn>,
        retained: u64,
    }

    impl Live {
        pub fn head(&self) -> Lsn {
            Lsn(committed::records(&self.log).len() as u64)
        }

        pub fn floor(&self) -> Lsn {
            self.floor
        }

        pub fn ended(&self) -> Option<Lsn> {
            self.ended
        }

        pub fn sealed(&self) -> Option<(Epoch, Holder)> {
            self.seals
                .last()
                .map(|&(epoch, holder)| (Epoch(epoch), holder))
        }

        #[cfg(feature = "conformance")]
        pub(crate) fn was_sealed(&self, epoch: Epoch, holder: Holder) -> bool {
            self.seals.contains(&(epoch.0, holder))
        }

        pub fn page(&self, from: Lsn, max: usize) -> Page {
            let records = committed::slice(&self.log, from.0.saturating_sub(1), max)
                .iter()
                .enumerate()
                .map(|(offset, (_, bytes))| (Lsn(from.0 + offset as u64), bytes.clone()))
                .collect();
            Page {
                floor: self.floor,
                head: self.head(),
                ended: self.ended.is_some(),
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

        fn finish(mut self, value: Value, delta: impl FnOnce() -> Option<Delta>) -> Self {
            self.success = finish_success(self.refusals.len(), (value, delta))
                .map(|(value, delta)| (value, delta()));
            self
        }
    }

    pub(crate) fn unknown(error: &JournalError) -> bool {
        matches!(error, JournalError::Unavailable | JournalError::Corrupted)
    }

    /// All legal replies and the effect of success. Decisions never change the input state.
    pub fn decide(limits: &Limits, stream: &Stream, caller: &Session, mutation: &Mut) -> Decision {
        decide_as(limits, stream, *caller, caller.holder(), mutation, None)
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
        let mut decision = Decision {
            refusals: Vec::new(),
            success: None,
        };
        if !caller.may_write {
            decision.add(JournalError::Unauthorized);
        }
        let live = stream.live();
        if let Mut::Create(stream_id) = mutation {
            let ended = live.and_then(Live::ended);
            // Access and terminal-state refusals are independently permitted.
            if let CreateDecision::Ended(size) =
                decide_create(true, live.is_some(), ended.map(|n| n.0))
            {
                decision.add(JournalError::Ended { size: Lsn(size) });
            }
            return decision.finish(Value::Stream(*stream_id), || {
                live.is_none().then_some(Delta::Created)
            });
        }

        let head = live.map_or(Lsn(0), Live::head);
        let mut last = None;
        if let Mut::Append(_, at, records) = mutation {
            let arguments = append_arguments(limits, *at, records);
            last = arguments.last;
            if arguments.empty || last.is_none() {
                decision.add(JournalError::Conflict { head });
            }
            for max in arguments.too_large.into_iter().flatten() {
                decision.add(JournalError::TooLarge { max });
            }
        }

        let Some(live) = live else {
            decision.add(JournalError::NotFound);
            return decision;
        };
        let epoch = mutation
            .epoch()
            .expect("non-create mutations have an epoch");
        let sealed = live.sealed();
        let writer_ballot = sealed.and_then(|(e, h)| match h {
            Holder::Session(p) => Some((e.0, p)),
            Holder::Custody(_) => None,
        });
        let held = adopted == Some(epoch) || holds(writer_ballot, epoch.0, caller.proposal);
        let current = sealed.filter(|(e, _)| *e >= epoch);
        let fenced = JournalError::Fenced {
            current: current.map_or(epoch, |(e, _)| e),
            tenure: current.map_or(Tenure::Writer, |(_, h)| h.tenure()),
        };

        match mutation {
            Mut::Create(_) => unreachable!(),
            Mut::Seal(..) => {
                // The scalar compares opaque holder keys. Only equality is relevant.
                let comparable = sealed.map(|(e, h)| (e.0, u128::from(h == holder)));
                let delta = match decide_seal(comparable, epoch.0, 1) {
                    SealDecision::Fenced => {
                        decision.add(fenced);
                        None
                    }
                    SealDecision::Same => None,
                    SealDecision::Install => Some(Delta::Sealed(epoch, holder)),
                };
                decision.finish(Value::Position(head), || delta)
            }
            Mut::Append(_, at, records) => {
                let overlap = overlap_count(head.0, at.0, records.len());
                let matching = records[..overlap]
                    .iter()
                    .zip(committed::slice(&live.log, at.0.saturating_sub(1), overlap))
                    .all(|(record, (stored_epoch, stored))| {
                        identical(stored_epoch.0, epoch.0, same_bytes(record, stored))
                    });
                let added = &records[overlap..];
                let added_bytes = added.iter().map(|record| record.len() as u128).sum();
                let room = quota_admits(live.retained, added_bytes, limits.quota_bytes);
                let put = append_state_refusals(
                    held,
                    live.ended.is_some(),
                    at.0,
                    live.floor.0,
                    head.0,
                    matching,
                    !added.is_empty(),
                    room,
                );
                if put.fenced {
                    decision.add(fenced);
                }
                if put.ended {
                    decision.add(JournalError::Ended { size: head });
                }
                if put.full {
                    decision.add(JournalError::Full);
                }
                if put.trimmed {
                    decision.add(JournalError::Trimmed { floor: live.floor });
                }
                if put.conflict {
                    decision.add(JournalError::Conflict { head });
                }
                decision.finish(Value::Position(last.unwrap_or(head)), || {
                    (!added.is_empty()).then(|| {
                        Delta::Appended(
                            Lsn(head.0 + 1),
                            added.iter().cloned().map(|bytes| (epoch, bytes)).collect(),
                        )
                    })
                })
            }
            Mut::Trim(_, through) => {
                if !held {
                    decision.add(fenced);
                }
                let delta = match decide_trim(true, through.0, live.floor.0, head.0) {
                    TrimDecision::Conflict => {
                        decision.add(JournalError::Conflict { head });
                        None
                    }
                    TrimDecision::Advance(floor) if Lsn(floor) > live.floor => {
                        Some(Delta::Floor(Lsn(floor)))
                    }
                    _ => None,
                };
                decision.finish(Value::Unit, || delta)
            }
            Mut::End(_, size) => {
                if !held {
                    decision.add(fenced);
                }
                let delta = match decide_end(true, live.ended.map(|n| n.0), size.0, head.0) {
                    EndDecision::Conflict => {
                        decision.add(JournalError::Conflict { head });
                        None
                    }
                    EndDecision::Ended(size) => {
                        decision.add(JournalError::Ended { size: Lsn(size) });
                        None
                    }
                    EndDecision::Install => Some(Delta::Ended(*size)),
                    _ => None,
                };
                decision.finish(Value::Unit, || delta)
            }
        }
    }

    /// Applies a committed delta. Returns false for a delta inconsistent with the prefix.
    pub fn apply(stream: &mut Stream, delta: Delta) -> bool {
        if delta == Delta::Created && matches!(stream, Stream::Absent) {
            *stream = Stream::Live(Live {
                log: committed::empty(),
                floor: Lsn(1),
                seals: Vec::new(),
                ended: None,
                retained: 0,
            });
            return true;
        }
        let Stream::Live(live) = stream else {
            return false;
        };
        match delta {
            Delta::Sealed(epoch, holder) => return install_seal(&mut live.seals, epoch.0, holder),
            Delta::Appended(at, records) => {
                if !records.iter().all(|(epoch, _)| {
                    live.seals
                        .binary_search_by_key(&epoch.0, |(e, _)| *e)
                        .is_ok_and(|index| live.seals[index].1.tenure() == Tenure::Writer)
                }) {
                    return false;
                }
                let bytes: u128 = records.iter().map(|(_, record)| record.len() as u128).sum();
                let Ok(retained) = u64::try_from(live.retained as u128 + bytes) else {
                    return false;
                };
                if !committed::append(&mut live.log, live.ended.map(|size| size.0), at.0, records) {
                    return false;
                }
                live.retained = retained;
            }
            Delta::Floor(floor) if advances_floor(live.floor.0, floor.0, live.head().0) => {
                let removed: u64 = committed::records(&live.log)
                    [(live.floor.0 - 1) as usize..(floor.0 - 1) as usize]
                    .iter()
                    .map(|(_, record)| record.len() as u64)
                    .sum();
                live.retained -= removed;
                live.floor = floor;
            }
            Delta::Ended(size)
                if matches!(
                    decide_end(true, live.ended.map(|size| size.0), size.0, live.head().0),
                    EndDecision::Install
                ) =>
            {
                live.ended = Some(size);
            }
            _ => return false,
        }
        true
    }

    pub fn view(stream: &Stream, caller: &Session) -> Option<View> {
        let live = stream.live()?;
        let seal = live.sealed();
        Some(View {
            head: live.head(),
            floor: live.floor,
            epoch: seal.map(|(epoch, _)| epoch),
            tenure: seal.map(|(_, holder)| holder.tenure()),
            mine: caller.may_write && seal.is_some_and(|(_, holder)| holder == caller.holder()),
            ended: live.ended.is_some(),
            retained_bytes: Some(live.retained),
        })
    }

    pub fn permits(stream: &Stream, caller: &Session, obs: &Obs, reply: &Result<Value>) -> bool {
        if reply.as_ref().is_err_and(unknown) {
            return true;
        }
        let Some(live) = stream.live() else {
            return *reply == Err(JournalError::NotFound);
        };
        let shadow = |head: Lsn, floor: Lsn, ended: bool| {
            shadow_bounds(
                live.head().0,
                live.floor.0,
                live.ended.map(|size| size.0),
                head.0,
                floor.0,
                ended,
            )
        };
        match (obs, reply) {
            (Obs::Head(Mode::Linearizable), Ok(Value::View(reported))) => {
                let mut expected = view(stream, caller).expect("live stream has a view");
                expected.retained_bytes = reported.retained_bytes;
                permits_linear_view(
                    *reported == expected,
                    expected.mine,
                    reported.retained_bytes,
                    live.retained,
                )
            }
            (Obs::Head(Mode::Acknowledged), Ok(Value::View(reported))) => {
                if reported.mine || !shadow(reported.head, reported.floor, reported.ended) {
                    return false;
                }
                if caller.may_write
                    && live
                        .sealed()
                        .is_some_and(|(_, holder)| holder == caller.holder())
                {
                    let count = page_count(reported.head.0, reported.floor.0, usize::MAX);
                    let retained: u128 = committed::slice(&live.log, reported.floor.0 - 1, count)
                        .iter()
                        .map(|(_, record)| record.len() as u128)
                        .sum();
                    if !permits_retained(reported.retained_bytes, retained) {
                        return false;
                    }
                }
                witnessed_seal(
                    &live.seals,
                    reported.epoch.map(|epoch| epoch.0),
                    reported.tenure.map(|tenure| tenure == Tenure::Custody),
                )
            }
            (Obs::Read(from, _), Err(JournalError::Trimmed { floor })) => {
                permits_trimmed(from.0, floor.0, live.floor.0)
            }
            (Obs::Read(from, max), Ok(Value::Page(page))) => {
                if !shadow(page.head, page.floor, page.ended) || *from < page.floor {
                    return false;
                }
                let count = page_count(page.head.0, from.0, *max);
                let expected: Vec<_> = committed::slice(&live.log, from.0 - 1, count)
                    .iter()
                    .map(|(_, bytes)| bytes.as_ref())
                    .collect();
                let reported: Vec<_> = page
                    .records
                    .iter()
                    .map(|(position, bytes)| (position.0, bytes.as_ref()))
                    .collect();
                matches_page(from.0, &expected, &reported)
            }
            _ => false,
        }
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
        let mut next = stream.clone();
        let mut deltas = Vec::new();
        if let Mut::Append(epoch, at, records) = mutation {
            if valid_batch(limits, *at, records).is_none() {
                return deltas;
            }
            for (offset, record) in records.iter().enumerate() {
                let step = Mut::Append(*epoch, Lsn(at.0 + offset as u64), vec![record.clone()]);
                let decision = decide(limits, &next, caller, &step);
                let Some((_, delta)) = decision.success else {
                    break;
                };
                if let Some(delta) = delta {
                    assert!(apply(&mut next, delta.clone()));
                    deltas.push(delta);
                }
            }
        } else if let Some((_, Some(delta))) = decide(limits, stream, caller, mutation).success {
            deltas.push(delta);
        }
        deltas
    }
}
