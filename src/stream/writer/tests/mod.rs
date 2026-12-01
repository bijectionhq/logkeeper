mod authority;
mod batch;
mod certify;
mod history;
mod keeper;
mod links;
mod reconfigure;

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use bytes::Bytes;
use futures::{future::join_all, poll};
use journal_contract::{Epoch, Genesis, Identity, Journal, JournalError, Lsn, StreamId};

use super::{ObservedHead, SealPolicy, Writer};
use crate::stream::wire::{KeeperId, LinkIndex, records_entries};
use keeper::{Fault, Gate, KEEPERS, Kind, Network};

/// A genesis of `nonce` on `ensemble`, with the roster's keys.
pub(super) fn genesis(nonce: u128, ensemble: [KeeperId; 3]) -> Genesis {
    journal_history::genesis(
        keeper::ANCHOR.journal(),
        &Identity::from_static("urn:logkeeper:client:test"),
        nonce,
        keeper::ROSTER,
        &ensemble.map(keeper::member),
    )
}

static STREAM_GENESIS: LazyLock<Genesis> =
    LazyLock::new(|| genesis(42, [KEEPERS[0], KEEPERS[1], KEEPERS[2]]));
static STREAM: LazyLock<StreamId> = LazyLock::new(|| STREAM_GENESIS.stream_id());
const E1: Epoch = Epoch(1);
const E2: Epoch = Epoch(2);
const E3: Epoch = Epoch(3);
const WAIT: Duration = Duration::from_secs(2);

fn writer(network: &Arc<Network>, identity: u128) -> Writer {
    Writer::new(network.client(identity), KEEPERS, keeper::ANCHOR.clone()).unwrap()
}

async fn started() -> (Arc<Network>, Writer) {
    let network = Arc::new(Network::default());
    let writer = writer(&network, 1);
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    network
        .until(|| {
            KEEPERS[..3]
                .iter()
                .all(|&id| network.view(id, *STREAM).is_some())
        })
        .await;
    assert_eq!(writer.seal(*STREAM, E1).await, Ok(Lsn(0)));
    network
        .until(|| {
            KEEPERS[..3]
                .iter()
                .all(|&id| network.view(id, *STREAM).unwrap().synced == Some(E1))
        })
        .await;
    (network, writer)
}

fn record(value: &'static str) -> Bytes {
    Bytes::from_static(value.as_bytes())
}

#[tokio::test(start_paused = true)]
async fn different_payload_after_uncertain_append_has_no_decided_conflict() {
    let (network, writer) = started().await;
    let [survivor, second, third] = KEEPERS[..3].try_into().unwrap();
    network.down(second, true);
    network.down(third, true);

    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("first")])
            .await,
        Err(JournalError::Unavailable)
    );
    network
        .until(|| network.view(survivor, *STREAM).unwrap().tail == Lsn(1))
        .await;
    assert_eq!(network.view(survivor, *STREAM).unwrap().head, Lsn(0));
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("different")])
            .await,
        Err(JournalError::Unavailable),
        "an unresolved append cannot report a decided conflict"
    );

    network.down(second, false);
    network.down(third, false);
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("first")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("different")])
            .await,
        Err(JournalError::Conflict { head: Lsn(1) })
    );
}

