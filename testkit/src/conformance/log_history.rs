//! Histories of the r4 log and their check (SPEC r4 §7): the export a
//! simulation or a test writes, and what `contract/replay` reads back.
//!
//! A history is a list of [`Call`]s, each with the logical times it was
//! invoked and returned at (one clock for the whole history) and its
//! [`Outcome`]. With the `serde` feature every type here serializes; one
//! call per JSON line is the export format (`version` [`VERSION`]).
//!
//! [`check`] enforces what T1 and T2 promise a client:
//! - **one winner per version**: two successful head writes of a database
//!   at the same version wrote the same value (the CAS is linearizable);
//! - **T1(a)**: an acknowledged append on a segment that a later seal
//!   replaced is at or below the end that seal recorded (a declared loss
//!   is the stated exception);
//! - **T1(b)**: acknowledged appends of one database on different
//!   segments never share a position;
//! - **T2(i)**: a fresh read answers at a cut at or above every append
//!   acknowledged before it was invoked;
//! - **T2(iii)**: a fresh read invoked after another returned answers at a
//!   cut at least as high.

use std::collections::HashMap;

use logkeeper_contract::{
    Birth,
    Appended, DbRef, EndCause, Ending, Head, HeadVersion, Heads, Lsn, Next, ReadResult, Sealed,
    Record, SegmentId, WriteError, WriteResult, Writer,
    Versioned,
};

/// The export format's version.
pub const VERSION: u8 = 20;

/// One operation on one database.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Create,
    Adopt {
        through: Lsn,
    },
    /// A seal from `expected`; `kind` is `"hot"`, `"park"`, `"reroot"`,
    /// `"moved"`, `"lost"`, `"terminal"` or `"split"`.
    Seal {
        expected: HeadVersion,
        kind: String,
    },
    Append {
        segment: SegmentId,
        at: Lsn,
        count: u64,
    },
    /// A fresh read (SPEC r4 §4.1).
    Fresh,
}

/// What a call returned.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A head write that took effect: create, adopt or seal.
    Head(Versioned<Head>),
    /// An acknowledged append: its last position.
    Appended(Lsn),
    /// A fresh read answered at this cut.
    Cut(Lsn),
    /// A refusal or an unknown outcome (a read's refusal is `Definite`).
    Failed(WriteError),
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub invoked: u64,
    pub returned: u64,
    pub db: DbRef,
    pub op: Op,
    pub outcome: Outcome,
}

/// The position a head value records (`Head::recorded`).
fn recorded(head: &Head) -> Lsn {
    head.recorded()
}

