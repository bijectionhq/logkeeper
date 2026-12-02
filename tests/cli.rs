//! The writer-driven operator CLI (`writer-driven-endgame.md`, section 12.2):
//! `keeper inspect`, `verify` and `forget` on a stopped keeper's directory,
//! `journal init`, and `dev` (H7).
#![cfg(feature = "testing")]

use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader},
    process::{Command, Output, Stdio},
    time::Duration,
};

use bytes::Bytes;
use journal_contract::{Epoch, Journal, Lsn, StreamId};
use journal_history::{Anchor, History, Inclusion, JournalChain, Leaf, LinkKind};
use logkeeper::stream::{
    testing::{Cluster, Options},
    transport::{Credentials, TcpTransport, journal_url_entries, named_url},
    wire::{Reply, Request, Transport},
    writer::Writer,
};
use sha2::{Digest, Sha256};

const APP: &str = "urn:logkeeper:client:app";
const E1: Epoch = Epoch(1);

fn logkeeper(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_logkeeper"))
        .args(args)
        .output()
        .expect("run logkeeper")
}

async fn journal_cli(args: &[&str]) -> Output {
    let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_logkeeper"))
            .arg("journal")
            .args(args)
            .output()
            .expect("run logkeeper journal")
    })
    .await
    .unwrap()
}

fn json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{error}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

async fn stream_with(writer: &Writer, records: u64) -> StreamId {
    let stream = writer
        .create(writer.genesis().await.unwrap())
        .await
        .unwrap();
    writer.seal(stream, E1).await.unwrap();
    for at in 1..=records {
        let payload = Bytes::from(format!("record {at}"));
        assert_eq!(
            writer.append(stream, E1, Lsn(at), vec![payload]).await,
            Ok(Lsn(at))
        );
    }
    stream
}

