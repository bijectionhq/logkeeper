mod guards;
mod network;
mod reconfigure;
mod repair;

use std::{
    env,
    fs::File,
    io::{BufWriter, Write},
    sync::{Arc, LazyLock},
    time::Duration,
};

use bytes::Bytes;
use journal_contract::{
    JournalError,
    conformance::history::{Call, Op, Value, linearizable},
    reference::Limits as ContractLimits,
};
use parking_lot::Mutex;

use super::Limits;
use crate::stream::{wire::*, writer::Writer};
use network::{Coverage, ENSEMBLE, Fault, LEARNER, Network, random, sleep};

static STREAM_GENESIS: LazyLock<Genesis> = LazyLock::new(|| test_genesis(1, ENSEMBLE));
static STREAM: LazyLock<StreamId> = LazyLock::new(|| STREAM_GENESIS.stream_id());
static OLD: Identity = Identity::from_static("urn:logkeeper:client:1");
static NEW: Identity = Identity::from_static("urn:logkeeper:client:2");
static READER: Identity = Identity::from_static("urn:logkeeper:client:3");
const E1: Epoch = Epoch(1);
const E2: Epoch = Epoch(2);
const E3: Epoch = Epoch(3);
const LIMITS: ContractLimits = ContractLimits {
    max_record_bytes: 96,
    stream_quota_bytes: 512,
    max_append_bytes: usize::MAX,
};
const FAULTS: [Fault; 10] = [
    Fault::RequestLoss,
    Fault::ReplyLoss,
    Fault::Duplicate,
    Fault::Delay(35),
    Fault::Partition,
    Fault::CrashBefore,
    Fault::LoseUnsynced,
    Fault::Tear,
    Fault::CrashAfterSync,
    Fault::DamageSynced,
];

type Outcome = journal_contract::Result<Value>;

struct History {
    network: Arc<Network>,
    inner: Mutex<(usize, Vec<Call>)>,
}

impl History {
    fn new(network: &Arc<Network>) -> Self {
        Self {
            network: network.clone(),
            inner: Mutex::default(),
        }
    }
    async fn call(&self, writer: &Writer, caller: &Identity, op: Op) -> Outcome {
        let invocation = self.tick();
        let result = op.call(writer, *STREAM).await;
        if let (Op::Append(_, at, records), Ok(Value::Position(_))) = (&op, &result) {
            let [payload] = records.as_slice() else {
                unreachable!("the simulation appends one record per call");
            };
            assert!(
                self.network.copies(
                    &[ENSEMBLE[0], ENSEMBLE[1], ENSEMBLE[2], LEARNER],
                    *STREAM,
                    *at,
                    payload,
                    true
                ) >= 2,
                "durability: successful append must cover two disks at {at:?}"
            );
        }
        let mut inner = self.inner.lock();
        let response = inner.0;
        inner.0 += 1;
        inner.1.push(Call {
            identity: caller.clone(),
            op,
            invocation,
            response,
            result: result.clone(),
        });
        result
    }

    /// Record a seal of `*STREAM` sent by a proposer outside the history, such as the
    /// repairer. It is unacknowledged: it may take effect at any point after it was
    /// sent, or never. Without it, a writer fenced by that proposer would report an
    /// epoch that no call in the history sealed.
    fn external_seal(&self, caller: &Identity, epoch: Epoch) {
        let mut inner = self.inner.lock();
        if inner
            .1
            .iter()
            .any(|call| call.identity == *caller && matches!(call.op, Op::Seal(e) if e == epoch))
        {
            return;
        }
        let tick = inner.0;
        inner.0 += 1;
        inner.1.push(Call {
            identity: caller.clone(),
            op: Op::Seal(epoch),
            invocation: tick,
            response: tick,
            result: Err(JournalError::Unavailable),
        });
    }

    fn tick(&self) -> usize {
        let mut inner = self.inner.lock();
        let tick = inner.0;
        inner.0 += 1;
        tick
    }

