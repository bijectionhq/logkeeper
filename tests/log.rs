//! The log over in-process keepers (`IDEAL.md` §0): the contract conformance
//! suite, per-segment keys, `D_seg` rolling, one `Checkpoint`, declared loss,
//! and keeper faults. An integration test because the in-process keepers come
//! from the dev-only `logkeeper-testkit`, which depends on this crate.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use logkeeper::KeeperPort;
use logkeeper_proto::{Event, SegReply, SegRequest};
use logkeeper::{MemoryRegisters, RegisterFaults, RegisterStore};
use logkeeper::{KeeperSet, Log, LogConfig};
use logkeeper_contract::Fresh;
use logkeeper_contract::{
    Answer, CellId, Checkpoint, DbId, DbRef, DurablePoint, EndCause, Ending, Feed,
    FenceCertificate, FetchedRoot, Head, HeadVersion, KeeperId, LossEvidence, ReadResult, Refusal,
    Unknown, UnknownCause, WriteError,
    Lsn, NO_ROOT, Next, NoRoots, NodeId, PoolId,
    Predecessor, Record, ResealFailed, RootBasis, RootFetch, Scope, Sealed, SegmentRef,
    SignedFenced, Versioned, Writer, fork_chain, root_digest,
};
use logkeeper_testkit::conformance::{LogHarness, run};
use logkeeper_testkit::{MemoryKeepers, MemorySegmentKeys};
use parking_lot::Mutex;

const Q: Duration = Duration::from_millis(1000);

#[derive(Default)]
struct TestRoots(Mutex<HashMap<(DbRef, [u8; 32]), FetchedRoot>>);

impl TestRoots {
    fn put(&self, bytes: Bytes, db: DbRef, through: Lsn, chain: [u8; 32], basis: RootBasis) {
        self.0.lock().insert(
            (db.clone(), root_digest(&bytes)),
            FetchedRoot {
                bytes,
                db,
                through,
                chain,
                basis,
            },
        );
    }
}

impl RootFetch for TestRoots {
    fn fetch_root(&self, parent: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0.lock().get(&(parent.clone(), *digest)).cloned()
    }
}

struct World {
    keepers: MemoryKeepers,
    registers: Arc<MemoryRegisters>,
    segment_keys: Arc<MemorySegmentKeys>,
    roots: Arc<TestRoots>,
    config: LogConfig,
}

fn cell() -> CellId {
    CellId::new("cell").unwrap()
}

fn pool() -> PoolId {
    PoolId::new("pool").unwrap()
}

fn key(n: u8) -> [u8; 32] {
    [n; 32]
}

impl World {
    fn new(quiet: Duration) -> Self {
        let keepers = MemoryKeepers::new(6, 3, u64::try_from(quiet.as_millis()).unwrap())
            .in_cell(cell())
            .unwrap();
        let mut config = LogConfig::new(quiet);
        config.call_timeout = Duration::from_millis(200);
        config.retries = 1;
        config.fresh_deadline = Duration::from_secs(3);
        Self {
            keepers,
            registers: Arc::new(MemoryRegisters::new()),
            segment_keys: Arc::new(MemorySegmentKeys::new()),
            roots: Arc::new(TestRoots::default()),
            config,
        }
    }

    /// `n` keepers over `zones` zones.
    fn with_keepers(quiet: Duration, n: u128, zones: u128) -> Self {
        let mut world = Self::new(quiet);
        world.keepers = MemoryKeepers::new(n, zones, u64::try_from(quiet.as_millis()).unwrap())
            .in_cell(cell())
            .unwrap();
        world
    }

    fn with_expiry(quiet: Duration, expiry: Duration) -> Self {
        let mut world = Self::new(quiet);
        world.keepers = MemoryKeepers::new(6, 3, u64::try_from(quiet.as_millis()).unwrap())
            .with_expiry(u64::try_from(expiry.as_millis()).unwrap())
            .unwrap()
            .in_cell(cell())
            .unwrap();
        world
    }

    /// Node `n`'s log in `pool`, over `roots` (fixed for its life).
    fn log_with(&self, n: u8, pool: PoolId, roots: Arc<dyn RootFetch>) -> Log {
        Log::new(
            self.keepers
                .port(key(n), NodeId(u128::from(n)), cell(), pool.clone()),
            self.registers.clone(),
            self.segment_keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            pool,
            self.config.clone(),
            self.keepers.identities(),
            roots,
        )
        .unwrap()
    }

    fn log_in(&self, n: u8, pool: PoolId) -> Log {
        self.log_with(n, pool, self.roots.clone())
    }

    fn log(&self, n: u8) -> Log {
        self.log_in(n, pool())
    }

    fn db(&self, n: u128) -> DbRef {
        DbRef {
            cell: cell(),
            pool: pool(),
            db: DbId(n),
        }
    }
}

impl LogHarness for World {
    type Log = Log;
    fn node_with(&self, n: u8, roots: Arc<dyn RootFetch>) -> Log {
        self.log_with(n, pool(), roots)
    }
    fn outsider(&self) -> Log {
        self.log_in(0xee, PoolId::new("elsewhere").unwrap())
    }
    fn db(&self, n: u128) -> DbRef {
        World::db(self, n)
    }
    fn quiet(&self) -> Duration {
        Q
    }
    fn key(&self, n: u8) -> [u8; 32] {
        key(n)
    }
    fn verifier(&self) -> Arc<dyn logkeeper_contract::IdentityVerifier> {
        self.keepers.identities()
    }
}

fn rec(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes))
}

fn hot(head: &Versioned<Head>) -> SegmentRef {
    match &head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
        other => panic!("expected hot, got {other:?}"),
    }
}

/// The head and the only writer a `seal(Next::Hot)` installed.
fn hot_parts(sealed: Sealed) -> (Versioned<Head>, Box<dyn Writer>) {
    match sealed.into_parts() {
        (head, Some(writer)) => (head, writer),
        (head, None) => panic!("expected a hot seal, got {head:?}"),
    }
}

/// Creates `db` and wakes it on `log`: the hot head and its only writer.
/// Keep the writer bound for as long as the segment must beacon.
async fn wake(log: &Log, db: &DbRef, _n: u8) -> (Versioned<Head>, Box<dyn Writer>) {
    let cold = log.create(db, Bytes::from_static(b"root")).await.unwrap();
    hot_parts(
        log.seal(db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    )
}

/// The head a seal installed, its writer (if any) dropped.
fn sealed_head(result: logkeeper_contract::WriteResult<Sealed>) -> Versioned<Head> {
    result.unwrap().into_head()
}

fn members(segment: &SegmentRef) -> Vec<KeeperId> {
    segment.genesis.members.iter().map(|m| m.keeper).collect()
}

#[tokio::test(start_paused = true)]
async fn the_log_conforms_to_the_contract() {
    run(&World::new(Q)).await;
}

/// A pool move: the database ends in `pool` naming `(pool-b, D)` as its
/// successor, and `pool-b` adopts `D` with the ended head's `Checkpoint`
/// basis (taken in `pool`). A checkpoint's database identity is its cell and
/// id; the pool is placement, so the adoption is accepted and the database
/// wakes and appends in its new pool. Another cell or database id is refused.
#[tokio::test(start_paused = true)]
async fn a_database_moved_to_another_pool_is_adopted_with_its_checkpoint() {
    let world = World::new(Q);
    let pool_b = PoolId::new("pool-b").unwrap();
    let db = world.db(40);
    let moved_db = DbRef {
        pool: pool_b.clone(),
        ..db.clone()
    };
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    let app = w
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    // RTDB parks before it moves: park at `E`, then end the cold head as a
    // move (its root and basis carry over).
    let parked = sealed_head(
        old.seal(
            &db,
            head.version,
            Next::Park {
                root: Bytes::from_static(b"r@2"),
                through: Lsn(2),
                chain: app.chain,
                last_masking: Lsn(0),
            },
        )
        .await,
    );
    let Head::Cold {
        root: parked_root,
        through: parked_through,
        chain: parked_chain,
        basis: parked_basis,
        ..
    } = parked.value.clone()
    else {
        panic!("expected a parked head, got {:?}", parked.value)
    };
    world.roots.put(
        parked_root,
        db.clone(),
        parked_through,
        parked_chain,
        parked_basis,
    );
    let ended = sealed_head(
        old.seal(
            &db,
            parked.version,
            Next::End(Ending::Moved {
                to: (pool_b.clone(), db.db),
                checkpoint: None,
            }),
        )
        .await,
    );
    let Head::End {
        end,
        root: Some(root),
        chain,
        basis: basis @ RootBasis::Checkpoint(_),
        cause: EndCause::Moved { .. },
        last_masking,
    } = ended.value.clone()
    else {
        panic!("expected an End with a Checkpoint basis, got {:?}", ended.value)
    };
    assert_eq!((end, chain), (Lsn(2), app.chain));
    assert_eq!(basis.checkpoint().unwrap().db, db, "the checkpoint names the old pool");
    world
        .roots
        .put(root.clone(), db.clone(), end, chain, basis.clone());

    let new = world.log_in(2, pool_b.clone());
    let verifier = world.keepers.identities();
    let adopted = Head::Cold {
        root: root.clone(),
        through: end,
        chain,
        basis: basis.clone(),
        last_masking,
    };
    // Another database id in the new pool, or the same id in another cell,
    // is not the checkpoint's database.
    let other_db = DbRef {
        db: DbId(41),
        ..moved_db.clone()
    };
    let other_cell = DbRef {
        cell: CellId::new("cell-b").unwrap(),
        ..moved_db.clone()
    };
    for other in [&other_db, &other_cell] {
        assert_eq!(
            adopted.check_basis(other, &*verifier, Some(world.roots.as_ref())),
            Err(Refusal::InvalidBasis)
        );
    }
    assert_eq!(
        new.adopt(
            &other_db,
            root.clone(),
            end,
            chain,
            basis.clone(),
            last_masking,
            ended.version
        )
        .await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );

    // The same database in the new pool is accepted.
    assert_eq!(
        adopted.check_basis(&moved_db, &*verifier, Some(world.roots.as_ref())),
        Ok(())
    );
    let cold = new
        .adopt(
            &moved_db,
            root.clone(),
            end,
            chain,
            basis.clone(),
            last_masking,
            ended.version,
        )
        .await
        .unwrap();
    assert_eq!(cold.version, HeadVersion(ended.version.0 + 1));
    let (woke, moved_writer) = hot_parts(
        new.seal(
            &moved_db,
            cold.version,
            Next::Hot {
                checkpoint: None,
            },
        )
        .await
        .unwrap(),
    );
    let segment = hot(&woke);
    assert_eq!(moved_writer.segment(), &segment);
    assert_eq!(segment.db(), &moved_db);
    assert_eq!(segment.genesis.base, Lsn(3));
    assert!(matches!(
        &segment.genesis.predecessor,
        Predecessor::Checkpoint(cp) if cp.db == db
    ));
    moved_writer.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
}

/// T1 and the empty loser: of two concurrent seals from one version,
/// exactly one CAS wins; the loser's prepared segment holds nothing and is
/// fenced; only the winner can append.
#[tokio::test(start_paused = true)]
async fn t1_exactly_one_of_two_concurrent_seals_wins_and_the_loser_is_empty() {
    let world = World::new(Q);
    for round in 0..16u128 {
        let db = world.db(1000 + round);
        let (a, b) = (world.log(1), world.log(2));
        let cold = a.create(&db, Bytes::from_static(b"r")).await.unwrap();
        let (ra, rb) = tokio::join!(
            a.seal(&db, cold.version, Next::Hot { checkpoint: None }),
            b.seal(&db, cold.version, Next::Hot { checkpoint: None }),
        );
        let (sealed, loser, winner_log) = match (ra, rb) {
            (Ok(sealed), Err(WriteError::Definite(Refusal::HeadMoved { .. }))) => (sealed, 2u8, a),
            (Err(WriteError::Definite(Refusal::HeadMoved { .. })), Ok(sealed)) => (sealed, 1u8, b),
            other => panic!("round {round}: exactly one seal must win: {other:?}"),
        };
        // Only the winner holds a writer: the loser's seal returned none.
        let (winner, winner_writer) = hot_parts(sealed);
        let segment = hot(&winner);
        assert_eq!(winner_log.head(&db).await.unwrap(), Some(winner.clone()));
        // Every other segment of this database is the loser's: empty, fenced.
        let losers: Vec<_> = world
            .keepers
            .all()
            .into_iter()
            .filter(|(_, id, _)| *id != segment.id)
            .filter(|(_, id, _)| world.keepers.db_of(*id) == Some(db.db))
            .collect();
        assert!(
            !losers.is_empty(),
            "round {round}: the loser prepared a segment"
        );
        for (keeper, id, state) in losers {
            assert_eq!(
                state.accepted,
                Lsn(0),
                "round {round}: loser {loser}'s segment {id} holds records at {keeper:?}"
            );
            assert!(
                state.fenced,
                "round {round}: the loser fenced its own segment"
            );
        }
        assert_eq!(
            winner_writer
                .append(Lsn(1), vec![rec(b"y")])
                .await
                .map(|a| a.end),
            Ok(Lsn(1))
        );
    }
}

/// A fence that reaches only a minority refuses: the head does not move,
/// nothing is truncated, and after the keepers return the recovered end is
/// the same.
#[tokio::test(start_paused = true)]
async fn a_fence_on_a_surviving_minority_refuses() {
    let world = World::new(Q);
    let db = world.db(1);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.append(Lsn(1), vec![rec(b"a"), rec(b"b"), rec(b"c")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    assert_eq!(other.fence(&segment).await, Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })));
    assert_eq!(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers }))
    );
    assert_eq!(writer.fence(&segment).await, Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })));
    let still = writer.head(&db).await.unwrap().unwrap();
    assert_eq!(still, head, "the head must not move");
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(3),
        "nothing truncated"
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    tokio::time::sleep(Q * 2).await;
    let (moved, _w2) = hot_parts(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let successor = hot(&moved);
    assert_eq!(
        successor.genesis.base,
        Lsn(4),
        "the same E = 3 as before the outage"
    );
    assert!(matches!(
        successor.genesis.predecessor,
        Predecessor::Segment { end: Lsn(3), .. }
    ));
}

/// Two of three keepers lost before a flush is a declared loss: the one
/// CAS without a quorum fence, recorded as `End{lost}`.
#[tokio::test(start_paused = true)]
async fn losing_two_keepers_is_a_declared_loss() {
    let world = World::new(Q);
    let db = world.db(2);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[0]);
    world.keepers.stop(m[1]);
    assert_eq!(
        writer
            .seal(
                &db,
                head.version,
                Next::End(Ending::Terminal {
                    expected_end: Lsn(1),
                    memo: Bytes::new(),
                })
            )
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })),
        "without the declaration a minority fence refuses"
    );
    let lost = |evidence| {
        Next::End(Ending::Lost {
            evidence,
            durable: None,
            successor: Some((pool(), DbId(3))),
        })
    };
    let named = |keepers: &[KeeperId]| LossEvidence {
        keepers: keepers.to_vec(),
        statement: Bytes::from_static(b"terminated"),
    };
    // (A loss without evidence is no longer expressible: `Ending::Lost` requires it.)
    for evidence in [named(&m[..1]), named(&[m[0], m[0]])] {
        assert_eq!(
            writer.seal(&db, head.version, lost(evidence)).await,
            Err(WriteError::Definite(Refusal::UnprovenLoss)),
            "a declared loss needs evidence naming two members"
        );
    }
    let ended = writer
        .seal(&db, head.version, lost(named(&m[..2])))
        .await
        .unwrap()
        .into_head();
    let Head::End {
        cause: EndCause::Lost { .. },
        end: Lsn(0),
        chain,
        basis,
        ..
    } = ended.value.clone()
    else {
        panic!("expected a declared loss, got {:?}", ended.value)
    };
    // Design Partner Ruling 5: created database lost before any flush retains
    // its birth basis (`DurablePoint::Empty`).
    assert!(matches!(
        &basis,
        RootBasis::Lost {
            durable: DurablePoint::Empty,
            evidence,
        } if evidence.keepers == m[..2]
    ));
    assert_eq!(
        ended
            .value
            .check_basis(&db, &*world.keepers.identities(), Some(world.roots.as_ref())),
        Ok(())
    );
    let successor = world.db(3);
    writer
        .adopt(
            &successor,
            Bytes::from_static(b"r"),
            Lsn(0),
            chain,
            basis,
            Lsn(0),
            HeadVersion(0),
        )
        .await
        .unwrap();
}

