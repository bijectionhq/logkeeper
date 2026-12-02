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

#[cfg_attr(verus_keep_ghost, verus_spec(
    ensures final(log)@ == old(log)@.push(record)
))]
pub(crate) fn append_record<T>(log: &mut Vec<T>, record: T) {
    log.push(record);
}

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

#[cfg(not(verus_keep_ghost))]
mod model {
    use super::{
        CreateDecision, EndDecision, SealDecision, TrimDecision, append_record, arg_ok,
        decide_create, decide_end, decide_put, decide_seal, decide_trim, holds, identical,
        may_commit, same_bytes, shadow_bounds,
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

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Holder {
        Session(u128),
        Custody(u128),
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
        pub(crate) log: Vec<(Epoch, Bytes)>,
        pub(crate) floor: Lsn,
        pub(crate) seals: Vec<(Epoch, Holder)>,
        pub(crate) ended: Option<Lsn>,
        retained: u64,
    }

    impl Live {
        pub fn head(&self) -> Lsn {
            Lsn(self.log.len() as u64)
        }

        pub fn floor(&self) -> Lsn {
            self.floor
        }

        pub fn ended(&self) -> Option<Lsn> {
            self.ended
        }

        pub fn sealed(&self) -> Option<(Epoch, Holder)> {
            self.seals.last().copied()
        }

        pub fn page(&self, from: Lsn, max: usize) -> Page {
            let start = usize::try_from(from.0.saturating_sub(1)).unwrap_or(usize::MAX);
            let records = self
                .log
                .get(start..)
                .unwrap_or_default()
                .iter()
                .take(max)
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
            if may_commit(self.refusals.len()) {
                self.success = Some((value, delta()));
            }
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
                let overlap =
                    (head.0.saturating_sub(at.0.saturating_sub(1)) as usize).min(records.len());
                let matching = records[..overlap]
                    .iter()
                    .zip(live.log.iter().skip(at.0.saturating_sub(1) as usize))
                    .all(|(record, (stored_epoch, stored))| {
                        identical(stored_epoch.0, epoch.0, same_bytes(record, stored))
                    });
                let added = &records[overlap..];
                let room = live.retained as u128
                    + added
                        .iter()
                        .map(|record| record.len() as u128)
                        .sum::<u128>()
                    <= limits.quota_bytes as u128;
                let ended = live.ended.is_some();
                let put = decide_put(held, ended, at.0, live.floor.0, head.0, matching, room);
                if put.fenced {
                    decision.add(fenced);
                }
                if !added.is_empty() {
                    let extend =
                        decide_put(held, ended, head.0 + 1, live.floor.0, head.0, true, room);
                    if extend.ended {
                        decision.add(JournalError::Ended { size: head });
                    }
                    if extend.full && at.0 != 0 && at.0 <= head.0 + 1 {
                        decision.add(JournalError::Full);
                    }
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
                log: Vec::new(),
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
            Delta::Sealed(epoch, holder) if live.sealed().is_none_or(|(e, _)| epoch > e) => {
                live.seals.push((epoch, holder));
            }
            Delta::Appended(at, records)
                if live.ended.is_none()
                    && at.0 == live.head().0 + 1
                    && !records.is_empty()
                    && at.0.checked_add(records.len() as u64).is_some()
                    && records.iter().all(|(epoch, _)| {
                        live.seals
                            .binary_search_by_key(epoch, |(e, _)| *e)
                            .is_ok_and(|index| live.seals[index].1.tenure() == Tenure::Writer)
                    }) =>
            {
                let bytes: u128 = records.iter().map(|(_, record)| record.len() as u128).sum();
                let Ok(retained) = u64::try_from(live.retained as u128 + bytes) else {
                    return false;
                };
                live.retained = retained;
                for record in records {
                    append_record(&mut live.log, record);
                }
            }
            Delta::Floor(floor) if live.floor < floor && floor.0 <= live.head().0 + 1 => {
                let removed: u64 = live.log[(live.floor.0 - 1) as usize..(floor.0 - 1) as usize]
                    .iter()
                    .map(|(_, record)| record.len() as u64)
                    .sum();
                live.retained -= removed;
                live.floor = floor;
            }
            Delta::Ended(size) if live.ended.is_none() && size == live.head() => {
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
                if !expected.mine {
                    expected.retained_bytes = reported.retained_bytes;
                }
                *reported == expected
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
                    let retained: u128 = live.log
                        [(reported.floor.0 - 1) as usize..reported.head.0 as usize]
                        .iter()
                        .map(|(_, record)| record.len() as u128)
                        .sum();
                    if reported.retained_bytes.map(u128::from) != Some(retained) {
                        return false;
                    }
                }
                match (reported.epoch, reported.tenure) {
                    (None, None) => true,
                    (Some(epoch), Some(tenure)) => live
                        .seals
                        .iter()
                        .any(|(e, holder)| *e == epoch && holder.tenure() == tenure),
                    _ => false,
                }
            }
            (Obs::Read(from, _), Err(JournalError::Trimmed { floor })) => {
                from < floor && *floor <= live.floor
            }
            (Obs::Read(from, max), Ok(Value::Page(page))) => {
                if !shadow(page.head, page.floor, page.ended) || *from < page.floor {
                    return false;
                }
                let count = page.head.0.saturating_add(1).saturating_sub(from.0);
                let max = (*max).min(count as usize);
                live.page(*from, max).records == page.records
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
        let last =
            at.0.checked_add(records.len().saturating_sub(1) as u64)
                .filter(|&n| n < u64::MAX)
                .map(Lsn);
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
