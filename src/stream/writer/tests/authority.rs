//! Geneses from the verified roster, record-then-create, and following
//! verified chains.

use std::{collections::BTreeSet, sync::Arc};

use journal_contract::{Genesis, Identity, Journal, JournalError, Lsn};
use journal_history::{Chain, LinkIndex, LinkKind, Member, StreamGenesis, next_link, sign_round};

use super::{
    E1, E2, E3, STREAM, STREAM_GENESIS, genesis,
    keeper::{self, ANCHOR, Fault, KEEPERS, Kind, Network, ROSTER},
    record, started, writer,
};
use crate::stream::wire::KeeperId;

#[tokio::test(start_paused = true)]
async fn a_genesis_places_one_roster_keeper_per_zone_with_roster_keys() {
    let network = Arc::new(Network::new(5, 64, 192));
    let writer = writer(&network, 1);
    let first = writer.genesis().await.unwrap();
    let second = writer.genesis().await.unwrap();
    assert_ne!(
        first.stream_id(),
        second.stream_id(),
        "every genesis is fresh"
    );
    for genesis in [first, second] {
        let fields = StreamGenesis::parse(&genesis).unwrap();
        assert_eq!(fields.journal, ANCHOR.journal());
        assert_eq!(fields.roster_link, ROSTER, "the newest verified roster");
        assert_eq!(fields.creator.as_str(), "urn:logkeeper:client:1");
        let zones: BTreeSet<_> = fields
            .ensemble
            .iter()
            .map(|member| {
                assert_eq!(*member, keeper::member(member.keeper));
                ["a", "b", "c", "c", "a"][member.keeper.0 as usize - 1]
            })
            .collect();
        assert_eq!(zones.len(), 3, "one keeper per zone");
    }
}

#[tokio::test(start_paused = true)]
async fn create_refuses_a_genesis_whose_keys_are_not_the_rosters() {
    let network = Arc::new(Network::default());
    let writer = writer(&network, 1);
    let mut members = [KEEPERS[0], KEEPERS[1], KEEPERS[2]].map(keeper::member);
    members[2].key = [7; 32];
    let forged = journal_history::genesis(
        ANCHOR.journal(),
        &Identity::from_static("urn:logkeeper:client:test"),
        5,
        ROSTER,
        &members,
    );
    assert_eq!(writer.create(forged).await, Err(JournalError::Unavailable));
    let foreign = journal_history::genesis(
        journal_history::JournalId(2),
        &Identity::from_static("urn:logkeeper:client:test"),
        5,
        ROSTER,
        &[KEEPERS[0], KEEPERS[1], KEEPERS[2]].map(keeper::member),
    );
    assert_eq!(writer.create(foreign).await, Err(JournalError::Unavailable));
    assert!(
        network.calls(Kind::Create).is_empty(),
        "an unverified genesis reached a keeper"
    );
}

#[tokio::test(start_paused = true)]
async fn create_checks_the_anchor_roster_when_keepers_have_no_journal_chain() {
    let network = Arc::new(Network::default().with_journal_stream());
    let writer = writer(&network, 1);
    let identity = Identity::from_static("urn:logkeeper:client:1");
    let mut members = ANCHOR.ensemble();
    members[2].key = [7; 32];
    let forged = journal_history::genesis(ANCHOR.journal(), &identity, 5, LinkIndex(0), &members);
    assert_eq!(writer.create(forged).await, Err(JournalError::Unavailable));
    assert!(network.calls(Kind::Create).is_empty());

    let enrolled = journal_history::genesis(
        ANCHOR.journal(),
        &identity,
        5,
        LinkIndex(0),
        &ANCHOR.ensemble(),
    );
    let stream = enrolled.stream_id();
    assert_eq!(writer.create(enrolled).await, Ok(stream));
}

