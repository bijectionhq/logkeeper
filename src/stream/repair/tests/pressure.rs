//! Foreground traffic and live repair share one bounded reply direction.

use journal_history::History;
use serde::Serialize;
use serde_json::json;
use tokio::{sync::Semaphore, time::Instant};

use super::*;

const PIPE_CAPACITY: usize = 2;
const SERVICE_WINDOW: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LaneWork {
    Repair,
    Foreground,
}

#[derive(Clone, Copy, Default, Serialize)]
struct Work {
    maximum_queued_replies: usize,
    overflowed_replies: usize,
    foreground_delivered: usize,
    repair_delivered: usize,
    repair_sync_requests: usize,
    repair_sync_request_bytes: usize,
}

struct ReplyPipe {
    inner: Arc<dyn Transport>,
    keeper: KeeperId,
    repairing: StreamId,
    foreground: StreamId,
    capacity: Semaphore,
    pause_repair: Mutex<Option<oneshot::Receiver<()>>>,
    pause_foreground: Mutex<Option<oneshot::Receiver<()>>>,
    reached: mpsc::UnboundedSender<LaneWork>,
    work: Mutex<Work>,
}

impl Transport for ReplyPipe {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            if matches!(&request, Request::Sync { stream, .. } if *stream == self.repairing) {
                let size = crate::stream::codec::encode_request(&request)
                    .unwrap()
                    .len();
                let mut work = self.work.lock();
                work.repair_sync_requests += 1;
                work.repair_sync_request_bytes += size;
            }
            let class = if keeper == self.keeper {
                match &request {
                    Request::Check {
                        stream,
                        epoch: Epoch(0),
                    } if *stream == self.repairing => Some(LaneWork::Repair),
                    Request::Read { stream, .. } if *stream == self.foreground => {
                        Some(LaneWork::Foreground)
                    }
                    _ => None,
                }
            } else {
                None
            };
            let reply = self.inner.call(keeper, request).await?;
            let Some(class) = class else { return Ok(reply) };
            // Only the keeper-to-client direction is constrained. The keeper has
            // already served the request when its response reaches the pipe.
            let Ok(_slot) = self.capacity.try_acquire() else {
                self.work.lock().overflowed_replies += 1;
                return Err(TransportError::TimedOut);
            };
            {
                let mut work = self.work.lock();
                work.maximum_queued_replies = work
                    .maximum_queued_replies
                    .max(PIPE_CAPACITY - self.capacity.available_permits());
            }
            let pause = match class {
                LaneWork::Repair => self.pause_repair.lock().take(),
                LaneWork::Foreground => self.pause_foreground.lock().take(),
            };
            if let Some(pause) = pause {
                self.reached.send(class).unwrap();
                pause.await.unwrap();
            }
            let mut work = self.work.lock();
            match class {
                LaneWork::Repair => work.repair_delivered += 1,
                LaneWork::Foreground => work.foreground_delivered += 1,
            }
            Ok(reply)
        })
    }
}

fn read(stream: StreamId, from: Lsn) -> Request {
    Request::Read {
        stream,
        from,
        max: 1,
        wait_ms: 0,
    }
}

