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

mod custody {
    use std::{
        collections::BTreeMap, future::Future, panic::catch_unwind, sync::Arc, time::Duration,
    };

    use bytes::Bytes;
    use journal_contract::next::{BoxFuture, Result as JournalResult};
    use journal_history::kernel::Ballot;
    use journal_history::{
        KeeperId, LinkIndex, Lsn, Signer, StreamId,
        attest::{
            Anchor, Authority, Certificate, CertifiedCut, CertifiedLink, JournalProof, Leaf,
            Link as SignedLink, RosterEntry, RosterRecord,
            merkle::{self, Hasher, Sha256Tree},
            sign_round,
        },
        kernel::{Entry, Guard, IdentityId, Link, LinkKind, Member, Tenure},
    };
    use parking_lot::Mutex;

    use crate::stream::{
        keeper::kernel::{DepartedChain, JoinRole, KReply, KRequest, Life, Record},
        kwire::{CopyStatus, ListedStream, Reply, Request, Transport, TransportError},
        proposer::{
            driver::next::{KernelCalls, RoundStop, drive_round},
            holder::{HolderEvent, Success},
            outcome::Failure,
            seal::{Seal, SealOutcome},
        },
        repair::{
            authority::Basis,
            mutation::{Mutation, REPAIR_MUTATION},
            pass::{Repairer, Result as RepairResult},
        },
        writer::session::AuthoritySource,
    };

    use super::super::{
        random,
        repair::takeover::{Copy, QUIET, ballot, genesis, seal},
        simulation_runtime,
    };

    #[derive(Clone, Copy)]
    enum Control {
        None,
        RejectRepairerJoin,
        RejectFreshLearnerPromise,
        LoseFirstInstallReply,
        LoseFirstPromiseReply { guard_retry: bool },
        WriterCommitsAfterProbe,
        WriterSealsAfterProbe { publish_proof: bool },
        SilentProbe,
        ActiveLearner,
    }

    #[derive(Clone, Copy)]
    enum Impairment {
        Quarantined,
        Retired,
        Rekeyed,
        NoSpare,
        SpareInSurvivorZone,
    }

    struct World {
        now: u64,
        seed: u64,
        control: Control,
        copies: BTreeMap<KeeperId, Copy>,
        authority: Authority,
        retried_calls: BTreeMap<KeeperId, (Ballot, usize)>,
        first_custody_promise: Option<Ballot>,
    }

    impl World {
        fn publish_writer_proof(&mut self) {
            let first = &self.copies[&KeeperId(1)];
            let second = &self.copies[&KeeperId(2)];
            assert_eq!(first.log, second.log);
            for copy in [first, second] {
                assert!(
                    matches!(&copy.life, Life::Live(sigma) if sigma.cut == copy.log.len() as u64)
                );
            }
            let genesis = &self.authority.genesis;
            let stream = genesis.stream_id().unwrap();
            let mut previous = genesis.digest().unwrap();
            let mut leaves = Vec::new();
            let mut links = Vec::new();
            for entry in &first.log {
                match entry {
                    Entry::Record(Record::Payload(bytes)) => leaves.push(Leaf::new(bytes).hash()),
                    Entry::Record(Record::Leaf(_)) => panic!("writer fixture retains the payload"),
                    Entry::Link(entry) => {
                        let link = SignedLink {
                            stream,
                            index: LinkIndex(links.len() as u64 + 1),
                            previous,
                            entry: entry.clone(),
                        };
                        previous = link.digest().unwrap();
                        let mut certified = CertifiedLink {
                            link,
                            root: merkle::root::<Sha256Tree>(&leaves),
                            shares: Vec::new(),
                        };
                        let statement = certified.statement().unwrap();
                        certified.shares = (1u8..=2)
                            .flat_map(|id| {
                                sign_round(
                                    &Signer::from_seed(&[id; 32]),
                                    KeeperId(u128::from(id)),
                                    &[statement],
                                )
                            })
                            .collect();
                        links.push(certified);
                    }
                }
            }
            self.authority.links = links;
        }

