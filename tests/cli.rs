//! The writer-driven operator CLI (`writer-driven-endgame.md`, section 12.2):
//! `keeper inspect`, `verify` and `forget` on a stopped keeper's directory,
//! `journal init`, and `dev` (H7).
#![cfg(feature = "testing")]

use std::{
    io::{BufRead as _, BufReader},
    process::{Command, Output, Stdio},
    time::Duration,
};

use bytes::Bytes;
use journal_contract::{Epoch, Journal, Lsn, StreamId};
use journal_history::Anchor;
use logkeeper::stream::{
    testing::{Cluster, Options},
    transport::{Credentials, TcpTransport, journal_url_entries},
    writer::Writer,
};

const APP: &str = "urn:logkeeper:client:app";
const E1: Epoch = Epoch(1);

fn logkeeper(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_logkeeper"))
        .args(args)
        .output()
        .expect("run logkeeper")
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
async fn journal_init_builds_the_anchor_and_names_the_url() {
    let cluster = Cluster::start(Options::new([APP]).uninitialized())
        .await
        .unwrap();
    cluster.credentials(APP).unwrap();
    let unnamed = journal_url_entries(&cluster.url())
        .unwrap()
        .iter()
        .map(|(_, address)| address.clone())
        .collect::<Vec<_>>()
        .join(",");
    let unnamed = format!("logkeeper+tls://{unnamed}");
    let out = cluster.directory().join("init-anchor");
    let tls = cluster.credentials_dir(APP);
    let args = [
        "journal",
        "init",
        "--url",
        &unnamed,
        "--tls",
        tls.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ];
    let init = tokio::task::spawn_blocking({
        let args = args.map(str::to_owned);
        move || {
            Command::new(env!("CARGO_BIN_EXE_logkeeper"))
                .args(args)
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert!(init.status.success(), "{init:?}");
    let url = String::from_utf8(init.stdout).unwrap().trim().to_owned();
    assert_eq!(url, cluster.url());
    let anchor = Anchor::read(&mut std::fs::File::open(&out).unwrap()).unwrap();
    assert_eq!(
        anchor.ensemble().map(|member| member.keeper).to_vec(),
        cluster.keepers()
    );
    let again = tokio::task::spawn_blocking({
        let args = args.map(str::to_owned);
        move || {
            Command::new(env!("CARGO_BIN_EXE_logkeeper"))
                .args(args)
                .output()
                .unwrap()
        }
    })
    .await
    .unwrap();
    assert!(!again.status.success(), "init never replaces an anchor");

    // The new journal serves writers.
    let credentials = Credentials::from_directory(&tls);
    let (transport, keepers) =
        TcpTransport::open(&url, &credentials, Duration::from_secs(5)).unwrap();
    let writer = Writer::new(std::sync::Arc::new(transport), keepers, anchor).unwrap();
    stream_with(&writer, 1).await;
}

/// Kills a `logkeeper dev` child when the test ends.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn dev(dir: &std::path::Path) -> (Child, String) {
    let mut child = Child(
        Command::new(env!("CARGO_BIN_EXE_logkeeper"))
            .args(["dev", "--keepers", "3", "--dir", dir.to_str().unwrap()])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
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
        move || dev(&dir)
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
        move || dev(&dir)
    })
    .await
    .unwrap();
    assert_eq!(again, url);
    let writer = open(&again, anchor);
    assert_eq!(writer.head(stream).await, Ok(Lsn(2)));
}
