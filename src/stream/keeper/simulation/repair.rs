//! Seeded keeper loss with automatic repair racing a live writer on the shipped keeper
//! (`writer-driven-endgame.md`, section 5.6).
//!
//! Each seed loses one keeper's disk, then runs the repairer against a parked stream and
//! an active stream while the active writer keeps appending and taking the stream back
//! whenever it is fenced. The repairer acts on a stream only once its holders report it
//! idle, so it can seal a writer that was merely quiet. A survivor can drop out during
//! repair (a second loss) and a repair pass can be cut off mid-replacement (a repairer
//! crash). In one seed in four, a spare also holds a learner copy of both streams that no
//! change will ever admit: the repairer must discard it. The final state must be the
//! replacement ensemble on every member, with every acknowledged record durable and the
//! active stream's history linearizable.

use std::{
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use journal_contract::{
    BoxFuture, JournalError,
    conformance::history::{Op, Value},
};

use super::network::{ENSEMBLE, LEARNER, Network, SPARE, sleep};
use super::{
    E1, History, LIMITS, NEW, OLD, READER, STREAM, STREAM_GENESIS, network::random, payload,
    position, writer,
};
use crate::stream::{
    keeper::Limits,
    repair::{Outcome, Repairer},
    wire::*,
    writer::Writer,
};

static PARKED_GENESIS: LazyLock<Genesis> = LazyLock::new(|| test_genesis(2, ENSEMBLE));
static PARKED: LazyLock<StreamId> = LazyLock::new(|| PARKED_GENESIS.stream_id());
static REPAIRER: Identity = Identity::from_static("urn:logkeeper:client:repair");
/// How long every holder must report a stream idle before the repairer acts.
/// The live writer pauses for longer than this between some of its appends.
const IDLE_AFTER: Duration = Duration::from_millis(20);

/// Fails every call after its budget, as if the repairer process died there.
struct Crashing {
    inner: Arc<dyn Transport>,
    budget: AtomicUsize,
}

impl Transport for Crashing {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        if self
            .budget
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            self.inner.call(keeper, request)
        } else {
            Box::pin(async { Err(TransportError::Unreachable) })
        }
    }
}

/// Records each seal of the history's stream in the history before sending it.
struct Recording {
    inner: Arc<dyn Transport>,
    history: Arc<History>,
}

impl Recording {
    fn record(&self, request: &Request) {
        match request {
            Request::Seal { stream, epoch, .. } if *stream == *STREAM => {
                self.history.external_seal(&REPAIRER, *epoch)
            }
            Request::Envelope(requests) => requests.iter().for_each(|request| self.record(request)),
            _ => {}
        }
    }
}

impl Transport for Recording {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        self.record(&request);
        self.inner.call(keeper, request)
    }
}

