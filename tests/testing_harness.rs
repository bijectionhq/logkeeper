//! Self-tests of the public harness, one or more per requirement H1–H9
//! (`writer-driven-endgame.md`, section 13). H7, `logkeeper dev`, is tested
//! with the CLI in `tests/cli.rs`.
#![cfg(feature = "testing")]

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::{Epoch, Identity, Journal, JournalError, Lsn, StreamId};
use journal_history::{Anchor, History, LinkIndex, StreamGenesis};
use logkeeper::stream::{
    testing::{BOUND_ERROR_MICROS, Call, Cluster, Fault, FaultJournal, Options, tamper},
    timed::TimedOriginal,
    wire::{Reply, Request},
    writer::Writer,
};
use sha2::{Digest as _, Sha256};

const APP: &str = "urn:logkeeper:client:app";
const OTHER: &str = "urn:logkeeper:client:other";
const E1: Epoch = Epoch(1);

fn record(text: &str) -> Bytes {
    Bytes::copy_from_slice(text.as_bytes())
}

/// A fresh stream on `writer`, sealed at epoch 1, with `records` appended.
async fn stream_with(writer: &Writer, records: u64) -> StreamId {
    let genesis = writer.genesis().await.expect("a genesis");
    let stream = writer.create(genesis).await.expect("create");
    assert_eq!(writer.seal(stream, E1).await, Ok(Lsn(0)));
    for at in 1..=records {
        let appended = writer
            .append(stream, E1, Lsn(at), vec![record(&format!("record {at}"))])
            .await;
        assert_eq!(appended, Ok(Lsn(at)));
    }
    stream
}

