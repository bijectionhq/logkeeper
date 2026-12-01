//! Writer-driven reconfiguration against the real keeper reducer
//! (`writer-driven-endgame.md`, section 5): every row of the table in
//! section 5.3, in-flight appends across the link, the barrier, a stale
//! proposer, a second loss, key rotation, the journal stream, lane timeouts
//! and the seal quorum over every ensemble a winning history names.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::poll;
use journal_contract::{Epoch, Journal, JournalError, Lsn, StreamId};
use journal_history::{LinkKind, Signer};

use super::{
    E1, E2, STREAM, STREAM_GENESIS,
    keeper::{self, Fault, Gate, Kind, Network},
    writer,
};
use crate::stream::{
    wire::{KeeperId, Link, LinkIndex, Reply, Request, Transport},
    writer::{Reconfiguration, Writer},
};

const K: [KeeperId; 6] = [
    KeeperId(1),
    KeeperId(2),
    KeeperId(3),
    KeeperId(4),
    KeeperId(5),
    KeeperId(6),
];
const OLD: [KeeperId; 3] = [K[0], K[1], K[2]];
/// Keeper 4 spares keeper 3's zone c.
const NEW: [KeeperId; 3] = [K[0], K[1], K[3]];
/// Long enough that no lane times out during a test that does not ask for it.
const QUIET: Duration = Duration::from_secs(3600);

fn record(n: u64) -> Bytes {
    Bytes::from(format!("record-{n}"))
}

fn writer_of(network: &Arc<Network>, identity: u128) -> Writer {
    writer(network, identity).with_lane_timeout(QUIET)
}

/// A stream on keepers 1 to 3 of a network of `keepers`, sealed at E1.
async fn opened(keepers: usize) -> (Arc<Network>, Writer) {
    let network = Arc::new(Network::new(keepers, 64, 1 << 20));
    let writer = writer_of(&network, 1);
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    network
        .until(|| OLD.iter().all(|&id| network.view(id, *STREAM).is_some()))
        .await;
    assert_eq!(writer.seal(*STREAM, E1).await, Ok(Lsn(0)));
    (network, writer)
}

