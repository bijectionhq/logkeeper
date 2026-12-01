//! The repairer on the public harness's in-memory cluster
//! (`writer-driven-endgame.md`, sections 5.6 and 5.7).

use std::{collections::BTreeMap, num::NonZeroUsize, sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::{BoxFuture, Journal, JournalError};
use journal_history::JournalChain;
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};

use super::{Gauges, Outcome, Repairer, Report};
use crate::stream::{
    testing::{Cluster, HARNESS_PRINCIPAL, Options},
    wire::*,
    writer::Writer,
};

const APP: &str = "urn:logkeeper:client:app";
const E1: Epoch = Epoch(1);
/// A zone per keeper, so that any keeper outside a stream's ensemble can
/// replace any of its members.
const ZONES: [&str; 5] = ["a", "b", "c", "d", "e"];

/// A fresh stream on `writer` sealed at epoch 1 with one record.
async fn stream_with_record(writer: &Writer) -> StreamId {
    let genesis = writer.genesis().await.unwrap();
    let stream = writer.create(genesis).await.unwrap();
    assert_eq!(writer.seal(stream, E1).await, Ok(Lsn(0)));
    let record = Bytes::from_static(b"record");
    assert_eq!(
        writer.append(stream, E1, Lsn(1), vec![record]).await,
        Ok(Lsn(1))
    );
    stream
}

fn repairer(cluster: &Cluster, idle_after: Duration) -> Repairer {
    let transport = cluster.transport(HARNESS_PRINCIPAL).unwrap();
    let writer = cluster.journal(HARNESS_PRINCIPAL).unwrap();
    Repairer::new(transport, writer, cluster.keepers(), idle_after)
}

fn outcome(report: &Report, stream: StreamId) -> &Outcome {
    report
        .outcomes
        .iter()
        .find_map(|(listed, outcome)| (*listed == stream).then_some(outcome))
        .unwrap_or_else(|| panic!("{stream:?} is not in {report:?}"))
}

struct GatedListing {
    inner: Arc<dyn Transport>,
    paused: KeeperId,
    gate: Mutex<Option<oneshot::Receiver<()>>>,
    started: mpsc::UnboundedSender<KeeperId>,
}

impl Transport for GatedListing {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            if matches!(request, Request::List { .. }) {
                self.started.send(keeper).unwrap();
                if keeper == self.paused {
                    let gate = self.gate.lock().take().unwrap();
                    gate.await.unwrap();
                    return Err(TransportError::Unreachable);
                }
            }
            self.inner.call(keeper, request).await
        })
    }
}

#[tokio::test]
async fn repair_reports_an_incomplete_listing_and_discovers_other_copies() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1))
        .await
        .unwrap();
    let [lost, paused, healthy, _]: [_; 4] = cluster.keepers().try_into().unwrap();
    let writer = cluster.journal(HARNESS_PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(1)).await.unwrap();
    cluster.stop(lost).await.unwrap();

    let (release, wait) = oneshot::channel();
    let (started, mut starts) = mpsc::unbounded_channel();
    let transport = Arc::new(GatedListing {
        inner: cluster.transport(HARNESS_PRINCIPAL).unwrap(),
        paused,
        gate: Mutex::new(Some(wait)),
        started,
    });
    let writer = Writer::new(
        transport.clone(),
        cluster.keepers(),
        cluster.anchor().clone(),
    )
    .unwrap();
    let repairer = Repairer::new(transport, writer, cluster.keepers(), Duration::ZERO)
        .with_concurrency(NonZeroUsize::new(2).unwrap());
    let pass = tokio::spawn(async move { repairer.repair(lost, &[]).await });

    let mut listing = tokio::time::timeout(Duration::from_secs(2), async {
        [starts.recv().await.unwrap(), starts.recv().await.unwrap()]
    })
    .await
    .unwrap();
    listing.sort_unstable();
    let mut expected = [paused, healthy];
    expected.sort_unstable();
    assert_eq!(listing, expected);
    release.send(()).unwrap();

    let report = pass.await.unwrap();
    assert_eq!(report.incomplete_listings, [paused]);
    assert_eq!(Gauges::of(1, [&report]).incomplete_listings, 1);
    assert!(matches!(
        outcome(&report, stream),
        Outcome::Reconfigured { .. }
    ));
}

