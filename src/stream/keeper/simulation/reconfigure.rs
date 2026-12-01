//! Seeded writer-driven reconfiguration on the shipped keeper
//! (`writer-driven-endgame.md`, section 5).
//!
//! Each seed loses one member's disk, enrolls two spares in its zone, and
//! runs one scenario against the live writer: a change under load with
//! batches crossing the link, a joiner lost during its catch-up or after its
//! admission, a writer crash with a pending link, a repairer racing the live
//! writer, a stale proposer on the old ensemble, a second loss, a key
//! rotation, or a lane timeout under load. Every acknowledged record must stay
//! durable on two members of the final ensemble, and a successor that knows
//! only the first ensemble must find the stream and read it back.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::{Journal, JournalError};
use parking_lot::Mutex;

use super::{
    E1, E2, NEW, OLD, READER, STREAM, STREAM_GENESIS,
    network::{ENSEMBLE, LEARNER, Network, SPARE, random, sleep},
    payload,
};
use crate::stream::{
    keeper::Limits,
    repair::{Outcome, repair_stream},
    wire::*,
    writer::{Reconfiguration, Writer},
};

static REPAIRER: Identity = Identity::from_static("urn:logkeeper:client:repair");
static CHECKER: Identity = Identity::from_static("urn:logkeeper:client:check");
const ZONES: [&str; 3] = ["a", "b", "c"];
const QUIET: Duration = Duration::from_secs(3600);
const SCENARIOS: u64 = 9;

fn writer(network: &Arc<Network>, identity: &Identity, lane_timeout: Duration) -> Writer {
    Writer::new_with_proposal(
        network.client(identity),
        ENSEMBLE,
        test_anchor(),
        network.next_proposal(),
    )
        .unwrap()
        .with_lane_timeout(lane_timeout)
}

/// The records a writer acknowledged, by position.
#[derive(Default)]
struct Acked(Mutex<Vec<(Lsn, Bytes)>>);

impl Acked {
    fn add(&self, at: Lsn, records: &[Bytes]) {
        let mut acked = self.0.lock();
        for (offset, record) in records.iter().enumerate() {
            acked.push((Lsn(at.0 + offset as u64), record.clone()));
        }
    }

    fn last(&self) -> Lsn {
        self.0
            .lock()
            .iter()
            .map(|(at, _)| *at)
            .max()
            .unwrap_or(Lsn(0))
    }
}

/// Append `records` at the next position, retrying a position whose outcome
/// is unknown. Returns the error of a definite refusal.
async fn append(
    writer: &Writer,
    epoch: Epoch,
    acked: &Acked,
    records: Vec<Bytes>,
) -> journal_contract::Result<Lsn> {
    let at = Lsn(acked.last().0 + 1);
    let result = writer.append(*STREAM, epoch, at, records.clone()).await;
    if result.is_ok() {
        acked.add(at, &records);
    }
    result
}

/// The newest `Reconfigure` link a member of the final ensemble serves.
async fn reconfigured_at(network: &Arc<Network>, keeper: KeeperId) -> Option<Lsn> {
    let Ok(Reply::Chain { links, .. }) = network
        .client(&CHECKER)
        .call(
            keeper,
            Request::Chain {
                stream: *STREAM,
                from: LinkIndex(0),
            },
        )
        .await
    else {
        return None;
    };
    links
        .into_iter()
        .rev()
        .find(|link| {
            matches!(
                link.link.kind,
                journal_history::LinkKind::Reconfigure { .. }
            )
        })
        .map(|link| link.link.at)
}

/// Replace `lost` until the change completes: a joiner that fails gives way
/// to the next spare, and a stream left degraded retries.
async fn replace(writer: &Writer, lost: KeeperId, seed: u64) {
    for _ in 0..8 {
        match writer.reconfigure_lost(*STREAM, lost).await {
            Ok(Reconfiguration::Reconfigured) => return,
            Ok(other) => panic!("seed {seed}: replacing {lost:?} ended {other:?}"),
            Err(error) => {
                eprintln!("seed {seed}: replacing {lost:?} failed: {error:?}");
                sleep(50).await;
            }
        }
    }
    panic!("seed {seed}: {lost:?} was never replaced");
}

/// Keep sealing above every fence until this writer holds the stream again.
async fn retake(writer: &Writer, mut epoch: Epoch) -> (Epoch, Lsn) {
    let mut last = None;
    // A writer and a repairer that keep fencing each other duel; backing off
    // lets one of them finish.
    for attempt in 0..200u64 {
        epoch = Epoch(epoch.0 + 1);
        match writer.seal(*STREAM, epoch).await {
            Ok(head) => return (epoch, head),
            Err(JournalError::Fenced { current }) => epoch = current,
            Err(error) => {
                last = Some(error);
                sleep(50 + attempt * 10).await;
            }
        }
    }
    panic!("the writer never retook the stream: {last:?}");
}

