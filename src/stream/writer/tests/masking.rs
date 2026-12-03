//! CONTRACT §5a: one masking bit per record, carried in clear, and
//! `View::last_masking`, reported with the head from the same probe.
//!
//! - Each keeper keeps a per-segment scalar, so trim never lowers it.
//! - A successor's genesis carries the predecessor's value at the boundary
//!   (`masking_base`).
//! - A quorum probe reports the maximum over the copies that answer, capped
//!   at the head, so it never misses a committed masking record.

use journal_contract::{Epoch, Journal, Lsn, Placement, Reader, StreamId, next::Mode};
use journal_history::KeeperId;

use super::{Cluster, Keepers, claim, first_segment};
use crate::stream::Body;

/// `(head, last_masking)` in both modes; both modes agree here.
async fn masking(keepers: &Keepers, log: StreamId) -> (Lsn, Lsn) {
    let lin = Reader::head(keepers, log, Mode::Linearizable).await.unwrap();
    let ack = Reader::head(keepers, log, Mode::Acknowledged).await.unwrap();
    assert_eq!(
        (ack.head, ack.last_masking),
        (lin.head, lin.last_masking),
        "both modes report the same cut"
    );
    assert!(lin.last_masking <= lin.head);
    (lin.head, lin.last_masking)
}

fn placement(cluster: &Cluster) -> Placement {
    Placement {
        journal: cluster.journal,
        writer_scope: cluster.scope.clone(),
        reader_scope: cluster.scope.clone(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn last_masking_survives_extend_trim_writer_change_and_restart() {
    let cluster = Cluster::start().await;
    let (writer, _) = cluster.session(41);
    let (reader, _) = cluster.session(43);
    let log = Journal::create(&writer, cluster.root(41)).await.unwrap();
    assert_eq!(claim(&writer, log, 1).await, Ok(Lsn(0)));
    assert_eq!(masking(&reader, log).await, (Lsn(0), Lsn(0)));
    let batch = vec![
        Body::plain(&b"a"[..]),
        Body::masking(&b"b"[..]),
        Body::plain(&b"c"[..]),
    ];
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), batch).await,
        Ok(Lsn(3))
    );
    assert_eq!(masking(&writer, log).await, (Lsn(3), Lsn(2)));
    assert_eq!(masking(&reader, log).await, (Lsn(3), Lsn(2)));

    // A move: the successor's genesis carries the value at its base.
    assert_eq!(
        Journal::extend(&writer, log, Epoch(1), placement(&cluster)).await,
        Ok(Lsn(3))
    );
    assert_eq!(masking(&reader, log).await, (Lsn(3), Lsn(2)));

    // A trim through the masking record never lowers it.
    assert_eq!(Journal::trim(&writer, log, Epoch(1), Lsn(3)).await, Ok(()));
    assert_eq!(masking(&reader, log).await, (Lsn(3), Lsn(2)));

    // A writer change.
    assert_eq!(Journal::release(&writer, log, Epoch(1), None).await, Ok(()));
    drop(writer);
    let (next, _) = cluster.session(42);
    assert_eq!(claim(&next, log, 2).await, Ok(Lsn(3)));
    assert_eq!(masking(&next, log).await, (Lsn(3), Lsn(2)));
    assert_eq!(
        Journal::append(&next, log, Epoch(2), Lsn(4), vec![Body::plain(&b"d"[..])]).await,
        Ok(Lsn(4))
    );
    assert_eq!(masking(&reader, log).await, (Lsn(4), Lsn(2)));
    assert_eq!(
        Journal::append(&next, log, Epoch(2), Lsn(5), vec![Body::masking(&b"e"[..])]).await,
        Ok(Lsn(5))
    );
    assert_eq!(masking(&reader, log).await, (Lsn(5), Lsn(5)));

    // Every keeper restarts from its WAL.
    for index in 0..5 {
        cluster.reboot(super::keeper_id(index)).await;
    }
    let (fresh, _) = cluster.session(44);
    assert_eq!(masking(&fresh, log).await, (Lsn(5), Lsn(5)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_quorum_probe_never_misses_a_committed_masking_record() {
    let cluster = Cluster::start().await;
    let (writer, _) = cluster.session(51);
    let log = Journal::create(&writer, cluster.root(51)).await.unwrap();
    let s0 = first_segment(&cluster, log).await;
    let members: Vec<KeeperId> = s0.members.iter().map(|(member, _)| member.keeper).collect();
    let (_with, lagging, other) = (members[0], members[1], members[2]);

    // `lagging` misses the whole tenure: the masking record commits on
    // the two others, is trimmed below the floor (so only leaves and the
    // keepers' scalars remain of its bit), and the tenure is released.
    cluster.stop(lagging);
    assert_eq!(claim(&writer, log, 1).await, Ok(Lsn(0)));
    let batch = vec![Body::masking(&b"x"[..]), Body::plain(&b"y"[..])];
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), batch).await,
        Ok(Lsn(2))
    );
    assert_eq!(Journal::trim(&writer, log, Epoch(1), Lsn(2)).await, Ok(()));
    assert_eq!(Journal::release(&writer, log, Epoch(1), None).await, Ok(()));
    drop(writer);

    // The only quorum left is `with` and `lagging`, which holds nothing.
    cluster.restart(lagging);
    cluster.stop(other);
    let (reader, _) = cluster.session(53);
    let view = Reader::head(&reader, log, Mode::Acknowledged).await.unwrap();
    assert_eq!((view.head, view.last_masking), (Lsn(2), Lsn(1)));

    // A new tenure sealed on that quorum carries the value, and so does
    // the successor it extends to.
    let (next, _) = cluster.session(52);
    assert_eq!(claim(&next, log, 2).await, Ok(Lsn(2)));
    assert_eq!(masking(&next, log).await, (Lsn(2), Lsn(1)));
    assert_eq!(
        Journal::extend(&next, log, Epoch(2), placement(&cluster)).await,
        Ok(Lsn(2))
    );
    assert_eq!(
        Journal::append(&next, log, Epoch(2), Lsn(3), vec![Body::plain(&b"z"[..])]).await,
        Ok(Lsn(3))
    );
    cluster.restart(other);
    assert_eq!(masking(&reader, log).await, (Lsn(3), Lsn(1)));
}

