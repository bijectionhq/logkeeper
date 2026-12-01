//! Checkpoint and retained suffix on the real WAL, scrub, repair and writer paths.

use std::{collections::BTreeMap, fs, path::PathBuf};

use journal_history::{History, Leaf};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;
use crate::stream::testing::FaultJournal;

mod witness;

const SNAPSHOT: &[u8] = b"checkpoint-at-1/independent-snapshot-bytes";
const RECEIPT: &[u8] = b"receipt-only-at-3/original-registered-decision";
const TAIL: &[u8] = b"tail-at-4/successor-needs-this-entry";
const PREFIX: &[u8] = b"covered-prefix-at-1";
const BUDGET: Duration = Duration::from_secs(30);

struct Evidence {
    seed: u64,
    stream: StreamId,
    events: Vec<Value>,
}

impl Evidence {
    fn reach(&mut self, stage: &'static str, evidence: Value) {
        let seq = self.events.len() + 1;
        let prior = if seq == 1 { vec![] } else { vec![seq - 1] };
        self.events.push(json!({
            "schema_version": 1, "suite": "logkeeper-retained-snapshot", "owner": "logkeeper",
            "seed": self.seed, "seq": seq, "prior": prior, "event": stage,
            "stream_id": format!("{:032x}", self.stream.0), "operation_id": "checkpoint-tail",
            "evidence": evidence,
        }));
    }

    fn require(&self, required: &[&str]) -> BTreeMap<String, usize> {
        let reached: Vec<_> = self
            .events
            .iter()
            .map(|event| event["event"].as_str().unwrap())
            .collect();
        for (index, required) in required.iter().enumerate() {
            assert_eq!(
                reached.get(index),
                Some(required),
                "seed {} first missing milestone {required}; reached {reached:?}",
                self.seed
            );
        }
        assert_eq!(
            reached.len(),
            required.len(),
            "unexpected snapshot milestone"
        );
        reached
            .into_iter()
            .map(|stage| (stage.to_owned(), 1))
            .collect()
    }
}

impl Drop for Evidence {
    fn drop(&mut self) {
        if let Some(directory) = std::env::var_os("LOGKEEPER_SIM_RETENTION_ARTIFACTS") {
            let directory = PathBuf::from(directory);
            let save = || -> std::io::Result<()> {
                fs::create_dir_all(&directory)?;
                let lines = self
                    .events
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n";
                fs::write(
                    directory.join(format!("retention-{}.jsonl", self.seed)),
                    lines,
                )
            };
            if let Err(error) = save() {
                assert!(
                    std::thread::panicking(),
                    "write retention evidence: {error}"
                );
                eprintln!("write retention evidence: {error}");
            }
        }
    }
}

