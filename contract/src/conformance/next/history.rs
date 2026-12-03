//! History checking for the next contract. Dead ends are memoized by placed
//! steps, model state and the obligations created by failed batches and adoption.

use crate::{
    next::{
        BoxFuture, Durability, Epoch, Genesis, Journal, JournalError, Lsn, Mode, Result, StreamId,
        Tenure,
    },
    spec::{self, Decision, Holder, Limits, Mut, Obs, Session, Stream, Value},
};
use std::{collections::HashSet, future::Future, time::Duration};

#[cfg(feature = "serde")]
pub use super::wire::export_jsonl;

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // short-lived values moved once; a box would add an allocation per message
pub enum Op {
    Mutation(Mut),
    Observation(Obs),
}

impl From<Mut> for Op {
    fn from(mutation: Mut) -> Self {
        Self::Mutation(mutation)
    }
}

impl From<Obs> for Op {
    fn from(observation: Obs) -> Self {
        Self::Observation(observation)
    }
}

impl Op {
    pub fn call<'a>(
        &self,
        journal: &'a dyn Journal,
        stream: StreamId,
    ) -> BoxFuture<'a, Result<Value>> {
        match self {
            Self::Mutation(Mut::Create(_)) => {
                panic!("record creation with Recorder::create and the genesis")
            }
            Self::Mutation(Mut::Claim(epoch, kind)) => {
                let call = journal.claim(stream, *epoch, *kind);
                Box::pin(async move { call.await.map(Value::Position) })
            }
            Self::Mutation(Mut::Release(epoch, to)) => {
                let call = journal.release(stream, *epoch, *to);
                Box::pin(async move { call.await.map(|()| Value::Unit) })
            }
            Self::Mutation(Mut::Append(epoch, at, records)) => {
                let call = journal.append(stream, *epoch, *at, records.clone());
                Box::pin(async move { call.await.map(Value::Position) })
            }
            Self::Mutation(Mut::Trim(epoch, through)) => {
                let call = journal.trim(stream, *epoch, *through);
                Box::pin(async move { call.await.map(|()| Value::Unit) })
            }
            Self::Mutation(Mut::End(epoch, size, dispose)) => {
                let call = journal.end(stream, *epoch, *size, *dispose);
                Box::pin(async move { call.await.map(|()| Value::Unit) })
            }
            Self::Mutation(Mut::Extend(epoch, to)) => {
                let call = journal.extend(stream, *epoch, to.clone());
                Box::pin(async move { call.await.map(Value::Position) })
            }
            Self::Observation(Obs::Head(mode)) => {
                let call = journal.head(stream, *mode);
                Box::pin(async move { call.await.map(Value::View) })
            }
            Self::Observation(Obs::Read(from, max)) => {
                let call = journal.read(stream, *from, *max, Duration::ZERO);
                Box::pin(async move { call.await.map(Value::Page) })
            }
        }
    }
}

/// One operation. Sessions are stable labels for handles, including across
/// overlapping calls. Invocation and response share one event order.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug)]
pub struct Call {
    pub session: Session,
    pub tenure: Tenure,
    pub op: Op,
    pub invocation: usize,
    pub response: usize,
    pub result: Result<Value>,
}

impl Call {
    /// The holder this call acts as: a claim names its own kind.
    fn holder(&self) -> Holder {
        match self.op {
            Op::Mutation(Mut::Claim(_, kind)) => self.session.holder_of(kind),
            _ => self.session.holder_of(self.tenure),
        }
    }

    pub(super) fn unknown(&self) -> bool {
        self.result.as_ref().is_err_and(spec::unknown)
    }

    /// The epoch this call claims, if it is a claim.
    fn claim(&self) -> Option<Epoch> {
        match &self.op {
            Op::Mutation(mutation) => mutation.claim(),
            Op::Observation(_) => None,
        }
    }

    fn acknowledges(&self) -> Option<Lsn> {
        match (&self.op, &self.result) {
            (Op::Mutation(Mut::Append(..)), Ok(Value::Position(position))) => Some(*position),
            _ => None,
        }
    }
}

