//! API-v1 §5.4, the ordered append pipeline: one writer keeps several
//! appends in flight. Sends claim positions in call order, outcomes complete
//! in position order, committed outcomes form a prefix, a failure fails
//! every later append as `WriteError::for_later_append` says, and the depth
//! is bounded (EG5.1).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::{
    Lsn, Next, Pending, Record, Refusal, Unknown, UnknownCause, WriteError, WriteResult, Writer,
};

use super::support::{Q, World, hot, hot_parts, members, rec, wake};

/// The outcome of a send, refused or pending.
async fn outcome(sent: WriteResult<Pending>) -> WriteResult<Lsn> {
    sent?.await.map(|appended| appended.end)
}

/// Several appends in flight at once commit in position order, and their
/// outcomes complete in that order.
#[tokio::test(start_paused = true)]
async fn pipelined_appends_commit_in_send_order() {
    let world = World::new(Q);
    let db = world.db(901);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    // Slow keepers: every send below is claimed before the first commits.
    for keeper in members(&segment) {
        world.keepers.delay(keeper, Duration::from_millis(20));
    }
    let pending: Vec<_> = (1..=8).map(|at| writer.send(Lsn(at), vec![rec(b"x")]).unwrap()).collect();
    let mut waiting: FuturesUnordered<_> = pending
        .into_iter()
        .map(|pending| async move { (pending.at(), pending.await) })
        .collect();
    let mut completed = Vec::new();
    while let Some((at, outcome)) = waiting.next().await {
        assert_eq!(outcome.map(|appended| appended.end), Ok(at));
        completed.push(at);
    }
    assert_eq!(completed, (1..=8).map(Lsn).collect::<Vec<_>>(), "outcomes complete in position order");
    for keeper in members(&segment) {
        world.keepers.delay(keeper, Duration::ZERO);
        assert_eq!(world.keepers.state(keeper, segment.id).unwrap().accepted, Lsn(8));
    }
}

/// Every member refuses a sent batch `Fenced`: it fails definitely, and so
/// does every later batch in flight, without waiting for their answers. No
/// keeper holds any of them, and the writer refuses new sends.
#[tokio::test(start_paused = true)]
async fn a_definite_failure_fails_every_later_append_definitely() {
    let world = World::new(Q);
    let db = world.db(902);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    // The writer's own key fences at once. The head still names the
    // segment, so the head read passes and the batches are sent.
    world.log(1).fence(&segment).await.unwrap();
    let sent: Vec<_> = (2..=5).map(|at| writer.send(Lsn(at), vec![rec(b"late")])).collect();
    for sent in sent {
        assert_eq!(outcome(sent).await, Err(WriteError::Definite(Refusal::Fenced)));
    }
    for keeper in members(&segment) {
        assert_eq!(world.keepers.state(keeper, segment.id).unwrap().accepted, Lsn(1));
    }
    assert!(writer.needs_reseal());
    assert_eq!(
        writer.send(Lsn(2), vec![rec(b"again")]).err(),
        Some(WriteError::Definite(Refusal::Fenced)),
    );
}

/// A batch only one member acknowledged, the others timing out, is
/// `Unknown`; every later sent batch may be held as well, so each is
/// `Unknown(Append)` too, never definite and never committed. A reseal
/// settles them all at once, at a whole batch end.
#[tokio::test(start_paused = true)]
async fn a_timeout_is_unknown_and_so_is_every_later_sent_append() {
    let world = World::new(Q);
    let db = world.db(903);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    let pending: Vec<_> = (2..=4).map(|at| writer.send(Lsn(at), vec![rec(b"timed out")]).unwrap()).collect();
    for pending in pending {
        assert_eq!(pending.await, Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append })));
    }
    // The one member reached holds every batch: they may all be durable.
    assert_eq!(world.keepers.state(m[0], segment.id).unwrap().accepted, Lsn(4));
    assert!(writer.needs_reseal());
    assert!(matches!(writer.send(Lsn(5), vec![rec(b"after")]), Err(WriteError::Definite(_))));
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    let resealed = writer.reseal(None).await.map_err(|failed| failed.error).unwrap();
    // Each batch landed iff the recovered end reaches its last: never a
    // later batch without an earlier one.
    let end = Lsn(resealed.segment().genesis.base.0 - 1);
    assert!(end == Lsn(1) || end == Lsn(4), "the recovered end {end:?} is a batch end of the prefix");
}