#[tokio::test]
async fn bounded_reply_direction_serves_foreground_and_eligible_repair() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1).zones(ZONES).seed(51))
        .await
        .unwrap();
    let original = cluster.journal(HARNESS_PRINCIPAL).unwrap();
    let observer = cluster.journal(APP).unwrap();
    let [lost, keeper, second] = cluster.anchor().ensemble().map(|member| member.keeper);
    let replacement = cluster.spares()[0];
    let mut journal = JournalChain::new(cluster.anchor());
    let (authority, _) = original
        .verified_authority(cluster.anchor().stream())
        .await
        .unwrap();
    for link in &authority.journal {
        journal.extend(&link).unwrap();
    }
    let genesis = |nonce, ids: [KeeperId; 3]| {
        journal_history::genesis(
            cluster.anchor().journal(),
            &Identity::from_static(HARNESS_PRINCIPAL),
            nonce,
            journal.chain().checkpoint().index,
            &ids.map(|keeper| journal.roster_tip().get(keeper).unwrap().member),
        )
    };
    let repairing = original
        .create(genesis(211, [lost, keeper, second]))
        .await
        .unwrap();
    let foreground = original
        .create(genesis(212, [keeper, second, replacement]))
        .await
        .unwrap();
    let old = Bytes::from_static(b"recoverable-by-audited-core");
    let ordinary = Bytes::from_static(b"ordinary-before-pressure");
    for (stream, bytes) in [(repairing, old.clone()), (foreground, ordinary.clone())] {
        assert_eq!(original.seal(stream, E1).await, Ok(Lsn(0)));
        assert_eq!(
            original.append(stream, E1, Lsn(1), vec![bytes]).await,
            Ok(Lsn(1))
        );
    }
    let original_proof = observer.inclusion(repairing, Lsn(1), Lsn(1)).await.unwrap();
    let original_leaf = *original_proof.verify(cluster.anchor()).unwrap();
    cluster.stop(lost).await.unwrap();

    let (release_repair, pause_repair) = oneshot::channel();
    let (release_foreground, pause_foreground) = oneshot::channel();
    let (reached, mut arrivals) = mpsc::unbounded_channel();
    let pipe = Arc::new(ReplyPipe {
        inner: cluster.transport(HARNESS_PRINCIPAL).unwrap(),
        keeper,
        repairing,
        foreground,
        capacity: Semaphore::new(PIPE_CAPACITY),
        pause_repair: Mutex::new(Some(pause_repair)),
        pause_foreground: Mutex::new(Some(pause_foreground)),
        reached,
        work: Mutex::default(),
    });
    let users = Writer::new(pipe.clone(), cluster.keepers(), cluster.anchor().clone()).unwrap();
    let foreground_epoch = Epoch(5);
    assert_eq!(users.seal(foreground, foreground_epoch).await, Ok(Lsn(1)));
    let repair_writer =
        Writer::new(pipe.clone(), cluster.keepers(), cluster.anchor().clone()).unwrap();
    let repairer = Repairer::new(
        pipe.clone(),
        repair_writer,
        cluster.keepers(),
        Duration::ZERO,
    )
    .with_concurrency(NonZeroUsize::new(1).unwrap());

    // Establish the exact data and two eligible, usable routes independently
    // before starting clock time for the production repair and its foreground rival.
    let independent = cluster.transport(APP).unwrap();
    for member in [keeper, second] {
        let check = Request::Check {
            stream: repairing,
            epoch: Epoch(0),
        };
        assert!(
            matches!(independent.call(member, check).await, Ok(Reply::Checked(view)) if view.head == Lsn(1))
        );
        assert!(
            matches!(independent.call(member, read(repairing, Lsn(1))).await,
            Ok(Reply::Records { records, .. }) if records == [(Lsn(1), old.clone())])
        );
    }
    let started = Instant::now();
    let deadline = started + SERVICE_WINDOW;
    let pass = tokio::spawn(async move { repairer.repair(lost, &[]).await });
    assert_eq!(
        tokio::time::timeout_at(deadline, arrivals.recv())
            .await
            .unwrap(),
        Some(LaneWork::Repair)
    );

    let pending = tokio::spawn({
        let pipe = pipe.clone();
        async move { pipe.call(keeper, read(foreground, Lsn(1))).await }
    });
    assert_eq!(
        tokio::time::timeout_at(deadline, arrivals.recv())
            .await
            .unwrap(),
        Some(LaneWork::Foreground)
    );
    assert_eq!(pipe.capacity.available_permits(), 0);
    assert_eq!(
        tokio::time::timeout_at(deadline, pipe.call(keeper, read(foreground, Lsn(1))))
            .await
            .unwrap(),
        Err(TransportError::TimedOut)
    );
    release_foreground.send(()).unwrap();
    assert!(
        matches!(tokio::time::timeout_at(deadline, pending).await.unwrap().unwrap(),
        Ok(Reply::Records { records, .. }) if records == [(Lsn(1), ordinary)])
    );
    assert_eq!(pipe.capacity.available_permits(), 1);
    assert!(!pass.is_finished());

    let mut prior = Instant::now();
    let mut max_service_gap = Duration::ZERO;
    for position in 2..=4 {
        let at = Lsn(position);
        let fresh = Bytes::from(format!("ordinary-during-repair-{position}"));
        assert_eq!(
            tokio::time::timeout_at(
                deadline,
                users.append(foreground, foreground_epoch, at, vec![fresh.clone()])
            )
            .await
            .unwrap(),
            Ok(at)
        );
        assert_eq!(
            tokio::time::timeout_at(deadline, observer.read(foreground, at, 1, Duration::ZERO))
                .await
                .unwrap()
                .unwrap()
                .records,
            [(at, fresh)]
        );
        assert!(!pass.is_finished());
        max_service_gap = max_service_gap.max(prior.elapsed());
        prior = Instant::now();
    }
    let foreground_elapsed = started.elapsed();
    release_repair.send(()).unwrap();
    let report = tokio::time::timeout_at(deadline, pass)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(outcome(&report, repairing), Outcome::Reconfigured { .. }),
        "{report:?}"
    );
    let repaired = tokio::time::timeout_at(deadline, observer.inclusion(repairing, Lsn(1), Lsn(1)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(repaired.verify(cluster.anchor()).unwrap(), &original_leaf);
    assert_eq!(repaired.cut.root(), original_proof.cut.root());
    assert_eq!(pipe.capacity.available_permits(), PIPE_CAPACITY);

    let work = *pipe.work.lock();
    assert_eq!(work.maximum_queued_replies, PIPE_CAPACITY);
    assert_eq!(work.overflowed_replies, 1);
    assert_eq!(work.foreground_delivered, 1);
    assert!(work.repair_delivered >= 1);
    assert!((1..=8).contains(&work.repair_sync_requests));
    assert!((1..=4096).contains(&work.repair_sync_request_bytes));
    eprintln!(
        "DST_RESULT {}",
        json!({
            "schema_version": 1, "suite": "logkeeper-repair-pressure", "status": "passed", "seed_first": 0, "seed_count": 1, "fixture_seed": 51,
            "coverage": {"observed_recoverable_core": 1, "bounded_reply_direction_saturated": 1,
                "foreground_advanced_while_repair_paused": 1, "repair_converged_with_matching_certified_leaf": 1,
                "reply_capacity_released": 1},
            "foreground_elapsed_ms": foreground_elapsed.as_millis(), "repair_elapsed_ms": started.elapsed().as_millis(),
            "foreground_commits": 3, "maximum_foreground_service_gap_ms": max_service_gap.as_millis(),
            "repair_work": work,
        })
    );
}
