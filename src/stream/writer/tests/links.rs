//! The writer's links: a seal's `Seal` link and a deletion's `Delete` link.

use journal_contract::{Journal, Lsn};
use journal_history::LinkKind;

use super::{
    E1, E2, STREAM,
    keeper::{KEEPERS, Kind, Network},
    record, started, writer,
};
use crate::stream::wire::{LinkIndex, Reply, Request, Transport};

fn requests(network: &Network) -> [usize; 6] {
    [
        Kind::Seal,
        Kind::Sync,
        Kind::Publish,
        Kind::Append,
        Kind::Recover,
        Kind::Chain,
    ]
    .map(|kind| network.calls(kind).len())
}

#[tokio::test(start_paused = true)]
async fn the_seal_link_commits_in_the_publish_round_with_no_extra_request() {
    let (network, first) = started().await;
    for at in 1..=2 {
        assert_eq!(
            first.append(*STREAM, E1, Lsn(at), vec![record("x")]).await,
            Ok(Lsn(at))
        );
    }
    let successor = writer(&network, 2);
    // Locating the stream is not part of the seal.
    assert_eq!(successor.head(*STREAM).await, Ok(Lsn(2)));
    let before = requests(&network);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(2)));
    let after = requests(&network);
    let spent: Vec<usize> = after.iter().zip(before).map(|(a, b)| a - b).collect();
    // The promise round and each lane's promise of its target, one sync round
    // that installs the link and one publication round that commits it, as
    // before links existed. Nothing fetches the chain, recovers entries or
    // appends the link separately.
    assert!(spent[0] <= 6 && spent[1] <= 3 && spent[2] <= 3, "seal requests {spent:?}");
    assert!(spent[1] >= 2 && spent[2] >= 2, "a quorum synced and published: {spent:?}");
    assert_eq!(spent[3..], [0, 0, 0], "requests beyond the seal's rounds: {spent:?}");
    let committed = KEEPERS[..3]
        .iter()
        .filter(|&&keeper| {
            network
                .view(keeper, *STREAM)
                .is_some_and(|view| view.chain_head == LinkIndex(2))
        })
        .count();
    assert!(committed >= 2, "the publication committed the Seal link");
    let Ok(Reply::Chain { links, .. }) = network
        .client(1)
        .call(
            KEEPERS[0],
            Request::Chain {
                stream: *STREAM,
                from: LinkIndex(0),
            },
        )
        .await
    else {
        panic!("the keeper serves the chain");
    };
    let seal = &links.last().unwrap().link;
    assert_eq!(
        (seal.index, seal.epoch, seal.at),
        (LinkIndex(2), E2, Lsn(2))
    );
    assert!(matches!(seal.kind, LinkKind::Seal { .. }));
    // Records after the link are the new epoch's.
    assert_eq!(
        successor
            .append(*STREAM, E2, Lsn(3), vec![record("y")])
            .await,
        Ok(Lsn(3))
    );
}

#[tokio::test(start_paused = true)]
async fn delete_commits_a_delete_link_at_the_final_head() {
    let (network, writer) = started().await;
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), vec![record("x")]).await,
        Ok(Lsn(1))
    );
    writer.delete(*STREAM).await.unwrap();
    let Ok(Reply::Chain { links, .. }) = network
        .client(1)
        .call(
            KEEPERS[0],
            Request::Chain {
                stream: *STREAM,
                from: LinkIndex(0),
            },
        )
        .await
    else {
        panic!("a tombstone keeps the chain");
    };
    let delete = &links.last().unwrap().link;
    assert_eq!((delete.index, delete.at), (LinkIndex(2), Lsn(1)));
    assert!(matches!(delete.kind, LinkKind::Delete));
    assert_eq!(
        writer.head(*STREAM).await,
        Err(journal_contract::JournalError::Deleted)
    );
}

