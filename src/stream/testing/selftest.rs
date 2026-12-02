//! Acceptance tests for the H1–H9 harness surface.

use bytes::Bytes;
use journal_contract::{Epoch, Journal, Lsn};

use super::{Cluster, Options};

#[tokio::test(start_paused = true)]
async fn h6_fault_journal_scripts_refusals_and_head_modes() {
    super::next::assert_scripted_faults().await;
}

#[tokio::test]
async fn h7_dev_reopens_a_persistent_loopback_cluster() {
    // `logkeeper dev` uses this persistent loopback entry point. The CLI
    // integration test also exercises argument parsing and the child process.
    const PRINCIPAL: &str = "urn:logkeeper:client:dev";
    let dir = tempfile::tempdir().unwrap();
    let options = Options::new([PRINCIPAL]).directory(dir.path());
    let mut cluster = Cluster::start(options.clone()).await.unwrap();
    let url = cluster.url();
    let anchor = std::fs::read(cluster.anchor_file()).unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(7)).await.unwrap();
    assert_eq!(writer.seal(stream, Epoch(1)).await, Ok(Lsn(0)));
    let payload = Bytes::from_static(b"retained across dev restart");
    assert_eq!(
        writer
            .append(stream, Epoch(1), Lsn(1), vec![payload.clone()])
            .await,
        Ok(Lsn(1))
    );
    drop(writer);
    cluster.shutdown().await.unwrap();
    drop(cluster);

    let mut cluster = Cluster::start(options).await.unwrap();
    assert_eq!(cluster.url(), url);
    assert_eq!(std::fs::read(cluster.anchor_file()).unwrap(), anchor);
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let page = writer
        .read(stream, Lsn(1), 1, std::time::Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page.records, vec![(Lsn(1), payload)]);
    drop(writer);
    cluster.shutdown().await.unwrap();
}
