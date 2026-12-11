//! R88: a live cross-pool takeover inside one storage domain (contract §3),
//! the foreign endings another pool of the domain may seal (§2), and what
//! stays refused across domains (§4). Tests 5 to 9 of the R88 contract.

use std::time::Duration;

use bytes::Bytes;
use logkeeper::{Condition, Objects, head_key};
use logkeeper_contract::{
    DbId, DbRef, DomainId, EndCause, Ending, Feed, Head, HeadRecord, HeadVersion, LossEvidence, Lsn,
    Next, PoolId, Predecessor, Refusal, WriteError,
};

use super::support::{World, hot, hot_parts, rec, wake};

const QUIET: Duration = Duration::from_millis(300);

fn pool_q() -> PoolId {
    PoolId::new("pool-q").unwrap()
}

fn other_domain() -> DomainId {
    DomainId::new("other-domain").unwrap()
}

fn in_pool(db: &DbRef, pool: PoolId) -> DbRef {
    DbRef { pool, ..db.clone() }
}

fn live_move(to: &DbRef) -> Next {
    Next::End(Ending::Moved {
        to: (to.pool.clone(), to.db),
        checkpoint: None,
    })
}

/// Test 5: a node of pool `q` takes a hot database over from pool `p` of the
/// same domain. `head/p` ends `Moved { to: (q, db), last: S }` at `v + 1`,
/// `head/q` is born `Hot` at `v + 2` continuing `S`; `q` reads `[1..E]` back
/// through `S` (its key under pool `p`'s KEK) and appends at `E + 1`; the old
/// writer's appends and its head CAS lose.
#[tokio::test(start_paused = true)]
async fn a_live_move_takes_a_hot_log_into_another_pool_of_the_domain() {
    let world = World::new(QUIET);
    let db = world.db(500);
    let target = in_pool(&db, pool_q());
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    let segment = hot(&head);
    world.keepers.drop_beacons(3);
    let app = w
        .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .unwrap()
        .await
        .unwrap();
    // A non-writer fence waits out `q` of silence.
    tokio::time::sleep(QUIET * 2).await;

    let new = world.log_in(2, pool_q());
    let (taken, qw) = hot_parts(new.take_over(&db, head.version).await.unwrap());
    assert_eq!(taken.version, HeadVersion(head.version.0 + 2));

    // head/p: ended by the live move, rootless, naming the fenced segment.
    let ended = old.head(&db).await.unwrap().unwrap();
    assert_eq!(ended.version, HeadVersion(head.version.0 + 1));
    match &ended.value {
        Head::End {
            end,
            root: None,
            chain,
            cause: EndCause::Moved { to, last: Some(last) },
            ..
        } => {
            assert_eq!((*end, *chain), (Lsn(2), app.chain));
            assert_eq!(to, &(target.pool.clone(), target.db));
            assert_eq!(last.id(), segment.id);
        }
        other => panic!("expected a live Moved end, got {other:?}"),
    }

    // head/q: S' continues S at E + 1, in pool q, in the same domain.
    let successor = hot(&taken);
    assert_eq!(successor.genesis.db, target);
    assert_eq!(successor.genesis.domain, segment.genesis.domain);
    assert_eq!(successor.genesis.base, Lsn(3));
    match &successor.genesis.predecessor {
        Predecessor::Segment { id, end, chain, .. } => {
            assert_eq!((*id, *end, *chain), (segment.id, Lsn(2), app.chain));
        }
        other => panic!("expected a segment predecessor, got {other:?}"),
    }

    // q reads the giver's records back through S (K_S under KEK p)...
    let page = new.read(&segment, Lsn(1), 16).await.unwrap();
    assert_eq!(
        page.records.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
        vec![rec(b"a"), rec(b"b")]
    );
    // ...and appends at E + 1.
    assert_eq!(
        qw.send(Lsn(3), vec![rec(b"c")]).unwrap().await.map(|a| a.end),
        Ok(Lsn(3))
    );

    // The old writer loses three ways: keepers refuse its appends (fenced),
    // its CAS on head/p finds the head ended, and head/q is create-only.
    assert!(async { w.send(Lsn(3), vec![rec(b"x")])?.await }.await.is_err());
    assert!(matches!(
        old.seal(&db, head.version, Next::Hot { checkpoint: None }).await,
        Err(WriteError::Definite(Refusal::HeadMoved { .. } | Refusal::Ended { .. }))
    ));
    assert!(matches!(
        new.take_over(&db, head.version).await,
        Err(WriteError::Definite(Refusal::Exists))
    ));
}

