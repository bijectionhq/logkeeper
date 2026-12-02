use journal_contract::Journal;

use super::*;

#[tokio::test(start_paused = true)]
async fn wire_guards() {
    let network = Network::new(0, Limits::default());
    let old = network.client(&OLD);
    let other = network.client(&NEW);
    let keeper = ENSEMBLE[0];
    let create = Request::Create {
        genesis: STREAM_GENESIS.clone(),
        roster: Vec::new(),
    };
    let seal = |epoch| Request::Seal {
        stream: *STREAM,
        epoch,
        proposal: 1,
        chain_head: LinkIndex(0),
        certified: None,
    };
    let append = |epoch, at, records, head| Request::Append {
        stream: *STREAM,
        epoch,
        at,
        entries: records_entries(records),
        head,
        chain_head: LinkIndex(0),
        certified: None,
    };
    // Synced records take the epoch of the `Seal` link before them.
    let sync = |epoch, from: Lsn, records: Vec<Bytes>, sealed: Option<Epoch>, head: Lsn, complete| Request::Sync {
        stream: *STREAM,
        epoch,
        from,
        entries: sealed
            .map(|sealed| {
                use sha2::Digest as _;
                Entry::Link(Link {
                    stream: *STREAM,
                    index: LinkIndex(1),
                    previous: sha2::Sha256::digest(STREAM_GENESIS.as_bytes()).into(),
                    epoch: sealed,
                    at: Lsn(from.0 - 1),
                    kind: journal_history::LinkKind::Seal {
                        proposal: 1,
                        identity: OLD.clone(),
                    },
                })
            })
            .into_iter()
            .chain(records_entries(records))
            .collect(),
        head,
        complete,
        floor: Lsn(1),
        bookmark: None,
        replay: None,
        // A cut past the `Seal` link includes it.
        chain_head: LinkIndex(u64::from(sealed.is_some() && from.0 - 1 < head.0)),
        certified: None,
        leaves: Vec::new(),
    };
    let trim = |epoch, through| Request::Trim {
        stream: *STREAM,
        epoch,
        through,
        bookmark: None,
    };
    let read = |from, max| Request::Read {
        stream: *STREAM,
        from,
        max,
        wait_ms: 0,
    };
    let record = Bytes::from_static(b"record");
    let head0 = Lsn(0);
    let head1 = Lsn(1);
    let second = Lsn(2);

    assert_eq!(
        old.call(keeper, create.clone()).await.unwrap(),
        Reply::Created
    );
    assert!(matches!(
        old.call(keeper, seal(E1)).await.unwrap(),
        Reply::Sealed { .. }
    ));
    assert_eq!(
        other.call(keeper, seal(E1)).await.unwrap(),
        Reply::Refused(Refusal::Fenced { promised: E1 }),
        "equal epoch changed identities",
    );
    assert_eq!(
        other
            .call(keeper, sync(E1, head1, vec![], None, head0, true))
            .await
            .unwrap(),
        Reply::Refused(Refusal::Fenced { promised: E1 }),
        "sync ignored the promised identity",
    );
    assert!(matches!(
        old.call(keeper, sync(E1, head1, vec![], None, head0, false))
            .await
            .unwrap(),
        Reply::Synced { .. },
    ));
    assert_eq!(
        old.call(keeper, append(E1, head1, vec![record.clone()], head0))
            .await
            .unwrap(),
        Reply::Refused(Refusal::NotSynced),
        "incomplete sync enabled an append",
    );
    assert!(matches!(
        old.call(keeper, sync(E1, head1, vec![], None, head0, true))
            .await
            .unwrap(),
        Reply::Synced { .. },
    ));
    assert_eq!(
        old.call(keeper, append(E1, second, vec![record.clone()], head0))
            .await
            .unwrap(),
        Reply::Refused(Refusal::Gap { head: head0 }),
        "append admitted a gap",
    );
    let write = append(E1, head1, vec![record], head0);
    for _ in 0..2 {
        assert_eq!(
            bare(old.call(keeper, write.clone()).await.unwrap()),
            Reply::Appended { tail: head1, chain_tail: LinkIndex(0), shares: Vec::new(), admission: None },
            "identical append retry was refused"
        );
    }
    assert_eq!(
        old.call(
            keeper,
            append(E1, head1, vec![Bytes::from_static(b"other")], head0)
        )
        .await
        .unwrap(),
        Reply::Refused(Refusal::Conflict { head: head0 }),
        "conflicting append counted as a retry",
    );
    assert_eq!(
        old.call(keeper, read(head1, 1)).await.unwrap(),
        Reply::Records {
            floor: head1,
            records: vec![],
            head: head0
        },
        "read exposed an uncommitted record",
    );
    let check = Request::Check {
        stream: *STREAM,
        epoch: Epoch(42),
    };
    for _ in 0..2 {
        assert!(
            matches!(
                old.call(keeper, check.clone()).await.unwrap(),
                Reply::Checked(view) if view.tail == head1 && view.head == head0 && view.synced == Some(E1)
            ),
            "check misreported the durable view"
        );
    }
    assert_eq!(
        old.call(keeper, trim(E1, head1)).await.unwrap(),
        Reply::Refused(Refusal::AboveHead { head: head0 }),
        "trim crossed the head",
    );
    assert_eq!(
        old.call(keeper, append(E1, second, vec![], second))
            .await
            .unwrap(),
        Reply::Refused(Refusal::AboveHead { head: head0 }),
        "head publication exceeded the tail",
    );
    assert_eq!(
        bare(old.call(keeper, append(E1, second, vec![], head1))
            .await
            .unwrap()),
        Reply::Appended { tail: head1, chain_tail: LinkIndex(0), shares: Vec::new(), admission: None },
    );
    assert!(matches!(
        other.call(keeper, seal(E2)).await.unwrap(),
        Reply::Sealed { .. }
    ));
    assert_eq!(
        old.call(keeper, seal(E1)).await.unwrap(),
        Reply::Refused(Refusal::Fenced { promised: E2 }),
        "lower epoch acquired a promise",
    );
    assert_eq!(
        old.call(keeper, append(E1, second, vec![Bytes::new()], head1))
            .await
            .unwrap(),
        Reply::Refused(Refusal::Fenced { promised: E2 }),
        "stale epoch admitted an append",
    );
    assert_eq!(
        other
            .call(keeper, sync(E2, second, vec![], None, head0, true))
            .await
            .unwrap(),
        Reply::Refused(Refusal::AboveHead { head: head1 }),
        "sync regressed the head",
    );
    assert_eq!(
        other
            .call(
                keeper,
                sync(E2, head1, vec![Bytes::from_static(b"wrong")], Some(E1), head1, true)
            )
            .await
            .unwrap(),
        Reply::Refused(Refusal::Conflict { head: head1 }),
        "sync replaced a committed record",
    );
    assert_eq!(
        bare(other
            .call(keeper, sync(E2, second, vec![], None, head1, true))
            .await
            .unwrap()),
        Reply::Synced { tail: head1, shares: Vec::new(), admission: None },
    );
    assert_eq!(
        old.call(keeper, trim(E1, head1)).await.unwrap(),
        Reply::Refused(Refusal::Fenced { promised: E2 }),
        "stale epoch trimmed a record",
    );
    assert_eq!(
        other.call(keeper, trim(E2, head1)).await.unwrap(),
        Reply::Trimmed { floor: second, bookmark: None }
    );
    assert_eq!(
        old.call(keeper, read(head1, 0)).await.unwrap(),
        Reply::Refused(Refusal::BelowFloor { floor: second }),
        "read admitted a position below floor",
    );
    network.lose_disk(ENSEMBLE[2]);
    assert_eq!(
        old.call(LEARNER, create.clone()).await.unwrap(),
        Reply::Refused(Refusal::Unauthorized),
        "a keeper outside the genesis created the stream",
    );
    assert_eq!(
        old.call(
            LEARNER,
            Request::Join {
                stream: *STREAM,
                authority: journal_history::Authority {
                    journal: Vec::new(),
                    genesis: STREAM_GENESIS.clone(),
                    links: Vec::new(),
                },
            }
        )
        .await
        .unwrap(),
        Reply::Joined
    );
    assert!(matches!(
        old.call(LEARNER, seal(E1)).await.unwrap(),
        Reply::Sealed { .. }
    ));
    assert_eq!(
        bare(old.call(LEARNER, sync(E1, head1, vec![], None, head0, true))
            .await
            .unwrap()),
        Reply::Synced { tail: head0, shares: Vec::new(), admission: None },
    );
    // A synced learner accepts appends (section 7): it votes only once the
    // proposer counts it, so its acceptance is no vote.
    assert!(
        matches!(
            old.call(LEARNER, append(E1, head1, vec![Bytes::new()], head0))
                .await
                .unwrap(),
            Reply::Appended { tail, .. } if tail == head1
        ),
        "a synced learner refused an append",
    );
}

