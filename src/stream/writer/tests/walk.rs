//! Where a chain walk starts, and how a log's first segment is replaced
//! (IMPLEMENTATION I2 with I7, §8.7; `archive/root.rs`).
//!
//! - Walkers list the root attempts in descending order and start from the
//!   highest attempt whose genesis a majority observes (`chosen_root`). An
//!   attempt above it that no majority joined is skipped.
//! - A keeper answering `Create` writes attempt `0` when there is none,
//!   nothing when the latest attempt holds the creator's `s₀`, attempt
//!   `a + 1` when the creator names the latest attempt's segment in
//!   `supersedes` (it saw a majority of it answer `Expired`), and otherwise
//!   answers `Rooted` with the latest attempt's genesis, joining nothing.

use bytes::Bytes;

use crate::stream::Body;
use journal_contract::{Epoch, Journal, Lsn, Reader, StreamId, next::Mode};
use journal_history::{
    KeeperId,
    attest::RosterRecord,
    kernel::{DATA_VOTERS, Genesis, Role},
};

use super::{Cluster, Loopback, claim, keeper_id};
use crate::stream::{
    placement,
    writer::session::first_segment,
    archive::{Archive, chosen_root},
    keeper::kernel::KReply,
    kwire::{Reply, Request, Transport},
};

async fn roots(cluster: &Cluster, log: StreamId) -> Vec<(u32, Genesis)> {
    Archive::reader(cluster.store.clone()).roots(log).await.unwrap()
}

async fn create(transport: &Loopback, keeper: KeeperId, genesis: &Genesis, supersedes: Option<StreamId>) -> Reply {
    transport
        .call(
            keeper,
            Request::Create {
                stream: genesis.stream_id().unwrap(),
                genesis: genesis.clone(),
                supersedes,
            },
        )
        .await
        .unwrap()
}

/// Another first segment of the same log: the log id binds the root fields,
/// not `roster_at` or the members.
fn rival(s0: &Genesis, roster_at: u64) -> Genesis {
    let rival = Genesis {
        roster_at: Lsn(roster_at),
        ..s0.clone()
    };
    assert_eq!(rival.log_id(), s0.log_id());
    assert_ne!(rival.stream_id().unwrap(), s0.stream_id().unwrap());
    rival
}

