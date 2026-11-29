use std::collections::BTreeSet;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::stream::{
    keeper::{Limits, test_history},
    wire::KeeperId,
};

/// The alerts of section 12.3, each once.
const ALERTS: [&str; 11] = [
    "LogkeeperKeeperDown",
    "LogkeeperFsyncSlow",
    "LogkeeperNotAccepting",
    "LogkeeperDiskHeadroomLow",
    "LogkeeperDiskHeadroomCritical",
    "LogkeeperStreamNearQuota",
    "LogkeeperCorruption",
    "LogkeeperStreamsDegraded",
    "LogkeeperStreamLost",
    "LogkeeperRepairStuck",
    "LogkeeperCertificationLagging",
];

/// The repairer's families (section 12.3), which the repairer's exporter
/// renders once it lands.
const REPAIRER: [&str; 5] = [
    "logkeeper_repair_keepers_lost",
    "logkeeper_streams_degraded",
    "logkeeper_streams_lost",
    "logkeeper_repair_pending",
    "logkeeper_reconfigurations_total",
];

const RULES: &str = include_str!("../../../../deploy/prometheus/logkeeper-alerts.yml");
const DASHBOARD: &str = include_str!("../../../../deploy/grafana/logkeeper.json");

/// The `(name{labels}, value)` samples of an exposition.
fn samples(text: &str) -> Vec<(&str, f64)> {
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| {
            let (series, value) = line.rsplit_once(' ').expect("a sample has a value");
            (series, value.parse().expect("a numeric sample"))
        })
        .collect()
}

fn value(text: &str, series: &str) -> f64 {
    samples(text)
        .into_iter()
        .find(|(name, _)| *name == series)
        .unwrap_or_else(|| panic!("no sample {series} in\n{text}"))
        .1
}

/// The family names an exposition renders: a histogram renders its family
/// through `_bucket`, `_sum` and `_count`.
fn families(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .map(|line| line.split(' ').next().unwrap().to_owned())
        .collect()
}

/// Every `logkeeper_*` name in `source`, without a histogram's suffix.
fn named(source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut rest = source;
    while let Some(at) = rest.find("logkeeper_") {
        let tail = &rest[at..];
        let end = tail
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(tail.len());
        let name = &tail[..end];
        let name = ["_bucket", "_sum", "_count"]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix))
            .unwrap_or(name);
        names.insert(name.to_owned());
        rest = &tail[end..];
    }
    names
}

fn sample_gauges() -> Gauges {
    Gauges {
        uncheckpointed: 7,
        streams: [3, 1, 1, 2, 0],
        quota_used_ratio_max: 0.25,
        ledger_incomplete: 1,
        certified_lag_max: 9,
        keys: [1, 1, 2],
    }
}

#[test]
fn renders_every_keeper_family_once_with_help_and_type() {
    let metrics = Metrics::new(std::env::temp_dir());
    metrics.round(Duration::from_millis(3));
    metrics.round(Duration::from_secs(60));
    let text = metrics.render(Some(&sample_gauges()));
    let expected = [
        "logkeeper_wal_round_seconds",
        "logkeeper_wal_uncheckpointed_bytes",
        "logkeeper_wal_uncheckpointed_limit_bytes",
        "logkeeper_disk_free_bytes",
        "logkeeper_disk_total_bytes",
        "logkeeper_requests_total",
        "logkeeper_streams",
        "logkeeper_stream_quota_used_ratio_max",
        "logkeeper_ledger_incomplete_streams",
        "logkeeper_certified_lag_records_max",
        "logkeeper_corrupt_total",
        "logkeeper_history_keys",
    ];
    assert_eq!(
        families(&text),
        expected.iter().map(|name| name.to_string()).collect()
    );
    for name in expected {
        assert_eq!(
            text.matches(&format!("# HELP {name} ")).count(),
            1,
            "{name}"
        );
    }
    assert_eq!(value(&text, "logkeeper_wal_round_seconds_count"), 2.0);
    assert_eq!(
        value(&text, "logkeeper_wal_round_seconds_bucket{le=\"0.005\"}"),
        1.0
    );
    assert_eq!(
        value(&text, "logkeeper_wal_round_seconds_bucket{le=\"10\"}"),
        1.0
    );
    assert_eq!(
        value(&text, "logkeeper_wal_round_seconds_bucket{le=\"+Inf\"}"),
        2.0
    );
    assert_eq!(value(&text, "logkeeper_wal_round_seconds_sum"), 60.003);
    assert_eq!(value(&text, "logkeeper_streams{role=\"deleted\"}"), 2.0);
    assert_eq!(value(&text, "logkeeper_streams{role=\"lost\"}"), 0.0);
    assert_eq!(
        value(&text, "logkeeper_history_keys{state=\"unreferenced\"}"),
        2.0
    );
    assert_eq!(value(&text, "logkeeper_stream_quota_used_ratio_max"), 0.25);
    assert_eq!(
        value(&text, "logkeeper_wal_uncheckpointed_limit_bytes"),
        wal::MAX_WAL_SUFFIX_BYTES as f64
    );
    // Without the WAL thread the counters and the disk still render.
    let alone = families(&metrics.render(None));
    assert!(alone.contains("logkeeper_corrupt_total"));
    assert!(alone.contains("logkeeper_disk_free_bytes"));
    assert!(!alone.contains("logkeeper_streams"));
}