        fn before_custody_promise(&mut self, contender: Ballot) {
            if let Some(first) = self.first_custody_promise {
                match self.control {
                    Control::WriterSealsAfterProbe { .. } => assert_eq!(
                        contender, first,
                        "scenario 2: custody opened another ballot after being fenced"
                    ),
                    Control::LoseFirstInstallReply => assert_eq!(
                        contender, first,
                        "scenario 6: custody opened another ballot after losing install replies"
                    ),
                    _ => {}
                }
            } else {
                let writer = ballot(1, 1, Tenure::Writer);
                match self.control {
                    Control::WriterCommitsAfterProbe
                    | Control::SilentProbe
                    | Control::ActiveLearner => {
                        for keeper in [KeeperId(1), KeeperId(2)] {
                            self.copies
                                .get_mut(&keeper)
                                .unwrap()
                                .append(self.now, writer);
                        }
                    }
                    Control::WriterSealsAfterProbe { publish_proof } => {
                        let newer = ballot(3, 10, Tenure::Writer);
                        for keeper in [KeeperId(1), KeeperId(2)] {
                            let copy = self.copies.get_mut(&keeper).unwrap();
                            assert!(matches!(
                                copy.step(
                                    self.now,
                                    newer,
                                    KRequest::Promise {
                                        b: newer,
                                        guard: Guard::Quiet { ms: QUIET / 2 },
                                    },
                                ),
                                KReply::Promised { .. }
                            ));
                            assert_eq!(
                                copy.step(
                                    self.now,
                                    newer,
                                    KRequest::Accept {
                                        b: newer,
                                        start: 2,
                                        entries: vec![seal(newer, Lsn(1))],
                                        cut: 3,
                                        floor: Lsn(1),
                                    },
                                ),
                                KReply::Accepted { len: 3 }
                            );
                        }
                        if publish_proof {
                            self.publish_writer_proof();
                        }
                    }
                    _ => {}
                }
                self.first_custody_promise = Some(contender);
            }
        }

        fn reply(
            &mut self,
            keeper: KeeperId,
            b: Ballot,
            request: KRequest<Bytes>,
        ) -> KReply<Bytes> {
            if b.tenure == Tenure::Custody
                && let KRequest::Promise { b: contender, .. } = &request
            {
                self.before_custody_promise(*contender);
            }
            let copy = self
                .copies
                .get_mut(&keeper)
                .expect("known simulated endpoint");
            if b.tenure == Tenure::Custody {
                match (self.control, &request) {
                    (Control::RejectRepairerJoin, KRequest::Join { .. }) => {
                        return KReply::Unauthorized;
                    }
                    (
                        Control::LoseFirstPromiseReply { guard_retry: true },
                        KRequest::Promise { b, .. },
                    ) if matches!(&copy.life, Life::Live(sigma) if sigma.promised == Some(*b))
                        && self.now - copy.touched < QUIET =>
                    {
                        return KReply::Active { quiet_ms: QUIET };
                    }
                    (Control::RejectFreshLearnerPromise, KRequest::Promise { .. }) if matches!(&copy.life, Life::Live(sigma) if sigma.promised.is_none()) =>
                    {
                        return KReply::Active { quiet_ms: QUIET };
                    }
                    _ => {}
                }
            }
            copy.step(self.now, b, request)
        }
    }

    struct Environment {
        world: Mutex<World>,
        known: Basis,
        anchor: Arc<Anchor>,
    }

    struct Endpoint {
        environment: Arc<Environment>,
        caller: Ballot,
    }