/// Design Partner Ruling 5: a declared loss keeps the newest durable flush
/// checkpoint (`Checkpoint`), or—if never flushed—the database's birth basis
/// (`Empty` or `Fork`). Forged checkpoints are refused before anything is fenced.
#[tokio::test(start_paused = true)]
async fn a_declared_loss_keeps_the_newest_durable_checkpoint_or_fork_birth() {
    let world = World::new(Q);
    let db = world.db(2);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let records = [rec(b"a"), rec(b"b"), rec(b"c"), rec(b"d")];
    let a1 = w
        .append(Lsn(1), records[..2].to_vec())
        .await
        .unwrap();
    let a2 = w
        .append(Lsn(3), records[2..3].to_vec())
        .await
        .unwrap();
    let r = Lsn(3);
    let chain = a2.chain;
    let root = Bytes::from_static(b"root@3");
    let cp = w
        .checkpoint(r, root_digest(&root), Lsn(0))
        .unwrap();
    assert_eq!((cp.through, cp.chain), (r, chain));
    world.roots.put(
        root.clone(),
        db.clone(),
        r,
        chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    assert_eq!(
        w.checkpoint(Lsn(1), root_digest(&root), Lsn(0)),
        Err(Refusal::NotFound),
        "1 is no batch end"
    );
    // Acknowledged above the root, then two keepers are lost.
    w
        .append(Lsn(4), records[3..].to_vec())
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[0]);
    world.keepers.stop(m[1]);
    let evidence = LossEvidence {
        keepers: m[..2].to_vec(),
        statement: Bytes::from_static(b"terminated"),
    };
    // The durable checkpoint is verified against its fetched root, whose
    // bytes become the ended head's root.
    let declare = |durable: Option<Checkpoint>| {
        Next::End(Ending::Lost {
            evidence: evidence.clone(),
            durable,
            successor: Some((pool(), DbId(3))),
        })
    };
    let mut bad_chain = cp.clone();
    bad_chain.chain = [7; 32];
    let mut wrong_key = cp.clone();
    wrong_key.evidence = logkeeper_contract::CheckpointEvidence::Committed {
        genesis: segment.genesis.header(),
        batch_seal: logkeeper::sign_seal(
            &logkeeper_contract::Signer::from_seed(&[9; 32]),
            segment.id,
            r,
            chain,
            r,
        ),
    };
    let mut wrong_through = cp.clone();
    wrong_through.through = Lsn(2);
    wrong_through.chain = a1.chain;
    for entry in [bad_chain, wrong_key, wrong_through] {
        assert_eq!(
            writer
                .seal(&db, head.version, declare(Some(entry)))
                .await,
            Err(WriteError::Definite(Refusal::InvalidBasis))
        );
    }
    // (A caller-given root beside `durable`, and a durable checkpoint without
    // a declared loss, are no longer expressible: the root is the one
    // `durable`'s verification fetched, and `durable` exists only in `Lost`.)
    let ended = writer
        .seal(&db, head.version, declare(Some(cp.clone())))
        .await
        .unwrap()
        .into_head();
    let Head::End {
        cause: EndCause::Lost { .. },
        end,
        chain: ended_chain,
        basis,
        root: Some(ended_root),
        ..
    } = ended.value.clone()
    else {
        panic!("expected a declared loss, got {:?}", ended.value)
    };
    assert_eq!((end, ended_chain, ended_root), (r, chain, root.clone()));
    assert_eq!(ended.value.recorded(), r);
    assert_eq!(
        ended
            .value
            .check_basis(&db, &*world.keepers.identities(), Some(world.roots.as_ref())),
        Ok(())
    );
    // The successor adopts the durable checkpoint root.
    let mut succ_basis = basis;
    if let RootBasis::Lost {
        durable: DurablePoint::Checkpoint(ref mut inner),
        ..
    } = succ_basis
    {
        // Same-db adoption check: `check_basis` verifies `cp.db.same_database(db)`; for a
        // cross-db fork child test, adopt a fork child from `cp`, wake it, lose
        // 2 keepers without flushing, and verify Ruling 5 keeps `DurablePoint::Fork`.
        assert_eq!(inner.db, db);
    }
    let child_db = world.db(3);
    let child_root = Bytes::from_static(b"child-fork-root");
    let child_cold = writer
        .adopt(
            &child_db,
            child_root.clone(),
            Lsn(2),
            fork_chain(&cp, Lsn(2)),
            RootBasis::Fork {
                parent: Box::new(cp.clone()),
                cap: Lsn(2),
            },
            Lsn(0),
            HeadVersion(0),
        )
        .await
        .unwrap();
    // Restart stopped keepers so child can wake onto fresh members.
    world.keepers.restart(m[0]);
    world.keepers.restart(m[1]);
    let (child_hot, child_w) = hot_parts(
        writer
            .seal(
                &child_db,
                child_cold.version,
                Next::Hot {
                    checkpoint: None,
                },
            )
            .await
            .unwrap(),
    );
    let child_seg = hot(&child_hot);
    child_w
        .append(Lsn(3), vec![rec(b"unflushed")])
        .await
        .unwrap();
    let cm = members(&child_seg);
    world.keepers.stop(cm[0]);
    world.keepers.stop(cm[1]);
    let child_lost = writer
        .seal(
            &child_db,
            child_hot.version,
            Next::End(Ending::Lost {
                evidence: LossEvidence {
                    keepers: cm[..2].to_vec(),
                    statement: Bytes::from_static(b"two-az-loss"),
                },
                durable: None,
                successor: None,
            }),
        )
        .await
        .unwrap()
        .into_head();
    let Head::End {
        cause: EndCause::Lost { successor: None },
        end: child_end,
        basis: child_basis,
        ..
    } = child_lost.value.clone()
    else {
        panic!("expected lost fork child, got {:?}", child_lost.value);
    };
    assert_eq!(child_end, Lsn(2));
    assert!(matches!(
        child_basis,
        RootBasis::Lost {
            durable: DurablePoint::Fork { cap: Lsn(2), .. },
            ..
        }
    ));
    assert_eq!(
        child_lost.value.check_basis(
            &child_db,
            &*world.keepers.identities(),
            Some(world.roots.as_ref())
        ),
        Ok(())
    );
}

/// API-v1 §5.1 (`FormatUnsupported`, class D): a head record of another
/// format is refused before any fence. The hot segment's keepers are not
/// fenced and the register keeps its bytes.
#[tokio::test(start_paused = true)]
async fn a_head_of_another_format_is_refused_before_any_fence() {
    use logkeeper::{Condition, RegisterStore, head_key};
    let world = World::new(Q);
    let db = world.db(46);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    // Rewrite the register under the previous head format's tag.
    let key = head_key(&db);
    let (bytes, tag) = world.registers.get(&key).await.unwrap().unwrap();
    let mut old = b"logkeeper/head/v13\0".to_vec();
    old.extend_from_slice(&bytes[logkeeper_contract::HEAD_TAG.len()..]);
    world
        .registers
        .put(&key, Bytes::from(old.clone()), Condition::Matches(tag))
        .await
        .unwrap();
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    assert_eq!(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::FormatUnsupported))
    );
    for keeper in members(&segment) {
        assert!(
            !world.keepers.state(keeper, segment.id).unwrap().fenced,
            "{keeper:?} was fenced"
        );
    }
    let (after, _) = world.registers.get(&key).await.unwrap().unwrap();
    assert_eq!(after.as_ref(), old.as_slice(), "the register is unchanged");
}