/// Hold the first idle probe of selected streams while the real keepers serve
/// other requests. If configured, hold the first discard to an offline keeper.
struct GatedRepair {
    inner: Arc<dyn Transport>,
    probes: Mutex<BTreeMap<StreamId, oneshot::Receiver<()>>>,
    started: mpsc::UnboundedSender<StreamId>,
    departing: KeeperId,
    discard: Mutex<Option<oneshot::Receiver<()>>>,
    discard_attempts: mpsc::UnboundedSender<StreamId>,
    active: Option<StreamId>,
    unverified: Option<StreamId>,
}

impl Transport for GatedRepair {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            match &request {
                Request::Check {
                    stream,
                    epoch: Epoch(0),
                } => {
                    let gate = self.probes.lock().remove(stream);
                    if gate.is_some() || self.active == Some(*stream) {
                        self.started.send(*stream).unwrap();
                    }
                    if let Some(gate) = gate {
                        gate.await.unwrap();
                    }
                    let mut reply = self.inner.call(keeper, request.clone()).await?;
                    if let (Some(active), Reply::Checked(view)) = (self.active, &mut reply) {
                        view.idle_ms = if active == *stream { 0 } else { u64::MAX };
                    }
                    return Ok(reply);
                }
                Request::Discard { stream, .. } if self.departing == keeper => {
                    self.discard_attempts.send(*stream).unwrap();
                    let gate = self.discard.lock().take();
                    if let Some(gate) = gate {
                        gate.await.unwrap();
                        return Err(TransportError::Unreachable);
                    }
                }
                Request::Chain { stream, .. } if self.unverified == Some(*stream) => {
                    return Err(TransportError::Unreachable);
                }
                _ => {}
            }
            self.inner.call(keeper, request).await
        })
    }
}

async fn next_stream(events: &mut mpsc::UnboundedReceiver<StreamId>) -> StreamId {
    tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .expect("the repair pass stalled")
        .unwrap()
}

#[tokio::test]
async fn bounded_repair_keeps_other_streams_moving_during_a_slow_probe_and_discard() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1))
        .await
        .unwrap();
    let writer = cluster.journal(HARNESS_PRINCIPAL).unwrap();
    let mut streams = vec![cluster.anchor().stream()];
    for nonce in 1..=4 {
        streams.push(writer.create(cluster.genesis(nonce)).await.unwrap());
    }
    streams.sort_unstable();
    let lost = cluster.keepers()[0];
    cluster.stop(lost).await.unwrap();

    let mut releases = BTreeMap::new();
    let probes = streams
        .iter()
        .map(|&stream| {
            let (release, wait) = oneshot::channel();
            releases.insert(stream, release);
            (stream, wait)
        })
        .collect();
    let (started, mut starts) = mpsc::unbounded_channel();
    let (discard_attempts, mut attempts) = mpsc::unbounded_channel();
    let (release_discard, wait_discard) = oneshot::channel();
    let transport = Arc::new(GatedRepair {
        inner: cluster.transport(HARNESS_PRINCIPAL).unwrap(),
        probes: Mutex::new(probes),
        started,
        departing: lost,
        discard: Mutex::new(Some(wait_discard)),
        discard_attempts,
        active: None,
        unverified: None,
    });
    let writer = Writer::new(
        transport.clone(),
        cluster.keepers(),
        cluster.anchor().clone(),
    )
    .unwrap();
    let repairer = Repairer::new(transport, writer, cluster.keepers(), Duration::ZERO)
        .with_concurrency(NonZeroUsize::new(2).unwrap());
    let pass = tokio::spawn(async move { repairer.repair(lost, &[]).await });

    assert_eq!(next_stream(&mut starts).await, streams[0]);
    assert_eq!(next_stream(&mut starts).await, streams[1]);
    assert!(
        starts.try_recv().is_err(),
        "a third probe exceeded the bound"
    );
    releases.remove(&streams[1]).unwrap().send(()).unwrap();
    // A freed slot takes the next stream even with the first probe blocked.
    assert_eq!(next_stream(&mut starts).await, streams[2]);
    releases.remove(&streams[0]).unwrap().send(()).unwrap();
    assert_eq!(next_stream(&mut attempts).await, streams[1]);
    assert!(
        starts.try_recv().is_err(),
        "discard exceeded the stream bound"
    );

    // The unanswered discard holds one slot. Other streams keep using the other.
    for pair in streams[2..].windows(2) {
        releases.remove(&pair[0]).unwrap().send(()).unwrap();
        assert_eq!(next_stream(&mut starts).await, pair[1]);
        assert!(attempts.try_recv().is_err(), "discard requests overlapped");
    }
    releases
        .remove(streams.last().unwrap())
        .unwrap()
        .send(())
        .unwrap();
    release_discard.send(()).unwrap();
    let report = pass.await.unwrap();
    assert!(
        attempts.try_recv().is_err(),
        "discard retried a silent keeper"
    );
    assert_eq!(report.listed, streams.len());
    assert_eq!(report.discarded, 0);
    assert_eq!(report.pending(), 0);
    assert_eq!(
        report
            .outcomes
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        streams
    );
    assert!(
        report
            .outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Outcome::Reconfigured { .. }))
    );
}