    impl Environment {
        fn new(seed: u64, control: Control, impairment: Impairment) -> Self {
            let genesis = genesis();
            let issuer = ballot(1, 1, Tenure::Writer);
            let now = QUIET + 10;
            let mut copies = BTreeMap::new();
            for id in 1..=5 {
                let mut copy = if id <= 3 {
                    let mut copy = Copy::writer_copy(id, issuer, 0);
                    copy.append(1, issuer);
                    copy
                } else {
                    let mut copy = Copy::empty(id);
                    copy.touched = now;
                    copy
                };
                if id == 3 {
                    match impairment {
                        Impairment::Quarantined
                        | Impairment::NoSpare
                        | Impairment::SpareInSurvivorZone => {
                            copy.life = Life::Gone;
                            copy.log.clear();
                        }
                        Impairment::Rekeyed => copy.key = Signer::from_seed(&[33; 32]).public_key(),
                        Impairment::Retired => {}
                    }
                }
                if matches!(impairment, Impairment::NoSpare) {
                    if id == 4 {
                        copy.life = Life::Departed(DepartedChain {
                            links: Vec::new(),
                            committed_links: LinkIndex(0),
                        });
                    } else if id == 5 {
                        copy.life = Life::Gone;
                    }
                }
                copies.insert(KeeperId(u128::from(id)), copy);
            }
            if matches!(impairment, Impairment::SpareInSurvivorZone) {
                copies.get_mut(&KeeperId(5)).unwrap().life = Life::Gone;
            }
            if matches!(control, Control::ActiveLearner) {
                assert_eq!(
                    copies.get_mut(&KeeperId(5)).unwrap().step(
                        now,
                        issuer,
                        KRequest::Join {
                            genesis: genesis.clone(),
                            role: JoinRole::Learn,
                        },
                    ),
                    KReply::Joined
                );
            }
            let mut initial: Vec<_> = genesis
                .members
                .iter()
                .map(|(member, zone)| RosterEntry {
                    member: *member,
                    zone: zone.clone(),
                    attestation: None,
                })
                .collect();
            initial.extend([
                RosterEntry {
                    member: Member {
                        keeper: KeeperId(4),
                        key: Signer::from_seed(&[4; 32]).public_key(),
                    },
                    zone: if matches!(impairment, Impairment::SpareInSurvivorZone) {
                        "1".into()
                    } else {
                        "3".into()
                    },
                    attestation: None,
                },
                RosterEntry {
                    member: Member {
                        keeper: KeeperId(5),
                        key: Signer::from_seed(&[5; 32]).public_key(),
                    },
                    zone: "5".into(),
                    attestation: None,
                },
            ]);
            let params = journal_history::kernel::Params {
                n: 5,
                ..genesis.params
            };
            let anchor = Anchor::new(genesis.journal, params, initial).unwrap();
            let journal = match impairment {
                Impairment::Quarantined | Impairment::NoSpare | Impairment::SpareInSurvivorZone => {
                    JournalProof::default()
                }
                Impairment::Retired => roster_record(&anchor, RosterRecord::Retire(KeeperId(3))),
                Impairment::Rekeyed => {
                    let third = RosterEntry {
                        member: Member {
                            keeper: KeeperId(3),
                            key: copies[&KeeperId(3)].key,
                        },
                        ..anchor.initial()[2].clone()
                    };
                    roster_record(&anchor, RosterRecord::Rotate(third))
                }
            };
            let authority = Authority {
                genesis: genesis.clone(),
                journal,
                links: Vec::new(),
            };
            let known =
                Basis::verify(&anchor, genesis.stream_id().unwrap(), authority.clone()).unwrap();
            Self {
                world: Mutex::new(World {
                    now,
                    seed,
                    control,
                    copies,
                    authority,
                    retried_calls: BTreeMap::new(),
                    first_custody_promise: None,
                }),
                known,
                anchor: Arc::new(anchor),
            }
        }
    }

    fn roster_record(anchor: &Anchor, record: RosterRecord) -> JournalProof {
        let ballots = |statement| {
            (1u8..=3)
                .flat_map(|id| {
                    sign_round(
                        &Signer::from_seed(&[id; 32]),
                        KeeperId(u128::from(id)),
                        &[statement],
                    )
                })
                .collect()
        };
        let mut link = CertifiedLink {
            link: SignedLink {
                stream: anchor.stream(),
                index: LinkIndex(1),
                previous: anchor.genesis().digest().unwrap(),
                entry: Link {
                    epoch: 1,
                    at: Lsn(0),
                    kind: LinkKind::Seal {
                        proposal: 100,
                        tenure: Tenure::Writer,
                    },
                },
            },
            root: Sha256Tree::empty(),
            shares: Vec::new(),
        };
        let mut statement = link.statement().unwrap();
        link.shares = ballots(statement);
        let leaf = Leaf::new(&record.bytes().unwrap());
        statement.size = 1;
        statement.root = leaf.hash();
        JournalProof {
            links: vec![link],
            cut: Some(CertifiedCut {
                head: Certificate {
                    statement,
                    shares: ballots(statement),
                },
                end: Lsn(1),
                root: leaf.hash(),
                path: Vec::new(),
            }),
            roster_records: vec![record],
        }
    }