/// Test 6: after a crash between ending head/p and creating head/q, any node
/// of `q` completes the adoption from the `End { Moved }` alone; two racing
/// adopters create exactly one head/q, and the loser answers `Exists`.
#[tokio::test(start_paused = true)]
async fn an_interrupted_live_move_is_completed_by_one_adopter() {
    let world = World::new(QUIET);
    let db = world.db(501);
    let target = in_pool(&db, pool_q());
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    world.keepers.drop_beacons(3);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    tokio::time::sleep(QUIET * 2).await;

    // Step 1 alone (the adopter crashed before creating head/q).
    let crashed = world.log_in(2, pool_q());
    let ended = crashed
        .seal(&db, head.version, live_move(&target))
        .await
        .unwrap()
        .into_head();
    assert_eq!(ended.version, HeadVersion(head.version.0 + 1));
    assert_eq!(crashed.head(&target).await, Ok(None));

    // Two adopters race; `expected` is no longer consulted once head/p ended.
    let (a, b) = (world.log_in(3, pool_q()), world.log_in(4, pool_q()));
    let (ra, rb) = tokio::join!(
        a.take_over(&db, HeadVersion(0)),
        b.take_over(&db, HeadVersion(0))
    );
    let (won, lost) = match (ra, rb) {
        (Ok(won), Err(lost)) | (Err(lost), Ok(won)) => (won, lost),
        (ra, rb) => panic!("expected exactly one adopter, got {ra:?} and {rb:?}"),
    };
    assert_eq!(lost, WriteError::Definite(Refusal::Exists));
    let (taken, _writer) = hot_parts(won);
    assert_eq!(taken.version, HeadVersion(head.version.0 + 2));
    assert_eq!(a.head(&target).await.unwrap().unwrap(), taken);
    assert_eq!(hot(&taken).genesis.base, Lsn(2));
}

/// Test 7: another pool of the domain may only end a head: a live move into
/// its own pool, a terminal seal, or a declared loss. Every other seal of a
/// foreign head is `NotInScope`, a live move anywhere but `(own pool, same
/// database)` is `InvalidBasis`, and another domain may end nothing.
#[tokio::test(start_paused = true)]
async fn a_foreign_pool_may_only_end_a_head() {
    let world = World::new(QUIET);
    let db = world.db(502);
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    world.keepers.drop_beacons(3);
    let app = w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    tokio::time::sleep(QUIET * 2).await;
    let foreign = world.log_in(2, pool_q());

    for next in [
        Next::Hot { checkpoint: None },
        Next::Park {
            root: Bytes::from_static(b"r"),
            through: Lsn(1),
            chain: app.chain,
            last_masking: Lsn(0),
        },
        Next::Reroot {
            root: Bytes::from_static(b"r"),
            through: Lsn(2),
            chain: app.chain,
            leaves: vec![[1; 32]],
            last_masking: Lsn(0),
        },
        Next::End(Ending::Split {
            successors: vec![(DbRef { db: DbId(9_999), ..db.clone() }, [0; 32])],
            expected_end: Lsn(1),
        }),
    ] {
        assert_eq!(
            foreign.seal(&db, head.version, next.clone()).await.map(|s| s.into_head()),
            Err(WriteError::Definite(Refusal::NotInScope)),
            "{next:?}"
        );
    }
    // A live move goes only into the sealer's own pool, for the same database;
    // the head's own pool cannot live-move it at all.
    for (sealer, to) in [
        (&foreign, in_pool(&db, PoolId::new("pool-r").unwrap())),
        (&foreign, DbRef { db: DbId(9_998), ..in_pool(&db, pool_q()) }),
        (&old, in_pool(&db, pool_q())),
    ] {
        assert_eq!(
            sealer.seal(&db, head.version, live_move(&to)).await.map(|s| s.into_head()),
            Err(WriteError::Definite(Refusal::InvalidBasis)),
            "a live move to {to:?}"
        );
    }
    // A declared loss passes the scope (the law then needs covering evidence).
    let lost = Next::End(Ending::Lost {
        evidence: LossEvidence { keepers: Vec::new(), statement: Bytes::new() },
        durable: None,
        successor: None,
    });
    assert_eq!(
        foreign.seal(&db, head.version, lost.clone()).await.map(|s| s.into_head()),
        Err(WriteError::Definite(Refusal::UnprovenLoss))
    );
    // Another domain ends nothing.
    let stranger = world.log_in_domain(3, PoolId::new("pool-x").unwrap(), other_domain());
    let terminal = Next::End(Ending::Terminal { expected_end: Lsn(1), memo: Bytes::new() });
    for next in [terminal.clone(), lost, live_move(&in_pool(&db, PoolId::new("pool-x").unwrap()))] {
        assert_eq!(
            stranger.seal(&db, head.version, next.clone()).await.map(|s| s.into_head()),
            Err(WriteError::Definite(Refusal::NotInScope)),
            "{next:?}"
        );
    }
    // A terminal seal (dispose) from the domain is admitted.
    let disposed = foreign.seal(&db, head.version, terminal).await.unwrap().into_head();
    assert!(matches!(
        disposed.value,
        Head::End { end: Lsn(1), cause: EndCause::Terminal { last: Some(_), .. }, .. }
    ));
}

