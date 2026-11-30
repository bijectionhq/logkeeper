//! The repairer on the public harness's in-memory cluster
//! (`writer-driven-endgame.md`, sections 5.6 and 5.7).

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::{BoxFuture, Journal, JournalError};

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

/// Hides every `Check` that `survivor` would answer, as if it dropped out
/// between the repairer's seal and its change.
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
        if keeper == self.survivor && matches!(request, Request::Check { .. }) {
            return Box::pin(async { Err(TransportError::Unreachable) });
        }
        self.inner.call(keeper, request)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_is_repaired_only_once_every_holder_reports_it_idle() {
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