#[tokio::test]
async fn a_round_owns_each_stream_once_and_keeps_separate_keeper_reports() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(2).zones(ZONES).seed(1))
        .await
        .unwrap();
    let writer = cluster.journal(HARNESS_PRINCIPAL).unwrap();
    let [first, second] = cluster.spares().try_into().unwrap();
    let [a, b, _] = cluster.anchor().ensemble().map(|member| member.keeper);
    let mut journal = JournalChain::new(cluster.anchor());
    let (authority, _) = writer
        .verified_authority(cluster.anchor().stream())
        .await
        .unwrap();
    for link in authority.journal {
        journal.extend(&link).unwrap();
    }
    let genesis = |nonce, keepers: [KeeperId; 3]| {
        journal_history::genesis(
            cluster.anchor().journal(),
            &Identity::from_static(HARNESS_PRINCIPAL),
            nonce,
            journal.chain().checkpoint().index,
            &keepers.map(|keeper| journal.roster_tip().get(keeper).unwrap().member),
        )
    };
    let shared = writer.create(genesis(1, [first, second, a])).await.unwrap();
    let fast = (2..=256)
        .map(|nonce| genesis(nonce, [second, a, b]))
        .find(|genesis| genesis.stream_id() > shared)
        .unwrap();
    let fast = writer.create(fast).await.unwrap();
    let failed = writer.create(genesis(300, [second, a, b])).await.unwrap();
    cluster.stop(first).await.unwrap();

    let (started, mut starts) = mpsc::unbounded_channel();
    let (discard_attempts, mut attempts) = mpsc::unbounded_channel();
    let (release_shared, wait_shared) = oneshot::channel();
    let transport = Arc::new(GatedRepair {
        inner: cluster.transport(HARNESS_PRINCIPAL).unwrap(),
        probes: Mutex::new(BTreeMap::from([(shared, wait_shared)])),
        started,
        departing: second,
        discard: Mutex::new(None),
        discard_attempts,
        active: Some(shared),
        unverified: Some(failed),
    });
    let writer = Writer::new(
        transport.clone(),
        cluster.keepers(),
        cluster.anchor().clone(),
    )
    .unwrap();
    let repairer = Repairer::new(
        transport,
        writer,
        cluster.keepers(),
        Duration::from_millis(1),
    )
    .with_concurrency(NonZeroUsize::new(2).unwrap());
    let lost = [first, second];
    let pass = tokio::spawn(async move { repairer.repair_lost(&lost, &lost).await });

    assert_eq!(next_stream(&mut starts).await, shared);
    assert_eq!(next_stream(&mut attempts).await, fast);
    assert!(
        starts.try_recv().is_err(),
        "a second owner probed the shared stream"
    );
    release_shared.send(()).unwrap();
    assert_eq!(next_stream(&mut starts).await, shared);
    let [first_report, second_report]: [Report; 2] = pass.await.unwrap().try_into().unwrap();
    assert_eq!(first_report.listed, 1);
    assert_eq!(first_report.outcomes, [(shared, Outcome::Active)]);
    assert_eq!(first_report.discarded, 0);
    assert_eq!(second_report.listed, 3);
    assert_eq!(outcome(&second_report, shared), &Outcome::Active);
    assert!(matches!(
        outcome(&second_report, fast),
        Outcome::Reconfigured { .. }
    ));
    assert!(
        matches!(outcome(&second_report, failed), Outcome::Failed(reason) if reason.starts_with("chain: "))
    );
    assert_eq!(second_report.discarded, 1);
    assert_eq!(Gauges::of(2, [&first_report, &second_report]).pending, 3);
}