#[test]
fn chosen_root_is_the_highest_committed_attempt() {
    assert_eq!(chosen_root([]), None);
    assert_eq!(chosen_root([(0, false)]), None);
    assert_eq!(chosen_root([(0, true)]), Some(0));
    // A crashed or lying creator's attempt above the committed one.
    assert_eq!(chosen_root([(2, false), (1, true), (0, false)]), Some(1));
    assert_eq!(chosen_root([(0, true), (1, true)]), Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn walks_skip_a_higher_root_attempt_no_majority_joined() {
    let cluster = Cluster::start().await;
    let (writer, transport) = cluster.session(21);
    let log = Journal::create(&writer, cluster.root(21)).await.unwrap();
    assert_eq!(claim(&writer, log, 1).await, Ok(Lsn(0)));
    let records = vec![Body::plain(&b"a"[..]), Body::plain(&b"b"[..])];
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), records.clone()).await,
        Ok(Lsn(2))
    );
    let attempts = roots(&cluster, log).await;
    assert_eq!(attempts.len(), 1);
    let s0 = attempts[0].1.clone();

    // A creator names attempt 0 in `supersedes` (as after a majority of
    // `Expired`, which it never saw) at one member only, then stops: the
    // keeper writes attempt 1 and joins it alone.
    let stray = rival(&s0, 9);
    let member = stray.members[0].0.keeper;
    assert_eq!(
        create(&transport, member, &stray, Some(s0.stream_id().unwrap())).await,
        Reply::kernel(KReply::Joined)
    );
    let attempts = roots(&cluster, log).await;
    assert_eq!(
        attempts.iter().map(|(attempt, _)| *attempt).collect::<Vec<_>>(),
        vec![1, 0]
    );
    assert_eq!(attempts[0].1, stray);

    // A session with no cache walks from the root attempts: attempt 1 is
    // not witnessed by a majority, attempt 0 is, and the log reads whole.
    let (reader, _) = cluster.session(22);
    let view = Reader::head(&reader, log, Mode::Acknowledged).await.unwrap();
    assert_eq!(view.head, Lsn(2));
    let page = Reader::read(&reader, log, Lsn(1), 16, std::time::Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(
        page.records,
        vec![(Lsn(1), records[0].bytes.clone()), (Lsn(2), records[1].bytes.clone())]
    );
    // A claim from the cold session also starts at attempt 0.
    let (claimer, _) = cluster.session(23);
    drop(writer);
    let refused = claim(&claimer, log, 2).await;
    assert!(
        refused.is_err(),
        "the live tenure is neither released nor quiet: {refused:?}"
    );
    let view = Reader::head(&claimer, log, Mode::Acknowledged).await.unwrap();
    assert_eq!(view.epoch, Some(Epoch(1)));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_first_segment_is_replaced_through_supersedes() {
    let cluster = Cluster::start().await;
    let (creator, transport) = cluster.session(31);
    // A first segment placed on the roster at position 0.
    let root = cluster.root(31);
    let log = root.stream_id();
    let roster = creator.journal_roster(cluster.journal, false).await.unwrap();
    assert_eq!(roster.at, Lsn(0));
    let members = placement::place(roster.entries.iter(), log, DATA_VOTERS, &[]).unwrap();
    let stale = first_segment(&root, members, roster.at).unwrap();

    // The journal's steward restates the roster at position 1 and raises
    // every keeper's create floor to it: a genesis placed at roster 0 is
    // now refused `Expired` everywhere.
    let (steward, steward_transport) = {
        let transport = cluster.transport(Role::Steward, 32);
        let keepers = super::Keepers::open(
            cluster.journal,
            super::Network {
                transport: transport.clone(),
                store: Some(cluster.store.clone()),
                anchors: vec![cluster.anchor.clone()],
            },
        );
        (keepers, transport)
    };
    let journal_log = cluster.anchor.genesis().log_id();
    assert_eq!(claim(&steward, journal_log, 1).await, Ok(Lsn(0)));
    let snapshot = RosterRecord::Snapshot(cluster.anchor.initial().to_vec())
        .bytes()
        .unwrap();
    assert_eq!(
        Journal::append(&steward, journal_log, Epoch(1), Lsn(1), vec![Body::plain(snapshot)]).await,
        Ok(Lsn(1))
    );
    for index in 0..5 {
        let reply = steward_transport
            .call(keeper_id(index), Request::RaiseCreateFloor { to: Lsn(1) })
            .await
            .unwrap();
        assert_eq!(reply, Reply::Floor { create_floor: Lsn(1) });
    }

    // A creator that placed on the old roster reaches one member, which
    // writes root attempt 0 and refuses it `Expired`.
    let member = stale.members[0].0.keeper;
    assert_eq!(
        create(&transport, member, &stale, None).await,
        Reply::kernel(KReply::Expired)
    );
    assert_eq!(roots(&cluster, log).await.len(), 1);

    // Create: whether the session places on its cached roster (attempt 0's
    // own genesis) or a fresh one (answered `Rooted` with attempt 0), a
    // majority of attempt 0 answers `Expired`; the session re-reads the
    // roster, re-places and names attempt 0 in `supersedes`, so the keepers
    // write attempt 1 and join it.
    assert_eq!(Journal::create(&creator, root).await, Ok(log));
    let attempts = roots(&cluster, log).await;
    assert_eq!(
        attempts.iter().map(|(attempt, _)| *attempt).collect::<Vec<_>>(),
        vec![1, 0]
    );
    let (s1, s0) = (attempts[0].1.clone(), attempts[1].1.clone());
    assert_eq!(s0.roster_at, Lsn(0));
    assert_eq!(s1.roster_at, Lsn(1));
    assert_eq!(claim(&creator, log, 1).await, Ok(Lsn(0)));
    assert_eq!(
        Journal::append(&creator, log, Epoch(1), Lsn(1), vec![Body::plain(&b"x"[..])]).await,
        Ok(Lsn(1))
    );

    // The latest attempt holds another genesis: a rival first segment, or
    // one that names a superseded attempt, gets `Rooted` with it and no new
    // attempt is written.
    let member = s1.members[0].0.keeper;
    let other = rival(&s1, 1_000);
    assert_eq!(
        create(&transport, member, &other, None).await,
        Reply::Rooted { genesis: s1.clone() }
    );
    assert_eq!(
        create(&transport, member, &other, Some(s0.stream_id().unwrap())).await,
        Reply::Rooted { genesis: s1.clone() }
    );
    // The latest attempt's own `s₀` is idempotent.
    assert_eq!(
        create(&transport, member, &s1, None).await,
        Reply::kernel(KReply::Joined)
    );
    assert_eq!(roots(&cluster, log).await.len(), 2);

    // Re-creating the log joins the root's genesis; walks start at attempt 1.
    let (late, _) = cluster.session(33);
    assert_eq!(Journal::create(&late, cluster.root(31)).await, Ok(log));
    let page = Reader::read(&late, log, Lsn(1), 4, std::time::Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page.records, vec![(Lsn(1), Bytes::from_static(b"x"))]);
}