#[test]
fn requests_count_each_request_of_an_envelope_by_outcome() {
    let metrics = Metrics::new(std::env::temp_dir());
    let check = Request::Check {
        stream: crate::stream::wire::StreamId(1),
        epoch: crate::stream::wire::Epoch(1),
    };
    let list = Request::List {
        cursor: crate::stream::wire::StreamId(0),
        member: KeeperId(1),
        max: 1,
    };
    let envelope = Request::Envelope(vec![check.clone(), list.clone()]);
    assert_eq!(kinds(&envelope), ["check", "list"]);
    assert_eq!(kinds(&Request::Envelope(Vec::new())), ["envelope"]);
    metrics.requests(
        &kinds(&envelope),
        &Ok(Reply::Envelope(vec![
            Reply::Refused(Refusal::NotFound),
            Reply::Created,
        ])),
    );
    metrics.requests(&kinds(&check), &Err(TransportError::TimedOut));
    metrics.requests(&kinds(&list), &Ok(Reply::Created));
    let text = metrics.render(None);
    for (series, count) in [
        ("{kind=\"check\",outcome=\"not_found\"}", 1.0),
        ("{kind=\"check\",outcome=\"timed_out\"}", 1.0),
        ("{kind=\"list\",outcome=\"ok\"}", 2.0),
    ] {
        assert_eq!(
            value(&text, &format!("logkeeper_requests_total{series}")),
            count
        );
    }
    metrics.corrupt(&io::Error::other("not corruption"));
    metrics.corrupt(&io::Error::new(io::ErrorKind::InvalidData, "checksum"));
    assert_eq!(value(&metrics.render(None), "logkeeper_corrupt_total"), 1.0);
}