/// The consumer records the genesis before creating the stream. Whether the
/// first writer crashed before or after `create`, re-creating the recorded
/// genesis yields the one stream it names.
#[tokio::test(start_paused = true)]
async fn record_then_create_yields_exactly_one_stream_across_crashes() {
    let network = Arc::new(Network::default());
    let recorded: Genesis = writer(&network, 1).genesis().await.unwrap();
    let stream = recorded.stream_id();
    // Crash before create: the recorded genesis is all that survives.
    let restarted = writer(&network, 1);
    assert_eq!(restarted.create(recorded.clone()).await, Ok(stream));
    assert_eq!(restarted.seal(stream, E1).await, Ok(Lsn(0)));
    assert_eq!(
        restarted
            .append(stream, E1, Lsn(1), vec![record("before the crash")])
            .await,
        Ok(Lsn(1))
    );
    // Crash after create: a restart re-creates the same genesis.
    let again = writer(&network, 1);
    assert_eq!(again.create(recorded.clone()).await, Ok(stream));
    assert_eq!(again.seal(stream, E2).await, Ok(Lsn(1)));
    let placed = StreamGenesis::parse(&recorded)
        .unwrap()
        .ensemble
        .map(|member| member.keeper);
    for keeper in KEEPERS {
        assert_eq!(
            network.view(keeper, stream).is_some(),
            placed.contains(&keeper),
            "only the genesis members hold the stream"
        );
    }
    assert_eq!(
        again
            .read(stream, Lsn(1), 8, std::time::Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), record("before the crash"))],
        "re-creating the genesis kept the one history"
    );
}

#[tokio::test(start_paused = true)]
async fn a_replayed_genesis_of_a_deleted_stream_is_refused() {
    let (network, writer) = started().await;
    writer.delete(*STREAM).await.unwrap();
    assert_eq!(
        writer.create(STREAM_GENESIS.clone()).await,
        Err(JournalError::Deleted)
    );
    // A writer that never saw the stream is refused too.
    assert_eq!(
        super::writer(&network, 2)
            .create(STREAM_GENESIS.clone())
            .await,
        Err(JournalError::Deleted)
    );
}

#[tokio::test(start_paused = true)]
async fn a_fresh_writer_locates_a_stream_by_its_verified_chain() {
    let (network, _) = started().await;
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert!(!network.calls(Kind::Chain).is_empty());
    assert!(
        network.calls(Kind::Check).is_empty(),
        "a served chain needs no keeper-reported ensemble"
    );
}

#[tokio::test(start_paused = true)]
async fn locate_ignores_a_chain_whose_genesis_is_not_the_streams() {
    let (network, _) = started().await;
    // A link that names a different stream cannot extend this stream's chain.
    let other = genesis(77, [KEEPERS[0], KEEPERS[1], KEEPERS[3]]);
    let mut chain = Chain::new(
        ANCHOR.journal(),
        other.stream_id(),
        &other,
        [KEEPERS[0], KEEPERS[1], KEEPERS[3]].map(keeper::member),
    );
    let foreign = reconfigure(&mut chain, KEEPERS[2]);
    // One keeper serves it in place of the stream's own links.
    network.serve_links(KEEPERS[0], *STREAM, vec![foreign]);
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert!(
        network
            .calls(Kind::Seal)
            .iter()
            .all(|keeper| *keeper != KEEPERS[3])
    );
}

/// A `Reconfigure` link after `chain`'s tip that brings in `joiner` for slot 2.
fn reconfigure(chain: &mut Chain, joiner: KeeperId) -> journal_history::CertifiedLink {
    let state = chain.checkpoint();
    let member: Member = keeper::member(joiner);
    let admission = sign_round(
        keeper::signer(joiner),
        joiner,
        &[journal_history::Statement::Admission {
            previous: state.digest,
            member,
        }],
    )
    .remove(0);
    let link = next_link(
        &state,
        state.epoch,
        state.at,
        LinkKind::Reconfigure {
            slot: 2,
            member,
            admission,
        },
    );
    let [first, second, _] = state.ensemble.map(|member| member.keeper);
    let certified = keeper::certify(link, [first, second]);
    let _ = chain.extend(&certified);
    certified
}

/// The stream's chain as a keeper serves it, through its writer's `Seal`
/// link, verified only by its genesis.
async fn stream_chain(network: &Arc<Network>) -> Chain {
    use crate::stream::wire::{Reply, Request, Transport};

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
        panic!("the keeper serves the stream's chain");
    };
    let mut chain = Chain::new(
        ANCHOR.journal(),
        *STREAM,
        &STREAM_GENESIS,
        [KEEPERS[0], KEEPERS[1], KEEPERS[2]].map(keeper::member),
    );
    // Certify the served links as their ensemble would, to build on them.
    for served in links {
        let [first, second, _] = chain.checkpoint().ensemble.map(|member| member.keeper);
        chain
            .extend(&keeper::certify(served.link, [first, second]))
            .unwrap();
    }
    chain
}