/// Checks a single stream's history from creation. Unknown mutations can
/// complete after returning. An unknown batch may place only a prefix.
/// Limits and admission come from the genesis the history creates.
pub fn linearizable(calls: &[Call]) -> bool {
    check(calls, Rules::default())
}

/// The limits of the genesis a history creates, or the defaults.
pub(super) fn limits_of(calls: &[Call]) -> Limits {
    calls
        .iter()
        .find_map(|call| match &call.op {
            Op::Mutation(Mut::Create(genesis)) => Some(Limits::of(genesis.spec())),
            _ => None,
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
struct Rules {
    realtime: bool,
    effects: bool,
    adoption: bool,
    returned_seals: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            realtime: true,
            effects: true,
            adoption: true,
            returned_seals: true,
        }
    }
}

struct Step {
    call: Call,
    source: usize,
    previous: Option<usize>,
    predecessors: Mask,
    fence_hint: bool,
}

fn split(calls: &[Call], limits: &Limits, rules: Rules) -> Option<Vec<Step>> {
    let mut steps = Vec::new();
    for (source, call) in calls.iter().enumerate() {
        if call.invocation > call.response {
            return None;
        }
        if let (Op::Observation(Obs::Head(Mode::Acknowledged)), Ok(Value::View(v))) =
            (&call.op, &call.result)
            && calls.iter().any(|other| {
                other.response < call.invocation && other.acknowledges().is_some_and(|p| p > v.head)
            })
        {
            return None;
        }

        let start = steps.len();
        if let Op::Mutation(Mut::Append(epoch, at, records)) = &call.op {
            let last = spec::valid_batch(limits, *at, records);
            if let Ok(value) = &call.result
                && last.is_none_or(|last| *value != Value::Position(last))
            {
                return None;
            }
            if records.len() > 1 && last.is_some() && (call.result.is_ok() || call.unknown()) {
                for (offset, record) in records.iter().enumerate() {
                    let position = Lsn(at.0 + offset as u64);
                    let part = Call {
                        session: call.session.clone(),
                        tenure: call.tenure,
                        op: Mut::Append(*epoch, position, vec![record.clone()]).into(),
                        invocation: call.invocation,
                        response: call.response,
                        result: if call.result.is_ok() {
                            Ok(Value::Position(position))
                        } else {
                            call.result.clone()
                        },
                    };
                    steps.push(Step {
                        call: part,
                        source,
                        previous: (offset > 0).then(|| start + offset - 1),
                        predecessors: Mask::default(),
                        fence_hint: false,
                    });
                }
                continue;
            }
        }
        let fence_hint = match (&call.op, &call.result) {
            (Op::Mutation(mutation), Err(JournalError::Fenced { current, tenure })) => {
                mutation.epoch().is_some_and(|epoch| *current >= epoch)
                    && calls.iter().any(|other| {
                        other.invocation < call.response
                            && other.tenure == *tenure
                            && other.claim() == Some(*current)
                    })
            }
            _ => false,
        };
        steps.push(Step {
            call: call.clone(),
            source,
            previous: None,
            predecessors: Mask::default(),
            fence_hint,
        });
    }

    let intervals: Vec<_> = steps
        .iter()
        .map(|step| (step.call.response, step.call.unknown()))
        .collect();
    for step in &mut steps {
        let mut predecessors = Mask::empty(intervals.len());
        if let Some(previous) = step.previous {
            predecessors.insert(previous);
        }
        if rules.realtime {
            for (index, (response, unknown)) in intervals.iter().enumerate() {
                if !unknown && *response < step.call.invocation {
                    predecessors.insert(index);
                }
            }
        }
        step.predecessors = predecessors;
    }
    Some(steps)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Mask(Vec<u64>);

impl Mask {
    fn empty(bits: usize) -> Self {
        Self(vec![0; bits.div_ceil(64)])
    }

    fn insert(&mut self, bit: usize) {
        self.0[bit / 64] |= 1 << (bit % 64);
    }

    fn contains(&self, bit: usize) -> bool {
        self.0[bit / 64] & (1 << (bit % 64)) != 0
    }

    fn includes(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).all(|(a, b)| a & b == *b)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct State {
    stream: Stream,
    /// Once an unknown append omits a record, it must omit every later record.
    stopped: Mask,
    /// The next placed operation must be another adoption or a higher seal.
    adopted: Option<Epoch>,
    returned_seal: Option<Epoch>,
}

impl State {
    /// An append acknowledged under `Durability::Archived` bounds every
    /// later observation's archive cut from below (`ack_after_archive`).
    fn note_archived(&mut self, call: &Call) {
        if let Some(last) = call.acknowledges()
            && let Some(live) = self.stream.live_mut()
            && live.root().spec().durability == Durability::Archived
        {
            live.note_archived(last);
        }
    }

    fn changed(&self, delta: Option<spec::Delta>) -> Option<Self> {
        let mut next = self.clone();
        if let Some(delta) = delta
            && !spec::apply(&mut next.stream, delta)
        {
            return None;
        }
        Some(next)
    }
}

struct Search {
    steps: Vec<Step>,
    rules: Rules,
    dead: HashSet<(Mask, State)>,
}

fn check(calls: &[Call], rules: Rules) -> bool {
    let Some(steps) = split(calls, &limits_of(calls), rules) else {
        return false;
    };
    let placed = Mask::empty(steps.len());
    let state = State {
        stream: Stream::Absent,
        stopped: Mask::empty(calls.len()),
        adopted: None,
        returned_seal: None,
    };
    Search {
        steps,
        rules,
        dead: HashSet::new(),
    }
    .visit(placed, state)
}

type Key = (Mask, State);

struct Frame {
    key: Key,
    next_step: usize,
    choices: Vec<Key>,
}

impl Frame {
    fn new(key: Key) -> Self {
        Self {
            key,
            next_step: 0,
            choices: Vec::new(),
        }
    }
}

impl Search {
    fn visit(&mut self, placed: Mask, state: State) -> bool {
        let mut path = vec![Frame::new((placed, state))];
        while !path.is_empty() {
            if path.len() > self.steps.len() && path.last().unwrap().key.1.adopted.is_none() {
                return true;
            }
            let frame = path.last_mut().unwrap();
            if let Some(key) = self.next_choice(frame) {
                if !self.dead.contains(&key) {
                    path.push(Frame::new(key));
                }
            } else {
                self.dead.insert(path.pop().unwrap().key);
            }
        }
        false
    }

    fn next_choice(&self, frame: &mut Frame) -> Option<Key> {
        loop {
            if let Some(choice) = frame.choices.pop() {
                return Some(choice);
            }
            let index = frame.next_step;
            let step = self.steps.get(index)?;
            frame.next_step += 1;
            let (placed, state) = &frame.key;
            if placed.contains(index) || !placed.includes(&step.predecessors) {
                continue;
            }
            let candidates = self.place(step, state);
            if !candidates.is_empty() {
                let mut next = placed.clone();
                next.insert(index);
                frame.choices = candidates
                    .into_iter()
                    .rev()
                    .map(|state| (next.clone(), state))
                    .collect();
            }
        }
    }

    fn place(&self, step: &Step, state: &State) -> Vec<State> {
        let call = &step.call;
        let Op::Mutation(mutation) = &call.op else {
            let Op::Observation(obs) = &call.op else {
                unreachable!()
            };
            return (state.adopted.is_none()
                && spec::permits(&state.stream, &call.session, obs, &call.result))
            .then(|| state.clone())
            .into_iter()
            .collect();
        };

        let may_place = state
            .adopted
            .is_none_or(|adopted| call.claim().is_some_and(|epoch| epoch > adopted));
        let unknown = call.unknown();
        let skipped = unknown && state.stopped.contains(step.source);
        let mut candidates = Vec::with_capacity(3);
        if may_place && !skipped && (!unknown || self.rules.effects) {
            let decision = spec::decide_as(
                &state.stream,
                &call.session,
                call.holder(),
                mutation,
                None,
            );
            match &call.result {
                Ok(value) => {
                    if let Some((actual, delta)) = decision.success
                        && actual == *value
                        && let Some(mut next) = state.changed(delta)
                    {
                        next.adopted = None;
                        next.returned_seal = next.returned_seal.max(call.claim());
                        next.note_archived(call);
                        candidates.push(next);
                    }
                }
                Err(_) if unknown => {
                    if let Some((_, delta)) = decision.success
                        && let Some(mut next) = state.changed(delta)
                    {
                        next.adopted = None;
                        candidates.push(next);
                    }
                }
                Err(error)
                    if state.adopted.is_none()
                        && permits_refusal(&state.stream, step, decision, error) =>
                {
                    candidates.push(state.clone());
                }
                Err(_) => {}
            }
        }

        if unknown {
            if self.rules.effects
                && self.rules.adoption
                && !skipped
                && call.claim().is_none()
                && let Some(epoch) = mutation.epoch()
                && (!self.rules.returned_seals || state.returned_seal.is_none_or(|e| e <= epoch))
                && state
                    .stream
                    .live()
                    .is_some_and(|live| live.was_sealed(epoch, call.session.holder()))
            {
                let decision = spec::decide_as(
                    &state.stream,
                    &call.session,
                    call.holder(),
                    mutation,
                    Some(epoch),
                );
                if let Some((_, delta)) = decision.success
                    && let Some(mut next) = state.changed(delta)
                {
                    next.adopted = next.adopted.max(Some(epoch));
                    candidates.push(next);
                }
            }

            // Omitting an unknown step does not interrupt an adoption block.
            let mut next = state.clone();
            if matches!(mutation, Mut::Append(..)) {
                next.stopped.insert(step.source);
            }
            candidates.push(next);
        }
        candidates
    }
}

fn permits_refusal(stream: &Stream, step: &Step, decision: Decision, error: &JournalError) -> bool {
    match error {
        JournalError::Fenced { .. } => {
            step.fence_hint
                && decision
                    .refusals
                    .iter()
                    .any(|reason| matches!(reason, JournalError::Fenced { .. }))
        }
        JournalError::Active { quiet_ms } => match &step.call.op {
            Op::Mutation(Mut::Claim(..)) => {
                spec::permits_active(stream, &step.call.session, &decision, *quiet_ms)
            }
            Op::Mutation(_) | Op::Observation(_) => false,
        },
        JournalError::Conflict { .. } if matches!(&step.call.op, Op::Mutation(Mut::Append(_, _, records)) if records.is_empty()) => {
            true
        }
        _ => decision.refusals.contains(error),
    }
}

/// Records operations that may overlap on one or several streams. The checker
/// runs each stream from its own creation.
#[derive(Default)]
pub struct Recorder {
    clock: std::sync::atomic::AtomicUsize,
    calls: std::sync::Mutex<std::collections::BTreeMap<StreamId, Vec<Call>>>,
}

impl Recorder {
    pub fn begin(&self) -> usize {
        self.clock
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn finish(
        &self,
        stream: StreamId,
        invocation: usize,
        session: Session,
        tenure: Tenure,
        op: Op,
        result: Result<Value>,
    ) {
        let response = self.begin();
        self.calls
            .lock()
            .unwrap()
            .entry(stream)
            .or_default()
            .push(Call {
                session,
                tenure,
                op,
                invocation,
                response,
                result,
            });
    }

    pub async fn call(
        &self,
        stream: StreamId,
        session: Session,
        tenure: Tenure,
        op: Op,
        future: impl Future<Output = Result<Value>>,
    ) -> Result<Value> {
        let invocation = self.begin();
        let result = future.await;
        self.finish(stream, invocation, session, tenure, op, result.clone());
        result
    }

    pub async fn create(
        &self,
        journal: &dyn Journal,
        session: Session,
        genesis: Genesis,
    ) -> Result<Value> {
        let stream = genesis.stream_id();
        let op = Mut::Create(genesis.clone()).into();
        self.call(stream, session, Tenure::Writer, op, async {
            journal.create(genesis).await.map(Value::Stream)
        })
        .await
    }

    pub fn check(&self, name: &str) {
        self.check_impl(name, true, true);
    }

    /// Exports observed histories for an independent checker to accept.
    #[cfg(feature = "serde")]
    pub fn export_expected_valid(&self, name: &str) {
        let histories = self.calls.lock().unwrap();
        assert!(!histories.is_empty(), "{name}: no journal calls recorded");
        for (stream, calls) in &*histories {
            super::wire::export(name, *stream, calls, true);
        }
    }

    /// Requires a counterexample and exports its negative verdict for differential replay.
    pub fn check_rejected(&self, name: &str) {
        self.check_impl(name, true, false);
    }

    #[cfg(test)]
    pub(super) fn assert_linearizable(&self, name: &str) {
        self.check_impl(name, false, true);
    }

    fn check_impl(&self, name: &str, export: bool, expected: bool) {
        #[cfg(not(feature = "serde"))]
        let _ = export;
        let histories = self.calls.lock().unwrap();
        assert!(!histories.is_empty(), "{name}: no journal calls recorded");
        for (stream, calls) in &*histories {
            let good = linearizable(calls);
            #[cfg(feature = "serde")]
            if export {
                super::wire::export(name, *stream, calls, good);
            }
            assert_eq!(good, expected, "{name}: stream {stream:?}: {calls:#?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        next::{Page, Record, View},
        spec::Value,
    };

    use crate::conformance::next::{
        LIMITS, fixture_genesis, fixture_key, fixture_node, fixture_scope, session,
    };

    fn genesis() -> Genesis {
        fixture_genesis(30, LIMITS)
    }

    fn stream() -> StreamId {
        genesis().stream_id()
    }

    #[allow(non_snake_case)]
    fn FIRST() -> Session {
        session(0)
    }

    #[allow(non_snake_case)]
    fn SECOND() -> Session {
        session(1)
    }

    #[allow(non_snake_case)]
    fn THIRD() -> Session {
        session(2)
    }

    fn call(session: Session, invocation: usize, op: impl Into<Op>, result: Result<Value>) -> Call {
        Call {
            session,
            tenure: Tenure::Writer,
            op: op.into(),
            invocation,
            response: invocation + 1,
            result,
        }
    }

    fn setup() -> Vec<Call> {
        vec![
            call(FIRST(), 0, Mut::Create(genesis()), Ok(Value::Stream(stream()))),
            call(
                FIRST(),
                2,
                Mut::Claim(Epoch(1), Tenure::Writer),
                Ok(Value::Position(Lsn(0))),
            ),
        ]
    }

    fn view(epoch: u64) -> Result<Value> {
        Ok(Value::View(View {
            head: Lsn(0),
            floor: Lsn(1),
            epoch: Some(Epoch(epoch)),
            tenure: Some(Tenure::Writer),
            mine: true,
            ended: false,
            retained_bytes: Some(0),
            writer: Some(fixture_key(epoch as usize - 1)),
            holder_node: Some(fixture_node(epoch as usize - 1)),
            released: false,
            released_to: None,
            writer_scope: fixture_scope(),
            archived: Lsn(0),
            fork: None,
            last_masking: Lsn(0),
        }))
    }

    #[test]
    fn active_requires_an_unreleased_tenure_and_the_genesis_quiet() {
        let quiet = crate::spec::REFERENCE_QUIET_MS;
        let mut history = setup();
        history.push(call(
            SECOND(),
            4,
            Mut::Claim(Epoch(2), Tenure::Writer),
            Err(JournalError::Active { quiet_ms: quiet }),
        ));
        history.push(call(FIRST(), 6, Obs::Head(Mode::Linearizable), view(1)));
        assert!(linearizable(&history));

        history[2].result = Err(JournalError::Active {
            quiet_ms: quiet.saturating_sub(1),
        });
        assert!(!linearizable(&history));
        history[2].result = Err(JournalError::Active { quiet_ms: quiet });
        history[2].session.scope = crate::conformance::next::fixture_reader_scope();
        assert!(!linearizable(&history));
    }

    #[test]
    fn control_nc_k1() {
        let mut history = setup();
        history.extend([
            call(
                FIRST(),
                4,
                Mut::Append(Epoch(1), Lsn(1), vec![Record::plain(&b"a"[..])]),
                Ok(Value::Position(Lsn(1))),
            ),
            call(FIRST(), 6, Obs::Head(Mode::Linearizable), view(1)),
        ]);
        assert!(!linearizable(&history));
        assert!(check(
            &history,
            Rules {
                realtime: false,
                ..Rules::default()
            }
        ));
    }

    #[test]
    fn control_nc_k2() {
        let mut history = setup();
        history.extend([
            call(
                FIRST(),
                4,
                Mut::Append(
                    Epoch(1),
                    Lsn(1),
                    vec![Record::plain(&b"a"[..]), Record::plain(&b"b"[..])],
                ),
                Err(JournalError::Unavailable),
            ),
            call(
                FIRST(),
                6,
                Obs::Read(Lsn(1), 2),
                Ok(Value::Page(Page {
                    floor: Lsn(1),
                    head: Lsn(1),
                    ended: false,
                    records: vec![(Lsn(1), bytes::Bytes::from_static(b"a"))],
                })),
            ),
        ]);
        assert!(linearizable(&history));
        assert!(!check(
            &history,
            Rules {
                effects: false,
                ..Rules::default()
            }
        ));
    }

    fn adoption(earlier_higher_seal: Result<Value>) -> Vec<Call> {
        let mut history = setup();
        history.extend([
            call(
                FIRST(),
                4,
                Mut::Append(Epoch(1), Lsn(1), vec![Record::plain(&b"a"[..])]),
                Err(JournalError::Unavailable),
            ),
            call(
                SECOND(),
                6,
                Mut::Claim(Epoch(2), Tenure::Writer),
                earlier_higher_seal,
            ),
            call(SECOND(), 8, Obs::Head(Mode::Linearizable), view(2)),
            call(
                THIRD(),
                10,
                Mut::Claim(Epoch(3), Tenure::Writer),
                Ok(Value::Position(Lsn(1))),
            ),
        ]);
        history
    }

    #[test]
    fn control_nc_k3() {
        let history = adoption(Err(JournalError::Unavailable));
        assert!(linearizable(&history));
        assert!(!check(
            &history,
            Rules {
                adoption: false,
                ..Rules::default()
            }
        ));
    }

    #[test]
    fn control_nc_k4() {
        let history = adoption(Ok(Value::Position(Lsn(0))));
        assert!(!linearizable(&history));
        assert!(check(
            &history,
            Rules {
                returned_seals: false,
                ..Rules::default()
            }
        ));
    }

    #[test]
    fn retired_ensemble_fence_cannot_exclude_a_still_publishing_holder() {
        let mut history = setup();
        history.extend([
            call(
                THIRD(),
                4,
                Mut::Claim(Epoch(3), Tenure::Writer),
                Err(JournalError::Unavailable),
            ),
            call(
                SECOND(),
                6,
                Mut::Claim(Epoch(2), Tenure::Writer),
                Err(JournalError::Fenced {
                    current: Epoch(3),
                    tenure: Tenure::Writer,
                }),
            ),
            call(
                FIRST(),
                8,
                Mut::Append(Epoch(1), Lsn(1), vec![Record::plain(&[17u8][..])]),
                Ok(Value::Position(Lsn(1))),
            ),
        ]);
        assert!(!linearizable(&history));
        #[cfg(feature = "serde")]
        super::super::wire::export("retired ensemble fence", stream(), &history, false);

        // A promise-only response can stay uncertain while the first holder publishes.
        history[3].result = Err(JournalError::Unavailable);
        assert!(linearizable(&history));
        #[cfg(feature = "serde")]
        super::super::wire::export("uncertain retired ensemble", stream(), &history, true);
    }

    #[test]
    fn masks_span_multiple_words() {
        let mut history = setup();
        history.extend(
            (2..140).map(|event| call(FIRST(), 2 * event, Obs::Head(Mode::Linearizable), view(1))),
        );
        assert!(linearizable(&history));
    }
}