#[tokio::test(start_paused = true)]
async fn publishing_on_first_accept_would_expose_a_history_takeover_can_discard() {
    let (network, old) = started().await;
    let [only, left, right] = KEEPERS[..3].try_into().unwrap();
    network.down(left, true);
    network.down(right, true);
    assert_eq!(
        old.append(*STREAM, E1, Lsn(1), vec![record("unselected")])
            .await,
        Err(JournalError::Unavailable)
    );
    network
        .until(|| network.view(only, *STREAM).unwrap().tail == Lsn(1))
        .await;
    let reader = writer(&network, 9);
    let observed = reader
        .read(*STREAM, Lsn(1), 1, Duration::ZERO)
        .await
        .unwrap();
    assert!(
        observed.records.is_empty(),
        "single-keeper read exposed an unchosen record"
    );

    network.down(only, true);
    network.down(left, false);
    network.down(right, false);
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(
        successor
            .append(*STREAM, E2, Lsn(1), vec![record("chosen")])
            .await,
        Ok(Lsn(1))
    );
    let observed = reader
        .read(*STREAM, Lsn(1), 1, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(observed.records, [(Lsn(1), record("chosen"))]);
}

#[tokio::test(start_paused = true)]
async fn stale_trim_checks_the_fence_before_reporting_a_local_head_conflict() {
    let (network, stale) = started().await;
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(
        successor
            .append(*STREAM, E2, Lsn(1), vec![record("first")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        stale.trim(*STREAM, E1, Lsn(1)).await,
        Err(JournalError::Fenced { current: E2 }),
        "a stale writer cannot report a conflict at its old head"
    );
}

#[tokio::test(start_paused = true)]
async fn trim_conflict_uses_writer_authorization() {
    let (network, writer) = started().await;
    assert_eq!(
        writer.trim(*STREAM, E1, Lsn(1)).await,
        Err(JournalError::Conflict { head: Lsn(0) })
    );
    assert!(
        network.calls(Kind::Check).is_empty(),
        "a trim bound must not require client authorization"
    );
}

#[tokio::test(start_paused = true)]
async fn trim_and_delete_wait_for_a_distinct_durable_reply() {
    use crate::stream::wire::{Refusal, Reply, Request, Transport};

    let (network, writer) = started().await;
    let [first, second, unavailable] = KEEPERS[..3].try_into().unwrap();
    network.down(unavailable, true);

    let gate = Gate::new();
    network.fault(second, Kind::Trim, Fault::HoldReply(gate.clone()));
    let trim = writer.trim(*STREAM, E1, Lsn(0));
    tokio::pin!(trim);
    tokio::select! {
        _ = gate.reached() => {}
        _ = &mut trim => panic!("Trim returned without the second keeper reply"),
    }
    assert!(poll!(&mut trim).is_pending());
    gate.release();
    assert_eq!(trim.await, Ok(()));

    let gate = Gate::new();
    // The publication that commits the `Delete` link is answered after the
    // keeper erased the stream.
    network.fault(second, Kind::Publish, Fault::HoldReply(gate.clone()));
    let delete = writer.delete(*STREAM);
    tokio::pin!(delete);
    tokio::select! {
        _ = gate.reached() => {}
        _ = &mut delete => panic!("Delete returned without the second keeper's publication"),
    }
    assert!(poll!(&mut delete).is_pending());
    gate.release();
    assert_eq!(delete.await, Ok(()));
    for keeper in [first, second] {
        assert_eq!(
            network
                .client(1)
                .call(
                    keeper,
                    Request::Check {
                        stream: *STREAM,
                        epoch: E1
                    }
                )
                .await,
            Ok(Reply::Refused(Refusal::Deleted))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn zombie_writer_is_fenced_and_recovery_contains_the_prior_commit() {
    let (network, zombie) = started().await;
    assert_eq!(
        zombie
            .append(*STREAM, E1, Lsn(1), vec![record("prior")])
            .await,
        Ok(Lsn(1))
    );
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert_eq!(
        zombie
            .append(*STREAM, E1, Lsn(2), vec![record("zombie")])
            .await,
        Err(JournalError::Fenced { current: E2 })
    );
    assert_eq!(zombie.head(*STREAM).await, Ok(Lsn(1)));
    assert_eq!(
        successor
            .append(*STREAM, E2, Lsn(2), vec![record("new")])
            .await,
        Ok(Lsn(2))
    );
    let page = successor.read(*STREAM, Lsn(1), 2, WAIT).await.unwrap();
    assert_eq!(page.records[0], (Lsn(1), record("prior")));
}

#[tokio::test(start_paused = true)]
async fn two_identities_at_the_same_epoch_cannot_both_seal() {
    let (network, _) = started().await;
    let a = writer(&network, 2);
    let b = writer(&network, 3);
    let (a_seal, b_seal) = tokio::join!(a.seal(*STREAM, E2), b.seal(*STREAM, E2));
    assert_ne!(
        a_seal.is_ok(),
        b_seal.is_ok(),
        "one identity must win the seal race"
    );
    let (winner, loser) = if a_seal.is_ok() { (&a, &b) } else { (&b, &a) };
    assert_eq!(
        winner
            .append(*STREAM, E2, Lsn(1), vec![record("chosen")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        loser
            .append(*STREAM, E2, Lsn(1), vec![record("other")])
            .await,
        Err(JournalError::Fenced { current: E2 })
    );
}

#[tokio::test(start_paused = true)]
async fn a_new_writer_with_the_same_identity_cannot_reseal() {
    let (network, original) = started().await;
    assert_eq!(original.clone().seal(*STREAM, E1).await, Ok(Lsn(0)));
    drop(original);

    let restarted = writer(&network, 1);
    assert_eq!(
        restarted.seal(*STREAM, E1).await,
        Err(JournalError::Fenced { current: E1 }),
        "independent writer re-elected an existing epoch"
    );
    assert_eq!(restarted.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(
        restarted
            .append(*STREAM, E2, Lsn(1), vec![record("new epoch")])
            .await,
        Ok(Lsn(1))
    );
}

#[tokio::test(start_paused = true)]
async fn head_and_reseal_accept_the_winning_identity_amid_a_split_promise() {
    use crate::stream::wire::{Reply, Request, Transport};

    let (network, _) = started().await;
    let losing = network
        .client(90)
        .call(
            KEEPERS[0],
            Request::Seal {
                stream: *STREAM,
                epoch: E2,
                proposal: 1,
                // The seal committed its `Seal` link, link 1.
                chain_head: LinkIndex(1),
                certified: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(losing, Reply::Sealed { .. }));
    let winner = writer(&network, 2);
    assert_eq!(winner.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(
        winner
            .append(*STREAM, E2, Lsn(1), vec![record("winner")])
            .await,
        Ok(Lsn(1))
    );
    let observer = writer(&network, 3);
    assert_eq!(
        observer.head(*STREAM).await,
        Ok(Lsn(1)),
        "a minority promise must not mask the winning identity"
    );
    assert_eq!(
        winner.seal(*STREAM, E2).await,
        Ok(Lsn(1)),
        "reseal ignores a minority promise"
    );
}

#[tokio::test(start_paused = true)]
async fn recovery_discards_a_longer_tail_from_a_lower_synced_epoch() {
    let (network, first) = started().await;
    first
        .append(*STREAM, E1, Lsn(1), vec![record("prefix")])
        .await
        .unwrap();
    network
        .until(|| {
            KEEPERS[..3]
                .iter()
                .all(|&id| network.view(id, *STREAM).unwrap().tail == Lsn(1))
        })
        .await;
    network.down(KEEPERS[0], true);
    network.down(KEEPERS[1], true);
    assert_eq!(
        first
            .append(*STREAM, E1, Lsn(2), vec![record("minority")])
            .await,
        Err(JournalError::Unavailable)
    );
    network
        .until(|| network.view(KEEPERS[2], *STREAM).unwrap().tail == Lsn(2))
        .await;
    network.down(KEEPERS[0], false);
    network.down(KEEPERS[1], false);
    network.down(KEEPERS[2], true);
    let second = writer(&network, 2);
    assert_eq!(second.seal(*STREAM, E2).await, Ok(Lsn(1)));
    network.down(KEEPERS[1], true);
    network.down(KEEPERS[2], false);
    let third = writer(&network, 3);
    assert_eq!(third.seal(*STREAM, E3).await, Ok(Lsn(1)));
    assert_eq!(network.view(KEEPERS[2], *STREAM).unwrap().tail, Lsn(1));
    third
        .append(*STREAM, E3, Lsn(2), vec![record("replacement")])
        .await
        .unwrap();
    let page = third.read(*STREAM, Lsn(2), 1, WAIT).await.unwrap();
    assert_eq!(page.records, [(Lsn(2), record("replacement"))]);
}

#[tokio::test(start_paused = true)]
async fn recovery_fetches_a_durable_tail_before_any_keeper_advertises_commit() {
    let (network, first) = started().await;
    network.down(KEEPERS[2], true);
    for keeper in KEEPERS[..2].iter().copied() {
        network.fault(keeper, Kind::Append, Fault::LoseReply);
    }
    assert_eq!(
        first
            .append(*STREAM, E1, Lsn(1), vec![record("unknown")])
            .await,
        Err(JournalError::Unavailable)
    );
    network
        .until(|| {
            KEEPERS[..2]
                .iter()
                .all(|&id| network.view(id, *STREAM).unwrap().tail == Lsn(1))
        })
        .await;
    assert_eq!(
        first
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        []
    );
    network.down(KEEPERS[1], true);
    network.down(KEEPERS[2], false);
    let next = writer(&network, 2);
    assert_eq!(next.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert!(!network.calls(Kind::Recover).is_empty());
    assert_eq!(
        next.read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("unknown"))]
    );
}

#[tokio::test(start_paused = true)]
async fn append_retry_after_lost_replies_is_exact() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    for keeper in KEEPERS[..2].iter().copied() {
        network.fault(keeper, Kind::Append, Fault::LoseReply);
    }
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("once")])
            .await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("changed")])
            .await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("once")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("once")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("changed")])
            .await,
        Err(JournalError::Conflict { head: Lsn(1) })
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(3), vec![record("gap")])
            .await,
        Err(JournalError::Conflict { head: Lsn(1) })
    );
}

#[tokio::test(start_paused = true)]
async fn committed_retry_does_not_send_unassigned_bytes() {
    let (network, writer) = started().await;
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("chosen")])
            .await,
        Ok(Lsn(1))
    );
    network
        .until(|| {
            KEEPERS[..3]
                .iter()
                .all(|&keeper| network.view(keeper, *STREAM).unwrap().tail == Lsn(1))
        })
        .await;
    let sent = network.calls(Kind::Append);
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("different")])
            .await,
        Err(JournalError::Conflict { head: Lsn(1) })
    );
    assert_eq!(
        network.calls(Kind::Append),
        sent,
        "committed retry sent unassigned bytes"
    );
}

#[tokio::test(start_paused = true)]
async fn conflicting_retry_cannot_fill_a_lagging_keeper() {
    let (network, writer) = started().await;
    let lagging = KEEPERS[2];
    network.down(lagging, true);
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("chosen")])
            .await,
        Ok(Lsn(1))
    );
    network.down(lagging, false);

    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("other")])
            .await,
        Err(JournalError::Conflict { head: Lsn(1) })
    );
    // The background lane may have already repaired the keeper. A retry must
    // never let that keeper publish the conflicting payload at this position.
    let reply = crate::stream::wire::Transport::call(
        &*network.client(1),
        lagging,
        crate::stream::wire::Request::Read {
            stream: *STREAM,
            from: Lsn(1),
            max: 1,
            wait_ms: 0,
        },
    )
    .await
    .unwrap();
    let crate::stream::wire::Reply::Records { records, .. } = reply else {
        panic!("expected a page, got {reply:?}");
    };
    assert!(
        records.is_empty() || records == [(Lsn(1), record("chosen"))],
        "conflicting retry published different bytes on a lagging keeper"
    );
}

#[tokio::test(start_paused = true)]
async fn seal_retries_lost_promises_and_completed_syncs_at_the_same_epoch() {
    let (network, _) = started().await;
    let next = writer(&network, 2);
    network.down(KEEPERS[2], true);
    for keeper in KEEPERS[..2].iter().copied() {
        network.fault(keeper, Kind::Seal, Fault::LoseReply);
    }
    assert_eq!(next.seal(*STREAM, E2).await, Err(JournalError::Unavailable));
    for keeper in KEEPERS[..2].iter().copied() {
        network.fault(keeper, Kind::Sync, Fault::LoseReply);
    }
    assert_eq!(next.seal(*STREAM, E2).await, Err(JournalError::Unavailable));
    assert_eq!(next.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(next.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(
        next.append(*STREAM, E2, Lsn(1), vec![record("once")]).await,
        Ok(Lsn(1))
    );
}

#[tokio::test(start_paused = true)]
async fn one_keeper_down_requires_both_survivors_to_acknowledge() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    let gate = Gate::new();
    network.fault(KEEPERS[1], Kind::Append, Fault::HoldReply(gate.clone()));
    let pending = writer.append(*STREAM, E1, Lsn(1), vec![record("duplex")]);
    tokio::pin!(pending);
    assert!(poll!(&mut pending).is_pending());
    gate.reached().await;
    network
        .until(|| network.view(KEEPERS[0], *STREAM).unwrap().tail == Lsn(1))
        .await;
    assert!(
        poll!(&mut pending).is_pending(),
        "one acknowledgement cannot head"
    );
    gate.release();
    assert_eq!(pending.await, Ok(Lsn(1)));
    network.down(KEEPERS[1], true);
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(2), vec![record("minority")])
            .await,
        Err(JournalError::Unavailable)
    );
}