async fn seed_run(seed: u64) -> Vec<&'static str> {
    let mut rng = seed;
    let mut hits = Vec::new();
    let index = (seed % 3) as usize;
    let target = ENSEMBLE[index];
    let survivors: Vec<KeeperId> = ENSEMBLE.into_iter().filter(|id| *id != target).collect();
    let scenario = (seed / 3) % SCENARIOS;
    eprintln!("seed {seed}: scenario {scenario}, losing {target:?}");
    let network = Network::new(
        seed,
        Limits {
            max_record_bytes: 96,
            stream_quota_bytes: 1 << 20,
            round_bytes_per_stream: 4096,
            ..Limits::default()
        },
    );
    // Both spares share the lost keeper's zone.
    network.enroll(LEARNER, ZONES[index]);
    network.enroll(SPARE, ZONES[index]);
    let lane_timeout = if scenario == 8 {
        Duration::from_secs(5)
    } else {
        QUIET
    };
    let live = writer(&network, &OLD, lane_timeout);
    let acked = Acked::default();
    live.create(STREAM_GENESIS.clone()).await.unwrap();
    sleep(18).await;
    assert_eq!(live.seal(*STREAM, E1).await, Ok(Lsn(0)));
    for tag in 1..=3 {
        append(&live, E1, &acked, vec![payload(seed, tag)])
            .await
            .unwrap();
    }
    sleep(10 + random(&mut rng) % 30).await;
    network.lose_disk(target);
    let before = acked.last();
    // Keepers stopped for good: the final ensemble excludes them.
    let mut stopped: Vec<KeeperId> = Vec::new();

    match scenario {
        // A change under load. Batches keep committing across the link.
        0 => {
            let appending = async {
                let mut results = Vec::new();
                for tag in 0..12u8 {
                    let records = if tag % 3 == 0 {
                        vec![payload(seed, 32 + tag), payload(seed, 64 + tag)]
                    } else {
                        vec![payload(seed, 32 + tag)]
                    };
                    results.push(append(&live, E1, &acked, records).await);
                }
                results
            };
            let (results, changed) =
                tokio::join!(appending, live.reconfigure_lost(*STREAM, target));
            assert_eq!(changed, Ok(Reconfiguration::Reconfigured), "seed {seed}");
            for result in results {
                assert!(
                    result.is_ok(),
                    "seed {seed}: an append failed across the change: {result:?}"
                );
            }
            hits.push("live reconfigure under load");
            let at = reconfigured_at(&network, survivors[0]).await.unwrap();
            if at > before && at < acked.last() {
                hits.push("batch across reconfigure");
            }
        }
        // The first joiner is lost during its catch-up.
        1 => {
            let watching = async {
                for _ in 0..4000 {
                    sleep(1).await;
                    for spare in [LEARNER, SPARE] {
                        if network
                            .view(spare, *STREAM)
                            .is_some_and(|view| view.promised.is_some() && view.synced.is_none())
                        {
                            network.stop(spare);
                            return Some(spare);
                        }
                    }
                }
                None
            };
            let appending = async {
                for tag in 0..6u8 {
                    append(&live, E1, &acked, vec![payload(seed, 32 + tag)])
                        .await
                        .unwrap();
                    sleep(15).await;
                }
            };
            let (lost, changed, ()) =
                tokio::join!(watching, live.reconfigure_lost(*STREAM, target), appending);
            assert_eq!(changed, Ok(Reconfiguration::Reconfigured), "seed {seed}");
            if let Some(lost) = lost {
                stopped.push(lost);
                hits.push("joiner lost during catch-up");
            }
        }
        // The joiner is lost once it accepted the link: it still commits on
        // the survivors, and the writer replaces the joiner too.
        2 => {
            let watching = async {
                for _ in 0..4000 {
                    sleep(1).await;
                    for spare in [LEARNER, SPARE] {
                        if network
                            .ensemble(spare, *STREAM)
                            .is_some_and(|ensemble| ensemble.contains(&spare))
                        {
                            network.stop(spare);
                            return Some(spare);
                        }
                    }
                }
                None
            };
            let (lost, changed) = tokio::join!(watching, live.reconfigure_lost(*STREAM, target));
            assert_eq!(changed, Ok(Reconfiguration::Reconfigured), "seed {seed}");
            let lost = lost.expect("the joiner accepted the link");
            stopped.push(lost);
            hits.push("joiner lost after admission");
            append(&live, E1, &acked, vec![payload(seed, 40)])
                .await
                .unwrap();
            replace(&live, lost, seed).await;
        }
        // The writer crashes mid-change. A successor seals and finishes it.
        3 => {
            // Crash once a survivor accepted the link before it committed.
            let pending = || {
                survivors.iter().any(|&keeper| {
                    network
                        .view(keeper, *STREAM)
                        .is_some_and(|view| view.chain_tail > view.chain_head)
                })
            };
            let crashed = tokio::select! {
                _ = live.reconfigure_lost(*STREAM, target) => false,
                () = async {
                    while !pending() {
                        sleep(1).await;
                    }
                } => true,
            };
            drop(live);
            if crashed {
                hits.push("writer crash with pending link");
            }
            let successor = writer(&network, &NEW, QUIET);
            let (epoch, head) = retake(&successor, E1).await;
            assert!(head >= acked.last(), "seed {seed}: the seal lost a record");
            replace(&successor, target, seed).await;
            let at = Lsn(head.0 + 1);
            let record = payload(seed, 41);
            assert_eq!(
                successor
                    .append(*STREAM, epoch, at, vec![record.clone()])
                    .await,
                Ok(at)
            );
            acked.add(at, &[record]);
            return finish(&network, seed, &acked, &stopped, hits).await;
        }
        // The repairer seals the stream as idle and reconfigures it while the
        // live writer keeps appending and takes it back.
        4 => {
            let repairer = writer(&network, &REPAIRER, QUIET);
            let repairing = async {
                sleep(random(&mut rng) % 40).await;
                // The live writer takes the stream back whenever it is fenced,
                // so a pass can lose the race until the writer goes quiet.
                for _ in 0..40 {
                    let ensemble = survivors
                        .iter()
                        .find_map(|&keeper| network.ensemble(keeper, *STREAM))
                        .unwrap();
                    if !ensemble.contains(&target) {
                        return;
                    }
                    let transport = network.client(&REPAIRER);
                    let keepers = [ENSEMBLE[0], ENSEMBLE[1], ENSEMBLE[2], LEARNER, SPARE];
                    match repair_stream(&*transport, &repairer, &keepers, target, *STREAM).await {
                        Outcome::Reconfigured { .. } => return,
                        _ => sleep(40).await,
                    }
                }
                panic!("seed {seed}: the repairer never reconfigured the stream");
            };
            // The live writer appends until the repairer's seal fences it.
            // None of its acknowledged appends may be lost, and none that
            // committed may report `Fenced`.
            let writing = async {
                for tag in 0..10u8 {
                    match append(&live, E1, &acked, vec![payload(seed, 48 + tag)]).await {
                        Ok(_) => sleep(10).await,
                        Err(JournalError::Fenced { .. }) => return true,
                        Err(_) => sleep(10).await,
                    }
                }
                false
            };
            let ((), raced) = tokio::join!(repairing, writing);
            if raced {
                hits.push("repairer races live writer");
            }
            let (epoch, head) = retake(&live, Epoch(100)).await;
            replace(&live, target, seed).await;
            let at = Lsn(head.0 + 1);
            let record = payload(seed, 60);
            assert_eq!(
                live.append(*STREAM, epoch, at, vec![record.clone()]).await,
                Ok(at)
            );
            acked.add(at, &[record]);
            return finish(&network, seed, &acked, &stopped, hits).await;
        }
        // A proposer that knew the old ensemble follows the change.
        5 => {
            let stale = writer(&network, &READER, QUIET);
            assert!(stale.head(*STREAM).await.is_ok(), "seed {seed}");
            replace(&live, target, seed).await;
            append(&live, E1, &acked, vec![payload(seed, 42)])
                .await
                .unwrap();
            assert_eq!(
                stale.seal(*STREAM, E2).await,
                Ok(acked.last()),
                "seed {seed}: the stale proposer missed the change"
            );
            hits.push("stale proposer on old ensemble");
            append(&stale, E2, &acked, vec![payload(seed, 43)])
                .await
                .unwrap();
            return finish(&network, seed, &acked, &stopped, hits).await;
        }
        // A survivor drops out too: the stream lost a majority.
        6 => {
            network.isolate(Some(survivors[0]));
            assert_eq!(
                live.reconfigure_lost(*STREAM, target).await,
                Ok(Reconfiguration::Lost),
                "seed {seed}"
            );
            hits.push("second loss is lost");
            network.isolate(None);
            replace(&live, target, seed).await;
        }
        // A survivor rotates its key; then the lost member is replaced.
        7 => {
            let rotating = survivors[0];
            let slot = ENSEMBLE.iter().position(|id| *id == rotating).unwrap();
            let signer = journal_history::Signer::from_seed(&[seed as u8 ^ 0x5a; 32]);
            let member = journal_history::Member {
                keeper: rotating,
                key: signer.public_key(),
                attestation: None,
            };
            network.rekey(rotating, signer);
            network.enroll_member(member, ZONES[slot]);
            live.reconfigure(*STREAM, slot, rotating).await.unwrap();
            hits.push("key rotation");
            replace(&live, target, seed).await;
        }
        // The lost member's lane times out under load.
        _ => {
            for tag in 0..32u8 {
                append(&live, E1, &acked, vec![payload(seed, 32 + tag)])
                    .await
                    .unwrap();
                sleep(300).await;
            }
            let ensemble = network.ensemble(survivors[0], *STREAM).unwrap();
            assert!(
                !ensemble.contains(&target),
                "seed {seed}: no reconfiguration after the lane timeout"
            );
            hits.push("lane timeout under load");
        }
    }
    append(&live, E1, &acked, vec![payload(seed, 44)])
        .await
        .unwrap();
    finish(&network, seed, &acked, &stopped, hits).await
}

