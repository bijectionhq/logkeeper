//! A claim after a release that keepers hold accepted but not yet
//! committed (SPEC P1 "Release order", L1 claim admission; CONTRACT §10).
//!
//! SPEC: "a keeper may admit a claim on a release it has only *accepted* at
//! the promised epoch, not yet seen committed: the holder sends a release
//! only after it has stopped, so a release present at any keeper already
//! implies the tenure is over. A promise quorum in which some keepers lack
//! the release still needs `q_W` of quiet at those keepers (the claim rule
//! is per keeper)." `head_lin` reports `released`/`released_to` of the
//! committed chain (CONTRACT §5 `View`).

use std::time::{Duration, Instant};

use crate::stream::Body;
use journal_contract::{Epoch, Journal, JournalError, Lsn, Reader, StreamId, Tenure, next::Mode};
use journal_history::{
    KeeperId, NodeId,
    kernel::{Entry, Link, LinkKind},
};

use super::{Cluster, Loopback, QUIET_MS, claim, first_segment, head};
use crate::stream::keeper::kernel::{KReply, KRequest};

const WRITER: u128 = 11;
const CLAIMER: u128 = 12;
const ADDRESSEE: u128 = 13;

/// Well below `q_W`: a claim that returns this fast did not wait for quiet.
fn at_once() -> Duration {
    Duration::from_millis(QUIET_MS / 2)
}

/// A log whose Writer tenure at epoch 1 (node `WRITER`) committed two
/// records, then stopped: its session is dropped, as a holder that sent a
/// release would have stopped serving first.
async fn written(cluster: &std::sync::Arc<Cluster>, nonce: u128) -> (StreamId, Vec<KeeperId>, std::sync::Arc<Loopback>) {
    let (writer, transport) = cluster.session(WRITER);
    let log = Journal::create(&writer, cluster.root(nonce)).await.unwrap();
    assert_eq!(claim(&writer, log, 1).await, Ok(Lsn(0)));
    let records = vec![Body::plain(&b"one"[..]), Body::plain(&b"two"[..])];
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), records).await,
        Ok(Lsn(2))
    );
    drop(writer);
    let s0 = first_segment(cluster, log).await;
    let members = s0.members.iter().map(|(member, _)| member.keeper).collect();
    (log, members, transport)
}