#[tokio::test(start_paused = true)]
async fn append_pipeline_advances_without_waiting_for_a_slow_third_keeper() {
    let (network, writer) = started().await;
    let gate = Gate::new();
    network.fault(KEEPERS[2], Kind::Append, Fault::HoldReply(gate.clone()));
    let calls = async {
        tokio::join!(
            writer.append(*STREAM, E1, Lsn(1), vec![record("first")]),
            writer.append(*STREAM, E1, Lsn(2), vec![record("second")])
        )
    };
    assert_eq!(
        tokio::time::timeout(WAIT, calls).await.unwrap(),
        (Ok(Lsn(1)), Ok(Lsn(2)))
    );
    gate.reached().await;
    // Both pending records travel in the slow keeper's single held append.
    assert_eq!(network.view(KEEPERS[2], *STREAM).unwrap().tail, Lsn(2));
    gate.release();
    network
        .until(|| network.view(KEEPERS[2], *STREAM).unwrap().tail == Lsn(2))
        .await;
}

#[tokio::test(start_paused = true)]
async fn heads_waiting_on_the_same_stream_batch_into_one_fresh_round() {
    let (network, writer) = started().await;
    let start = network.calls(Kind::Check).len();
    let results = join_all((0..32).map(|_| writer.head(*STREAM))).await;
    assert_eq!(results, vec![Ok(Lsn(0)); 32]);
    let checks = network.calls(Kind::Check);
    assert!(
        (2..=3).contains(&(checks.len() - start)),
        "one Check per keeper"
    );
    writer
        .append(*STREAM, E1, Lsn(1), vec![record("frontier")])
        .await
        .unwrap();
    assert_eq!(writer.head(*STREAM).await, Ok(Lsn(1)));
    assert!(network.calls(Kind::Check).len() > checks.len());
}

#[tokio::test(start_paused = true)]
async fn head_joining_after_a_round_opens_gets_a_new_round() {
    let (network, writer) = started().await;
    let gate = Gate::new();
    network.down(KEEPERS[2], true);
    network.fault(KEEPERS[0], Kind::Check, Fault::HoldReply(gate.clone()));
    let old = tokio::spawn({
        let writer = writer.clone();
        async move { writer.head(*STREAM).await }
    });
    gate.reached().await;
    writer
        .append(*STREAM, E1, Lsn(1), vec![record("after old round")])
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(WAIT, writer.head(*STREAM))
            .await
            .unwrap(),
        Ok(Lsn(1))
    );
    gate.release();
    assert!(old.await.unwrap().is_ok());
}

#[tokio::test(start_paused = true)]
async fn observer_head_requires_quorum_commit_coverage() {
    let (network, writer) = started().await;
    let observer = self::writer(&network, 9);
    network.down(KEEPERS[2], true);
    let gate = Gate::new();
    network.fault(KEEPERS[1], Kind::Append, Fault::HoldReply(gate.clone()));
    let pending = writer.append(*STREAM, E1, Lsn(1), vec![record("tail")]);
    tokio::pin!(pending);
    assert!(poll!(&mut pending).is_pending());
    gate.reached().await;
    assert_eq!(observer.head(*STREAM).await, Err(JournalError::Unavailable));
    gate.release();
    assert_eq!(pending.await, Ok(Lsn(1)));
    network
        .until(|| {
            KEEPERS[..2]
                .iter()
                .all(|&id| network.view(id, *STREAM).unwrap().head == Lsn(1))
        })
        .await;
    assert_eq!(observer.head(*STREAM).await, Ok(Lsn(1)));
}

#[tokio::test(start_paused = true)]
async fn writer_head_confirms_the_sealed_proposer_even_when_the_head_stays_the_same() {
    let (network, prior) = started().await;
    assert_eq!(
        prior
            .append(*STREAM, E1, Lsn(1), vec![record("kept")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(prior.confirm_writer_head(*STREAM, E1).await, Ok(Lsn(1)));

    for keeper in &KEEPERS[1..3] {
        network.down(*keeper, true);
    }
    assert_eq!(
        prior.confirm_writer_head(*STREAM, E1).await,
        Err(JournalError::Unavailable)
    );
    for keeper in &KEEPERS[1..3] {
        network.down(*keeper, false);
    }

    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert_eq!(prior.head(*STREAM).await, Ok(Lsn(1)));
    assert_eq!(
        prior.confirm_writer_head(*STREAM, E1).await,
        Err(JournalError::Fenced { current: E2 })
    );
    assert_eq!(successor.confirm_writer_head(*STREAM, E2).await, Ok(Lsn(1)));

    let reopened = writer(&network, 2);
    assert_eq!(
        reopened.confirm_writer_head(*STREAM, E2).await,
        Err(JournalError::Fenced { current: E2 })
    );
}

#[tokio::test(start_paused = true)]
async fn writer_head_refuses_while_the_ensemble_changes() {
    let (network, writer) = started().await;
    let learner = KEEPERS[3];
    let gate = Gate::new();
    network.fault(learner, Kind::Join, Fault::HoldRequest(gate.clone()));
    let change = writer.reconfigure(*STREAM, 2, learner);
    tokio::pin!(change);
    assert!(poll!(&mut change).is_pending());
    gate.reached().await;
    assert_eq!(
        writer.confirm_writer_head(*STREAM, E1).await,
        Err(JournalError::Unavailable)
    );
    gate.release();
    assert_eq!(change.await, Ok(()));
    assert_eq!(writer.confirm_writer_head(*STREAM, E1).await, Ok(Lsn(0)));
}

#[tokio::test(start_paused = true)]
async fn observed_bookmark_is_tied_to_the_retained_floor() {
    let (network, original) = started().await;
    let [first, _, third] = KEEPERS[..3].try_into().unwrap();
    network.down(third, true);
    original
        .append(
            *STREAM,
            E1,
            Lsn(1),
            vec![record("old"), record("a"), record("checkpoint")],
        )
        .await
        .unwrap();

    assert_eq!(
        original
            .trim_with_bookmark(*STREAM, E1, Lsn(1), Lsn(4))
            .await,
        Err(JournalError::Conflict { head: Lsn(3) })
    );
    assert_eq!(
        original
            .trim_with_bookmark(*STREAM, E1, Lsn(1), Lsn(1))
            .await,
        Err(JournalError::Conflict { head: Lsn(3) })
    );
    original
        .trim_with_bookmark(*STREAM, E1, Lsn(1), Lsn(3))
        .await
        .unwrap();
    original
        .trim_with_bookmark(*STREAM, E1, Lsn(1), Lsn(3))
        .await
        .unwrap();
    assert_eq!(
        original
            .trim_with_bookmark(*STREAM, E1, Lsn(1), Lsn(2))
            .await,
        Err(JournalError::Conflict { head: Lsn(3) })
    );

    network.down(first, true);
    network.down(third, false);
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(3)));
    assert_eq!(
        writer(&network, 9).observed_head(*STREAM).await,
        Ok(ObservedHead {
            through: Lsn(3),
            first_retained: Lsn(2),
            bookmark: Some(Lsn(3)),
            replay: None,
            retained_bytes: Some(11),
        })
    );
    assert_eq!(network.view(third, *STREAM).unwrap().bookmark, Some(Lsn(3)));
    assert_eq!(
        successor
            .read(*STREAM, Lsn(3), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(3), record("checkpoint"))]
    );
}

#[tokio::test(start_paused = true)]
async fn read_long_poll_wakes_when_the_keeper_publishes_head() {
    let (network, writer) = started().await;
    let reader = self::writer(&network, 9);
    network.down(KEEPERS[2], true);
    let poll = reader.read(*STREAM, Lsn(1), 1, WAIT);
    tokio::pin!(poll);
    assert!(poll!(&mut poll).is_pending());
    writer
        .append(*STREAM, E1, Lsn(1), vec![record("wake")])
        .await
        .unwrap();
    let page = tokio::time::timeout(WAIT / 2, &mut poll)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.records, [(Lsn(1), record("wake"))]);
    assert_eq!((page.floor, page.head), (Lsn(1), Lsn(1)));
    assert_eq!(
        writer.trim(*STREAM, E1, Lsn(2)).await,
        Err(JournalError::Conflict { head: Lsn(1) })
    );
    writer.trim(*STREAM, E1, Lsn(1)).await.unwrap();
    network.down(KEEPERS[0], true);
    network.down(KEEPERS[2], false);
    assert_eq!(
        reader.read(*STREAM, Lsn(1), 1, Duration::ZERO).await,
        Err(JournalError::Trimmed { floor: Lsn(2) })
    );
    let empty = reader
        .read(*STREAM, Lsn(2), 8, Duration::from_millis(10))
        .await
        .unwrap();
    assert_eq!(
        (empty.floor, empty.head, empty.records),
        (Lsn(2), Lsn(1), vec![])
    );
}