#[tokio::test]
async fn repeated_repair_passes_serve_new_work_despite_an_unreadable_chain() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1).zones(ZONES).seed(8))
        .await.unwrap();
    let original = cluster.journal(HARNESS_PRINCIPAL).unwrap();
    let mut candidates: Vec<_> = (1..=4).map(|nonce| cluster.genesis(nonce)).collect();
    candidates.sort_by_key(|genesis| genesis.stream_id());
    let failed = original.create(candidates.remove(0)).await.unwrap();
    let lost = original.ensemble(failed).await.unwrap()[0];
    cluster.stop(lost).await.unwrap();

    let (started, _starts) = mpsc::unbounded_channel();
    let (discard_attempts, _attempts) = mpsc::unbounded_channel();
    let transport = Arc::new(GatedRepair {
        inner: cluster.transport(HARNESS_PRINCIPAL).unwrap(),
        probes: Mutex::default(),
        started,
        departing: lost,
        discard: Mutex::new(None),
        discard_attempts,
        active: None,
        unverified: Some(failed),
    });
    let writer = Writer::new(transport.clone(), cluster.keepers(), cluster.anchor().clone()).unwrap();
    let repairer = Repairer::new(transport, writer, cluster.keepers(), Duration::ZERO)
        .with_concurrency(NonZeroUsize::new(1).unwrap());
    for (index, genesis) in candidates.into_iter().enumerate() {
        let fresh = original.create(genesis).await.unwrap();
        assert!(failed < fresh);
        assert_eq!(original.seal(fresh, E1).await, Ok(Lsn(0)));
        let record = Bytes::from(format!("repair-pass-{index}"));
        assert_eq!(original.append(fresh, E1, Lsn(1), vec![record.clone()]).await, Ok(Lsn(1)));
        let report = tokio::time::timeout(Duration::from_secs(3), repairer.repair(lost, &[]))
            .await.unwrap_or_else(|_| panic!("eligible stream {fresh:?} missed repair pass {index}"));
        assert!(matches!(outcome(&report, failed), Outcome::Failed(reason) if reason.starts_with("chain: ")));
        assert!(matches!(outcome(&report, fresh), Outcome::Reconfigured { .. }));
        let independent = cluster.journal(APP).unwrap();
        let page = independent.read(fresh, Lsn(1), 1, Duration::ZERO).await.unwrap();
        assert_eq!(page.records, [(Lsn(1), record)]);
    }
}

/// Hides every `Check` under an epoch that `survivor` would answer, as if it
/// dropped out between the repairer's idle probe and its change.
struct Blind {
    inner: Arc<dyn Transport>,
    survivor: KeeperId,
}