/// CONTRACT §5a with the spec model's `same_record`: a retried record
/// matches on its bytes and its masking class. The same bytes with the
/// other bit are a conflict, at the writer's holder and at a keeper.
#[tokio::test(flavor = "multi_thread")]
async fn a_retry_with_the_other_masking_bit_conflicts() {
    use crate::stream::keeper::kernel::{KReply, KRequest, Record};
    use journal_contract::JournalError;
    use journal_history::kernel::Entry;

    let cluster = Cluster::start().await;
    let (writer, transport) = cluster.session(71);
    let log = Journal::create(&writer, cluster.root(71)).await.unwrap();
    assert_eq!(claim(&writer, log, 1).await, Ok(Lsn(0)));
    let batch = vec![Body::plain(&b"a"[..]), Body::masking(&b"b"[..])];
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), batch.clone()).await,
        Ok(Lsn(2))
    );

    // The holder: an identical retry is idempotent; a flipped bit is not.
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), batch.clone()).await,
        Ok(Lsn(2))
    );
    for flipped in [
        vec![Body::plain(&b"a"[..]), Body::plain(&b"b"[..])],
        vec![Body::masking(&b"a"[..]), Body::masking(&b"b"[..])],
    ] {
        assert!(matches!(
            Journal::append(&writer, log, Epoch(1), Lsn(1), flipped).await,
            Err(JournalError::Conflict { .. })
        ));
    }
    assert_eq!(masking(&writer, log).await, (Lsn(2), Lsn(2)));
    drop(writer);

    // A keeper: an overlapping `Accept` under the same ballot must carry
    // the same class. Entries: the `Seal` at 0, then `a` and `b`.
    let segment = first_segment(&cluster, log).await.stream_id().unwrap();
    let keeper = first_segment(&cluster, log).await.members[0].0.keeper;
    let observe = KRequest::Observe {
        b: None,
        after_link: journal_history::LinkIndex(0),
    };
    let (ballot, len, cut, floor) = loop {
        let Some(KReply::Observed {
            promised: Some(ballot),
            len,
            cut,
            floor,
            ..
        }) = transport.kernel(keeper, segment, observe.clone()).await
        else {
            panic!("keeper {keeper:?} does not observe the segment");
        };
        if cut == len {
            break (ballot, len, cut, floor);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_eq!(len, 3);
    let accept = |record: Body| KRequest::Accept {
        b: ballot,
        start: 2,
        entries: vec![Entry::Record(Record::Payload(record))],
        cut,
        floor,
    };
    assert!(matches!(
        transport.kernel(keeper, segment, accept(Body::plain(&b"b"[..]))).await,
        Some(KReply::Conflict { .. })
    ));
    assert_eq!(
        transport.kernel(keeper, segment, accept(Body::masking(&b"b"[..]))).await,
        Some(KReply::Accepted { len: 3 })
    );
}