    fn check(&self, seed: u64) {
        let inner = self.inner.lock();
        assert!(
            linearizable(&inner.1, LIMITS),
            "journal contract violated in seed {seed}: {:#?}",
            inner.1
        );
    }

    fn acknowledged(&self) -> Vec<(Lsn, Bytes)> {
        self.inner
            .lock()
            .1
            .iter()
            .filter_map(|call| match (&call.op, &call.result) {
                (Op::Append(_, at, records), Ok(Value::Position(end))) => {
                    assert_eq!(at, end, "append acknowledged another LSN");
                    Some((*at, records[0].clone()))
                }
                _ => None,
            })
            .collect()
    }
}

/// A writer that replaces no member on its own: these simulations drive
/// every change themselves (`reconfigure.rs` covers lane timeouts).
fn writer(network: &Arc<Network>, identity: &Identity, ensemble: [KeeperId; 3]) -> Writer {
    Writer::new(network.client(identity), ensemble, crate::stream::wire::test_anchor())
        .unwrap()
        .with_lane_timeout(Duration::from_secs(3600))
}

fn position(result: Outcome) -> Lsn {
    match result {
        Ok(Value::Position(at)) => at,
        other => panic!("expected a position, got {other:?}"),
    }
}

fn payload(seed: u64, tag: u8) -> Bytes {
    let mut bytes = seed.to_be_bytes().repeat(8);
    bytes.push(tag);
    Bytes::from(bytes)
}