impl Transport for Blind {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        if keeper == self.survivor
            && matches!(request, Request::Check { epoch, .. } if epoch != Epoch(0))
        {
            return Box::pin(async { Err(TransportError::Unreachable) });
        }
        self.inner.call(keeper, request)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_is_repaired_only_once_its_keepers_report_it_idle() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1).zones(ZONES))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with_record(&writer).await;
    let lost = writer.ensemble(stream).await.unwrap()[0];
    cluster.stop(lost).await.unwrap();

    // The live writer touched the stream just now: the repairer leaves it,
    // and the writer is not fenced.
    let report = repairer(&cluster, Duration::from_secs(3600))
        .repair(lost, &[])
        .await;
    assert_eq!(outcome(&report, stream), &Outcome::Active);
    assert!(report.pending() >= 1, "{report:?}");
    assert_eq!(
        writer
            .append(stream, E1, Lsn(2), vec![Bytes::from_static(b"still live")])
            .await,
        Ok(Lsn(2))
    );

    // Once the stream has been quiet for the threshold, the repairer seals
    // it above the writer's epoch and moves it onto the spare.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let report = repairer(&cluster, Duration::from_millis(300))
        .repair(lost, &[])
        .await;
    let Outcome::Reconfigured { epoch } = outcome(&report, stream) else {
        panic!("{report:?}");
    };
    assert_eq!(*epoch, Epoch(2));
    assert_eq!(report.pending(), 0, "{report:?}");
    // The stale writer commits nothing. It may report `Unavailable` rather
    // than `Fenced`, because the lost member's lane never answers.
    assert!(matches!(
        writer
            .append(stream, E1, Lsn(3), vec![Bytes::from_static(b"stale")])
            .await,
        Err(JournalError::Fenced { .. } | JournalError::Unavailable)
    ));
    let successor = cluster.journal(APP).unwrap();
    assert_eq!(successor.seal(stream, Epoch(3)).await, Ok(Lsn(2)));
    assert!(!successor.ensemble(stream).await.unwrap().contains(&lost));
}