#[tokio::test(start_paused = true)]
async fn reconfiguration_keeps_the_quorum_readable_after_one_zone_is_gone() {
    let (network, writer) = opened(6).await;
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    assert_eq!(writer.reconfigure(*STREAM, 2, K[4]).await, Err(JournalError::Unavailable));
    assert_eq!(governing(&writer, *STREAM), OLD);

    network.down(K[0], true);
    network.down(K[4], true);
    let successor = writer_of(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    let page = successor.read(*STREAM, Lsn(1), 1, Duration::ZERO).await.unwrap();
    assert_eq!(page.records, [(Lsn(1), record(1))]);
    assert_eq!(append(&successor, E2, 2).await, Ok(Lsn(2)));
}

async fn append(writer: &Writer, epoch: Epoch, n: u64) -> journal_contract::Result<Lsn> {
    writer.append(*STREAM, epoch, Lsn(n), vec![record(n)]).await
}

/// The ensemble this writer governs `stream` with.
fn governing(writer: &Writer, stream: StreamId) -> [KeeperId; 3] {
    writer.streams.lock()[&stream].ensemble()
}

/// The links `keeper` serves for `stream`, from link 1.
async fn links(network: &Arc<Network>, keeper: KeeperId, stream: StreamId) -> Vec<Link> {
    match network
        .client(9)
        .call(
            keeper,
            Request::Chain {
                stream,
                from: LinkIndex(0),
            },
        )
        .await
    {
        Ok(Reply::Chain { links, .. }) => links.into_iter().map(|link| link.link).collect(),
        other => panic!("{keeper:?} served no chain: {other:?}"),
    }
}

/// The position of the stream's newest committed `Reconfigure` link on `keeper`.
async fn reconfigured_at(network: &Arc<Network>, keeper: KeeperId) -> Lsn {
    links(network, keeper, *STREAM)
        .await
        .into_iter()
        .rev()
        .find(|link| matches!(link.kind, LinkKind::Reconfigure { .. }))
        .expect("a committed Reconfigure link")
        .at
}

#[tokio::test(start_paused = true)]
async fn trim_waits_for_the_new_ensemble_to_govern() {
    let (network, writer) = opened(5).await;
    for n in 1..=3 {
        assert_eq!(append(&writer, E1, n).await, Ok(Lsn(n)));
    }
    let bookmark = crate::stream::wire::ReplayBookmark {
        through: Lsn(2),
        at: Lsn(3),
    };
    writer
        .mark_replay(*STREAM, E1, bookmark.through, bookmark.at)
        .await
        .unwrap();
    let synced = Gate::new();
    network.fault(K[3], Kind::Sync, Fault::HoldReply(synced.clone()));
    let change = writer.reconfigure(*STREAM, 2, K[3]);
    tokio::pin!(change);
    tokio::select! {
        _ = synced.reached() => {}
        result = &mut change => panic!("move finished before learner catch-up: {result:?}"),
    }

    let trim = writer.trim_with_bookmark(*STREAM, E1, Lsn(1), Lsn(3));
    tokio::pin!(trim);
    tokio::select! {
        result = &mut trim => panic!("trim returned before placement settled: {result:?}"),
        _ = tokio::time::sleep(Duration::from_millis(1)) => {}
    }
    assert!(network.calls(Kind::Trim).is_empty());

    synced.release();
    assert_eq!(change.await, Ok(()));
    assert_eq!(trim.await, Ok(()));
    let trim_targets = network.calls(Kind::Trim);
    assert!(!trim_targets.is_empty());
    assert!(trim_targets.iter().all(|keeper| NEW.contains(keeper)));
    network
        .until(|| network.view(K[3], *STREAM).unwrap().bookmark == Some(Lsn(3)))
        .await;
    let view = network.view(K[3], *STREAM).unwrap();
    assert_eq!(view.floor, Lsn(2));
    assert_eq!(view.replay, Some(bookmark));
}

#[tokio::test(start_paused = true)]
async fn rebalance_moves_a_healthy_stream_to_new_capacity_without_losing_acks() {
    let (network, writer) = opened(6).await;
    network
        .until(|| {
            OLD.iter()
                .all(|&keeper| network.view(keeper, *STREAM).unwrap().synced == Some(E1))
        })
        .await;
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    let loads = BTreeMap::from_iter(K.into_iter().zip([1, 1, 8, 7, 0, 0]));
    assert_eq!(
        writer.rebalance(*STREAM, E1, loads.clone(), 1).await,
        Ok(false)
    );

    network.enroll(keeper::member(K[5]), "c");
    let synced = Gate::new();
    network.fault(K[5], Kind::Sync, Fault::HoldReply(synced.clone()));
    let bounded = writer.rebalance(*STREAM, E1, loads.clone(), 1);
    tokio::pin!(bounded);
    tokio::select! {
        _ = synced.reached() => {}
        result = &mut bounded => panic!("move finished before learner catch-up: {result:?}"),
    }
    assert_eq!(
        writer.rebalance(*STREAM, E1, loads.clone(), 3).await,
        Ok(false)
    );
    assert_eq!(append(&writer, E1, 2).await, Ok(Lsn(2)));
    assert_eq!(bounded.await, Err(JournalError::Unavailable));
    assert_eq!(governing(&writer, *STREAM), OLD);
    assert_eq!(network.view(K[5], *STREAM).unwrap().tail, Lsn(1));

    assert_eq!(writer.rebalance(*STREAM, E1, loads, 2).await, Ok(true));
    let new = [K[0], K[1], K[5]];
    assert_eq!(governing(&writer, *STREAM), new);
    assert_eq!(network.ensemble(K[5], *STREAM), Some(new));
    assert_eq!(append(&writer, E1, 3).await, Ok(Lsn(3)));
    network
        .until(|| network.view(K[5], *STREAM).unwrap().head == Lsn(3))
        .await;

    let successor = writer_of(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(3)));
    assert_eq!(governing(&successor, *STREAM), new);
    let page = successor
        .read(*STREAM, Lsn(1), 3, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page.records, [1, 2, 3].map(|n| (Lsn(n), record(n))));
}

