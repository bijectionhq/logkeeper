use logkeeper_testkit::RegisterFaults;
use std::sync::Arc;

use bytes::Bytes;
use logkeeper::Objects;
use logkeeper_contract::{
    Birth, EndCause, Ending, FeedKey, Head, HeadReads, HeadVersion, Lsn, Next, Refusal,
    RetireUnborn, RetireUnbornOutcome, Unknown, UnknownCause, WriteError,
};

use super::support::{Q, World, hot, hot_parts, members, rec, wake};

#[tokio::test]
async fn retirement_and_birth_compete_for_the_same_head_slot() {
    let world = World::new(Q);
    let child = world.db(18);
    let log = world.log(1);
    let other = world.log(2);
    let order = RetireUnborn {
        child: child.clone(),
        feed_key: FeedKey::for_database(child.db),
        reservation: [2; 32],
        decision: [3; 32],
    };
    let (birth, retire) = tokio::join!(
        log.birth(&child, Birth::empty(child.db, Bytes::from_static(b"root"))),
        other.retire_unborn(order.clone()),
    );
    match (birth, retire) {
        (Ok(born), Ok(RetireUnbornOutcome::Occupied(record))) => {
            assert_eq!(record.db, child);
            assert_eq!(record.version, born.version);
            assert_eq!(record.head, born.value);
        }
        (
            Err(WriteError::Definite(Refusal::RetiredUnborn { receipt })),
            Ok(RetireUnbornOutcome::RetiredUnborn(saved)),
        ) => {
            assert_eq!(*receipt, saved);
        }
        other => panic!("unexpected head race: {other:?}"),
    }
}

#[tokio::test]
async fn an_ambiguous_retirement_replays_the_receipt_and_fences_writes() {
    let world = World::new(Q);
    let child = world.db(19);
    let unused = world.db(20);
    let log = world.log(1);
    let order = RetireUnborn {
        child: child.clone(),
        feed_key: FeedKey::for_database(child.db),
        reservation: [2; 32],
        decision: [3; 32],
    };
    world.registers.fault(RegisterFaults {
        busy: 0,
        ambiguous: 1,
    });
    let receipt = order.receipt();
    let expected = RetireUnbornOutcome::RetiredUnborn(receipt.clone());
    assert_eq!(log.retire_unborn(order.clone()).await, Ok(expected.clone()));
    assert_eq!(
        world.log(2).retire_unborn(order.clone()).await,
        Ok(expected)
    );
    assert_eq!(
        log.retire_unborn(RetireUnborn {
            decision: [4; 32],
            ..order
        })
        .await,
        Err(Refusal::RetireUnbornConflict.into())
    );
    let retired = Refusal::RetiredUnborn {
        receipt: Box::new(receipt),
    };
    assert_eq!(log.head(&unused).await, Ok(None));
    assert_eq!(log.head(&child).await, Err(retired.clone()));
    assert_eq!(
        log.birth(&child, Birth::empty(child.db, Bytes::new()))
            .await,
        Err(retired.clone().into())
    );
    assert_eq!(
        log.set_annex(&child, HeadVersion(1), Bytes::new()).await,
        Err(retired.clone().into())
    );
    assert_eq!(
        log.seal(&child, HeadVersion(1), Next::Hot { checkpoint: None })
            .await,
        Err(retired.into())
    );
}

/// A register store whose every put answers `Ambiguous` without applying,
/// while reads pass through: a retirement's re-read then sees only what
/// another writer installed.
struct AmbiguousPuts(Arc<dyn Objects>);

impl Objects for AmbiguousPuts {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> logkeeper_contract::BoxFuture<
        'a,
        Result<Option<(Bytes, logkeeper::Tag)>, logkeeper::RegisterError>,
    > {
        self.0.get(key)
    }

    fn put_if<'a>(
        &'a self,
        _key: &'a str,
        _bytes: Bytes,
        _condition: logkeeper::Condition,
    ) -> logkeeper_contract::BoxFuture<'a, Result<logkeeper::Tag, logkeeper::RegisterError>> {
        Box::pin(async { Err(logkeeper::RegisterError::Ambiguous) })
    }
}