/// The epoch `keeper` has promised for `stream`, asked as the harness.
async fn promised(cluster: &Cluster, keeper: KeeperId, stream: StreamId) -> Option<Epoch> {
    let check = Request::Check {
        stream,
        epoch: Epoch(0),
    };
    let transport = cluster.transport(HARNESS_PRINCIPAL).unwrap();
    match transport.call(keeper, check).await {
        Ok(Reply::Checked(view)) => view.promised.map(|(epoch, ..)| epoch),
        reply => panic!("{keeper:?} answered {reply:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_committing_writer_is_not_fenced_by_a_repairer_that_reaches_only_an_idle_member() {
    let cluster = Cluster::in_memory(Options::new([APP]).spares(1).zones(ZONES))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with_record(&writer).await;
    let [lost, near, far] = writer.ensemble(stream).await.unwrap();
    // The writer commits on `lost` and `near`. The repairer reaches only
    // `far`, which has seen nothing from the writer for the threshold.
    cluster.partition(APP, far);
    cluster.partition(HARNESS_PRINCIPAL, lost);
    cluster.partition(HARNESS_PRINCIPAL, near);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        writer
            .append(stream, E1, Lsn(2), vec![Bytes::from_static(b"quiet")])
            .await,
        Ok(Lsn(2))
    );

    let report = repairer(&cluster, Duration::from_millis(300))
        .repair(lost, &[])
        .await;
    assert_eq!(outcome(&report, stream), &Outcome::Active);
    assert_eq!(
        writer
            .append(stream, E1, Lsn(3), vec![Bytes::from_static(b"live")])
            .await,
        Ok(Lsn(3))
    );
    cluster.heal();
    for member in [lost, near, far] {
        assert_eq!(promised(&cluster, member, stream).await, Some(E1));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gone_writer_is_sealed_only_once_a_majority_reports_it_idle() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1).zones(ZONES))
        .await
        .unwrap();
    let stream = {
        let writer = cluster.journal(APP).unwrap();
        stream_with_record(&writer).await
    };
    let [lost, near, far] = cluster.journal(APP).unwrap().ensemble(stream).await.unwrap();
    cluster.stop(lost).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Only `far` answers: one idle report out of three members is not a majority.
    cluster.partition(HARNESS_PRINCIPAL, near);
    let report = repairer(&cluster, Duration::from_millis(300))
        .repair(lost, &[])
        .await;
    assert_eq!(outcome(&report, stream), &Outcome::Active);
    assert!(report.pending() >= 1, "{report:?}");
    cluster.heal();
    assert_eq!(promised(&cluster, far, stream).await, Some(E1));
    assert_eq!(promised(&cluster, near, stream).await, Some(E1));

    let report = repairer(&cluster, Duration::from_millis(300))
        .repair(lost, &[])
        .await;
    assert_eq!(outcome(&report, stream), &Outcome::Reconfigured { epoch: Epoch(2) });
    let successor = cluster.journal(APP).unwrap();
    assert_eq!(successor.seal(stream, Epoch(3)).await, Ok(Lsn(1)));
    assert!(!successor.ensemble(stream).await.unwrap().contains(&lost));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_journal_stream_is_repaired_with_the_rest() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1))
        .await
        .unwrap();
    let journal = cluster.anchor().stream();
    let lost = cluster.keepers()[0];
    cluster.stop(lost).await.unwrap();
    let report = repairer(&cluster, Duration::ZERO).repair(lost, &[]).await;
    assert!(
        matches!(outcome(&report, journal), Outcome::Reconfigured { .. }),
        "{report:?}"
    );
    assert_eq!(report.pending(), 0, "{report:?}");
    // A client that starts afterwards follows the journal's new ensemble.
    let ensemble = cluster
        .journal(APP)
        .unwrap()
        .ensemble(journal)
        .await
        .unwrap();
    assert!(!ensemble.contains(&lost), "{ensemble:?}");
    assert!(ensemble.contains(&cluster.spares()[0]), "{ensemble:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn orphan_learners_are_discarded_and_keep_only_their_chain() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(2).zones(ZONES))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with_record(&writer).await;
    let before = writer.ensemble(stream).await.unwrap();
    let lost = before[0];

    // An earlier change left a learner copy on each spare. Only one of them
    // will take the lost member's place.
    let transport = cluster.transport(HARNESS_PRINCIPAL).unwrap();
    let (authority, _) = cluster
        .journal(HARNESS_PRINCIPAL)
        .unwrap()
        .verified_authority(stream)
        .await
        .unwrap();
    let spares: Vec<_> = cluster
        .keepers()
        .into_iter()
        .filter(|keeper| !before.contains(keeper))
        .collect();
    assert_eq!(spares.len(), 2);
    for &spare in &spares {
        let join = Request::Join {
            stream,
            authority: authority.clone(),
        };
        assert_eq!(transport.call(spare, join).await.unwrap(), Reply::Joined);
    }
    cluster.stop(lost).await.unwrap();

    let report = repairer(&cluster, Duration::ZERO).repair(lost, &[]).await;
    assert!(
        matches!(outcome(&report, stream), Outcome::Reconfigured { .. }),
        "{report:?}"
    );
    let ensemble = cluster
        .journal(APP)
        .unwrap()
        .ensemble(stream)
        .await
        .unwrap();
    let [member] = spares[..]
        .iter()
        .filter(|spare| ensemble.contains(spare))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one spare replaces {lost:?} in {ensemble:?}");
    };
    let [orphan] = spares[..]
        .iter()
        .filter(|spare| *spare != member)
        .collect::<Vec<_>>()[..]
    else {
        panic!("one spare stays an orphan");
    };
    assert!(report.discarded >= 1, "{report:?}");
    let check = Request::Check {
        stream,
        epoch: Epoch(0),
    };
    assert_eq!(
        transport.call(*orphan, check.clone()).await.unwrap(),
        Reply::Refused(Refusal::Departed)
    );
    // The member keeps its copy, and a second pass finds nothing to do.
    assert!(matches!(
        transport.call(*member, check).await.unwrap(),
        Reply::Checked(_)
    ));
    let again = repairer(&cluster, Duration::ZERO).repair(lost, &[]).await;
    assert_eq!(again.discarded, 0, "{again:?}");
    assert_eq!(again.pending(), 0, "{again:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_with_no_spare_is_degraded() {
    let mut cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with_record(&writer).await;
    let lost = writer.ensemble(stream).await.unwrap()[0];
    cluster.stop(lost).await.unwrap();
    let report = repairer(&cluster, Duration::ZERO).repair(lost, &[]).await;
    assert_eq!(outcome(&report, stream), &Outcome::Degraded);
    // A degraded stream stays pending and shows in the gauges.
    assert!(report.pending() >= 1, "{report:?}");
    let gauges = Gauges::of(1, [&report]);
    assert!(gauges.streams_degraded >= 1, "{gauges:?}");
    assert_eq!(gauges.streams_lost, 0);
    assert_eq!(gauges.pending, report.pending() as u64);
    let text = gauges.render(&Default::default());
    assert!(text.contains("logkeeper_repair_keepers_lost 1\n"), "{text}");
    assert!(
        text.contains(&format!(
            "logkeeper_streams_degraded {}\n",
            gauges.streams_degraded
        )),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_lost_member_makes_the_stream_lost() {
    let cluster = Cluster::in_memory(Options::new([APP]).spares(1))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with_record(&writer).await;
    let [lost, survivor, _] = writer.ensemble(stream).await.unwrap();
    // The seal reaches every member; the survivor then drops out before the
    // change commits on a majority of the outgoing ensemble.
    let transport: Arc<dyn Transport> = Arc::new(Blind {
        inner: cluster.transport(HARNESS_PRINCIPAL).unwrap(),
        survivor,
    });
    let anchor = cluster.anchor().clone();
    let blind = Writer::new(transport.clone(), cluster.keepers(), anchor).unwrap();
    let repairer = Repairer::new(transport, blind, cluster.keepers(), Duration::ZERO);
    let mut report = repairer.repair(lost, &[]).await;
    assert_eq!(outcome(&report, stream), &Outcome::Lost);
    let gauges = Gauges::of(1, [&report]);
    assert!(gauges.streams_lost >= 1, "{gauges:?}");
    assert_eq!(repairer.writer().stats().lost_streams, gauges.streams_lost);
    let pending = report.pending();
    report.outcomes.retain(|(listed, _)| *listed != stream);
    assert_eq!(report.pending(), pending, "the lost stream was pending");
}

const OTHER: &str = "urn:logkeeper:client:other";

/// The repairer races the live writer's own replacement of the lost member
/// (`lane_timeout` small). Once a pass reports its epoch, that epoch is the
/// repairer's alone: no other identity seals it, and the fenced writer commits
/// nothing more at its own epoch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_repairer_owns_the_epoch_it_reports_while_the_writer_replaces_the_member() {
    let mut owned = 0;
    for round in 0..40u64 {
        let mut cluster = Cluster::in_memory(
            Options::new([APP, OTHER])
                .spares(1)
                .zones(ZONES)
                .seed(round),
        )
        .await
        .unwrap();
        let writer = cluster
            .journal(APP)
            .unwrap()
            .with_lane_timeout(Duration::from_millis(40));
        let stream = stream_with_record(&writer).await;
        let lost = writer.ensemble(stream).await.unwrap()[(round % 3) as usize];
        cluster.stop(lost).await.unwrap();
        let appending = {
            let writer = writer.clone();
            tokio::spawn(async move {
                let mut at = 2;
                for _ in 0..60 {
                    let record = Bytes::from(format!("live {at}"));
                    match writer.append(stream, E1, Lsn(at), vec![record]).await {
                        Ok(_) => at += 1,
                        Err(JournalError::Fenced { .. }) => return at,
                        Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                at
            })
        };
        tokio::time::sleep(Duration::from_millis(10 * (round % 12))).await;
        let report = cluster.repair_now(lost).await.unwrap();
        // The writer may have replaced the member first, so the stream is
        // no longer listed.
        let Some((_, Outcome::Reconfigured { epoch })) =
            report.outcomes.iter().find(|(listed, _)| *listed == stream)
        else {
            appending.abort();
            continue;
        };
        // From here the repairer holds `epoch`: nobody else may seal it.
        owned += 1;
        let other = cluster.journal(OTHER).unwrap();
        let sealed = other.seal(stream, *epoch).await;
        assert!(
            matches!(
                sealed,
                Err(JournalError::Fenced { .. } | JournalError::Unavailable)
            ),
            "round {round}: a second identity sealed {epoch:?}: {sealed:?}"
        );
        let next = appending.await.unwrap();
        // The fenced writer commits nothing more at its own epoch.
        let late = writer
            .append(stream, E1, Lsn(next + 1), vec![Bytes::from_static(b"late")])
            .await;
        assert!(
            matches!(
                late,
                Err(JournalError::Fenced { .. } | JournalError::Unavailable)
            ),
            "round {round}: the fenced writer committed {late:?}"
        );
    }
    assert!(owned > 0, "no round raced the writer to a repaired epoch");
}

/// The record bytes of `keeper`'s `Read` page from `from`.
async fn served(transport: &dyn Transport, keeper: KeeperId, stream: StreamId) -> Vec<Bytes> {
    let request = Request::Read {
        stream,
        from: Lsn(1),
        max: 16,
        wait_ms: 0,
    };
    match transport.call(keeper, request).await {
        Ok(Reply::Records { records, .. }) => records.into_iter().map(|(_, bytes)| bytes).collect(),
        reply => panic!("{reply:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_record_is_restored_from_another_member_and_reads_back() {
    let mut cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = writer.create(writer.genesis().await.unwrap()).await.unwrap();
    assert_eq!(writer.seal(stream, E1).await, Ok(Lsn(0)));
    let records: Vec<Bytes> = [&b"alpha"[..], b"beta-record", b"gamma"]
        .into_iter()
        .map(Bytes::from_static)
        .collect();
    assert_eq!(writer.append(stream, E1, Lsn(1), records.clone()).await, Ok(Lsn(3)));
    let damaged = writer.ensemble(stream).await.unwrap()[0];
    let transport = cluster.transport(HARNESS_PRINCIPAL).unwrap();
    let committed = async {
        loop {
            let check = Request::Check { stream, epoch: E1 };
            if let Ok(Reply::Checked(view)) = transport.call(damaged, check).await
                && view.head >= Lsn(3)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), committed).await.unwrap();

    // The restart's checkpoint packs the records.
    cluster.stop(damaged).await.unwrap();
    cluster.restart(damaged).await.unwrap();
    let data = cluster.data_directory(damaged);
    let packed = async {
        loop {
            let pack = std::fs::read_dir(&data)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.extension().is_some_and(|ext| ext == "pack")
                        && std::fs::read(path).is_ok_and(|bytes| {
                            bytes.windows(11).any(|window| window == b"beta-record")
                        })
                });
            if let Some(pack) = pack {
                break pack;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let pack = tokio::time::timeout(Duration::from_secs(5), packed).await.unwrap();
    let mut bytes = std::fs::read(&pack).unwrap();
    let at = bytes.windows(11).position(|window| window == b"beta-record").unwrap();
    bytes[at] ^= 1;
    std::fs::write(&pack, &bytes).unwrap();

    // The checkpoint that wrote the pack installs its locations after the index.
    let found = async {
        while cluster.scrub_now(damaged).await.unwrap() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), found).await.unwrap();
    let listing = Request::Damaged {
        cursor: StreamId(0),
        max: DAMAGED_MAX,
    };
    assert_eq!(
        transport.call(damaged, listing.clone()).await,
        Ok(Reply::Damaged {
            streams: vec![(stream, vec![Lsn(2)])]
        })
    );

    let restorations = cluster.restore_now().await.unwrap();
    assert_eq!(restorations.restored, 1, "{restorations:?}");
    assert!(restorations.unrestored.is_empty(), "{restorations:?}");
    assert_eq!(
        transport.call(damaged, listing).await,
        Ok(Reply::Damaged { streams: vec![] })
    );
    assert_eq!(served(&*transport, damaged, stream).await, records);
    assert_eq!(cluster.scrub_now(damaged).await.unwrap(), 0);
    assert_eq!(cluster.restore_now().await.unwrap(), Default::default());
}

mod pressure;
mod retained;