#[tokio::test(start_paused = true)]
async fn single_keeper_read_serves_committed_records_below_a_remote_floor() {
    let (network, writer) = started().await;
    writer
        .append(*STREAM, E1, Lsn(1), vec![record("retained")])
        .await
        .unwrap();
    let [first, second, third] = KEEPERS[..3].try_into().unwrap();
    network
        .until(|| {
            [first, second, third]
                .into_iter()
                .all(|keeper| network.view(keeper, *STREAM).unwrap().head == Lsn(1))
        })
        .await;
    let reader = self::writer(&network, 9);
    let reads = network.calls(Kind::Read).len();
    assert_eq!(
        reader
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .head,
        Lsn(1)
    );
    assert_eq!(
        &network.calls(Kind::Read)[reads..],
        &[first],
        "read must prefer the nearest keeper"
    );
    network.down(third, true);
    writer.trim(*STREAM, E1, Lsn(1)).await.unwrap();
    network.down(first, true);
    network.down(third, false);

    let checks = network.calls(Kind::Check);
    assert_eq!(network.view(second, *STREAM).unwrap().floor, Lsn(2));
    let page = reader
        .read(*STREAM, Lsn(1), 1, Duration::ZERO)
        .await
        .expect("a reachable keeper still retains the committed record");
    assert_eq!(
        (page.floor, page.head, page.records),
        (Lsn(1), Lsn(1), vec![(Lsn(1), record("retained"))])
    );
    assert_eq!(
        network.calls(Kind::Check),
        checks,
        "read performed a quorum check"
    );

    network.down(second, true);
    assert_eq!(
        reader
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .head,
        Lsn(1),
    );
    assert_eq!(reader.head(*STREAM).await, Err(JournalError::Unavailable));
}

#[tokio::test(start_paused = true)]
async fn stale_routes_can_read_committed_records_after_a_reconfiguration_trim() {
    let (network, old_writer) = started().await;
    old_writer
        .append(*STREAM, E1, Lsn(1), vec![record("discard")])
        .await
        .unwrap();
    let [first, second, retired, learner] = KEEPERS;
    old_writer.reconfigure(*STREAM, 2, learner).await.unwrap();

    let new_writer = writer(&network, 3);
    assert_eq!(new_writer.seal(*STREAM, E3).await, Ok(Lsn(1)));
    network
        .until(|| network.view(learner, *STREAM).unwrap().synced == Some(E3))
        .await;
    network.down(second, true);
    new_writer.trim(*STREAM, E3, Lsn(1)).await.unwrap();
    network.down(first, true);
    network.down(second, false);
    assert_eq!(network.view(second, *STREAM).unwrap().floor, Lsn(1));
    assert_eq!(network.view(retired, *STREAM).unwrap().floor, Lsn(1));

    assert_eq!(
        writer(&network, 4)
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("discard"))],
    );
    let reader = writer(&network, 5);
    assert_eq!(
        reader
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("discard"))],
    );
    network.down(second, true);
    assert_eq!(
        reader.read(*STREAM, Lsn(1), 1, Duration::ZERO).await,
        Err(JournalError::Trimmed { floor: Lsn(2) }),
    );
}

#[tokio::test(start_paused = true)]
async fn an_append_reply_waits_for_quorum_commit_visibility() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    let gate = Gate::new();
    network.fault(KEEPERS[1], Kind::Publish, Fault::HoldReply(gate.clone()));
    let append = writer.append(*STREAM, E1, Lsn(1), vec![record("published")]);
    tokio::pin!(append);
    assert!(poll!(&mut append).is_pending());
    gate.reached().await;
    assert!(
        poll!(&mut append).is_pending(),
        "append reply requires quorum head visibility"
    );
    gate.release();
    assert_eq!(append.await, Ok(Lsn(1)));
}

#[tokio::test(start_paused = true)]
async fn fresh_head_requires_publication_after_quorum_acceptance_and_writer_loss() {
    for publication_delivered in [false, true] {
        let (network, old) = started().await;
        let [first, second, absent] = KEEPERS[..3].try_into().unwrap();
        network.down(absent, true);
        let delayed: Vec<_> = [first, second]
            .into_iter()
            .map(|keeper| {
                let gate = Gate::new();
                let fault = if publication_delivered {
                    Fault::LoseReply
                } else {
                    Fault::DelayRequest(gate.clone())
                };
                network.fault(keeper, Kind::Publish, fault);
                gate
            })
            .collect();

        assert_eq!(
            old.append(*STREAM, E1, Lsn(1), vec![record("accepted")])
                .await,
            Err(JournalError::Unavailable)
        );
        drop(old);
        let published = Lsn(u64::from(publication_delivered));
        for keeper in [first, second] {
            let view = network.view(keeper, *STREAM).unwrap();
            assert_eq!((view.tail, view.head), (Lsn(1), published));
        }

        let observer = writer(&network, 2);
        assert_eq!(observer.published_head(*STREAM).await, Ok(published));
        assert_eq!(observer.published_prefix(*STREAM).await.unwrap().through, published);
        if publication_delivered {
            assert_eq!(observer.head(*STREAM).await, Ok(Lsn(1)));
        } else {
            assert_eq!(observer.head(*STREAM).await, Err(JournalError::Unavailable));
            let page = observer
                .read(*STREAM, Lsn(1), 1, Duration::ZERO)
                .await
                .unwrap();
            assert!(page.records.is_empty());
        }

        let successor = writer(&network, 3);
        assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
        for gate in delayed {
            gate.release();
        }
        assert_eq!(observer.head(*STREAM).await, Ok(Lsn(1)));
        assert_eq!(observer.published_head(*STREAM).await, Ok(Lsn(1)));
        let page = observer
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(page.records, [(Lsn(1), record("accepted"))]);
    }
}

#[tokio::test]
async fn recover_split_publication_over_tls() {
    check_split_publication(true, false).await;
}

#[tokio::test]
async fn recover_split_publication_after_restarting_the_lagging_keeper() {
    check_split_publication(false, false).await;
}

#[tokio::test]
async fn recover_split_publication_when_the_new_quorum_lacks_a_copy() {
    check_split_publication(true, true).await;
}