#[tokio::test(start_paused = true)]
async fn a_queued_old_append_is_fenced_after_live_handoff() {
    let network = Network::new(0, Limits::default());
    let old = writer(&network, &OLD, ENSEMBLE);
    let successor = writer(&network, &NEW, ENSEMBLE);
    let observer = writer(&network, &READER, ENSEMBLE);
    let target = ENSEMBLE[0];
    let first = Bytes::from_static(b"before-handoff");
    let second = Bytes::from_static(b"after-handoff");
    assert_eq!(old.create(STREAM_GENESIS.clone()).await, Ok(*STREAM));
    assert_eq!(old.seal(*STREAM, E1).await, Ok(Lsn(0)));
    assert_eq!(old.append(*STREAM, E1, Lsn(1), vec![first.clone()]).await, Ok(Lsn(1)));
    let (arrived, resume) = network.pause_next_append(target, &OLD);
    let old_client = network.client(&OLD);
    let queued = tokio::spawn(async move {
        old_client.call(target, Request::Append {
            stream: *STREAM, epoch: E1, at: Lsn(2),
            entries: records_entries(vec![Bytes::from_static(b"queued-stale")]),
            head: Lsn(1), chain_head: LinkIndex(1), certified: None,
        }).await
    });
    tokio::time::timeout(Duration::from_secs(2), arrived).await.unwrap().unwrap();
    assert!(!queued.is_finished());
    assert_eq!(successor.seal(*STREAM, E2).await, Ok(Lsn(1)));
    assert_eq!(successor.append(*STREAM, E2, Lsn(2), vec![second.clone()]).await, Ok(Lsn(2)));
    let reader = network.client(&READER);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if matches!(reader.call(target, Request::Check { stream: *STREAM, epoch: Epoch(0) }).await,
                Ok(Reply::Checked(view)) if view.promised.as_ref().is_some_and(|(epoch, _, _)| *epoch == E2)) {
                break;
            }
        }
    }).await.expect("that keeper never learned the successor fence");
    resume.send(()).unwrap();
    assert_eq!(queued.await.unwrap(), Ok(Reply::Refused(Refusal::Fenced { promised: E2 })));
    assert_eq!(observer.read(*STREAM, Lsn(1), 2, Duration::ZERO).await.unwrap().records,
        [(Lsn(1), first), (Lsn(2), second)]);
}