/// The head moves while appends are in flight: the committed outcomes form a
/// prefix, every later one fails, and each batch claimed after the head moved
/// fails definitely `Fenced` before any keeper hears of it.
#[tokio::test(start_paused = true)]
async fn a_fence_mid_pipeline_fails_the_rest_and_sends_nothing_after_it() {
    let world = World::new(Q);
    let db = world.db(904);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    for keeper in members(&segment) {
        world.keepers.delay(keeper, Duration::from_millis(20));
    }
    let early: Vec<_> = (2..=3).map(|at| writer.send(Lsn(at), vec![rec(b"in flight")])).collect();
    // Another handle of the writer's node seals the head `Hot`: it fences
    // the segment and moves the head to a new one.
    let (_, _successor) = hot_parts(
        world
            .log(1)
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let late: Vec<_> = (4..=5).map(|at| writer.send(Lsn(at), vec![rec(b"after the move")])).collect();
    let mut outcomes = Vec::new();
    for sent in early.into_iter().chain(late) {
        outcomes.push(outcome(sent).await);
    }
    let committed = outcomes.iter().take_while(|outcome| outcome.is_ok()).count();
    assert!(outcomes[committed..].iter().all(Result::is_err), "committed outcomes are a prefix: {outcomes:?}");
    for late in &outcomes[2..] {
        assert_eq!(late, &Err(WriteError::Definite(Refusal::Fenced)));
    }
    for keeper in members(&segment) {
        world.keepers.delay(keeper, Duration::ZERO);
        assert!(world.keepers.state(keeper, segment.id).unwrap().accepted <= Lsn(3));
    }
    assert!(writer.needs_reseal());
}

/// EG5.1: at `pipeline_depth` undelivered appends `send` refuses `Busy`,
/// claiming nothing, and `ready` waits until one is delivered.
#[tokio::test(start_paused = true)]
async fn send_refuses_busy_at_the_depth_bound_and_ready_waits_for_room() {
    let mut world = World::new(Q);
    world.config.pipeline_depth = 2;
    let db = world.db(905);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    for keeper in members(&segment) {
        world.keepers.delay(keeper, Duration::from_millis(50));
    }
    let first = writer.send(Lsn(1), vec![rec(b"a")]).unwrap();
    let second = writer.send(Lsn(2), vec![rec(b"b")]).unwrap();
    assert_eq!(
        writer.send(Lsn(3), vec![rec(b"c")]).err(),
        Some(WriteError::Definite(Refusal::Busy)),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(10), writer.ready()).await.is_err(),
        "no room while both appends are undelivered",
    );
    assert_eq!(first.await.map(|appended| appended.end), Ok(Lsn(1)));
    writer.ready().await;
    // `Busy` claimed nothing: position 3 is still the next one.
    let third = writer.send(Lsn(3), vec![rec(b"c")]).unwrap();
    assert_eq!(second.await.map(|appended| appended.end), Ok(Lsn(2)));
    assert_eq!(third.await.map(|appended| appended.end), Ok(Lsn(3)));
}

/// Tasks sharing one writer take turns to send, then await their outcomes
/// concurrently: each record lands at the position its send claimed.
#[tokio::test(start_paused = true)]
async fn concurrent_sends_from_tasks_get_call_order_positions() {
    let world = World::new(Q);
    let db = world.db(906);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    let writer: Arc<Box<dyn Writer>> = Arc::new(writer);
    let next = Arc::new(tokio::sync::Mutex::new(Lsn(1)));
    let tasks: Vec<_> = (0..6u8)
        .map(|task| {
            let (writer, next) = (writer.clone(), next.clone());
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                let pending = {
                    let mut next = next.lock().await;
                    let record = Record::plain(Bytes::from(vec![task]), [task; 32]);
                    let pending = writer.send(*next, vec![record]).unwrap();
                    *next = Lsn(next.0 + 1);
                    pending
                };
                // Awaited outside the turn, so the appends overlap.
                (task, pending.at(), pending.await)
            })
        })
        .collect();
    let mut claimed = Vec::new();
    for task in tasks {
        let (task, at, outcome) = task.await.unwrap();
        assert_eq!(outcome.map(|appended| appended.end), Ok(at));
        claimed.push((at, task));
    }
    claimed.sort();
    assert_eq!(claimed.iter().map(|(at, _)| *at).collect::<Vec<_>>(), (1..=6).map(Lsn).collect::<Vec<_>>());
    let page = log.read(&segment, Lsn(1), 10).await.unwrap();
    assert_eq!(page.records.len(), 6);
    for ((at, record), (claimed_at, task)) in page.records.iter().zip(&claimed) {
        assert_eq!(at, claimed_at);
        assert_eq!(record.plain_commit, [*task; 32], "the record of the send that claimed {at:?}");
    }
}

/// The old race: two appends of one writer, the later one polled first.
/// Each head read used to precede the claim, so the later append could
/// claim first and be refused `Gap`, withdrawing a whole group commit. Each
/// now claims when called.
#[tokio::test(start_paused = true)]
async fn two_concurrent_appends_never_race_into_a_gap() {
    let world = World::new(Q);
    let db = world.db(907);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    for round in 0..4u64 {
        let at = 1 + 2 * round;
        let first = writer.send(Lsn(at), vec![rec(b"first")]).unwrap();
        let second = writer.send(Lsn(at + 1), vec![rec(b"second")]).unwrap();
        let (second, first) = tokio::join!(second, first);
        assert_eq!(first.map(|appended| appended.end), Ok(Lsn(at)));
        assert_eq!(second.map(|appended| appended.end), Ok(Lsn(at + 1)));
    }
    assert_eq!(log.query(&segment).await.unwrap().target, Lsn(8));
}