#[tokio::test]
async fn a_stripped_or_minority_head_is_refused_by_the_wake_path() {
    use logkeeper::{Condition, RegisterStore, head_key};
    use logkeeper_contract::{CheckpointEvidence, HeadRecord, HeadVersion};
    let world = World::new(Q);
    let writer = world.log(1);
    let plant = |db: &DbRef, head: Head| {
        let record = HeadRecord {
            db: db.clone(),
            version: HeadVersion(1),
            nonce: 7,
            head,
        };
        let registers = world.registers.clone();
        async move {
            registers
                .put(
                    &head_key(&record.db),
                    Bytes::from(record.bytes()),
                    Condition::Absent,
                )
                .await
                .unwrap();
        }
    };
    let db = world.db(40);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let a1 = w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let chain = a1.chain;
    let parked = writer
        .seal(
            &db,
            head.version,
            Next::Park {
                root: Bytes::from_static(b"r@1"),
                through: Lsn(1),
                chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    let Head::Cold { basis, .. } = parked.value.clone() else {
        panic!()
    };
    let RootBasis::Checkpoint(ref cp) = basis else {
        panic!()
    };
    let CheckpointEvidence::Sealed {
        ref fence_certificate,
        ..
    } = cp.evidence
    else {
        panic!()
    };
    let mut minority = fence_certificate.clone();
    minority.replies.truncate(1);
    let minority_cp = |target_db: &DbRef| {
        let mut c = (**cp).clone();
        c.db = target_db.clone();
        if let CheckpointEvidence::Sealed {
            genesis,
            fence_certificate,
        } = &mut c.evidence
        {
            genesis.db = target_db.clone();
            *fence_certificate = minority.clone();
        }
        RootBasis::Checkpoint(Box::new(c))
    };
    let cold = |basis| Head::Cold {
        root: Bytes::from_static(b"r@1"),
        through: Lsn(1),
        chain,
        basis,
        last_masking: Lsn(0),
    };
    let target0 = world.db(41);
    plant(&target0, cold(RootBasis::Empty)).await;
    let cur0 = writer.head(&target0).await.unwrap().unwrap();
    assert_eq!(
        writer
            .seal(
                &target0,
                cur0.version,
                Next::Hot { checkpoint: None }
            )
            .await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    let target1 = world.db(42);
    plant(&target1, cold(minority_cp(&target1))).await;
    let cur1 = writer.head(&target1).await.unwrap().unwrap();
    assert_eq!(
        writer
            .seal(
                &target1,
                cur1.version,
                Next::Hot { checkpoint: None }
            )
            .await,
        Err(WriteError::Definite(Refusal::InvalidFence))
    );

    let end = |basis, cause| Head::End {
        end: Lsn(1),
        root: Some(Bytes::from_static(b"r@1")),
        chain,
        basis,
        cause,
        last_masking: Lsn(0),
    };
    let terminal = || EndCause::Terminal {
        last: None,
        memo: Bytes::new(),
    };
    assert_eq!(
        end(minority_cp(&db), terminal()).check_basis(&db, &*world.keepers.identities(), None),
        Err(Refusal::InvalidFence)
    );
    // A `Lost` cause over a basis that is not `Lost`.
    assert_eq!(
        end(basis.clone(), EndCause::Lost { successor: None })
            .check_basis(&db, &*world.keepers.identities(), None),
        Err(Refusal::UnprovenLoss)
    );
    assert_eq!(
        end(basis, terminal()).check_basis(&db, &*world.keepers.identities(), None),
        Ok(())
    );
}

/// T2: a reader never answers a target that is not committed. A record
/// accepted by one keeper only (the writer then dies) is never served;
/// after a failover the reader answers on the new head.
#[tokio::test(start_paused = true)]
async fn t2_a_reader_never_answers_an_uncommitted_target() {
    let world = World::new(Q);
    let db = world.db(3);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"only-one")])
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(2)
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    // The writer dies: its handle (which keeps its log alive) and its log.
    drop(w);
    drop(writer);

    let reader = world.log(3);
    for _ in 0..8 {
        let query = reader.query(&segment).await.unwrap();
        assert!(!query.fenced);
        if query.target == Lsn(2) {
            assert!(!query.committed(), "target 2 is not committed: {query:?}");
            assert_eq!(query.answerable(Lsn(2)), Answer::Requery);
        }
    }
    match reader.fresh(&db).await {
        Err(Refusal::Unreachable) => {}
        Ok(Fresh::Hot { query, .. }) => {
            assert!(
                query.target <= Lsn(1),
                "answered an uncommitted target: {query:?}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    // Failover: after q of silence another node seals.
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    let current = other.head(&db).await.unwrap().unwrap();
    let (moved, _w2) = hot_parts(
        other
            .seal(&db, current.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let recorded = hot(&moved).genesis.predecessor_end();
    assert!(
        recorded == Lsn(1) || recorded == Lsn(2),
        "E covers the commit: {recorded:?}"
    );
    // The old segment is fenced at a quorum: a query of it says so.
    assert!(reader.query(&segment).await.unwrap().fenced);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot {
            segment: now,
            query,
            ..
        } => {
            assert_eq!(now, hot(&moved));
            assert_eq!(query.target, recorded);
        }
        other => panic!("unexpected {other:?}"),
    }
    let page = reader.read(&segment, Lsn(1), 10).await.unwrap();
    assert!(page.sealed);
    assert_eq!(page.committed, recorded);
    assert_eq!(page.records.len() as u64, recorded.0);
}

/// T2(i): each fresh read sends its own query round after it was invoked;
/// no read reuses an earlier round. An ack that lands between two reads is
/// seen by the second, concurrent or not.
#[tokio::test(start_paused = true)]
async fn t2_a_read_after_an_ack_sees_it() {
    let world = World::new(Q);
    let db = world.db(8);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let reader = world.log(2);
    let target = |fresh: ReadResult<Fresh>| match fresh {
        Ok(Fresh::Hot { query, .. }) => query.target,
        other => panic!("expected a hot read, got {other:?}"),
    };
    assert_eq!(target(reader.fresh(&db).await), Lsn(1));
    // The ack lands between the two reads.
    w.append(Lsn(2), vec![rec(b"b")]).await.unwrap();
    assert_eq!(target(reader.fresh(&db).await), Lsn(2));
    // Concurrent reads invoked after the ack all see it.
    w.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
    let (x, y) = tokio::join!(reader.fresh(&db), reader.fresh(&db));
    assert!(target(x) >= Lsn(3) && target(y) >= Lsn(3));
}

/// T2: a reader holding a cached `Hot` restarts when a responder is
/// fenced: after a seal it re-reads the head.
#[tokio::test(start_paused = true)]
async fn t2_a_fenced_quorum_sends_the_reader_back_to_the_head() {
    let world = World::new(Q);
    let db = world.db(4);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let reader = world.log(3);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!(query.target, Lsn(1)),
        other => panic!("unexpected {other:?}"),
    }
    let (moved, w_next) = hot_parts(
        writer
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let query = reader.query(&segment).await.unwrap();
    assert!(query.fenced);
    assert_eq!(query.answerable(Lsn(1)), Answer::Reread);
    let successor = hot(&moved);
    w_next
        .append(Lsn(2), vec![rec(b"b")])
        .await
        .unwrap();
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { segment, query, .. } => {
            assert_eq!(segment, successor);
            assert_eq!(query.target, Lsn(2));
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Q1: a fencer fences one of three keepers and dies. Readers answer from
/// the all-unfenced quorum; the writer's next append sees `Fenced`, it
/// self-seals, and both writes and reads go on.
#[tokio::test(start_paused = true)]
async fn partial_fence_liveness_writer_self_seals_and_readers_answer() {
    let world = World::new(Q);
    let db = world.db(5);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    // The writer is cut off from m0 long enough to look silent there.
    world.keepers.cut(key(1), m[0], true);
    tokio::time::sleep(Q * 2).await;
    // A fencer reaches m0 alone, then dies.
    let fencer = world.keepers.port(key(9), NodeId(9), cell(), pool());
    let reply = fencer
        .call(
            m[0],
            SegRequest::Fence {
                segment: segment.id,
            },
        )
        .await
        .unwrap();
    assert!(matches!(reply, SegReply::Fenced(_)));
    drop(fencer);
    world.keepers.cut(key(1), m[0], false);

    // Under the single reader rule, any fenced responder in the quorum makes
    // the query fenced immediately; the writer's next append sees `Fenced` from
    // m0, it self-seals onto a new segment, and both writes and reads go on.
    let reader = world.log(3);
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(w.needs_reseal());
    assert_eq!(
        w.append(Lsn(3), vec![rec(b"c")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    // Self-seal: fence as writer, recover, new members, CAS.
    let w_next = w.reseal(None).await.unwrap();
    let successor = w_next.segment().clone();
    assert_eq!(successor.genesis.base, Lsn(3));
    assert_eq!(
        w_next
            .append(Lsn(3), vec![rec(b"c")])
            .await
            .map(|a| a.end),
        Ok(Lsn(3))
    );
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { segment, query, .. } => {
            assert_eq!(segment, successor);
            assert_eq!(query.target, Lsn(3));
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Q3: park needs `through == E` exactly. An append that timed out after
/// one keeper accepted it is adopted by recovery, so the park refuses with
/// `TailBeyondRoot{end}`; the caller folds the extra tail and retries.
#[tokio::test(start_paused = true)]
async fn park_refuses_a_root_below_the_adopted_tail() {
    let world = World::new(Q);
    let db = world.db(6);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"timed-out")])
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    let chain = world.keepers.state(m[0], segment.id).unwrap().tip.unwrap().chain;
    let park = |through| Next::Park {
        root: Bytes::from_static(b"root@1"),
        through: Lsn(through),
        chain,
        last_masking: Lsn(0),
    };
    assert_eq!(
        writer.seal(&db, head.version, park(1)).await,
        Err(WriteError::Definite(Refusal::TailBeyondRoot { end: Lsn(2) }))
    );
    let parked = writer.seal(&db, head.version, park(2)).await.unwrap().into_head();
    assert!(matches!(
        parked.value,
        Head::Cold {
            through: Lsn(2),
            ..
        }
    ));
}

/// Q9: an idle writer beacons every `q/3`, so one dropped beacon never
/// makes it look silent: a non-writer fence keeps refusing.
#[tokio::test(start_paused = true)]
async fn one_dropped_beacon_does_not_let_a_fence_in() {
    let quiet = Duration::from_millis(300);
    let world = World::new(quiet);
    let db = world.db(7);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    // One beacon round (one message per member) is lost.
    world.keepers.drop_beacons(3);
    let other = world.log(2);
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        match other.fence(&segment).await {
            Err(WriteError::Definite(Refusal::NotSilent { .. })) => {}
            other => panic!("a live writer looked silent: {other:?}"),
        }
    }
    assert!(!w.needs_reseal());
}

#[test]
fn the_beacon_interval_is_bounded_by_q_and_the_delay() {
    let mut config = LogConfig::new(Duration::from_millis(300));
    assert_eq!(config.beacon_interval, Duration::from_millis(100));
    assert!(config.validate().is_ok());
    config.delay_bound = Duration::from_millis(150);
    assert!(config.validate().is_err(), "2 · 100 + 150 > 300");
}

/// Q8: throttling is `Busy`, and an ambiguous put is settled by the nonce.
#[tokio::test(start_paused = true)]
async fn register_throttling_is_busy_and_ambiguity_is_settled() {
    let world = World::new(Q);
    let db = world.db(8);
    let log = world.log(1);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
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

/// A reader with no memory of the seals finds a sealed segment's recorded
/// end by walking predecessors from the head.
#[tokio::test(start_paused = true)]
async fn reads_of_old_segments_stop_at_the_recorded_end() {
    let world = World::new(Q);
    let db = world.db(9);
    let writer = world.log(1);
    let (first, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&first);
    w1
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let (second, w2) = hot_parts(
        writer
            .seal(&db, first.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let s2 = hot(&second);
    w2.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
    let (third, _w3) = hot_parts(
        writer
            .seal(&db, second.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let reader = world.log(5);
    let page = reader.read(&s1, Lsn(1), 10).await.unwrap();
    assert!(page.sealed);
    assert_eq!(page.committed, Lsn(2));
    assert_eq!(page.records.len(), 2);
    let page = reader.read(&s2, Lsn(1), 10).await.unwrap();
    assert_eq!((page.committed, page.records.len()), (Lsn(3), 1));
    assert_eq!(hot(&third).genesis.base, Lsn(4));
}

/// Step 0: tail re-replication copies only what the writer signed. A
/// malicious in-scope repairer offering a forged record, or a genuine
/// record with its masking bit flipped, is refused; an honest seal then
/// recovers the writer's own records.
#[tokio::test(start_paused = true)]
async fn a_malicious_repairer_cannot_inject_records() {
    let world = World::new(Q);
    let db = world.db(40);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[2]);
    w
        .append(Lsn(3), vec![rec(b"c")])
        .await
        .unwrap();
    drop(w);
    drop(writer);
    // Let the writer's lane to the stopped member give up first.
    tokio::time::sleep(Q).await;
    world.keepers.restart(m[2]);
    tokio::time::sleep(Q * 2).await;

    let genuine = world.keepers.state(m[0], segment.id).unwrap().tip.unwrap();
    assert_eq!(genuine.last, Lsn(3));
    let attacker = world.keepers.port(key(9), NodeId(9), cell(), pool());
    assert!(matches!(
        attacker
            .call(
                m[2],
                SegRequest::Fence {
                    segment: segment.id
                }
            )
            .await,
        Ok(SegReply::Fenced(_))
    ));
    let repair = |record: Record| SegRequest::Repair {
        segment: segment.id,
        at: Lsn(3),
        records: vec![record],
        seals: vec![genuine],
    };
    // The writer's own sealed record at 3, as a member holds it.
    let Ok(SegReply::Records { records, .. }) = attacker
        .call(
            m[0],
            SegRequest::Read {
                segment: segment.id,
                from: Lsn(3),
                max: 1,
            },
        )
        .await
    else {
        panic!("a read of the genuine record")
    };
    let genuine_record = records[0].1.clone();
    assert!(!genuine_record.masking && genuine_record.masking_matches_sealed());
    // Its masking bit flipped alone: the bit disagrees with the sealed bytes'
    // leading byte, refused before any chain check.
    let mut flipped = genuine_record.clone();
    flipped.masking = true;
    assert_eq!(
        attacker.call(m[2], repair(flipped)).await,
        Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Malformed))
    );
    // Flipped consistently (bit and leading byte): the leaf, so the chain,
    // no longer meets the writer's seal.
    let mut bytes = genuine_record.bytes.to_vec();
    bytes[0] = 1;
    let relabelled = Record::sealed(bytes).unwrap();
    assert!(relabelled.masking);
    for forged in [logkeeper_testkit::sealed_fixture(false, b"evil"), relabelled] {
        assert_eq!(
            attacker.call(m[2], repair(forged)).await,
            Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Forged))
        );
    }
    assert_eq!(
        world.keepers.state(m[2], segment.id).unwrap().accepted,
        Lsn(2)
    );

    // An honest seal recovers E = 3 with the writer's own record.
    let other = world.log(2);
    let moved = other
        .seal(&db, head.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_head();
    assert_eq!(hot(&moved).genesis.base, Lsn(4));
    let page = other.read(&segment, Lsn(1), 16).await.unwrap();
    assert_eq!(
        page.records.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
        vec![rec(b"a"), rec(b"b"), rec(b"c")]
    );
}

/// Step 0: the new writer checks the recorded end against what the old
/// writer signed and what the fence quorum signed. A genesis whose `E` is
/// below its fence certificate's max `accepted`, whose certificate carries
/// a forged keeper signature or fewer than a quorum, whose `E` is below a
/// commit index the old writer signed, or whose `E` is not bound to the old
/// writer's seal there, is refused before the new writer appends.
#[tokio::test(start_paused = true)]
async fn a_successor_below_a_signed_commit_is_refused_by_the_new_writer() {
    let world = World::new(Q);
    let db = world.db(41);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    for (at, bytes) in [(1, b"a"), (2, b"b"), (3, b"c")] {
        w
            .append(Lsn(at), vec![rec(bytes)])
            .await
            .unwrap();
    }
    // A beacon carries the signed commit index 3.
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(w);
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let m = members(&segment);
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().commit,
        Lsn(3)
    );

    let sealer = world.log(2);
    let certificate = sealer.fence(&segment).await.unwrap();
    assert_eq!(certificate.end().map(|(end, _)| end), Some(Lsn(3)));
    assert_eq!(
        certificate
            .check(&segment, &*world.keepers.identities())
            .map(|(end, _, quorum)| (end, quorum)),
        Ok((Lsn(3), true))
    );
    let port = world.keepers.port(key(2), NodeId(2), cell(), pool());
    let Ok(SegReply::Records { seals, .. }) = port
        .call(
            m[0],
            SegRequest::Read {
                segment: segment.id,
                from: Lsn(1),
                max: 16,
            },
        )
        .await
    else {
        panic!("a read of the predecessor")
    };
    let seal_at = |p: u64| *seals.iter().find(|s| s.last == Lsn(p)).unwrap();
    let with_fence = |end: u64,
                      seal: logkeeper_contract::BatchSeal,
                      fence: FenceCertificate| {
        let mut genesis = hot(&head).genesis;
        genesis.base = Lsn(end + 1);
        genesis.nonce += 1;
        genesis.predecessor = Predecessor::Segment {
            id: segment.id,
            base: segment.genesis.base,
            end: Lsn(end),
            members: segment.genesis.members.clone(),
            chain: seal.chain,
            seal: Some(seal),
            fence,
            checkpoint: None,
        };
        genesis
    };
    let successor = |end: u64, seal| with_fence(end, seal, certificate.clone());
    // A buggy fencer's E = 1, below the certificate's max 3: refused.
    assert_eq!(
        sealer.admit_successor(&successor(1, seal_at(1)), &segment).await,
        Err(Refusal::InvalidFence)
    );
    // A forged keeper signature, or fewer than a quorum: refused.
    let mut forged = certificate.clone();
    forged.replies[0].signature.signature[0] ^= 1;
    assert_eq!(
        sealer.admit_successor(&with_fence(3, seal_at(3), forged), &segment).await,
        Err(Refusal::InvalidFence)
    );
    // A reply signed by a key the cell CA never issued for that keeper.
    let mut impostor = certificate.clone();
    impostor.replies[0] = SignedFenced::sign(
        &logkeeper_testkit::TestIdentities::untrusted(impostor.replies[0].keeper, 9),
        segment.id,
        Lsn(3),
        seal_at(3).chain,
        impostor.replies[0].at_ms,
    )
    .unwrap();
    assert_eq!(
        sealer.admit_successor(&with_fence(3, seal_at(3), impostor), &segment).await,
        Err(Refusal::InvalidFence)
    );
    let mut minority = certificate.clone();
    minority.replies.truncate(1);
    assert_eq!(
        sealer.admit_successor(&with_fence(3, seal_at(3), minority), &segment).await,
        Err(Refusal::InvalidFence)
    );
    // Keepers that signed `accepted = 1` (they lost the tail): the
    // certificate admits E = 1, but the old writer signed commit 3.
    let lost_tail = FenceCertificate {
        replies: m[..2]
            .iter()
            .map(|k| {
                SignedFenced::sign(
                    &world.keepers.identities().issue(*k),
                    segment.id,
                    Lsn(1),
                    seal_at(1).chain,
                    1_000,
                )
                .unwrap()
            })
            .collect(),
    };
    assert_eq!(
        sealer.admit_successor(&with_fence(1, seal_at(1), lost_tail), &segment).await,
        Err(Refusal::Corrupted)
    );
    // E = 3 bound to the seal at 1: refused.
    let mut unbound = successor(3, seal_at(3));
    if let Predecessor::Segment { seal, .. } = &mut unbound.predecessor {
        *seal = Some(seal_at(1));
    }
    assert_eq!(
        sealer.admit_successor(&unbound, &segment).await,
        Err(Refusal::Corrupted)
    );
    // The true end is admitted.
    assert_eq!(
        sealer.admit_successor(&successor(3, seal_at(3)), &segment).await,
        Ok(())
    );
}

/// The chain's leaf digest is the history proofs' record digest: one
/// binding of the masking bit (CONTRACT §5a).
#[test]
fn the_chain_leaf_is_the_history_record_digest() {
    for record in [rec(b"x"), Record::masking(Bytes::from_static(b"x"))] {
        assert_eq!(
            logkeeper_contract::leaf_digest(&record),
            logkeeper_history::record_digest(&record)
        );
    }
}

/// Keeper-witnessed time: an append reports each acking keeper's wall
/// clock and their interval; a keeper with a skewed clock changes nothing
/// about acceptance.
#[tokio::test(start_paused = true)]
async fn appends_report_keeper_witnessed_time_and_skew_changes_nothing() {
    let world = World::new(Q);
    let db = world.db(42);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let m = members(&segment);
    let appended = w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    assert_eq!(appended.end, Lsn(1));
    let witnessed = &appended.witnessed;
    assert!(witnessed.acks.len() >= 2);
    assert!(witnessed.acks.iter().all(|(k, _)| m.contains(k)));
    assert_eq!(witnessed.lo, witnessed.acks.iter().map(|(_, t)| *t).min().unwrap());
    assert_eq!(witnessed.hi, witnessed.acks.iter().map(|(_, t)| *t).max().unwrap());
    assert!(witnessed.lo > 0 && witnessed.lo <= witnessed.hi);

    // One keeper's clock is a day ahead, another's an hour behind: every
    // append is still accepted at the same positions.
    world.keepers.skew(m[0], 86_400_000_000);
    world.keepers.skew(m[1], -3_600_000_000);
    for at in 2..=4u64 {
        let appended = w
            .append(Lsn(at), vec![rec(b"x")])
            .await
            .unwrap();
        assert_eq!(appended.end, Lsn(at));
        assert!(appended.witnessed.hi - appended.witnessed.lo >= 3_600_000_000);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    for keeper in m {
        assert_eq!(
            world.keepers.state(keeper, segment.id).unwrap().accepted,
            Lsn(4)
        );
    }
}

/// Change feeds read the segment chain from keepers and are sent to the
/// write-batch history below it: behind a root, or trimmed.
#[tokio::test(start_paused = true)]
async fn a_change_feed_walks_the_segment_chain_down_to_the_history() {
    let world = World::new(Q);
    let db = world.db(43);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let a2 = w1
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let root2 = Bytes::from_static(b"r2");
    let cp2 = w1
        .checkpoint(Lsn(2), root_digest(&root2), Lsn(0))
        .unwrap();
    world.roots.put(
        root2,
        db.clone(),
        Lsn(2),
        a2.chain,
        RootBasis::Checkpoint(Box::new(cp2.clone())),
    );
    let w2 = w1.reseal(None).await.unwrap();
    let moved = writer.head(&db).await.unwrap().unwrap();
    let s2 = hot(&moved);
    assert_eq!(w2.segment(), &s2);
    let a3 = w2.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;

    let reader = world.log(2);
    let records = |feed| match feed {
        Feed::Records { records, .. } => records
            .into_iter()
            .map(|(at, r)| (at.0, r))
            .collect::<Vec<_>>(),
        other => panic!("expected records, got {other:?}"),
    };
    assert_eq!(
        records(reader.feed(&db, Lsn(1), 16).await.unwrap()),
        vec![(1, rec(b"a")), (2, rec(b"b"))]
    );
    assert_eq!(
        records(reader.feed(&db, Lsn(3), 16).await.unwrap()),
        vec![(3, rec(b"c"))]
    );
    // The first segment trimmed through 2 under a verified checkpoint -> base = 3.
    writer.trim(&s1, &cp2).await.unwrap();
    assert_eq!(
        reader.read(&s1, Lsn(2), 16).await,
        Err(Refusal::Trimmed { base: Lsn(3) })
    );
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await.unwrap(),
        Feed::History { through: Lsn(2) }
    );
    // A parked database is all history.
    let parked = writer
        .seal(
            &db,
            moved.version,
            Next::Park {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: a3.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(parked.value, Head::Cold { .. }));
    assert_eq!(
        reader.feed(&db, Lsn(2), 16).await.unwrap(),
        Feed::History { through: Lsn(3) }
    );
}

/// The conformance export: a history of the Log (wake, appends, a fresh
/// read, a failover, a park) recorded, written as JSONL, read back and
/// checked as `contract/replay` checks it.
#[cfg(feature = "stream")]
#[tokio::test(start_paused = true)]
async fn an_exported_history_replays_and_checks() {
    use logkeeper_testkit::conformance::{Call, Recorder, VERSION, check};

    let world = World::new(Q);
    let db = world.db(44);
    let (a, b) = (world.log(1), world.log(2));
    let recorder = Recorder::new();
    let cold = recorder
        .create(&a, &db, Bytes::from_static(b"r"))
        .await
        .unwrap();
    let (woke, writer_a) = hot_parts(
        recorder
            .seal(&a, &db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    recorder
        .append(writer_a.as_ref(), Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    recorder
        .fresh(&db, async {
            match b.fresh(&db).await? {
                Fresh::Hot { query, .. } => Ok(query.target),
                Fresh::Settled(head) => Ok(head.value.recorded()),
            }
        })
        .await
        .unwrap();
    // Node a dies: its writer (which keeps its log alive) and its log.
    drop(writer_a);
    drop(a);
    tokio::time::sleep(Q * 2).await;
    let (failed_over, writer_b) = hot_parts(
        recorder
            .seal(&b, &db, woke.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let a3 = recorder
        .append(writer_b.as_ref(), Lsn(3), vec![rec(b"c")])
        .await
        .unwrap();
    recorder
        .seal(
            &b,
            &db,
            failed_over.version,
            Next::Park {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: a3.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();

    let mut export = format!("{{\"version\":{VERSION}}}\n");
    for call in recorder.calls() {
        export.push_str(&serde_json::to_string(&call).unwrap());
        export.push('\n');
    }
    let calls: Vec<Call> = export
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calls, recorder.calls());
    assert_eq!(check(&calls), Ok(()));
}

const EXPIRY: Duration = Duration::from_secs(60);

/// Keeper expiry (SPEC r4 §5.5): a waker wins its CAS and never appends;
/// its keepers expire the empty segment to tombstones. Its first append is
/// refused like a fence, it self-seals onto a fresh segment, and commits.
#[tokio::test(start_paused = true)]
async fn an_expired_empty_segment_makes_the_writer_self_seal() {
    let world = World::with_expiry(Q, EXPIRY);
    let db = world.db(45);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    tokio::time::sleep(EXPIRY + Q).await;
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert!(state.fenced && state.accepted == segment.genesis.predecessor_end());
    }
    assert_eq!(
        w.append(Lsn(1), vec![rec(b"a")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    assert!(w.needs_reseal());
    let w_fresh = w.reseal(None).await.unwrap();
    let fresh = w_fresh.segment().clone();
    assert_ne!(fresh.id, segment.id);
    assert_eq!(fresh.genesis.base, Lsn(1));
    assert_eq!(
        w_fresh
            .append(Lsn(1), vec![rec(b"a")])
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
    // A late genesis for the expired id is refused.
    let port = world.keepers.port(key(1), NodeId(1), cell(), pool());
    assert_eq!(
        port.call(
            members(&segment)[0],
            SegRequest::Genesis {
                genesis: segment.genesis.clone()
            }
        )
        .await,
        Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Fenced))
    );
}

/// A segment holding a record is never expired, however long it idles.
#[tokio::test(start_paused = true)]
async fn a_segment_with_a_record_is_never_expired() {
    let world = World::with_expiry(Q, EXPIRY);
    let db = world.db(46);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    tokio::time::sleep(EXPIRY * 3).await;
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert!(!state.fenced && state.accepted == Lsn(1));
    }
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// An empty segment younger than the expiry period is kept.
#[tokio::test(start_paused = true)]
async fn a_segment_younger_than_the_expiry_is_kept() {
    let world = World::with_expiry(Q, EXPIRY);
    let db = world.db(47);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    tokio::time::sleep(EXPIRY / 2).await;
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
    }
    assert_eq!(
        w
            .append(Lsn(1), vec![rec(b"a")])
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
}

/// SPEC r4 §5.4: members come from self-advertised hints by rendezvous
/// hashing, one per zone; a stale hint naming a dead keeper costs a failed
/// genesis and a fall-over to its zone's next candidate.
#[tokio::test]
async fn a_stale_hint_naming_a_dead_keeper_falls_over_to_the_next_candidate() {
    use logkeeper::keeper_set;
    use logkeeper_proto::{HintState, KeeperHint};
    use std::collections::HashSet;

    let world = World::new(Q);
    let live = world.keepers.members();
    let zones: Vec<String> = live
        .iter()
        .map(|m| m.zone.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let hint = |keeper: KeeperId, zone: &str| KeeperHint {
        keeper,
        zone: zone.to_owned(),
        address: String::new(),
        formats: vec![logkeeper_contract::LOG_FORMAT],
        state: HintState::Serving,
        expires_at_ms: 2_000,
        free: 100,
    };
    let mut hints: Vec<KeeperHint> = live.iter().map(|m| hint(m.keeper, &m.zone)).collect();
    // A dead keeper per zone whose hints have not expired yet.
    let dead: HashSet<KeeperId> = (0..zones.len()).map(|i| KeeperId(900 + i as u128)).collect();
    for (i, zone) in zones.iter().enumerate() {
        hints.push(hint(KeeperId(900 + i as u128), zone));
    }
    let log = world.log(1);
    log.set_keepers(keeper_set(&hints, 1_000));
    let mut picked_dead_first = 0;
    for n in 1..=24 {
        let db = world.db(n);
        let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
        let (hot, w) = hot_parts(
            log.seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        let segment = hot.value.segment().unwrap();
        let members: HashSet<KeeperId> = segment.genesis.members.iter().map(|m| m.keeper).collect();
        assert_eq!(members.len(), 3);
        assert!(members.is_disjoint(&dead), "no dead keeper is a member");
        let zones: HashSet<&str> = segment.genesis.members.iter().map(|m| m.zone.as_str()).collect();
        assert_eq!(zones.len(), 3);
        for member in &segment.genesis.members {
            assert!(world.keepers.state(member.keeper, segment.id).is_some(), "created at every member");
        }
        let first = keeper_set(&hints, 1_000)
            .choose(segment.genesis.nonce, &HashSet::new())
            .unwrap();
        if first.iter().any(|m| dead.contains(&m.keeper)) {
            picked_dead_first += 1;
        }
        w.append(Lsn(1), vec![rec(b"x")]).await.unwrap();
    }
    assert!(picked_dead_first > 0, "the hash did pick a dead keeper first, and fell over");
}

/// SPEC §5.6: after a zone loss every affected writer self-seals onto the
/// surviving zones, largest unflushed tail first, through admission.
#[tokio::test]
async fn a_zone_loss_reseals_every_segment_paced_off_the_lost_zone() {
    use logkeeper::Pacing;
    use logkeeper::ResealQueue;
    use std::collections::HashSet;

    let mut world = World::new(Q);
    world.keepers = MemoryKeepers::new(8, 4, u64::try_from(Q.as_millis()).unwrap());
    let log = world.log(1);
    let mut segments = Vec::new();
    // The writers stay held (and beaconing) until the zone loss reseals.
    let mut writers = Vec::new();
    for n in 1..=8 {
        let db = world.db(n);
        let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
        let (hot, writer) = hot_parts(
            log.seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        segments.push((db, hot.value.segment().unwrap()));
        writers.push(writer);
    }
    let lost = segments[0].1.genesis.members[0].zone.clone();
    let dead: HashSet<KeeperId> = world
        .keepers
        .members()
        .into_iter()
        .filter(|m| m.zone == lost)
        .map(|m| m.keeper)
        .collect();
    for keeper in &dead {
        world.keepers.stop(*keeper);
    }
    // Fresh hints no longer name the lost zone's keepers.
    log.set_keepers(KeeperSet::new(
        world
            .keepers
            .members()
            .into_iter()
            .filter(|m| !dead.contains(&m.keeper))
            .collect(),
    ));
    let affected: Vec<DbRef> = segments
        .iter()
        .filter(|(_, s)| s.genesis.members.iter().any(|m| dead.contains(&m.keeper)))
        .map(|(db, _)| db.clone())
        .collect();
    assert!(!affected.is_empty());
    let queue = ResealQueue::new(Pacing::per_second(100.0, 2, 2), Duration::from_millis(10));
    let done = log
        .reseal_paced(&queue, affected.clone(), |db| u64::try_from(db.db.0).unwrap() * 1000)
        .await;
    assert_eq!(done.len(), affected.len());
    for (db, result) in done {
        // Each reseal returns the new segment's only writer.
        let (head, writer) = hot_parts(result.unwrap());
        let segment = head.value.segment().unwrap();
        assert_eq!(writer.segment(), &segment);
        assert!(
            segment.genesis.members.iter().all(|m| !dead.contains(&m.keeper)),
            "{db:?} left the lost zone"
        );
        let zones: HashSet<&str> = segment.genesis.members.iter().map(|m| m.zone.as_str()).collect();
        assert_eq!(zones.len(), 3);
    }
}

/// W (SPEC r4 §2.3, the writer rule): a node appends nothing to a segment
/// before it observed its own head CAS naming it succeed. A CAS loser and a
/// reader of the head are refused locally, and no keeper hears of it.
#[tokio::test(start_paused = true)]
async fn no_append_before_the_writers_own_cas() {
    let world = World::new(Q);
    let db = world.db(47);
    let (winner, loser) = (world.log(1), world.log(2));
    let cold = winner.create(&db, Bytes::from_static(b"root")).await.unwrap();
    let (won, w) = hot_parts(
        winner
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    // The CAS loser gets no writer at all (API-v1 condition 3): it cannot
    // even ask to append, so no keeper hears of it.
    assert!(matches!(
        loser
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::HeadMoved { .. }))
    ));
    let segment = hot(&won);
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert_eq!(state.accepted, segment.genesis.predecessor_end());
    }
    assert_eq!(
        w
            .append(Lsn(1), vec![rec(b"a")])
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
}

/// K4, K7 across a drop: a tombstone keeps the live segment's `accepted`,
/// `commit_seen` and `last_masking`, so no scalar a keeper reports for a
/// segment decreases when it is dropped, by `drop_segment` or by expiry.
#[tokio::test(start_paused = true)]
async fn a_tombstone_reports_no_scalar_below_its_live_segment() {
    use logkeeper_proto::SegState;
    let scalars = |s: &SegState| [s.accepted, s.commit, s.last_masking, s.base];
    let no_decrease = |before: &SegState, after: &SegState| {
        assert!(after.fenced);
        for (b, a) in scalars(before).iter().zip(scalars(after)) {
            assert!(a >= *b, "{before:?} -> {after:?}");
        }
    };
    let world = World::with_expiry(Q, EXPIRY);
    let port = world.keepers.port(key(1), NodeId(1), cell(), pool());
    let query = |segment| SegRequest::Query { segment };

    // drop_segment.
    let db = world.db(48);
    let writer = world.log(1);
    let (first, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&first);
    let masking = Record::masking(Bytes::from_static(b"m"));
    w1
        .append(Lsn(1), vec![rec(b"a"), masking, rec(b"b")])
        .await
        .unwrap();
    // Piggybacks commit 3.
    w1.append(Lsn(4), vec![rec(b"c")]).await.unwrap();
    let (second, w2) = hot_parts(
        writer
            .seal(&db, first.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let s2 = hot(&second);
    w2.append(Lsn(5), vec![rec(b"d")]).await.unwrap();
    let chain = members(&s2)
        .into_iter()
        .find_map(|k| world.keepers.state(k, s2.id)?.tip)
        .unwrap()
        .chain;
    let parked = writer
        .seal(
            &db,
            second.version,
            Next::Park {
                root: Bytes::from_static(b"r5"),
                through: Lsn(5),
                chain,
                last_masking: Lsn(2),
            },
        )
        .await
        .unwrap()
        .into_head();
    let Head::Cold {
        basis: RootBasis::Checkpoint(cp),
        ..
    } = parked.value
    else {
        panic!("expected Checkpoint basis");
    };
    world.roots.put(
        Bytes::from_static(b"r5"),
        db.clone(),
        Lsn(5),
        chain,
        RootBasis::Checkpoint(cp.clone()),
    );
    let before: Vec<_> = members(&s1)
        .into_iter()
        .map(|k| (k, world.keepers.state(k, s1.id).unwrap()))
        .collect();
    assert!(before.iter().any(|(_, s)| s.last_masking == Lsn(2) && s.commit >= Lsn(3)));
    writer.drop_segment(&s1, &cp).await.unwrap();
    for (keeper, live) in &before {
        let Ok(SegReply::Fenced(tomb)) = port.call(*keeper, query(s1.id)).await else {
            panic!("expected a tombstone");
        };
        assert_eq!(tomb.accepted, live.accepted);
        no_decrease(live, &tomb);
    }

    // Expiry.
    let db = world.db(49);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    let before: Vec<_> = members(&segment)
        .into_iter()
        .map(|k| (k, world.keepers.state(k, segment.id).unwrap()))
        .collect();
    tokio::time::sleep(EXPIRY + Q).await;
    for (keeper, live) in &before {
        let Ok(SegReply::Fenced(tomb)) = port.call(*keeper, query(segment.id)).await else {
            panic!("expected a tombstone");
        };
        no_decrease(live, &tomb);
    }
}

/// K7 across a restart: `commit_seen` learned only from beacons is not
/// persisted, so a restarted keeper reports less (at least the max commit
/// of its replayed seals). A fresh reader that could answer before the
/// restart then finds no quorum showing `commit ≥ target`, keeps
/// requerying, and never answers at a position no quorum confirms.
#[tokio::test(start_paused = true)]
async fn a_keeper_restart_lowers_beacon_commit_and_readers_wait() {
    let world = World::new(Q);
    let db = world.db(50);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    let m = members(&segment);
    // Position 1 commits on m0 and m1 (m2 never gets it); its seal
    // carries commit 0.
    world.keepers.cut(key(1), m[2], true);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    // The writer's beacon brings commit 1 to m0 and m1.
    tokio::time::sleep(Duration::from_millis(50)).await;
    for keeper in [m[0], m[1]] {
        assert_eq!(world.keepers.state(keeper, segment.id).unwrap().commit, Lsn(1));
    }
    // The writer goes quiet; m0 goes down.
    world.keepers.cut(key(1), m[0], true);
    world.keepers.cut(key(1), m[1], true);
    world.keepers.stop(m[0]);

    // Before the restart, {m1, m2} shows commit 1 = target: a fresh read
    // answers at 1.
    let reader = world.log(3);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!((query.target, query.commit), (Lsn(1), Lsn(1))),
        other => panic!("unexpected {other:?}"),
    }

    // m1's commit came only from a beacon: a restart lowers it to what
    // its replayed seals carry.
    world.keepers.stop(m[1]);
    world.keepers.restart(m[1]);
    let restarted = world.keepers.state(m[1], segment.id).unwrap();
    assert_eq!((restarted.accepted, restarted.commit), (Lsn(1), Lsn(0)));

    // {m1, m2} now shows commit 0 < target 1: the reader requeries until
    // its deadline and answers nothing.
    let query = reader.query(&segment).await.unwrap();
    assert!(!query.fenced && query.commit < query.target, "{query:?}");
    assert_eq!(reader.fresh(&db).await.map(|_| ()), Err(Refusal::Unreachable));

    // Once m0 is back, a quorum confirms position 1 again.
    world.keepers.restart(m[0]);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!(query.target, Lsn(1)),
        other => panic!("unexpected {other:?}"),
    }
}

// ---- API-v1 condition 4: the root store is a constructor argument ----

/// API-v1 condition 4 (`set_root_fetch` is gone): the root store is fixed
/// when a log is built. A handle built over `NoRoots` fails closed on every
/// verification that needs a root and writes nothing; one built over the
/// store verifies the same fork.
#[tokio::test]
async fn the_root_fetch_is_fixed_at_construction() {
    let world = World::new(Q);
    let writer = world.log(1);
    let db = world.db(49);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let app = w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let root = Bytes::from_static(b"r@1");
    let cp = w
        .checkpoint(Lsn(1), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(1),
        app.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    let child = world.db(149);
    let fork = || RootBasis::Fork {
        parent: Box::new(cp.clone()),
        cap: Lsn(1),
    };
    let rootless = world.log_with(2, pool(), Arc::new(NoRoots));
    assert_eq!(
        rootless
            .adopt(
                &child,
                Bytes::from_static(b"fork"),
                Lsn(1),
                fork_chain(&cp, Lsn(1)),
                fork(),
                Lsn(0),
                HeadVersion(0),
            )
            .await,
        Err(WriteError::Definite(Refusal::RootUnavailable))
    );
    assert_eq!(rootless.head(&child).await.unwrap(), None);
    let rooted = world.log_with(3, pool(), world.roots.clone());
    let adopted = rooted
        .adopt(
            &child,
            Bytes::from_static(b"fork"),
            Lsn(1),
            fork_chain(&cp, Lsn(1)),
            fork(),
            Lsn(0),
            HeadVersion(0),
        )
        .await
        .unwrap();
    assert_eq!(adopted.version, HeadVersion(1));
    assert_eq!(rootless.head(&child).await.unwrap(), Some(adopted));
}

// ---- TERM-v1: reads at the final cut, disposal only on drop (API-v1 §4.4, §4.6) ----

/// TM4: a record that only a minority accepted above the fenced end `E` is
/// never served after a terminal seal at `E`, from any node; its keeper keeps
/// the stray bytes until the drop.
#[tokio::test]
async fn a_terminal_seal_ignores_a_minority_record_above_the_end() {
    let world = World::new(Q);
    let db = world.db(47);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let m = members(&segment);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    // Position 2 reaches m0 only: no quorum acknowledges it.
    world.keepers.cut(key(1), m[1], true);
    world.keepers.cut(key(1), m[2], true);
    assert!(w
        .append(Lsn(2), vec![rec(b"minority")])
        .await
        .is_err());
    assert_eq!(world.keepers.state(m[0], segment.id).unwrap().accepted, Lsn(2));
    // The sealer cannot reach m0; m1 and m2 have heard nothing for 2q.
    world.keepers.cut(key(2), m[0], true);
    tokio::time::sleep(Q * 2).await;
    let sealer = world.log(2);
    let ended = sealer
        .seal(
            &db,
            head.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(1),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(ended.value, Head::End { end: Lsn(1), .. }));
    world.keepers.cut(key(2), m[0], false);
    world.keepers.cut(key(1), m[1], false);
    world.keepers.cut(key(1), m[2], false);
    for reader in [sealer, world.log(3)] {
        let page = reader.read(&segment, Lsn(1), 10).await.unwrap();
        assert_eq!(page.records, vec![(Lsn(1), rec(b"a"))]);
        assert_eq!((page.committed, page.sealed), (Lsn(1), true));
        assert_eq!(
            reader.read(&segment, Lsn(2), 10).await.unwrap().records,
            Vec::new()
        );
        assert_eq!(
            reader.feed(&db, Lsn(2), 10).await,
            Ok(Feed::Records {
                records: Vec::new(),
                committed: Lsn(1),
            })
        );
    }
    assert_eq!(world.keepers.state(m[0], segment.id).unwrap().accepted, Lsn(2));
}

/// TM5 (API-v1 §4.6): a terminal seal disposes of nothing. `K_S` stays live
/// and every member keeps the bytes; reads work from a fresh node. The
/// rootless basis checkpoint (`NO_ROOT`) cannot cover the drop; the dropper
/// flushes a root at `E` and re-wraps the same evidence, and only that drop
/// deletes `K_S`, after which reads are `Punctured`.
#[tokio::test]
async fn a_terminal_log_stays_readable_until_dropped() {
    let world = World::new(Q);
    let db = world.db(48);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let app = w
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let ended = writer
        .seal(
            &db,
            head.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(2),
                memo: Bytes::from_static(b"\x01memo"),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(world.segment_keys.has_live(segment.id));
    for keeper in members(&segment) {
        assert_eq!(world.keepers.state(keeper, segment.id).unwrap().accepted, Lsn(2));
    }
    let reader = world.log(3);
    assert_eq!(reader.read(&segment, Lsn(1), 10).await.unwrap().records.len(), 2);

    let Head::End {
        basis: RootBasis::Checkpoint(basis_cp),
        ..
    } = &ended.value
    else {
        panic!("expected a terminal End over a sealed checkpoint: {ended:?}");
    };
    assert_eq!(basis_cp.root, NO_ROOT);
    assert_eq!(
        writer.drop_segment(&segment, basis_cp).await,
        Err(WriteError::Definite(Refusal::RootUnavailable))
    );
    assert!(world.segment_keys.has_live(segment.id));
    assert_eq!(reader.read(&segment, Lsn(1), 10).await.unwrap().records.len(), 2);

    let root = Bytes::from_static(b"final@2");
    let coverage = Checkpoint {
        root: root_digest(&root),
        ..(**basis_cp).clone()
    };
    world.roots.put(
        root,
        db.clone(),
        Lsn(2),
        app.chain,
        RootBasis::Checkpoint(Box::new(coverage.clone())),
    );
    writer.drop_segment(&segment, &coverage).await.unwrap();
    assert!(world.segment_keys.is_deleted(segment.id));
    assert_eq!(reader.read(&segment, Lsn(1), 10).await, Err(Refusal::Punctured));
}

// ---- IDEAL §0.1 & §0.2 tests: per-segment keys, D_seg, drop checkpoint ----

/// Keepers store ciphertext only, never see plaintext, and hold no keys;
/// `Log::read` fetches `K_S` and opens payloads transparently.
#[tokio::test(start_paused = true)]
async fn keepers_store_ciphertext_only_and_never_see_plaintext() {
    let world = World::new(Q);
    let db = world.db(60);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let secret = b"TOP-SECRET-CUSTOMER-PII-1234567890";
    let a1 = w
        .append(Lsn(1),
            vec![
                Record::plain(Bytes::from_static(secret)),
                Record::plain(Bytes::from_static(secret)),
            ],
        )
        .await
        .unwrap();

    // Check every keeper's WAL: plaintext must never appear, and two identical
    // plaintexts must produce distinct ciphertexts (random nonce).
    let mut seen_ciphertexts = Vec::new();
    for keeper in members(&segment) {
        for event in world.keepers.wal(keeper) {
            if let Event::Accepted { records, .. } = event {
                assert_eq!(records.len(), 2);
                assert_ne!(
                    records[0].bytes, records[1].bytes,
                    "random nonces produce distinct ciphertexts"
                );
                for r in &records {
                    assert!(
                        !r.bytes.windows(secret.len()).any(|w| w == secret),
                        "plaintext leaked into keeper WAL"
                    );
                }
                seen_ciphertexts.push(records);
            }
        }
    }
    assert!(!seen_ciphertexts.is_empty());

    // Reader opens ciphertext transparently and gets the matching ciphertext chain.
    let reader = world.log(2);
    let page = reader.read(&segment, Lsn(1), 10).await.unwrap();
    assert_eq!(page.records.len(), 2);
    assert_eq!(page.records[0].1.bytes.as_ref(), secret);
    assert_eq!(page.records[1].1.bytes.as_ref(), secret);
    assert_eq!(page.chain, a1.chain);
}

/// §0.1: a writer rolls onto a fresh segment and fresh key `K_S` at least
/// every `D_seg` (`segment_lifetime`). Once `D_seg` elapses, `needs_reseal`
/// becomes true, `append` refuses `Expired`, and `reseal` installs a fresh
/// segment with a distinct `K_S`.
#[tokio::test(start_paused = true)]
async fn writer_rolls_segment_and_key_every_d_seg() {
    let mut world = World::new(Q);
    world.config.segment_lifetime = Duration::from_secs(3600);
    let db = world.db(61);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    w1.append(Lsn(1), vec![rec(b"before")]).await.unwrap();
    assert!(!w1.needs_reseal());

    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert!(w1.needs_reseal());
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"too-late")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );

    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_ne!(s2.id, s1.id);
    assert_eq!(s2.genesis.base, Lsn(2));
    assert!(!w2.needs_reseal());
    let a2 = w2.append(Lsn(2), vec![rec(b"after")]).await.unwrap();
    assert_eq!(a2.end, Lsn(2));
}

/// §0.1 & §0.2: dropping a segment requires a verified `Checkpoint` with
/// `through >= E(S)` on a fenced segment, deletes `K_S` first, and then asks
/// keepers to drop bytes. Any missing/forged/insufficient checkpoint refuses
/// and leaves `K_S` intact; after a valid drop, reads return `Punctured` even
/// if a minority keeper kept stray ciphertext bytes.
#[tokio::test(start_paused = true)]
async fn drop_requires_covering_checkpoint_and_deletes_segment_key() {
    let world = World::new(Q);
    let db = world.db(62);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let a1 = w1.append(Lsn(1), vec![rec(b"one")]).await.unwrap();
    let _a2 = w1.append(Lsn(2), vec![rec(b"two")]).await.unwrap();

    // Flush checkpoint at 1 (below E(s1) = 2).
    let root1 = Bytes::from_static(b"root@1");
    let cp1 = w1
        .checkpoint(Lsn(1), root_digest(&root1), Lsn(0))
        .unwrap();
    world.roots.put(
        root1,
        db.clone(),
        Lsn(1),
        a1.chain,
        RootBasis::Checkpoint(Box::new(cp1.clone())),
    );
    // Flush checkpoint at 2 (covers E(s1) = 2).
    let root2 = Bytes::from_static(b"root@2");
    let cp2 = w1
        .checkpoint(Lsn(2), root_digest(&root2), Lsn(0))
        .unwrap();
    world.roots.put(
        root2,
        db.clone(),
        Lsn(2),
        _a2.chain,
        RootBasis::Checkpoint(Box::new(cp2.clone())),
    );

    // Active unfenced head segment cannot be dropped, even with cp2.
    assert!(matches!(
        writer.drop_segment(&s1, &cp2).await,
        Err(WriteError::Definite(Refusal::Needed { .. }))
    ));

    // Roll onto s2 so s1 is fenced with E(s1) = 2.
    let _w2 = w1.reseal(Some(cp2.clone())).await.unwrap();

    // Checkpoint with through < E(s1) refuses Needed and keeps K_S alive.
    assert!(matches!(
        writer.drop_segment(&s1, &cp1).await,
        Err(WriteError::Definite(Refusal::Needed { .. }))
    ));
    // Forged checkpoint (tampered chain) refuses InvalidBasis and keeps K_S alive.
    let mut forged = cp2.clone();
    forged.chain[0] ^= 1;
    assert_eq!(
        writer.drop_segment(&s1, &forged).await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    // Wrong db refuses InvalidBasis.
    let mut wrong_db = cp2.clone();
    wrong_db.db = world.db(999);
    assert_eq!(
        writer.drop_segment(&s1, &wrong_db).await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    // Still readable because K_S was untouched by refused drops.
    let reader = world.log(2);
    assert_eq!(reader.read(&s1, Lsn(1), 10).await.unwrap().records.len(), 2);

    // Stop one keeper before drop so it retains stray ciphertext bytes!
    let m = members(&s1);
    world.keepers.stop(m[2]);

    // Valid covering checkpoint succeeds: K_S is deleted, live keepers drop bytes.
    writer.drop_segment(&s1, &cp2).await.unwrap();
    // Restart the offline keeper that still holds stray ciphertext bytes.
    world.keepers.restart(m[2]);
    // Reading s1 refuses Punctured because K_S is gone, even with stray bytes on m[2]!
    assert_eq!(reader.read(&s1, Lsn(1), 10).await, Err(Refusal::Punctured));
}

/// §0.3 item 1 (single reader rule): if ANY responder in the answering quorum
/// is fenced, the result is `fenced: true` AT ONCE without waiting for the
/// third member. One fenced reply plus one unfenced reply returns `fenced: true`
/// immediately even when the third member is slow/delayed (and unfenced).
#[tokio::test(start_paused = true)]
async fn single_reader_rule_one_fenced_plus_one_unfenced_is_fenced_at_once() {
    let world = World::new(Q);
    let db = world.db(64);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    w1.append(Lsn(1), vec![rec(b"one")]).await.unwrap();
    let m = members(&s1);

    // Fence m[0] only (partial fence). Delay m[2] (unfenced) by 10s so m[0]
    // (fenced) and m[1] (unfenced) answer first.
    world.keepers.cut(key(1), m[0], true);
    tokio::time::sleep(Q * 2).await;
    let fencer = world.keepers.port(key(9), NodeId(9), cell(), pool());
    let reply = fencer
        .call(m[0], SegRequest::Fence { segment: s1.id })
        .await
        .unwrap();
    assert!(matches!(reply, SegReply::Fenced(_)));
    world.keepers.cut(key(1), m[0], false);
    world.keepers.delay(m[2], Duration::from_secs(10));

    let reader = world.log(3);
    let start = tokio::time::Instant::now();
    let q = reader.query(&s1).await.unwrap();
    let elapsed = start.elapsed();
    assert!(q.fenced, "1 fenced + 1 unfenced must report fenced at once");
    assert!(
        elapsed < Duration::from_secs(1),
        "query must NOT wait for the 3rd member (elapsed {elapsed:?})"
    );
    assert_eq!(q.answerable(Lsn(1)), Answer::Reread);
    // `fresh` refuses to answer while head is still s1.
    assert_eq!(reader.fresh(&db).await, Err(Refusal::Unreachable));

    // Once the writer self-seals onto s2, fresh reads answer immediately from s2.
    world.keepers.delay(m[2], Duration::ZERO);
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    w2.append(Lsn(2), vec![rec(b"two")]).await.unwrap();
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { segment, query, .. } => {
            assert_eq!(segment, s2);
            assert!(!query.fenced);
            assert_eq!(query.target, Lsn(2));
        }
        other => panic!("expected Fresh::Hot, got {other:?}"),
    }
}

/// Final Decision (1): the writer ALSO rolls `K_S` at `max_segment_records`
/// (`2^30` by default, AES-256-GCM random-nonce safety bound), in addition to `D_seg`.
#[tokio::test(start_paused = true)]
async fn writer_rolls_segment_and_key_at_max_segment_records() {
    let mut world = World::new(Q);
    world.config.max_segment_records = 3;
    let db = world.db(63);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);

    assert!(!w1.needs_reseal());
    w1
        .append(Lsn(1), vec![rec(b"r1"), rec(b"r2")])
        .await
        .unwrap();
    assert!(!w1.needs_reseal());
    // A batch that would exceed max_segment_records is refused before sealing.
    assert_eq!(
        w1
            .append(Lsn(3), vec![rec(b"r3"), rec(b"r4")])
            .await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    assert!(w1.needs_reseal());

    // Resealing installs a fresh segment with a fresh K_S and accepts new records.
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_ne!(s1.id, s2.id);
    assert!(!w2.needs_reseal());
    w2
        .append(Lsn(3), vec![rec(b"r3"), rec(b"r4"), rec(b"r5")])
        .await
        .unwrap();
    assert!(w2.needs_reseal());
    assert_eq!(
        w2.append(Lsn(6), vec![rec(b"r6")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    let page = writer.read(&s2, Lsn(3), 10).await.unwrap();
    assert_eq!(page.records.len(), 3);
    assert_eq!(page.records[0].1.bytes, Bytes::from_static(b"r3"));
    assert_eq!(page.records[2].1.bytes, Bytes::from_static(b"r5"));
}

/// SPEC-REVIEW-1 item 8: the `2^30` (`max_segment_records`) bound counts
/// encryptions under `K_S`, including unacknowledged/failed appends, not just
/// accepted positions.
#[tokio::test(start_paused = true)]
async fn max_segment_records_counts_unacknowledged_encryptions() {
    let mut world = World::new(Q);
    world.config.max_segment_records = 2;
    let db = world.db(65);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let m = members(&s1);

    // Stop a quorum so the append encrypts 2 records under K_S and fails
    // without being acknowledged.
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w1
            .append(Lsn(1), vec![rec(b"u1"), rec(b"u2")])
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    // Zero positions were committed, yet 2 encryptions occurred under K_S -> must roll!
    assert!(w1.needs_reseal());
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    assert_eq!(
        w1.append(Lsn(1), vec![rec(b"u3")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );
}

/// SPEC-REVIEW-1 item 7: K_S is created before the Hot CAS, is NEVER deleted on
/// a failed or ambiguous CAS by the genesis path, and orphaned K_S below an
/// installed head and outside its chain are deleted only after a later winning CAS.
#[tokio::test(start_paused = true)]
async fn ambiguous_or_failed_cas_never_deletes_k_s_and_later_cas_cleans_orphans() {
    use logkeeper::{Condition, RegisterError, RegisterStore, Tag};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct AmbiguousPutRegisters {
        inner: Arc<MemoryRegisters>,
        fail_after_write: AtomicBool,
        wrote: AtomicBool,
    }

    impl RegisterStore for AmbiguousPutRegisters {
        fn get<'a>(
            &'a self,
            key: &'a str,
        ) -> logkeeper_contract::BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>>
        {
            if self.fail_after_write.load(Ordering::Relaxed)
                && self.wrote.load(Ordering::Relaxed)
            {
                return Box::pin(async { Err(RegisterError::Ambiguous) });
            }
            self.inner.get(key)
        }

        fn put<'a>(
            &'a self,
            key: &'a str,
            body: Bytes,
            condition: Condition,
        ) -> logkeeper_contract::BoxFuture<'a, Result<Tag, RegisterError>> {
            Box::pin(async move {
                let tag = self.inner.put(key, body, condition).await?;
                if self.fail_after_write.load(Ordering::Relaxed) {
                    self.wrote.store(true, Ordering::Relaxed);
                    return Err(RegisterError::Ambiguous);
                }
                Ok(tag)
            })
        }
    }

    let world = World::new(Q);
    let regs = Arc::new(AmbiguousPutRegisters {
        inner: world.registers.clone(),
        fail_after_write: AtomicBool::new(false),
        wrote: AtomicBool::new(false),
    });
    let make_log = |who: u8| {
        let log = Log::new(
            world.keepers.port(key(who), NodeId(u128::from(who)), cell(), pool()),
            regs.clone(),
            world.segment_keys.clone(),
            KeeperSet::new(world.keepers.members()),
            cell(),
            pool(),
            world.config.clone(),
            world.keepers.identities(),
            world.roots.clone(),
        )
        .unwrap();
        log
    };

    let db = world.db(66);
    let w1 = make_log(1);
    let w2 = make_log(2);
    let cold = w1.create(&db, Bytes::from_static(b"empty")).await.unwrap();

    // 1. Ambiguous CAS that ACTUALLY succeeded in the register: seal returns
    //    Unknown(Register), but K_S MUST stay live and the installed segment MUST NOT be fenced!
    regs.fail_after_write.store(true, Ordering::Relaxed);
    assert_eq!(
        w1.seal(
            &db,
            cold.version,
            Next::Hot {
                checkpoint: None,
            }
        )
        .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Register }))
    );
    regs.fail_after_write.store(false, Ordering::Relaxed);
    let installed = w1.head(&db).await.unwrap().unwrap();
    let s_ambig = hot(&installed);
    assert!(
        world.segment_keys.has_live(s_ambig.id),
        "ambiguous CAS that became head MUST keep K_S live"
    );
    assert!(
        !w1.query(&s_ambig).await.unwrap().fenced,
        "ambiguous CAS that became head MUST NOT be fenced by the genesis path"
    );

    // 2. Failed CAS (`Moved`): w2 races against w1 using stale version `cold.version`
    //    while w1 advances the head. First capture what K_S keys exist before & after.
    tokio::time::sleep(Q * 2).await;
    let (moved_by_w1, _held_by_w1) = hot_parts(
        w1.seal(
            &db,
            installed.version,
            Next::Hot {
                checkpoint: None,
            },
        )
        .await
        .unwrap(),
    );
    let s_winner = hot(&moved_by_w1);
    assert!(world.segment_keys.has_live(s_winner.id));
    // s_ambig was in the head chain of s_winner -> s_ambig's K_S MUST stay live!
    assert!(world.segment_keys.has_live(s_ambig.id));

    // Now have w2 attempt a seal at a stale version (guaranteed `!won` -> Moved).
    // Even if w2 prepares a segment before losing the CAS, w2 MUST NOT delete its K_S
    // on the genesis path; instead w2 records it as an orphan and deletes it only after
    // a subsequent winning CAS by w2!
    let before_orphan = w2.head(&db).await.unwrap().unwrap();
    let s_before = hot(&before_orphan);
    tokio::time::sleep(Q * 2).await;
    // Race w1 and w2 at `before_orphan.version`: one wins, one loses (`Moved`).
    let (r1, r2) = tokio::join!(
        w1.seal(
            &db,
            before_orphan.version,
            Next::Hot {
                checkpoint: None,
            }
        ),
        w2.seal(
            &db,
            before_orphan.version,
            Next::Hot {
                checkpoint: None,
            }
        ),
    );
    let (loser_log, winner_log, winner_sealed) = match (r1, r2) {
        (Ok(h), Err(WriteError::Definite(Refusal::HeadMoved { .. }))) => (w2, w1, h),
        (Err(WriteError::Definite(Refusal::HeadMoved { .. })), Ok(h)) => (w1, w2, h),
        other => panic!("expected one win and one Moved, got {other:?}"),
    };
    let (winner_head, winner_writer) = hot_parts(winner_sealed);
    let s_won = hot(&winner_head);
    assert_ne!(s_won.id, s_before.id);
    // Find the loser's orphan segment id from the keeper state (it is fenced and not s_won/s_before/s_ambig).
    let orphan_id = world
        .keepers
        .all()
        .into_iter()
        .map(|(_, seg, _)| seg)
        .find(|seg| *seg != s_ambig.id && *seg != s_before.id && *seg != s_won.id)
        .expect("loser prepared an orphan segment");
    assert!(
        world.segment_keys.has_live(orphan_id),
        "failed CAS MUST NOT delete K_S on the genesis path"
    );

    // Winner crashes (stops beacons); after silence, the loser wins a CAS
    // installing `s_next`, and `drop_orphans` deletes the orphaned K_S below it.
    drop(winner_writer);
    drop(winner_log);
    tokio::time::sleep(Q * 2).await;
    let (next_head, _w_next) = hot_parts(
        loser_log
            .seal(
                &db,
                winner_head.version,
                Next::Hot {
                    checkpoint: None,
                },
            )
            .await
            .unwrap(),
    );
    let s_next = hot(&next_head);
    assert!(world.segment_keys.has_live(s_next.id));
    assert!(
        world.segment_keys.is_deleted(orphan_id),
        "winning CAS cleans up orphaned K_S below it and outside its head chain"
    );
    // Active head chain segments were NOT touched.
    assert!(world.segment_keys.has_live(s_won.id));
}

/// SPEC-REVIEW-1 item 9: drop fails closed — if deleting `K_S` fails, the
/// segment is not reported dropped, keeper bytes remain intact, and retrying
/// `drop_segment` once the key home recovers succeeds.
#[tokio::test(start_paused = true)]
async fn drop_segment_fails_closed_when_key_delete_fails_and_retries() {
    use logkeeper_contract::{
        Key32, PoolId, SegmentId, SegmentKey, SegmentKeyError, SegmentKeys,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailingDeleteKeys {
        inner: Arc<MemorySegmentKeys>,
        fail_delete: AtomicBool,
    }

    impl SegmentKeys for FailingDeleteKeys {
        fn create<'a>(
            &'a self,
            pool: &'a PoolId,
            segment: SegmentId,
            key: &'a Key32,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            self.inner.create(pool, segment, key)
        }

        fn get<'a>(
            &'a self,
            pool: &'a PoolId,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
            self.inner.get(pool, segment)
        }

        fn delete<'a>(
            &'a self,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            if self.fail_delete.load(Ordering::Relaxed) {
                return Box::pin(async {
                    Err(SegmentKeyError::Unavailable("key home unreachable".into()))
                });
            }
            self.inner.delete(segment)
        }
    }

    let world = World::new(Q);
    let keys = Arc::new(FailingDeleteKeys {
        inner: world.segment_keys.clone(),
        fail_delete: AtomicBool::new(true),
    });
    let writer = Log::new(
        world.keepers.port(key(1), NodeId(1), cell(), pool()),
        world.registers.clone(),
        keys.clone(),
        KeeperSet::new(world.keepers.members()),
        cell(),
        pool(),
        world.config.clone(),
        world.keepers.identities(),
        world.roots.clone(),
    )
    .unwrap();

    let db = world.db(67);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let a1 = w1.append(Lsn(1), vec![rec(b"keep-me")]).await.unwrap();
    let root = Bytes::from_static(b"root@1");
    let cp = w1
        .checkpoint(Lsn(1), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(1),
        a1.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    let _w2 = w1.reseal(Some(cp.clone())).await.unwrap();

    // Delete fails -> drop_segment fails closed (`Unknown(Keepers)`: the delete was
    // sent; retry) and keepers keep bytes.
    assert_eq!(writer.drop_segment(&s1, &cp).await, Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })));
    assert!(world.segment_keys.has_live(s1.id));
    assert_eq!(writer.read(&s1, Lsn(1), 10).await.unwrap().records.len(), 1);

    // Key home recovers -> retry succeeds, K_S is deleted, reads return Punctured.
    keys.fail_delete.store(false, Ordering::Relaxed);
    writer.drop_segment(&s1, &cp).await.unwrap();
    assert!(world.segment_keys.is_deleted(s1.id));
    assert_eq!(writer.read(&s1, Lsn(1), 10).await, Err(Refusal::Punctured));
}

/// `witness`: keeper-signed time with no database, no segment and no
/// write. It spans every answering keeper's clock, needs a quorum of
/// distinct zones, and keepers refuse a caller of another cell.
#[tokio::test(start_paused = true)]
async fn a_witness_needs_a_quorum_of_zones_refuses_other_cells_and_writes_nothing() {
    let world = World::new(Q);
    let log = world.log(1);
    let verifier = world.keepers.identities();
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    let nonce = [7; 32];
    let witnessed = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(witnessed.answers.len(), world.keepers.members().len());
    assert!(witnessed.time.lo <= witnessed.time.hi);
    assert_eq!(
        witnessed.check(&cell(), &nonce, verifier.as_ref()),
        Ok(witnessed.time.clone())
    );
    assert_eq!(
        witnessed.check(&cell(), &[8; 32], verifier.as_ref()),
        Err(Refusal::Corrupted)
    );

    // `lo`/`hi` are the min/max of the keepers' own clocks.
    world.keepers.skew(KeeperId(1), 300_000_000);
    let skewed = log.witness(&scope, nonce).await.unwrap();
    assert!(skewed.time.hi - skewed.time.lo >= 300_000_000);
    assert_eq!(
        skewed.time.hi,
        skewed.answers.iter().map(|a| a.at_us).max().unwrap()
    );
    let signed = |w: &logkeeper_contract::Witnessed, k: u128| {
        w.answers.iter().find(|a| a.keeper == KeeperId(k)).map(|a| a.at_us)
    };

    // A keeper whose clock goes back signs its last time again (it cannot
    // drag `lo` back); one whose clock jumps more than `MAX_WITNESS_STEP`
    // ahead refuses (it cannot push `hi` out), and the rest still answer.
    world.keepers.skew(KeeperId(1), -3_600_000_000);
    world.keepers.skew(KeeperId(2), 3_600_000_000);
    let bounded = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(signed(&bounded, 1), signed(&skewed, 1));
    assert_eq!(signed(&bounded, 2), None);
    assert_eq!(bounded.answers.len(), world.keepers.members().len() - 1);
    assert!(bounded.time.hi < bounded.time.lo + 3_600_000_000);
    world.keepers.skew(KeeperId(1), 0);
    world.keepers.skew(KeeperId(2), 0);

    // Nothing was written anywhere.
    for member in world.keepers.members() {
        assert!(world.keepers.wal(member.keeper).is_empty());
    }
    assert!(world.keepers.all().is_empty());

    // Zones z0 = {1, 4}, z1 = {2, 5}, z2 = {3, 6}: two zones answer, one does not.
    world.keepers.stop(KeeperId(1));
    world.keepers.stop(KeeperId(4));
    let two = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(two.answers.len(), 4);
    world.keepers.stop(KeeperId(2));
    world.keepers.stop(KeeperId(5));
    assert_eq!(
        log.witness(&scope, nonce).await,
        Err(Refusal::Unreachable)
    );
    for k in [1, 2, 4, 5] {
        world.keepers.restart(KeeperId(k));
    }
    assert!(log.witness(&scope, nonce).await.is_ok());

    // A node of another cell is refused by the keepers, whichever cell it names.
    let other = CellId::new("other").unwrap();
    let foreign = Log::new(
        world.keepers.port(key(9), NodeId(9), other.clone(), pool()),
        world.registers.clone(),
        world.segment_keys.clone(),
        KeeperSet::new(world.keepers.members()),
        other.clone(),
        pool(),
        world.config.clone(),
        world.keepers.identities(),
        Arc::new(NoRoots),
    )
    .unwrap();
    let foreign_scope = Scope {
        cell: other,
        pool: pool(),
    };
    assert_eq!(
        foreign.witness(&foreign_scope, nonce).await,
        Err(Refusal::NotInScope)
    );
    assert_eq!(foreign.witness(&scope, nonce).await, Err(Refusal::NotInScope));
    assert_eq!(log.witness(&foreign_scope, nonce).await, Err(Refusal::NotInScope));
}

/// A keeper stuck in the future: after a restart its first witness is
/// bounded below only, so a clock far ahead signs a far-future time once, and
/// monotonicity then keeps signing it after the clock is fixed. Restarts it
/// that way.
fn stick_in_the_future(world: &World, keeper: u128, ahead_us: i64) {
    world.keepers.stop(KeeperId(keeper));
    world.keepers.skew(KeeperId(keeper), ahead_us);
    world.keepers.restart(KeeperId(keeper));
}

/// One keeper of three stuck two hours in the future is dropped from the
/// witness (more than `MAX_WITNESS_STEP` above the median): `hi` stays
/// honest, `lo` is unchanged, its signed answer is still carried, and the
/// verifier's check agrees.
#[tokio::test(start_paused = true)]
async fn a_witness_drops_one_keeper_stuck_in_the_future() {
    let world = World::with_keepers(Q, 3, 3);
    let log = world.log(1);
    let verifier = world.keepers.identities();
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    let nonce = [9; 32];
    let honest = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(honest.time.acks.len(), 3);

    let two_hours = 7_200_000_000;
    stick_in_the_future(&world, 3, two_hours);
    let _ = log.witness(&scope, nonce).await.unwrap();
    world.keepers.skew(KeeperId(3), 0);
    let witnessed = log.witness(&scope, nonce).await.unwrap();
    let at = |k: u128| {
        witnessed
            .answers
            .iter()
            .find(|a| a.keeper == KeeperId(k))
            .map(|a| a.at_us)
            .unwrap()
    };
    // Keeper 3 still signs its far-future last time, and that answer is kept
    // as evidence, but it does not count.
    assert!(at(3) >= at(1).max(at(2)) + two_hours - 1_000_000);
    assert_eq!(witnessed.answers.len(), 3);
    assert!(witnessed.time.acks.iter().all(|(k, _)| *k != KeeperId(3)));
    assert_eq!(witnessed.time.hi, at(1).max(at(2)));
    assert_eq!(
        witnessed.time.lo,
        witnessed.answers.iter().map(|a| a.at_us).min().unwrap()
    );
    assert!(witnessed.time.hi - witnessed.time.lo < 1_000_000);
    assert_eq!(
        witnessed.check(&cell(), &nonce, verifier.as_ref()),
        Ok(witnessed.time.clone())
    );
    // Counting the stuck answer is refused by the check.
    let mut stretched = witnessed.clone();
    stretched.time.hi = at(3);
    assert_eq!(
        stretched.check(&cell(), &nonce, verifier.as_ref()),
        Err(Refusal::Corrupted)
    );
}

/// The drop needs a quorum of zones after it. With one keeper of three
/// stuck in the future and another down, the lower median of the two
/// answers is the honest one, the stuck answer is dropped, one zone is left:
/// refused. With two of three stuck the median itself is stuck, so the drop
/// bounds nothing: a stuck majority is indistinguishable from an honest one
/// and only the exporter's `logkeeper_witness_stuck` shows it.
#[tokio::test(start_paused = true)]
async fn a_witness_refuses_when_no_quorum_survives_the_drop() {
    let world = World::with_keepers(Q, 3, 3);
    let log = world.log(1);
    let verifier = world.keepers.identities();
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    let nonce = [10; 32];
    let two_hours = 7_200_000_000;
    let _ = log.witness(&scope, nonce).await.unwrap();
    stick_in_the_future(&world, 3, two_hours);
    let _ = log.witness(&scope, nonce).await.unwrap();
    world.keepers.skew(KeeperId(3), 0);

    world.keepers.stop(KeeperId(2));
    assert_eq!(
        log.witness(&scope, nonce).await,
        Err(Refusal::Unreachable)
    );
    world.keepers.restart(KeeperId(2));
    let all = log.witness(&scope, nonce).await.unwrap();
    let pair: Vec<_> = all
        .answers
        .iter()
        .filter(|a| a.keeper != KeeperId(2))
        .cloned()
        .collect();
    assert_eq!(
        logkeeper_contract::Witnessed::of(pair).check(
            &cell(),
            &nonce,
            verifier.as_ref()
        ),
        Err(Refusal::Unreachable)
    );

    // Two of three stuck: the median is stuck, nothing is dropped.
    stick_in_the_future(&world, 2, two_hours);
    let _ = log.witness(&scope, nonce).await.unwrap();
    world.keepers.skew(KeeperId(2), 0);
    let majority = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(majority.time.acks.len(), 3);
    assert!(majority.time.hi - majority.time.lo >= two_hours - 1_000_000);
}

/// IDEAL §0.1: head CAS waits for `K_S` creation — if writing `K_S` to the key
/// home fails, no segment becomes head without its key and the unused keeper
/// genesis is fenced.
#[tokio::test(start_paused = true)]
async fn failed_k_s_create_never_installs_segment_as_head() {
    use logkeeper_contract::{
        Key32, PoolId, SegmentId, SegmentKey, SegmentKeyError, SegmentKeys,
    };

    struct FailingCreateKeys(Arc<MemorySegmentKeys>);

    impl SegmentKeys for FailingCreateKeys {
        fn create<'a>(
            &'a self,
            _pool: &'a PoolId,
            _segment: SegmentId,
            _key: &'a Key32,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            Box::pin(async { Err(SegmentKeyError::Unavailable("key home write failed".into())) })
        }

        fn get<'a>(
            &'a self,
            pool: &'a PoolId,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
            self.0.get(pool, segment)
        }

        fn delete<'a>(
            &'a self,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            self.0.delete(segment)
        }
    }

    let world = World::new(Q);
    let keys = Arc::new(FailingCreateKeys(world.segment_keys.clone()));
    let writer = Log::new(
        world.keepers.port(key(1), NodeId(1), cell(), pool()),
        world.registers.clone(),
        keys,
        KeeperSet::new(world.keepers.members()),
        cell(),
        pool(),
        world.config.clone(),
        world.keepers.identities(),
        Arc::new(NoRoots),
    )
    .unwrap();
    let db = world.db(68);
    let cold = writer
        .create(&db, Bytes::from_static(b"empty"))
        .await
        .unwrap();

    let err = writer
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap_err();
    assert_eq!(err, WriteError::Unknown(Unknown { cause: UnknownCause::Keepers }));
    // Head register was never advanced to Hot without K_S.
    let after = writer.head(&db).await.unwrap().unwrap();
    assert_eq!(after.version, cold.version);
    assert!(matches!(after.value, Head::Cold { .. }));
    // Any keeper that took the parallel genesis was fenced by `prepare`.
    let created = world.keepers.all();
    assert!(!created.is_empty(), "parallel keeper genesis ran");
    for (_, _, state) in created {
        assert!(state.fenced, "unused genesis without K_S must be fenced");
    }
}

/// IDEAL §0.3 item 1 / §2.3: a fresh read never trusts a cached `Cold` head;
/// once another node wakes the database and appends, `fresh` observes the new
/// `Hot` head and committed position.
#[tokio::test(start_paused = true)]
async fn fresh_never_trusts_a_cached_cold_head() {
    let world = World::new(Q);
    let db = world.db(69);
    let writer = world.log(1);
    let reader = world.log(2);

    let cold = writer
        .create(&db, Bytes::from_static(b"empty"))
        .await
        .unwrap();
    match reader.fresh(&db).await.unwrap() {
        Fresh::Settled(head) => assert_eq!(head.version, cold.version),
        other => panic!("expected Settled(Cold), got {other:?}"),
    }

    // Another node wakes the database and appends LSN 1.
    let (hot_head, w) = hot_parts(
        writer
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let seg = hot(&hot_head);
    w.append(Lsn(1), vec![rec(b"woke")]).await.unwrap();

    // Reader's next fresh read re-reads the head register and sees Hot @ Lsn(1).
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { head, segment, query } => {
            assert_eq!(head.version, hot_head.version);
            assert_eq!(segment, seg);
            assert!(!query.fenced);
            assert!(query.committed());
            assert_eq!(query.target, Lsn(1));
        }
        other => panic!("expected Fresh::Hot after wake, got {other:?}"),
    }
}

/// Chaos regression (seed 42): `Log::trim` must not trim ahead of a lagging
/// keeper; otherwise a subsequent single-keeper WAL loss on one of the two
/// ahead keepers leaves the lagging keeper unrepairable (the surviving ahead
/// keeper trimmed the bridge records).
#[tokio::test(start_paused = true)]
async fn trim_does_not_strand_lagging_keeper_on_single_keeper_wal_loss() {
    let world = World::new(Q);
    let db = world.db(70);
    let writer = world.log(1);
    let successor = world.log(2);

    let (head, w) = wake(&writer, &db, 1).await;
    let seg = hot(&head);
    let k0 = seg.genesis.members[0].keeper;
    let k1 = seg.genesis.members[1].keeper;

    // Append LSN 1 to all three keepers.
    w.append(Lsn(1), vec![rec(b"one")]).await.unwrap();
    // Isolate k0 while appending LSNs 2..=3 to {k1, k2}, then flush a
    // checkpoint at LSN 3 and call `trim`.
    world.keepers.stop(k0);
    let a2 = w
        .append(Lsn(2), vec![rec(b"two"), rec(b"three")])
        .await
        .unwrap();
    let root = Bytes::from_static(b"root@3");
    let cp = w
        .checkpoint(Lsn(3), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(3),
        a2.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    writer.trim(&seg, &cp).await.unwrap();

    // k0 returns (still lagging at accepted=1), while k1 suffers single-keeper
    // WAL loss. Successor seals after silence: k2 must still hold 2..=3 so
    // tail repair onto k0 succeeds.
    world.keepers.restart(k0);
    world.keepers.restart_without_wal(k1);
    drop(w);
    drop(writer);
    tokio::time::sleep(Q * 2).await;

    let moved = successor
        .seal(
            &db,
            head.version,
            Next::Hot {
                checkpoint: Some(cp),
            },
        )
        .await
        .expect("tail repair onto lagging keeper must succeed after single-keeper WAL loss")
        .into_head();
    assert_eq!(hot(&moved).genesis.base, Lsn(4));
}

/// Chaos regression (seed 0): reading a dropped segment whose successor was
/// also dropped (so `recorded_end` cannot walk past the tombstoned successor)
/// must return `Refusal::Punctured`, not `Refusal::Fenced`.
#[tokio::test(start_paused = true)]
async fn reading_dropped_segment_after_successor_drop_returns_punctured() {
    let world = World::new(Q);
    let db = world.db(71);
    let writer = world.log(1);
    let reader = world.log(2);

    let (h1, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&h1);
    w1.append(Lsn(1), vec![rec(b"s1")]).await.unwrap();

    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let a2 = w2.append(Lsn(2), vec![rec(b"s2")]).await.unwrap();
    let root = Bytes::from_static(b"root@2");
    let cp2 = w2
        .checkpoint(Lsn(2), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(2),
        a2.chain,
        RootBasis::Checkpoint(Box::new(cp2.clone())),
    );
    let _w3 = w2.reseal(Some(cp2.clone())).await.unwrap();

    // Drop both s1 and s2; a fresh reader with no cached `ends` cannot walk
    // through tombstoned s2 to reach s1, yet `read(&s1, ..)` must report Punctured.
    writer.drop_segment(&s1, &cp2).await.unwrap();
    writer.drop_segment(&s2, &cp2).await.unwrap();
    assert_eq!(reader.read(&s1, Lsn(1), 16).await, Err(Refusal::Punctured));
}

/// Chaos regression (seed 561): when a minority keeper missed the quorum fence
/// while offline and returns unfenced before `drop_segment`, `drop_segment`
/// must not return `NotFenced` after deleting `K_S`; instead it treats keeper
/// byte drop as hygiene, fences and drops the lagging minority keeper, and
/// returns `Ok(())`.
#[tokio::test(start_paused = true)]
async fn drop_segment_succeeds_and_fences_lagging_minority_keeper() {
    let world = World::new(Q);
    let db = world.db(72);
    let writer = world.log(1);
    let reader = world.log(2);

    let (h1, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&h1);
    let a1 = w1.append(Lsn(1), vec![rec(b"s1")]).await.unwrap();
    let root = Bytes::from_static(b"root@1");
    let cp1 = w1
        .checkpoint(Lsn(1), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(1),
        a1.chain,
        RootBasis::Checkpoint(Box::new(cp1.clone())),
    );

    // Take one keeper offline while resealing s1 -> s2 so that keeper never
    // saw the fence on s1.
    let lagging = s1.genesis.members[0].keeper;
    world.keepers.stop(lagging);
    let _w2 = w1.reseal(Some(cp1.clone())).await.unwrap();

    // Lagging keeper returns (still `fenced == false` for s1!).
    world.keepers.restart(lagging);
    assert!(!world.keepers.state(lagging, s1.id).unwrap().fenced);

    // Drop s1: admit_drop sees quorum fenced, K_S is deleted, lagging keeper
    // is fenced & dropped as hygiene, and `drop_segment` returns Ok(()).
    writer.drop_segment(&s1, &cp1).await.unwrap();
    assert!(world.segment_keys.is_deleted(s1.id));
    assert!(world.keepers.state(lagging, s1.id).unwrap().fenced);
    assert_eq!(reader.read(&s1, Lsn(1), 16).await, Err(Refusal::Punctured));
}

/// Registers a root for `cp` so `Checkpoint::verify` can fetch it.
fn put_root(world: &World, cp: &Checkpoint, bytes: &'static [u8]) {
    world.roots.put(
        Bytes::from_static(bytes),
        cp.db.clone(),
        cp.through,
        cp.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
}

/// `checkpoint` over a sealed predecessor (RTDB resumes a pending cut across
/// a self-seal): a roll at `E(S1) = 3`, then `checkpoint(S2, 3)` is `Sealed`
/// over S1's header with the link's quorum fence certificate, verifies, and
/// lets `drop_segment(S1)` delete `K_S`.
#[tokio::test(start_paused = true)]
async fn checkpoint_covers_a_cut_at_the_end_of_a_sealed_predecessor() {
    use logkeeper_contract::CheckpointEvidence;
    let world = World::new(Q);
    let db = world.db(81);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let end = w1
        .append(Lsn(2), vec![rec(b"b"), rec(b"c")])
        .await
        .unwrap();
    // The cut is taken at 3; the writer then rolls before checkpointing it.
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_eq!(s2.genesis.base, Lsn(4));
    // S2's own path still refuses positions it does not hold.
    assert_eq!(
        w2.checkpoint(Lsn(4), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    let root = Bytes::from_static(b"root@3");
    let cp = w2
        .checkpoint(Lsn(3), root_digest(&root), Lsn(0))
        .unwrap();
    let CheckpointEvidence::Sealed { genesis, .. } = &cp.evidence else {
        panic!("expected Sealed evidence, got {:?}", cp.evidence);
    };
    assert_eq!(genesis.id(), s1.id);
    assert_eq!(cp.chain, end.chain);
    put_root(&world, &cp, b"root@3");
    cp.verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    writer.drop_segment(&s1, &cp).await.unwrap();
    assert_eq!(
        world.log(2).read(&s1, Lsn(1), 10).await,
        Err(Refusal::Punctured)
    );
}

/// A cut below `E(S1)` at a batch end of S1 is `Committed` with S1's own
/// writer seal when this process wrote S1 (a self-seal); it verifies, and
/// covers only through `through`. Not a batch end, below the chain, or past
/// the committed head is refused.
#[tokio::test(start_paused = true)]
async fn checkpoint_covers_a_batch_end_below_the_end_of_a_self_sealed_predecessor() {
    use logkeeper_contract::CheckpointEvidence;
    let world = World::new(Q);
    let db = world.db(82);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    let cut = w1
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    w1
        .append(Lsn(3), vec![rec(b"c"), rec(b"d")])
        .await
        .unwrap();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let cp = w2
        .checkpoint(Lsn(2), root_digest(b"root@2"), Lsn(0))
        .unwrap();
    let CheckpointEvidence::Committed {
        genesis,
        batch_seal,
    } = &cp.evidence
    else {
        panic!("expected Committed evidence, got {:?}", cp.evidence);
    };
    assert_eq!(genesis.id(), s1.id);
    assert_eq!((batch_seal.last, batch_seal.chain), (Lsn(2), cut.chain));
    put_root(&world, &cp, b"root@2");
    cp.verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    // It covers S1 only through 2 < E(S1) = 4.
    assert_eq!(
        writer.drop_segment(&s1, &cp).await,
        Err(WriteError::Definite(Refusal::Needed { through: Lsn(4) }))
    );
    // Not a batch end of S1.
    assert_eq!(
        w2.checkpoint(Lsn(3), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    // Outside the chain (below S1's base).
    assert_eq!(
        w2.checkpoint(Lsn(0), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    // Past the committed head.
    assert_eq!(
        w2.checkpoint(Lsn(9), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    // `last_masking` outside `[masking_base, through]`.
    assert_eq!(
        w2.checkpoint(Lsn(2), [0; 32], Lsn(3)),
        Err(Refusal::InvalidBasis)
    );
    // Only the writer of S2 can checkpoint through it: another node holds
    // no `Writer` for S2 at all (API-v1 condition 3).
    assert_eq!(w2.segment(), &s2);
}

/// The writer dies right after its cut at a batch end below `E(S1)`; another
/// node seals S1 and installs S2. The batch seals S1's keepers hold carry
/// `commit < last` (signed before their own batch was acknowledged), so they
/// are no `Committed` evidence and `checkpoint` refuses `Needed { E(S1) }`.
/// The seal the caller captured with `committed_seal` at cut time is: the
/// successor builds a verifying checkpoint from it with `committed_from`,
/// which covers S1 only through the cut; the one through `E(S1)` drops S1.
#[tokio::test(start_paused = true)]
async fn after_failover_a_predecessor_cut_below_its_end_is_needed_at_the_end() {
    let world = World::new(Q);
    let db = world.db(83);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    w1.append(Lsn(2), vec![rec(b"b")]).await.unwrap();
    // Every keeper stores the seal of every batch end, each with commit < last.
    for keeper in members(&s1) {
        let Ok(SegReply::Records { seals, .. }) = world
            .keepers
            .port(key(1), NodeId(1), cell(), pool())
            .call(
                keeper,
                SegRequest::Read {
                    segment: s1.id,
                    from: Lsn(1),
                    max: 10,
                },
            )
            .await
        else {
            panic!("expected records");
        };
        assert_eq!(
            seals.iter().map(|s| s.last).collect::<Vec<_>>(),
            [Lsn(1), Lsn(2)]
        );
        assert!(seals.iter().all(|s| s.commit < s.last));
    }
    // At cut time (cut at 1, below the eventual E = 2) the caller captures
    // the writer's committed seal with its pending cut.
    assert_eq!(w1.committed_seal(Lsn(3)), Err(Refusal::NotFound));
    // (Another node holds no `Writer` for S1, so it cannot ask at all.)
    let captured = w1.committed_seal(Lsn(1)).unwrap();
    assert_eq!(captured.last, Lsn(1));
    assert!(captured.commit >= Lsn(1));
    // The writer dies: its handle and its log.
    drop(w1);
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    let current = other.head(&db).await.unwrap().unwrap();
    let (taken, w2) = hot_parts(
        other
            .seal(
                &db,
                current.version,
                Next::Hot {
                    checkpoint: None,
                },
            )
            .await
            .unwrap(),
    );
    let s2 = hot(&taken);
    let end = s2.genesis.predecessor_end();
    assert_eq!(end, Lsn(2));
    assert_eq!(
        w2.checkpoint(Lsn(1), [0; 32], Lsn(0)),
        Err(Refusal::Needed { through: end })
    );
    // The successor builds the cut's checkpoint itself from the captured
    // seal and S1's header (from the predecessor walk).
    let pred = other.predecessor(&s2).await.unwrap().unwrap();
    assert_eq!(pred.id, s1.id);
    let below = Checkpoint::committed_from(
        pred.genesis.header(),
        Lsn(1),
        captured.chain,
        root_digest(b"root@1"),
        Lsn(0),
        captured,
    );
    put_root(&world, &below, b"root@1");
    below
        .verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    // It covers S1 only through 1 < E(S1) = 2.
    assert_eq!(
        other.drop_segment(&s1, &below).await,
        Err(WriteError::Definite(Refusal::Needed { through: end }))
    );
    // A seal for another position does not verify as this cut's evidence.
    let mut forged = below.clone();
    forged.through = Lsn(2);
    assert!(forged.verify_evidence(world.keepers.identities().as_ref()).is_err());
    let cp = w2
        .checkpoint(end, root_digest(b"root@E"), Lsn(0))
        .unwrap();
    put_root(&world, &cp, b"root@E");
    other.drop_segment(&s1, &cp).await.unwrap();
}

/// Repeated self-seals with no appends make empty segments (`base = E + 1`
/// each time). They hold no position, so a cut in the last non-empty
/// segment is found past them, and one checkpoint through `E` covers the
/// non-empty segment and every empty one.
#[tokio::test(start_paused = true)]
async fn empty_self_sealed_segments_do_not_block_coverage() {
    let world = World::new(Q);
    let db = world.db(84);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let mut chain = vec![s1.clone()];
    let mut current = w1;
    for _ in 0..3 {
        current = current.reseal(None).await.unwrap();
        let next = current.segment().clone();
        assert_eq!(next.genesis.base, Lsn(3), "an empty segment keeps base");
        chain.push(next);
    }
    let cp = current
        .checkpoint(Lsn(2), root_digest(b"root@2"), Lsn(0))
        .unwrap();
    assert_eq!(cp.genesis().id(), s1.id);
    put_root(&world, &cp, b"root@2");
    for segment in &chain[..3] {
        writer.drop_segment(segment, &cp).await.unwrap();
    }
}

/// A trim below a pending cut leaves the cut's batch seal readable from the
/// keepers: trim removes seals only below its covering checkpoint.
#[tokio::test(start_paused = true)]
async fn a_trim_below_a_pending_cut_keeps_its_seal_readable() {
    let world = World::new(Q);
    let db = world.db(85);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    let first = w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    w1.append(Lsn(2), vec![rec(b"b")]).await.unwrap();
    w1.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
    let cp = w1
        .checkpoint(Lsn(1), root_digest(b"root@1"), Lsn(0))
        .unwrap();
    assert_eq!(cp.chain, first.chain);
    put_root(&world, &cp, b"root@1");
    writer.trim(&s1, &cp).await.unwrap();
    // The pending cut at 2 (above the newest checkpoint) keeps its seal.
    let port = world.keepers.port(key(1), NodeId(1), cell(), pool());
    let mut holding = 0;
    for keeper in members(&s1) {
        if let Ok(SegReply::Records { seals, .. }) = port
            .call(
                keeper,
                SegRequest::Read {
                    segment: s1.id,
                    from: Lsn(2),
                    max: 10,
                },
            )
            .await
            && seals.iter().any(|s| s.last == Lsn(2))
        {
            holding += 1;
        }
    }
    assert!(holding >= 2, "a quorum holds the seal at 2");
    // And the writer still checkpoints through it after a roll.
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let cp2 = w2
        .checkpoint(Lsn(2), root_digest(b"root@2"), Lsn(0))
        .unwrap();
    put_root(&world, &cp2, b"root@2");
    cp2.verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    // A batch end of S2 that no quorum acknowledged is not committed yet:
    // `Uncommitted { commit }` (was `Unavailable`), with S2's commit at its
    // predecessor's end 3.
    let m = members(&s2);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w2.append(Lsn(4), vec![rec(b"d")]).await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Append
        }))
    );
    assert_eq!(
        w2.committed_seal(Lsn(4)),
        Err(Refusal::Uncommitted { commit: Lsn(3) })
    );
    assert_eq!(
        w2.checkpoint(Lsn(4), root_digest(b"root@4"), Lsn(0)),
        Err(Refusal::Uncommitted { commit: Lsn(3) })
    );
}

/// A port that answers `Append` to the keepers in `expire` with
/// `Refused(Expired)`, and to the keepers in `fence` with `Refused(Fenced)`,
/// without delivering it: those keepers never hold the batch. With `full`
/// set, it answers every `Genesis` with `Refused(Full)` without delivering
/// it. Everything else goes through.
struct ExpiringPort {
    inner: Arc<dyn KeeperPort>,
    expire: Mutex<std::collections::HashSet<KeeperId>>,
    fence: Mutex<std::collections::HashSet<KeeperId>>,
    full: std::sync::atomic::AtomicBool,
}

impl KeeperPort for ExpiringPort {
    fn key(&self) -> logkeeper_contract::KeyDigest {
        self.inner.key()
    }

    fn node(&self) -> NodeId {
        self.inner.node()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: SegRequest,
    ) -> logkeeper_contract::BoxFuture<'_, Result<SegReply, logkeeper::PortError>> {
        if matches!(request, SegRequest::Append { .. }) && self.expire.lock().contains(&keeper) {
            return Box::pin(async {
                Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Expired))
            });
        }
        if matches!(request, SegRequest::Append { .. }) && self.fence.lock().contains(&keeper) {
            return Box::pin(async {
                Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Fenced))
            });
        }
        if matches!(request, SegRequest::Genesis { .. })
            && self.full.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Box::pin(async { Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Full)) });
        }
        self.inner.call(keeper, request)
    }
}

impl World {
    fn expiring_log(&self, n: u8) -> (Log, Arc<ExpiringPort>) {
        let port = Arc::new(ExpiringPort {
            inner: self
                .keepers
                .port(key(n), NodeId(u128::from(n)), cell(), pool()),
            expire: Mutex::new(Default::default()),
            fence: Mutex::new(Default::default()),
            full: std::sync::atomic::AtomicBool::new(false),
        });
        let log = Log::new(
            port.clone(),
            self.registers.clone(),
            self.segment_keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            pool(),
            self.config.clone(),
            self.keepers.identities(),
            self.roots.clone(),
        )
        .unwrap();
        (log, port)
    }
}

/// `Expired` from the pre-send roll check: nothing was sent, so no keeper
/// holds the batch, and it can be retried on a new segment at the same position.
#[tokio::test(start_paused = true)]
async fn a_pre_send_roll_is_expired_and_no_keeper_holds_the_batch() {
    let mut world = World::new(Q);
    world.config.max_segment_records = 2;
    let db = world.db(80);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    assert_eq!(
        w1
            .append(Lsn(2), vec![rec(b"b"), rec(b"c")])
            .await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    for keeper in members(&s1) {
        assert_eq!(world.keepers.state(keeper, s1.id).unwrap().accepted, Lsn(1));
    }
    assert!(w1.needs_reseal());
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_eq!(s2.genesis.base, Lsn(2));
    assert_eq!(
        w2
            .append(Lsn(2), vec![rec(b"b"), rec(b"c")])
            .await
            .map(|a| a.end),
        Ok(Lsn(3))
    );
}

/// Every member refuses the batch `Expired`: `append` is `Expired`, and no
/// keeper holds it.
#[tokio::test(start_paused = true)]
async fn every_member_expiring_is_expired() {
    let world = World::new(Q);
    let db = world.db(81);
    let (writer, port) = world.expiring_log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    port.expire.lock().extend(members(&s1));
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    for keeper in members(&s1) {
        assert_eq!(world.keepers.state(keeper, s1.id).unwrap().accepted, Lsn(1));
    }
    assert!(w1.needs_reseal());
    port.expire.lock().clear();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_eq!(s2.genesis.base, Lsn(2));
    assert_eq!(
        w2
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// One member accepts and the others refuse `Expired`: the batch may still
/// land through a later fence, so `append` is `Unknown(Append)`, not
/// `Expired`. After the reseal, the recovered end says whether it landed.
#[tokio::test(start_paused = true)]
async fn a_minority_accept_among_expiries_is_unknown() {
    let world = World::new(Q);
    let db = world.db(82);
    let (writer, port) = world.expiring_log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&s1);
    port.expire.lock().extend([m[1], m[2]]);
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    assert_eq!(world.keepers.state(m[0], s1.id).unwrap().accepted, Lsn(2));
    assert!(w1.needs_reseal());
    port.expire.lock().clear();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let landed = s2.genesis.base == Lsn(3);
    assert!(landed || s2.genesis.base == Lsn(2), "{:?}", s2.genesis.base);
    let page = writer.read(&s1, Lsn(1), 10).await.unwrap();
    let held: Vec<_> = page.records.iter().map(|(_, r)| r.bytes.clone()).collect();
    if landed {
        assert_eq!(held, vec![Bytes::from_static(b"a"), Bytes::from_static(b"b")]);
        assert_eq!(
            w2.append(Lsn(2), vec![rec(b"b")]).await,
            Err(WriteError::Definite(Refusal::Gap { accepted: Lsn(2) }))
        );
    } else {
        assert_eq!(held, vec![Bytes::from_static(b"a")]);
        assert_eq!(
            w2
                .append(Lsn(2), vec![rec(b"b")])
                .await
                .map(|a| a.end),
            Ok(Lsn(2))
        );
    }
}

/// KEYREUSE-v1: every genesis attempt draws its own data key. With one keeper
/// per zone stopped, most wakes lose a genesis attempt and leave an orphan K_S
/// beside the installed segment's. Every K_S ever created wraps a distinct
/// data key, so an orphan K_S opens nothing the installed segment sealed, and
/// dropping the installed K_S erases its records even while orphans live.
#[tokio::test(start_paused = true)]
async fn a_genesis_retry_leaves_an_orphan_k_s_that_decrypts_nothing() {
    use logkeeper_contract::{open_record_payload, seal_record_payload};

    let world = World::new(Q);
    for m in world.keepers.members().iter().filter(|m| m.keeper.0 > 3) {
        world.keepers.stop(m.keeper);
    }
    let writer = world.log(1);
    let mut installed = Vec::new();
    for n in 0..16u128 {
        let db = world.db(7000 + n);
        installed.push(hot(&wake(&writer, &db, 1).await.0).id);
    }
    let created = world.segment_keys.created();
    let orphans: Vec<_> = created
        .iter()
        .filter(|(segment, _)| !installed.contains(segment))
        .collect();
    assert!(
        orphans.len() >= 2,
        "stopped keepers force genesis retries: {} K_S for {} segments",
        created.len(),
        installed.len()
    );
    assert_eq!(
        world.segment_keys.shared_data_key(),
        None,
        "two K_S wrap the same data key"
    );
    for (segment, key) in created.iter().filter(|(s, _)| installed.contains(s)) {
        let sealed = seal_record_payload(key, *segment, Lsn(1), false, b"secret").unwrap();
        assert_eq!(
            open_record_payload(key, *segment, Lsn(1), false, &sealed).unwrap(),
            b"secret"
        );
        for (_, orphan_key) in &orphans {
            assert!(
                open_record_payload(orphan_key, *segment, Lsn(1), false, &sealed).is_err(),
                "an orphan K_S opens the installed segment {segment:?}"
            );
        }
    }
}

// ---- API-v1 §5.1: every Definite refusal changes nothing (c5) ----

/// A register store over `inner` with switchable faults: `fail_get` fails
/// every read (`RegisterError::Failed`); `ambiguous_put` answers every put
/// `Ambiguous` without writing it, and from then on fails every read, so
/// the nonce re-read cannot settle it.
struct FaultyRegisters {
    inner: Arc<MemoryRegisters>,
    fail_get: std::sync::atomic::AtomicBool,
    ambiguous_put: std::sync::atomic::AtomicBool,
    put_tried: std::sync::atomic::AtomicBool,
}

impl FaultyRegisters {
    fn over(inner: Arc<MemoryRegisters>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            fail_get: Default::default(),
            ambiguous_put: Default::default(),
            put_tried: Default::default(),
        })
    }
}

impl logkeeper::RegisterStore for FaultyRegisters {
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

    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: logkeeper::Condition,
    ) -> logkeeper_contract::BoxFuture<'a, Result<logkeeper::Tag, logkeeper::RegisterError>> {
        use std::sync::atomic::Ordering::Relaxed;
        if self.ambiguous_put.load(Relaxed) {
            self.put_tried.store(true, Relaxed);
            return Box::pin(async { Err(logkeeper::RegisterError::Ambiguous) });
        }
        self.inner.put(key, bytes, condition)
    }
}

impl World {
    /// Node `n`'s log with its heads in `registers`.
    fn log_over(&self, n: u8, registers: Arc<dyn logkeeper::RegisterStore>) -> Log {
        Log::new(
            self.keepers
                .port(key(n), NodeId(u128::from(n)), cell(), pool()),
            registers,
            self.segment_keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            pool(),
            self.config.clone(),
            self.keepers.identities(),
            self.roots.clone(),
        )
        .unwrap()
    }

    /// Asserts that no member of `segment` accepted a position above `end`:
    /// nothing a refused append carried reached any keeper.
    fn assert_none_above(&self, segment: &SegmentRef, end: Lsn) {
        for keeper in members(segment) {
            let accepted = self.keepers.state(keeper, segment.id).unwrap().accepted;
            assert!(accepted <= end, "{keeper:?} accepted {accepted:?} > {end:?}");
        }
    }
}

/// `Fenced`, class D: once the writer's own segment is fenced, its next
/// append refuses `Definite(Fenced)` before sending: no keeper's `accepted`
/// moves.
#[tokio::test(start_paused = true)]
async fn a_fenced_writer_refuses_definitely_before_sending() {
    let world = World::new(Q);
    let db = world.db(90);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    writer.fence(&segment).await.unwrap();
    assert_eq!(
        w.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(1));
}

/// OQ-7, a BEHAVIOUR CHANGE: a member answers `Fenced` while another accepted
/// the batch without a quorum. That batch may still land through the
/// fencer's repair, so the append is `Unknown(Append)`, not `Fenced`. The
/// reseal's recovered end decides (§5.3): the batch landed iff `E >= last`.
#[tokio::test(start_paused = true)]
async fn a_fenced_reply_with_a_minority_accept_is_unknown() {
    let world = World::new(Q);
    let db = world.db(91);
    let (writer, port) = world.expiring_log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&s1);
    port.fence.lock().insert(m[1]);
    port.expire.lock().insert(m[2]);
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Append
        }))
    );
    assert_eq!(world.keepers.state(m[0], s1.id).unwrap().accepted, Lsn(2));
    assert!(w1.needs_reseal());
    port.fence.lock().clear();
    port.expire.lock().clear();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let end = s2.genesis.predecessor_end();
    let landed = end >= Lsn(2);
    assert!(landed || end == Lsn(1), "{end:?}");
    let held = writer.read(&s1, Lsn(1), 10).await.unwrap().records.len();
    assert_eq!(held, if landed { 2 } else { 1 });
}