/// Keeper 3 is lost. The live writer reconfigures onto keeper 4 while its
/// appends keep committing on the survivors, and none of them fails.
#[tokio::test(start_paused = true)]
async fn a_live_writer_reconfigures_while_its_appends_keep_committing() {
    let (network, writer) = opened(5).await;
    network.down(K[2], true);
    for n in 1..=4 {
        assert_eq!(append(&writer, E1, n).await, Ok(Lsn(n)));
    }
    let appending = async {
        let mut results = Vec::new();
        for n in 5..=24 {
            results.push(append(&writer, E1, n).await);
        }
        results
    };
    let (results, changed) = tokio::join!(appending, writer.reconfigure(*STREAM, 2, K[3]));
    assert_eq!(changed, Ok(()));
    for (n, result) in (5..).zip(results) {
        assert_eq!(result, Ok(Lsn(n)), "an append failed across the change");
    }
    assert_eq!(governing(&writer, *STREAM), NEW);
    for keeper in NEW {
        assert_eq!(network.ensemble(keeper, *STREAM), Some(NEW));
    }
    assert!(reconfigured_at(&network, K[0]).await >= Lsn(4));
    let stats = writer.stats();
    assert_eq!(stats.reconfigurations.reconfigured, 1);
    assert_eq!(stats.reconfigurations_in_progress, 0);
    assert!(
        stats
            .render()
            .contains("logkeeper_reconfigurations_total{outcome=\"reconfigured\"} 1")
    );
    // The new ensemble governs: with keeper 1 gone, keepers 2 and 4 commit.
    network.down(K[0], true);
    assert_eq!(append(&writer, E1, 25).await, Ok(Lsn(25)));
    network.down(K[0], false);
    // A successor finds the stream through the verified chain and holds
    // every record.
    let successor = writer_of(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(25)));
    assert_eq!(governing(&successor, *STREAM), NEW);
    let page = successor
        .read(*STREAM, Lsn(1), 25, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page.records.len(), 25);
    assert_eq!(page.records[24], (Lsn(25), record(25)));
}

/// Appends in flight on both sides of the link commit, and the barrier holds
/// new admissions for the one round trip in which the joiner takes the
/// assigned tail and answers with its admission.
#[tokio::test(start_paused = true)]
async fn in_flight_appends_cross_the_link_and_the_barrier_stalls_one_round() {
    let (network, writer) = opened(5).await;
    network.down(K[2], true);
    // The joiner's catch-up completes on the keeper, but its reply waits.
    let synced = Gate::new();
    network.fault(K[3], Kind::Sync, Fault::HoldReply(synced.clone()));
    let reconfigure = writer.reconfigure(*STREAM, 2, K[3]);
    tokio::pin!(reconfigure);
    tokio::select! {
        _ = synced.reached() => {}
        _ = &mut reconfigure => panic!("reconfigured before the joiner caught up"),
    }
    // An append assigned meanwhile commits on the survivors.
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    // The joiner's lane append of that record waits too.
    let lane = Gate::new();
    network.fault(K[3], Kind::Append, Fault::HoldReply(lane.clone()));
    synced.release();
    tokio::select! {
        _ = lane.reached() => {}
        _ = &mut reconfigure => panic!("reconfigured before the joiner held the tail"),
    }
    // The barrier holds a new admission while the joiner's reply is out.
    let after = append(&writer, E1, 2);
    tokio::pin!(after);
    assert!(poll!(&mut after).is_pending());
    assert!(poll!(&mut reconfigure).is_pending());
    // That reply carries the admission: the link goes in at the assigned
    // tail and the held append follows it.
    lane.release();
    let (changed, after) = tokio::join!(reconfigure, after);
    assert_eq!(changed, Ok(()));
    assert_eq!(after, Ok(Lsn(2)), "an append across the link failed");
    assert_eq!(reconfigured_at(&network, K[0]).await, Lsn(1));
    assert_eq!(writer.stats().barrier_stalls, 1);
    assert_eq!(network.ensemble(K[3], *STREAM), Some(NEW));
    network
        .until(|| network.view(K[3], *STREAM).unwrap().tail == Lsn(2))
        .await;
}