    impl AuthoritySource for Environment {
        fn locate(&self, stream: StreamId) -> BoxFuture<'_, JournalResult<Authority>> {
            Box::pin(async move {
                assert_eq!(stream, self.known.chain().stream());
                Ok(self.world.lock().authority.clone())
            })
        }

        fn roster(&self) -> BoxFuture<'_, JournalResult<JournalProof>> {
            Box::pin(async { Ok(self.world.lock().authority.journal.clone()) })
        }
    }

    impl Transport for Endpoint {
        fn identity_id(&self) -> IdentityId {
            self.caller.identity
        }

        fn call(
            &self,
            keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            Box::pin(async move {
                let environment = &self.environment;
                let delay = random(&mut environment.world.lock().seed) % 4;
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let mut world = environment.world.lock();
                let stream = environment.known.chain().stream();
                match request {
                    Request::List { cursor, member, .. } => {
                        assert_eq!(member, KeeperId(0));
                        let copy = &world.copies[&keeper];
                        let status = match copy.life {
                            Life::Live(_) => Some(CopyStatus::Live),
                            Life::Departed(_) => Some(CopyStatus::Departed),
                            Life::Gone => Some(CopyStatus::Gone),
                            Life::Absent => None,
                        };
                        let stream_row =
                            status
                                .filter(|_| cursor.is_none())
                                .map(|status| ListedStream {
                                    stream,
                                    status,
                                    ensemble: Vec::new(),
                                });
                        Ok(Reply::Listed(stream_row.into_iter().collect()))
                    }
                    Request::Kernel {
                        stream: target,
                        kernel,
                        ..
                    } => {
                        assert_eq!(target, stream);
                        if matches!(world.control, Control::SilentProbe)
                            && keeper == KeeperId(2)
                            && matches!(&kernel, KRequest::Observe { b: None, .. })
                        {
                            return Err(TransportError::TimedOut);
                        }
                        let watched_ballot = match (world.control, &kernel) {
                            (Control::LoseFirstInstallReply, KRequest::Accept { b, .. })
                            | (
                                Control::LoseFirstPromiseReply { .. },
                                KRequest::Promise { b, .. },
                            ) if keeper == KeeperId(1) || keeper == KeeperId(2) => Some(*b),
                            _ => None,
                        };
                        let reply = world.reply(keeper, self.caller, kernel);
                        if let Some(b) = watched_ballot {
                            let (first_ballot, count) =
                                world.retried_calls.entry(keeper).or_insert((b, 0));
                            assert_eq!(*first_ballot, b);
                            *count += 1;
                            if *count == 1 {
                                assert!(matches!(
                                    reply,
                                    KReply::Accepted { .. } | KReply::Promised { .. }
                                ));
                                return Err(TransportError::TimedOut);
                            }
                        }
                        Ok(Reply::kernel(reply))
                    }
                    _ => panic!("unexpected custody RPC"),
                }
            })
        }
    }

    fn custody_pass(environment: &Arc<Environment>) -> Repairer {
        let all: Vec<_> = environment.world.lock().copies.keys().copied().collect();
        let endpoint = Endpoint {
            environment: environment.clone(),
            caller: ballot(0, 9, Tenure::Custody),
        };
        Repairer::for_transport(
            Arc::new(endpoint),
            environment.anchor.clone(),
            environment.clone(),
            all,
            Duration::from_secs(3),
            1,
        )
    }

    fn simulate<T>(seed: u64, mutation: Option<Mutation>, scenario: impl Future<Output = T>) -> T {
        simulation_runtime(seed).block_on(REPAIR_MUTATION.scope(mutation, scenario))
    }

    fn check_blocked_custody(seed: u64, mutation: Option<Mutation>, control: Control) {
        simulate(seed, mutation, async {
            let env = Arc::new(Environment::new(seed, control, Impairment::Quarantined));
            let report = custody_pass(&env).pass().await;
            let world = env.world.lock();
            let (expected, writer) = match control {
                Control::SilentProbe => {
                    assert!(
                        world.first_custody_promise.is_none(),
                        "scenario 1: a single quiet Observe cannot start custody"
                    );
                    (RepairResult::Unknown, ballot(1, 1, Tenure::Writer))
                }
                Control::ActiveLearner => {
                    assert!(
                        world.first_custody_promise.is_none(),
                        "scenario 1: an active learner must block custody"
                    );
                    (RepairResult::Active, ballot(1, 1, Tenure::Writer))
                }
                Control::WriterCommitsAfterProbe => {
                    assert!(world.first_custody_promise.is_some());
                    (RepairResult::Active, ballot(1, 1, Tenure::Writer))
                }
                Control::WriterSealsAfterProbe { publish_proof } => {
                    assert!(world.first_custody_promise.is_some());
                    let result = if publish_proof {
                        RepairResult::Active
                    } else {
                        RepairResult::Unknown
                    };
                    (result, ballot(3, 10, Tenure::Writer))
                }
                _ => unreachable!("expected a preflight or racing writer scenario"),
            };
            assert_eq!(report.results, [(env.known.chain().stream(), expected)]);
            for keeper in [KeeperId(1), KeeperId(2)] {
                let copy = &world.copies[&keeper];
                assert!(matches!(&copy.life, Life::Live(sigma) if sigma.promised == Some(writer)));
                if matches!(control, Control::WriterCommitsAfterProbe) {
                    assert!(matches!(copy.log.last(), Some(Entry::Record(_))));
                    assert_eq!(copy.log.len(), 3);
                }
            }
        });
    }

    #[test]
    fn scenario_1_writer_commit_after_probe() {
        let mutation = Mutation::selected();
        for control in [
            Control::WriterCommitsAfterProbe,
            Control::SilentProbe,
            Control::ActiveLearner,
        ] {
            check_blocked_custody(17, mutation, control);
        }
    }

    #[test]
    fn scenario_2_writer_seals_after_probe() {
        for publish_proof in [true, false] {
            check_blocked_custody(
                17,
                Mutation::selected(),
                Control::WriterSealsAfterProbe { publish_proof },
            );
        }
    }

    async fn restore_for(seed: u64, control: Control, impairment: Impairment) -> RepairResult {
        let env = Arc::new(Environment::new(seed, control, impairment));
        let repairer = custody_pass(&env);
        let report = repairer.pass().await;
        assert!(report.incomplete_listings.is_empty());
        let [(stream, result)] = report.results.try_into().expect("one parked stream");
        assert_eq!(stream, env.known.chain().stream());
        if matches!(result, RepairResult::Restored { .. }) {
            let world = env.world.lock();
            let target = match impairment {
                Impairment::Rekeyed => KeeperId(3),
                _ => KeeperId(4),
            };
            let spare = &world.copies[&target];
            let Life::Live(image) = &spare.life else {
                panic!("spare must be live after the holder's barrier");
            };
            assert!(
                image.cut >= 3,
                "the spare still needs the old writer's prefix"
            );
            assert!(spare.log.iter().any(|e| matches!(e, Entry::Record(_))));
            assert!(
                spare.log.iter().any(|entry| matches!(entry,
                    Entry::Link(Link { kind: LinkKind::Reconfigure { member, .. }, .. })
                        if member.keeper == target && member.key == spare.key
                )),
                "the restored copy must hold the link that grants it a vote"
            );
        }
        result
    }

    #[test]
    fn custodian_restores_an_idle_stream() {
        let mutation = Mutation::selected();
        for seed in 0..256 {
            check_quarantine_restore(seed, mutation);
        }
    }

    fn check_quarantine_restore(seed: u64, mutation: Option<Mutation>) {
        let result = simulate(
            seed,
            mutation,
            restore_for(seed, Control::None, Impairment::Quarantined),
        );
        assert_eq!(
            result,
            RepairResult::Restored {
                epoch: 2,
                discarded: 0
            },
            "scenario 6: quarantined member must be restored (seed {seed})"
        );
    }

    #[test]
    fn control_nk10() {
        let result = simulation_runtime(7).block_on(restore_for(
            7,
            Control::RejectRepairerJoin,
            Impairment::Quarantined,
        ));
        assert_eq!(
            result,
            RepairResult::Unknown,
            "rejecting the repairer Join must stall restoration"
        );
    }

    #[test]
    fn control_nk13() {
        let result = simulation_runtime(7).block_on(restore_for(
            7,
            Control::RejectFreshLearnerPromise,
            Impairment::Quarantined,
        ));
        assert_eq!(
            result,
            RepairResult::Unknown,
            "guarding a fresh learner must stall restoration"
        );
    }

    #[test]
    fn control_nk6() {
        let seed = 8;
        simulation_runtime(seed).block_on(async {
            for (guard_retry, expected) in [
                (
                    false,
                    RepairResult::Restored {
                        epoch: 2,
                        discarded: 0,
                    },
                ),
                (true, RepairResult::Active),
            ] {
                let env = Arc::new(Environment::new(
                    seed,
                    Control::LoseFirstPromiseReply { guard_retry },
                    Impairment::Quarantined,
                ));
                assert_eq!(
                    custody_pass(&env).pass().await.results,
                    [(env.known.chain().stream(), expected)],
                    "guarding the identical retry stalls restoration after the lost promises"
                );
                let world = env.world.lock();
                assert_eq!(world.retried_calls.len(), 2);
                assert!(world.retried_calls.values().all(|(_, count)| *count > 1));
            }
        });
    }

    #[test]
    fn custody_retries_lost_install_replies_under_the_same_ballot() {
        check_install_retry(8, Mutation::selected());
    }

    fn check_install_retry(seed: u64, mutation: Option<Mutation>) {
        simulate(seed, mutation, async {
            let env = Arc::new(Environment::new(
                seed,
                Control::LoseFirstInstallReply,
                Impairment::Quarantined,
            ));
            assert_eq!(
                custody_pass(&env).pass().await.results,
                [(
                    env.known.chain().stream(),
                    RepairResult::Restored {
                        epoch: 2,
                        discarded: 0,
                    },
                )]
            );
            let world = env.world.lock();
            assert_eq!(world.retried_calls.len(), 2);
            assert!(world.retried_calls.values().all(|(_, count)| *count > 1));
        });
    }

    #[test]
    fn writer_retakes_custody_immediately_and_finishes_the_move() {
        let seed = 41;
        simulation_runtime(seed).block_on(async {
            let env = Arc::new(Environment::new(
                seed,
                Control::None,
                Impairment::Quarantined,
            ));
            let stream = env.known.chain().stream();
            let driver = |caller| -> Arc<dyn Transport> {
                Arc::new(Endpoint {
                    environment: env.clone(),
                    caller,
                })
            };
            for b in [ballot(2, 9, Tenure::Custody), ballot(3, 10, Tenure::Writer)] {
                if b.tenure == Tenure::Writer {
                    let mut guarded_calls = KernelCalls::new(driver(b), stream);
                    let mut guarded = Seal::new(
                        env.known.known(),
                        b,
                        Guard::Quiet { ms: QUIET / 2 },
                        |bytes: &Bytes| Leaf::new(bytes).payload_sha256,
                    );
                    assert!(matches!(
                        drive_round(&mut guarded_calls, |event| guarded.advance(event)).await,
                        RoundStop::Resolved(SealOutcome::Refused(Failure::Active { quiet_ms }))
                            if quiet_ms == QUIET / 2
                    ));
                }
                let mut calls = KernelCalls::new(driver(b), stream);
                let mut machine = Seal::new(env.known.known(), b, Guard::None, |bytes: &Bytes| {
                    Leaf::new(bytes).payload_sha256
                });
                let RoundStop::Resolved(SealOutcome::Sealed { mut holder, .. }) =
                    drive_round(&mut calls, |event| machine.advance(event)).await
                else {
                    panic!("custody and direct writer seals must complete");
                };
                if b.tenure == Tenure::Writer {
                    let mut move_request = Some(HolderEvent::StartMove {
                        ticket: 1,
                        slot: 2,
                        replacement: (
                            Member {
                                keeper: KeeperId(4),
                                key: Signer::from_seed(&[4; 32]).public_key(),
                            },
                            "3".into(),
                        ),
                        roster_at: Lsn(0),
                    });
                    let move_result = drive_round(&mut calls, |event| {
                        let mut effects = holder.advance(HolderEvent::Round(event));
                        if let Some(request) = move_request.take_if(|_| !holder.has_pending_send())
                        {
                            effects.extend(holder.advance(request));
                        }
                        effects
                    })
                    .await;
                    let RoundStop::Resolved(result) = move_result else {
                        panic!("the retaking writer should finish the move");
                    };
                    assert!(matches!(result.result, Ok(Success::Moved(_))));
                    assert_eq!(holder.ballot(), b);
                    assert_eq!(holder.published_head(), Lsn(1));
                }
            }
        });
    }

    #[test]
    fn unavailable_copy_rows_are_never_reused_as_spares() {
        let mutation = Mutation::selected();
        for impairment in [Impairment::NoSpare, Impairment::SpareInSurvivorZone] {
            check_no_spare(5, mutation, impairment);
        }
    }

    fn check_no_spare(seed: u64, mutation: Option<Mutation>, impairment: Impairment) {
        simulate(seed, mutation, async {
            let env = Arc::new(Environment::new(seed, Control::None, impairment));
            let repairer = custody_pass(&env);
            for _ in 0..10 {
                let report = repairer.pass().await;
                assert!(
                    env.world.lock().first_custody_promise.is_none(),
                    "scenario 5: custody started without an eligible spare"
                );
                assert_eq!(
                    report.results,
                    [(env.known.chain().stream(), RepairResult::Degraded)]
                );
            }
            let world = env.world.lock();
            assert!(
                world
                    .copies
                    .values()
                    .filter(|copy| matches!(copy.life, Life::Live(_)))
                    .all(|copy| copy.log.len() == 2)
            );
        });
    }

    #[test]
    fn custodian_moves_retired_and_rekeyed_members_without_losing_the_prefix() {
        let mutation = Mutation::selected();
        for seed in 0..256 {
            check_retirement_restore(seed, mutation);
            simulate(seed, mutation, async {
                let rekeyed = restore_for(seed, Control::None, Impairment::Rekeyed).await;
                assert_eq!(
                    rekeyed,
                    RepairResult::Restored {
                        epoch: 2,
                        discarded: 0
                    },
                    "rekeyed seed {seed}"
                );
            });
        }
    }

    fn check_retirement_restore(seed: u64, mutation: Option<Mutation>) {
        let result = simulate(
            seed,
            mutation,
            restore_for(seed, Control::None, Impairment::Retired),
        );
        assert_eq!(
            result,
            RepairResult::Restored {
                epoch: 2,
                discarded: 1
            },
            "scenario 6: retired member must be restored (seed {seed})"
        );
    }

    macro_rules! repair_controls {
        ($($test:ident: $mutation:ident, $scenario:ident($seed:literal $(, $case:expr)?), $failure:literal;)*) => {
            $(
                #[test]
                fn $test() {
                    let error = catch_unwind(|| $scenario($seed, Some(Mutation::$mutation) $(, $case)?))
                        .expect_err("the mutated scenario must fail");
                    let message = error.downcast_ref::<String>().map(String::as_str)
                        .or_else(|| error.downcast_ref::<&str>().copied());
                    assert!(message.is_some_and(|text| text.contains($failure)),
                        "expected scenario failure {:?}, got {message:?}", $failure);
                }
            )*
        };
    }

    repair_controls! {
        control_nr1: SealBeforeSpare, check_no_spare(5, Impairment::NoSpare),
            "scenario 5: custody started without an eligible spare";
        control_nr2: SealAtMax, check_quarantine_restore(7),
            "scenario 6: quarantined member must be restored";
        control_nr3: SilentIsQuiet, check_blocked_custody(17, Control::SilentProbe),
            "scenario 1: a single quiet Observe cannot start custody";
        control_nr4: IgnoreLearners, check_blocked_custody(17, Control::ActiveLearner),
            "scenario 1: an active learner must block custody";
        control_nr5: ResealOnFenced, check_blocked_custody(17, Control::WriterSealsAfterProbe { publish_proof: true }),
            "scenario 2: custody opened another ballot after being fenced";
        control_nr6: FreshEpochOnUnavailable, check_install_retry(8),
            "scenario 6: custody opened another ballot after losing install replies";
        control_nr7: QuorumOffByOne, check_blocked_custody(17, Control::SilentProbe),
            "scenario 1: a single quiet Observe cannot start custody";
        control_nr8: NotFoundNotLost, check_quarantine_restore(7),
            "scenario 6: quarantined member must be restored";
        control_nr9: RetiredNotLost, check_retirement_restore(7),
            "scenario 6: retired member must be restored";
        control_nr10: DomainBlindSpare, check_no_spare(5, Impairment::SpareInSurvivorZone),
            "scenario 5: custody started without an eligible spare";
    }
}