async fn seed_run(seed: u64, trace: Option<&mut BufWriter<File>>) -> Coverage {
    let mut rng = seed;
    let target = ENSEMBLE[(random(&mut rng) % 3) as usize];
    let profile = seed % (FAULTS.len() as u64 + 2);
    let fault = FAULTS.get(profile as usize).copied();
    let damaging = matches!(fault, Some(Fault::DamageSynced));
    // Both profiles lose `target` and reconfigure the stream onto the learner.
    let replacing = profile == FAULTS.len() as u64 || damaging;
    let network = Network::new(
        seed,
        Limits {
            max_record_bytes: LIMITS.max_record_bytes as u32,
            stream_quota_bytes: LIMITS.stream_quota_bytes,
            round_bytes_per_stream: 112,
            ..Limits::default()
        },
    );
    if trace.is_some() {
        network.record_trace();
    }
    let history = History::new(&network);
    let old = writer(&network, &OLD, ENSEMBLE);
    let mut ensemble = ENSEMBLE;
    let new = writer(&network, &NEW, ensemble);
    let mut reader = writer(&network, &READER, ensemble);
    let first = payload(seed, 1);
    let second = payload(seed, 2);

    history.call(&old, &OLD, Op::Create(STREAM_GENESIS.clone())).await.unwrap();
    sleep(18).await;
    assert_eq!(
        position(history.call(&old, &OLD, Op::Seal(E1)).await),
        Lsn(0)
    );
    sleep(30).await;
    if replacing {
        // Only two keepers can receive the record. Next, lose one of those two.
        network.isolate(Some(ENSEMBLE.into_iter().find(|&id| id != target).unwrap()));
    }
    assert_eq!(
        position(
            history
                .call(&old, &OLD, Op::Append(E1, Lsn(1), vec![first.clone()]))
                .await
        ),
        Lsn(1)
    );
    sleep(45).await;
    if damaging {
        assert_eq!(
            position(
                history
                    .call(&old, &OLD, Op::Append(E1, Lsn(2), vec![second.clone()]))
                    .await
            ),
            Lsn(2)
        );
        sleep(45).await;
    }

    if replacing {
        if damaging {
            // Alternate between the earlier record, whose frame later frames follow, and the later one.
            let damaged = if seed / (FAULTS.len() as u64 + 2) % 2 == 0 {
                &first
            } else {
                &second
            };
            let refused = network.damage_synced(target, damaged, random(&mut rng));
            for (at, bytes) in history.acknowledged() {
                assert!(
                    refused || network.copies(&[target], *STREAM, at, &bytes, false) == 1,
                    "durability: keeper reopened without acknowledged record {at:?} after damage to a synced WAL frame (seed {seed})"
                );
            }
            assert!(
                refused,
                "a keeper whose synced WAL frame was damaged must refuse to open (seed {seed})"
            );
        } else {
            network.lose_disk(target);
        }
        network.isolate(None);
        let survivors: Vec<_> = ENSEMBLE.into_iter().filter(|&id| id != target).collect();
        network.restart_survivors();
        for (at, bytes) in history.acknowledged() {
            assert_eq!(
                network.copies(&survivors, *STREAM, at, &bytes, false),
                1,
                "lost keeper's witness must begin repair with one copy of {at:?} (seed {seed})"
            );
        }
        let acknowledged = Lsn(history.acknowledged().len() as u64);
        // The learner enrolls in the lost keeper's zone. A writer seals,
        // adopting the surviving copy, and reconfigures the stream onto it.
        let zone = ["a", "b", "c"][ENSEMBLE.iter().position(|&id| id == target).unwrap()];
        network.enroll(LEARNER, zone);
        let next = ENSEMBLE.map(|id| if id == target { LEARNER } else { id });
        assert_eq!(
            position(history.call(&new, &NEW, Op::Seal(E2)).await),
            acknowledged,
            "the seal adopts the surviving copy (seed {seed})"
        );
        assert_eq!(
            new.reconfigure_lost(*STREAM, target).await,
            Ok(crate::stream::writer::Reconfiguration::Reconfigured),
            "reconfiguration failed (seed {seed})"
        );
        network.hit("keeper reconfiguration");
        for (at, bytes) in history.acknowledged() {
            assert_eq!(
                network.copies(&survivors, *STREAM, at, &bytes, false),
                2,
                "durability: both survivors must hold {at:?} after reconfiguration (seed {seed})"
            );
            assert_eq!(
                network.copies(&[LEARNER], *STREAM, at, &bytes, false),
                1,
                "durability: the learner must hold {at:?} before it joins (seed {seed})"
            );
        }
        ensemble = next;
        reader = writer(&network, &READER, ensemble);
        // The old writer was fenced by the seal: its append cannot commit.
        assert!(
            matches!(
                Op::Append(E1, Lsn(acknowledged.0 + 1), vec![payload(seed, 5)])
                    .call(&old, *STREAM)
                    .await,
                Err(JournalError::Fenced { .. } | JournalError::Unavailable)
            ),
            "reconfiguration: the fenced writer still admitted an append (seed {seed})"
        );
    } else {
        if let Some(fault) = fault {
            network.arm(target, fault);
        }
        let race_seal = random(&mut rng) % 4 == 0;
        let (appended, _, _, _) = tokio::join!(
            history.call(&old, &OLD, Op::Append(E1, Lsn(2), vec![second])),
            history.call(&reader, &READER, Op::Head),
            history.call(&reader, &READER, Op::Read(Lsn(1), 4)),
            async {
                if race_seal {
                    sleep(12).await;
                    history.call(&new, &NEW, Op::Seal(E2)).await.ok()
                } else {
                    None
                }
            }
        );
        if appended.is_ok() {
            network.hit("append acknowledged during fault phase");
        }
        sleep(70).await;
        network.isolate(None);
        network.restart_survivors();
        if let Some(fault) = fault {
            assert!(
                network.coverage().contains_key(fault.name()),
                "seed {seed} did not reach {fault:?}"
            );
        }
    }

    for (at, bytes) in history.acknowledged() {
        assert!(
            network.copies(&ensemble, *STREAM, at, &bytes, false) >= 1,
            "durability: acknowledged record {at:?} vanished from recovered WALs (seed {seed})"
        );
    }
    let epoch = if replacing { E3 } else { E2 };
    let end = position(history.call(&new, &NEW, Op::Seal(epoch)).await);
    assert!(
        history.acknowledged().iter().all(|(at, _)| *at <= end),
        "seal head missed an acknowledged append (seed {seed})"
    );
    history
        .call(&reader, &READER, Op::Read(Lsn(1), 8))
        .await
        .unwrap();
    for (at, bytes) in history.acknowledged() {
        assert!(
            network.copies(&ensemble, *STREAM, at, &bytes, true) >= 2,
            "durability: recovery omitted acknowledged record {at:?} (seed {seed})"
        );
    }

    let at = Lsn(end.0 + 1);
    let record = payload(seed, 3);
    let (written, _, _, _) = tokio::join!(
        history.call(&new, &NEW, Op::Append(epoch, at, vec![record.clone()])),
        history.call(&reader, &READER, Op::Head),
        history.call(&reader, &READER, Op::Read(Lsn(1), 8)),
        async {
            if !replacing {
                return Some(history.call(&old, &OLD, Op::Append(E1, at, vec![first])).await);
            }
            None
        }
    );
    assert_eq!(
        position(written),
        at,
        "recovered writer must append (seed {seed})"
    );
    let (retried, _, _) = tokio::join!(
        history.call(&new, &NEW, Op::Append(epoch, at, vec![record])),
        history.call(&new, &NEW, Op::Append(epoch, at, vec![payload(seed, 4)])),
        history.call(
            &new,
            &NEW,
            Op::Append(epoch, Lsn(at.0 + 2), vec![Bytes::from_static(b"gap")])
        ),
    );
    assert_eq!(position(retried), at);
    let (trimmed, _, _) = tokio::join!(
        history.call(&new, &NEW, Op::Trim(epoch, Lsn(1))),
        history.call(&reader, &READER, Op::Read(Lsn(1), 8)),
        history.call(&reader, &READER, Op::Head),
    );
    trimmed.unwrap();
    history
        .call(&reader, &READER, Op::Read(Lsn(1), 8))
        .await
        .ok();
    history
        .call(&reader, &READER, Op::Read(Lsn(2), 8))
        .await
        .unwrap();
    history.call(&new, &NEW, Op::Delete).await.unwrap();
    history.call(&reader, &READER, Op::Head).await.ok();
    history.call(&new, &NEW, Op::Create(STREAM_GENESIS.clone())).await.ok();
    history.check(seed);
    // Let detached copies of a final quorum request finish before the next seed.
    sleep(20).await;
    if let Some(trace) = trace {
        network.write_trace(seed, trace).unwrap();
    }
    network.coverage()
}