/// Table row 1: the writer crashes before the link. Nothing changes and the
/// joiner is an orphan learner.
#[tokio::test(start_paused = true)]
async fn a_writer_crash_before_the_link_changes_nothing() {
    let (network, writer) = opened(5).await;
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    let synced = Gate::new();
    network.fault(K[3], Kind::Sync, Fault::HoldRequest(synced.clone()));
    {
        let reconfigure = writer.reconfigure(*STREAM, 2, K[3]);
        tokio::pin!(reconfigure);
        tokio::select! {
            _ = synced.reached() => {}
            _ = &mut reconfigure => panic!("reconfigured without the joiner"),
        }
    }
    drop(writer);
    let successor = writer_of(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert_eq!(governing(&successor, *STREAM), OLD);
    assert_eq!(append(&successor, E2, 2).await, Ok(Lsn(2)));
    // The joiner holds a learner copy outside the ensemble.
    assert_eq!(network.ensemble(K[3], *STREAM), Some(OLD));
    assert!(
        !links(&network, K[0], *STREAM)
            .await
            .iter()
            .any(|link| matches!(link.kind, LinkKind::Reconfigure { .. }))
    );
    synced.release();
}

/// Starts a change from keeper 3 to keeper 4 whose link reaches keepers 1
/// and 4 but never keeper 2, then drops the writer: an uncommitted link.
async fn pending_link() -> Arc<Network> {
    let (network, writer) = opened(5).await;
    network.down(K[2], true);
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    network.fault(K[1], Kind::Publish, Fault::HoldRequest(Gate::new()));
    network.fault(K[1], Kind::Append, Fault::HoldRequest(Gate::new()));
    {
        let reconfigure = writer.reconfigure(*STREAM, 2, K[3]);
        tokio::pin!(reconfigure);
        tokio::select! {
            () = network.until(|| {
                network.view(K[0], *STREAM).unwrap().chain_tail == LinkIndex(2)
            }) => {}
            _ = &mut reconfigure => panic!("the link committed without keeper 2"),
        }
        assert!(poll!(&mut reconfigure).is_pending());
    }
    drop(writer);
    network
}

/// Table row 2: the writer crashes after one member accepted the link. The
/// next seal adopts it, since the winning history holds it.
#[tokio::test(start_paused = true)]
async fn a_writer_crash_after_a_member_accepted_the_link_leaves_an_uncommitted_entry() {
    let network = pending_link().await;
    let successor = writer_of(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    // Keeper 1's history won and holds the link: the seal promised a
    // majority of the ensemble it names and committed it.
    assert_eq!(governing(&successor, *STREAM), NEW);
    assert_eq!(append(&successor, E2, 2).await, Ok(Lsn(2)));
}

/// The writer's own link reaches keepers 1 and 4, and so does the record
/// after it, while keeper 3 is down. A higher seal then fences keeper 2,
/// so the link cannot commit at E1. Keepers 1 and 4 have nothing more to
/// take, so only the writer giving up its epoch settles the record.
#[tokio::test(start_paused = true)]
async fn a_record_behind_a_link_a_higher_seal_blocked_settles_as_unavailable() {
    let (network, writer) = opened(5).await;
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    network
        .until(|| {
            OLD.iter()
                .all(|&keeper| network.view(keeper, *STREAM).unwrap().head == Lsn(1))
        })
        .await;
    network.down(K[2], true);
    let held = Gate::new();
    network.fault(K[1], Kind::Append, Fault::HoldRequest(held.clone()));
    let reconfigure = writer.reconfigure(*STREAM, 2, K[3]);
    tokio::pin!(reconfigure);
    tokio::select! {
        () = network.until(|| {
            network.view(K[0], *STREAM).unwrap().chain_tail == LinkIndex(2)
        }) => {}
        result = &mut reconfigure => panic!("the link settled without keeper 2: {result:?}"),
    }
    let after = append(&writer, E1, 2);
    tokio::pin!(after);
    tokio::select! {
        () = network.until(|| {
            [K[0], K[3]]
                .iter()
                .all(|&keeper| network.view(keeper, *STREAM).unwrap().tail == Lsn(2))
        }) => {}
        result = &mut after => panic!("the record settled before the fence: {result:?}"),
    }

    let successor = writer_of(&network, 2);
    assert!(successor.seal(*STREAM, E2).await.is_ok());
    held.release();
    assert_eq!(reconfigure.await, Err(JournalError::Fenced { current: E2 }));
    // Keepers 1 and 4 hold the record, and the successor may have adopted
    // it, so the writer cannot report a fence.
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(60), after).await,
        Ok(Err(JournalError::Unavailable))
    );
    assert_eq!(
        append(&writer, E1, 3).await,
        Err(JournalError::Fenced { current: E2 })
    );
}