async fn check_split_publication(tls: bool, missing_bytes: bool) {
    use crate::stream::{testing::{Cluster, Options}, wire::{Reply, Request}};
    use journal_history::History;

    const OLD: &str = "urn:logkeeper:client:old";
    const CANDIDATE: &str = "urn:logkeeper:client:candidate";
    let options = Options::new([OLD, CANDIDATE]);
    let mut cluster = if tls { Cluster::start(options).await } else { Cluster::in_memory(options).await }
        .unwrap();
    let old = cluster.journal(OLD).unwrap();
    let candidate = cluster.journal(CANDIDATE).unwrap();
    let transport = cluster.transport(CANDIDATE).unwrap();
    let stream = old.create(cluster.genesis(71)).await.unwrap();
    let [publisher, lagging, absent] = cluster.keepers()[..3].try_into().unwrap();
    assert_eq!(old.seal(stream, E1).await, Ok(Lsn(0)));
    let check = Request::Check { stream, epoch: Epoch(0) };
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let ready = futures::future::join_all([publisher, lagging, absent].map(|keeper| {
                transport.call(keeper, check.clone())
            })).await;
            if ready.iter().all(|result| matches!(result, Ok(Reply::Checked(view)) if view.synced == Some(E1))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    cluster.stop(absent).await.unwrap();
    cluster.hold_publication(OLD, lagging, stream, Lsn(0));
    let entry = record("chosen");
    assert_eq!(old.append(stream, E1, Lsn(1), vec![entry.clone()]).await, Err(JournalError::Unavailable));
    let Ok(Reply::Checked(a)) = transport.call(publisher, check.clone()).await else { panic!("publisher view") };
    let Ok(Reply::Checked(b)) = transport.call(lagging, check.clone()).await else { panic!("lagging view") };
    assert_eq!((a.tail, a.head, b.tail, b.head), (Lsn(1), Lsn(1), Lsn(1), Lsn(0)));
    assert_eq!(candidate.published_prefix(stream).await.err(), Some(JournalError::Unavailable));
    let old = if missing_bytes {
        drop(old);
        None
    } else {
        Some(old)
    };
    let lagging = if missing_bytes {
        cluster.stop(lagging).await.unwrap();
        cluster.restart(absent).await.unwrap();
        assert_eq!(cluster.keeper_frontiers(absent, stream).await.unwrap(), (Lsn(0), Lsn(0)));
        absent
    } else {
        if !tls {
            cluster.stop(lagging).await.unwrap();
            cluster.restart(lagging).await.unwrap();
        }
        lagging
    };

    let Ok(Reply::HeadShare(published)) = transport.call(publisher, Request::HeadShare { stream }).await else {
        panic!("publisher has its share")
    };
    let proposal = a.promised.as_ref().unwrap().2;
    let stale = Request::FinishPublication {
        stream,
        epoch: E1,
        proposal: proposal ^ 1,
        published: published.clone(),
        records: Vec::new(),
    };
    assert!(matches!(transport.call(lagging, stale).await, Ok(Reply::Refused(_))));
    if missing_bytes {
        let wrong = Request::FinishPublication {
            stream,
            epoch: E1,
            proposal,
            published,
            records: vec![record("different bytes")],
        };
        assert!(matches!(transport.call(lagging, wrong).await, Ok(Reply::Refused(_))));
        assert_eq!(cluster.keeper_frontiers(lagging, stream).await.unwrap(), (Lsn(0), Lsn(0)));
    }
    if tls && !missing_bytes {
        let Ok(Reply::HeadShare(published)) = transport.call(publisher, Request::HeadShare { stream }).await else {
            panic!("publisher has its share")
        };
        cluster.stop(publisher).await.unwrap();
        let detached_share = Request::FinishPublication {
            stream,
            epoch: E1,
            proposal,
            published,
            records: Vec::new(),
        };
        assert_eq!(
            transport.call(lagging, detached_share).await.unwrap(),
            Reply::Refused(crate::stream::wire::Refusal::Unauthorized),
        );
        assert_eq!(cluster.keeper_frontiers(lagging, stream).await.unwrap(), (Lsn(1), Lsn(0)));
        cluster.restart(publisher).await.unwrap();
    }
    assert_eq!(candidate.recover_published_prefix(stream).await.unwrap().through, Lsn(1));
    let fresh = cluster.transport(CANDIDATE).unwrap();
    let result = fresh.call(lagging, check).await;
    let Ok(Reply::Checked(b)) = result else { panic!("repaired view: {result:?}") };
    assert_eq!((b.head, b.promised), (Lsn(1), a.promised));
    assert_eq!(candidate.head(stream).await, Ok(Lsn(1)));
    assert_eq!(candidate.read(stream, Lsn(1), 1, Duration::ZERO).await.unwrap().records, [(Lsn(1), entry.clone())]);
    assert!(candidate.cut(stream, Lsn(1)).await.is_ok());

    if let Some(old) = old {
        cluster.heal();
        assert_eq!(old.append(stream, E1, Lsn(1), vec![entry]).await, Ok(Lsn(1)));
        assert_eq!(old.append(stream, E1, Lsn(2), vec![record("continued")]).await, Ok(Lsn(2)));
    }
    cluster.stop(publisher).await.unwrap();
    assert_eq!(candidate.recover_published_prefix(stream).await.err(), Some(JournalError::Unavailable));
}

#[tokio::test(start_paused = true)]
async fn head_and_trim_wait_for_a_sampled_append_to_be_visible() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    let gate = Gate::new();
    network.fault(KEEPERS[1], Kind::Publish, Fault::HoldReply(gate.clone()));
    let append = writer.append(*STREAM, E1, Lsn(1), vec![record("visible")]);
    tokio::pin!(append);
    assert!(poll!(&mut append).is_pending());
    gate.reached().await;

    let head = writer.head(*STREAM);
    let trim = writer.trim(*STREAM, E1, Lsn(1));
    tokio::pin!(head, trim);
    let quiet = Duration::from_millis(25);
    assert!(
        tokio::time::timeout(quiet, &mut head).await.is_err(),
        "head must wait for quorum head visibility"
    );
    assert!(
        tokio::time::timeout(quiet, &mut trim).await.is_err(),
        "trim must wait for quorum head visibility"
    );
    gate.release();
    assert_eq!(head.await, Ok(Lsn(1)));
    assert_eq!(trim.await, Ok(()));
    assert_eq!(append.await, Ok(Lsn(1)));
}

#[tokio::test(start_paused = true)]
async fn same_epoch_seal_resumes_after_lost_publication_replies() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    for &keeper in &KEEPERS[..2] {
        network.fault(keeper, Kind::Publish, Fault::LoseReply);
    }
    let (first, second) = tokio::join!(
        writer.append(*STREAM, E1, Lsn(1), vec![record("first")]),
        writer.append(*STREAM, E1, Lsn(2), vec![record("second")]),
    );
    assert_eq!(first, Err(JournalError::Unavailable));
    assert_eq!(second, Err(JournalError::Unavailable));

    let observer = self::writer(&network, 2);
    assert_eq!(observer.head(*STREAM).await, Ok(Lsn(2)));
    assert_eq!(writer.seal(*STREAM, E1).await, Ok(Lsn(2)));
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(3), vec![record("third")])
            .await,
        Ok(Lsn(3))
    );
    assert_eq!(
        observer
            .read(*STREAM, Lsn(1), 3, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [
            (Lsn(1), record("first")),
            (Lsn(2), record("second")),
            (Lsn(3), record("third"))
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_fenced_publication_leaves_a_chosen_append_outcome_unknown() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    let gates = [Gate::new(), Gate::new()];
    for (&keeper, gate) in KEEPERS.iter().zip(&gates) {
        network.fault(keeper, Kind::Append, Fault::HoldReply(gate.clone()));
    }
    let append = writer.append(*STREAM, E1, Lsn(1), vec![record("chosen before fence")]);
    tokio::pin!(append);
    assert!(poll!(&mut append).is_pending());
    for gate in &gates {
        gate.reached().await;
    }
    let successor = self::writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    for gate in &gates {
        gate.release();
    }
    assert_eq!(
        append.await,
        Err(JournalError::Unavailable),
        "a publication fence does not rule out the already chosen append"
    );
    assert_eq!(
        successor
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("chosen before fence"))]
    );
}

/// Let the writer's lane tasks process the replies that are ready.
async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_append_fenced_on_retry_after_a_lost_reply_is_unavailable() {
    let (network, writer) = started().await;
    let [first, second, third] = KEEPERS[..3].try_into().unwrap();
    let gates = [Gate::new(), Gate::new()];
    network.fault(first, Kind::Append, Fault::LoseReply);
    network.fault(second, Kind::Append, Fault::HoldRequest(gates[0].clone()));
    network.fault(third, Kind::Append, Fault::HoldRequest(gates[1].clone()));
    let append = writer.append(*STREAM, E1, Lsn(1), vec![record("lost reply")]);
    tokio::pin!(append);
    assert!(poll!(&mut append).is_pending());
    for gate in &gates {
        gate.reached().await;
    }
    // The first keeper accepted the record, but its reply was lost.
    assert_eq!(network.view(first, *STREAM).unwrap().tail, Lsn(1));
    // The successor's quorum is the first two keepers, so it adopts that copy.
    network.fault(third, Kind::Seal, Fault::LoseReply);
    let successor = self::writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    // The retry reaches the first keeper after the successor's promise: fenced.
    let retry = writer.append(*STREAM, E1, Lsn(1), vec![record("lost reply")]);
    tokio::pin!(retry);
    assert!(poll!(&mut retry).is_pending());
    settle().await;
    for gate in &gates {
        gate.release();
    }
    assert_eq!(
        append.await,
        Err(JournalError::Unavailable),
        "a fence after a lost reply does not rule out the earlier acceptance"
    );
    assert_eq!(retry.await, Err(JournalError::Unavailable));
    assert_eq!(
        successor
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("lost reply"))]
    );
}

#[tokio::test(start_paused = true)]
async fn a_fence_learned_before_a_newer_seal_reports_the_newer_epoch() {
    let (network, writer) = started().await;
    for &keeper in &KEEPERS[..3] {
        network.down(keeper, true);
    }
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("uncertain")])
            .await,
        Err(JournalError::Unavailable)
    );
    for &keeper in &KEEPERS[..3] {
        network.down(keeper, false);
    }
    assert_eq!(self::writer(&network, 2).seal(*STREAM, E2).await, Ok(Lsn(0)));
    // The retry's lanes learn the fence at epoch 2.
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("uncertain")])
            .await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("stale")])
            .await,
        Err(JournalError::Fenced { current: E2 })
    );
    assert_eq!(self::writer(&network, 3).seal(*STREAM, E3).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("stale")])
            .await,
        Err(JournalError::Fenced { current: E3 })
    );
    // Without a quorum to ask, a fence learned earlier is no evidence of the newest seal.
    network.down(KEEPERS[0], true);
    network.down(KEEPERS[1], true);
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("stale")])
            .await,
        Err(JournalError::Unavailable)
    );
}