#[tokio::test]
async fn conditional_close_rejects_an_advanced_floor_or_a_racing_append() {
    use journal_contract::{Epoch, JournalError};

    use crate::stream::testing::{Cluster, Options};

    const SOURCE: &str = "urn:logkeeper:client:source";
    const CLOSER: &str = "urn:logkeeper:client:closer";
    let cluster = Cluster::in_memory(Options::new([SOURCE, CLOSER])).await.unwrap();
    let source = cluster.journal(SOURCE).unwrap();
    let closer = cluster.journal(CLOSER).unwrap();
    let stream = source.create(cluster.genesis(712)).await.unwrap();
    source.seal(stream, E1).await.unwrap();
    source.append(stream, E1, Lsn(1), vec![record("one"), record("two")]).await.unwrap();
    source.trim(stream, E1, Lsn(1)).await.unwrap();
    assert_eq!(closer.close_at(stream, Lsn(2), Lsn(1)).await, Err(JournalError::Conflict { head: Lsn(2) }));
    assert_eq!(source.head(stream).await.unwrap(), Lsn(2));

    let epoch = Epoch(100);
    source.seal(stream, epoch).await.unwrap();
    let (racing, close) = tokio::join!(
        source.append(stream, epoch, Lsn(3), vec![record("racing")]),
        closer.close_at(stream, Lsn(2), Lsn(2)),
    );
    let closed = match close {
        Ok(Lsn(2)) => {
            assert!(racing.is_err());
            Lsn(2)
        }
        Err(JournalError::Conflict { head: Lsn(3) }) => {
            let epoch = Epoch(200);
            assert_eq!(source.seal(stream, epoch).await.unwrap(), Lsn(3));
            source.append(stream, epoch, Lsn(4), vec![record("still writable")]).await.unwrap();
            closer.close_at(stream, Lsn(4), Lsn(2)).await.unwrap()
        }
        other => panic!("unexpected conditional close: {other:?}"),
    };
    let replacement = cluster.journal(CLOSER).unwrap();
    assert_eq!(replacement.close_at(stream, closed, Lsn(2)).await.unwrap(), closed);
    assert_eq!(replacement.close_at(stream, closed, Lsn(1)).await, Err(JournalError::Conflict { head: closed }));
}

#[tokio::test]
async fn a_closed_stream_certifies_one_destination_across_writers() {
    use journal_contract::JournalError;

    use crate::stream::testing::{Cluster, Options};

    const SOURCE: &str = "urn:logkeeper:client:source";
    const CLOSER: &str = "urn:logkeeper:client:closer";
    let cluster = Cluster::in_memory(Options::new([SOURCE, CLOSER])).await.unwrap();
    let source = cluster.journal(SOURCE).unwrap();
    let closer = cluster.journal(CLOSER).unwrap();
    let stream = source.create(cluster.genesis(713)).await.unwrap();
    source.seal(stream, E1).await.unwrap();
    source.append(stream, E1, Lsn(1), vec![record("one")]).await.unwrap();

    let destination = [7; 32];
    let head = closer.close_for(stream, Some((Lsn(1), Lsn(1))), destination).await.unwrap();
    let restarted = cluster.journal(CLOSER).unwrap();
    assert_eq!(restarted.close_for(stream, None, destination).await.unwrap(), head);
    assert_eq!(restarted.close_for(stream, None, [8; 32]).await, Err(JournalError::Conflict { head }));
    assert_eq!(restarted.close_for(stream, Some((head, Lsn(2))), destination).await, Err(JournalError::Conflict { head }));
    let (authority, _) = source.verified_authority(stream).await.unwrap();
    let checkpoint = authority.verify(source.anchor(), stream).unwrap().checkpoint();
    assert_eq!((checkpoint.at, checkpoint.closed_floor, checkpoint.close_destination), (head, Some(Lsn(1)), Some(destination)));
    let mut tampered = authority;
    let close = tampered.links.iter_mut().find(|link| matches!(link.link.kind, LinkKind::Close { .. })).unwrap();
    let LinkKind::Close { destination, .. } = &mut close.link.kind else { unreachable!() };
    *destination = Some([8; 32]);
    assert!(tampered.verify(source.anchor(), stream).is_err());
}