async fn seed_run(seed: u64) -> Vec<&'static str> {
    let mut rng = seed;
    let mut hits = Vec::new();
    let target = ENSEMBLE[(seed % 3) as usize];
    let survivors: Vec<_> = ENSEMBLE.into_iter().filter(|&id| id != target).collect();
    let next = ENSEMBLE.map(|id| if id == target { LEARNER } else { id });
    let zones = ["a", "b", "c"];
    let network = Network::new(
        seed,
        Limits {
            max_record_bytes: LIMITS.max_record_bytes as u32,
            stream_quota_bytes: LIMITS.stream_quota_bytes,
            round_bytes_per_stream: 112,
            ..Limits::default()
        },
    );
    // The spare enrolls in the zone of the keeper the seed loses.
    network.enroll(LEARNER, zones[(seed % 3) as usize]);
    // One seed in four leaves a learner copy behind on a spare that no change
    // admits: its zone is a survivor's, so no replacement ever takes it.
    let orphan = seed % 4 == 1;
    let mut keepers = vec![ENSEMBLE[0], ENSEMBLE[1], ENSEMBLE[2], LEARNER];
    if orphan {
        network.enroll(SPARE, zones[((seed + 1) % 3) as usize]);
        keepers.push(SPARE);
    }
    let history = Arc::new(History::new(&network));

    // A parked stream: its writer commits and goes away.
    {
        let parked = writer(&network, &NEW, ENSEMBLE);
        use journal_contract::Journal;
        parked.create(PARKED_GENESIS.clone()).await.unwrap();
        sleep(18).await;
        parked.seal(*PARKED, E1).await.unwrap();
        for at in 1..=2 {
            parked
                .append(*PARKED, E1, Lsn(at), vec![payload(seed, at as u8)])
                .await
                .unwrap();
        }
    }
    let old = writer(&network, &OLD, ENSEMBLE);
    history
        .call(&old, &OLD, Op::Create(STREAM_GENESIS.clone()))
        .await
        .unwrap();
    sleep(18).await;
    if orphan {
        for genesis in [&*STREAM_GENESIS, &*PARKED_GENESIS] {
            let join = Request::Join {
                stream: genesis.stream_id(),
                authority: journal_history::Authority {
                    journal: Vec::new(),
                    genesis: genesis.clone(),
                    links: Vec::new(),
                },
            };
            assert_eq!(
                network.client(&OLD).call(SPARE, join).await.unwrap(),
                Reply::Joined
            );
        }
    }
    assert_eq!(
        position(history.call(&old, &OLD, Op::Seal(E1)).await),
        Lsn(0)
    );
    position(
        history
            .call(&old, &OLD, Op::Append(E1, Lsn(1), vec![payload(seed, 1)]))
            .await,
    );
    sleep(30).await;
    network.lose_disk(target);
    let crash = (random(&mut rng) % 40) as usize;
    let outage = random(&mut rng);
    let pause = random(&mut rng);

    // The live writer keeps appending and retakes the stream whenever it is fenced.
    let writing = async {
        let mut epoch = E1;
        let mut at = Lsn(2);
        let mut tag = 16u8;
        let mut raced = false;
        for _ in 0..24 {
            if at > Lsn(4) {
                break;
            }
            tag = tag.wrapping_add(1);
            match history
                .call(&old, &OLD, Op::Append(epoch, at, vec![payload(seed, tag)]))
                .await
            {
                Ok(_) => at = Lsn(at.0 + 1),
                Err(error) => {
                    let current = match error {
                        JournalError::Fenced { current } => {
                            raced = true;
                            current
                        }
                        _ => epoch,
                    };
                    sleep(10 + (pause >> (tag % 32)) % 30).await;
                    epoch = Epoch(current.0.max(epoch.0) + 1);
                    if let Ok(Value::Position(head)) =
                        history.call(&old, &OLD, Op::Seal(epoch)).await
                    {
                        at = Lsn(head.0 + 1);
                    }
                }
            }
        }
        raced
    };

    // The repairer's seals of the live stream enter the history as unacknowledged
    // seals, so the writer's `Fenced` replies name epochs the history knows.
    let repairer: Arc<dyn Transport> = Arc::new(Recording {
        inner: network.client(&REPAIRER),
        history: history.clone(),
    });
    let repairer_on = |transport: &Arc<dyn Transport>| {
        let writer = Writer::new_with_proposal(
            transport.clone(),
            keepers.clone(),
            test_anchor(),
            network.next_proposal(),
        )
        .unwrap();
        Repairer::new(transport.clone(), writer, keepers.clone(), IDLE_AFTER)
    };
    // Repair passes, the first cut off after a seeded number of calls.
    let repairing = async {
        sleep(outage % 40).await;
        let crashing = Crashing {
            inner: network.client(&REPAIRER),
            budget: AtomicUsize::new(crash),
        };
        let crashing: Arc<dyn Transport> = Arc::new(Recording {
            inner: Arc::new(crashing),
            history: history.clone(),
        });
        let first = repairer_on(&crashing).repair(target, &[]).await;
        if first
            .outcomes
            .iter()
            .any(|(_, outcome)| matches!(outcome, Outcome::Failed(_)))
        {
            hits.push("repairer crash");
        }
        let mut done = first.pending() == 0 && first.listed > 0;
        for _ in 0..12 {
            if done {
                break;
            }
            let report = repairer_on(&repairer).repair(target, &[]).await;
            done = report.pending() == 0;
            sleep(25).await;
        }
    };

    // A survivor drops out for a while during repair: a second loss.
    let second = survivors[(outage % 2) as usize];
    let losing = async {
        if outage % 3 == 0 {
            sleep(5 + outage % 50).await;
            network.isolate(Some(second));
            sleep(20 + (outage >> 8) % 80).await;
            network.isolate(None);
            true
        } else {
            false
        }
    };
    let (raced, _, isolated) = tokio::join!(writing, repairing, losing);
    if isolated {
        hits.push("second loss during repair");
    }
    if raced {
        hits.push("live writer fenced by repair");
    }
    network.isolate(None);
    // Converge: passes after the faults end must finish every stream.
    let converging = repairer_on(&repairer);
    let mut report = converging.repair(target, &[]).await;
    for _ in 0..4 {
        if report.pending() == 0 {
            break;
        }
        sleep(30).await;
        report = converging.repair(target, &[]).await;
    }
    assert_eq!(report.pending(), 0, "seed {seed}: {report:?}");
    hits.push("keeper loss repaired");
    if orphan {
        // The pass that finished the change, or an earlier one, dropped the
        // spare's copies and kept only the chain.
        for stream in [*STREAM, *PARKED] {
            assert!(
                network.departed(SPARE, stream),
                "seed {seed}: the orphan learner copy of {stream:?} stayed"
            );
        }
        hits.push("orphan learner discarded");
    }

    for stream in [*STREAM, *PARKED] {
        for keeper in next {
            let ensemble = network.ensemble(keeper, stream);
            assert_eq!(
                ensemble,
                Some(next),
                "seed {seed}: {keeper:?} holds {ensemble:?} for {stream:?}"
            );
        }
    }

    // A successor that only knows the old ensemble follows the move.
    let successor = writer(&network, &READER, ENSEMBLE);
    let end = position(
        history
            .call(&successor, &READER, Op::Seal(Epoch(1000)))
            .await,
    );
    assert!(
        history.acknowledged().iter().all(|(at, _)| *at <= end),
        "seed {seed}: seal head missed an acknowledged append"
    );
    for (at, bytes) in history.acknowledged() {
        assert!(
            network.copies(&next, *STREAM, at, &bytes, true) >= 2,
            "seed {seed}: acknowledged record {at:?} lost by repair"
        );
    }
    history
        .call(&successor, &READER, Op::Read(Lsn(1), 16))
        .await
        .unwrap();
    history.check(seed);
    {
        use journal_contract::Journal;
        assert_eq!(successor.seal(*PARKED, Epoch(1000)).await, Ok(Lsn(2)));
        let page = successor
            .read(*PARKED, Lsn(1), 8, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(
            page.records,
            [(Lsn(1), payload(seed, 1)), (Lsn(2), payload(seed, 2))],
            "seed {seed}: parked stream lost records"
        );
    }
    sleep(20).await;
    hits
}