#[tokio::test(start_paused = true)]
async fn recovery_prefers_newer_synced_history() {
    let network = Network::new(0, Limits::default());
    let old = writer(&network, &OLD, ENSEMBLE);
    let next = writer(&network, &NEW, ENSEMBLE);
    let later = writer(&network, &READER, ENSEMBLE);
    let history = History::new(&network);
    let [lagging, _, other] = ENSEMBLE;

    history.call(&old, &OLD, Op::Create(STREAM_GENESIS.clone())).await.unwrap();
    sleep(20).await;
    history.call(&old, &OLD, Op::Seal(E1)).await.unwrap();
    sleep(45).await;
    // An old writer can leave an accepted suffix on just one keeper.
    assert_eq!(
        bare(network
            .client(&OLD)
            .call(
                lagging,
                Request::Append {
                    stream: *STREAM,
                    epoch: E1,
                    at: Lsn(1),
                    entries: records_entries(vec![Bytes::from_static(b"old"), Bytes::from_static(b"old")]),
                    head: Lsn(0),
                    chain_head: LinkIndex(0),
                    certified: None,
                }
            )
            .await
            .unwrap()),
        // The writer's seal put its `Seal` link first.
        Reply::Appended { tail: Lsn(2), chain_tail: LinkIndex(1), shares: Vec::new(), admission: None },
    );
    network.isolate(Some(lagging));
    assert_eq!(
        position(history.call(&next, &NEW, Op::Seal(E2)).await),
        Lsn(0)
    );
    history
        .call(
            &next,
            &NEW,
            Op::Append(E2, Lsn(1), vec![Bytes::from_static(b"new")]),
        )
        .await
        .unwrap();
    sleep(30).await;
    network.isolate(Some(other));
    assert_eq!(
        history.call(&later, &READER, Op::Seal(E3)).await,
        Ok(Value::Position(Lsn(1))),
        "recovery must prefer the newer synced history",
    );
    history.check(0);
}