#[tokio::test(start_paused = true)]
async fn a_seal_behind_this_writers_newer_epoch_reports_a_newer_seal_elsewhere() {
    let (network, writer) = started().await;
    assert_eq!(writer.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(
        writer.seal(*STREAM, E1).await,
        Err(JournalError::Fenced { current: E2 })
    );
    assert_eq!(self::writer(&network, 2).seal(*STREAM, E3).await, Ok(Lsn(0)));
    assert_eq!(
        writer.seal(*STREAM, E1).await,
        Err(JournalError::Fenced { current: E3 })
    );
    network.down(KEEPERS[0], true);
    network.down(KEEPERS[1], true);
    assert_eq!(writer.seal(*STREAM, E1).await, Err(JournalError::Unavailable));
}

#[tokio::test(start_paused = true)]
async fn a_quorum_fence_waits_for_a_lane_still_sending_the_record() {
    let (network, writer) = started().await;
    let [first, second, third] = KEEPERS[..3].try_into().unwrap();
    let reply = Gate::new();
    let requests = [Gate::new(), Gate::new()];
    network.fault(first, Kind::Append, Fault::HoldReply(reply.clone()));
    network.fault(
        second,
        Kind::Append,
        Fault::HoldRequest(requests[0].clone()),
    );
    network.fault(third, Kind::Append, Fault::HoldRequest(requests[1].clone()));
    let append = writer.append(*STREAM, E1, Lsn(1), vec![record("in flight")]);
    tokio::pin!(append);
    assert!(poll!(&mut append).is_pending());
    reply.reached().await;
    for gate in &requests {
        gate.reached().await;
    }
    network.fault(third, Kind::Seal, Fault::LoseReply);
    let successor = self::writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    for gate in &requests {
        gate.release();
    }
    settle().await;
    assert!(
        poll!(&mut append).is_pending(),
        "two fences decided the outcome while the accepting keeper's reply was in flight"
    );
    reply.release();
    assert_eq!(append.await, Err(JournalError::Unavailable));
    assert_eq!(
        successor
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("in flight"))]
    );
}

#[tokio::test(start_paused = true)]
async fn a_reseal_by_the_same_writer_reports_adopted_appends_as_committed() {
    let (network, writer) = started().await;
    let [first, second, third] = KEEPERS[..3].try_into().unwrap();
    let reply = Gate::new();
    let requests = [Gate::new(), Gate::new()];
    network.fault(first, Kind::Append, Fault::HoldReply(reply.clone()));
    network.fault(
        second,
        Kind::Append,
        Fault::HoldRequest(requests[0].clone()),
    );
    network.fault(third, Kind::Append, Fault::HoldRequest(requests[1].clone()));
    let adopted = writer.append(*STREAM, E1, Lsn(1), vec![record("adopted")]);
    tokio::pin!(adopted);
    assert!(poll!(&mut adopted).is_pending());
    reply.reached().await;
    for gate in &requests {
        gate.reached().await;
    }
    // Every lane is busy with the first record, so no keeper receives the second.
    let unsent = writer.append(*STREAM, E1, Lsn(2), vec![record("never sent")]);
    tokio::pin!(unsent);
    assert!(poll!(&mut unsent).is_pending());
    // The reseal's quorum is the first two keepers, so it adopts the first record.
    network.fault(third, Kind::Seal, Fault::LoseReply);
    assert_eq!(writer.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert_eq!(
        adopted.await,
        Ok(Lsn(1)),
        "a reseal reported an append it adopted and published as fenced"
    );
    assert_eq!(unsent.await, Err(JournalError::Fenced { current: E2 }));
    assert_eq!(
        writer
            .read(*STREAM, Lsn(1), 2, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("adopted"))]
    );
    reply.release();
    for gate in &requests {
        gate.release();
    }
    assert_eq!(
        writer
            .append(*STREAM, E2, Lsn(2), vec![record("next")])
            .await,
        Ok(Lsn(2))
    );
}

#[tokio::test(start_paused = true)]
async fn create_places_a_stream_on_its_genesis_ensemble_and_delete_is_terminal() {
    let network = Arc::new(Network::default());
    let order = [KEEPERS[3], KEEPERS[1], KEEPERS[2], KEEPERS[0]];
    let writer = Writer::new(network.client(1), order, keeper::ANCHOR.clone()).unwrap();
    let placed = genesis(42, [order[0], order[1], order[2]]);
    let stream = placed.stream_id();
    assert_eq!(writer.create(placed.clone()).await, Ok(stream));
    assert_eq!(writer.create(placed).await, Ok(stream));
    network
        .until(|| {
            order[..3]
                .iter()
                .all(|&id| network.view(id, stream).is_some())
        })
        .await;
    assert!(network.view(KEEPERS[0], stream).is_none());

    let explicit = genesis(43, [KEEPERS[0], KEEPERS[2], KEEPERS[3]]);
    let stream = writer.create(explicit.clone()).await.unwrap();
    assert_ne!(stream, *STREAM);
    writer.seal(stream, E1).await.unwrap();
    writer.delete(stream).await.unwrap();
    assert_eq!(writer.create(explicit).await, Err(JournalError::Deleted));
    assert_eq!(writer.head(stream).await, Err(JournalError::Deleted));
    assert!(Writer::new(network.client(2), [KEEPERS[0]; 3], keeper::ANCHOR.clone()).is_err());
}

#[tokio::test(start_paused = true)]
async fn limits_refuse_without_consuming_a_position_and_trim_frees_capacity() {
    let (network, writer) = started().await;
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![Bytes::from(vec![0; 65])])
            .await,
        Err(JournalError::TooLarge { max: 64 })
    );
    network
        .until(|| network.calls(Kind::Append).len() >= 3)
        .await;
    for i in 1..=3 {
        assert_eq!(
            writer
                .append(*STREAM, E1, Lsn(i), vec![Bytes::from(vec![i as u8; 64])])
                .await,
            Ok(Lsn(i))
        );
    }
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(4), vec![record("x")]).await,
        Err(JournalError::Full { floor: Lsn(1) })
    );
    writer.trim(*STREAM, E1, Lsn(1)).await.unwrap();
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(4), vec![record("x")]).await,
        Ok(Lsn(4))
    );
}

#[tokio::test(start_paused = true)]
async fn capacity_refusals_do_not_release_a_timed_out_append() {
    let (network, writer) = started().await;
    for i in 1..=3 {
        writer
            .append(*STREAM, E1, Lsn(i), vec![Bytes::from(vec![i as u8; 64])])
            .await
            .unwrap();
    }
    network
        .until(|| {
            KEEPERS[..3].iter().all(|&keeper| {
                network
                    .view(keeper, *STREAM)
                    .is_some_and(|view| view.head == Lsn(3))
            })
        })
        .await;

    let delayed = Gate::new();
    network.fault(
        KEEPERS[0],
        Kind::Append,
        Fault::DelayRequest(delayed.clone()),
    );
    let append = |payload| writer.append(*STREAM, E1, Lsn(4), vec![record(payload)]);
    assert_eq!(append("original").await, Err(JournalError::Unavailable));
    delayed.reached().await;
    assert_eq!(
        append("original").await,
        Err(JournalError::Unavailable),
        "capacity refusals released a position with an unanswered append"
    );

    writer.trim(*STREAM, E1, Lsn(1)).await.unwrap();
    assert_eq!(
        append("different").await,
        Err(JournalError::Unavailable),
        "capacity refusals released a position with an unanswered append"
    );
    delayed.release();
    assert_eq!(append("original").await, Ok(Lsn(4)));
    assert_eq!(
        append("different").await,
        Err(JournalError::Conflict { head: Lsn(4) })
    );
}