/// `Gap`, class C: an append out of turn refuses before sending; no
/// keeper's `accepted` moves, and the writer keeps appending in turn.
#[tokio::test(start_paused = true)]
async fn append_out_of_turn_is_a_gap_and_sends_nothing() {
    let world = World::new(Q);
    let db = world.db(92);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    for at in [Lsn(1), Lsn(3), Lsn(9)] {
        assert_eq!(
            w.append(at, vec![rec(b"x")]).await,
            Err(WriteError::Definite(Refusal::Gap { accepted: Lsn(1) }))
        );
    }
    world.assert_none_above(&segment, Lsn(1));
    assert!(!w.needs_reseal());
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// `Full`, class D: every genesis candidate refuses `Full`, so the CAS is
/// never attempted: the head is unchanged and no keeper holds a segment.
/// (Stand-in: `MemoryKeepers` keepers have no capacity knob, so the port
/// answers each `Genesis` with the keeper's own `Refused(Full)`.)
#[tokio::test(start_paused = true)]
async fn genesis_refused_full_leaves_the_head_unchanged() {
    let world = World::new(Q);
    let db = world.db(93);
    let (writer, port) = world.expiring_log(1);
    let cold = writer.create(&db, Bytes::from_static(b"r")).await.unwrap();
    port.full.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        writer
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::Full))
    );
    assert_eq!(writer.head(&db).await.unwrap(), Some(cold));
    assert!(world.keepers.all().is_empty(), "no keeper holds a segment");
}