#[tokio::test(start_paused = true)]
async fn head_covers_acknowledged_appends_with_a_lagging_keeper() {
    for seed in 0..8 {
        let network = Network::new(seed, Limits::default());
        let old = writer(&network, &OLD, ENSEMBLE);
        let next = writer(&network, &NEW, ENSEMBLE);
        let observer = writer(&network, &READER, ENSEMBLE);
        let history = History::new(&network);
        let lagging = ENSEMBLE[seed as usize % ENSEMBLE.len()];

        history.call(&old, &OLD, Op::Create(STREAM_GENESIS.clone())).await.unwrap();
        sleep(20).await;
        history.call(&old, &OLD, Op::Seal(E1)).await.unwrap();
        sleep(45).await;
        network.isolate(Some(lagging));
        history
            .call(&old, &OLD, Op::Append(E1, Lsn(1), vec![Bytes::from_static(b"a")]))
            .await
            .unwrap();
        sleep(30).await;
        network.isolate(None);
        assert_eq!(
            history.call(&observer, &READER, Op::Head).await,
            Ok(Value::Position(Lsn(1))),
            "observer head missed an acknowledged append",
        );
        assert_eq!(
            history.call(&next, &NEW, Op::Seal(E2)).await,
            Ok(Value::Position(Lsn(1))),
            "recovery must prefer the longer history at the same synced epoch",
        );
        history
            .call(
                &next,
                &NEW,
                Op::Append(E2, Lsn(2), vec![Bytes::from_static(b"b")]),
            )
            .await
            .unwrap();
        let zombie = history.call(&old, &OLD, Op::Head).await;
        assert!(
            matches!(
                zombie,
                Ok(Value::Position(Lsn(2))) | Err(JournalError::Unavailable)
            ),
            "writer head used a stale epoch"
        );
        history.check(seed);
    }
}

#[tokio::test(start_paused = true)]
async fn one_acceptance_cannot_publish_a_head() {
    for seed in 0..8 {
        let network = Network::new(seed, Limits::default());
        let old = writer(&network, &OLD, ENSEMBLE);
        let history = History::new(&network);
        history.call(&old, &OLD, Op::Create(STREAM_GENESIS.clone())).await.unwrap();
        sleep(20).await;
        history.call(&old, &OLD, Op::Seal(E1)).await.unwrap();
        sleep(45).await;
        network.isolate(Some(ENSEMBLE[2]));
        network.arm(ENSEMBLE[1], Fault::CrashBefore);
        assert_eq!(
            history
                .call(
                    &old,
                    &OLD,
                    Op::Append(E1, Lsn(1), vec![Bytes::from_static(b"only")])
                )
                .await,
            Err(JournalError::Unavailable),
        );
        sleep(35).await;
        assert!(
            !network.coverage().contains_key("head publication"),
            "writer published a head without two acceptances"
        );
        history.check(seed);
    }
}