/// The seal-quorum rule at the writer: a winning history that names a new
/// ensemble needs a majority of that ensemble's promises too.
#[tokio::test(start_paused = true)]
async fn a_seal_needs_a_majority_of_every_ensemble_its_winning_history_names() {
    let network = pending_link().await;
    // Keepers 1 and 3 promise. Keeper 1's history names [1, 2, 4], of which
    // only keeper 1 can promise, so the seal cannot complete.
    network.down(K[2], false);
    network.down(K[1], true);
    network.down(K[3], true);
    let successor = writer_of(&network, 2);
    assert_eq!(
        successor.seal(*STREAM, E2).await,
        Err(JournalError::Unavailable)
    );
    // The joiner's promise completes it.
    network.down(K[3], false);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert_eq!(governing(&successor, *STREAM), NEW);
    assert_eq!(append(&successor, E2, 2).await, Ok(Lsn(2)));
}

/// Table row 3: the joiner is lost before its admission. The barrier lifts
/// with no link and the next spare is tried.
#[tokio::test(start_paused = true)]
async fn a_joiner_lost_before_its_admission_gives_way_to_the_next_spare() {
    let (network, writer) = opened(6).await;
    network.enroll(keeper::member(K[5]), "c");
    network.down(K[2], true);
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    // Keepers 4 and 6 spare zone c. The first chosen joins, then stops
    // before it syncs.
    let gates = [K[3], K[5]].map(|spare| {
        let gate = Gate::new();
        network.fault(spare, Kind::Seal, Fault::HoldRequest(gate.clone()));
        gate
    });
    let replacing = writer.reconfigure_lost(*STREAM, K[2]);
    tokio::pin!(replacing);
    let first = tokio::select! {
        _ = gates[0].reached() => 0,
        _ = gates[1].reached() => 1,
        _ = &mut replacing => panic!("reconfigured without the first spare"),
    };
    let (lost, next) = ([K[3], K[5]][first], [K[3], K[5]][1 - first]);
    network.down(lost, true);
    gates.iter().for_each(|gate| gate.release());
    // Appends keep committing while the barrier waits for the lost joiner.
    let (replaced, appended) = tokio::join!(replacing, append(&writer, E1, 2));
    assert_eq!(appended, Ok(Lsn(2)));
    assert_eq!(replaced, Ok(Reconfiguration::Reconfigured));
    assert_eq!(governing(&writer, *STREAM), [K[0], K[1], next]);
    assert_eq!(append(&writer, E1, 3).await, Ok(Lsn(3)));
    network
        .until(|| network.view(next, *STREAM).unwrap().tail == Lsn(3))
        .await;
}

/// Table row 4: the joiner is lost after its admission. The link still
/// commits on the two survivors, and the writer then replaces the joiner.
/// There are always two copies.
#[tokio::test(start_paused = true)]
async fn a_joiner_lost_after_its_admission_still_commits_and_is_replaced() {
    let (network, writer) = opened(6).await;
    network.enroll(keeper::member(K[5]), "c");
    network.down(K[2], true);
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    // The joiner admits itself with its catch-up, then stops before the link.
    let link = Gate::new();
    network.fault(K[3], Kind::Append, Fault::HoldRequest(link.clone()));
    let reconfigure = writer.reconfigure(*STREAM, 2, K[3]);
    tokio::pin!(reconfigure);
    tokio::select! {
        _ = link.reached() => {}
        _ = &mut reconfigure => panic!("reconfigured before the link reached the joiner"),
    }
    network.down(K[3], true);
    link.release();
    assert_eq!(reconfigure.await, Ok(()));
    assert_eq!(governing(&writer, *STREAM), NEW);
    for keeper in [K[0], K[1]] {
        assert_eq!(network.view(keeper, *STREAM).unwrap().head, Lsn(1));
    }
    assert_eq!(append(&writer, E1, 2).await, Ok(Lsn(2)));
    // Keeper 3 is down too, so of zone c's spares only keeper 6 can join.
    assert_eq!(
        writer.reconfigure_lost(*STREAM, K[3]).await,
        Ok(Reconfiguration::Reconfigured)
    );
    assert_eq!(governing(&writer, *STREAM), [K[0], K[1], K[5]]);
    assert_eq!(append(&writer, E1, 3).await, Ok(Lsn(3)));
}