#[tokio::test(start_paused = true)]
async fn seeded_stream_journal() {
    let first =
        env::var("LOGKEEPER_SIM_FIRST_SEED").map_or(0, |value| value.parse::<u64>().unwrap());
    let count = env::var("LOGKEEPER_SIM_SEEDS").map_or(44, |value| value.parse::<u64>().unwrap());
    assert!(count > 0);
    let mut coverage = Coverage::new();
    let mut trace = env::var_os("LOGKEEPER_SIM_PUBLICATION_TRACE")
        .map(|path| BufWriter::new(File::create(path).unwrap()));
    for seed in first..first + count {
        let observed =
            tokio::time::timeout(Duration::from_secs(90), seed_run(seed, trace.as_mut()))
                .await
                .unwrap_or_else(|_| panic!("executor did not quiesce in seed {seed}"));
        for (event, count) in observed {
            *coverage.entry(event).or_default() += count;
        }
    }
    if let Some(mut trace) = trace {
        trace.flush().unwrap();
    }
    if first == 0 && count >= 11 {
        for event in FAULTS.map(Fault::name).into_iter().chain([
            "reordering",
            "duplicate delivered",
            "reopened WAL",
            "disk loss",
            "keeper reconfiguration",
            "damaged frame before valid frames",
            "damaged WAL refused",
        ]) {
            assert!(
                coverage.contains_key(event),
                "missing fault coverage for {event}"
            );
        }
    }
    eprintln!(
        "stream journal seeds {first}..{}: {coverage:?}",
        first + count
    );
}