#[tokio::test(start_paused = true)]
async fn failed_sync_never_replies() {
    let network = Network::new(0, Limits::default());
    let old = writer(&network, &OLD, ENSEMBLE);
    let history = History::new(&network);
    history.call(&old, &OLD, Op::Create(STREAM_GENESIS.clone())).await.unwrap();
    sleep(20).await;
    history.call(&old, &OLD, Op::Seal(E1)).await.unwrap();
    sleep(45).await;
    let target = ENSEMBLE[0];
    network.arm(target, Fault::LoseUnsynced);
    assert_eq!(
        network
            .client(&OLD)
            .call(
                target,
                Request::Append {
                    stream: *STREAM,
                    epoch: E1,
                    at: Lsn(1),
                    head: Lsn(0),
                    entries: records_entries(vec![Bytes::from_static(b"missing")]),
                    chain_head: LinkIndex(0),
                    certified: None,
                }
            )
            .await,
        Err(TransportError::Unreachable),
    );
    network.restart_survivors();
    assert_eq!(
        network.copies(
            &ENSEMBLE,
            *STREAM,
            Lsn(1),
            &Bytes::from_static(b"missing"),
            false
        ),
        0
    );
    history.check(0);
}

#[tokio::test(start_paused = true)]
async fn conflicting_retry_cannot_publish_on_a_lagging_keeper() {
    let network = Network::new(0, Limits::default());
    let old = writer(&network, &OLD, ENSEMBLE);
    let reader = writer(&network, &READER, ENSEMBLE);
    let history = History::new(&network);
    history.call(&old, &OLD, Op::Create(STREAM_GENESIS.clone())).await.unwrap();
    sleep(20).await;
    history.call(&old, &OLD, Op::Seal(E1)).await.unwrap();
    sleep(45).await;

    let at = Lsn(1);
    let chosen = Bytes::from_static(b"chosen");
    let lagging = ENSEMBLE[0];
    network.arm(lagging, Fault::Delay(100));
    history
        .call(&old, &OLD, Op::Append(E1, at, vec![chosen.clone()]))
        .await
        .unwrap();
    assert_eq!(network.copies(&[lagging], *STREAM, at, &chosen, false), 0);
    assert_eq!(
        history
            .call(&old, &OLD, Op::Append(E1, at, vec![Bytes::from_static(b"other")]))
            .await,
        Err(JournalError::Conflict { head: at }),
    );
    assert_eq!(
        network.copies(&[lagging], *STREAM, at, &Bytes::from_static(b"other"), false),
        0,
        "conflicting retry installed bytes on a lagging keeper"
    );
    history
        .call(&reader, &READER, Op::Read(at, 1))
        .await
        .unwrap();
    history.check(0);
}

#[tokio::test(start_paused = true)]
async fn capacity_reply_is_uncertain_while_a_duplicate_can_arrive() {
    let network = Network::new(
        0,
        Limits {
            stream_quota_bytes: 1,
            max_record_bytes: 1,
            ..Limits::default()
        },
    );
    let old = writer(&network, &OLD, ENSEMBLE);
    let history = History::new(&network);
    history.call(&old, &OLD, Op::Create(STREAM_GENESIS.clone())).await.unwrap();
    sleep(20).await;
    history.call(&old, &OLD, Op::Seal(E1)).await.unwrap();
    sleep(45).await;
    history
        .call(&old, &OLD, Op::Append(E1, Lsn(1), vec![Bytes::from_static(b"x")]))
        .await
        .unwrap();
    sleep(45).await;

    let keeper = ENSEMBLE[0];
    network.arm(keeper, Fault::Duplicate);
    let reply = network
        .client(&OLD)
        .call(
            keeper,
            Request::Append {
                stream: *STREAM,
                epoch: E1,
                at: Lsn(2),
                entries: records_entries(vec![Bytes::from_static(b"y")]),
                head: Lsn(1),
                // The writer's seal committed its `Seal` link, link 1.
                chain_head: LinkIndex(1),
                certified: None,
            },
        )
        .await;
    assert_eq!(
        reply,
        Err(TransportError::TimedOut),
        "a duplicated capacity refusal escaped while redelivery was pending"
    );
    sleep(20).await;
    assert_eq!(network.coverage().get("duplicate delivered"), Some(&1));
}