/// The writer's `Release{to}` at epoch 1, accepted by `at` and committed by
/// none: an `Accept` that appends the link without moving the cut.
async fn accept_release(
    writer: &Loopback,
    log: StreamId,
    at: &[KeeperId],
    to: Option<NodeId>,
) {
    // The single-segment log's segment id is the first segment's.
    let segment = first_segment_id(writer, log, at[0]).await;
    for &keeper in at {
        // The stopped holder's last publication may still be in flight:
        // wait until this copy's whole log is committed.
        let mut attempts = 0;
        let (len, cut, floor) = loop {
            let Some(KReply::Observed {
                len, cut, floor, ..
            }) = writer
                .kernel(
                    keeper,
                    segment,
                    KRequest::Observe {
                        b: None,
                        after_link: journal_history::LinkIndex(0),
                    },
                )
                .await
            else {
                panic!("keeper {keeper:?} does not observe the segment");
            };
            if cut == len {
                break (len, cut, floor);
            }
            attempts += 1;
            assert!(attempts < 100, "keeper {keeper:?} never committed its log");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let ballot = writer.ballot_of(keeper, segment).await;
        let release = Entry::Link(Link {
            epoch: 1,
            at: Lsn(2),
            kind: LinkKind::Release { to },
        });
        let reply = writer
            .kernel(
                keeper,
                segment,
                KRequest::Accept {
                    b: ballot,
                    start: len,
                    entries: vec![release],
                    cut,
                    floor,
                },
            )
            .await;
        assert_eq!(
            reply,
            Some(KReply::Accepted { len: len + 1 }),
            "release accepted at {keeper:?}"
        );
        let Some(KReply::Observed {
            released,
            released_to,
            cut: after,
            ..
        }) = writer
            .kernel(
                keeper,
                segment,
                KRequest::Observe {
                    b: None,
                    after_link: journal_history::LinkIndex(0),
                },
            )
            .await
        else {
            panic!("keeper {keeper:?} stopped observing");
        };
        assert!(released, "the keeper reports the accepted release");
        assert_eq!(released_to, to);
        assert_eq!(after, cut, "the release is accepted, not committed");
    }
}

async fn first_segment_id(writer: &Loopback, log: StreamId, _keeper: KeeperId) -> StreamId {
    let s0 = first_segment(&writer.cluster, log).await;
    s0.stream_id().unwrap()
}

impl Loopback {
    /// The ballot this keeper holds promised: the writer's epoch-1 tenure.
    async fn ballot_of(&self, keeper: KeeperId, segment: StreamId) -> journal_history::kernel::Ballot {
        match self
            .kernel(
                keeper,
                segment,
                KRequest::Observe {
                    b: None,
                    after_link: journal_history::LinkIndex(0),
                },
            )
            .await
        {
            Some(KReply::Observed {
                promised: Some(ballot),
                ..
            }) => {
                assert_eq!(ballot.identity, self.caller.key);
                assert_eq!(ballot.tenure, Tenure::Writer);
                ballot
            }
            other => panic!("no promised ballot at {keeper:?}: {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn accepted_release_to_nobody_admits_the_next_claim_at_once() {
    let cluster = Cluster::start().await;
    let (log, members, writer) = written(&cluster, 1).await;
    accept_release(&writer, log, &members, None).await;

    let (claimer, _) = cluster.session(CLAIMER);
    // The committed chain holds no release. (`head_lin` cannot confirm the
    // unpublished accepted tail of a stopped holder until a claim seals it;
    // the acknowledged head reads the committed chain.)
    let view = Reader::head(&claimer, log, Mode::Acknowledged).await.unwrap();
    assert_eq!(view.head, Lsn(2));
    assert!(!view.released);
    assert_eq!(view.holder_node, Some(NodeId(WRITER)));

    let started = Instant::now();
    assert_eq!(claim(&claimer, log, 2).await, Ok(Lsn(2)));
    assert!(started.elapsed() < at_once(), "the claim waited for q_W");
    let view = head(&claimer, log).await;
    assert!(view.mine);
    assert_eq!(view.epoch, Some(Epoch(2)));
    assert_eq!(view.holder_node, Some(NodeId(CLAIMER)));
    assert!(!view.released, "a seal opens a tenure and clears the release");
}

#[tokio::test(flavor = "multi_thread")]
async fn accepted_release_to_a_node_admits_only_that_node_at_once() {
    let cluster = Cluster::start().await;
    let (log, members, writer) = written(&cluster, 2).await;
    accept_release(&writer, log, &members, Some(NodeId(ADDRESSEE))).await;

    let (other, _) = cluster.session(CLAIMER);
    let started = Instant::now();
    // Not admitted: a release addressed to another node is no release for
    // this one. The session reports `Active` only once `head_lin` confirms
    // the older tenure; while the stopped holder's accepted tail is
    // unpublished it answers the safe `Unavailable` (the claim changed
    // nothing either way).
    let refused = claim(&other, log, 2).await;
    assert!(
        matches!(
            refused,
            Err(JournalError::Active { quiet_ms: QUIET_MS } | JournalError::Unavailable)
        ),
        "{refused:?}"
    );
    assert!(started.elapsed() < at_once());

    let (addressee, _) = cluster.session(ADDRESSEE);
    let started = Instant::now();
    assert_eq!(claim(&addressee, log, 3).await, Ok(Lsn(2)));
    assert!(started.elapsed() < at_once());
    assert_eq!(head(&addressee, log).await.holder_node, Some(NodeId(ADDRESSEE)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_minority_holding_the_release_needs_quiet_at_the_others() {
    let cluster = Cluster::start().await;
    let (log, members, writer) = written(&cluster, 3).await;
    // One member of three holds the release; a promise quorum needs one of
    // the two others, which must see q_W of quiet.
    accept_release(&writer, log, &members[..1], None).await;

    let (claimer, _) = cluster.session(CLAIMER);
    assert_eq!(
        claim(&claimer, log, 2).await,
        Err(JournalError::Active { quiet_ms: QUIET_MS })
    );
    tokio::time::sleep(Duration::from_millis(QUIET_MS + 500)).await;
    assert_eq!(claim(&claimer, log, 3).await, Ok(Lsn(2)));
}

#[tokio::test(flavor = "multi_thread")]
async fn committed_release_is_reported_by_head_lin_and_admits_at_once() {
    let cluster = Cluster::start().await;
    let (writer, _) = cluster.session(WRITER);
    let log = Journal::create(&writer, cluster.root(4)).await.unwrap();
    assert_eq!(claim(&writer, log, 1).await, Ok(Lsn(0)));
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), vec![Body::plain(&b"r"[..])]).await,
        Ok(Lsn(1))
    );
    assert_eq!(
        Journal::release(&writer, log, Epoch(1), Some(NodeId(ADDRESSEE))).await,
        Ok(())
    );
    let (reader, _) = cluster.session(CLAIMER);
    let view = head(&reader, log).await;
    assert!(view.released);
    assert_eq!(view.released_to, Some(NodeId(ADDRESSEE)));
    assert_eq!(view.holder_node, Some(NodeId(WRITER)));
    assert_eq!(view.head, Lsn(1));

    let (addressee, _) = cluster.session(ADDRESSEE);
    let started = Instant::now();
    assert_eq!(claim(&addressee, log, 2).await, Ok(Lsn(1)));
    assert!(started.elapsed() < at_once());
}