#[tokio::test(start_paused = true)]
async fn a_stale_seal_follows_verified_links_to_the_new_ensemble() {
    let (network, _) = started().await;
    let mut chain = stream_chain(&network).await;
    let link = reconfigure(&mut chain, KEEPERS[3]);
    assert_eq!(link.link.index, LinkIndex(2));
    // Two members hold the committed link, so no quorum can seal the old ensemble.
    for keeper in &KEEPERS[..2] {
        network.fault(*keeper, Kind::Seal, Fault::Stale(vec![link.clone()]));
    }
    let successor = writer(&network, 2);
    let _ = successor.seal(*STREAM, E2).await;
    assert!(
        network.calls(Kind::Seal).contains(&KEEPERS[3]),
        "the writer did not seal on the ensemble the links name"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_seal_from_one_member_moves_nothing() {
    let (network, _) = started().await;
    let mut chain = stream_chain(&network).await;
    let mut link = reconfigure(&mut chain, KEEPERS[3]);
    // Both certifying shares now come from one keeper, and only it sends the link.
    link.shares[1] = link.shares[0].clone();
    network.fault(KEEPERS[0], Kind::Seal, Fault::Stale(vec![link]));
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(0)));
    assert!(
        network
            .calls(Kind::Seal)
            .iter()
            .all(|keeper| *keeper != KEEPERS[3])
    );
}

/// The keepers whose shares `keeper` serves with each link of the stream.
async fn served_shares(network: &Arc<Network>, keeper: KeeperId) -> Vec<Vec<KeeperId>> {
    use crate::stream::wire::{Reply, Request, Transport};

    let Ok(Reply::Chain { links, .. }) = network
        .client(9)
        .call(
            keeper,
            Request::Chain {
                stream: *STREAM,
                from: LinkIndex(0),
            },
        )
        .await
    else {
        panic!("the keeper serves the stream's chain");
    };
    links
        .iter()
        .map(|link| link.shares.iter().map(|share| share.keeper).collect())
        .collect()
}

/// A writer that stops right after its seal never piggybacks the `Seal`
/// link's certificate (this network delivers no shares to writers at all).
/// Every keeper kept its own share of the link it committed, so a new writer
/// certifies the link from the shares two members serve, follows it, and
/// seals after it.
#[tokio::test(start_paused = true)]
async fn a_new_writer_certifies_and_follows_a_seal_whose_writer_stopped() {
    let (network, first) = started().await;
    drop(first);
    for &keeper in &KEEPERS[..3] {
        assert_eq!(
            served_shares(&network, keeper).await,
            vec![vec![keeper]],
            "only the keeper's own share of the seal link"
        );
    }
    let successor = writer(&network, 2);
    let known = successor.chain_of(*STREAM).await.unwrap();
    assert_eq!(known.head, LinkIndex(1));
    assert_eq!(
        known.certified[0]
            .shares
            .iter()
            .map(|share| share.keeper)
            .collect::<BTreeSet<_>>(),
        KEEPERS[..3].iter().copied().collect(),
        "the merged shares of every member"
    );
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(0)));
    let shares = served_shares(&network, KEEPERS[0]).await;
    assert_eq!(shares.len(), 2, "the successor's seal link follows");
    assert_eq!(shares[1], vec![KEEPERS[0]]);
}

/// With one of the two keepers that committed a writer's last seal down, the
/// seal's link has a single reachable share and cannot be certified yet. The
/// next writer still seals on the other majority: newer `Seal` links move no
/// member, so the keeper holding them promises instead of refusing as stale,
/// and the election adopts them. Committing them on the third keeper adds the
/// share that certifies them.
#[tokio::test(start_paused = true)]
async fn a_seal_behind_an_uncertified_seal_link_adopts_it() {
    let (network, first) = started().await;
    drop(first);
    network.down(KEEPERS[2], true);
    assert_eq!(writer(&network, 2).seal(*STREAM, E2).await, Ok(Lsn(0)));
    network.down(KEEPERS[1], true);
    network.down(KEEPERS[2], false);
    let third = writer(&network, 3);
    assert_eq!(
        third.chain_of(*STREAM).await.unwrap().head,
        LinkIndex(1),
        "link 2 has one reachable share"
    );
    assert_eq!(third.seal(*STREAM, E3).await, Ok(Lsn(0)));
    let shares = served_shares(&network, KEEPERS[2]).await;
    assert_eq!(shares.len(), 3);
    assert_eq!(
        shares[1],
        vec![KEEPERS[2]],
        "the third keeper signs link 2 once it commits"
    );
    network.down(KEEPERS[1], false);
    assert_eq!(third.chain_of(*STREAM).await.unwrap().head, LinkIndex(3));
}
