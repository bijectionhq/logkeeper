//! Edit workload and fault operations, then derive a new packet execution.

use journal_contract::Journal;
use journal_history::{History as CertifiedHistory, Leaf};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::time::Instant;

use super::*;
use crate::stream::testing::FaultJournal;

const RECEIPT: &[u8] = b"original-recovery-receipt";
const AT: Lsn = Lsn(1);
const RECOVERY_BUDGET: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Scenario {
    schema_version: u32,
    seed: u64,
    steps: Vec<Step>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Step {
    id: u64,
    #[serde(flatten)]
    action: Action,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Create,
    Seal,
    ObserveHead,
    Idle { duration_ms: u64 },
    BriefIsolation { keeper: usize, duration_ms: u64 },
    ChosenAppendWithLostReply,
    ObserveRead,
    ColdOpenHealthyCore { outsider: usize },
    AdmitSuccessor,
    CheckOriginalReceipt { corrupt_observation: bool },
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Observation {
    Converged {
        original: Receipt,
        recovery: Recovery,
    },
    Failed {
        failure: Failure,
    },
    MissingPremise {
        step: u64,
        reason: String,
    },
    RecoverableStall {
        step: u64,
        recovery: Recovery,
        reason: String,
    },
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct Failure {
    invariant: Invariant,
    step: u64,
    original: Receipt,
    recovery: Recovery,
    successor: u64,
    observed: Observed,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Invariant {
    SuccessorSealCoversCertifiedChoice,
    RecoveredReceiptMatchesCertifiedChoice,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Observed {
    Position {
        position: u64,
    },
    Receipt {
        leaf_sha256: String,
        cut_root_sha256: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Receipt {
    chosen_step: u64,
    epoch: u64,
    position: u64,
    leaf_sha256: String,
    cut_root_sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Recovery {
    core_step: u64,
    outsider: usize,
    surviving_media: Json,
}

impl Scenario {
    fn fixture(corrupt_observation: bool) -> Self {
        let actions = [
            Action::Create,
            Action::Seal,
            Action::ObserveHead,
            Action::BriefIsolation {
                keeper: 0,
                duration_ms: 21,
            },
            Action::ChosenAppendWithLostReply,
            Action::ObserveRead,
            Action::ColdOpenHealthyCore { outsider: 2 },
            Action::AdmitSuccessor,
            Action::ObserveHead,
            Action::CheckOriginalReceipt {
                corrupt_observation,
            },
        ];
        Self {
            schema_version: 1,
            seed: 39,
            steps: actions
                .into_iter()
                .enumerate()
                .map(|(index, action)| Step {
                    id: (index as u64 + 1) * 10,
                    action,
                })
                .collect(),
        }
    }

    fn execute(&self) -> Observation {
        assert_eq!(self.schema_version, 1);
        assert!((1..=64).contains(&self.steps.len()));
        assert!(self.steps[0].id > 0);
        assert!(self.steps.windows(2).all(|pair| pair[0].id < pair[1].id));
        simulation_runtime(self.seed).block_on(async {
            let mut active_step = 0;
            match tokio::time::timeout(SEED_BUDGET, self.run(&mut active_step)).await {
                Ok(Ok(observation)) => observation,
                Ok(Err(reason)) => Observation::MissingPremise {
                    step: active_step,
                    reason,
                },
                Err(_) => Observation::MissingPremise {
                    step: active_step,
                    reason: "workload missed its virtual deadline".to_owned(),
                },
            }
        })
    }

    async fn run(&self, active_step: &mut u64) -> Result<Observation, String> {
        let network = stream_network(self.seed);
        let old = Arc::new(writer(&network, &OLD, ENSEMBLE));
        let observer = writer(&network, &READER, ENSEMBLE);
        let successor = writer(&network, &NEW, ENSEMBLE);
        let original_bytes = Bytes::from_static(RECEIPT);
        let mut original: Option<Receipt> = None;
        let mut recovery = None;
        let mut admitted = None;
        for &Step { id, action } in &self.steps {
            *active_step = id;
            match action {
                Action::Create => {
                    journal(old.create(STREAM_GENESIS.clone()).await)?;
                }
                Action::Seal => {
                    journal(old.seal(*STREAM, E1).await)?;
                    sleep(25).await;
                }
                Action::ObserveHead => {
                    journal(observer.head(*STREAM).await)?;
                }
                Action::Idle { duration_ms } => sleep(duration_ms).await,
                Action::BriefIsolation {
                    keeper,
                    duration_ms,
                } => {
                    let keeper = *ENSEMBLE.get(keeper).ok_or("unknown keeper")?;
                    network.isolate(Some(keeper));
                    sleep(duration_ms).await;
                    network.isolate(None);
                }
                Action::ChosenAppendWithLostReply => {
                    original = Some(
                        chosen_then_lost(old.clone(), &observer, id, original_bytes.clone())
                            .await?,
                    );
                    // Finish any outstanding publication before taking the cold evidence.
                    sleep(25).await;
                }
                Action::ObserveRead => {
                    journal(observer.read(*STREAM, AT, 1, Duration::ZERO).await)?;
                }
                Action::ColdOpenHealthyCore { outsider } => {
                    let keeper = *ENSEMBLE.get(outsider).ok_or("unknown keeper")?;
                    require(original.is_some(), "no certified chosen receipt")?;
                    network.isolate(Some(keeper));
                    let core: Vec<_> = ENSEMBLE
                        .into_iter()
                        .filter(|voter| *voter != keeper)
                        .collect();
                    network.restart(&core);
                    let witness =
                        Witness::observe(&network, &core, &[(AT, original_bytes.clone())]);
                    require(
                        witness.recoverable(),
                        "eligible core lacks receipt bytes or quorum",
                    )?;
                    for &keeper in &core {
                        let check = Request::Check {
                            stream: *STREAM,
                            epoch: Epoch(0),
                        };
                        let answer = network.client(&READER).call(keeper, check).await;
                        require(
                            matches!(answer, Ok(Reply::Checked(view)) if view.head == AT),
                            "eligible core lacks a usable keeper route",
                        )?;
                    }
                    recovery = Some((
                        Recovery {
                            core_step: id,
                            outsider,
                            surviving_media: serde_json::to_value(witness).unwrap(),
                        },
                        Instant::now() + RECOVERY_BUDGET,
                    ));
                }
                Action::AdmitSuccessor => {
                    let (witness, deadline) =
                        recovery.as_ref().ok_or("no independent recovery witness")?;
                    let seal = within_recovery(*deadline, async {
                        journal(successor.seal(*STREAM, E2).await)
                    })
                    .await;
                    let end = match seal {
                        Ok(end) => end,
                        Err(reason) => return Ok(stall(id, witness.clone(), reason)),
                    };
                    if end != AT {
                        let original = original.ok_or("no original receipt observation")?;
                        return Ok(Observation::Failed {
                            failure: Failure {
                                invariant: Invariant::SuccessorSealCoversCertifiedChoice,
                                step: id,
                                original,
                                recovery: witness.clone(),
                                successor: id,
                                observed: Observed::Position { position: end.0 },
                            },
                        });
                    }
                    admitted = Some(id);
                }
                Action::CheckOriginalReceipt {
                    corrupt_observation,
                } => {
                    let original = original.ok_or("no original receipt observation")?;
                    let (recovery, deadline) = recovery.ok_or("no independent recovery witness")?;
                    let successor = admitted.ok_or("successor did not seal")?;
                    let (leaf, root) =
                        match within_recovery(deadline, observe_receipt(&observer)).await {
                            Ok(receipt) => receipt,
                            Err(reason) => return Ok(stall(id, recovery, reason)),
                        };
                    let mut observed = leaf.hash();
                    if corrupt_observation {
                        observed[0] ^= 1;
                    }
                    let observed = hex(&observed);
                    if observed != original.leaf_sha256 || root != original.cut_root_sha256 {
                        return Ok(Observation::Failed {
                            failure: Failure {
                                invariant: Invariant::RecoveredReceiptMatchesCertifiedChoice,
                                step: id,
                                original,
                                recovery,
                                successor,
                                observed: Observed::Receipt {
                                    leaf_sha256: observed,
                                    cut_root_sha256: root,
                                },
                            },
                        });
                    }
                    return Ok(Observation::Converged { original, recovery });
                }
            }
        }
        Err("scenario ended before receipt comparison".to_owned())
    }
}

async fn chosen_then_lost(
    old: Arc<Writer>,
    observer: &Writer,
    id: u64,
    bytes: Bytes,
) -> Result<Receipt, String> {
    use sha2::{Digest, Sha256};

    let payload: [u8; 32] = Sha256::digest(&bytes).into();
    let gated = Arc::new(FaultJournal::new(old));
    let gate = gated.gate_append_reply(*STREAM, E1, AT);
    let append = tokio::spawn(async move { gated.append(*STREAM, E1, AT, vec![bytes]).await });
    let reached = gate.reached().await.map_err(|error| error.to_string())?;
    require(
        reached.result() == &Ok(AT),
        "append did not choose the intended position",
    )?;
    let (leaf, cut_root_sha256) = observe_receipt(observer).await?;
    require(
        leaf.writer_epoch == E1 && leaf.payload_sha256 == payload,
        "choice does not authenticate the issued receipt",
    )?;
    require(
        reached.drop_reply(),
        "caller stopped waiting before the chosen reply was dropped",
    )?;
    let reply = append.await.map_err(|error| error.to_string())?;
    require(
        reply == Err(JournalError::Unavailable),
        "caller did not observe the lost reply",
    )?;
    Ok(Receipt {
        chosen_step: id,
        epoch: leaf.writer_epoch.0,
        position: leaf.at.0,
        leaf_sha256: hex(&leaf.hash()),
        cut_root_sha256,
    })
}

async fn observe_receipt(observer: &Writer) -> Result<(Leaf, String), String> {
    let proof = journal(observer.inclusion(*STREAM, AT, AT).await)?;
    let leaf = *proof
        .verify(&crate::stream::wire::test_anchor())
        .map_err(|error| error.to_string())?;
    require(
        leaf.stream == *STREAM && leaf.at == AT && proof.cut.end() == AT,
        "proof covers a different cut",
    )?;
    Ok((leaf, hex(&proof.cut.root())))
}

async fn within_recovery<T>(
    deadline: Instant,
    operation: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    require(
        Instant::now() < deadline,
        "certified recovery deadline expired",
    )?;
    tokio::time::timeout_at(deadline, operation)
        .await
        .map_err(|_| "certified recovery deadline expired".to_owned())?
}

fn stall(step: u64, recovery: Recovery, reason: String) -> Observation {
    Observation::RecoverableStall {
        step,
        recovery,
        reason,
    }
}

fn journal<T>(result: journal_contract::Result<T>) -> Result<T, String> {
    result.map_err(|error| format!("journal call: {error:?}"))
}

fn require(condition: bool, reason: &str) -> Result<(), String> {
    condition.then_some(()).ok_or_else(|| reason.to_owned())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn reduce(original: &Scenario, expected: &Observation) -> (Scenario, usize) {
    let mut minimal = original.clone();
    let mut attempts = 0;
    let mut index = 0;
    while minimal.steps.len() > 1 && index < minimal.steps.len() {
        let mut candidate = minimal.clone();
        candidate.steps.remove(index);
        attempts += 1;
        if candidate.execute() == *expected {
            minimal = candidate;
            // A later deletion can make a previously required step redundant.
            index = 0;
        } else {
            index += 1;
        }
    }
    (minimal, attempts)
}

fn artifact(directory: &Path, name: &str, value: &impl Serialize) {
    fs::create_dir_all(directory).unwrap();
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(directory.join(name))
        .unwrap();
    serde_json::to_writer_pretty(file, value).unwrap();
}

fn selected_scenario(corrupt_observation: bool) -> (Scenario, bool) {
    match env::var_os("LOGKEEPER_SIM_SEMANTIC_IN") {
        None => (Scenario::fixture(corrupt_observation), true),
        Some(path) => (
            serde_json::from_reader(File::open(path).unwrap()).unwrap(),
            false,
        ),
    }
}

#[test]
fn replay_semantic_recovery_schedule() {
    let (scenario, _) = selected_scenario(false);
    let observation = scenario.execute();
    if let Some(directory) = env::var_os("LOGKEEPER_SIM_SEMANTIC_ARTIFACTS") {
        artifact(Path::new(&directory), "observation.json", &observation);
    }
    assert!(
        matches!(observation, Observation::Converged { .. }),
        "{observation:?}"
    );
}

#[test]
fn reduce_unrelated_work_and_fault_intervals_without_losing_the_first_failure() {
    let (original, fixture) = selected_scenario(true);
    let artifacts = env::var_os("LOGKEEPER_SIM_SEMANTIC_ARTIFACTS").map(PathBuf::from);
    if let Some(directory) = &artifacts {
        artifact(directory, "original.json", &original);
    }
    let failure = original.execute();
    if let Some(directory) = &artifacts {
        artifact(directory, "original-observation.json", &failure);
    }
    assert!(matches!(failure, Observation::Failed { .. }), "{failure:?}");
    let (reduced, examined_candidates) = reduce(&original, &failure);
    let retained = reduced.steps.iter().map(|step| step.id).collect::<Vec<_>>();
    if fixture {
        assert_eq!(retained, [10, 20, 50, 70, 80, 100]);
    }
    let replayed = reduced.execute();
    assert_eq!(replayed, failure);
    if let Some(directory) = &artifacts {
        artifact(directory, "minimized.json", &reduced);
        artifact(directory, "minimized-observation.json", &replayed);
    }
    eprintln!(
        "DST_RESULT {}",
        json!({
            "schema_version": 1, "suite": "logkeeper-semantic-reduction", "status": "passed", "seed_first": 0,
            "seed_count": 1, "fixture_seed": original.seed, "original_steps": original.steps.len(),
            "retained_step_ids": retained, "examined_candidates": examined_candidates,
            "interior_operations_removed": original.steps.len() - retained.len(),
        })
    );
}

#[test]
fn a_recovery_window_starts_only_after_the_core_is_independently_witnessed() {
    let mut missing = Scenario::fixture(false);
    missing
        .steps
        .retain(|step| !matches!(step.action, Action::ChosenAppendWithLostReply));
    let missing = missing.execute();
    assert!(
        matches!(missing, Observation::MissingPremise { step: 70, .. }),
        "{missing:?}"
    );

    let mut stalled = Scenario::fixture(false);
    stalled.steps.insert(
        7,
        Step {
            id: 75,
            action: Action::Idle { duration_ms: 2_500 },
        },
    );
    let stalled = stalled.execute();
    assert!(
        matches!(&stalled, Observation::RecoverableStall { step: 80, recovery, .. }
        if recovery.core_step == 70),
        "{stalled:?}"
    );
    if let Some(directory) = env::var_os("LOGKEEPER_SIM_SEMANTIC_ARTIFACTS") {
        let directory = Path::new(&directory);
        artifact(directory, "missing-premise.json", &missing);
        artifact(directory, "recoverable-stall.json", &stalled);
    }
}

#[cfg(feature = "testing")]
mod kernel_loss {
    use std::{
        collections::{HashMap, HashSet},
        fs::{self, File},
        io,
        path::Path,
    };

    use bytes::Bytes;
    use tokio::sync::oneshot;

    use crate::stream::{
        keeper::{
            engine::Engine,
            life::FixtureLife as Life,
            plan::RoundPlan,
            store_id::StoreMount,
            wal::{FRAME_OVERHEAD, Output},
            wal_replay::Entry06,
        },
        wire::{KeeperId, StreamId},
    };

    type Images = HashMap<StreamId, Life<Vec<Bytes>>>;
    const DAMAGED: StreamId = StreamId(1);
    const INTACT: StreamId = StreamId(2);
    const NEIGHBOUR: &[u8] = b"neighbour record in the same round";

    async fn open(root: &Path, mount: StoreMount) -> io::Result<(Engine, Images)> {
        Engine::open(
            &root.join("identity"),
            &root.join("data"),
            KeeperId(1),
            mount,
            |rows: Option<File>| {
                assert!(rows.is_none());
                Ok((Images::new(), HashSet::new()))
            },
            |images, stream, entry| {
                let life = images.entry(stream).or_default();
                match (life, entry) {
                    (life, Entry06::Lose) => life.lose(),
                    (Life::Live(records), Entry06::Operation(record)) => records.push(record),
                    (life, Entry06::Operation(record)) => life.apply(Life::Live(vec![record])),
                }
                Ok(())
            },
        )
        .await
    }

    async fn assert_durable_loss(root: &Path, intact: &[Bytes]) -> io::Result<()> {
        for _ in 0..2 {
            let (reopened, images) = open(root, StoreMount::Reopen).await?;
            assert!(matches!(images[&DAMAGED], Life::Gone));
            assert!(matches!(&images[&INTACT], Life::Live(records) if records == intact));
            drop(reopened);
        }
        Ok(())
    }

    #[tokio::test]
    async fn body_damage_between_frames_of_another_stream_in_the_same_round() -> io::Result<()> {
        let store = tempfile::tempdir()?;
        let (mut engine, _) = open(store.path(), StoreMount::Enroll).await?;
        let before = b"before the damaged frame";
        let victim = b"body with intact routing header";
        let after = b"after the damaged frame";
        let mut round = RoundPlan::default();
        for (stream, payload) in [
            (INTACT, before.as_slice()),
            (DAMAGED, victim.as_slice()),
            (INTACT, after.as_slice()),
        ] {
            let mut entry = vec![1];
            entry.extend_from_slice(payload);
            round.entries.push_back((stream, Bytes::from(entry)));
        }
        let (send, receive) = oneshot::channel();
        round.hold(send, Output::Reply(()));
        engine.run_round(round, |_| Ok(())).await?;
        receive.await.unwrap();
        assert_eq!(engine.wal.cover().sequence, 0);
        drop(engine);

        let segment = store.path().join("data/segments/00000000000000000000.seg");
        let mut bytes = fs::read(&segment)?;
        let at = bytes
            .windows(victim.len())
            .position(|window| window == victim)
            .unwrap();
        bytes[at] ^= 0x40;
        fs::write(segment, bytes)?;
        assert_durable_loss(
            store.path(),
            &[Bytes::from_static(before), Bytes::from_static(after)],
        )
        .await
    }

    #[tokio::test]
    async fn a_damaged_middle_fragment_loses_its_stream_and_preserves_its_neighbour()
    -> io::Result<()> {
        let store = tempfile::tempdir()?;
        let (mut engine, _) = open(store.path(), StoreMount::Enroll).await?;
        engine.wal.limit_segment_for_test(128);
        let mut spanning = vec![0xa7; 400];
        spanning.insert(0, 1);
        let mut neighbour = vec![1];
        neighbour.extend_from_slice(NEIGHBOUR);
        let mut round = RoundPlan::default();
        round.entries.push_back((DAMAGED, Bytes::from(spanning)));
        round.entries.push_back((INTACT, Bytes::from(neighbour)));
        let (send, receive) = oneshot::channel();
        round.hold(send, Output::Reply(()));
        engine.run_round(round, |_| Ok(())).await?;
        receive.await.unwrap();
        assert!(
            engine.wal.cover().sequence > 1,
            "the large entry must span several segments"
        );
        drop(engine);

        let middle = store.path().join("data/segments/00000000000000000001.seg");
        let mut bytes = fs::read(&middle)?;
        let continuation = 8 + u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let payload = continuation + FRAME_OVERHEAD;
        assert_eq!(
            bytes[payload], 0xa7,
            "damage must land after the continuation's frame header"
        );
        bytes[payload] ^= 0x40;
        fs::write(middle, bytes)?;

        assert_durable_loss(store.path(), &[Bytes::from_static(NEIGHBOUR)]).await
    }
}
