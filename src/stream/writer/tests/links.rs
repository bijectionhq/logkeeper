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