#[test]
fn seeded_keeper_loss_repair() {
    let first = std::env::var("LOGKEEPER_SIM_FIRST_SEED").map_or(0, |value| value.parse().unwrap());
    let count: u64 =
        std::env::var("LOGKEEPER_SIM_SEEDS").map_or(48, |value| value.parse().unwrap());
    let mut coverage = std::collections::BTreeMap::<&str, usize>::new();
    for seed in first..first + count {
        // Repair passes that lose the race to the live writer wait out a
        // joiner's `RPC_TIMEOUT` before the next spare or pass.
        let hits = super::simulation_runtime(seed)
            .block_on(async { tokio::time::timeout(Duration::from_secs(600), seed_run(seed)).await })
            .unwrap_or_else(|_| panic!("executor did not quiesce in seed {seed}"));
        for hit in hits {
            *coverage.entry(hit).or_default() += 1;
        }
    }
    if first == 0 && count >= 24 {
        for event in [
            "keeper loss repaired",
            "repairer crash",
            "second loss during repair",
            "live writer fenced by repair",
            "orphan learner discarded",
        ] {
            assert!(
                coverage.contains_key(event),
                "missing repair coverage for {event}: {coverage:?}"
            );
        }
    }
    eprintln!("repair seeds {first}..{}: {coverage:?}", first + count);
}