fn leaf_json(leaf: &Leaf) -> Value {
    let hex = |digest: [u8; 32]| {
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    json!({"position": leaf.at.0, "epoch": leaf.writer_epoch.0, "payload_sha256": hex(leaf.payload_sha256), "leaf_sha256": hex(leaf.hash())})
}

fn read_request(stream: StreamId, at: Lsn) -> Request {
    Request::Read {
        stream,
        from: at,
        max: 1,
        wait_ms: 0,
    }
}

async fn committed_floor_on(cluster: &Cluster, stream: StreamId, keepers: &[KeeperId]) {
    let transport = cluster.transport(HARNESS_PRINCIPAL).unwrap();
    for &keeper in keepers {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let reply = transport
                .call(
                    keeper,
                    Request::Check {
                        stream,
                        epoch: Epoch(0),
                    },
                )
                .await;
            if matches!(&reply, Ok(Reply::Checked(view)) if view.head == Lsn(4) && view.floor == Lsn(2)
                    && view.bookmark == Some(Lsn(2)) && view.replay == Some(ReplayBookmark { through: Lsn(1), at: Lsn(2) }))
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "eligible keeper {keeper:?} did not publish the retained cut: {reply:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// Alter only this record's packed copies on a stopped keeper, then let its
/// shipped scrub path discover the bad extent after reopening the index.
async fn corrupt_packed_records(cluster: &mut Cluster, keeper: KeeperId, payloads: &[&[u8]]) {
    cluster.stop(keeper).await.unwrap();
    cluster.restart(keeper).await.unwrap();
    let data = cluster.data_directory(keeper);
    let packs = loop {
        let packs: Vec<_> = fs::read_dir(&data)
            .unwrap()
            .map(|item| item.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "pack"))
            .filter_map(|path| fs::read(&path).ok().map(|bytes| (path, bytes)))
            .collect();
        if payloads.iter().all(|payload| {
            packs.iter().any(|(_, bytes)| {
                bytes
                    .windows(payload.len())
                    .any(|window| window == *payload)
            })
        }) {
            break packs.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    cluster.stop(keeper).await.unwrap();
    let mut damaged = vec![false; payloads.len()];
    for pack in packs {
        let Ok(mut bytes) = fs::read(&pack) else {
            continue;
        };
        let mut changed = false;
        for (index, payload) in payloads.iter().enumerate() {
            if let Some(at) = bytes
                .windows(payload.len())
                .position(|window| window == *payload)
            {
                bytes[at] ^= 1;
                damaged[index] = true;
                changed = true;
            }
        }
        if changed {
            fs::write(pack, bytes).unwrap();
        }
    }
    assert!(
        damaged.into_iter().all(|was_damaged| was_damaged),
        "every targeted record must be damaged"
    );
    cluster.restart(keeper).await.unwrap();
    while cluster.scrub_now(keeper).await.unwrap() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn retained_case(seed: u64, lose_receipt: bool) -> (BTreeMap<String, usize>, witness::Case) {
    // Both histories use one original topology and one authenticated cut.
    let mut cluster = Cluster::in_memory(Options::new([APP]).spares(1).zones(ZONES).seed(0))
        .await
        .unwrap();
    let writer = Arc::new(cluster.journal(APP).unwrap());
    let observer = cluster.journal(HARNESS_PRINCIPAL).unwrap();
    let [a, b, lost] = cluster.anchor().ensemble().map(|member| member.keeper);
    // Pin the chosen writer quorum, so third-lane publication can remain
    // incomplete without changing which data can survive in either history.
    cluster.partition(APP, lost);
    let stream = writer.create(cluster.genesis(700)).await.unwrap();
    let mut evidence = Evidence {
        seed,
        stream,
        events: Vec::new(),
    };
    assert_eq!(writer.ensemble(stream).await.unwrap(), [a, b, lost]);
    assert_eq!(writer.seal(stream, E1).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(
                stream,
                E1,
                Lsn(1),
                vec![Bytes::from_static(PREFIX), Bytes::from_static(SNAPSHOT)]
            )
            .await,
        Ok(Lsn(2))
    );
    writer
        .mark_replay(stream, E1, Lsn(1), Lsn(2))
        .await
        .unwrap();
    let marked = observer.observed_head(stream).await.unwrap();
    assert_eq!(
        (marked.first_retained, marked.replay),
        (
            Lsn(1),
            Some(ReplayBookmark {
                through: Lsn(1),
                at: Lsn(2)
            })
        )
    );
    evidence.reach("checkpoint_marked", json!({"through": 1, "position": 2}));

    let gated = Arc::new(FaultJournal::new(writer.clone()));
    let gate = gated.gate_append_reply(stream, E1, Lsn(3));
    let request = tokio::spawn(async move {
        gated
            .append(stream, E1, Lsn(3), vec![Bytes::from_static(RECEIPT)])
            .await
    });
    let reply = gate.reached().await.unwrap();
    assert_eq!(reply.result(), &Ok(Lsn(3)));
    let receipt_proof = observer.inclusion(stream, Lsn(3), Lsn(3)).await.unwrap();
    let issued = receipt_proof.verify(cluster.anchor()).unwrap();
    assert_eq!(
        issued.payload_sha256,
        <[u8; 32]>::from(Sha256::digest(RECEIPT))
    );
    evidence.reach("receipt_chosen_before_lost_reply", leaf_json(issued));
    assert!(reply.drop_reply());
    assert_eq!(request.await.unwrap(), Err(JournalError::Unavailable));
    assert_eq!(
        writer
            .append(stream, E1, Lsn(4), vec![Bytes::from_static(TAIL)])
            .await,
        Ok(Lsn(4))
    );

    let mut original = Vec::new();
    let mut original_proofs = Vec::new();
    for (at, payload) in [(2, SNAPSHOT), (3, RECEIPT), (4, TAIL)] {
        let proof = observer.inclusion(stream, Lsn(at), Lsn(4)).await.unwrap();
        let leaf = *proof.verify(cluster.anchor()).unwrap();
        assert_eq!(
            leaf.payload_sha256,
            <[u8; 32]>::from(Sha256::digest(payload))
        );
        original.push(leaf);
        original_proofs.push(proof);
    }
    let cut = observer.cut(stream, Lsn(4)).await.unwrap();
    writer
        .trim_with_bookmark(stream, E1, Lsn(1), Lsn(2))
        .await
        .unwrap();
    committed_floor_on(&cluster, stream, &[a, b]).await;
    assert_eq!(
        observer.read(stream, Lsn(1), 1, Duration::ZERO).await,
        Err(JournalError::Trimmed { floor: Lsn(2) })
    );
    evidence.reach("retained_floor_published", json!({"floor": 2, "bookmark": 2, "tail": original.iter().map(leaf_json).collect::<Vec<_>>() }));
    drop(writer);

    // The core retains all required bytes collectively only in the positive case.
    cluster.lose(&[lost]).await.unwrap();
    cluster.stop(a).await.unwrap();
    cluster.restart(a).await.unwrap();
    let transport = cluster.transport(HARNESS_PRINCIPAL).unwrap();
    for (at, payload) in [(2, SNAPSHOT), (3, RECEIPT), (4, TAIL)] {
        let at = Lsn(at);
        assert!(matches!(transport.call(a, read_request(stream, at)).await,
            Ok(Reply::Records { records, .. }) if records == [(at, Bytes::from_static(payload))]));
    }
    let damaged = Request::Damaged {
        cursor: StreamId(0),
        max: DAMAGED_MAX,
    };
    assert_eq!(
        transport.call(a, damaged).await,
        Ok(Reply::Damaged { streams: vec![] })
    );
    evidence.reach(
        "intact_local_opened",
        json!({"keeper": format!("{:032x}", a.0), "first": 2, "through": 4}),
    );

    let payloads_on_a: &[&[u8]] = if lose_receipt {
        &[SNAPSHOT, RECEIPT]
    } else {
        &[SNAPSHOT]
    };
    corrupt_packed_records(&mut cluster, a, payloads_on_a).await;
    corrupt_packed_records(&mut cluster, b, &[RECEIPT]).await;
    let transport = cluster.transport(HARNESS_PRINCIPAL).unwrap();
    let core = witness::Core::observe(
        &*transport,
        &cut,
        cluster.anchor(),
        [a, b],
        &original_proofs,
    )
    .await;
    let missing = core.missing();
    if lose_receipt {
        assert_eq!(missing, [Lsn(3)]);
    } else {
        assert!(missing.is_empty());
    }
    evidence.reach(
        "cold_media_damage_witnessed",
        json!({
            "checkpoint_and_receipt_recoverable": missing.is_empty(),
            "missing_on_first": if lose_receipt { json!([2, 3]) } else { json!([2]) },
            "missing_on_second": 3,
        }),
    );

    let restored = cluster.restore_now().await.unwrap();
    let common = [
        "checkpoint_marked",
        "receipt_chosen_before_lost_reply",
        "retained_floor_published",
        "intact_local_opened",
        "cold_media_damage_witnessed",
    ];
    if lose_receipt {
        assert_eq!(restored.restored, 1, "{restored:?}");
        assert_eq!(restored.unrestored.len(), 2, "{restored:?}");
        assert!(
            restored
                .unrestored
                .iter()
                .all(|(_, id, at, _)| *id == stream && *at == Lsn(3))
        );
        let cold = cluster.journal(APP).unwrap();
        let refusal_code = match cold.read(stream, Lsn(3), 1, Duration::ZERO).await {
            Err(JournalError::Unavailable) => "unavailable",
            Err(JournalError::Corrupted) => "corrupted",
            other => panic!("a missing authenticated receipt was not refused: {other:?}"),
        };
        evidence.reach(
            "missing_receipt_refused",
            json!({
                "outcome": "unrecoverable", "restored": restored.restored,
                "position": 3, "refusal_code": refusal_code,
            }),
        );
        let coverage =
            evidence.require(&[common.as_slice(), &["missing_receipt_refused"]].concat());
        return (
            coverage,
            witness::Case {
                core,
                cut,
                anchor: cluster.anchor().clone(),
                original: original_proofs,
                recovered: vec![],
                advance: None,
                restored_records: restored.restored,
                refusal_code: Some(refusal_code),
            },
        );
    }
    assert_eq!(restored.restored, 2, "{restored:?}");
    assert!(restored.unrestored.is_empty(), "{restored:?}");
    evidence.reach(
        "checkpoint_and_receipt_peer_restored",
        json!({"restored": 2}),
    );
    let report = cluster.repair_now(lost).await.unwrap();
    assert!(
        matches!(outcome(&report, stream), Outcome::Reconfigured { .. }),
        "{report:?}"
    );
    let replacement = cluster.spares()[0];
    cluster.stop(replacement).await.unwrap();
    cluster.restart(replacement).await.unwrap();
    let cold = cluster.journal(APP).unwrap();
    let epoch = Epoch(40);
    assert_eq!(cold.seal(stream, epoch).await, Ok(Lsn(4)));
    let retained = cold.observed_head(stream).await.unwrap();
    assert_eq!(
        (
            retained.through,
            retained.first_retained,
            retained.bookmark,
            retained.replay
        ),
        (
            Lsn(4),
            Lsn(2),
            Some(Lsn(2)),
            Some(ReplayBookmark {
                through: Lsn(1),
                at: Lsn(2)
            })
        )
    );
    evidence.reach(
        "replacement_reopened_exact_cut",
        json!({"through": 4, "floor": 2, "bookmark": 2, "epoch": epoch.0}),
    );
    let mut recovered_proofs = Vec::new();
    for ((at, payload), expected) in [(2, SNAPSHOT), (3, RECEIPT), (4, TAIL)]
        .into_iter()
        .zip(&original)
    {
        let page = cold.read(stream, Lsn(at), 1, Duration::ZERO).await.unwrap();
        assert_eq!(page.records, [(Lsn(at), Bytes::from_static(payload))]);
        let proof = cold.inclusion(stream, Lsn(at), Lsn(4)).await.unwrap();
        assert!(proof.cut.same_prefix(&cut));
        assert_eq!(proof.verify(cluster.anchor()).unwrap(), expected);
        recovered_proofs.push(proof);
    }
    evidence.reach(
        "exact_original_inclusions_recovered",
        json!({"tail": original.iter().map(leaf_json).collect::<Vec<_>>() }),
    );
    assert_eq!(
        cold.append(
            stream,
            epoch,
            Lsn(5),
            vec![Bytes::from_static(b"fresh-after-collective-repair")]
        )
        .await,
        Ok(Lsn(5))
    );
    let advanced = cold.cut(stream, Lsn(5)).await.unwrap();
    let bridge = cold.consistency(cut.clone(), advanced).await.unwrap();
    bridge.verify(cluster.anchor()).unwrap();
    evidence.reach(
        "new_append_bridges_original_cut",
        json!({"outcome": "converged", "position": 5}),
    );
    let coverage = evidence.require(
        &[
            common.as_slice(),
            &[
                "checkpoint_and_receipt_peer_restored",
                "replacement_reopened_exact_cut",
                "exact_original_inclusions_recovered",
                "new_append_bridges_original_cut",
            ],
        ]
        .concat(),
    );
    (
        coverage,
        witness::Case {
            core,
            cut,
            anchor: cluster.anchor().clone(),
            original: original_proofs,
            recovered: recovered_proofs,
            advance: Some(bridge),
            restored_records: restored.restored,
            refusal_code: None,
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_and_retained_tail_have_exact_cluster_recovery_evidence() {
    let mut coverage = BTreeMap::<String, usize>::new();
    let mut cases = Vec::new();
    for (seed, missing) in [(0, false), (1, true)] {
        let (stages, case) = tokio::time::timeout(BUDGET, retained_case(seed, missing))
            .await
            .unwrap_or_else(|_| panic!("retained snapshot seed {seed} timed out"));
        for (stage, count) in stages {
            *coverage.entry(stage).or_default() += count;
        }
        cases.push(case);
    }
    let [recovered, refused] = cases.try_into().ok().unwrap();
    let bundle = std::env::var_os("LOGKEEPER_SIM_RECOVERY_RECORD_DIR").map(PathBuf::from);
    witness::finish_pair(recovered, refused, bundle.as_deref());
    let suite = if bundle.is_some() {
        "logkeeper-recovery-record"
    } else {
        "logkeeper-retained-snapshot"
    };
    eprintln!(
        "DST_RESULT {}",
        json!({
            "schema_version": 1, "suite": suite, "status": "passed",
            "seed_first": 0, "seed_count": 2, "converged": 1, "unrecoverable": 1, "coverage": coverage,
        })
    );
}