/// Table row 5: a second member of the governing ensemble is lost, so the
/// stream is lost.
#[tokio::test(start_paused = true)]
async fn a_second_loss_reports_lost() {
    let (network, writer) = opened(5).await;
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    network.down(K[2], true);
    network.down(K[1], true);
    assert_eq!(
        writer.reconfigure_lost(*STREAM, K[2]).await,
        Ok(Reconfiguration::Lost)
    );
    assert_eq!(governing(&writer, *STREAM), OLD);
    assert_eq!(writer.stats().lost_streams, 1);
}

/// No roster keeper qualifies: the stream stays degraded on two members.
#[tokio::test(start_paused = true)]
async fn no_spare_leaves_the_stream_degraded() {
    let (network, writer) = opened(5).await;
    network.down(K[1], true);
    // Zone b has no spare, and zones a and c hold the survivors.
    assert_eq!(
        writer.reconfigure_lost(*STREAM, K[1]).await,
        Ok(Reconfiguration::Degraded)
    );
    assert_eq!(writer.stats().degraded_streams, 1);
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
}

/// A proposer that still knows the old ensemble is refused as stale by the
/// members that committed the change, follows the verified links and seals
/// on the new ensemble. The departed member alone forms no quorum.
#[tokio::test(start_paused = true)]
async fn a_stale_proposer_on_the_old_ensemble_follows_the_change() {
    let (network, writer) = opened(5).await;
    let stale = writer_of(&network, 2);
    assert_eq!(stale.head(*STREAM).await, Ok(Lsn(0)));
    assert_eq!(governing(&stale, *STREAM), OLD);
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    writer.reconfigure(*STREAM, 2, K[3]).await.unwrap();
    assert_eq!(append(&writer, E1, 2).await, Ok(Lsn(2)));
    assert_eq!(stale.seal(*STREAM, E2).await, Ok(Lsn(2)));
    assert_eq!(governing(&stale, *STREAM), NEW);
    assert_eq!(append(&stale, E2, 3).await, Ok(Lsn(3)));
    assert_eq!(
        append(&writer, E1, 3).await,
        Err(JournalError::Fenced { current: E2 })
    );
}

/// A key rotation is a `Reconfigure` that keeps the keeper and takes its new
/// roster key. Its admission is signed with the new key.
#[tokio::test(start_paused = true)]
async fn a_key_rotation_goes_through_reconfigure() {
    let (network, writer) = opened(5).await;
    assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
    let rotated = Signer::from_seed(&[7; 32]);
    let member = journal_history::Member {
        keeper: K[1],
        key: rotated.public_key(),
        attestation: None,
    };
    network.rekey(K[1], rotated);
    network.enroll(member, "b");
    writer.reconfigure(*STREAM, 1, K[1]).await.unwrap();
    let rotation = links(&network, K[0], *STREAM)
        .await
        .into_iter()
        .rev()
        .find_map(|link| match link.kind {
            LinkKind::Reconfigure {
                slot, member: new, ..
            } => Some((slot, new)),
            _ => None,
        })
        .expect("a committed rotation");
    assert_eq!(rotation, (1, member));
    assert_eq!(governing(&writer, *STREAM), OLD);
    assert_eq!(append(&writer, E1, 2).await, Ok(Lsn(2)));
    // A successor verifies the chain, rotation included.
    let successor = writer_of(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(2)));
}

#[tokio::test(start_paused = true)]
async fn timed_capacity_follows_the_staging_keys_installed_in_the_stream() {
    let (network, writer) = opened(5).await;
    let observer = writer_of(&network, 2).with_timed_original(1024);
    let [mut first, mut second, _] = observer.anchor().ensemble();
    assert_eq!(observer.timed_original_capacity(*STREAM).await, Ok(None));

    first.attestation = Some(Signer::from_seed(&[81; 32]).public_key());
    second.attestation = Some(Signer::from_seed(&[82; 32]).public_key());
    network.install_attestation(first.keeper, first.attestation.unwrap());
    network.install_attestation(second.keeper, second.attestation.unwrap());
    network.enroll(first, "a");
    network.enroll(second, "b");
    // The journal can name both keys before the stream has installed either.
    assert_eq!(observer.timed_original_capacity(*STREAM).await, Ok(None));
    writer.reconfigure(*STREAM, 0, first.keeper).await.unwrap();
    assert_eq!(observer.timed_original_capacity(*STREAM).await, Ok(None));
    writer.reconfigure(*STREAM, 1, second.keeper).await.unwrap();
    let tip = observer.locate(*STREAM).await.unwrap().head;
    network
        .until(|| {
            [first, second].iter().all(|member| {
                network
                    .view(member.keeper, *STREAM)
                    .is_some_and(|view| view.chain_head == tip)
            })
        })
        .await;
    assert_eq!(
        observer.timed_original_capacity(*STREAM).await,
        Ok(Some(1024))
    );

    // Ordinary quorum health cannot stand in for the unavailable staging keeper.
    network.down(first.keeper, true);
    assert_eq!(observer.head(*STREAM).await, Ok(Lsn(0)));
    assert_eq!(
        observer.timed_original_capacity(*STREAM).await,
        Err(JournalError::Unavailable)
    );
    network.down(first.keeper, false);

    // A newer roster key is unusable until it is installed in this stream too.
    first.attestation = Some(Signer::from_seed(&[83; 32]).public_key());
    network.install_attestation(first.keeper, first.attestation.unwrap());
    network.enroll(first, "a");
    assert_eq!(observer.timed_original_capacity(*STREAM).await, Ok(None));
}