#[tokio::test]
async fn closing_a_managed_stream_ends_the_grant_without_changing_the_final_writer_epoch() {
    use journal_contract::JournalError;
    use journal_history::GrantChange;

    use crate::stream::{
        testing::{Cluster, Options},
        writer::GrantOutcome,
    };

    const SOURCE: &str = "urn:logkeeper:client:source";
    const CLOSER: &str = "urn:logkeeper:client:closer";
    let cluster = Cluster::in_memory(Options::new([SOURCE, CLOSER])).await.unwrap();
    let source = cluster.journal(SOURCE).unwrap();
    let closer = cluster.journal(CLOSER).unwrap();
    let stream = source.create(cluster.genesis(714)).await.unwrap();
    source.seal(stream, E1).await.unwrap();
    let initial = source.stabilize(stream).await.unwrap();
    assert!(matches!(
        source.change_grant(&initial, 1, GrantChange::Renew { expires: 100 }).await,
        Ok(GrantOutcome::Applied(_))
    ));
    source.append(stream, E1, Lsn(1), vec![record("retained")]).await.unwrap();
    let before_close = source.grant_cut(stream).await.unwrap();

    let destination = [7; 32];
    let head = closer.close_for(stream, Some((Lsn(1), Lsn(1))), destination).await.unwrap();
    assert_eq!(head, Lsn(1));
    assert!(source.append(stream, E1, Lsn(2), vec![record("too late")]).await.is_err());
    let restarted = cluster.journal(CLOSER).unwrap();
    assert_eq!(restarted.close_for(stream, None, destination).await, Ok(head));
    assert_eq!(restarted.close_for(stream, None, [8; 32]).await, Err(JournalError::Conflict { head }));
    let (_, committed) = restarted.read_historical_record(before_close.proof(), Lsn(1)).await.unwrap();
    assert_eq!(committed.writer_epoch, E1);

    let (authority, _) = restarted.verified_authority(stream).await.unwrap();
    let checkpoint = authority.verify(source.anchor(), stream).unwrap().checkpoint();
    assert_eq!(checkpoint.epoch, E1);
    assert_eq!(checkpoint.closed_floor, Some(Lsn(1)));
    assert_eq!(checkpoint.close_destination, Some(destination));
    let cut = restarted.stabilize(stream).await.unwrap();
    assert_eq!(cut.grant().generation, E1);
    assert_eq!(cut.grant().holder, None);
    assert_eq!(
        restarted.change_grant(&cut, 2, GrantChange::Acquire { elapsed: 101, expires: 200, handoff: None }).await,
        Err(JournalError::Conflict { head }),
    );
    let cut = source.stabilize(stream).await.unwrap();
    assert_eq!(
        source.change_grant(&cut, 1, GrantChange::Renew { expires: 100 }).await,
        Ok(GrantOutcome::Applied(before_close.grant())),
    );
    let reaper = cluster.journal(CLOSER).unwrap();
    reaper.delete(stream).await.unwrap();
    assert_eq!(reaper.head(stream).await, Err(JournalError::Deleted));
}