async fn http(address: std::net::SocketAddr, request: &str) -> String {
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn serves_metrics_over_http_and_refuses_other_paths() {
    let dir = tempfile::tempdir().unwrap();
    let keeper = KeeperId(1);
    let keeper = Keeper::open(dir.path(), keeper, Limits::default(), test_history(keeper)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let serving = tokio::spawn(keeper.serve_metrics(listener, stop.clone()));

    let answer = http(address, "GET /metrics HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
    assert!(head.contains("Content-Type: text/plain; version=0.0.4"));
    assert!(head.contains(&format!("Content-Length: {}", body.len())));
    assert_eq!(value(body, "logkeeper_streams{role=\"member\"}"), 0.0);
    assert_eq!(value(body, "logkeeper_history_keys{state=\"newest\"}"), 1.0);
    assert!(value(body, "logkeeper_disk_total_bytes") > 0.0);

    let head_only = http(address, "HEAD /metrics HTTP/1.1\r\n\r\n").await;
    assert!(head_only.starts_with("HTTP/1.1 200 OK") && head_only.ends_with("\r\n\r\n"));
    assert!(
        http(address, "GET /live HTTP/1.1\r\n\r\n")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        http(address, "GET /metrics extra words\r\n\r\n")
            .await
            .starts_with("HTTP/1.1 400")
    );
    stop.cancel();
    serving.await.unwrap();
}

#[test]
fn alert_rules_are_the_eleven_of_section_12_3_and_complete() {
    let mut names: Vec<&str> = RULES
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- alert: "))
        .collect();
    names.sort_unstable();
    let mut expected = ALERTS;
    expected.sort_unstable();
    assert_eq!(names, expected);
    for field in [
        "expr: ",
        "for: ",
        "severity: ",
        "summary: ",
        "description: ",
    ] {
        assert_eq!(
            RULES.matches(field).count(),
            ALERTS.len(),
            "every alert has {field}"
        );
    }
    #[cfg(feature = "stream")]
    serde_json::from_str::<serde_json::Value>(DASHBOARD).unwrap();
}

/// Three keepers over TLS with their exporters on loopback: drive a stream
/// through the writer, then scrape every keeper.
#[cfg(feature = "stream")]
#[tokio::test]
async fn a_cluster_exports_every_series_the_alerts_and_dashboard_name() {
    use bytes::Bytes;
    use journal_contract::Journal;
    use rcgen::ExtendedKeyUsagePurpose;

    use crate::stream::{
        transport::{
            Config, HistoryConfig, SyncMode, TcpTransport,
            tests::{ca, credentials_with_usages},
        },
        wire::{Epoch, Lsn},
        writer::Writer,
    };

    const CLIENT: &str = "urn:logkeeper:client:writer";
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let roots = dir.join("ca.pem");
    let root = ca(&roots);
    let credentials = |name: &str, uri: &str, purpose| {
        credentials_with_usages(dir, name, uri, vec![purpose], &root, &roots)
    };
    let writer_credentials = credentials("writer", CLIENT, ExtendedKeyUsagePurpose::ClientAuth);
    let stop = CancellationToken::new();
    let mut routes = Vec::new();
    let mut exporters = Vec::new();
    let mut tasks = Vec::new();
    for zone in 0..3u128 {
        let keeper = uuid::Uuid::from_u128(zone + 1);
        let name = format!("keeper-{zone}");
        let tls = credentials(
            &name,
            &format!("urn:logkeeper:keeper:{keeper}"),
            ExtendedKeyUsagePurpose::ServerAuth,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap();
        // The keeper binds its exporter itself: take a free loopback port.
        let metrics_listen = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let config = Config {
            keeper,
            listen,
            metrics_listen: Some(metrics_listen),
            data: dir.join(&name),
            zone: format!("test-zone-{zone}"),
            tls,
            clients: vec![CLIENT.into()],
            writers: vec![CLIENT.into()],
            limits: Limits::default(),
            history: HistoryConfig {
                keys: vec![crate::stream::keeper::test_history_key(
                    dir,
                    KeeperId(keeper.as_u128()),
                )],
            },
            clock: None,
            sync_mode: SyncMode::Fsync,
        };
        tasks.push(tokio::spawn(config.serve(listener, stop.clone())));
        routes.push(format!("{keeper}@{listen}"));
        exporters.push(metrics_listen);
    }
    let url = format!("logkeeper+tls://{}", routes.join(","));
    let (transport, keepers) =
        TcpTransport::open(&url, &writer_credentials, Duration::MAX).unwrap();
    let writer = Writer::new(
        std::sync::Arc::new(transport),
        keepers,
        crate::stream::wire::test_anchor(),
    )
    .unwrap();
    let kept = writer
        .create(writer.genesis().await.unwrap())
        .await
        .unwrap();
    let deleted = writer
        .create(writer.genesis().await.unwrap())
        .await
        .unwrap();
    writer.delete(deleted).await.unwrap();
    assert_eq!(writer.seal(kept, Epoch(1)).await, Ok(Lsn(0)));
    for at in 1..=3 {
        assert_eq!(
            writer
                .append(
                    kept,
                    Epoch(1),
                    Lsn(at),
                    vec![Bytes::from_static(b"scraped")]
                )
                .await,
            Ok(Lsn(at))
        );
    }

    let mut rendered = BTreeSet::new();
    for exporter in exporters {
        let answer = http(exporter, "GET /metrics HTTP/1.1\r\nHost: x\r\n\r\n").await;
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert!(
            value(body, "logkeeper_streams{role=\"member\"}") >= 1.0,
            "{body}"
        );
        assert_eq!(
            value(body, "logkeeper_streams{role=\"deleted\"}"),
            1.0,
            "{body}"
        );
        assert_eq!(value(body, "logkeeper_corrupt_total"), 0.0);
        assert_eq!(value(body, "logkeeper_history_keys{state=\"newest\"}"), 1.0);
        assert!(
            value(body, "logkeeper_wal_round_seconds_count") >= 3.0,
            "{body}"
        );
        value(body, "logkeeper_wal_uncheckpointed_bytes");
        assert!(value(body, "logkeeper_stream_quota_used_ratio_max") > 0.0);
        assert!(value(body, "logkeeper_disk_free_bytes") > 0.0);
        assert!(
            value(
                body,
                "logkeeper_requests_total{kind=\"append\",outcome=\"ok\"}"
            ) >= 3.0
        );
        assert!(value(body, "logkeeper_certified_lag_records_max") <= 3.0);
        rendered.extend(families(body));
    }
    rendered.extend(REPAIRER.iter().map(|name| name.to_string()));
    for (file, source) in [("alert rules", RULES), ("dashboard", DASHBOARD)] {
        let names = named(source);
        assert!(names.len() >= 10, "{file} names too few series");
        for name in names {
            assert!(
                rendered.contains(&name),
                "{file} names {name}, which no exporter renders"
            );
        }
    }

    stop.cancel();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
}