/// UNBORN-FENCE: the `Ambiguous` reply (not only `Lost`) settles by re-read,
/// and a different receipt or a born head in the slot never reads as this
/// retirement's success.
#[tokio::test]
async fn an_ambiguous_retirement_reply_with_a_different_receipt_is_a_conflict() {
    let world = World::new(Q);
    let child = world.db(21);
    let born = world.db(22);
    let ambiguous = world.log_over(1, Arc::new(AmbiguousPuts(world.registers.clone())));
    let other = world.log(2);
    let order = RetireUnborn {
        child: child.clone(),
        feed_key: FeedKey::for_database(child.db),
        reservation: [2; 32],
        decision: [3; 32],
    };
    let winner = order.receipt();
    assert_eq!(
        other.retire_unborn(order.clone()).await,
        Ok(RetireUnbornOutcome::RetiredUnborn(winner.clone()))
    );
    let loser = RetireUnborn {
        decision: [4; 32],
        ..order.clone()
    };
    assert_ne!(loser.receipt(), winner);
    assert_eq!(
        ambiguous.retire_unborn(loser).await,
        Err(Refusal::RetireUnbornConflict.into())
    );
    assert_eq!(
        ambiguous.retire_unborn(order).await,
        Ok(RetireUnbornOutcome::RetiredUnborn(winner))
    );

    let head = other
        .birth(&born, Birth::empty(born.db, Bytes::from_static(b"root")))
        .await
        .unwrap();
    let order = RetireUnborn {
        child: born.clone(),
        feed_key: FeedKey::for_database(born.db),
        reservation: [2; 32],
        decision: [3; 32],
    };
    match ambiguous.retire_unborn(order).await {
        Ok(RetireUnbornOutcome::Occupied(record)) => {
            assert_eq!(record.db, born);
            assert_eq!(record.version, head.version);
            assert_eq!(record.head, head.value);
        }
        other => panic!("an ambiguous retirement over a born head: {other:?}"),
    }
}

/// Q8: throttling is `Busy`, and an ambiguous put is settled by the nonce.
#[tokio::test(start_paused = true)]
async fn register_throttling_is_busy_and_ambiguity_is_settled() {
    let world = World::new(Q);
    let db = world.db(8);
    let log = world.log(1);
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    world.registers.fault(RegisterFaults {
        busy: 1,
        ambiguous: 0,
    });
    assert_eq!(
        log.seal(
            &db,
            cold.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(0),
                memo: Bytes::new(),
            })
        )
        .await,
        Err(WriteError::Definite(Refusal::Busy))
    );
    world.registers.fault(RegisterFaults {
        busy: 0,
        ambiguous: 1,
    });
    let ended = log
        .seal(
            &db,
            cold.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(0),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(
        ended.value,
        Head::End {
            cause: EndCause::Terminal { last: None, .. },
            ..
        }
    ));
    assert!(world.registers.keys()[0].starts_with("head/pool/"));
}

// ---- API-v1 §5.1: every Definite refusal changes nothing (c5) ----

/// A register store over `inner` with switchable faults: `fail_get` fails
/// every read (`RegisterError::Failed`); `ambiguous_put` answers every put
/// `Ambiguous` and from then on fails reads, so the nonce re-read cannot
/// settle it. `commit_ambiguous` controls whether the put takes effect.
struct FaultyRegisters {
    inner: Arc<dyn Objects>,
    fail_get: std::sync::atomic::AtomicBool,
    ambiguous_put: std::sync::atomic::AtomicBool,
    commit_ambiguous: std::sync::atomic::AtomicBool,
    put_tried: std::sync::atomic::AtomicBool,
}

impl FaultyRegisters {
    fn over(inner: Arc<dyn Objects>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            fail_get: Default::default(),
            ambiguous_put: Default::default(),
            commit_ambiguous: Default::default(),
            put_tried: Default::default(),
        })
    }
}