/// The writer rotates a member whose chain key differs from its roster key
/// on its own.
#[tokio::test(start_paused = true)]
async fn a_writer_rotates_a_member_key_the_roster_changed() {
    let network = Arc::new(Network::new(5, 64, 1 << 20));
    let writer = writer(&network, 1).with_lane_timeout(Duration::from_millis(200));
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    assert_eq!(writer.seal(*STREAM, E1).await, Ok(Lsn(0)));
    let rotated = Signer::from_seed(&[8; 32]);
    let key = rotated.public_key();
    network.rekey(K[2], rotated);
    network.enroll(
        journal_history::Member {
            keeper: K[2],
            key,
            attestation: None,
        },
        "c",
    );
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let rotated = links(&network, K[0], *STREAM).await.iter().any(
            |link| matches!(&link.kind, LinkKind::Reconfigure { member, .. } if member.key == key),
        );
        if rotated {
            assert_eq!(append(&writer, E1, 1).await, Ok(Lsn(1)));
            return;
        }
    }
    panic!("the writer did not rotate the key");
}

/// A lane unresponsive for `lane_timeout` while entries wait for it makes
/// the writer replace its member under load.
#[tokio::test(start_paused = true)]
async fn a_lane_timeout_under_load_reconfigures_onto_a_spare() {
    let network = Arc::new(Network::new(5, 64, 1 << 20));
    let writer = writer(&network, 1).with_lane_timeout(Duration::from_secs(5));
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    assert_eq!(writer.seal(*STREAM, E1).await, Ok(Lsn(0)));
    network.down(K[2], true);
    for n in 1..=40 {
        assert_eq!(append(&writer, E1, n).await, Ok(Lsn(n)));
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(governing(&writer, *STREAM), NEW);
    assert_eq!(network.view(K[3], *STREAM).unwrap().tail, Lsn(40));
}

/// The journal stream is reconfigured like any other: the writer enrolls a
/// spare, then moves the journal ensemble onto it.
#[tokio::test(start_paused = true)]
async fn the_journal_stream_can_be_reconfigured() {
    let network = Arc::new(
        Network::new(5, 64, 1 << 20)
            .with_shares()
            .with_journal_stream(),
    );
    let writer = writer_of(&network, 1);
    let journal = keeper::ANCHOR.stream();
    assert_eq!(
        writer.create(keeper::ANCHOR.genesis().clone()).await,
        Ok(journal)
    );
    assert_eq!(writer.seal(journal, E1).await, Ok(Lsn(0)));
    writer
        .enroll(keeper::member(K[3]), "c".into())
        .await
        .unwrap();
    assert!(writer.roster().get(K[3]).is_some());
    network.down(K[2], true);
    assert_eq!(
        writer.reconfigure_lost(journal, K[2]).await,
        Ok(Reconfiguration::Reconfigured)
    );
    assert_eq!(governing(&writer, journal), NEW);
    // A new writer verifies the journal chain from the anchor, change included.
    let verifier = writer_of(&network, 2);
    verifier.refresh_journal().await;
    assert_eq!(verifier.journal_ensemble(), NEW);
    // The new journal ensemble keeps enrolling.
    writer
        .enroll(keeper::member(K[4]), "a".into())
        .await
        .unwrap();
    verifier.refresh_journal().await;
    assert!(verifier.roster().get(K[4]).is_some());
}