/// Checks a history. Returns every violation found.
pub fn check(calls: &[Call]) -> Result<(), Vec<String>> {
    let mut violations = Vec::new();
    let mut by_db: HashMap<&DbRef, Vec<&Call>> = HashMap::new();
    for call in calls {
        if call.returned < call.invoked {
            violations.push(format!("{call:?} returned before it was invoked"));
        }
        by_db.entry(&call.db).or_default().push(call);
    }
    for (db, calls) in by_db {
        check_db(db, &calls, &mut violations);
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

fn check_db(db: &DbRef, calls: &[&Call], violations: &mut Vec<String>) {
    // One winner per version.
    let mut heads: HashMap<HeadVersion, &Versioned<Head>> = HashMap::new();
    for call in calls {
        if let Outcome::Head(written) = &call.outcome {
            match heads.get(&written.version) {
                Some(other) if *other != written => violations.push(format!(
                    "{db:?}: two head values at version {:?}",
                    written.version
                )),
                _ => {
                    heads.insert(written.version, written);
                }
            }
        }
    }
    // The end each replaced segment was sealed at.
    let mut ends: HashMap<SegmentId, Lsn> = HashMap::new();
    for call in calls {
        if let (Op::Seal { expected, .. }, Outcome::Head(written)) = (&call.op, &call.outcome)
            && let Some(Head::Hot { segment, .. }) = heads.get(expected).map(|head| &head.value)
            && !matches!(
                written.value,
                Head::End {
                    cause: EndCause::Lost { .. },
                    ..
                }
            )
        {
            ends.insert(*segment, recorded(&written.value));
        }
    }
    let acked: Vec<(&Call, SegmentId, Lsn, Lsn)> = calls
        .iter()
        .filter_map(|call| match (&call.op, &call.outcome) {
            (Op::Append { segment, at, .. }, Outcome::Appended(end)) if *end >= *at => {
                Some((*call, *segment, *at, *end))
            }
            _ => None,
        })
        .collect();
    // T1(a).
    for (call, segment, _, end) in &acked {
        if let Some(sealed) = ends.get(segment)
            && sealed < end
        {
            violations.push(format!(
                "{db:?}: append acknowledged through {end:?} on {segment} was lost: \
                 the seal recorded {sealed:?} ({call:?})"
            ));
        }
    }
    // T1(b).
    for (i, (_, s1, a1, e1)) in acked.iter().enumerate() {
        for (_, s2, a2, e2) in &acked[i + 1..] {
            if s1 != s2 && a1 <= e2 && a2 <= e1 {
                violations.push(format!(
                    "{db:?}: segments {s1} and {s2} both acknowledged positions in \
                     [{a1:?}, {e1:?}] and [{a2:?}, {e2:?}]"
                ));
            }
        }
    }
    // T2(i) and T2(iii).
    let fresh: Vec<(&Call, Lsn)> = calls
        .iter()
        .filter_map(|call| match (&call.op, &call.outcome) {
            (Op::Fresh, Outcome::Cut(cut)) => Some((*call, *cut)),
            _ => None,
        })
        .collect();
    for (read, cut) in &fresh {
        for (append, _, _, end) in &acked {
            if append.returned < read.invoked && end > cut {
                violations.push(format!(
                    "{db:?}: fresh read at {cut:?} misses an append acknowledged \
                     through {end:?} before it began"
                ));
            }
        }
        for (earlier, earlier_cut) in &fresh {
            if earlier.returned < read.invoked && earlier_cut > cut {
                violations.push(format!(
                    "{db:?}: fresh read at {cut:?} after one that answered at {earlier_cut:?}"
                ));
            }
        }
    }
}

/// Records calls against a log's [`Heads`] and [`Writer`]s with one logical clock.
#[derive(Default)]
pub struct Recorder {
    clock: std::sync::atomic::AtomicU64,
    calls: std::sync::Mutex<Vec<Call>>,
}

impl Recorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The next logical time.
    pub fn tick(&self) -> u64 {
        self.clock.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    /// Records one call invoked at `invoked` that returned now.
    pub fn record(&self, invoked: u64, db: &DbRef, op: Op, outcome: Outcome) {
        let returned = self.tick();
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Call {
                invoked,
                returned,
                db: db.clone(),
                op,
                outcome,
            });
    }

    /// The history so far.
    pub fn calls(&self) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn head(result: &WriteResult<Versioned<Head>>) -> Outcome {
        match result {
            Ok(head) => Outcome::Head(head.clone()),
            Err(error) => Outcome::Failed(error.clone()),
        }
    }

    fn sealed(result: &WriteResult<Sealed>) -> Outcome {
        match result {
            Ok(sealed) => Outcome::Head(sealed.head().clone()),
            Err(error) => Outcome::Failed(error.clone()),
        }
    }

    pub async fn birth_empty(
        &self,
        log: &dyn Heads,
        db: &DbRef,
        root: bytes::Bytes,
    ) -> WriteResult<Versioned<Head>> {
        let invoked = self.tick();
        let result = log.birth(db, Birth::empty(db.db, root)).await;
        self.record(invoked, db, Op::Create, Self::head(&result));
        result
    }

    pub async fn seal(
        &self,
        log: &dyn Heads,
        db: &DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> WriteResult<Sealed> {
        let kind = match &next {
            Next::Hot { .. } => "hot",
            Next::Park { .. } => "park",
            Next::Reroot { .. } => "reroot",
            Next::End(Ending::Moved { .. }) => "moved",
            Next::End(Ending::Lost { .. }) => "lost",
            Next::End(Ending::Terminal { .. }) => "terminal",
            Next::End(Ending::Split { .. }) => "split",
        }
        .to_owned();
        let invoked = self.tick();
        let result = log.seal(db, expected, next).await;
        self.record(
            invoked,
            db,
            Op::Seal { expected, kind },
            Self::sealed(&result),
        );
        result
    }

    pub async fn append(
        &self,
        writer: &dyn Writer,
        at: Lsn,
        records: Vec<Record>,
    ) -> WriteResult<Appended> {
        let segment = writer.segment();
        let op = Op::Append {
            segment: segment.id,
            at,
            count: records.len() as u64,
        };
        let invoked = self.tick();
        let result = async { writer.send(at, records)?.await }.await;
        let outcome = match &result {
            Ok(appended) => Outcome::Appended(appended.end),
            Err(error) => Outcome::Failed(error.clone()),
        };
        self.record(invoked, segment.db(), op, outcome);
        result
    }

    /// Records a fresh read: `read` returns the cut it answered at.
    pub async fn fresh<F>(&self, db: &DbRef, read: F) -> ReadResult<Lsn>
    where
        F: std::future::Future<Output = ReadResult<Lsn>>,
    {
        let invoked = self.tick();
        let result = read.await;
        let outcome = match &result {
            Ok(cut) => Outcome::Cut(*cut),
            Err(error) => Outcome::Failed(error.clone().into()),
        };
        self.record(invoked, db, Op::Fresh, outcome);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryLog;
    use logkeeper_contract::{CellId, DbId, PoolId, SegmentReads, SegmentRef};

    fn db() -> DbRef {
        DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(1),
        }
    }

    #[test]
    fn a_reference_history_checks_and_a_doctored_one_does_not() {
        crate::test_support::block_on(history());
    }

    async fn history() {
        let world = MemoryLog::world(std::time::Duration::from_millis(50));
        let log = MemoryLog::handle(
            &world,
            [1; 32],
            logkeeper_contract::NodeId(1),
            CellId::new("c").unwrap(),
            PoolId::new("p").unwrap(),
            std::sync::Arc::new(logkeeper_contract::NoRoots),
        );
        let recorder = Recorder::new();
        let db = db();
        let cold = recorder
            .birth_empty(&log, &db, bytes::Bytes::from_static(b"r"))
            .await
            .unwrap();
        let (hot, writer) = recorder
            .seal(&log, &db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap()
            .into_parts();
        let writer = writer.unwrap();
        let segment: SegmentRef = writer.segment().clone();
        recorder
            .append(writer.as_ref(), Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])])
            .await
            .unwrap();
        recorder
            .fresh(&db, async {
                let query = SegmentReads::query(&log, &segment).await?;
                Ok(query.target)
            })
            .await
            .unwrap();
        recorder
            .seal(&log, &db, hot.version, Next::Hot { checkpoint: None })
            .await
            .unwrap();
        let calls = recorder.calls();
        assert_eq!(check(&calls), Ok(()));

        // A seal that recorded an end below an acknowledged append.
        let mut lost = calls.clone();
        if let Outcome::Head(written) = &mut lost.last_mut().unwrap().outcome
            && let Head::Hot { genesis, .. } = &mut written.value
        {
            genesis.base = Lsn(1);
        }
        assert!(check(&lost).is_err());

        // A fresh read below an append acknowledged before it began.
        let mut stale = calls;
        for call in &mut stale {
            if call.op == Op::Fresh {
                call.outcome = Outcome::Cut(Lsn(0));
            }
        }
        assert!(check(&stale).is_err());
    }
}