impl Objects for FaultyRegisters {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> logkeeper_contract::BoxFuture<
        'a,
        Result<Option<(Bytes, logkeeper::Tag)>, logkeeper::RegisterError>,
    > {
        use std::sync::atomic::Ordering::Relaxed;
        if self.fail_get.load(Relaxed)
            || (self.ambiguous_put.load(Relaxed) && self.put_tried.load(Relaxed))
        {
            return Box::pin(async { Err(logkeeper::RegisterError::Failed("unreachable".into())) });
        }
        self.inner.get(key)
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: logkeeper::Condition,
    ) -> logkeeper_contract::BoxFuture<'a, Result<logkeeper::Tag, logkeeper::RegisterError>> {
        use std::sync::atomic::Ordering::Relaxed;
        if self.ambiguous_put.load(Relaxed) {
            self.put_tried.store(true, Relaxed);
            if self.commit_ambiguous.load(Relaxed) {
                return Box::pin(async move {
                    self.inner.put_if(key, bytes, condition).await?;
                    Err(logkeeper::RegisterError::Ambiguous)
                });
            }
            return Box::pin(async { Err(logkeeper::RegisterError::Ambiguous) });
        }
        self.inner.put_if(key, bytes, condition)
    }
}

/// `Unreachable`, class D, the seal half: the register cannot be read, so the
/// seal refuses `Definite(Unreachable)` before sending anything to any
/// member: no keeper of the hot segment is fenced and the head is unchanged.
#[tokio::test(start_paused = true)]
async fn a_seal_whose_register_is_unreachable_sends_nothing() {
    let world = World::new(Q);
    let db = world.db(97);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    tokio::time::sleep(Q * 2).await;
    let registers = FaultyRegisters::over(world.registers.clone());
    registers
        .fail_get
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let sealer = world.log_over(2, registers);
    assert_eq!(
        sealer
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::Unreachable))
    );
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().is_fenced());
    }
    assert_eq!(writer.head(&db).await.unwrap(), Some(head));
}

/// API-v1 §5.3: a head CAS answered `Ambiguous` that the nonce re-read
/// cannot settle is `Unknown(Register)`. Reading the head afterwards
/// decides: still at `expected`, so nothing landed and the same seal is
/// safe to retry (the CAS admits one winner).
#[tokio::test(start_paused = true)]
async fn an_ambiguous_cas_that_never_settles_is_unknown() {
    use std::sync::atomic::Ordering::Relaxed;
    let world = World::new(Q);
    let db = world.db(98);
    let registers = FaultyRegisters::over(world.registers.clone());
    let writer = world.log_over(1, registers.clone());
    let cold = writer
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    registers.ambiguous_put.store(true, Relaxed);
    assert_eq!(
        writer
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Register
        }))
    );
    registers.ambiguous_put.store(false, Relaxed);
    registers.put_tried.store(false, Relaxed);
    let now = world.log(2).head(&db).await.unwrap().unwrap();
    assert_eq!(now, cold, "the ambiguous put never landed");
    let (woke, _writer) = hot_parts(
        writer
            .seal(&db, now.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(woke.version, HeadVersion(cold.version.0 + 1));
}

#[tokio::test(start_paused = true)]
async fn an_unknown_split_is_settled_by_the_committed_head() {
    use std::sync::atomic::Ordering::Relaxed;

    let world = World::new(Q);
    let db = world.db(99);
    let registers = FaultyRegisters::over(world.registers.clone());
    let log = world.log_over(1, registers.clone());
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    let ending = Ending::Split {
        expected_end: Lsn(0),
        successors: vec![(world.db(100), [0xa7; 32])],
    };
    let next = Next::End(ending.clone());
    registers.commit_ambiguous.store(true, Relaxed);
    registers.ambiguous_put.store(true, Relaxed);
    assert_eq!(
        log.seal(&db, cold.version, next.clone()).await,
        Err(WriteError::unknown(UnknownCause::Register))
    );
    let other = world.log(2);
    let observed = other.head(&db).await.unwrap().unwrap();
    assert!(ending.settled_by(&observed.value));
    assert_eq!(
        other.seal(&db, cold.version, next).await,
        Err(WriteError::Definite(Refusal::Ended {
            current: Box::new(observed)
        }))
    );
}