#[tokio::test(start_paused = true)]
async fn seal_policy_refuses_before_sending_a_seal() {
    struct Deny;
    impl SealPolicy for Deny {
        fn authorize(&self, _: StreamId, _: Epoch, _: &Identity) -> journal_contract::Result<()> {
            Err(JournalError::Unavailable)
        }
    }
    let network = Arc::new(Network::default());
    let writer = writer(&network, 1).with_seal_policy(Arc::new(Deny));
    assert_eq!(
        writer.seal(*STREAM, E1).await,
        Err(JournalError::Unavailable)
    );
    assert!(network.calls(Kind::Seal).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_writer_head_reuses_only_append_requests_opened_inside_its_round() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    let stream = writer.stream(*STREAM).await.unwrap();
    let active = stream.active.lock().clone();
    let checking = super::head::check(&writer.io, &stream, active.clone());
    tokio::pin!(checking);
    assert!(poll!(&mut checking).is_pending());

    let gates = [Gate::new(), Gate::new()];
    for (&keeper, gate) in KEEPERS.iter().zip(&gates) {
        network.fault(keeper, Kind::Append, Fault::HoldReply(gate.clone()));
    }
    let appending = writer.append(*STREAM, E1, Lsn(1), vec![record("fresh")]);
    tokio::pin!(appending);
    assert!(poll!(&mut appending).is_pending());
    for gate in &gates {
        gate.reached().await;
    }

    // These requests were dispatched after the first round opened.
    assert!(poll!(&mut checking).is_pending());
    assert!(
        network
            .calls(Kind::Check)
            .iter()
            .all(|id| *id == KEEPERS[2])
    );

    // A second round must not reuse the same in-flight requests.
    let later = super::head::check(&writer.io, &stream, active);
    tokio::pin!(later);
    assert!(poll!(&mut later).is_pending());
    assert!(poll!(&mut later).is_pending());
    assert!(
        KEEPERS[..2]
            .iter()
            .all(|id| network.calls(Kind::Check).contains(id))
    );
    for gate in &gates {
        gate.release();
    }
    assert_eq!(appending.await, Ok(Lsn(1)));
    assert_eq!(checking.await, Ok(Lsn(1)));
    assert_eq!(later.await, Ok(Lsn(1)));
}

#[tokio::test(start_paused = true)]
async fn lagging_keeper_can_rejoin_after_a_committed_trim() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), vec![record("retired")])
            .await,
        Ok(Lsn(1))
    );
    writer.trim(*STREAM, E1, Lsn(1)).await.unwrap();
    network.down(KEEPERS[2], false);
    network.down(KEEPERS[0], true);
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(2), vec![record("retained")])
            .await,
        Ok(Lsn(2))
    );
    let view = network.view(KEEPERS[2], *STREAM).unwrap();
    assert_eq!((view.floor, view.tail), (Lsn(2), Lsn(2)));
}