#[tokio::test]
async fn closing_a_stream_pins_its_readable_cut_across_restart_and_new_epochs() {
    use journal_contract::{Epoch, JournalError};
    use journal_history::History;

    use crate::stream::{
        testing::{Cluster, Options},
        wire::{Entry, Refusal},
    };

    const SOURCE: &str = "urn:logkeeper:client:source";
    const CLOSER: &str = "urn:logkeeper:client:closer";
    let mut cluster = Cluster::in_memory(Options::new([SOURCE, CLOSER])).await.unwrap();
    let source = cluster.journal(SOURCE).unwrap();
    let closer = cluster.journal(CLOSER).unwrap();
    let stream = source.create(cluster.genesis(710)).await.unwrap();
    source.seal(stream, E1).await.unwrap();
    for at in 1..=2 {
        source.append(stream, E1, Lsn(at), vec![record("retained")]).await.unwrap();
    }
    source.trim(stream, E1, Lsn(1)).await.unwrap();

    let (racing, close) = tokio::join!(
        source.append(stream, E1, Lsn(3), vec![record("racing")]),
        closer.close(stream),
    );
    let cut = close.unwrap();
    assert!(cut == Lsn(2) || cut == Lsn(3));
    match racing {
        Ok(at) => assert_eq!(at, cut),
        Err(JournalError::Fenced { .. } | JournalError::Conflict { .. }) => assert_eq!(cut, Lsn(2)),
        Err(JournalError::Unavailable) => (),
        Err(error) => panic!("unexpected append outcome: {error}"),
    }
    let next = Lsn(cut.0 + 1);
    assert!(source.append(stream, E1, next, vec![record("stale")]).await.is_err());
    drop(closer);

    for keeper in cluster.keepers() {
        cluster.stop(keeper).await.unwrap();
        cluster.restart(keeper).await.unwrap();
    }
    let successor = cluster.journal(CLOSER).unwrap();
    assert_eq!(successor.close(stream).await.unwrap(), cut);
    let epoch = Epoch(100);
    assert_eq!(successor.seal(stream, epoch).await.unwrap(), cut);
    assert_eq!(successor.append(stream, epoch, next, vec![record("late")]).await,
        Err(JournalError::Conflict { head: cut }));
    let transport = cluster.transport(CLOSER).unwrap();
    let mut refusals = 0;
    for keeper in cluster.keepers() {
        let reply = transport.call(keeper, Request::Append {
            stream, epoch, at: next, entries: vec![Entry::Records(vec![record("late")])],
            head: cut, chain_head: LinkIndex(0), certified: None,
        }).await.unwrap();
        if matches!(reply, Reply::Refused(Refusal::Conflict { head }) if head == cut) {
            let retention = transport.call(keeper, Request::Sync {
                stream, epoch, floor: Lsn(3), bookmark: None, replay: None, from: Lsn(3),
                entries: Vec::new(), leaves: Vec::new(), head: Lsn(2), chain_head: LinkIndex(0),
                complete: false, certified: None,
            }).await.unwrap();
            assert!(matches!(retention, Reply::Refused(Refusal::Conflict { head }) if head == cut));
            refusals += 1;
        }
    }
    assert!(refusals >= 2);
    assert_eq!(successor.trim(stream, epoch, Lsn(2)).await, Err(JournalError::Conflict { head: cut }));
    let (authority, _) = successor.verified_authority(stream).await.unwrap();
    let checkpoint = authority.verify(cluster.anchor(), stream).unwrap().checkpoint();
    assert_eq!((checkpoint.at, checkpoint.closed_floor), (cut, Some(Lsn(2))));
    let proof = successor.cut(stream, cut).await.unwrap();
    proof.verify(cluster.anchor()).unwrap();
    assert_eq!(proof.end(), cut);
    let page = successor.read(stream, Lsn(2), 3, std::time::Duration::ZERO).await.unwrap();
    assert_eq!(page.records.len() as u64, cut.0 - 1);
    assert_eq!(page.records[0], (Lsn(2), record("retained")));
    if cut == Lsn(3) {
        assert_eq!(page.records[1], (Lsn(3), record("racing")));
    }
    successor.delete(stream).await.unwrap();
    assert_eq!(successor.head(stream).await, Err(JournalError::Deleted));
    let namespace = successor.create(successor.namespace_genesis().await.unwrap()).await.unwrap();
    assert_eq!(successor.close(namespace).await, Err(JournalError::Conflict { head: Lsn(0) }));
    assert_eq!(successor.seal(namespace, E1).await.unwrap(), Lsn(0));
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn closing_a_stream_recovers_a_close_committed_before_the_reply_was_lost() {
    use std::{collections::HashSet, future::pending, sync::Arc, time::Duration};

    use journal_contract::{BoxFuture, Identity, StreamId};
    use parking_lot::Mutex;
    use tokio::sync::Semaphore;

    use crate::stream::{
        testing::{Cluster, Options},
        wire::{KeeperId, TransportError},
        writer::Writer,
    };

    struct LoseCloseReply {
        inner: Arc<dyn Transport>,
        stream: StreamId,
        committed: Arc<Semaphore>,
        responded: Mutex<HashSet<KeeperId>>,
    }

    impl Transport for LoseCloseReply {
        fn identity(&self) -> &Identity {
            self.inner.identity()
        }

        fn call(
            &self, keeper: KeeperId, request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            Box::pin(async move {
                let closing = matches!(&request,
                    Request::Append { stream, entries, chain_head: LinkIndex(2), .. }
                        if *stream == self.stream && entries.is_empty());
                let reply = self.inner.call(keeper, request).await?;
                if closing && matches!(reply, Reply::Appended { .. }) {
                    if self.responded.lock().insert(keeper) {
                        self.committed.add_permits(1);
                    }
                    return pending().await;
                }
                Ok(reply)
            })
        }
    }

    const SOURCE: &str = "urn:logkeeper:client:source";
    const CLOSER: &str = "urn:logkeeper:client:closer";
    let mut cluster = Cluster::in_memory(Options::new([SOURCE, CLOSER])).await.unwrap();
    let source = cluster.journal(SOURCE).unwrap();
    let stream = source.create(cluster.genesis(711)).await.unwrap();
    source.seal(stream, E1).await.unwrap();
    source.append(stream, E1, Lsn(1), vec![record("acknowledged")]).await.unwrap();

    let committed = Arc::new(Semaphore::new(0));
    let keeper_transport = cluster.transport(CLOSER).unwrap();
    let transport = LoseCloseReply { inner: keeper_transport, stream, committed: committed.clone(), responded: Mutex::default() };
    let closer = Writer::new(Arc::new(transport), cluster.keepers(), cluster.anchor().clone()).unwrap();
    let lost = tokio::spawn(async move { closer.close(stream).await });
    tokio::time::timeout(Duration::from_secs(3), committed.acquire_many(2)).await.unwrap().unwrap().forget();
    assert!(!lost.is_finished());
    lost.abort();
    assert!(lost.await.unwrap_err().is_cancelled());

    let successor = cluster.journal(CLOSER).unwrap();
    assert_eq!(successor.close(stream).await.unwrap(), Lsn(1));
    let (authority, _) = successor.verified_authority(stream).await.unwrap();
    assert_eq!(authority.links.len(), 2);
    assert!(matches!(authority.links[1].link.kind, LinkKind::Close { .. }));
    cluster.shutdown().await.unwrap();
}
