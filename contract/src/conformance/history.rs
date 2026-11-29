//! History checks with real-time ordering and committed keeper read snapshots.

use super::{Clients, LIMITS, Schedule};
use crate::{
    BoxFuture, Epoch, Genesis, Identity, Journal, JournalError, Lsn, MAX_APPEND_RECORDS, Page,
    Result, StreamId, reference::Limits,
};
use bytes::Bytes;
use std::{
    collections::{BTreeMap, HashSet},
    future::poll_fn,
    task::Poll,
    time::Duration,
};

#[derive(Clone, Debug)]
pub enum Op {
    Create(Genesis),
    Seal(Epoch),
    /// A batch: an unavailable one may have committed any prefix.
    Append(Epoch, Lsn, Vec<Bytes>),
    Read(Lsn, usize),
    Head,
    Trim(Epoch, Lsn),
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Unit,
    Stream(StreamId),
    Position(Lsn),
    Page(Page),
}

/// One journal operation with invocation and response in a common event order.
#[derive(Clone, Debug)]
pub struct Call {
    pub identity: Identity,
    pub op: Op,
    pub invocation: usize,
    pub response: usize,
    pub result: Result<Value>,
}

impl Op {
    pub fn call<'a>(
        &self,
        journal: &'a dyn Journal,
        stream: StreamId,
    ) -> BoxFuture<'a, Result<Value>> {
        match *self {
            Op::Create(ref genesis) => {
                let call = journal.create(genesis.clone());
                Box::pin(async move { call.await.map(Value::Stream) })
            }
            Op::Seal(epoch) => position(journal.seal(stream, epoch)),
            Op::Append(epoch, at, ref records) => {
                position(journal.append(stream, epoch, at, records.clone()))
            }
            Op::Read(from, max) => {
                let call = journal.read(stream, from, max, Duration::ZERO);
                Box::pin(async move { call.await.map(Value::Page) })
            }
            Op::Head => position(journal.head(stream)),
            Op::Trim(epoch, through) => unit(journal.trim(stream, epoch, through)),
            Op::Delete => unit(journal.delete(stream)),
        }
    }
}