/// A reply without the round's shares.
fn bare(reply: Reply) -> Reply {
    match reply {
        Reply::Synced { tail, .. } => Reply::Synced {
            tail,
            shares: Vec::new(),
            admission: None,
        },
        Reply::Appended {
            tail, chain_tail, ..
        } => Reply::Appended {
            tail,
            chain_tail,
            shares: Vec::new(),
            admission: None,
        },
        reply => reply,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seeded_next_bijection_client_receives_verified_stamps() {
    use crate::stream::{
        kwire::{KReply, KRequest, Reply, Request},
        testing::next::{Cluster, Options},
    };
    use journal_contract::next::{Guard, Journal, Tenure};
    use journal_history::{kernel::Ballot, stamp::verify_stamps};

    const BIJECTION: &str = "urn:logkeeper:client:bijection";
    const WRITER: &str = "urn:logkeeper:client:w5-stamp-writer";
    let options = Options::new([WRITER]).clients([BIJECTION]).seed(19).timed();
    let mut cluster = Cluster::start(options).await.unwrap();
    let client = cluster.transport(BIJECTION).unwrap();
    let keepers = cluster.keepers();
    let challenge = [19; 32];
    let mut stamps = Vec::new();
    for &keeper in keepers.iter().take(keepers.len() / 2 + 1) {
        let reply = client
            .call(keeper, Request::Stamp { challenge })
            .await
            .unwrap();
        let Reply::Stamp(stamp) = reply else {
            panic!("Bijection client failed to receive a stamp from {keeper:?}: {reply:?}");
        };
        assert_eq!((stamp.keeper, stamp.challenge), (keeper, challenge));
        stamps.push(stamp);
    }

    let writer = cluster.journal(WRITER).unwrap();
    let stream = writer.create(cluster.genesis(19)).await.unwrap();
    assert_eq!(writer.seal(stream, Epoch(1), Guard::None).await, Ok(Lsn(0)),);
    let chain = writer.verified_chain(stream).await.unwrap();
    let verified = verify_stamps(&chain, &challenge, &stamps).unwrap();
    assert_eq!(
        verified.bound(),
        (
            stamps.iter().map(|stamp| stamp.lower_micros).min().unwrap(),
            stamps.iter().map(|stamp| stamp.upper_micros).max().unwrap(),
        ),
    );
    assert_eq!(verified.members().len(), stamps.len());
    for (member, stamp) in verified.members().iter().zip(&stamps) {
        assert_eq!(
            (member.keeper, member.lower_micros, member.upper_micros),
            (stamp.keeper, stamp.lower_micros, stamp.upper_micros),
        );
    }

    let attempted = client
        .call(
            keepers[0],
            Request::kernel(
                stream,
                KRequest::Promise {
                    b: Ballot {
                        epoch: 2,
                        identity: client.identity_id(),
                        proposal: 1,
                        tenure: Tenure::Writer,
                    },
                    guard: Guard::None,
                },
            ),
        )
        .await
        .unwrap();
    assert!(matches!(
        attempted,
        Reply::Kernel {
            kernel: KReply::Unauthorized,
            ..
        }
    ));
    drop(client);
    drop(writer);
    cluster.shutdown().await.unwrap();
}