/// Check the final ensemble: two copies of every acknowledged record, and a
/// successor that knows only the first ensemble reads them all back.
async fn finish(
    network: &Arc<Network>,
    seed: u64,
    acked: &Acked,
    stopped: &[KeeperId],
    hits: Vec<&'static str>,
) -> Vec<&'static str> {
    let survivor = ENSEMBLE
        .into_iter()
        .find(|keeper| {
            network
                .ensemble(*keeper, *STREAM)
                .is_some_and(|e| e.contains(keeper))
        })
        .unwrap();
    let ensemble = network.ensemble(survivor, *STREAM).unwrap();
    let acked = acked.0.lock().clone();
    for (at, record) in &acked {
        assert!(
            network.copies(&ensemble, *STREAM, *at, record, false) >= 2,
            "seed {seed}: record {at:?} has fewer than two copies on {ensemble:?}"
        );
    }
    let checker = writer(network, &CHECKER, QUIET);
    let head = checker.seal(*STREAM, Epoch(1000)).await.unwrap();
    let last = acked.iter().map(|(at, _)| *at).max().unwrap_or(Lsn(0));
    assert!(head >= last, "seed {seed}: the final seal lost a record");
    // A page may end early, at a link that changes the ensemble: read on.
    let mut records = Vec::new();
    let mut next = Lsn(1);
    while next <= head {
        let page = checker
            .read(
                *STREAM,
                next,
                (head.0 - next.0 + 1) as usize,
                Duration::ZERO,
            )
            .await
            .unwrap();
        let Some((last, _)) = page.records.last() else {
            break;
        };
        next = Lsn(last.0 + 1);
        records.extend(page.records);
    }
    for (at, record) in &acked {
        assert!(
            records.contains(&(*at, record.clone())),
            "seed {seed}: record {at:?} is not readable"
        );
    }
    assert!(
        ensemble.iter().all(|keeper| !stopped.contains(keeper)),
        "seed {seed}: a stopped keeper governs {ensemble:?}"
    );
    sleep(20).await;
    hits
}