fn unit(call: BoxFuture<'_, Result<()>>) -> BoxFuture<'_, Result<Value>> {
    Box::pin(async move { call.await.map(|()| Value::Unit) })
}

fn position(call: BoxFuture<'_, Result<Lsn>>) -> BoxFuture<'_, Result<Value>> {
    Box::pin(async move { call.await.map(Value::Position) })
}

pub(super) struct History {
    stream: StreamId,
    calls: Vec<Call>,
    clock: usize,
}

impl History {
    pub(super) fn new(genesis: Genesis) -> Self {
        Self {
            stream: genesis.stream_id(),
            calls: Vec::new(),
            clock: 0,
        }
    }

    pub(super) async fn round(
        &mut self,
        clients: &Clients<'_>,
        operations: impl IntoIterator<Item = (usize, Op)>,
        schedule: &mut Schedule,
    ) -> Vec<Result<Value>> {
        let stream = self.stream;
        let mut future_calls = Vec::new();
        for (client, op) in operations {
            let identity = Clients::identity(client);
            let invocation = self.clock;
            self.clock += 1;
            let future = op.call(&*clients.journals[client], stream);
            future_calls.push((identity, op, invocation, future, None));
        }

        let mut order: Vec<_> = (0..future_calls.len()).collect();
        let mut remaining = order.len();
        poll_fn(|cx| {
            schedule.shuffle(&mut order);
            for &index in &order {
                let (_, _, _, future, response) = &mut future_calls[index];
                if response.is_none()
                    && let Poll::Ready(result) = future.as_mut().poll(cx)
                {
                    *response = Some((self.clock, result));
                    self.clock += 1;
                    remaining -= 1;
                }
            }
            if remaining == 0 {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;

        future_calls
            .into_iter()
            .map(|(identity, op, invocation, _, response)| {
                let (response, result) = response.unwrap();
                self.calls.push(Call {
                    identity,
                    op,
                    invocation,
                    response,
                    result: result.clone(),
                });
                result
            })
            .collect()
    }

    pub(super) fn check(&self, name: &str) {
        assert!(
            linearizable(&self.calls, LIMITS),
            "{name}: stream {:?} has no legal order for {:#?}",
            self.stream,
            self.calls
        );
    }
}

// Each operation may linearize at any point in its interval. Pick an
// operation whose real-time predecessors are placed, step the independent
// sequential model, and backtrack when its response disagrees. Memoize dead
// ends by the placed set and model state, not by the order used to reach them.
/// Checks a single stream's history. A batch that succeeded or is unavailable
/// counts as one call per record, at most 63 in all.
///
/// An unavailable mutation may have no effect or may complete after its reply.
/// The records of a batch take effect in order, each at its own point within
/// the call, so an unavailable batch commits a prefix of its records.
pub fn linearizable(calls: &[Call], limits: Limits) -> bool {
    let (calls, previous) = per_record(calls);
    assert!(calls.len() < 64);
    let predecessors: Vec<u64> = calls
        .iter()
        .zip(&previous)
        .map(|(call, previous)| {
            let mask = previous.map_or(0, |index| 1 << index);
            calls.iter().enumerate().fold(mask, |mask, (index, other)| {
                if other.result != Err(JournalError::Unavailable)
                    && other.response < call.invocation
                {
                    mask | 1 << index
                } else {
                    mask
                }
            })
        })
        .collect();
    let mut search = Search {
        all: (1 << calls.len()) - 1,
        calls: &calls,
        predecessors,
        rejected: HashSet::new(),
        limits,
    };
    search.visit(0, Model::Absent)
}

/// Splits each succeeded or unavailable batch into one call per record, and
/// names the record call each one follows. A refused batch commits nothing,
/// so it stays one call.
fn per_record(calls: &[Call]) -> (Vec<Call>, Vec<Option<usize>>) {
    let mut split = Vec::new();
    let mut previous = Vec::new();
    for call in calls {
        let Op::Append(epoch, at, records) = &call.op else {
            split.push(call.clone());
            previous.push(None);
            continue;
        };
        let last = Lsn(at.0.saturating_add(records.len() as u64).saturating_sub(1));
        let splits = records.len() > 1
            && (call.result == Err(JournalError::Unavailable)
                || call.result == Ok(Value::Position(last)));
        if !splits {
            split.push(call.clone());
            previous.push(None);
            continue;
        }
        for (offset, record) in records.iter().enumerate() {
            let position = Lsn(at.0 + offset as u64);
            previous.push((offset > 0).then(|| split.len() - 1));
            split.push(Call {
                identity: call.identity.clone(),
                op: Op::Append(*epoch, position, vec![record.clone()]),
                invocation: call.invocation,
                response: call.response,
                result: call.result.clone().map(|_| Value::Position(position)),
            });
        }
    }
    (split, previous)
}

struct Search<'a> {
    calls: &'a [Call],
    predecessors: Vec<u64>,
    all: u64,
    rejected: HashSet<(u64, Model)>,
    limits: Limits,
}

impl Search<'_> {
    fn visit(&mut self, placed: u64, model: Model) -> bool {
        if placed == self.all {
            return true;
        }
        let key = (placed, model);
        if self.rejected.contains(&key) {
            return false;
        }
        for (index, call) in self.calls.iter().enumerate() {
            let bit = 1 << index;
            if placed & bit != 0 || self.predecessors[index] & !placed != 0 {
                continue;
            }
            if call.result == Err(JournalError::Unavailable) {
                if self.visit(placed | bit, key.1.clone()) {
                    return true;
                }
                let mut next = key.1.clone();
                if matches!(call.op, Op::Read(..) | Op::Head)
                    || next.step(&call.identity, &call.op, self.limits).is_err()
                    || next == key.1
                {
                    continue;
                }
                if self.visit(placed | bit, next) {
                    return true;
                }
                continue;
            }
            let mut next = key.1.clone();
            if !next.matches(call, self.limits) {
                continue;
            }
            if self.visit(placed | bit, next) {
                return true;
            }
        }
        self.rejected.insert(key);
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Model {
    Absent,
    Created {
        deleted: bool,
        sealed: Option<(Epoch, Identity)>,
        head: Lsn,
        floor: Lsn,
        committed: BTreeMap<Lsn, (Epoch, Bytes)>,
    },
}

impl Model {
    fn matches(&mut self, call: &Call, limits: Limits) -> bool {
        use JournalError::*;
        let Op::Read(from, max) = call.op else {
            return self.step(&call.identity, &call.op, limits) == call.result;
        };
        match self {
            Self::Absent => call.result == Err(NotFound),
            Self::Created {
                head,
                floor,
                committed,
                deleted,
                ..
            } => match &call.result {
                Ok(Value::Page(page)) => {
                    page.head <= *head
                        && page.floor <= *floor
                        && page.floor <= from
                        && page.floor.0 > 0
                        && page.floor.0 - 1 <= page.head.0
                        && page
                            .records
                            .iter()
                            .map(|(lsn, payload)| (*lsn, payload))
                            .eq(committed
                                .range(from..)
                                .take_while(|(lsn, _)| **lsn <= page.head)
                                .take(max)
                                .map(|(&lsn, (_, payload))| (lsn, payload)))
                }
                Err(Deleted) => *deleted,
                Err(Trimmed { floor: observed }) => from < *observed && *observed <= *floor,
                _ => false,
            },
        }
    }

    fn step(&mut self, caller: &Identity, op: &Op, limits: Limits) -> Result<Value> {
        use JournalError::*;
        if matches!(self, Self::Created { deleted: true, .. }) {
            return if matches!(op, Op::Delete) {
                Ok(Value::Unit)
            } else {
                Err(Deleted)
            };
        }
        if let Op::Create(genesis) = op {
            if matches!(self, Self::Absent) {
                *self = Self::Created {
                    deleted: false,
                    sealed: None,
                    head: Lsn(0),
                    floor: Lsn(1),
                    committed: BTreeMap::new(),
                };
            }
            return Ok(Value::Stream(genesis.stream_id()));
        }
        let Self::Created {
            deleted,
            sealed,
            head,
            floor,
            committed,
        } = self
        else {
            return Err(NotFound);
        };
        let fence = Fenced {
            current: sealed.as_ref().map_or(Epoch(0), |(epoch, _)| *epoch),
        };
        let conflict = Conflict { head: *head };
        match op {
            Op::Create(_) => unreachable!(),
            Op::Delete => {
                *deleted = true;
                Ok(Value::Unit)
            }
            Op::Seal(epoch) => {
                if let Some((current, owner)) = sealed.as_ref()
                    && (epoch < current || (epoch == current && caller != owner))
                {
                    return Err(fence);
                }
                *sealed = Some((*epoch, caller.clone()));
                Ok(Value::Position(*head))
            }
            Op::Append(epoch, at, records) => {
                if !sealed
                    .as_ref()
                    .is_some_and(|(current, owner)| current == epoch && owner == caller)
                {
                    return Err(fence);
                }
                if records.is_empty() {
                    return Err(conflict);
                }
                if at < floor {
                    return Err(Trimmed { floor: *floor });
                }
                if at.0 > head.0 + 1 {
                    return Err(conflict);
                }
                let max = limits.max_record_bytes;
                if records.iter().any(|record| record.len() > max) {
                    return Err(TooLarge { max });
                }
                if records.len() > MAX_APPEND_RECORDS {
                    return Err(TooLarge {
                        max: MAX_APPEND_RECORDS,
                    });
                }
                if records.iter().map(Bytes::len).sum::<usize>() > limits.max_append_bytes {
                    return Err(TooLarge {
                        max: limits.max_append_bytes,
                    });
                }
                let retained = (head.0 + 1 - at.0).min(records.len() as u64) as usize;
                for (offset, record) in records[..retained].iter().enumerate() {
                    if committed.get(&Lsn(at.0 + offset as u64)) != Some(&(*epoch, record.clone()))
                    {
                        return Err(conflict);
                    }
                }
                let bytes = committed
                    .range(*floor..)
                    .map(|(_, (_, record))| record.len() as u64)
                    .sum::<u64>();
                let added = records[retained..]
                    .iter()
                    .map(|record| record.len() as u64)
                    .sum::<u64>();
                if bytes + added > limits.stream_quota_bytes {
                    return Err(Full { floor: *floor });
                }
                for (offset, record) in records.iter().enumerate().skip(retained) {
                    let lsn = Lsn(at.0 + offset as u64);
                    committed.insert(lsn, (*epoch, record.clone()));
                    *head = lsn;
                }
                Ok(Value::Position(Lsn(at.0 + records.len() as u64 - 1)))
            }
            Op::Read(..) => unreachable!("reads use a keeper snapshot"),
            Op::Head => Ok(Value::Position(*head)),
            Op::Trim(epoch, through) => {
                if !sealed
                    .as_ref()
                    .is_some_and(|(current, owner)| current == epoch && owner == caller)
                {
                    return Err(fence);
                }
                if through > head {
                    return Err(conflict);
                }
                if through >= floor {
                    *floor = Lsn(through.0 + 1);
                }
                Ok(Value::Unit)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_append_may_complete_later_but_cannot_change_its_payload() {
        let identity = Identity::from_static("urn:logkeeper:client:1");
        let chosen = Bytes::from_static(b"chosen");
        let at = Lsn(1);
        let genesis = Genesis::new(Bytes::from_static(b"genesis"));
        let mut calls: Vec<_> = [
            (
                Op::Create(genesis.clone()),
                Ok(Value::Stream(genesis.stream_id())),
            ),
            (Op::Seal(Epoch(1)), Ok(Value::Position(Lsn(0)))),
            (
                Op::Append(Epoch(1), at, vec![chosen.clone()]),
                Err(JournalError::Unavailable),
            ),
            (Op::Head, Ok(Value::Position(Lsn(0)))),
            (Op::Head, Ok(Value::Position(at))),
            (
                Op::Read(at, 1),
                Ok(Value::Page(Page {
                    floor: at,
                    head: at,
                    records: vec![(at, chosen)],
                })),
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (op, result))| Call {
            identity: identity.clone(),
            op,
            invocation: 2 * index,
            response: 2 * index + 1,
            result,
        })
        .collect();
        assert!(linearizable(&calls, LIMITS));
        let Ok(Value::Page(page)) = &mut calls.last_mut().unwrap().result else {
            unreachable!()
        };
        page.records[0].1 = Bytes::from_static(b"other");
        assert!(
            !linearizable(&calls, LIMITS),
            "a fault cannot authorize a different record"
        );
    }

    #[test]
    fn witnesses_append_on_either_side_of_a_seal() {
        let old = Identity::from_static("urn:logkeeper:client:1");
        let new = Identity::from_static("urn:logkeeper:client:2");
        let genesis = Genesis::new(Bytes::from_static(b"genesis"));
        let mut calls: Vec<_> = [
            (
                old.clone(),
                Op::Create(genesis.clone()),
                0,
                1,
                Ok(Value::Stream(genesis.stream_id())),
            ),
            (
                old.clone(),
                Op::Seal(Epoch(1)),
                2,
                3,
                Ok(Value::Position(Lsn(0))),
            ),
            (
                new.clone(),
                Op::Seal(Epoch(2)),
                4,
                7,
                Ok(Value::Position(Lsn(1))),
            ),
            (
                old,
                Op::Append(Epoch(1), Lsn(1), vec![Bytes::from_static(b"a")]),
                5,
                6,
                Ok(Value::Position(Lsn(1))),
            ),
            (new.clone(), Op::Head, 8, 9, Ok(Value::Position(Lsn(1)))),
        ]
        .into_iter()
        .map(|(identity, op, invocation, response, result)| Call {
            identity,
            op,
            invocation,
            response,
            result,
        })
        .collect();

        // The first seal reply forces the overlapping append to go first.
        assert!(linearizable(&calls, LIMITS));
        calls[3].invocation = 8;
        calls[3].response = 9;
        calls[4].invocation = 10;
        calls[4].response = 11;
        // Identical replies become impossible once the seal returned first.
        assert!(
            !linearizable(&calls, LIMITS),
            "checker must respect real-time precedence"
        );
        calls[2].result = Ok(Value::Position(Lsn(0)));
        calls[3].result = Err(JournalError::Fenced { current: Epoch(2) });
        calls[4].result = Ok(Value::Position(Lsn(0)));
        assert!(linearizable(&calls, LIMITS));
    }

    #[test]
    fn an_unavailable_batch_may_commit_any_prefix_and_nothing_else() {
        let identity = Identity::from_static("urn:logkeeper:client:1");
        let genesis = Genesis::new(Bytes::from_static(b"genesis"));
        let records: Vec<_> = [b"a", b"b", b"c"]
            .map(|record| Bytes::from_static(record))
            .into();
        let calls = |observed: Lsn| -> Vec<Call> {
            [
                (
                    Op::Create(genesis.clone()),
                    Ok(Value::Stream(genesis.stream_id())),
                ),
                (Op::Seal(Epoch(1)), Ok(Value::Position(Lsn(0)))),
                (
                    Op::Append(Epoch(1), Lsn(1), records.clone()),
                    Err(JournalError::Unavailable),
                ),
                (Op::Head, Ok(Value::Position(observed))),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (op, result))| Call {
                identity: identity.clone(),
                op,
                invocation: 2 * index,
                response: 2 * index + 1,
                result,
            })
            .collect()
        };
        for head in 0..=3 {
            assert!(linearizable(&calls(Lsn(head)), LIMITS), "prefix of {head}");
        }
        assert!(!linearizable(&calls(Lsn(4)), LIMITS));
        // A retry of the identical batch completes it from any prefix.
        let mut retried = calls(Lsn(1));
        retried.push(Call {
            identity: identity.clone(),
            op: Op::Append(Epoch(1), Lsn(1), records.clone()),
            invocation: 8,
            response: 9,
            result: Ok(Value::Position(Lsn(3))),
        });
        assert!(linearizable(&retried, LIMITS));
        // Once record 2 is observed, another record there cannot commit.
        let mut overlapping = calls(Lsn(2));
        overlapping.push(Call {
            identity,
            op: Op::Append(Epoch(1), Lsn(2), vec![Bytes::from_static(b"x")]),
            invocation: 8,
            response: 9,
            result: Ok(Value::Position(Lsn(2))),
        });
        assert!(!linearizable(&overlapping, LIMITS), "an overlap must match");
    }
}
