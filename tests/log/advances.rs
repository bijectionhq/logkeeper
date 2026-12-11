use logkeeper::{KeeperPort, KeeperSet, Log, PortError};
use logkeeper_contract::{
    AdvanceStream, AdvanceVector, Birth, BoxFuture, FeedKeyRange, Heads, HeldAdvance, KeeperId, KeyDigest, Lsn,
    MAX_ADVANCE_HOLD_MS, Next, NoRoots, NodeId, OwnerCursor, PoolFeed, PoolId, Refusal, Scope,
};
use logkeeper_proto::{OwnerRefusal, OwnerReply, OwnerRequest};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use logkeeper_testkit::conformance::run_advances;
use std::sync::Arc;
use std::time::Duration;

use super::support::{Q, World, cell, pool, rec};

#[tokio::test(start_paused = true)]
async fn the_pool_feed_conforms() {
    run_advances(&World::new(Q)).await;
}

struct ReplyPort(SegReply);

impl KeeperPort for ReplyPort {
    fn key(&self) -> KeyDigest {
        [2; 32]
    }

    fn node(&self) -> NodeId {
        NodeId(2)
    }

    fn call(
        &self,
        _keeper: KeeperId,
        request: SegRequest,
    ) -> BoxFuture<'_, Result<SegReply, PortError>> {
        assert!(matches!(
            request,
            SegRequest::Owner(OwnerRequest::Read { .. })
        ));
        Box::pin(async { Ok(self.0.clone()) })
    }
}

#[tokio::test(start_paused = true)]
async fn the_pool_feed_rejects_bad_evidence_and_cursor_progress() {
    let world = World::new(Q);
    let log = world.log_in(1, pool());
    let db = World::db(&world, 1);
    let stream = AdvanceStream {
        scope: Scope {
            cell: cell(),
            pool: pool(),
        },
        birth: 1,
        range: FeedKeyRange::default(),
    };
    let cold = log
        .birth(&db, Birth::empty(db.db, bytes::Bytes::from_static(b"root")))
        .await
        .unwrap();
    let writer = log
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_parts()
        .1
        .unwrap();
    writer.send(Lsn(1), vec![rec(b"first")]).unwrap().await.unwrap();
    let members: Vec<_> = world
        .keepers
        .members()
        .iter()
        .map(|member| member.keeper)
        .collect();
    let owners = stream.owners(&members);
    let valid = log
        .advances(&stream, 1, &owners, None, &stream.range, 1)
        .await
        .unwrap();
    assert_eq!(valid.entries.len(), 1);
    let mut bad_signature = valid.clone();
    bad_signature.entries[0].advance.evidence.seal.signature.0[0] ^= 1;
    let mut bad_scope = valid.clone();
    bad_scope.entries[0].advance.evidence.db.pool =
        logkeeper_contract::PoolId::new("other").unwrap();
    let mut bad_cursor = valid.clone();
    bad_cursor.next.seq += 1;
    let mut bad_floor = valid.next.clone();
    bad_floor.stream.range.start = logkeeper_contract::FeedKey::new(b"other".to_vec()).unwrap();
    let replies = [bad_signature, bad_scope, bad_cursor]
        .into_iter()
        .map(|value| SegReply::Owner(OwnerReply::Page(value)))
        .chain([SegReply::Refused(SegRefusal::Owner(
            OwnerRefusal::CursorExpired { floor: bad_floor },
        ))]);
    for reply in replies {
        let client = Log::new(
            Arc::new(ReplyPort(reply)),
            world.registers.clone(),
            world.segment_keys.clone(),
            KeeperSet::new(world.keepers.members()),
            cell(),
            logkeeper_testkit::test_domain(),
            pool(),
            world.config.clone(),
            world.keepers.identities(),
            Arc::new(NoRoots),
        )
        .unwrap();
        assert_eq!(
            client
                .advances(&stream, 1, &owners, None, &stream.range, 1)
                .await,
            Err(Refusal::Corrupted)
        );
    }
}

/// Answers every held tail read with one reply, holding an `AdvanceElapsed`
/// for its whole bound as a keeper does, and records each bound.
struct HoldPort {
    reply: SegReply,
    bounds: std::sync::Mutex<Vec<u32>>,
}

impl KeeperPort for HoldPort {
    fn key(&self) -> KeyDigest {
        [2; 32]
    }

