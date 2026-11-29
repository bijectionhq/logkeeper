//! Certified heads form from the shares replies carry, and ride on later requests.

use std::{sync::Arc, time::Duration};

use journal_contract::{Journal, Lsn};

use super::{
    E1, STREAM, STREAM_GENESIS,
    keeper::{KEEPERS, Kind, Network},
    record, writer,
};

const INTERVAL: Duration = Duration::from_millis(10);

/// A sealed stream on keepers that answer with shares of their committed heads.
async fn certifying(shares: bool) -> (Arc<Network>, super::Writer) {
    let network = Network::default();
    let network = Arc::new(if shares {
        network.with_shares()
    } else {
        network
    });
    let writer = writer(&network, 1).with_certify_interval(INTERVAL);
    writer.create(STREAM_GENESIS.clone()).await.unwrap();
    assert_eq!(writer.seal(*STREAM, E1).await, Ok(Lsn(0)));
    (network, writer)
}

fn requests(network: &Network) -> usize {
    [Kind::Append, Kind::Publish, Kind::Seal, Kind::Sync]
        .into_iter()
        .map(|kind| network.calls(kind).len())
        .sum()
}

fn certified_size(writer: &super::Writer) -> Option<u64> {
    Some(writer.certified_head(*STREAM)?.statement.head()?.size)
}

#[tokio::test(start_paused = true)]
async fn a_certified_head_forms_without_extra_requests() {
    let (control, plain) = certifying(false).await;
    let (network, writer) = certifying(true).await;
    for at in 1..=3 {
        for writer in [&plain, &writer] {
            assert_eq!(
                writer.append(*STREAM, E1, Lsn(at), vec![record("x")]).await,
                Ok(Lsn(at))
            );
        }
        assert_eq!(
            certified_size(&writer),
            Some(at),
            "the publication replies certify the head they publish"
        );
        assert_eq!(certified_size(&plain), None);
        assert_eq!(
            requests(&network),
            requests(&control),
            "certification cost a request"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_piggyback_rides_at_most_once_per_interval_per_keeper() {
    let (network, writer) = certifying(true).await;
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), vec![record("a")]).await,
        Ok(Lsn(1))
    );
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(2), vec![record("b")]).await,
        Ok(Lsn(2))
    );
    // The first request to each keeper after a certificate formed carries it.
    for keeper in &KEEPERS[..3] {
        assert_eq!(
            network.certified(*keeper, *STREAM).map(|head| head.size),
            Some(1)
        );
    }
    let carried = network.piggybacks();
    assert_eq!(carried, 3, "one piggyback per keeper");
    for at in 3..=6 {
        assert_eq!(
            writer.append(*STREAM, E1, Lsn(at), vec![record("c")]).await,
            Ok(Lsn(at))
        );
    }
    assert_eq!(
        network.piggybacks(),
        carried,
        "a newer certificate rode again within the interval"
    );
    assert_eq!(certified_size(&writer), Some(6));
    tokio::time::advance(INTERVAL).await;
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(7), vec![record("d")]).await,
        Ok(Lsn(7))
    );
    for keeper in &KEEPERS[..3] {
        assert_eq!(
            network.certified(*keeper, *STREAM).map(|head| head.size),
            Some(6)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_idle_stream_sends_one_trailing_append_with_the_newest_certificate() {
    let (network, writer) = certifying(true).await;
    for at in 1..=2 {
        assert_eq!(
            writer.append(*STREAM, E1, Lsn(at), vec![record("x")]).await,
            Ok(Lsn(at))
        );
    }
    let publishes = network.calls(Kind::Publish).len();
    tokio::time::sleep(INTERVAL * 2).await;
    for keeper in &KEEPERS[..3] {
        assert_eq!(
            network.certified(*keeper, *STREAM).map(|head| head.size),
            Some(2),
            "an idle stream's keepers hold its newest certified head"
        );
    }
    let trailing = network.calls(Kind::Publish).len() - publishes;
    assert_eq!(trailing, 3, "one trailing empty append per lane");
    tokio::time::sleep(INTERVAL * 10).await;
    assert_eq!(
        network.calls(Kind::Publish).len() - publishes,
        trailing,
        "an idle stream keeps sending trailing appends"
    );
}