/// Test 8: an `End { Moved }` whose final segment is of another storage
/// domain is never adopted (`InvalidBasis`), even when it names the adopter's
/// pool. Only a forged register can hold one: a live move is sealed by its
/// adopter, inside its own domain.
#[tokio::test(start_paused = true)]
async fn a_live_move_into_another_domain_is_not_adopted() {
    let world = World::new(QUIET);
    let db = world.db(503);
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    world.keepers.drop_beacons(3);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    tokio::time::sleep(QUIET * 2).await;
    let q = world.log_in(2, pool_q());
    q.seal(&db, head.version, live_move(&in_pool(&db, pool_q())))
        .await
        .unwrap();

    // Rewrite head/p's move to name pool x, of another domain.
    let pool_x = PoolId::new("pool-x").unwrap();
    let key = head_key(&db);
    let (bytes, tag) = world.registers.get(&key).await.unwrap().unwrap();
    let mut record = HeadRecord::decode(&bytes).unwrap();
    let Head::End { cause: EndCause::Moved { to, .. }, .. } = &mut record.head else {
        panic!("expected a moved end, got {:?}", record.head)
    };
    *to = (pool_x.clone(), db.db);
    world
        .registers
        .put_if(&key, Bytes::from(record.bytes()), Condition::Matches(tag))
        .await
        .unwrap();

    let stranger = world.log_in_domain(3, pool_x.clone(), other_domain());
    assert_eq!(
        stranger.take_over(&db, head.version).await.map(|s| s.into_head()),
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    assert_eq!(stranger.head(&in_pool(&db, pool_x)).await, Ok(None));
}

/// Test 9: `head()` and `feed` of a database in another pool of the domain
/// work; from another domain they are `NotInScope`.
#[tokio::test(start_paused = true)]
async fn heads_and_feeds_of_another_pool_are_read_within_the_domain() {
    let world = World::new(QUIET);
    let db = world.db(504);
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    w.send(Lsn(1), vec![rec(b"a"), rec(b"b")]).unwrap().await.unwrap();

    let neighbour = world.log_in(2, pool_q());
    assert_eq!(neighbour.head(&db).await, Ok(Some(head.clone())));
    match neighbour.feed(&db, Lsn(1), 16).await.unwrap() {
        Feed::Records { records, .. } => assert_eq!(
            records.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
            vec![rec(b"a"), rec(b"b")]
        ),
        other => panic!("expected records, got {other:?}"),
    }

    let stranger = world.log_in_domain(3, PoolId::new("pool-x").unwrap(), other_domain());
    assert_eq!(stranger.head(&db).await, Err(Refusal::NotInScope));
    assert_eq!(stranger.feed(&db, Lsn(1), 16).await, Err(Refusal::NotInScope));
    assert_eq!(stranger.read(&hot(&head), Lsn(1), 16).await.map(|p| p.records.len()), Err(Refusal::NotInScope));
}

/// The R88 conformance cases (`run_live_move`), which the reference
/// `MemoryLog` runs too: a planned live move and foreign endings by domain.
#[tokio::test(start_paused = true)]
async fn the_live_move_conforms() {
    logkeeper_testkit::conformance::run_live_move(&World::new(QUIET)).await;
}