/// `TooLarge`, class C: a batch over `MAX_APPEND_RECORDS` refuses before
/// sending; no keeper's `accepted` moves.
#[tokio::test(start_paused = true)]
async fn an_oversized_batch_is_too_large_and_sends_nothing() {
    let world = World::new(Q);
    let db = world.db(94);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let max = logkeeper_contract::MAX_APPEND_RECORDS;
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"x"); max + 1])
            .await,
        Err(WriteError::Definite(Refusal::TooLarge { max }))
    );
    world.assert_none_above(&segment, Lsn(1));
    assert!(!w.needs_reseal());
}

/// `Unreachable`, class D, the append half: a writer broken by an earlier
/// unknown append refuses its next append `Definite(Unreachable)` before
/// sending anything, even once every member is back: no `accepted` moves.
#[tokio::test(start_paused = true)]
async fn a_degraded_writer_refuses_definitely_before_sending() {
    let world = World::new(Q);
    let db = world.db(95);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Append
        }))
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    assert!(w.needs_reseal());
    assert_eq!(
        w.append(Lsn(3), vec![rec(b"c")]).await,
        Err(WriteError::Definite(Refusal::Unreachable))
    );
    world.assert_none_above(&segment, Lsn(2));
}

/// The design partner's condition 5 on the seal path: the fence was sent
/// and reached no quorum, so the seal is `Unknown(Keepers)`, not a definite
/// `Unreachable`; the head is unchanged (the spec's
/// `..._is_unreachable_and_writes_nothing`, renamed).
#[tokio::test(start_paused = true)]
async fn a_seal_whose_fence_reaches_no_quorum_is_unknown_and_writes_nothing() {
    let world = World::new(Q);
    let db = world.db(96);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    tokio::time::sleep(Q * 2).await;
    let sealer = world.log(2);
    assert_eq!(
        sealer
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Keepers
        }))
    );
    assert_eq!(sealer.head(&db).await.unwrap(), Some(head));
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
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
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
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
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
    let cold = writer.create(&db, Bytes::from_static(b"r")).await.unwrap();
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

