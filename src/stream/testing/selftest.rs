//! Acceptance tests for the H1–H9 harness surface.

use bytes::Bytes;
use journal_contract::{Epoch, Journal, Lsn};

use super::{Cluster, Options};

use journal_contract::next::{
    Guard, Journal as _, JournalError as NextError, Mode, Reader as _, Tenure,
};
use journal_history::{
    attest::{Anchor as NextAnchor, verify_authority},
    stamp::verify_stamps,
};

use super::next as kernel;
use crate::stream::writer::session::Writer as NextWriter;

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

const APP: &str = "urn:logkeeper:client:kernel-app";
const READER: &str = "urn:logkeeper:client:kernel-reader";
const REPAIRER: &str = "urn:logkeeper:client:kernel-repairer";
const E1: Epoch = Epoch(1);

async fn open_stream(
    cluster: &kernel::Cluster,
    nonce: u128,
) -> (NextWriter, journal_contract::StreamId) {
    let writer = cluster.journal(APP).unwrap();
    let genesis = cluster.genesis(nonce);
    let id = genesis.stream_id();
    assert_eq!(writer.create(genesis).await, Ok(id));
    assert_eq!(writer.seal(id, E1, Guard::None).await, Ok(Lsn(0)));
    (writer, id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h1_loopback_uses_genesis_limits_and_named_principals() {
    let mut options = kernel::Options::new([APP])
        .clients([READER])
        .repairers([REPAIRER])
        .spares(1)
        .limits(journal_contract::next::Limits {
            max_record_bytes: 32,
            max_append_bytes: 64,
            quota_bytes: 128,
        });
    options.keepers = 5;
    let mut cluster = kernel::Cluster::start(options).await.unwrap();
    let endpoints = crate::stream::transport::journal_url_entries(&cluster.url()).unwrap();
    let ids: Vec<_> = endpoints.iter().map(|(keeper, _)| *keeper).collect();
    assert_eq!(ids, cluster.ids());
    assert!(cluster.credentials(APP).unwrap().certificate.is_file());
    let anchor = NextAnchor::decode(&std::fs::read(cluster.anchor_file()).unwrap()).unwrap();
    assert_eq!(&anchor, cluster.anchor());

    let (writer, stream) = open_stream(&cluster, 1).await;
    assert_eq!(
        writer.verified_chain(stream).await.unwrap().params(),
        cluster.params()
    );
    assert_eq!(cluster.params().quota_bytes, 128);
    assert_eq!(cluster.params().n, 5);
    let reader = cluster.journal(READER).unwrap();
    assert_eq!(
        reader.head(stream, Mode::Acknowledged).await.unwrap().head,
        Lsn(0)
    );
    assert_eq!(
        reader.seal(stream, Epoch(2), Guard::None).await,
        Err(NextError::Unauthorized)
    );
    let repairer = cluster.journal(REPAIRER).unwrap();
    assert_eq!(
        repairer.seal(stream, Epoch(2), Guard::None).await,
        Err(NextError::Unauthorized)
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn h2_socketless_keeper_serves_the_next_contract() {
    let mut cluster = kernel::Cluster::in_memory(kernel::Options::new([APP]).seed(2))
        .await
        .unwrap();
    let (writer, stream) = open_stream(&cluster, 2).await;
    let value = Bytes::from_static(b"socketless");
    assert_eq!(
        writer.append(stream, E1, Lsn(1), vec![value.clone()]).await,
        Ok(Lsn(1))
    );
    let reader = cluster.reader(APP).unwrap();
    let page = reader
        .read(stream, Lsn(1), 8, std::time::Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page.records, vec![(Lsn(1), value)]);
    assert_eq!(page.head, Lsn(1));
    assert!(!page.ended);
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn h3_restart_and_wipe_change_identity_and_moves_report_tenure() {
    let options = kernel::Options::new([APP]).spares(2).seed(3);
    let mut cluster = kernel::Cluster::in_memory(options).await.unwrap();
    let (writer, stream) = open_stream(&cluster, 3).await;
    let old = cluster.keepers()[0];
    let identity = cluster.store_identity(old).unwrap();
    cluster.stop(old).await.unwrap();
    assert_eq!(
        writer.head(stream, Mode::Acknowledged).await.unwrap().head,
        Lsn(0)
    );
    cluster.restart(old).await.unwrap();
    assert_eq!(cluster.store_identity(old).unwrap(), identity);
    cluster.partition(APP, old);
    cluster.slow(old, std::time::Duration::from_secs(30));
    assert_eq!(
        writer
            .append(stream, E1, Lsn(1), vec![Bytes::from_static(b"before move")])
            .await,
        Ok(Lsn(1))
    );
    cluster.heal();

    let fresh = cluster.wipe(old).await.unwrap();
    assert_ne!(fresh, old);
    assert_ne!(cluster.store_identity(fresh).unwrap(), identity);
    let mover = cluster.move_stream(stream).await.unwrap();
    let fenced = writer
        .append(stream, E1, Lsn(2), vec![Bytes::from_static(b"fenced")])
        .await;
    assert!(
        matches!(fenced, Err(NextError::Fenced { current, tenure: Tenure::Writer }) if current >= mover),
        "expected a fence from {mover:?}, got {fenced:?}"
    );

    let started = tokio::time::Instant::now();
    let custody = cluster.move_stream_custody(stream).await.unwrap();
    assert!(started.elapsed().as_millis() >= u128::from(cluster.params().quiet_ms));
    assert!(custody > mover);
    let active = cluster.journal(APP).unwrap();
    assert_eq!(
        active.seal(stream, mover, Guard::None).await,
        Err(NextError::Fenced {
            current: custody,
            tenure: Tenure::Custody
        })
    );
    assert_eq!(
        active.head(stream, Mode::Acknowledged).await.unwrap().head,
        Lsn(1)
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn h3_repair_now_restores_a_parked_stream() {
    let mut cluster = kernel::Cluster::in_memory(kernel::Options::new([APP]).spares(1).seed(303))
        .await
        .unwrap();
    let (writer, stream) = open_stream(&cluster, 303).await;
    assert_eq!(
        writer
            .append(stream, E1, Lsn(1), vec![Bytes::from_static(b"parked")])
            .await,
        Ok(Lsn(1))
    );
    drop(writer);
    let lost = cluster.keepers()[0];
    cluster.stop(lost).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(cluster.params().quiet_ms)).await;
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if cluster.repair_now(lost).await.unwrap().contains(&stream) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("a quiet parked stream should be restored");
    let next = cluster.journal(APP).unwrap();
    assert!(
        next.verified_chain(stream)
            .await
            .unwrap()
            .ensemble()
            .iter()
            .all(|(m, _)| m.keeper != lost)
    );
    assert_eq!(
        next.head(stream, Mode::Acknowledged).await.unwrap().head,
        Lsn(1)
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn h4_each_keeper_attests_its_shifted_clock_and_one_late_stamp() {
    use crate::stream::kwire::{Reply, Request};

    let options = kernel::Options::new([APP])
        .clients([READER])
        .timed()
        .seed(4);
    let mut cluster = kernel::Cluster::in_memory(options).await.unwrap();
    let (writer, stream) = open_stream(&cluster, 4).await;
    let chain = writer.verified_chain(stream).await.unwrap();
    let [a, b, ..] = cluster.keepers()[..] else {
        panic!("expected a stamp quorum")
    };
    let challenge = [4; 32];
    let client = cluster.transport(READER).unwrap();
    let Reply::Stamp(before) = client.call(a, Request::Stamp { challenge }).await.unwrap() else {
        panic!("a client should receive a stamp")
    };
    cluster.shift_timed_clock(a, 120_000_000).unwrap();
    let shifted = cluster.stamp(a, challenge).await.unwrap();
    assert!(shifted.lower_micros - before.lower_micros >= 120_000_000);
    let cutoff = shifted.upper_micros + 120_000_000;
    cluster.late_stamp(b, cutoff).unwrap();
    let late = cluster.stamp(b, challenge).await.unwrap();
    assert_eq!(late.upper_micros, cutoff);
    let verified = verify_stamps(&chain, &challenge, &[shifted, late]).unwrap();
    assert_eq!(verified.members().len(), 2);
    assert_eq!(verified.bound().1, cutoff);
    assert!(cluster.stamp(b, challenge).await.unwrap().upper_micros < cutoff);
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn h5_foreign_anchors_and_tampered_authority_fail_verification() {
    let options = kernel::Options::new([APP]).seed(5);
    let mut cluster = kernel::Cluster::in_memory(options.clone()).await.unwrap();
    let mut independent = kernel::Cluster::in_memory(options.independent())
        .await
        .unwrap();
    assert!(cluster.anchor().independent_of(independent.anchor()));
    let (writer, stream) = open_stream(&cluster, 5).await;
    let (verified, proof) = writer.verified_authority(stream).await.unwrap();
    let (other_writer, other_stream) = open_stream(&independent, 5).await;
    let other = other_writer.verified_chain(other_stream).await.unwrap();
    assert!(verified.trust_base().is_disjoint(other.trust_base()));
    for anchor in [cluster.foreign_anchor(), independent.anchor().clone()] {
        assert!(verify_authority(&anchor, stream, &proof).is_err());
    }
    let tampered = kernel::tamper((&verified, &proof));
    assert!(verify_authority(cluster.anchor(), stream, &tampered).is_err());
    assert_eq!(
        verify_authority(cluster.anchor(), stream, &proof).unwrap(),
        verified
    );
    cluster.shutdown().await.unwrap();
    independent.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h8_conformance_runs_on_both_cluster_kinds() {
    for use_tls in [false, true] {
        let options = kernel::Options::conformance().seed(8);
        let mut cluster = if use_tls {
            kernel::Cluster::start(options).await.unwrap()
        } else {
            kernel::Cluster::in_memory(options).await.unwrap()
        };
        let genesis =
            journal_history::kernel::Genesis::decode(cluster.genesis(8).as_bytes()).unwrap();
        let limits = journal_contract::conformance::next::LIMITS;
        assert_eq!(
            genesis.params.max_record_bytes as usize,
            limits.max_record_bytes
        );
        assert_eq!(
            genesis.params.max_batch_bytes as usize,
            limits.max_append_bytes
        );
        assert_eq!(genesis.params.quota_bytes, limits.quota_bytes);
        cluster.conformance().await.unwrap();
        cluster.shutdown().await.unwrap();
    }
}

#[test]
fn h2_scheduled_cluster_observes_real_stamps_and_synced_bytes() {
    use std::collections::BTreeSet;

    use crate::stream::testing::dst::{Outcome, Quiescence, Scheduler};

    let quiescence = Quiescence::default();
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    quiescence.install(&mut runtime);
    runtime
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            let workload = |io| async move {
                let options = kernel::Options::new([APP]).timed().seed(27);
                let mut cluster = kernel::Cluster::scheduled(options, io).await.unwrap();
                let (writer, stream) = open_stream(&cluster, 27).await;
                let bytes = Bytes::from_static(b"synced test record");
                assert_eq!(
                    writer.append(stream, E1, Lsn(1), vec![bytes.clone()]).await,
                    Ok(Lsn(1))
                );
                let copies = cluster.synced_copies(stream, Lsn(1)).unwrap();
                assert!(copies.len() >= 2);
                for copy in &copies {
                    assert_eq!(
                        (copy.stream, copy.at, &copy.bytes),
                        (stream, Lsn(1), &bytes)
                    );
                }
                assert_eq!(
                    copies
                        .iter()
                        .map(|copy| copy.zone.as_str())
                        .collect::<BTreeSet<_>>()
                        .len(),
                    copies.len()
                );

                let roster = writer.verified_chain(stream).await.unwrap().roster_end();
                let witness = cluster.stamp_witness(stream, [27; 32]).await.unwrap();
                assert_eq!(witness.roster_at, roster);
                assert!(witness.stamps.len() >= 2);
                assert_eq!(
                    witness
                        .stamps
                        .iter()
                        .map(|stamp| stamp.keeper)
                        .collect::<BTreeSet<_>>(),
                    witness
                        .verified
                        .members()
                        .iter()
                        .map(|bound| bound.keeper)
                        .collect()
                );
                assert_eq!(witness.stamps.len(), witness.verified.members().len());
                assert_eq!(witness.verified.challenge(), &[27; 32]);

                let keeper = copies[0].keeper;
                cluster.stop(keeper).await.unwrap();
                assert!(
                    cluster
                        .synced_copies(stream, Lsn(1))
                        .unwrap()
                        .contains(&copies[0])
                );
                cluster.restart(keeper).await.unwrap();
                assert!(
                    cluster
                        .synced_copies(stream, Lsn(1))
                        .unwrap()
                        .contains(&copies[0])
                );
                cluster.shutdown().await.unwrap();
                (copies, witness)
            };
            let (mut scheduler, io) = Scheduler::new(27, quiescence.clone());
            let observed = scheduler
                .drive(workload(io), None, |_| Outcome::Complete)
                .await
                .unwrap();
            for operation in ["packet.request", "packet.reply", "wal.sync"] {
                assert!(
                    scheduler
                        .trace()
                        .iter()
                        .any(|decision| decision.ready[decision.chosen].operation == operation)
                );
            }
            let (mut replay, io) = Scheduler::new(27, quiescence);
            let repeated = replay
                .drive(workload(io), Some(scheduler.trace()), |_| Outcome::Complete)
                .await
                .unwrap();
            assert_eq!(observed, repeated);
        });
}

#[tokio::test]
async fn h9_salvage_stops_at_the_stored_cut_and_rejects_a_persisted_forgery() {
    let mut cluster = kernel::Cluster::in_memory(kernel::Options::new([APP]).seed(9))
        .await
        .unwrap();
    let (writer, stream) = open_stream(&cluster, 9).await;
    assert_eq!(
        writer
            .append(stream, E1, Lsn(1), vec![Bytes::from_static(b"certified")])
            .await,
        Ok(Lsn(1))
    );
    let (_, proof) = writer.verified_authority(stream).await.unwrap();
    let [survivor, ..] = cluster.keepers()[..] else {
        panic!("expected a survivor")
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if cluster
                .stored_cut(survivor, stream, &proof)
                .await
                .is_ok_and(|cut| cut.end() == Lsn(1))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the published record should have a stored certificate");

    let original = cluster.stored_certificate(survivor, stream).await.unwrap();
    assert_eq!(cluster.uncertified_tail(stream, 2).await.unwrap(), Lsn(3));
    assert_eq!(
        writer.head(stream, Mode::Acknowledged).await.unwrap().head,
        Lsn(3)
    );
    let lost: Vec<_> = cluster
        .keepers()
        .into_iter()
        .filter(|keeper| *keeper != survivor)
        .collect();
    cluster.lose(&lost).await.unwrap();
    cluster.stop(survivor).await.unwrap();
    cluster.restart(survivor).await.unwrap();
    assert_eq!(
        cluster.stored_certificate(survivor, stream).await.unwrap(),
        original
    );
    assert_eq!(
        cluster
            .stored_cut(survivor, stream, &proof)
            .await
            .unwrap()
            .end(),
        Lsn(1)
    );
    let verified = cluster
        .salvage_read(survivor, stream, &proof, Lsn(1), 8)
        .await
        .unwrap();
    assert_eq!(verified.end(), Lsn(1));
    assert_eq!(
        verified.page().records,
        vec![(Lsn(1), Bytes::from_static(b"certified"))]
    );
    assert_eq!(
        writer.head(stream, Mode::Acknowledged).await,
        Err(NextError::Unavailable)
    );
    cluster.stop(survivor).await.unwrap();
    cluster
        .forge_certified_head(survivor, stream)
        .await
        .unwrap();
    cluster.restart(survivor).await.unwrap();
    let forged = cluster.stored_certificate(survivor, stream).await.unwrap();
    assert_eq!(forged.statement, original.statement);
    assert_ne!(forged, original);
    assert!(cluster.stored_cut(survivor, stream, &proof).await.is_err());
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_no2() {
    use crate::stream::proposer::outcome::{Failure, Vote, blocked, fence_position};
    use journal_history::kernel::{Ballot, Genesis, LinkKind, Tenure as KernelTenure};

    let mut cluster = kernel::Cluster::in_memory(kernel::Options::new([APP]).spares(1).seed(102))
        .await
        .unwrap();
    let (writer, stream) = open_stream(&cluster, 102).await;
    let genesis = Genesis::decode(cluster.genesis(102).as_bytes()).unwrap();
    assert_eq!(
        writer
            .append(stream, E1, Lsn(1), vec![Bytes::from_static(b"before")])
            .await,
        Ok(Lsn(1))
    );
    cluster.move_active(&writer, stream).await.unwrap();
    assert_eq!(
        writer
            .append(stream, E1, Lsn(2), vec![Bytes::from_static(b"after")])
            .await,
        Ok(Lsn(2))
    );
    let (chain, proof) = writer.verified_authority(stream).await.unwrap();
    let movement = proof
        .links
        .iter()
        .find(|link| matches!(link.link.entry.kind, LinkKind::Reconfigure { .. }))
        .unwrap();
    let link_index = movement.link.index.0 + movement.link.entry.at.0 - 1;
    let first = link_index - 1;
    let last = link_index + 1;
    let outgoing = &genesis.members;
    let incoming = chain.ensemble();
    let removed = outgoing
        .iter()
        .find(|(member, _)| incoming.iter().all(|(other, _)| other != member))
        .unwrap()
        .0
        .keeper;
    let still_live = outgoing
        .iter()
        .find(|(member, _)| incoming.iter().any(|(other, _)| other == member))
        .unwrap()
        .0
        .keeper;
    let request = Ballot {
        epoch: 1,
        identity: [1; 32],
        proposal: 1,
        tenure: KernelTenure::Writer,
    };
    let witness = Ballot {
        epoch: 2,
        proposal: 2,
        ..request
    };
    let decision = |position| {
        let voters = if position < link_index {
            outgoing
        } else {
            incoming
        };
        let vote = |keeper| {
            Some(if keeper == removed || keeper == still_live {
                Vote::Fenced(witness)
            } else {
                Vote::Unavailable
            })
        };
        blocked(voters, request, vote, false, false, false)
    };
    assert_eq!(
        decision(fence_position(first, last)),
        Failure::Fenced(witness)
    );
    assert_eq!(decision(last), Failure::Unavailable);
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_nk17() {
    use crate::stream::kwire::{Refusal, Reply, Request};

    let mut cluster = kernel::Cluster::in_memory(kernel::Options::new([APP]).spares(1).seed(117))
        .await
        .unwrap();
    let (writer, stream) = open_stream(&cluster, 117).await;
    assert_eq!(
        writer
            .append(stream, E1, Lsn(1), vec![Bytes::from_static(b"discarded")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(writer.trim(stream, E1, Lsn(1)).await, Ok(()));
    cluster.move_active(&writer, stream).await.unwrap();
    let learner = cluster.spares()[0];
    assert!(
        writer
            .verified_chain(stream)
            .await
            .unwrap()
            .ensemble()
            .iter()
            .any(|(member, _)| member.keeper == learner)
    );
    let request = Request::Read {
        stream,
        from: Lsn(1),
        max: 1,
        wait_ms: 0,
    };
    let reply = cluster
        .transport(APP)
        .unwrap()
        .call(learner, request)
        .await
        .unwrap();
    assert_eq!(reply, Reply::Refused(Refusal::Trimmed { floor: Lsn(2) }));
    cluster.shutdown().await.unwrap();
}