/// Waits until every keeper of `keepers` serves a verified stored cut of
/// `stream` at `size`.
async fn certified(writer: &Writer, stream: StreamId, keepers: usize, size: u64) {
    for _ in 0..400 {
        if let Ok(survivors) = writer.survivors(stream).await
            && survivors.len() >= keepers
            && survivors
                .iter()
                .all(|survivor| survivor.cut().end() == Lsn(size))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the keepers never stored a certified head at {size}");
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), future)
        .await
        .expect("the call finished")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn historical_cut_reads_two_voters_after_an_abandoned_promise() {
    let candidate = "urn:logkeeper:client:historical-cut";
    let mut cluster = Cluster::start(Options::new([APP, OTHER, candidate])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let [a, b, offline] = writer.ensemble(stream).await.unwrap();
    within(async {
        loop {
            let mut ready = true;
            for keeper in [a, b, offline] {
                ready &= cluster.keeper_frontiers(keeper, stream).await
                    .is_ok_and(|frontiers| frontiers == (Lsn(1), Lsn(1)));
            }
            if ready { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    cluster.stop(offline).await.unwrap();
    cluster.partition(OTHER, b);
    let interrupted = cluster.journal(OTHER).unwrap();
    assert_eq!(interrupted.seal(stream, Epoch(2)).await, Err(JournalError::Unavailable));
    drop(interrupted);
    cluster.stop(a).await.unwrap();
    cluster.restart(a).await.unwrap();

    let observer = cluster.journal(candidate).unwrap();
    assert_eq!(observer.recover_published_prefix(stream).await.err(), Some(JournalError::Unavailable));
    let cut = observer.historical_published_cut(stream).await.unwrap();
    assert_eq!(cut.prefix.through, Lsn(1));
    assert_eq!(cut.prefix.first_retained, Lsn(1));
    assert_eq!(cut.highest_observed_promise, Some(Epoch(2)));
    assert_eq!(cut.proof.end, Lsn(1));
    cut.proof.verify(&cluster.anchor()).unwrap();
    let (payload, leaf) = observer.read_historical_record(&cut.proof, Lsn(1)).await.unwrap();
    assert_eq!(payload, record("record 1"));
    assert_eq!(leaf.writer_epoch, E1);
    assert_eq!(
        cut.proof.head.statement.head().unwrap().link,
        LinkIndex(1),
    );
    assert_eq!(observer.head(stream).await, Err(JournalError::Unavailable));

    cluster.stop(b).await.unwrap();
    assert_eq!(observer.historical_published_cut(stream).await.err(), Some(JournalError::Unavailable));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permanent_close_adopts_a_managed_transition_that_was_never_published() {
    assert_recovery_adopts_an_unpublished_management_change(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settlement_adopts_a_managed_transition_that_was_never_published() {
    assert_recovery_adopts_an_unpublished_management_change(false).await;
}

async fn assert_recovery_adopts_an_unpublished_management_change(close: bool) {
    let cluster = Cluster::start(Options::new([APP, OTHER])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let governing = writer.ensemble(stream).await.unwrap();
    for keeper in governing {
        cluster.hold_publication(APP, keeper, stream, Lsn(0));
    }
    let changing = tokio::spawn(async move { writer.stabilize(stream).await });
    let transport = cluster.transport(OTHER).unwrap();
    within(async {
        loop {
            let mut matching = 0;
            for keeper in governing {
                let check = Request::Check { stream, epoch: Epoch(0) };
                if matches!(transport.call(keeper, check).await, Ok(Reply::Checked(view))
                    if view.chain_head == LinkIndex(1) && view.chain_tail == LinkIndex(2))
                {
                    matching += 1;
                }
            }
            if matching >= 2 { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    changing.abort();

    let closer = cluster.journal(OTHER).unwrap();
    let destination = [17; 32];
    assert_eq!(closer.verified_grant(stream).await.unwrap(), None);
    if close {
        assert_eq!(closer.close_for(stream, None, destination).await, Ok(Lsn(1)));
    } else {
        assert_eq!(closer.settle(stream).await, Ok(Lsn(1)));
    }
    let (authority, _) = closer.verified_authority(stream).await.unwrap();
    let tip = authority.verify(closer.anchor(), stream).unwrap().checkpoint();
    assert_eq!(tip.epoch, E1);
    assert_eq!(tip.grant.unwrap().holder.is_some(), !close);
    assert_eq!(tip.closed_floor, close.then_some(Lsn(1)));
    assert_eq!(tip.close_destination, close.then_some(destination));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn historical_reads_keep_the_published_prefix_below_an_accepted_tail() {
    let cluster = Cluster::start(Options::new([APP, OTHER])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let governing = writer.ensemble(stream).await.unwrap();
    for keeper in governing {
        cluster.hold_publication(APP, keeper, stream, Lsn(1));
    }
    let pending = tokio::spawn(async move {
        writer.append(stream, E1, Lsn(2), vec![record("unpublished")]).await
    });
    within(async {
        loop {
            let mut matching = 0;
            for keeper in governing {
                if cluster.keeper_frontiers(keeper, stream).await.is_ok_and(|frontiers| frontiers == (Lsn(2), Lsn(1))) {
                    matching += 1;
                }
            }
            if matching >= 2 { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;

    let reader = cluster.journal(OTHER).unwrap();
    assert_eq!(reader.historical_published_cut(stream).await.err(), Some(JournalError::Unavailable));
    let serving = reader.grant_admission_cut(stream).await.unwrap();
    assert_eq!(serving.prefix.through, Lsn(1));
    assert!(serving.proof.verified(reader.anchor()).unwrap().checkpoint().closed_floor.is_none());
    let cut = reader.historical_read_cut(stream).await.unwrap();
    assert_eq!(cut.prefix.through, Lsn(1));
    assert_eq!(cut.prefix.first_retained, Lsn(1));
    assert_eq!(cut.prefix.retained_bytes, None);
    let (payload, _) = reader.read_historical_record(&cut.proof, Lsn(1)).await.unwrap();
    assert_eq!(payload, record("record 1"));
    assert!(matches!(reader.read_historical_record(&cut.proof, Lsn(2)).await, Err(JournalError::Conflict { head: Lsn(1) })));
    pending.abort();
    let at = reader.close_for(stream, None, [7; 32]).await.unwrap();
    let terminal = reader.grant_admission_cut(stream).await.unwrap();
    let terminal = terminal.proof.verified(reader.anchor()).unwrap();
    assert_eq!(terminal.checkpoint().at, at);
    assert!(terminal.checkpoint().closed_floor.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grant_admission_refuses_a_reachable_quorum_with_an_unpublished_authority_link() {
    let cluster = Cluster::start(Options::new([APP, OTHER])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let governing = writer.ensemble(stream).await.unwrap();
    let initial = writer.grant_admission_cut(stream).await.unwrap();
    let link = initial.proof.head.statement.head().unwrap().link;
    for keeper in governing { cluster.hold_authority_publication(OTHER, keeper, stream, link); }
    let closer = cluster.journal(OTHER).unwrap();
    let close = tokio::spawn(async move { closer.close_for(stream, None, [7; 32]).await });
    let transport = cluster.transport(APP).unwrap();
    within(async {
        loop {
            let mut pending = 0;
            for keeper in governing {
                if matches!(transport.call(keeper, Request::Check { stream, epoch: Epoch(0) }).await,
                    Ok(Reply::Checked(view)) if view.chain_head == link && view.chain_tail > link)
                { pending += 1; }
            }
            if pending >= 2 { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    let reader = cluster.journal(APP).unwrap();
    assert_eq!(reader.grant_admission_cut(stream).await.err(), Some(JournalError::Unavailable));
    assert_eq!(reader.historical_read_cut(stream).await.unwrap().prefix.through, Lsn(1));
    close.abort();
}

// H1
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_tls_cluster_serves_a_named_url_an_anchor_and_journals() {
    let cluster = Cluster::start(Options::new([APP])).await.unwrap();
    let url = cluster.url();
    let entries = logkeeper::stream::transport::journal_url_entries(&url).unwrap();
    assert_eq!(
        entries.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        cluster.keepers()
    );
    let mut file = std::fs::File::open(cluster.anchor_file()).unwrap();
    let anchor = Anchor::read(&mut file).unwrap();
    assert_eq!(&anchor, cluster.anchor());
    assert_eq!(
        anchor.ensemble().map(|member| member.keeper).to_vec(),
        cluster.keepers()
    );
    let credentials = cluster.credentials(APP).unwrap();
    assert!(credentials.certificate.exists() && credentials.ca.exists());

    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 0).await;
    assert_eq!(
        writer
            .append(stream, E1, Lsn(1), vec![record("a"), record("b")])
            .await,
        Ok(Lsn(2))
    );
    let reader = cluster.journal(APP).unwrap();
    assert_eq!(reader.head(stream).await, Ok(Lsn(2)));
    let page = reader
        .read(stream, Lsn(1), 10, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page.records, [(Lsn(1), record("a")), (Lsn(2), record("b"))]);
    assert!(
        cluster.journal(OTHER).is_err(),
        "the keepers authorize only configured principals"
    );
}

// H2
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h2_in_memory_cluster_serves_the_same_api_from_a_seed() {
    let first = Cluster::in_memory(Options::new([APP]).seed(7))
        .await
        .unwrap();
    let second = Cluster::in_memory(Options::new([APP]).seed(7))
        .await
        .unwrap();
    assert_eq!(first.keepers(), second.keepers());
    assert_eq!(first.anchor(), second.anchor());
    assert_eq!(first.url(), second.url());
    let other = Cluster::in_memory(Options::new([APP]).seed(8))
        .await
        .unwrap();
    assert!(other.anchor().independent_of(first.anchor()));
    assert_eq!(
        first.credentials(APP).unwrap_err().kind(),
        std::io::ErrorKind::Unsupported
    );

    let writer = first.journal(APP).unwrap();
    let stream = stream_with(&writer, 3).await;
    assert_eq!(writer.head(stream).await, Ok(Lsn(3)));
    let cut = writer.cut(stream, Lsn(3)).await.unwrap();
    cut.verify(first.anchor()).unwrap();
}

// H3: stop and restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_a_stopped_keeper_restarts_on_its_media() {
    let mut cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let keeper = cluster.keepers()[2];
    cluster.stop(keeper).await.unwrap();
    assert_eq!(
        within(writer.append(stream, E1, Lsn(2), vec![record("two of three")])).await,
        Ok(Lsn(2))
    );
    cluster.restart(keeper).await.unwrap();
    assert!(cluster.restart(keeper).await.is_err(), "already running");
    cluster.stop(cluster.keepers()[0]).await.unwrap();
    // The restarted keeper serves its history and catches up.
    assert_eq!(
        within(writer.append(stream, E1, Lsn(3), vec![record("after restart")])).await,
        Ok(Lsn(3))
    );
}

// H3: wipe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_a_wiped_keeper_returns_with_a_new_identity() {
    let mut cluster = Cluster::start(Options::new([APP])).await.unwrap();
    let old = cluster.keepers()[1];
    let old_data = cluster.data_directory(old);
    let new = cluster.wipe(old).await.unwrap();
    assert_ne!(old, new);
    assert_eq!(cluster.keepers()[1], new);
    assert!(!old_data.exists());
    assert!(
        cluster
            .url()
            .contains(&uuid::Uuid::from_u128(new.0).to_string())
    );
    // The journal still works on the two keepers that kept their identity.
    let writer = cluster.journal(APP).unwrap();
    within(stream_with(&writer, 1)).await;
}

// H3: partition and heal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_a_partition_cuts_one_principal_off_until_healed() {
    let cluster = Cluster::in_memory(Options::new([APP, OTHER]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let keepers = cluster.keepers();
    cluster.partition(APP, keepers[0]);
    cluster.partition(APP, keepers[1]);
    assert_eq!(
        within(writer.append(stream, E1, Lsn(2), vec![record("cut off")])).await,
        Err(JournalError::Unavailable)
    );
    // Another principal still reaches the keepers: it reads the committed
    // record. (Its `head` may be `Unavailable` while the cut-off append is
    // accepted by one keeper and uncommitted.)
    let other = cluster.journal(OTHER).unwrap();
    let page = within(other.read(stream, Lsn(1), 1, Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(page.records, [(Lsn(1), record("record 1"))]);
    cluster.heal();
    assert_eq!(
        within(writer.append(stream, E1, Lsn(2), vec![record("cut off")])).await,
        Ok(Lsn(2))
    );
}

// H3: slow.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_slow_keepers_delay_the_quorum() {
    let cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let keepers = cluster.keepers();
    let delay = Duration::from_millis(300);
    cluster.slow(keepers[0], delay);
    cluster.slow(keepers[1], delay);
    let started = std::time::Instant::now();
    assert_eq!(
        within(writer.append(stream, E1, Lsn(2), vec![record("slow")])).await,
        Ok(Lsn(2))
    );
    assert!(started.elapsed() >= delay, "a majority answered late");
    cluster.heal();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_replica_keeps_the_retained_bookmark_it_learned_over_tls() {
    let mut cluster = Cluster::start(Options::new([APP]).spares(1)).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 3).await;
    writer
        .trim_with_bookmark(stream, E1, Lsn(1), Lsn(3))
        .await
        .unwrap();

    let observed = cluster.journal(APP).unwrap().observed_head(stream).await.unwrap();
    assert_eq!(
        (observed.through, observed.first_retained, observed.bookmark, observed.replay),
        (Lsn(3), Lsn(2), Some(Lsn(3)), None)
    );
    assert_eq!(within(cluster.move_stream(stream)).await.unwrap(), Epoch(2));

    let replacement = cluster.spares()[0];
    cluster.stop(replacement).await.unwrap();
    cluster.restart(replacement).await.unwrap();

    let transport = cluster.transport(APP).unwrap();
    let reply = transport
        .call(
            replacement,
            Request::Check {
                stream,
                epoch: Epoch(0),
            },
        )
        .await
        .unwrap();
    assert!(matches!(reply,
        Reply::Checked(view) if (view.head, view.floor, view.bookmark) == (Lsn(3), Lsn(2), Some(Lsn(3)))
    ));
    let restarted = cluster.journal(APP).unwrap().observed_head(stream).await.unwrap();
    assert_eq!(
        (restarted.through, restarted.first_retained, restarted.bookmark, restarted.replay),
        (Lsn(3), Lsn(2), Some(Lsn(3)), None)
    );
}

// H3: move_stream and repair_now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h3_moving_a_stream_fences_its_active_writer_once() {
    let cluster = Cluster::in_memory(Options::new([APP]).spares(1))
        .await
        .unwrap();
    assert_eq!(cluster.spares().len(), 1);
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let before = writer.ensemble(stream).await.unwrap();
    let epoch = cluster.move_stream(stream).await.unwrap();
    assert_eq!(epoch, Epoch(2));
    assert_eq!(
        writer
            .append(stream, E1, Lsn(2), vec![record("stale")])
            .await,
        Err(JournalError::Fenced { current: epoch })
    );
    // The move reconfigured one member onto the roster keeper outside the
    // ensemble: a successor that seals after it governs the stream with it.
    let successor = cluster.journal(APP).unwrap();
    successor
        .seal(stream, Epoch(epoch.0 + 1))
        .await
        .unwrap();
    let ensemble = successor.ensemble(stream).await.unwrap();
    let outside: Vec<_> = cluster
        .keepers()
        .into_iter()
        .filter(|keeper| !before.contains(keeper))
        .collect();
    assert_eq!(outside.len(), 1, "{outside:?}");
    assert!(ensemble.contains(&outside[0]), "{ensemble:?}");
    let moved: Vec<_> = before
        .into_iter()
        .filter(|member| !ensemble.contains(member))
        .collect();
    let [moved] = moved[..] else {
        panic!("{before:?} became {ensemble:?}");
    };
    // A repairer pass finds nothing left on that member.
    let report = cluster.repair_now(moved).await.unwrap();
    assert_eq!(report.pending(), 0, "{report:?}");
}

fn timed_original(
    cluster: &Cluster,
    stream: StreamId,
    at: u64,
    payload: &Bytes,
    cutoff_micros: i64,
) -> TimedOriginal {
    TimedOriginal {
        stream,
        epoch: E1,
        at: Lsn(at),
        payload_sha256: Sha256::digest(payload).into(),
        exclusive_cutoff_micros: cutoff_micros,
        receiver_certificate_sha256: cluster.receiver_certificate_sha256().unwrap(),
    }
}

fn now_micros() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}

// H4
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_timed_originals_prove_and_miss_their_cutoff_on_demand() {
    let cluster = Cluster::start(Options::new([APP]).timed()).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let minute = 60_000_000;

    let stream = stream_with(&writer, 0).await;
    let payload = record("on time");
    let original = timed_original(&cluster, stream, 1, &payload, now_micros() + minute);
    let inclusion = within(writer.append_timed_original(original, payload))
        .await
        .unwrap();
    inclusion.verify(cluster.anchor()).unwrap();
    let reader = cluster.journal(APP).unwrap();
    // Any reader proves it, possibly under a later cut.
    let proof = within(reader.prove_timed_original(original)).await.unwrap();
    proof.verify(cluster.anchor()).unwrap();
    assert_eq!(proof.leaf, inclusion.leaf);

    // A late sample misses the cutoff.
    cluster.late_sample();
    let stream = stream_with(&writer, 0).await;
    let payload = record("late");
    let late = timed_original(&cluster, stream, 1, &payload, now_micros() + minute);
    assert!(
        within(writer.append_timed_original(late, payload))
            .await
            .is_err()
    );

    // So does a clock shifted past the cutoff, until it is shifted back.
    cluster.shift_timed_clock(2 * minute);
    let stream = stream_with(&writer, 0).await;
    let payload = record("shifted");
    let shifted = timed_original(&cluster, stream, 1, &payload, now_micros() + minute);
    assert!(
        within(writer.append_timed_original(shifted, payload.clone()))
            .await
            .is_err()
    );
    cluster.shift_timed_clock(-2 * minute);
    let stream = stream_with(&writer, 0).await;
    let fresh = timed_original(&cluster, stream, 1, &payload, now_micros() + minute);
    assert!(
        within(writer.append_timed_original(fresh, payload))
            .await
            .is_ok()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_the_test_clock_authorizes_the_supplied_receiver_digest() {
    let digest = [0x71; 32];
    let cluster = Cluster::start(Options::new([APP]).timed_for_receiver(digest))
        .await
        .unwrap();
    assert_eq!(cluster.receiver_certificate_sha256(), Some(digest));
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 0).await;
    let observer = cluster.journal(APP).unwrap();
    let capacity = within(async {
        loop {
            match observer.timed_original_capacity(stream).await {
                Err(JournalError::Unavailable) => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                capacity => break capacity,
            }
        }
    })
    .await;
    assert_eq!(capacity, Ok(writer.maximum_timed_original_bytes()));
    let payload = record("bound receiver");
    let original = timed_original(&cluster, stream, 1, &payload, now_micros() + 60_000_000);
    assert_eq!(original.receiver_certificate_sha256, digest);
    let inclusion = within(writer.append_timed_original(original, payload.clone()))
        .await
        .unwrap();
    inclusion.verify(cluster.anchor()).unwrap();

    let original = TimedOriginal {
        receiver_certificate_sha256: [0x72; 32],
        ..timed_original(&cluster, stream, 2, &payload, now_micros() + 60_000_000)
    };
    assert!(within(writer.append_timed_original(original, payload)).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_timed_original_proofs_bind_the_requested_epoch() {
    let cluster = Cluster::in_memory(Options::new([APP]).timed())
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 0).await;
    let payload = record("timed original");
    let original = timed_original(&cluster, stream, 1, &payload, now_micros() + 60_000_000);
    let accepted = within(writer.append_timed_original(original, payload.clone()))
        .await
        .unwrap();

    let successor = cluster.journal(APP).unwrap();
    assert_eq!(within(successor.seal(stream, Epoch(2))).await, Ok(Lsn(1)));
    let wrong_epoch = TimedOriginal {
        epoch: Epoch(2),
        ..original
    };
    assert_eq!(
        within(successor.prove_timed_original(wrong_epoch)).await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        within(successor.append_timed_original(wrong_epoch, payload)).await,
        Err(JournalError::Unavailable)
    );
    let recovered = within(successor.prove_timed_original(original))
        .await
        .unwrap();
    assert_eq!(recovered.verify(cluster.anchor()), Ok(&accepted.leaf));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_cold_recovery_proves_acknowledged_timed_writes_after_each_zone_loss() {
    for zone in 0..3 {
        // The three journal keepers and three spares are spread over three zones.
        let mut cluster = Cluster::start(Options::new([APP]).spares(3).timed())
            .await
            .unwrap();
        let writer = cluster.journal(APP).unwrap();
        let stream = stream_with(&writer, 1).await;
        // Only the two staging members can persist the timed original before it is acknowledged.
        let [_, _, lagging] = writer.ensemble(stream).await.unwrap();
        cluster.stop(lagging).await.unwrap();
        let payload = record("timed original");
        let original = timed_original(&cluster, stream, 2, &payload, now_micros() + 60_000_000);
        let accepted = within(writer.append_timed_original(original, payload.clone()))
            .await
            .unwrap();
        drop(writer);

        let keepers = cluster.keepers();
        for &keeper in keepers.iter().filter(|&&keeper| keeper != lagging) {
            cluster.stop(keeper).await.unwrap();
        }
        for (index, &keeper) in keepers.iter().enumerate() {
            if index % 3 != zone {
                cluster.restart(keeper).await.unwrap();
            }
        }

        let successor = cluster.journal(APP).unwrap();
        let mut domains = within(successor.verified_failure_domains(stream)).await.unwrap();
        domains.sort();
        assert_eq!(domains, ["zone-a", "zone-b", "zone-c"]);
        let epoch = Epoch(2);
        assert_eq!(within(successor.seal(stream, epoch)).await, Ok(Lsn(2)));
        let page = within(successor.read(stream, Lsn(1), 2, Duration::ZERO))
            .await
            .unwrap();
        assert_eq!(page.records, [(Lsn(1), record("record 1")), (Lsn(2), payload.clone())]);
        let recovered = within(successor.append_timed_original(original, payload))
            .await
            .unwrap();
        assert_eq!(recovered.verify(cluster.anchor()), Ok(&accepted.leaf));
        assert_eq!(
            within(successor.append(stream, epoch, Lsn(3), vec![record("successor")])).await,
            Ok(Lsn(3)),
        );
    }
}

#[tokio::test]
async fn signed_failure_domains_reject_a_colocated_quorum() {
    let cluster = Cluster::in_memory(Options::new([APP]).spares(1))
        .await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    writer.retire(cluster.keepers()[2]).await.unwrap();
    let stream = stream_with(&writer, 1).await;
    assert_eq!(writer.verified_failure_domains(stream).await, Err(JournalError::Unavailable));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_a_majority_of_signed_clock_bounds_brackets_keeper_time() {
    let mut cluster = Cluster::start(Options::new([APP]).timed()).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 0).await;
    let minute = 60_000_000;

    let before = now_micros();
    let clock = within(writer.sample_clock(stream)).await.unwrap();
    let after = now_micros();
    assert_eq!(clock.quorum(), 2);
    assert_eq!(clock.bounds().len(), 3);
    for bound in clock.bounds() {
        assert!(bound.lower_micros <= after && before <= bound.upper_micros);
        assert!(bound.upper_micros - bound.lower_micros <= 2 * BOUND_ERROR_MICROS);
    }

    cluster.shift_timed_clock(minute);
    let shifted = within(writer.sample_clock(stream)).await.unwrap();
    assert!(shifted.bounds().iter().all(|bound| bound.lower_micros > after + minute / 2));
    cluster.shift_timed_clock(-minute);

    // A majority still answers with one keeper down.
    let down = cluster.keepers()[0];
    cluster.stop(down).await.unwrap();
    let majority = within(writer.sample_clock(stream)).await.unwrap();
    assert_eq!(majority.bounds().len(), 2);
    assert!(majority.bounds().iter().all(|bound| bound.keeper != down));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h4_keepers_without_a_clock_mount_refuse_clock_samples() {
    let cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 0).await;
    assert_eq!(
        within(writer.sample_clock(stream)).await,
        Err(JournalError::Unavailable)
    );
}

// H5
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h5_foreign_tampered_and_independent_anchors_are_refused() {
    let cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 4).await;
    let cut = writer.cut(stream, Lsn(4)).await.unwrap();
    cut.verify(cluster.anchor()).unwrap();

    let foreign = cluster.foreign_anchor();
    assert!(foreign.independent_of(cluster.anchor()));
    assert!(cut.verify(&foreign).is_err());

    let mut tampered = cut.clone();
    tamper(&mut tampered);
    assert!(tampered.verify(cluster.anchor()).is_err());
    let mut archive = writer.archive(stream, Lsn(4)).await.unwrap();
    archive.verify(cluster.anchor()).unwrap();
    tamper(&mut archive);
    assert!(archive.verify(cluster.anchor()).is_err());
    let mut inclusion = writer.inclusion(stream, Lsn(2), Lsn(4)).await.unwrap();
    tamper(&mut inclusion);
    assert!(inclusion.verify(cluster.anchor()).is_err());

    let control = Cluster::in_memory(Options::new([APP]).seed(1).independent())
        .await
        .unwrap();
    assert!(control.anchor().independent_of(cluster.anchor()));
    assert!(cut.verify(control.anchor()).is_err());
}

// H6
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h6_fault_journal_injects_faults_at_chosen_calls() {
    let cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = Arc::new(cluster.journal(APP).unwrap());
    let stream = stream_with(&writer, 1).await;
    let faults = FaultJournal::new(writer.clone());
    assert_eq!(faults.anchor(), cluster.anchor());

    faults.inject(Call::Append, Fault::Unavailable);
    assert_eq!(
        faults.append(stream, E1, Lsn(2), vec![record("x")]).await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(writer.head(stream).await, Ok(Lsn(1)), "nothing was issued");

    faults.inject(Call::Append, Fault::DropReply);
    assert_eq!(
        faults.append(stream, E1, Lsn(2), vec![record("x")]).await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        writer.head(stream).await,
        Ok(Lsn(2)),
        "the append committed"
    );

    faults.inject(Call::Seal, Fault::Fenced { current: Epoch(9) });
    assert_eq!(
        faults.seal(stream, E1).await,
        Err(JournalError::Fenced { current: Epoch(9) })
    );
    faults.inject(Call::Append, Fault::Conflict { head: Lsn(7) });
    assert_eq!(
        faults.append(stream, E1, Lsn(3), vec![record("y")]).await,
        Err(JournalError::Conflict { head: Lsn(7) })
    );

    // The second head call from now regresses.
    faults.inject_at(Call::Head, 2, Fault::Head(Lsn(0)));
    assert_eq!(faults.head(stream).await, Ok(Lsn(2)));
    assert_eq!(faults.head(stream).await, Ok(Lsn(0)));
    assert_eq!(faults.head(stream).await, Ok(Lsn(2)));
    assert_eq!(faults.calls(Call::Head), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn append_reply_gate_exposes_real_commit_before_reply_loss() {
    let cluster = Cluster::in_memory(Options::new([APP, OTHER]).seed(19))
        .await
        .unwrap();
    let writer = Arc::new(cluster.journal(APP).unwrap());
    let stream = stream_with(&writer, 1).await;
    let journal = Arc::new(FaultJournal::new(writer));
    let at = Lsn(3);
    let gate = journal.gate_append_reply(stream, E1, at);

    // Neither a different position nor a refusal before issuing the selected
    // append consumes the gate.
    assert_eq!(
        within(journal.append(stream, E1, Lsn(2), vec![record("earlier")])).await,
        Ok(Lsn(2))
    );
    journal.inject(Call::Append, Fault::Unavailable);
    assert_eq!(
        within(journal.append(stream, E1, at, vec![record("chosen")])).await,
        Err(JournalError::Unavailable)
    );

    let append = tokio::spawn({
        let journal = journal.clone();
        async move { journal.append(stream, E1, at, vec![record("chosen")]).await }
    });
    let paused = within(gate.reached()).await.unwrap();
    assert_eq!(paused.result(), &Ok(at));
    assert!(!append.is_finished());

    let successor = cluster.journal(OTHER).unwrap();
    let head = within(successor.head(stream)).await.unwrap();
    assert_eq!(head, at);
    let cut = within(successor.cut(stream, at)).await.unwrap();
    cut.verify(cluster.anchor()).unwrap();
    let page = within(successor.read(stream, at, 1, Duration::ZERO)).await.unwrap();
    assert_eq!(page.records, [(at, record("chosen"))]);

    assert!(paused.drop_reply());
    assert_eq!(within(append).await.unwrap(), Err(JournalError::Unavailable));
    let later = Lsn(4);
    let gate = journal.gate_append_reply(stream, E1, later);
    drop(gate);
    assert_eq!(
        within(journal.append(stream, E1, later, vec![record("pass through")])).await,
        Ok(later)
    );
}

// H8
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h8_conformance_passes_on_a_tls_cluster() {
    let cluster = Cluster::start(Options::conformance()).await.unwrap();
    cluster.conformance().await;
}

// H8
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h8_conformance_passes_on_an_in_memory_cluster() {
    let cluster = Cluster::in_memory(Options::conformance()).await.unwrap();
    cluster.conformance().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h9_a_restarted_replacement_proves_a_trimmed_timed_original() {
    let mut cluster = Cluster::in_memory(Options::new([APP]).timed().spares(1))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let anchor = cluster.anchor().clone();
    let fields = StreamGenesis::parse(&writer.genesis().await.unwrap()).unwrap();
    assert!(fields.roster_link > LinkIndex(0));
    let genesis = journal_history::genesis(
        fields.journal,
        &Identity::from_static(APP),
        fields.nonce,
        fields.roster_link,
        &anchor.ensemble(),
    );
    let stream = writer.create(genesis).await.unwrap();
    assert_eq!(within(writer.seal(stream, E1)).await, Ok(Lsn(0)));

    let payload = record("timed original");
    let original = timed_original(&cluster, stream, 1, &payload, now_micros() + 60_000_000);
    let accepted = within(writer.append_timed_original(original, payload))
        .await
        .unwrap();
    assert_eq!(
        within(writer.append(stream, E1, Lsn(2), vec![record("retained")])).await,
        Ok(Lsn(2))
    );
    certified(&writer, stream, 3, 2).await;
    let transport = cluster.transport(APP).unwrap();
    let Reply::Chain { roster, .. } = transport
        .call(
            anchor.ensemble()[0].keeper,
            Request::Chain {
                stream,
                from: LinkIndex(0),
            },
        )
        .await
        .unwrap()
    else {
        panic!("a genesis member serves the chain");
    };
    assert_eq!(roster, accepted.cut.authority.journal);

    assert_eq!(within(writer.trim(stream, E1, Lsn(1))).await, Ok(()));
    assert_eq!(within(cluster.move_stream(stream)).await.unwrap(), Epoch(2));
    for keeper in cluster.keepers() {
        cluster.stop(keeper).await.unwrap();
    }
    let replacement = cluster.spares()[0];
    cluster.restart(replacement).await.unwrap();

    let reader = cluster.journal(APP).unwrap();
    let survivors = within(reader.survivors(stream)).await.unwrap();
    let [survivor] = survivors.as_slice() else {
        panic!("expected one survivor, got {survivors:?}");
    };
    assert_eq!(survivor.keeper().keeper(), replacement);
    assert_eq!(survivor.cut().end(), Lsn(2));
    assert_eq!(
        within(reader.salvage_read(survivor, Lsn(1), 1)).await,
        Err(JournalError::Trimmed { floor: Lsn(2) })
    );
    let proof = within(reader.prove_timed_original(original)).await.unwrap();
    cluster.stop(replacement).await.unwrap();
    assert_eq!(proof.verify(&anchor), Ok(&accepted.leaf));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cold_tls_observer_archives_the_last_publication_without_a_piggyback() {
    let mut cluster = Cluster::start(Options::new([APP])).await.unwrap();
    let writer = cluster
        .journal(APP)
        .unwrap()
        .with_certify_interval(Duration::from_secs(3600));
    let stream = stream_with(&writer, 2).await;
    assert_eq!(writer.trim(stream, E1, Lsn(1)).await, Ok(()));
    drop(writer);

    let keepers = cluster.keepers();
    for &keeper in &keepers {
        cluster.stop(keeper).await.unwrap();
    }
    for &keeper in &keepers {
        cluster.restart(keeper).await.unwrap();
    }

    let observer = cluster.journal(APP).unwrap();
    let survivors = within(observer.survivors(stream)).await.unwrap();
    assert!(
        survivors
            .iter()
            .all(|survivor| survivor.cut().end() < Lsn(2))
    );
    let archive = within(observer.archive(stream, Lsn(2))).await.unwrap();
    archive.verify(cluster.anchor()).unwrap();
    assert_eq!(archive.cut.end(), Lsn(2));
    for at in 1..=2 {
        let leaf = archive.tree.leaf(Lsn(at)).unwrap().unwrap();
        assert_eq!(
            leaf.payload_sha256,
            <[u8; 32]>::from(Sha256::digest(format!("record {at}")))
        );
    }

    for &keeper in &keepers[1..] {
        cluster.stop(keeper).await.unwrap();
    }
    let survivor_reader = cluster.journal(APP).unwrap();
    assert_eq!(
        within(survivor_reader.archive(stream, Lsn(2))).await,
        Err(JournalError::Unavailable)
    );
}

// H9
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h9_a_lone_survivor_serves_its_certified_head_but_not_its_uncertified_tail() {
    let mut cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 3).await;
    certified(&writer, stream, 3, 3).await;

    let last = cluster.uncertified_tail(stream, 2).await.unwrap();
    assert_eq!(last, Lsn(5));
    let keepers = cluster.keepers();
    cluster.lose(&keepers[1..]).await.unwrap();

    let survivors = within(writer.survivors(stream)).await.unwrap();
    assert_eq!(survivors.len(), 1);
    let survivor = &survivors[0];
    assert_eq!(survivor.keeper().keeper(), keepers[0]);
    assert_eq!(
        survivor.cut().end(),
        Lsn(3),
        "the tail after it stayed uncertified"
    );
    survivor.cut().verify(cluster.anchor()).unwrap();
    let page = writer.salvage_read(survivor, Lsn(1), 10).await.unwrap();
    assert_eq!(page.records.len(), 3, "salvage never reads past the cut");

    cluster
        .forge_certified_head(keepers[0], stream)
        .await
        .unwrap();
    let survivors = within(writer.survivors(stream)).await.unwrap_or_default();
    assert!(
        survivors.is_empty(),
        "a forged stored head does not verify: {survivors:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordered_grants_preserve_the_incumbent_across_a_losing_recovery_ballot() {
    use journal_history::GrantChange;
    use logkeeper::stream::writer::GrantOutcome;

    let mut cluster = Cluster::start(Options::new([APP, OTHER])).await.unwrap();
    let incumbent = cluster.journal(APP).unwrap();
    // Use the same commissioned TLS principal with a different process nonce.
    let stream = stream_with(&incumbent, 1).await;
    let initial = incumbent.stabilize(stream).await.unwrap();
    let renewed = GrantChange::Renew { expires: 100 };
    let GrantOutcome::Applied(grant) = incumbent.change_grant(&initial, 1, renewed).await.unwrap() else {
        panic!("the incumbent did not renew");
    };
    assert_eq!(grant.generation, E1);
    assert!(grant.holds(incumbent.grant_actor()));

    let [a, b, offline] = incumbent.ensemble(stream).await.unwrap();
    cluster.stop(offline).await.unwrap();
    cluster.partition(OTHER, b);
    let settled = incumbent.grant_cut(stream).await.unwrap();
    let tree = settled.proof().head.statement.head().unwrap();
    let orphan = cluster.transport(OTHER).unwrap();
    let prepare = Request::Prepare {
        stream,
        epoch: Epoch(3),
        proposal: 300,
        chain_head: tree.link,
        certified: None,
    };
    let legacy = Request::Seal { stream, epoch: Epoch(3), proposal: 300, chain_head: tree.link, certified: None };
    assert!(matches!(orphan.call(a, legacy).await, Ok(Reply::Refused(_))));
    assert!(matches!(orphan.call(a, prepare).await, Ok(Reply::Sealed { .. })));
    cluster.stop(a).await.unwrap();
    cluster.restart(a).await.unwrap();
    within(async {
        while cluster.keeper_frontiers(a, stream).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    let candidate = cluster.journal(APP).unwrap();
    let cut = candidate.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant(), grant);
    assert_eq!(cut.prefix().through, Lsn(1));
    let early = GrantChange::Acquire { elapsed: 50, expires: 200, handoff: None };
    assert_eq!(candidate.change_grant(&cut, 2, early).await, Ok(GrantOutcome::Changed));
    assert!(candidate.append(stream, E1, Lsn(2), vec![record("wrong writer")]).await.is_err());

    assert_eq!(incumbent.resume_grant(stream, E1).await.unwrap(), Lsn(1));
    assert_eq!(incumbent.append(stream, E1, Lsn(1), vec![record("record 1")]).await, Ok(Lsn(1)));
    assert_eq!(incumbent.append(stream, E1, Lsn(2), vec![record("still the writer")]).await, Ok(Lsn(2)));
    let cut = incumbent.grant_cut(stream).await.unwrap();
    assert_eq!(incumbent.change_grant(&cut, 1, renewed).await, Ok(GrantOutcome::Applied(grant)));
    let (_, leaf) = incumbent.read_historical_record(cut.proof(), Lsn(2)).await.unwrap();
    assert_eq!(leaf.writer_epoch, E1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordered_grants_consume_a_named_handoff_once_and_bind_new_records() {
    use journal_history::{GrantChange, ReleasedGrant};
    use logkeeper::stream::writer::GrantOutcome;

    let cluster = Cluster::start(Options::new([APP, OTHER])).await.unwrap();
    let incumbent = cluster.journal(APP).unwrap();
    let successor = cluster.journal(OTHER).unwrap();
    let outsider = cluster.journal(OTHER).unwrap();
    let stream = stream_with(&incumbent, 1).await;
    let cut = incumbent.stabilize(stream).await.unwrap();
    let release = GrantChange::Release(ReleasedGrant { token: 9, recipient: successor.grant_actor() });
    assert!(matches!(incumbent.change_grant(&cut, 10, release).await, Ok(GrantOutcome::Applied(_))));
    let cut = outsider.stabilize(stream).await.unwrap();
    let claim = GrantChange::Acquire { elapsed: 0, expires: 90, handoff: Some(9) };
    assert_eq!(outsider.change_grant(&cut, 11, claim).await, Ok(GrantOutcome::Changed));
    let cut = successor.stabilize(stream).await.unwrap();
    let GrantOutcome::Applied(grant) = successor.change_grant(&cut, 12, claim).await.unwrap() else {
        panic!("the named successor did not acquire the writer grant");
    };
    assert_eq!(grant.generation, Epoch(2));
    assert!(grant.holds(successor.grant_actor()));
    assert_eq!(grant.release, None);
    let cut = successor.grant_cut(stream).await.unwrap();
    assert_eq!(successor.change_grant(&cut, 12, claim).await, Ok(GrantOutcome::Applied(grant)));
    assert_eq!(successor.change_grant(&cut, 13, claim).await, Ok(GrantOutcome::Changed));
    assert_eq!(successor.append(stream, Epoch(2), Lsn(2), vec![record("successor")]).await, Ok(Lsn(2)));
    let cut = successor.grant_cut(stream).await.unwrap();
    let (_, leaf) = successor.read_historical_record(cut.proof(), Lsn(2)).await.unwrap();
    assert_eq!(leaf.writer_epoch, Epoch(2));
    assert_eq!(incumbent.resume_grant(stream, E1).await, Err(JournalError::Fenced { current: Epoch(2) }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordered_roster_allows_only_the_two_enrolled_proposers_to_take_over() {
    use journal_history::{GrantChange, ReleasedGrant, WriterRoster, funding_identity};
    use logkeeper::stream::writer::GrantOutcome;

    let cluster = Cluster::start(Options::new([APP, OTHER])).await.unwrap();
    let primary = cluster.journal(APP).unwrap();
    let standby = cluster.journal(OTHER).unwrap();
    let outsider = cluster.journal(OTHER).unwrap();
    let stream = stream_with(&primary, 1).await;
    let cut = primary.stabilize(stream).await.unwrap();
    let authority = funding_identity(&Identity::from_static("urn:logkeeper:client:funding"));
    let roster = WriterRoster::new(primary.grant_actor(), standby.grant_actor(), [7; 32], authority).unwrap();
    let install = GrantChange::SetRoster(roster);
    assert_eq!(primary.change_grant(&cut, 1, install).await, Ok(GrantOutcome::Changed));
    let renew = GrantChange::Renew { expires: 100 };
    assert!(matches!(primary.change_grant(&cut, 2, renew).await, Ok(GrantOutcome::Applied(_))));
    let cut = primary.grant_cut(stream).await.unwrap();
    let GrantOutcome::Applied(grant) = primary.change_grant(&cut, 3, install).await.unwrap() else {
        panic!("the incumbent did not set the funded roster");
    };
    assert_eq!(grant.roster, Some(roster));
    assert_eq!(grant.roster.unwrap().funding(), [7; 32]);
    assert_eq!(grant.generation, E1);

    let cut = primary.grant_cut(stream).await.unwrap();
    let release = GrantChange::Release(ReleasedGrant { recipient: outsider.grant_actor(), token: 9 });
    assert_eq!(primary.change_grant(&cut, 4, release).await, Ok(GrantOutcome::Changed));

    let cut = outsider.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant(), grant);
    let acquire = GrantChange::Acquire { elapsed: 101, expires: 200, handoff: None };
    assert_eq!(outsider.change_grant(&cut, 5, acquire).await, Ok(GrantOutcome::Changed));
    let replacement = WriterRoster::new(standby.grant_actor(), outsider.grant_actor(), [8; 32], authority).unwrap();
    assert_eq!(outsider.change_grant(&cut, 6, GrantChange::SetRoster(replacement)).await, Ok(GrantOutcome::Changed));

    let cut = standby.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant(), grant);
    let early = GrantChange::Acquire { elapsed: 100, expires: 200, handoff: None };
    assert_eq!(standby.change_grant(&cut, 7, early).await, Ok(GrantOutcome::Changed));
    let GrantOutcome::Applied(grant) = standby.change_grant(&cut, 8, acquire).await.unwrap() else {
        panic!("the enrolled standby did not acquire the expired grant");
    };
    assert!(grant.holds(standby.grant_actor()));
    assert_eq!(grant.generation, Epoch(2));
    assert_eq!(grant.roster, Some(roster));
    assert_eq!(standby.append(stream, Epoch(2), Lsn(2), vec![record("standby")]).await, Ok(Lsn(2)));
    assert_eq!(primary.resume_grant(stream, E1).await, Err(JournalError::Fenced { current: Epoch(2) }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_funding_authority_cannot_hold_an_application_grant() {
    use journal_history::{GrantChange, WriterRoster};
    use logkeeper::stream::writer::GrantOutcome;

    let cluster = Cluster::start(Options::new([APP, OTHER])).await.unwrap();
    let primary = cluster.journal(APP).unwrap();
    let administrator = cluster.journal(OTHER).unwrap();
    let stream = stream_with(&primary, 1).await;
    let cut = primary.stabilize(stream).await.unwrap();
    let renew = GrantChange::Renew { expires: 100 };
    assert!(matches!(primary.change_grant(&cut, 1, renew).await, Ok(GrantOutcome::Applied(_))));
    let cut = primary.grant_cut(stream).await.unwrap();
    let self_administered = WriterRoster::new(
        primary.grant_actor(), administrator.grant_actor(), [7; 32], primary.funding_authority(),
    ).unwrap();
    assert_eq!(primary.change_grant(&cut, 2, GrantChange::SetRoster(self_administered)).await, Ok(GrantOutcome::Changed));
    let delegated = WriterRoster::new(
        primary.grant_actor(), administrator.grant_actor(), [8; 32], administrator.funding_authority(),
    ).unwrap();
    assert!(matches!(primary.change_grant(&cut, 3, GrantChange::SetRoster(delegated)).await, Ok(GrantOutcome::Applied(_))));
    let cut = administrator.stabilize(stream).await.unwrap();
    let claim = GrantChange::Acquire { elapsed: 101, expires: 200, handoff: None };
    assert_eq!(administrator.change_grant(&cut, 4, claim).await, Ok(GrantOutcome::Changed));
    assert_eq!(administrator.append(stream, Epoch(2), Lsn(2), vec![record("administrator")]).await,
        Err(JournalError::Unavailable));
    assert_eq!(administrator.head(stream).await.unwrap(), Lsn(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_registered_funding_authority_can_replace_all_expired_candidates() {
    use journal_history::{GrantChange, WriterRoster, funding_identity};
    use logkeeper::stream::writer::GrantOutcome;

    const ADMIN: &str = "urn:logkeeper:client:funding";
    let cluster = Cluster::start(Options::new([APP, OTHER, ADMIN])).await.unwrap();
    let primary = cluster.journal(APP).unwrap();
    let standby = cluster.journal(OTHER).unwrap();
    let replacement = cluster.journal(APP).unwrap();
    let next_standby = cluster.journal(OTHER).unwrap();
    let administrator = cluster.journal(ADMIN).unwrap();
    let stream = stream_with(&primary, 1).await;
    let cut = primary.stabilize(stream).await.unwrap();
    let renew = GrantChange::Renew { expires: 100 };
    assert!(matches!(primary.change_grant(&cut, 1, renew).await, Ok(GrantOutcome::Applied(_))));
    let cut = primary.grant_cut(stream).await.unwrap();
    let authority = funding_identity(&Identity::from_static(ADMIN));
    let original = WriterRoster::new(primary.grant_actor(), standby.grant_actor(), [7; 32], authority).unwrap();
    assert!(matches!(primary.change_grant(&cut, 2, GrantChange::SetRoster(original)).await, Ok(GrantOutcome::Applied(_))));
    let cut = primary.grant_cut(stream).await.unwrap();
    let substitute = WriterRoster::new(primary.grant_actor(), next_standby.grant_actor(), [8; 32], authority).unwrap();
    assert_eq!(primary.change_grant(&cut, 8, GrantChange::SetRoster(substitute)).await, Ok(GrantOutcome::Changed));
    assert_eq!(primary.grant_cut(stream).await.unwrap().grant().roster, Some(original));

    let roster = WriterRoster::new(replacement.grant_actor(), next_standby.grant_actor(), [8; 32], authority).unwrap();
    let change = GrantChange::Recommission { roster, elapsed: 101 };
    let cut = standby.stabilize(stream).await.unwrap();
    assert_eq!(standby.change_grant(&cut, 3, change).await, Ok(GrantOutcome::Changed));
    let cut = administrator.stabilize(stream).await.unwrap();
    let early = GrantChange::Recommission { roster, elapsed: 100 };
    assert_eq!(administrator.change_grant(&cut, 4, early).await, Ok(GrantOutcome::Changed));
    let GrantOutcome::Applied(grant) = administrator.change_grant(&cut, 5, change).await.unwrap() else {
        panic!("registered authority did not replace the expired roster");
    };
    assert_eq!(grant.generation, E1);
    assert_eq!(grant.holder, None);
    assert_eq!(grant.roster, Some(roster));

    let cut = primary.stabilize(stream).await.unwrap();
    let acquire = GrantChange::Acquire { elapsed: 102, expires: 200, handoff: None };
    assert_eq!(primary.change_grant(&cut, 6, acquire).await, Ok(GrantOutcome::Changed));
    assert_eq!(primary.change_grant(&cut, 5, change).await, Ok(GrantOutcome::Changed));
    let restarted = cluster.journal(ADMIN).unwrap();
    let cut = restarted.stabilize(stream).await.unwrap();
    assert_eq!(restarted.change_grant(&cut, 5, change).await, Ok(GrantOutcome::Applied(grant)));
    let cut = replacement.stabilize(stream).await.unwrap();
    let GrantOutcome::Applied(grant) = replacement.change_grant(&cut, 7, acquire).await.unwrap() else {
        panic!("the replacement did not acquire the grant");
    };
    assert_eq!(grant.generation, Epoch(2));
    assert_eq!(replacement.append(stream, Epoch(2), Lsn(2), vec![record("new roster")]).await, Ok(Lsn(2)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordered_pause_allows_the_administrator_to_replace_an_expired_roster_without_opening_it() {
    use journal_history::{GrantChange, WriterRoster, funding_identity};
    use logkeeper::stream::writer::GrantOutcome;

    const ADMIN: &str = "urn:logkeeper:client:funding";
    let cluster = Cluster::start(Options::new([APP, OTHER, ADMIN])).await.unwrap();
    let primary = cluster.journal(APP).unwrap();
    let standby = cluster.journal(OTHER).unwrap();
    let replacement = cluster.journal(APP).unwrap();
    let new_standby = cluster.journal(OTHER).unwrap();
    let administrator = cluster.journal(ADMIN).unwrap();
    let stream = stream_with(&primary, 1).await;
    let cut = primary.stabilize(stream).await.unwrap();
    let renew = GrantChange::Renew { expires: 100 };
    assert!(matches!(primary.change_grant(&cut, 1, renew).await, Ok(GrantOutcome::Applied(_))));
    let cut = primary.grant_cut(stream).await.unwrap();
    let authority = funding_identity(&Identity::from_static(ADMIN));
    let original = WriterRoster::new(primary.grant_actor(), standby.grant_actor(), [7; 32], authority).unwrap();
    assert!(matches!(primary.change_grant(&cut, 2, GrantChange::SetRoster(original)).await, Ok(GrantOutcome::Applied(_))));
    let cut = administrator.stabilize(stream).await.unwrap();
    assert!(matches!(administrator.change_grant(&cut, 11, GrantChange::Pause { order: 20 }).await, Ok(GrantOutcome::Applied(_))));

    let roster = WriterRoster::new(replacement.grant_actor(), new_standby.grant_actor(), [8; 32], authority).unwrap();
    let replace = |pause, expected_order, elapsed| GrantChange::ReplacePausedRoster { roster, pause, expected_order, order: 21, elapsed };
    let cut = standby.stabilize(stream).await.unwrap();
    assert_eq!(standby.change_grant(&cut, 12, replace(11, 20, 101)).await, Ok(GrantOutcome::Changed));
    let cut = administrator.stabilize(stream).await.unwrap();
    for (operation, change) in [(13, replace(10, 20, 101)), (14, replace(11, 19, 101)), (15, replace(11, 20, 100))] {
        assert_eq!(administrator.change_grant(&cut, operation, change).await, Ok(GrantOutcome::Changed));
    }
    let change = replace(11, 20, 101);
    let GrantOutcome::Applied(prepared) = administrator.change_grant(&cut, 16, change).await.unwrap() else {
        panic!("expected a closed replacement roster");
    };
    assert_eq!(prepared.roster, Some(roster));
    assert_eq!(prepared.pause, Some(11));
    assert_eq!(prepared.holder, None);
    assert_eq!(prepared.admission_order, 21);

    let acquire = GrantChange::Acquire { elapsed: 102, expires: 200, handoff: None };
    let cut = replacement.stabilize(stream).await.unwrap();
    assert_eq!(replacement.change_grant(&cut, 17, acquire).await, Ok(GrantOutcome::Changed));
    let restarted = cluster.journal(ADMIN).unwrap();
    let cut = restarted.stabilize(stream).await.unwrap();
    assert_eq!(restarted.change_grant(&cut, 16, change).await, Ok(GrantOutcome::Applied(prepared)));
    let delayed = GrantChange::ReplacePausedRoster { roster: original, pause: 11, expected_order: 20, order: 22, elapsed: 103 };
    assert_eq!(restarted.change_grant(&cut, 18, delayed).await, Ok(GrantOutcome::Changed));
    assert!(matches!(restarted.change_grant(&cut, 21, GrantChange::Resume { order: 22, pause: 11 }).await, Ok(GrantOutcome::Applied(_))));
    let cut = primary.stabilize(stream).await.unwrap();
    assert_eq!(primary.change_grant(&cut, 19, acquire).await, Ok(GrantOutcome::Changed));
    let cut = replacement.stabilize(stream).await.unwrap();
    assert!(matches!(replacement.change_grant(&cut, 20, acquire).await, Ok(GrantOutcome::Applied(_))));
    assert_eq!(replacement.append(stream, Epoch(2), Lsn(2), vec![record("new roster")]).await, Ok(Lsn(2)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordered_pause_excludes_each_funded_writer_until_the_exact_pause_is_resumed() {
    use journal_history::{GrantChange, WriterRoster, funding_identity};
    use logkeeper::stream::writer::GrantOutcome;

    const ADMIN: &str = "urn:logkeeper:client:funding";
    let cluster = Cluster::start(Options::new([APP, OTHER, ADMIN])).await.unwrap();
    let primary = cluster.journal(APP).unwrap();
    let standby = cluster.journal(OTHER).unwrap();
    let administrator = cluster.journal(ADMIN).unwrap();
    let stream = stream_with(&primary, 1).await;
    let cut = primary.stabilize(stream).await.unwrap();
    let renew = GrantChange::Renew { expires: 100 };
    assert!(matches!(primary.change_grant(&cut, 1, renew).await, Ok(GrantOutcome::Applied(_))));
    let authority = funding_identity(&Identity::from_static(ADMIN));
    let roster = WriterRoster::new(primary.grant_actor(), standby.grant_actor(), [7; 32], authority).unwrap();
    let cut = primary.grant_cut(stream).await.unwrap();
    assert!(matches!(primary.change_grant(&cut, 2, GrantChange::SetRoster(roster)).await, Ok(GrantOutcome::Applied(_))));
    let cut = primary.grant_cut(stream).await.unwrap();
    let pause = GrantChange::Pause { order: 1 };
    assert_eq!(primary.change_grant(&cut, 3, pause).await, Ok(GrantOutcome::Changed));
    assert_eq!(primary.close_for(stream, None, [9; 32]).await, Err(JournalError::Unavailable));

    let cut = administrator.stabilize(stream).await.unwrap();
    let GrantOutcome::Applied(paused) = administrator.change_grant(&cut, 4, pause).await.unwrap() else {
        panic!("the funding authority did not pause the stream");
    };
    assert_eq!(paused.pause, Some(4));
    assert!(!paused.holds(primary.grant_actor()));
    assert_eq!(paused.generation, E1);
    assert!(primary.resume_grant(stream, E1).await.is_err());
    assert!(primary.append(stream, E1, Lsn(2), vec![record("primary while paused")]).await.is_err());
    let cut = standby.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant(), paused);
    let acquire = GrantChange::Acquire { elapsed: 101, expires: 200, handoff: None };
    assert_eq!(standby.change_grant(&cut, 5, acquire).await, Ok(GrantOutcome::Changed));
    assert_eq!(standby.change_grant(&cut, 4, pause).await, Ok(GrantOutcome::Changed));

    let restarted = cluster.journal(ADMIN).unwrap();
    let cut = restarted.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant(), paused);
    assert_eq!(restarted.change_grant(&cut, 4, pause).await, Ok(GrantOutcome::Applied(paused)));
    assert_eq!(restarted.change_grant(&cut, 6, GrantChange::Resume { order: 2, pause: 3 }).await, Ok(GrantOutcome::Changed));
    assert!(matches!(restarted.change_grant(&cut, 7, GrantChange::Resume { order: 2, pause: 4 }).await, Ok(GrantOutcome::Applied(_))));
    let cut = restarted.grant_cut(stream).await.unwrap();
    assert!(matches!(restarted.change_grant(&cut, 9, GrantChange::Resume { order: 4, pause: 10 }).await, Ok(GrantOutcome::Applied(_))));
    let cut = restarted.grant_cut(stream).await.unwrap();
    assert_eq!(restarted.change_grant(&cut, 10, GrantChange::Pause { order: 3 }).await, Ok(GrantOutcome::Changed));
    assert_eq!(cut.grant().admission_order, 4);
    assert_eq!(cut.grant().pause, None);
    let cut = standby.stabilize(stream).await.unwrap();
    assert!(matches!(standby.change_grant(&cut, 8, acquire).await, Ok(GrantOutcome::Applied(_))));
    assert_eq!(standby.append(stream, Epoch(2), Lsn(2), vec![record("resumed")]).await, Ok(Lsn(2)));
    assert_eq!(restarted.close_for(stream, Some((Lsn(2), Lsn(1))), [9; 32]).await, Ok(Lsn(2)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordered_grants_keep_the_timed_original_epoch_and_evidence_after_recovery() {
    let mut cluster = Cluster::start(Options::new([APP, OTHER]).timed()).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 0).await;
    let cut = writer.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant().generation, E1);
    let payload = record("timed original in a different recovery ballot");
    let original = timed_original(&cluster, stream, 1, &payload, now_micros() + 60_000_000);
    let accepted = within(writer.append_timed_original(original, payload)).await.unwrap();
    let [first, _, _] = writer.ensemble(stream).await.unwrap();
    cluster.stop(first).await.unwrap();
    cluster.restart(first).await.unwrap();
    let next = cluster.journal(OTHER).unwrap();
    assert_eq!(next.stabilize(stream).await.unwrap().grant(), cut.grant());
    let recovered = within(next.prove_timed_original(original)).await.unwrap();
    assert_eq!(accepted.verify(cluster.anchor()).unwrap(), recovered.verify(cluster.anchor()).unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordered_grants_survive_repair_of_a_lost_voter() {
    let mut cluster = Cluster::start(Options::new([APP]).spares(3)).await.unwrap();
    let incumbent = cluster.journal(APP).unwrap();
    let stream = stream_with(&incumbent, 1).await;
    let cut = incumbent.stabilize(stream).await.unwrap();
    let [lost, _, _] = incumbent.ensemble(stream).await.unwrap();
    cluster.wipe(lost).await.unwrap();
    within(cluster.repair_now(lost)).await.unwrap();
    let current = cluster.journal(APP).unwrap();
    assert!(!current.ensemble(stream).await.unwrap().contains(&lost));
    assert_eq!(current.verified_grant(stream).await.unwrap(), Some(cut.grant()));
    assert_eq!(incumbent.resume_grant(stream, E1).await.unwrap(), Lsn(1));
    assert_eq!(incumbent.append(stream, E1, Lsn(2), vec![record("same logical grant")]).await, Ok(Lsn(2)));
}

#[tokio::test]
async fn ordered_grants_reject_a_cut_when_another_append_orders_first() {
    use journal_history::GrantChange;
    use logkeeper::stream::writer::GrantOutcome;

    let cluster = Cluster::in_memory(Options::new([APP])).await.unwrap();
    let incumbent = cluster.journal(APP).unwrap();
    let stream = stream_with(&incumbent, 1).await;
    let stale = incumbent.stabilize(stream).await.unwrap();
    assert_eq!(incumbent.append(stream, E1, Lsn(2), vec![record("newer cut")]).await, Ok(Lsn(2)));
    let command = GrantChange::Renew { expires: 100 };
    assert_eq!(incumbent.change_grant(&stale, 19, command).await, Ok(GrantOutcome::Changed));
    let current = incumbent.grant_cut(stream).await.unwrap();
    assert_eq!(current.grant(), stale.grant());
    assert!(matches!(incumbent.change_grant(&current, 19, command).await, Ok(GrantOutcome::Applied(_))));
}
