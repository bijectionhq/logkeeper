mod combined;
mod crash;
mod guards;
mod idle;
mod network;
mod playback;
mod reconfigure;
mod recovery;
mod repair;
mod semantic;

use std::{
    env,
    fs::{self, File},
    io::{self, BufWriter, Write},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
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
use network::{Coverage, Damage, ENSEMBLE, Fault, LEARNER, Network, SPARE, random, sleep};
use playback::{Schedule, Tape};
use recovery::{Outcome as RecoveryOutcome, Witness};

static STREAM_GENESIS: LazyLock<Genesis> = LazyLock::new(|| test_genesis(1, ENSEMBLE));
static STREAM: LazyLock<StreamId> = LazyLock::new(|| STREAM_GENESIS.stream_id());
static OLD: Identity = Identity::from_static("urn:logkeeper:client:1");
static NEW: Identity = Identity::from_static("urn:logkeeper:client:2");
static READER: Identity = Identity::from_static("urn:logkeeper:client:3");
const E1: Epoch = Epoch(1);
const E2: Epoch = Epoch(2);
const E3: Epoch = Epoch(3);
const SEED_BUDGET: Duration = Duration::from_secs(90);
// Let the keeper consume each individual RPC deadline while keeping the
// lane's first delivery outside the entire recovery budget.
const SLOW_LANE_MS: u64 = 100_000;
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

fn simulation_runtime(seed: u64) -> tokio::runtime::Runtime {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_time().start_paused(true);
    // Pausing time alone leaves watch-channel wakeups and select ordering
    // dependent on Tokio's entropy. Start a fresh seeded runtime per case.
    #[cfg(tokio_unstable)]
    runtime.rng_seed(tokio::runtime::RngSeed::from_bytes(&seed.to_le_bytes()));
    #[cfg(not(tokio_unstable))]
    let _ = seed;
    runtime.build().expect("simulation runtime")
}

type Outcome = journal_contract::Result<Value>;

struct History {
    network: Arc<Network>,
    limits: ContractLimits,
    inner: Mutex<(usize, Vec<Call>)>,
}

impl History {
    fn new(network: &Arc<Network>) -> Self {
        Self::with_limits(network, LIMITS)
    }

    fn with_limits(network: &Arc<Network>, limits: ContractLimits) -> Self {
        Self {
            network: network.clone(),
            limits,
            inner: Mutex::default(),
        }
    }

    async fn call(&self, writer: &Writer, caller: &Identity, op: Op) -> Outcome {
        let invocation = self.tick();
        let result = op.call(writer, *STREAM).await;
        self.respond(caller, op, invocation, result)
    }

    /// Like `call`, but the caller crashes after `after` milliseconds unless the call
    /// finished first. A crashed call is unavailable: it may take effect at any point
    /// after its invocation, or never. Returns `None` when the caller crashed.
    async fn crash_during(
        &self,
        writer: &Writer,
        caller: &Identity,
        op: Op,
        after: u64,
    ) -> Option<Outcome> {
        let invocation = self.tick();
        tokio::select! {
            result = op.call(writer, *STREAM) => {
                Some(self.respond(caller, op, invocation, result))
            }
            () = sleep(after) => {
                let _ = self.respond(caller, op, invocation, Err(JournalError::Unavailable));
                None
            }
        }
    }

    fn respond(&self, caller: &Identity, op: Op, invocation: usize, result: Outcome) -> Outcome {
        if let (Op::Append(_, at, records), Ok(Value::Position(_))) = (&op, &result) {
            let [payload] = records.as_slice() else {
                unreachable!("the simulation appends one record per call");
            };
            assert!(
                self.network.copies(
                    &[ENSEMBLE[0], ENSEMBLE[1], ENSEMBLE[2], LEARNER, SPARE],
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
            linearizable(&inner.1, self.limits),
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
    Writer::new_with_proposal(
        network.client(identity),
        ensemble,
        crate::stream::wire::test_anchor(),
        network.next_proposal(),
    )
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

async fn seed_run(seed: u64, network: &Arc<Network>, recover_with_quorum: bool) -> RecoveryOutcome {
    let mut rng = seed;
    let target = ENSEMBLE[(random(&mut rng) % 3) as usize];
    let profile = seed % (FAULTS.len() as u64 + 2);
    let fault = FAULTS.get(profile as usize).copied();
    let damaging = matches!(fault, Some(Fault::DamageSynced));
    // Both profiles lose `target` and reconfigure the stream onto the learner.
    let replacing = profile == FAULTS.len() as u64 || damaging;
    let history = History::new(network);
    let old = writer(network, &OLD, ENSEMBLE);
    let mut ensemble = ENSEMBLE;
    let new = writer(network, &NEW, ensemble);
    let mut reader = writer(network, &READER, ensemble);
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
            let header = seed / (FAULTS.len() as u64 + 2) % 3 == 1;
            match network.damage_synced(target, damaged, random(&mut rng), header, &READER) {
                Damage::Refused => {}
                Damage::Quarantined(streams) => {
                    assert_eq!(
                        streams,
                        std::collections::HashSet::from([*STREAM]),
                        "a keeper that reopens after damage to a synced WAL frame must quarantine its stream (seed {seed})"
                    );
                    for (at, bytes) in history.acknowledged() {
                        assert_eq!(
                            network.copies(&[target], *STREAM, at, &bytes, false),
                            0,
                            "durability: a quarantined copy must not serve {at:?} (seed {seed})"
                        );
                    }
                }
            }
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
        reader = writer(network, &READER, ensemble);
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

    let mut core = ensemble.to_vec();
    let mut stage = None;
    let mut slow_since = None;
    if recover_with_quorum {
        // Keep the faulted member out of the recovery quorum. If it was
        // already replaced, additionally isolate one member of the new
        // ensemble and make the healthy pair do all of the remaining work.
        let outsider = if replacing {
            ensemble[((seed / (FAULTS.len() as u64 + 2)) % ensemble.len() as u64) as usize]
        } else {
            target
        };
        core.retain(|keeper| *keeper != outsider);
        assert_eq!(core.len(), 2);
        let profile = (seed / (FAULTS.len() as u64 + 2)) % 3;
        let condition = match profile {
            1 => {
                network.slow(outsider, SLOW_LANE_MS);
                slow_since = Some(tokio::time::Instant::now());
                "fail-slow outside recovery core"
            }
            2 => {
                network.isolate(Some(outsider));
                network.idle("recovery_outsider_isolated", 50_000).await;
                "recovery after idle interval"
            }
            _ => {
                network.isolate(Some(outsider));
                "recovery keeps one voter isolated"
            }
        };
        network.hit(condition);
        network.hit("recovery excludes a voter");
        let fault_stage = network.event(
            "recovery_core_selected",
            None,
            serde_json::json!({
                "stream_id": format!("{:032x}", STREAM.0),
                "fault": fault.map(Fault::name), "target": target.0,
                "ensemble": ensemble.map(|keeper| keeper.0), "outsider": outsider.0,
                "condition": condition,
            }),
        );
        let witness = Witness::observe(network, &core, &history.acknowledged());
        assert!(
            witness.recoverable(),
            "offline recoverability premise (seed {seed}): {witness:?}"
        );
        network.hit("recoverable media audited");
        stage = Some(network.event(
            "recoverable_media_audited",
            Some(fault_stage),
            serde_json::json!(witness),
        ));
    }
    for (at, bytes) in history.acknowledged() {
        assert!(
            network.copies(&core, *STREAM, at, &bytes, false) >= 1,
            "recovery premise: core {core:?} lacks acknowledged record {at:?} (seed {seed})"
        );
    }
    let epoch = if replacing { E3 } else { E2 };
    let sealing = network.event(
        "recovery_seal_started",
        stage,
        serde_json::json!({"epoch": epoch.0}),
    );
    let end = position(history.call(&new, &NEW, Op::Seal(epoch)).await);
    let sealed = network.event(
        "recovery_sealed",
        Some(sealing),
        serde_json::json!({"epoch": epoch.0, "position": end.0}),
    );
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
            network.copies(&core, *STREAM, at, &bytes, true) >= 2,
            "durability: recovered core {core:?} omitted acknowledged record {at:?} (seed {seed})"
        );
    }
    let restored = if recover_with_quorum {
        let witness = Witness::observe(network, &core, &history.acknowledged());
        assert!(
            witness.restored(),
            "offline recovered quorum omitted acknowledged bytes (seed {seed}): {witness:?}"
        );
        network.hit("restored media audited");
        network.event(
            "restored_media_audited",
            Some(sealed),
            serde_json::json!(witness),
        )
    } else {
        sealed
    };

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
    if recover_with_quorum {
        if let Some(started) = slow_since {
            assert!(network.coverage().contains_key("fail-slow packet"),
                "the fail-slow lane received no recovery traffic (seed {seed})");
            assert!(started.elapsed() < Duration::from_millis(SLOW_LANE_MS),
                "the fail-slow lane had time to deliver a recovery packet (seed {seed})");
        }
        assert_eq!(network.copies(&core, *STREAM, at, &record, true), 2);
        let witness = Witness::observe(network, &core, &[(at, record.clone())]);
        assert!(
            witness.restored(),
            "offline audit missed the core's new probe (seed {seed}): {witness:?}"
        );
        network.hit("probe append committed on recovery quorum");
    }
    let probe = network.event(
        "recovery_probe_committed",
        Some(restored),
        serde_json::json!({"epoch": epoch.0, "position": at.0}),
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
    history
        .call(&new, &NEW, Op::Create(STREAM_GENESIS.clone()))
        .await
        .ok();
    history.check(seed);
    // Let detached copies of a final quorum request finish before the next seed.
    sleep(20).await;
    network.event(
        "recovery_finished",
        Some(probe),
        serde_json::json!({"outcome": RecoveryOutcome::Converged}),
    );
    RecoveryOutcome::Converged
}

#[test]
fn seeded_stream_journal() {
    let input = env::var_os("LOGKEEPER_SIM_SCHEDULE_IN").map(PathBuf::from).map(|path| Schedule::load(&path));
    let output = env::var_os("LOGKEEPER_SIM_SCHEDULE_OUT").map(PathBuf::from);
    let first = input.as_ref().map_or_else(||
        env::var("LOGKEEPER_SIM_FIRST_SEED").map_or(0, |value| value.parse::<u64>().unwrap()),
        |schedule| schedule.seed);
    let count = if input.is_some() { 1 } else {
        env::var("LOGKEEPER_SIM_SEEDS").map_or(44, |value| value.parse::<u64>().unwrap())
    };
    assert!(count > 0);
    let last = first.checked_add(count).expect("simulation seed range overflows");
    let recover_with_quorum = input.as_ref().map_or_else(|| match env::var("LOGKEEPER_SIM_RECOVERABLE_CORE").as_deref() {
        Ok("1") => true,
        Ok("0") | Err(env::VarError::NotPresent) => false,
        _ => panic!("LOGKEEPER_SIM_RECOVERABLE_CORE must be 0 or 1"),
    }, |schedule| schedule.recover_with_quorum);
    let failure_dir = env::var_os("LOGKEEPER_SIM_FAILURE_ARTIFACTS").map(PathBuf::from);
    let mut coverage = Coverage::new();
    let mut trace = env::var_os("LOGKEEPER_SIM_PUBLICATION_TRACE")
        .map(|path| BufWriter::new(File::create(path).unwrap()));
    let mut schedule = env::var_os("LOGKEEPER_SIM_DECISION_TRACE")
        .map(|path| BufWriter::new(File::create(path).unwrap()));
    let mut events = env::var_os("LOGKEEPER_SIM_EVENT_TRACE")
        .map(|path| BufWriter::new(File::create(path).unwrap()));
    assert!(
        cfg!(tokio_unstable) || (schedule.is_none() && !recover_with_quorum && input.is_none() && output.is_none()),
        "exact replay requires Tokio seeding; use the repository Cargo configuration"
    );
    for seed in first..last {
        let runtime = simulation_runtime(seed);
        let network = runtime.block_on(async { stream_network(seed) });
        if let Some(input) = &input {
            network.tape(Tape::play(input.clone()));
        } else if output.is_some() {
            network.tape(Tape::record(seed, recover_with_quorum));
        }
        if trace.is_some() || schedule.is_some() || events.is_some() || failure_dir.is_some() {
            network.record_trace();
        }
        let run = || {
            runtime.block_on(async {
                let result = tokio::time::timeout(SEED_BUDGET, seed_run(seed, &network, recover_with_quorum)).await;
                if result.is_ok() { network.finish_tape(); }
                result
            })
        };
        match panic::catch_unwind(AssertUnwindSafe(run)) {
            Ok(Ok(outcome)) => assert_eq!(outcome, RecoveryOutcome::Converged),
            Ok(Err(_)) => {
                network.tape_deadline();
                let divergence = network.schedule_failure().map(|failure| format!("first saved schedule divergence {failure:?}"));
                let message = divergence.as_deref().unwrap_or("progress failed: executor did not quiesce");
                let _runtime = runtime.enter();
                network.event(
                    "recovery_finished",
                    None,
                    serde_json::json!({"outcome": RecoveryOutcome::Timeout}),
                );
                record_failure(
                    &network,
                    seed,
                    recover_with_quorum,
                    failure_dir.as_deref(),
                    message,
                );
                panic!("executor did not quiesce in seed {seed}");
            }
            Err(error) => {
                let message = error
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| error.downcast_ref::<&str>().copied())
                    .unwrap_or("non-text panic");
                let divergence = network.schedule_failure().map(|failure| format!("first saved schedule divergence {failure:?}"));
                let message = divergence.as_deref().unwrap_or(message);
                let _runtime = runtime.enter();
                network.event(
                    "recovery_invariant_failed",
                    None,
                    serde_json::json!({"message": message}),
                );
                record_failure(
                    &network,
                    seed,
                    recover_with_quorum,
                    failure_dir.as_deref(),
                    message,
                );
                panic::resume_unwind(error);
            }
        }
        if let Some(trace) = &mut trace {
            network.write_trace(seed, trace).unwrap();
        }
        if let Some(schedule) = &mut schedule {
            network.write_schedule(seed, schedule).unwrap();
        }
        if let Some(events) = &mut events {
            network.write_events(events).unwrap();
        }
        if let Some(saved) = network.saved_schedule() {
            eprintln!("DST_WORK {}", serde_json::json!({"schema_version": 1, "suite": "logkeeper", "seed": seed, "counts": saved.work_counts()}));
            if let Some(output) = &output {
                fs::create_dir_all(output).unwrap();
                saved.write(&output.join(format!("{seed}.json"))).unwrap();
            }
        }
        for (event, count) in network.coverage() {
            *coverage.entry(event).or_default() += count;
        }
    }
    if let Some(mut trace) = trace {
        trace.flush().unwrap();
    }
    if let Some(mut schedule) = schedule {
        schedule.flush().unwrap();
    }
    if let Some(mut events) = events {
        events.flush().unwrap();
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
            "damaged stream quarantined",
        ]) {
            assert!(
                coverage.contains_key(event),
                "missing fault coverage for {event}"
            );
        }
    }
    if recover_with_quorum {
        let expected = usize::try_from(count).unwrap();
        for event in [
            "recovery excludes a voter",
            "recoverable media audited",
            "restored media audited",
        ] {
            assert_eq!(coverage.get(event), Some(&expected));
        }
        if first == 0 && count >= 36 {
            for event in [
                "recovery keeps one voter isolated",
                "fail-slow packet",
                "recovery after idle interval",
            ] {
                assert!(
                    coverage.contains_key(event),
                    "the campaign did not cover {event}"
                );
            }
        }
        assert_eq!(
            coverage.get("probe append committed on recovery quorum"),
            Some(&expected),
        );
    }
    eprintln!("stream journal seeds {first}..{last}: {coverage:?}");
    eprintln!(
        "DST_RESULT {{\"schema_version\":1,\"suite\":\"logkeeper\",\"status\":\"passed\",\"seed_first\":{first},\"seed_count\":{count},\"recover_with_quorum\":{recover_with_quorum}}}"
    );
}

fn stream_network(seed: u64) -> Arc<Network> {
    Network::new(
        seed,
        Limits {
            max_record_bytes: LIMITS.max_record_bytes as u32,
            stream_quota_bytes: LIMITS.stream_quota_bytes,
            round_bytes_per_stream: 112,
            ..Limits::default()
        },
    )
}

#[test]
#[cfg(tokio_unstable)]
fn replay_keeps_packet_schedule_and_keeper_effects() {
    let replay = |seed| {
        simulation_runtime(seed).block_on(async {
            let network = stream_network(seed);
            network.record_trace();
            let outcome = tokio::time::timeout(SEED_BUDGET, seed_run(seed, &network, true))
                .await
                .expect("seed converges");
            assert_eq!(outcome, RecoveryOutcome::Converged);
            let mut schedule = Vec::new();
            let mut keeper = Vec::new();
            let mut events = Vec::new();
            network.write_schedule(seed, &mut schedule).unwrap();
            network.write_trace(seed, &mut keeper).unwrap();
            network.write_events(&mut events).unwrap();
            [schedule, keeper, events].map(|trace| String::from_utf8(trace).unwrap())
        })
    };
    for seed in [11, 22, 33] {
        for (first, second) in replay(seed).into_iter().zip(replay(seed)) {
            let next = first.lines().zip(second.lines()).position(|(a, b)| a != b);
            assert!(first == second, "seed {seed} replay diverged at {next:?}");
        }
    }
}

fn record_failure(
    network: &Network,
    seed: u64,
    recover_with_quorum: bool,
    failure_dir: Option<&Path>,
    message: &str,
) {
    let mode = u8::from(recover_with_quorum);
    eprintln!("Logkeeper DST seed {seed}: {message}");
    eprintln!(
        "Replay with LOGKEEPER_SIM_FIRST_SEED={seed} LOGKEEPER_SIM_SEEDS=1 LOGKEEPER_SIM_RECOVERABLE_CORE={mode} and the same seeded_stream_journal test binary"
    );
    let Some(failure_dir) = failure_dir else {
        return;
    };
    let save = || -> io::Result<PathBuf> {
        fs::create_dir_all(failure_dir)?;
        let directory = tempfile::Builder::new()
            .prefix(&format!("stream-{seed}-"))
            .tempdir_in(failure_dir)?
            .keep();
        let timeout_seconds = SEED_BUDGET.as_secs();
        fs::write(directory.join("manifest.json"), format!(
            "{{\"schema_version\":1,\"suite\":\"logkeeper\",\"seed_first\":{seed},\"seed_count\":1,\"recover_with_quorum\":{recover_with_quorum},\"virtual_timeout_seconds\":{timeout_seconds}}}\n"
        ))?;
        fs::write(directory.join("failure.txt"), message)?;
        let mut trace = BufWriter::new(File::create(directory.join("keeper.trace"))?);
        network.write_trace(seed, &mut trace)?;
        trace.flush()?;
        let mut schedule = BufWriter::new(File::create(directory.join("schedule.trace"))?);
        network.write_schedule(seed, &mut schedule)?;
        schedule.flush()?;
        let mut events = BufWriter::new(File::create(directory.join("events.jsonl"))?);
        network.write_events(&mut events)?;
        events.flush()?;
        if let Some(schedule) = network.saved_schedule() {
            schedule.write(&directory.join("input-schedule.json"))?;
            if let Some(failure) = network.schedule_failure() {
                serde_json::to_writer_pretty(File::create(directory.join("divergence.json"))?, &failure)?;
                schedule.prefix(failure.event_id).write(&directory.join("first-failure-prefix.json"))?;
            }
        }
        Ok(directory)
    };
    match save() {
        Ok(directory) => {
            eprintln!("Logkeeper DST failure artifacts at {}", directory.display());
            if directory.join("input-schedule.json").exists() {
                eprintln!("Replay saved effects with LOGKEEPER_SIM_SCHEDULE_IN={} and the same test binary",
                    directory.join("input-schedule.json").display());
            }
        }
        Err(error) => eprintln!("Logkeeper DST could not write failure artifacts: {error}"),
    }
}

/// Records the next contract calls in invocation and response order.
struct NextHistory {
    stream: StreamId,
    calls: journal_contract::conformance::next::history::Recorder,
}

impl NextHistory {
    async fn create(
        writer: &dyn journal_contract::next::Journal,
        genesis: journal_contract::next::Genesis,
    ) -> Self {
        use journal_contract::spec::Value as NextValue;

        let stream = genesis.stream_id();
        let calls = journal_contract::conformance::next::history::Recorder::default();
        assert_eq!(
            calls.create(writer, next_session(1), genesis).await,
            Ok(NextValue::Stream(stream))
        );
        Self { stream, calls }
    }

    async fn call(
        &self,
        journal: &dyn journal_contract::next::Journal,
        proposal: u128,
        op: impl Into<journal_contract::conformance::next::history::Op>,
    ) -> journal_contract::next::Result<journal_contract::spec::Value> {
        use journal_contract::next::{JournalError, Tenure};

        let op = op.into();
        let call = op.call(journal, self.stream);
        let result = self
            .calls
            .call(
                self.stream,
                next_session(proposal),
                Tenure::Writer,
                op,
                call,
            )
            .await;
        assert_ne!(result, Err(JournalError::Corrupted), "healthy next fixture");
        result
    }

    /// Drop the pending call after the transport witnesses a durable Accept.
    async fn crash_during(
        &self,
        journal: &dyn journal_contract::next::Journal,
        proposal: u128,
        mutation: journal_contract::spec::Mut,
        accepted: impl std::future::Future<Output = ()>,
    ) {
        use journal_contract::{
            conformance::next::history::Op,
            next::{JournalError, Tenure},
        };

        let op = Op::from(mutation);
        let invocation = self.calls.begin();
        tokio::select! {
            biased;
            () = accepted => {}
            result = op.call(journal, self.stream) => {
                panic!("batch completed before the crash trigger: {result:?}");
            }
        }
        self.calls.finish(
            self.stream,
            invocation,
            next_session(proposal),
            Tenure::Writer,
            op,
            Err(JournalError::Unavailable),
        );
    }

    fn custody_attempt(&self, proposal: u128, epoch: Epoch, invocation: usize) {
        use journal_contract::{
            next::{Guard, JournalError, Tenure},
            spec::Mut,
        };

        self.calls.finish(
            self.stream,
            invocation,
            next_session(proposal),
            Tenure::Custody,
            Mut::Seal(epoch, Guard::None).into(),
            Err(JournalError::Unavailable),
        );
    }

    fn check(&self, name: &str, seed: u64, limits: journal_contract::next::Limits) {
        let name = format!("{name} (seed {seed})");
        if env::var_os("LOGKEEPER_CONTRACT_HISTORIES").is_some() {
            self.calls.export_expected_valid(&name, limits);
        } else {
            self.calls.check(&name, limits);
        }
    }
}

fn next_session(proposal: u128) -> journal_contract::spec::Session {
    journal_contract::spec::Session {
        proposal,
        may_write: true,
    }
}

const NEXT_WRITERS: [&str; 3] = [
    "urn:logkeeper:client:w5-sim-writer-1",
    "urn:logkeeper:client:w5-sim-writer-2",
    "urn:logkeeper:client:w5-sim-writer-3",
];
const NEXT_READER: &str = "urn:logkeeper:client:w5-sim-reader";
const NEXT_LIMITS: journal_contract::next::Limits = journal_contract::next::Limits {
    max_record_bytes: 96,
    max_append_bytes: 384,
    quota_bytes: 512,
};

fn next_options(seed: u64) -> crate::stream::testing::next::Options {
    crate::stream::testing::next::Options::new(NEXT_WRITERS)
        .clients([NEXT_READER])
        .limits(NEXT_LIMITS)
        .seed(seed)
}

/// Skip a known idle interval while leaving deadlines running during keeper I/O.
async fn advance_next_clock(duration: Duration) {
    tokio::time::pause();
    tokio::time::advance(duration).await;
    tokio::time::resume();
}

fn next_seeds<F: std::future::Future<Output = ()>>(scenario: impl Fn(u64) -> F) {
    let count = env::var("LOGKEEPER_SIM_SEEDS").map_or(16, |value| value.parse::<u64>().unwrap());
    assert!(count > 0, "next simulation requires at least one seed");
    let first =
        env::var("LOGKEEPER_SIM_FIRST_SEED").map_or(0, |value| value.parse::<u64>().unwrap());
    let end = first
        .checked_add(count)
        .expect("next simulation seed range");
    for seed in first..end {
        let mut builder = tokio::runtime::Builder::new_current_thread();
        builder.enable_time();
        #[cfg(tokio_unstable)]
        builder.rng_seed(tokio::runtime::RngSeed::from_bytes(&seed.to_le_bytes()));
        builder.build().unwrap().block_on(async {
            tokio::time::timeout(SEED_BUDGET, scenario(seed))
                .await
                .unwrap_or_else(|_| panic!("next simulation exceeded its deadline in seed {seed}"));
        });
    }
}