fn find<'a>(inspection: &'a serde_json::Value, stream: &str) -> &'a serde_json::Value {
    inspection["streams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["stream"] == stream)
        .unwrap_or_else(|| panic!("stream {stream} in {inspection}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prove_a_live_append_as_an_independent_principal() {
    let observer = "urn:logkeeper:client:observer";
    let mut cluster = Cluster::start(Options::new([APP, observer])).await.unwrap();
    cluster.credentials(observer).unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 2).await;
    let name = format!("{:032x}", stream.0);
    let leaf = Leaf {
        stream,
        at: Lsn(1),
        writer_epoch: E1,
        payload_sha256: Sha256::digest(b"record 1").into(),
        timing: None,
    };
    let evidence = tempfile::tempdir().unwrap();
    let proof_file = evidence.path().join("record.proof");
    let output = journal_cli(&[
        "prove", "--url", &cluster.url(), "--tls", cluster.credentials_dir(observer).to_str().unwrap(),
        "--anchor", cluster.anchor_file().to_str().unwrap(), "--stream", &name, "--position", "1",
        "--proof-out", proof_file.to_str().unwrap(),
        "--cut", "2",
    ]).await;
    assert!(output.status.success(), "{output:?}");
    let hex = |digest: [u8; 32]| digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let proof = json(&output);
    assert_eq!(proof["stream_id"], name);
    assert_eq!(proof["position"], 1);
    assert_eq!(proof["epoch"], 1);
    assert_eq!(proof["payload_sha256"], hex(leaf.payload_sha256));
    assert_eq!(proof["leaf_sha256"], hex(leaf.hash()));
    let mut retained = Inclusion::decode(&std::fs::read(&proof_file).unwrap()).unwrap();
    assert_eq!(retained.cut.end(), Lsn(2));
    assert_eq!(proof["cut_position"], 2);
    assert_eq!(proof["cut_root_sha256"], hex(retained.cut.root()));
    let mut keepers = writer.ensemble(stream).await.unwrap().map(|keeper| format!("{:032x}", keeper.0));
    keepers.sort_unstable();
    assert_eq!(proof["cut_ensemble"], serde_json::json!(keepers));
    assert_eq!(proof["cut_authority_link"], retained.cut.head.statement.head().unwrap().link.0);
    assert_eq!(retained.verify(cluster.anchor()).unwrap(), &leaf);
    assert_eq!(proof["certificate_sha256"], hex(Sha256::digest(retained.cut.head.bytes()).into()));
    let earlier = writer.cut(stream, Lsn(1)).await.unwrap();
    let mut bridge = writer.consistency(earlier.clone(), retained.cut.clone()).await.unwrap();
    let bridge_file = evidence.path().join("append-bridge.proof");
    std::fs::write(&bridge_file, bridge.bytes()).unwrap();
    let anchor = evidence.path().join("anchor");
    std::fs::copy(cluster.anchor_file(), &anchor).unwrap();
    cluster.shutdown().await.unwrap();
    let bridge_args = ["verify-consistency", "--anchor", anchor.to_str().unwrap(), "--proof", bridge_file.to_str().unwrap()];
    let extended = journal_cli(&bridge_args).await;
    assert!(extended.status.success(), "{extended:?}");
    assert_eq!(json(&extended), serde_json::json!({
        "stream_id": name,
        "earlier_cut_position": 1,
        "earlier_cut_root_sha256": hex(earlier.root()),
        "later_cut_position": 2,
        "later_cut_root_sha256": hex(retained.cut.root()),
    }));
    bridge.path[0][0] ^= 1;
    std::fs::write(&bridge_file, bridge.bytes()).unwrap();
    let forged_bridge = journal_cli(&bridge_args).await;
    assert!(!forged_bridge.status.success());
    assert!(forged_bridge.stdout.is_empty());
    assert!(String::from_utf8_lossy(&forged_bridge.stderr).contains("invalid Merkle path"));
    let args = ["verify-proof", "--anchor", anchor.to_str().unwrap(), "--proof", proof_file.to_str().unwrap(), "--cut", "2"];
    let offline = journal_cli(&args).await;
    assert!(offline.status.success(), "{offline:?}");
    assert_eq!(json(&offline), proof);
    let without_cut = journal_cli(&args[..5]).await;
    assert!(without_cut.status.success(), "{without_cut:?}");
    assert!(json(&without_cut).get("cut_position").is_none());
    let mut wrong_cut = args;
    wrong_cut[6] = "1";
    let wrong = journal_cli(&wrong_cut).await;
    assert!(!wrong.status.success());
    assert!(wrong.stdout.is_empty());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("another cut"));
    retained.leaf.payload_sha256[0] ^= 1;
    std::fs::write(&proof_file, retained.bytes()).unwrap();
    let forged = journal_cli(&args).await;
    assert!(!forged.status.success());
    assert!(forged.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inspect_verify_and_forget_a_stopped_keeper() {
    let mut cluster = Cluster::start(Options::new([APP])).await.unwrap();
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 3).await;
    let name = format!("{:032x}", stream.0);
    // Let a certified head reach every keeper.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let keeper = cluster.keepers()[0];
    cluster.stop(keeper).await.unwrap();
    let config = cluster.config_file(keeper).unwrap();
    let config = config.to_str().unwrap();

    let inspected = logkeeper(&["keeper", "inspect", "--config", config, "--json"]);
    assert!(inspected.status.success(), "{inspected:?}");
    let inspection = json(&inspected);
    let entry = find(&inspection, &name);
    assert_eq!(entry["role"], "member");
    assert_eq!(entry["head"], 3);
    assert_eq!(entry["promised"], 1);
    assert_eq!(entry["ensemble"].as_array().unwrap().len(), 3);
    assert!(
        inspection["streams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["journal"] == true),
        "the journal stream is listed"
    );
    let human = logkeeper(&["keeper", "inspect", "--config", config]);
    assert!(String::from_utf8_lossy(&human.stdout).contains(&name));

    let detail = json(&logkeeper(&[
        "keeper", "inspect", "--config", config, "--stream", &name, "--json",
    ]));
    let links = detail["stream"]["links"].as_array().unwrap();
    assert!(links[0]["kind"].as_str().unwrap().starts_with("seal by "));
    assert_eq!(detail["stream"]["ledger_complete"], true);

    let verified = logkeeper(&["keeper", "verify", "--config", config, "--json"]);
    let report = json(&verified);
    assert!(verified.status.success(), "{report}");
    assert_eq!(report["ok"], true);
    assert!(report["records"].as_u64().unwrap() >= 3);

    // A forged stored head fails verification.
    cluster.forge_certified_head(keeper, stream).await.unwrap();
    let verified = logkeeper(&["keeper", "verify", "--config", config, "--json"]);
    assert!(!verified.status.success());
    assert_eq!(json(&verified)["ok"], false);

    let forgot = logkeeper(&["keeper", "forget", "--config", config, "--stream", &name]);
    assert!(forgot.status.success(), "{forgot:?}");
    let entry = json(&logkeeper(&[
        "keeper", "inspect", "--config", config, "--json",
    ]));
    assert_eq!(find(&entry, &name)["role"], "lost");
    let again = logkeeper(&["keeper", "forget", "--config", config, "--stream", &name]);
    assert!(
        !again.status.success(),
        "a forgotten copy is forgotten once"
    );

    // The keeper restarts with the forgotten copy, serving only its chain.
    cluster.restart(keeper).await.unwrap();
    assert!(writer.head(stream).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn journal_capacity_enrolls_one_staged_route_and_rebalances_a_stream() {
    let mut cluster = Cluster::start(Options::new([APP]).spares(1).uninitialized())
        .await
        .unwrap();
    cluster.credentials(APP).unwrap();
    let staged_url = cluster.url();
    let entries = journal_url_entries(&staged_url).unwrap();
    let unnamed = entries[..3]
        .iter()
        .map(|(_, address)| address.clone())
        .collect::<Vec<_>>()
        .join(",");
    let unnamed = format!("logkeeper+tls://{unnamed}");
    let out = cluster.directory().join("init-anchor");
    let tls = cluster.credentials_dir(APP);
    let args = [
        "init",
        "--url",
        &unnamed,
        "--tls",
        tls.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ];
    let mut expanded_init = args;
    expanded_init[2] = &staged_url;
    let refused = journal_cli(&expanded_init).await;
    assert!(!refused.status.success());
    assert!(!out.exists());

    let init = journal_cli(&args).await;
    assert!(init.status.success(), "{init:?}");
    let url = String::from_utf8(init.stdout).unwrap().trim().to_owned();
    assert_eq!(url, named_url(&entries[..3]));
    let anchor_bytes = std::fs::read(&out).unwrap();
    let anchor = Anchor::from_bytes(&anchor_bytes).unwrap();
    assert_eq!(
        anchor.ensemble().map(|member| member.keeper).to_vec(),
        cluster.keepers()[..3]
    );
    let again = journal_cli(&args).await;
    assert!(!again.status.success(), "init never replaces an anchor");

    let credentials = Credentials::from_directory(&tls);
    let open = || {
        let (transport, keepers) =
            TcpTransport::open(&staged_url, &credentials, Duration::from_secs(5)).unwrap();
        Writer::new(std::sync::Arc::new(transport), keepers, anchor.clone()).unwrap()
    };
    let writer = open();
    let stream = stream_with(&writer, 1).await;
    let keeper = entries[3].0;
    let keeper_uuid = uuid::Uuid::from_u128(keeper.0).to_string();
    let source = entries[0].0;
    let loads = BTreeMap::from([(source, 2), (keeper, 0)]);
    assert!(!writer.ensemble(stream).await.unwrap().contains(&keeper));
    assert!(
        !writer
            .rebalance(stream, E1, loads.clone(), 1)
            .await
            .unwrap()
    );

    let config = cluster.directory().join("capacity.json");
    let configure = |url: &str| {
        std::fs::write(
            &config,
            serde_json::to_vec(
                &serde_json::json!({
                    "tls": { "certificate": credentials.certificate, "private_key": credentials.private_key, "ca": credentials.ca },
                    "journal_url": url,
                    "anchor": out,
                }),
            )
            .unwrap(),
        )
        .unwrap();
    };
    let mut enroll = [
        "enroll",
        "--config",
        config.to_str().unwrap(),
        "--keeper",
        &keeper_uuid,
        "--zone",
        "zone-b",
    ];
    configure(&staged_url);
    let refused = journal_cli(&enroll).await;
    assert!(
        !refused.status.success(),
        "enrollment accepted the wrong zone"
    );
    enroll[6] = "zone-a";
    let incomplete = named_url(&entries[1..]);
    configure(&incomplete);
    let refused = journal_cli(&enroll).await;
    assert!(
        !refused.status.success(),
        "enrollment accepted incomplete routes"
    );
    let mut wrong_id = entries.clone();
    wrong_id[0].0 = entries[3].0;
    wrong_id[3].0 = entries[0].0;
    configure(&named_url(&wrong_id));
    let refused = journal_cli(&enroll).await;
    assert!(
        !refused.status.success(),
        "enrollment accepted a different TLS identity"
    );

    configure(&staged_url);
    for _ in 0..2 {
        let admitted = journal_cli(&enroll).await;
        assert!(admitted.status.success(), "{admitted:?}");
        assert_eq!(
            String::from_utf8(admitted.stdout).unwrap().trim(),
            staged_url
        );
    }
    assert_eq!(std::fs::read(&out).unwrap(), anchor_bytes);
    let cold = open();
    let (authority, _) = cold.verified_authority(anchor.stream()).await.unwrap();
    let mut journal = JournalChain::new(&anchor);
    for link in &authority.journal {
        journal.extend(link).unwrap();
    }
    assert_eq!(journal.roster_tip().get(keeper).unwrap().zone, "zone-a");
    assert_eq!(
        authority
            .journal
            .iter()
            .filter(|link| matches!(link.link.kind, LinkKind::Enroll { .. }))
            .count(),
        1
    );

    assert!(writer.rebalance(stream, E1, loads, 1).await.unwrap());
    let ensemble = writer.ensemble(stream).await.unwrap();
    assert!(ensemble.contains(&keeper));
    assert!(!ensemble.contains(&source));
    cluster.stop(keeper).await.unwrap();
    cluster.restart(keeper).await.unwrap();
    let route =
        TcpTransport::new(&credentials, [entries[3].clone()], Duration::from_secs(5)).unwrap();
    let reply = route
        .call(
            keeper,
            Request::Read {
                stream,
                from: Lsn(1),
                max: 1,
                wait_ms: 0,
            },
        )
        .await
        .unwrap();
    let Reply::Records { records, .. } = reply else {
        panic!("restarted keeper returned {reply:?}");
    };
    assert_eq!(records, [(Lsn(1), Bytes::from_static(b"record 1"))]);
    assert_eq!(cold.seal(stream, Epoch(2)).await, Ok(Lsn(1)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn journal_init_requires_three_distinct_keeper_zones() {
    let cluster = Cluster::start(Options::new([APP]).zones(["a", "b"]).uninitialized())
        .await
        .unwrap();
    cluster.credentials(APP).unwrap();
    let out = cluster.directory().join("rejected-anchor");
    let rejected = journal_cli(&[
        "init",
        "--url",
        &cluster.url(),
        "--tls",
        cluster.credentials_dir(APP).to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ])
    .await;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("three distinct keeper zones"));
    assert!(!out.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_keeper_processes_recover_interrupted_publication() {
    const RECOVERY: &str = "urn:logkeeper:client:recovery";
    let mut cluster = Cluster::start(Options::new([APP, RECOVERY])).await.unwrap();
    let [publisher, lagging, absent] = cluster.keepers().try_into().unwrap();
    let configs = [publisher, lagging, absent].map(|keeper| cluster.config_file(keeper).unwrap());
    cluster.shutdown().await.unwrap();
    let start_keeper = |slot: usize| {
        Child(Command::new(env!("CARGO_BIN_EXE_logkeeper"))
            .args(["keeper", "--config"])
            .arg(&configs[slot])
            .stdout(Stdio::null())
            .spawn().unwrap())
    };
    let [_publisher, lagging_process, absent_process] = [0, 1, 2].map(start_keeper);
    let transport = cluster.transport(RECOVERY).unwrap();
    for keeper in [publisher, lagging, absent] {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if matches!(transport.call(keeper, Request::Enrollment).await, Ok(Reply::Enrollment { .. })) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.unwrap();
    }
    let writer = cluster.journal(APP).unwrap();
    let stream = stream_with(&writer, 1).await;
    let wait = |keeper, tail, head| {
        let transport = transport.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    let request = Request::Check { stream, epoch: Epoch(0) };
                    if let Ok(Reply::Checked(view)) = transport.call(keeper, request).await
                        && view.synced == Some(E1) && (view.tail, view.head) == (tail, head)
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }).await.unwrap_or_else(|_| panic!("keeper {keeper:?} did not reach tail {tail:?} and head {head:?}"));
        }
    };
    for keeper in [publisher, lagging, absent] {
        wait(keeper, Lsn(1), Lsn(1)).await;
    }
    drop(absent_process);
    cluster.hold_publication(APP, lagging, stream, Lsn(1));
    let payload = Bytes::from_static(b"chosen before process restart");
    assert_eq!(
        writer.append(stream, E1, Lsn(2), vec![payload.clone()]).await,
        Err(journal_contract::JournalError::Unavailable),
    );
    drop(writer);
    wait(publisher, Lsn(2), Lsn(2)).await;
    wait(lagging, Lsn(2), Lsn(1)).await;

    drop(lagging_process);
    let lagging_process = start_keeper(1);
    wait(lagging, Lsn(2), Lsn(1)).await;
    let recovery = cluster.journal(RECOVERY).unwrap();
    assert_eq!(recovery.recover_published_prefix(stream).await.unwrap().through, Lsn(2));
    let recovered = recovery.cut(stream, Lsn(2)).await.unwrap();
    assert_eq!(recovery.read(stream, Lsn(2), 1, Duration::ZERO).await.unwrap().records, [(Lsn(2), payload)]);
    drop(lagging_process);
    let _lagging = start_keeper(1);
    wait(lagging, Lsn(2), Lsn(2)).await;
    let reopened = cluster.journal(RECOVERY).unwrap();
    assert_eq!(reopened.cut(stream, Lsn(2)).await.unwrap().root(), recovered.root());
}

/// Kills a logkeeper child when the test ends.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn dev(dir: &std::path::Path, flags: &[&str]) -> (Child, String) {
    dev_with_stderr(dir, flags, Stdio::null())
}

fn dev_with_stderr(dir: &std::path::Path, flags: &[&str], stderr: Stdio) -> (Child, String) {
    let mut child = Child(
        Command::new(env!("CARGO_BIN_EXE_logkeeper"))
            .args(["dev", "--keepers", "3", "--dir", dir.to_str().unwrap()])
            .args(flags)
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (child, line.trim().to_owned())
}

// H7
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_runs_loopback_keepers_from_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (child, url) = tokio::task::spawn_blocking({
        let dir = dir.path().to_owned();
        move || dev(&dir, &[])
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("url"))
            .unwrap()
            .trim(),
        url
    );
    let anchor =
        Anchor::read(&mut std::fs::File::open(dir.path().join("anchor")).unwrap()).unwrap();
    let credentials = Credentials::from_directory(&dir.path().join("clients").join("dev"));
    let open = |url: &str, anchor: Anchor| {
        let (transport, keepers) =
            TcpTransport::open(url, &credentials, Duration::from_secs(5)).unwrap();
        Writer::new(std::sync::Arc::new(transport), keepers, anchor).unwrap()
    };
    let writer = open(&url, anchor.clone());
    let stream = stream_with(&writer, 2).await;
    drop(child);

    // A second run reuses the keepers, their journal and their data.
    let (_child, again) = tokio::task::spawn_blocking({
        let dir = dir.path().to_owned();
        move || dev(&dir, &[])
    })
    .await
    .unwrap();
    assert_eq!(again, url);
    let writer = open(&again, anchor);
    assert_eq!(writer.head(stream).await, Ok(Lsn(2)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_timed_serves_signed_quorum_clock_samples_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let credentials = Credentials::from_directory(&dir.path().join("clients").join("dev"));
    let mut stream = None;
    for flags in [&["--timed"][..], &[]] {
        let (child, url) = tokio::task::spawn_blocking({
            let dir = dir.path().to_owned();
            move || dev(&dir, flags)
        })
        .await
        .unwrap();
        let anchor = Anchor::read(&mut std::fs::File::open(dir.path().join("anchor")).unwrap()).unwrap();
        assert!(anchor.ensemble().iter().all(|member| member.attestation.is_some()));
        let (transport, keepers) = TcpTransport::open(&url, &credentials, Duration::from_secs(5)).unwrap();
        let writer = Writer::new(std::sync::Arc::new(transport), keepers, anchor).unwrap();
        let application = match stream {
            Some(stream) => stream,
            None => {
                let application = stream_with(&writer, 1).await;
                stream = Some(application);
                application
            }
        };
        let clock = tokio::time::timeout(Duration::from_secs(10), writer.sample_clock(application))
            .await.unwrap().unwrap();
        assert_eq!(clock.quorum(), 2);
        assert!(clock.bounds().len() >= clock.quorum());
        for bound in clock.bounds() {
            assert!(0 < bound.lower_micros && bound.lower_micros <= bound.upper_micros);
        }
        drop(child);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_timed_reloads_a_live_clock_offset_file() {
    use journal_contract::JournalError;

    const JUMP: i64 = 5_401_000_000;
    fn wall_micros() -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap().as_micros().try_into().unwrap()
    }
    let scratch = tempfile::tempdir().unwrap();
    let offset = scratch.path().join("offset-micros");
    let replace_offset = |text: &str| {
        let temp = offset.with_extension("tmp");
        std::fs::write(&temp, text).unwrap();
        std::fs::rename(temp, &offset).unwrap();
    };
    replace_offset("0\n");
    let dir = scratch.path().join("dev");
    let (_child, url) = tokio::task::spawn_blocking({
        let dir = dir.clone();
        let offset = offset.clone();
        move || dev(&dir, &["--timed", "--clock-offset-file", offset.to_str().unwrap()])
    }).await.unwrap();
    let anchor = Anchor::read(&mut std::fs::File::open(dir.join("anchor")).unwrap()).unwrap();
    let credentials = Credentials::from_directory(&dir.join("clients").join("dev"));
    let (transport, keepers) = TcpTransport::open(&url, &credentials, Duration::from_secs(5)).unwrap();
    let writer = Writer::new(std::sync::Arc::new(transport), keepers, anchor).unwrap();
    let stream = stream_with(&writer, 1).await;
    let sample = || async {
        tokio::time::timeout(Duration::from_secs(10), writer.sample_clock(stream)).await.unwrap()
    };
    let started = wall_micros();
    let baseline = sample().await.unwrap();
    replace_offset(&format!("+{JUMP}\n"));
    let shifted = sample().await.unwrap();
    let elapsed = wall_micros() - started;
    assert!(baseline.bounds().len() >= baseline.quorum());
    assert!(shifted.bounds().len() >= shifted.quorum());
    let mut deltas = Vec::new();
    for after in shifted.bounds() {
        let before = baseline.bounds().iter().find(|bound| bound.keeper == after.keeper).unwrap();
        let delta = after.lower_micros - before.lower_micros;
        assert!((JUMP..=JUMP + elapsed).contains(&delta), "unexpected signed delta {delta}");
        assert_eq!(after.upper_micros - before.upper_micros, delta);
        deltas.push(delta);
    }
    eprintln!("signed keeper clock deltas in microseconds {deltas:?}");
    std::fs::remove_file(&offset).unwrap();
    assert_eq!(sample().await, Err(JournalError::Unavailable));
    for invalid in ["not a number\n", "9223372036854775807\n"] {
        replace_offset(invalid);
        assert_eq!(sample().await, Err(JournalError::Unavailable));
    }
    replace_offset("0\n");
    assert!(sample().await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_stop_file_leaves_a_verified_quorum() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("dev");
    let commands = scratch.path().join("stop-slot");
    let log = scratch.path().join("dev-stderr");
    let stderr = Stdio::from(std::fs::File::create(&log).unwrap());
    let (_child, url) = tokio::task::spawn_blocking({
        let dir = dir.clone();
        let commands = commands.clone();
        move || dev_with_stderr(&dir, &["--stop-keeper-file", commands.to_str().unwrap()], stderr)
    }).await.unwrap();
    let anchor = Anchor::read(&mut std::fs::File::open(dir.join("anchor")).unwrap()).unwrap();
    let credentials = Credentials::from_directory(&dir.join("clients").join("dev"));
    let (transport, keepers) = TcpTransport::open(&url, &credentials, Duration::from_secs(5)).unwrap();
    let transport = std::sync::Arc::new(transport);
    let stopped = keepers[2];
    let writer = Writer::new(transport.clone(), keepers.clone(), anchor.clone()).unwrap();
    let stream = stream_with(&writer, 1).await;
    let before = writer.inclusion(stream, Lsn(1), Lsn(1)).await.unwrap();
    let leaf = *before.verify(&anchor).unwrap();
    let tmp = commands.with_extension("tmp");
    std::fs::write(&tmp, "2\n").unwrap();
    std::fs::rename(tmp, commands).unwrap();
    let outcome: serde_json::Value = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let lines = std::fs::read_to_string(&log).unwrap();
            if let Some(marker) = lines.split_inclusive('\n')
                .filter(|line| line.ends_with('\n'))
                .find_map(|line| line.strip_prefix("LOGKEEPER_DST_CORE "))
            {
                break serde_json::from_str(marker).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    assert_eq!(outcome["schema_version"], 1);
    let slots = keepers.iter().map(|keeper| format!("{:032x}", keeper.0)).collect::<Vec<_>>();
    assert_eq!(outcome["keeper_slots"], serde_json::json!(slots));
    assert_eq!(outcome["stopped_keeper"], format!("{:032x}", stopped.0));
    assert_eq!(outcome["eligible_keepers"], serde_json::json!([
        format!("{:032x}", keepers[0].0), format!("{:032x}", keepers[1].0),
    ]));
    assert!(matches!(transport.call(stopped, Request::Check { stream, epoch: Epoch(0) }).await,
        Err(logkeeper::stream::wire::TransportError::Unreachable | logkeeper::stream::wire::TransportError::TimedOut)));
    assert_eq!(writer.append(stream, E1, Lsn(2), vec![Bytes::from_static(b"after controlled stop")]).await, Ok(Lsn(2)));
    let again = writer.inclusion(stream, Lsn(1), Lsn(1)).await.unwrap();
    assert!(again.cut.same_prefix(&before.cut));
    assert_eq!(again.verify(&anchor).unwrap(), &leaf);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_keeper_reopens_an_abandoned_managed_prepare_and_grants_the_successor() {
    use journal_history::GrantChange;
    use logkeeper::stream::writer::GrantOutcome;

    const SUCCESSOR: &str = "urn:logkeeper:client:managed-successor";
    let mut cluster = Cluster::start(Options::new([APP, SUCCESSOR])).await.unwrap();
    let incumbent = cluster.journal(APP).unwrap();
    let stream = stream_with(&incumbent, 1).await;
    let cut = incumbent.stabilize(stream).await.unwrap();
    assert!(matches!(incumbent.change_grant(&cut, 1, GrantChange::Renew { expires: 100 }).await, Ok(GrantOutcome::Applied(_))));
    let [restart, live, absent] = incumbent.ensemble(stream).await.unwrap();
    cluster.stop(absent).await.unwrap();
    let cut = incumbent.grant_cut(stream).await.unwrap();
    let higher = Epoch(cut.ballot().0 + 1);
    cluster.prepare_recovery_ballot(SUCCESSOR, restart, stream, higher, 4242).await.unwrap();
    let config = cluster.config_file(restart).unwrap();
    cluster.stop(restart).await.unwrap();
    let _keeper = Child(Command::new(env!("CARGO_BIN_EXE_logkeeper"))
        .args(["keeper", "--config"])
        .arg(&config)
        .stdout(Stdio::null())
        .spawn().unwrap());
    let transport = cluster.transport(SUCCESSOR).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let check = Request::Check { stream, epoch: Epoch(0) };
            if matches!(transport.call(restart, check).await, Ok(Reply::Checked(view)) if view.promised.as_ref().is_some_and(|(ballot, ..)| *ballot == higher)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(cluster.keeper_frontiers(live, stream).await.unwrap(), (Lsn(1), Lsn(1)));

    let successor = cluster.journal(SUCCESSOR).unwrap();
    let cut = successor.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant().generation, E1);
    assert_eq!(cut.grant().expires, Some(100));
    assert!(cut.ballot() > higher);
    let claim = GrantChange::Acquire { elapsed: 101, expires: 200, handoff: None };
    let GrantOutcome::Applied(grant) = successor.change_grant(&cut, 2, claim).await.unwrap() else {
        panic!("the successor did not acquire the expired grant");
    };
    assert_eq!(grant.generation, Epoch(2));
    assert_eq!(successor.append(stream, grant.generation, Lsn(2), vec![Bytes::from_static(b"after recovery")]).await, Ok(Lsn(2)));
}