    fn node(&self) -> NodeId {
        NodeId(2)
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: SegRequest,
    ) -> BoxFuture<'_, Result<SegReply, PortError>> {
        let SegRequest::Owner(OwnerRequest::Tail {
            hold: Some(hold), ..
        }) = request
        else {
            panic!("expected a held tail read");
        };
        assert_eq!(
            keeper,
            KeeperId(1),
            "a held read is addressed to the cursor's owner"
        );
        assert!(hold.bounded());
        self.bounds.lock().unwrap().push(hold.bound_ms);
        Box::pin(async move {
            if self.reply == SegReply::Owner(OwnerReply::Elapsed) {
                tokio::time::sleep(Duration::from_millis(u64::from(hold.bound_ms))).await;
            }
            Ok(self.reply.clone())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_held_read_chains_bounded_holds_and_checks_the_owner_tail() {
    let world = World::new(Q);
    let client = |port: Arc<HoldPort>| {
        Log::new(
            port,
            world.registers.clone(),
            world.segment_keys.clone(),
            KeeperSet::new(world.keepers.members()),
            cell(),
            logkeeper_testkit::test_domain(),
            pool(),
            world.config.clone(),
            world.keepers.identities(),
            Arc::new(NoRoots),
        )
        .unwrap()
    };
    let stream = AdvanceStream {
        scope: Scope {
            cell: cell(),
            pool: pool(),
        },
        birth: 1,
        range: FeedKeyRange::default(),
    };
    let cursor = OwnerCursor {
        stream: stream.clone(),
        owner: KeeperId(1),
        generation: 5,
        seq: 3,
    };

    // A bound past the keeper's maximum is served by successive holds.
    let elapsed = Arc::new(HoldPort {
        reply: SegReply::Owner(OwnerReply::Elapsed),
        bounds: Default::default(),
    });
    let log = client(elapsed.clone());
    let started = tokio::time::Instant::now();
    assert_eq!(
        log.await_advance(1, &cursor, Duration::from_secs(50)).await,
        Ok(HeldAdvance::Elapsed)
    );
    assert!(started.elapsed() >= Duration::from_secs(50));
    assert_eq!(
        *elapsed.bounds.lock().unwrap(),
        vec![MAX_ADVANCE_HOLD_MS, MAX_ADVANCE_HOLD_MS, 10_000]
    );

    let advanced = OwnerCursor {
        seq: 4,
        ..cursor.clone()
    };
    let replaced = OwnerCursor {
        generation: 6,
        seq: 0,
        ..cursor.clone()
    };
    for (reply, expected) in [
        (
            SegReply::Owner(OwnerReply::Tail(advanced.clone())),
            Ok(HeldAdvance::Advanced { tail: advanced }),
        ),
        (
            SegReply::Owner(OwnerReply::Tail(replaced.clone())),
            Ok(HeldAdvance::Advanced { tail: replaced }),
        ),
        // A closed range answers its final tail even at the cursor.
        (
            SegReply::Owner(OwnerReply::Tail(cursor.clone())),
            Ok(HeldAdvance::Advanced {
                tail: cursor.clone(),
            }),
        ),
        (
            SegReply::Owner(OwnerReply::Tail(OwnerCursor {
                seq: 2,
                ..cursor.clone()
            })),
            Err(Refusal::Corrupted),
        ),
        (
            SegReply::Owner(OwnerReply::Tail(OwnerCursor {
                owner: KeeperId(2),
                ..cursor.clone()
            })),
            Err(Refusal::Corrupted),
        ),
        (SegReply::Refused(SegRefusal::Busy), Err(Refusal::Busy)),
        // A keeper's refusal is never corruption, and the feed owner's
        // `Malformed` is deterministic: never `Unreachable` (R88).
        (
            SegReply::Refused(SegRefusal::Malformed),
            Err(Refusal::Malformed),
        ),
    ] {
        let log = client(Arc::new(HoldPort {
            reply,
            bounds: Default::default(),
        }));
        assert_eq!(
            log.await_advance(1, &cursor, Duration::from_secs(5)).await,
            expected
        );
    }

    // Outside the log's cell (or in a reserved pool) the read is refused
    // before any call.
    for scope in [
        Scope {
            cell: logkeeper_contract::CellId::new("other-cell").unwrap(),
            pool: pool(),
        },
        Scope {
            cell: cell(),
            pool: PoolId::new(PoolId::KEEPERS).unwrap(),
        },
    ] {
        let foreign = OwnerCursor {
            stream: AdvanceStream {
                scope,
                ..stream.clone()
            },
            ..cursor.clone()
        };
        assert_eq!(
            log.await_advance(1, &foreign, Duration::from_secs(5)).await,
            Err(Refusal::NotInScope)
        );
    }
    assert_eq!(elapsed.bounds.lock().unwrap().len(), 3);

    // R88: another pool of the cell is sent to its owner, which decides the
    // storage domain from the certificate; its `NotInScope` is the answer.
    let across = OwnerCursor {
        stream: AdvanceStream {
            scope: Scope {
                cell: cell(),
                pool: PoolId::new("other").unwrap(),
            },
            ..stream
        },
        ..cursor
    };
    let refusing = Arc::new(HoldPort {
        reply: SegReply::Refused(SegRefusal::NotInScope),
        bounds: Default::default(),
    });
    assert_eq!(
        client(refusing.clone())
            .await_advance(1, &across, Duration::from_secs(5))
            .await,
        Err(Refusal::NotInScope)
    );
    assert_eq!(refusing.bounds.lock().unwrap().len(), 1);
}

/// Answers every owner-feed request with one reply, from any keeper.
struct AnyPort(SegReply);

impl KeeperPort for AnyPort {
    fn key(&self) -> KeyDigest {
        [2; 32]
    }

    fn node(&self) -> NodeId {
        NodeId(2)
    }

    fn call(
        &self,
        _keeper: KeeperId,
        request: SegRequest,
    ) -> BoxFuture<'_, Result<SegReply, PortError>> {
        assert!(matches!(request, SegRequest::Owner(_)));
        Box::pin(async { Ok(self.0.clone()) })
    }
}

fn answering(world: &World, reply: SegReply) -> Log {
    Log::new(
        Arc::new(AnyPort(reply)),
        world.registers.clone(),
        world.segment_keys.clone(),
        KeeperSet::new(world.keepers.members()),
        cell(),
        logkeeper_testkit::test_domain(),
        pool(),
        world.config.clone(),
        world.keepers.identities(),
        Arc::new(NoRoots),
    )
    .unwrap()
}

/// R88: another pool of the cell, whose owner decides its storage domain
/// from the reader's certificate.
fn other_pool_stream() -> (AdvanceStream, OwnerCursor) {
    let stream = AdvanceStream {
        scope: Scope {
            cell: cell(),
            pool: PoolId::new("other").unwrap(),
        },
        birth: 1,
        range: FeedKeyRange::default(),
    };
    let cursor = OwnerCursor {
        stream: stream.clone(),
        owner: KeeperId(1),
        generation: 1,
        seq: 0,
    };
    (stream, cursor)
}

/// Keeper refusals each path must answer as themselves, never `Corrupted`;
/// the owner's `Malformed` is the deterministic `Refusal::Malformed`, never
/// `Unreachable`.
fn refusals() -> [(SegReply, Refusal); 3] {
    [
        (
            SegReply::Refused(SegRefusal::NotInScope),
            Refusal::NotInScope,
        ),
        (SegReply::Refused(SegRefusal::NotFound), Refusal::NotFound),
        (
            SegReply::Refused(SegRefusal::Malformed),
            Refusal::Malformed,
        ),
    ]
}

#[tokio::test(start_paused = true)]
async fn an_owner_read_and_tail_answer_keeper_refusals_as_themselves() {
    let world = World::new(Q);
    let (stream, _) = other_pool_stream();
    let owners = [KeeperId(1)];
    for (reply, expected) in refusals() {
        let log = answering(&world, reply);
        assert_eq!(
            log.advances(&stream, 1, &owners, None, &stream.range, 1)
                .await
                .err(),
            Some(expected.clone()),
            "Read"
        );
        assert_eq!(
            log.advance_position(&stream, 1, &owners).await.err(),
            Some(expected),
            "Tail"
        );
    }
    // A reply the request never expects is corruption.
    let log = answering(&world, SegReply::Owner(OwnerReply::Elapsed));
    assert_eq!(
        log.advance_position(&stream, 1, &owners).await.err(),
        Some(Refusal::Corrupted)
    );
}

#[tokio::test(start_paused = true)]
async fn a_replay_answers_keeper_refusals_as_themselves() {
    let world = World::new(Q);
    let (stream, _) = other_pool_stream();
    let owners = [KeeperId(1)];
    let none = AdvanceVector::new();
    for (reply, expected) in refusals() {
        assert_eq!(
            answering(&world, reply)
                .replay_advances(&stream, 1, &owners, &stream.range, &none, &none, None, 10)
                .await
                .err(),
            Some(expected)
        );
    }
    // An expiry floor of another owner fails its check: corruption.
    let (_, mut floor) = other_pool_stream();
    floor.owner = KeeperId(9);
    let log = answering(
        &world,
        SegReply::Refused(SegRefusal::Owner(OwnerRefusal::CursorExpired { floor })),
    );
    assert_eq!(
        log.replay_advances(&stream, 1, &owners, &stream.range, &none, &none, None, 10)
            .await
            .err(),
        Some(Refusal::Corrupted)
    );
}

#[tokio::test(start_paused = true)]
async fn a_replay_cursor_answers_keeper_refusals_as_themselves() {
    let world = World::new(Q);
    let (_, cursor) = other_pool_stream();
    for (reply, expected) in refusals() {
        assert_eq!(
            answering(&world, reply)
                .advance_replay_vector(&cursor)
                .await
                .err(),
            Some(expected)
        );
    }
    // A floor not above the cursor fails its check: corruption.
    let log = answering(
        &world,
        SegReply::Refused(SegRefusal::Owner(OwnerRefusal::CursorExpired {
            floor: cursor.clone(),
        })),
    );
    assert_eq!(
        log.advance_replay_vector(&cursor).await.err(),
        Some(Refusal::Corrupted)
    );
}

#[tokio::test(start_paused = true)]
async fn routes_answer_keeper_refusals_as_themselves() {
    let world = World::new(Q);
    let interval = FeedKeyRange::default();
    for (reply, expected) in refusals() {
        assert_eq!(
            answering(&world, reply)
                .advance_routes(&interval, &[])
                .await
                .err(),
            Some(expected)
        );
    }
    let log = answering(&world, SegReply::Owner(OwnerReply::Elapsed));
    assert_eq!(
        log.advance_routes(&interval, &[]).await.err(),
        Some(Refusal::Corrupted)
    );
}