#[tokio::test(start_paused = true)]
async fn unsynced_keeper_installs_the_seed_before_advancing_past_it() {
    let (network, _) = started().await;
    let [first, second, lagging] = KEEPERS[..3].try_into().unwrap();
    network.down(lagging, true);
    let next = writer(&network, 2);
    assert_eq!(next.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert_eq!(
        next.append(*STREAM, E2, Lsn(1), vec![record("trimmed")])
            .await,
        Ok(Lsn(1))
    );
    next.trim(*STREAM, E2, Lsn(1)).await.unwrap();
    assert_eq!(network.view(lagging, *STREAM).unwrap().synced, Some(E1));

    network.down(lagging, false);
    network.down(first, true);
    assert_eq!(
        next.append(*STREAM, E2, Lsn(2), vec![record("retained")])
            .await,
        Ok(Lsn(2)),
        "lagging keeper must join after the floor passes the seed"
    );
    for keeper in [second, lagging] {
        let view = network.view(keeper, *STREAM).unwrap();
        assert_eq!(
            (view.synced, view.floor, view.head),
            (Some(E2), Lsn(2), Lsn(2))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn seal_requires_two_complete_sync_replies() {
    let (network, _) = started().await;
    let next = writer(&network, 2);
    network.down(KEEPERS[2], true);
    network.fault(KEEPERS[1], Kind::Sync, Fault::LoseReply);
    assert_eq!(next.seal(*STREAM, E2).await, Err(JournalError::Unavailable));
    assert_eq!(next.seal(*STREAM, E2).await, Ok(Lsn(0)));
}

#[tokio::test(start_paused = true)]
async fn journal_contract_conformance() {
    use journal_contract::conformance::{LIMITS, run_with_clock};

    let network = Arc::new(Network::new(
        3,
        LIMITS.max_record_bytes.try_into().unwrap(),
        LIMITS.stream_quota_bytes,
    ));
    let start = tokio::time::Instant::now();
    run_with_clock(
        |identity| {
            Arc::new(
                Writer::new(
                    network.connect(identity),
                    KEEPERS[..3].iter().copied(),
                    keeper::ANCHOR.clone(),
                )
                .unwrap(),
            )
        },
        |nonce| genesis(nonce, [KEEPERS[0], KEEPERS[1], KEEPERS[2]]),
        || start.elapsed(),
        tokio::time::sleep,
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn read_assembles_a_page_across_keeper_frames() {
    let size = 32 * 1024 * 1024;
    let network = Arc::new(Network::new(3, size, 2 * u64::from(size)));
    let writer = Writer::new(
        network.client(1),
        KEEPERS[..3].iter().copied(),
        keeper::ANCHOR.clone(),
    )
    .unwrap();
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    writer.seal(*STREAM, E1).await.unwrap();
    let payload = Bytes::from(vec![7; size as usize]);
    for lsn in [Lsn(1), Lsn(2)] {
        writer
            .append(*STREAM, E1, lsn, vec![payload.clone()])
            .await
            .unwrap();
    }
    let page = writer
        .read(*STREAM, Lsn(1), 2, Duration::ZERO)
        .await
        .expect("complete page across keeper frames");
    assert_eq!(page.head, Lsn(2));
    assert_eq!(page.records, [(Lsn(1), payload.clone()), (Lsn(2), payload)]);
}

#[tokio::test(start_paused = true)]
async fn a_lost_read_chunk_discards_the_partial_page_before_fallback() {
    let size = 32 * 1024 * 1024;
    let network = Arc::new(Network::new(3, size, 3 * u64::from(size)));
    let writer = writer(&network, 1);
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    writer.seal(*STREAM, E1).await.unwrap();
    let payload = Bytes::from(vec![7; size as usize]);
    for lsn in [Lsn(1), Lsn(2)] {
        writer
            .append(*STREAM, E1, lsn, vec![payload.clone()])
            .await
            .unwrap();
    }
    network
        .until(|| {
            KEEPERS[..3].iter().all(|&keeper| {
                network
                    .view(keeper, *STREAM)
                    .is_some_and(|view| view.head == Lsn(2))
            })
        })
        .await;

    let first = KEEPERS[0];
    let gate = Gate::new();
    network.fault(first, Kind::Read, Fault::HoldReply(gate.clone()));
    let read = writer.read(*STREAM, Lsn(1), 3, Duration::ZERO);
    tokio::pin!(read);
    tokio::select! {
        _ = gate.reached() => {}
        _ = &mut read => panic!("the first chunk must be held"),
    }
    network.fault(first, Kind::Read, Fault::LoseReply);
    writer
        .append(*STREAM, E1, Lsn(3), vec![record("last")])
        .await
        .unwrap();
    network
        .until(|| {
            KEEPERS[..3].iter().all(|&keeper| {
                network
                    .view(keeper, *STREAM)
                    .is_some_and(|view| view.head == Lsn(3))
            })
        })
        .await;
    gate.release();

    let page = read.await.unwrap();
    assert_eq!(page.head, Lsn(3), "fallback must use its own first reply");
    assert_eq!(
        page.records,
        [
            (Lsn(1), payload.clone()),
            (Lsn(2), payload),
            (Lsn(3), record("last"))
        ]
    );
    let calls = network.calls(Kind::Read);
    assert_eq!(&calls[..3], &[first, first, KEEPERS[1]]);
}

#[tokio::test(start_paused = true)]
async fn a_delayed_poll_reply_cannot_extend_the_read_wait() {
    let (network, writer) = started().await;
    let first = KEEPERS[0];
    network.fault(first, Kind::Poll, Fault::HoldReply(Gate::new()));
    let start = tokio::time::Instant::now();
    let page = writer.read(*STREAM, Lsn(1), 1, WAIT).await.unwrap();
    assert!(
        start.elapsed() <= WAIT,
        "the first poll exhausted the wait budget"
    );
    assert_eq!(page.head, Lsn(0));
    assert!(page.records.is_empty());
    assert_eq!(network.calls(Kind::Poll), [first]);
    assert_eq!(network.calls(Kind::Read), KEEPERS[..3]);
}

/// Seal a fresh stream with a writer whose lanes send at most `records` per append.
async fn started_with_append_records(records: usize) -> (Arc<Network>, Writer) {
    let network = Arc::new(Network::default());
    let writer = writer(&network, 1).with_append_records(records);
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    assert_eq!(writer.seal(*STREAM, E1).await, Ok(Lsn(0)));
    (network, writer)
}

async fn data_appends_for_a_batch(records: usize) -> usize {
    const BATCH: u64 = 32;
    let (network, writer) = started_with_append_records(records).await;
    let before = network.calls(Kind::Append).len();
    let acks =
        join_all((1..=BATCH).map(|at| writer.append(*STREAM, E1, Lsn(at), vec![record("batch")])))
            .await;
    assert_eq!(acks, (1..=BATCH).map(|at| Ok(Lsn(at))).collect::<Vec<_>>());
    network.calls(Kind::Append).len() - before
}

#[tokio::test(start_paused = true)]
async fn concurrent_appends_to_one_stream_share_one_keeper_append_per_lane() {
    let shared = data_appends_for_a_batch(super::append::APPEND_RECORDS).await;
    assert!(
        shared <= 2 * KEEPERS[..3].len(),
        "32 concurrent appends used {shared} data appends"
    );
    // Negative control: one record per keeper append costs one round per record.
    let single = data_appends_for_a_batch(1).await;
    assert!(
        single >= 32 * 2,
        "the unbatched control used only {single} data appends"
    );
}

/// The observer's first round samples tail 1 while keeper 2's view is held. Before
/// the next round, keepers 0 and 1 publish head 1 and accept record 2, so a new
/// tail is always ahead of every published head, as under continuous writes.
async fn observer_head_while_tails_lead(
    index: super::head::Index,
) -> journal_contract::Result<Lsn> {
    use crate::stream::wire::{Reply, Request, Transport};

    let (network, _writer) = started().await;
    let raw = network.client(1);
    let append = |at: u64, head: u64| Request::Append {
        stream: *STREAM,
        epoch: E1,
        at: Lsn(at),
        entries: records_entries(vec![record("lead")]),
        head: Lsn(head),
        // The seal committed its `Seal` link, link 1.
        chain_head: LinkIndex(1),
        certified: None,
    };
    for keeper in &KEEPERS[..2] {
        assert_eq!(
            raw.call(*keeper, append(1, 0)).await,
            Ok(Reply::Appended {
                tail: Lsn(1),
                chain_tail: LinkIndex(1),
                shares: Vec::new(),
                admission: None
            })
        );
    }
    let gate = Gate::new();
    network.fault(KEEPERS[2], Kind::Check, Fault::HoldReply(gate.clone()));
    let observer = writer(&network, 9);
    let stream = observer.stream(*STREAM).await.unwrap();
    let head = super::head::observe(&observer.io, &stream, index);
    tokio::pin!(head);
    tokio::select! {
        _ = &mut head => panic!("observer finished before its first round completed"),
        _ = gate.reached() => {}
    }
    for keeper in &KEEPERS[..2] {
        assert_eq!(
            raw.call(*keeper, append(2, 1)).await,
            Ok(Reply::Appended {
                tail: Lsn(2),
                chain_tail: LinkIndex(1),
                shares: Vec::new(),
                admission: None
            })
        );
    }
    gate.release();
    head.await
}

#[tokio::test(start_paused = true)]
async fn observer_head_pins_its_read_index_while_appends_continue() {
    assert_eq!(
        observer_head_while_tails_lead(super::head::Index::Pinned).await,
        Ok(Lsn(1))
    );
    // Negative control: resampling the tail each round chases the newest append.
    assert_eq!(
        observer_head_while_tails_lead(super::head::Index::Resampled).await,
        Err(JournalError::Unavailable)
    );
}

#[tokio::test(start_paused = true)]
async fn a_lane_retry_after_a_lost_batched_reply_resumes_from_the_keeper_tail() {
    use crate::stream::wire::{Refusal, Reply, Request, Transport};

    let (network, writer) = started().await;
    let [lost, down, survivor] = KEEPERS[..3].try_into().unwrap();
    network.fault(lost, Kind::Append, Fault::LoseReply);
    let first =
        join_all((1..=4).map(|at| writer.append(*STREAM, E1, Lsn(at), vec![record("one")]))).await;
    assert_eq!(first, (1..=4).map(|at| Ok(Lsn(at))).collect::<Vec<_>>());
    network
        .until(|| network.view(lost, *STREAM).unwrap().tail == Lsn(4))
        .await;

    // Negative control: the keeper verifies the overlap of a retry with its
    // tail. It appends the rest of an identical batch (section 6.1), so a lane
    // that resent 1..=8 with different records would be refused.
    let raw = network.client(1);
    let retry = |value: &'static str, records: usize| Request::Append {
        stream: *STREAM,
        epoch: E1,
        at: Lsn(1),
        entries: records_entries(vec![record(value); records]),
        head: Lsn(0),
        // The seal committed its `Seal` link, link 1.
        chain_head: LinkIndex(1),
        certified: None,
    };
    assert!(matches!(
        raw.call(lost, retry("two", 8)).await,
        Ok(Reply::Refused(Refusal::Conflict { .. }))
    ));
    assert_eq!(
        raw.call(lost, retry("one", 1)).await,
        Ok(Reply::Appended {
            tail: Lsn(4),
            chain_tail: LinkIndex(1),
            shares: Vec::new(),
            admission: None
        })
    );

    // The lost keeper is now needed for a quorum. Its lane must not resend 1..=8.
    network.down(down, true);
    let second =
        join_all((5..=8).map(|at| writer.append(*STREAM, E1, Lsn(at), vec![record("two")]))).await;
    assert_eq!(second, (5..=8).map(|at| Ok(Lsn(at))).collect::<Vec<_>>());
    for keeper in [lost, survivor] {
        assert_eq!(network.view(keeper, *STREAM).unwrap().tail, Lsn(8));
    }
}

#[tokio::test(start_paused = true)]
async fn replay_bookmark_survives_takeover_without_advancing_the_floor() {
    use crate::stream::wire::ReplayBookmark;

    let (network, original) = started().await;
    let [first, _, third] = KEEPERS[..3].try_into().unwrap();
    network.down(third, true);
    original
        .append(
            *STREAM,
            E1,
            Lsn(1),
            vec![
                record("held"),
                record("prefix"),
                record("checkpoint"),
                record("suffix"),
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        original.mark_replay(*STREAM, E1, Lsn(3), Lsn(5)).await,
        Err(JournalError::Conflict { head: Lsn(4) })
    );
    original
        .mark_replay(*STREAM, E1, Lsn(2), Lsn(3))
        .await
        .unwrap();
    original
        .mark_replay(*STREAM, E1, Lsn(1), Lsn(4))
        .await
        .unwrap();

    network.down(first, true);
    network.down(third, false);
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(4)));
    let mark = ReplayBookmark {
        through: Lsn(2),
        at: Lsn(3),
    };
    assert_eq!(network.view(third, *STREAM).unwrap().replay, Some(mark));
    assert_eq!(
        successor.observed_head(*STREAM).await,
        Ok(ObservedHead {
            through: Lsn(4),
            first_retained: Lsn(1),
            bookmark: None,
            replay: Some(mark),
            retained_bytes: Some(26)
        })
    );
    assert_eq!(
        successor
            .read(*STREAM, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("held"))]
    );

    successor
        .trim_with_bookmark(*STREAM, E2, Lsn(3), Lsn(4))
        .await
        .unwrap();
    assert_eq!(
        successor.observed_head(*STREAM).await,
        Ok(ObservedHead {
            through: Lsn(4),
            first_retained: Lsn(4),
            bookmark: Some(Lsn(4)),
            replay: None,
            retained_bytes: Some(6)
        })
    );
}

#[tokio::test(start_paused = true)]
async fn releasing_a_finished_writer_drops_only_its_exact_local_epoch() {
    let (network, original) = started().await;
    assert_eq!(
        original.append(*STREAM, E1, Lsn(1), vec![record("release")]).await,
        Ok(Lsn(1))
    );
    let stream = original.stream(*STREAM).await.unwrap();
    assert!(!original.release_finished_writer(*STREAM, E2, Lsn(1)).await);
    assert!(!original.release_finished_writer(*STREAM, E1, Lsn(0)).await);
    assert!(stream.active.lock().is_some());
    assert!(original.release_finished_writer(*STREAM, E1, Lsn(1)).await);
    assert!(stream.active.lock().is_none());
    assert!(stream.mutation.lock().await.is_none());
    assert!(!original.release_finished_writer(*STREAM, E1, Lsn(1)).await);

    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert_eq!(
        successor.append(*STREAM, E2, Lsn(2), vec![record("successor")]).await,
        Ok(Lsn(2))
    );
    assert_eq!(successor.head(*STREAM).await, Ok(Lsn(2)));
}