// ---- API-v1 conditions 3 and 4: the Writer capability (c7) ----

/// API-v1 condition 3: `seal(Next::Hot)` returns the head and the only
/// writer of its segment, and appends go through that writer alone and
/// land; every other next (a park, a terminal end) returns
/// `Sealed::Settled`, and a seal over the held writer fences it.
#[tokio::test(start_paused = true)]
async fn seal_hot_returns_the_only_writer() {
    let world = World::new(Q);
    let db = world.db(99);
    let log = world.log(1);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let sealed = log
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap();
    assert!(matches!(&sealed, Sealed::Hot { .. }));
    let (head, writer) = hot_parts(sealed);
    let segment = hot(&head);
    assert_eq!(writer.segment(), &segment);
    assert_eq!(log.head(&db).await.unwrap(), Some(head.clone()));
    let appended = writer
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    assert_eq!(appended.end, Lsn(2));
    let holding = members(&segment)
        .into_iter()
        .filter(|k| world.keepers.state(*k, segment.id).unwrap().accepted == Lsn(2))
        .count();
    assert!(holding >= 2, "a quorum holds the writer's batch");

    let parked = log
        .seal(
            &db,
            head.version,
            Next::Park {
                root: Bytes::from_static(b"r@2"),
                through: Lsn(2),
                chain: appended.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    assert!(matches!(&parked, Sealed::Settled(h) if matches!(h.value, Head::Cold { through: Lsn(2), .. })));
    // The park fenced the writer's segment: its handle refuses definitely.
    assert_eq!(
        writer.append(Lsn(3), vec![rec(b"c")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    let parked = parked.into_head();
    let Head::Cold {
        root,
        through,
        chain,
        basis,
        ..
    } = parked.value.clone()
    else {
        panic!("expected a parked head, got {:?}", parked.value)
    };
    world.roots.put(root, db.clone(), through, chain, basis);
    let ended = log
        .seal(
            &db,
            parked.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(2),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(ended, Sealed::Settled(_)));
}

/// A seal over a writer this process holds marks it fenced before it fences
/// the segment: the held writer's next append is `Definite(Fenced)` before
/// anything is sent (no keeper's `accepted` moves), and it needs a reseal;
/// the new writer appends at `E + 1`.
#[tokio::test(start_paused = true)]
async fn a_seal_over_a_held_writer_makes_its_appends_definitely_fenced() {
    let world = World::new(Q);
    let db = world.db(100);
    let log = world.log(1);
    let (head, held) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    held.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let (_next, successor) = hot_parts(
        log.seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(
        held.append(Lsn(2), vec![rec(b"late")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(1));
    assert!(held.needs_reseal());
    assert_eq!(
        successor
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// Dropping a writer stops its beacons and does not fence its segment: right
/// after the drop the segment is unfenced, and after `2q` of silence another
/// node fences and seals it without `NotSilent` (a live writer's beacons, every
/// `q/3`, would refuse it). The keys the drop zeroizes are observable only
/// indirectly here: the handle takes its core's secrets on drop (`src/writer.rs`)
/// and `Signer` is `ZeroizeOnDrop` (the compile-time bound in
/// `contract/src/sign.rs::tests::a_signer_is_zeroize_on_drop`).
#[tokio::test(start_paused = true)]
async fn a_dropped_writer_zeroizes_its_keys_and_stops_beaconing() {
    let world = World::new(Q);
    let db = world.db(101);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    drop(writer);
    let reader = world.log(3);
    assert!(
        !reader.query(&segment).await.unwrap().fenced,
        "dropping a writer does not fence its segment"
    );
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
    }
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    let (moved, _successor) = hot_parts(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(hot(&moved).genesis.predecessor_end(), Lsn(1));
}

/// `Writer::reseal` returns its writer when the refusal was decided before
/// any fence request was sent: a handover checkpoint whose root does not
/// fetch is `RootUnavailable`, nothing is fenced, the head is unchanged, and
/// the returned writer keeps appending at the next position.
#[tokio::test(start_paused = true)]
async fn a_refused_reseal_before_the_fence_returns_the_writer() {
    let world = World::new(Q);
    let db = world.db(102);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    // Its root was never flushed: the handover cannot verify.
    let cp = writer
        .checkpoint(Lsn(1), root_digest(b"never-flushed"), Lsn(0))
        .unwrap();
    let ResealFailed { error, writer } = writer.reseal(Some(cp)).await.unwrap_err();
    assert!(
        matches!(
            error,
            WriteError::Definite(Refusal::RootUnavailable | Refusal::InvalidBasis)
        ),
        "{error:?}"
    );
    let writer = writer.expect("refused before any fence: the writer comes back");
    assert_eq!(writer.segment(), &segment);
    assert!(!writer.needs_reseal());
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
    }
    assert_eq!(log.head(&db).await.unwrap(), Some(head));
    assert_eq!(
        writer
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// TM3: a terminal head is never resealed. The writer of the final segment
/// (fenced by the terminal seal) asks to reseal and gets
/// `Definite(Ended { current })` and no writer back; the head stays ended.
#[tokio::test(start_paused = true)]
async fn a_reseal_of_a_terminal_head_is_ended_and_returns_no_writer() {
    let world = World::new(Q);
    let db = world.db(103);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let ended = log
        .seal(
            &db,
            head.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(1),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    let failed = writer.reseal(None).await.unwrap_err();
    assert_eq!(
        failed.error,
        WriteError::Definite(Refusal::Ended {
            current: Box::new(ended.clone())
        })
    );
    assert!(failed.writer.is_none());
    assert_eq!(log.head(&db).await.unwrap(), Some(ended));
}