#[test]
fn seeded_reconfiguration() {
    let first = std::env::var("LOGKEEPER_SIM_FIRST_SEED").map_or(0, |value| value.parse().unwrap());
    let count: u64 =
        std::env::var("LOGKEEPER_SIM_SEEDS").map_or(64, |value| value.parse().unwrap());
    let mut coverage = std::collections::BTreeMap::<&str, usize>::new();
    for seed in first..first + count {
        let hits = super::simulation_runtime(seed)
            .block_on(async { tokio::time::timeout(Duration::from_secs(120), seed_run(seed)).await })
            .unwrap_or_else(|_| panic!("executor did not quiesce in seed {seed}"));
        for hit in hits {
            *coverage.entry(hit).or_default() += 1;
        }
    }
    if first == 0 && count >= 64 {
        for event in [
            "live reconfigure under load",
            "joiner lost during catch-up",
            "joiner lost after admission",
            "writer crash with pending link",
            "repairer races live writer",
            "stale proposer on old ensemble",
            "second loss is lost",
            "key rotation",
            "lane timeout under load",
            "batch across reconfigure",
        ] {
            assert!(
                coverage.contains_key(event),
                "missing reconfiguration coverage for {event}: {coverage:?}"
            );
        }
    }
    eprintln!(
        "reconfiguration seeds {first}..{}: {coverage:?}",
        first + count
    );
}
