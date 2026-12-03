//! The r4 log over in-process keepers: the contract suite, then the faults
//! only keepers can have (SPEC r4 §2.4, §4, §9 Q1, Q3, Q9).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use journal_contract::conformance::log::{LogHarness, run};
use journal_contract::next::log::{
    Answer, CellId, DbId, DbRef, FenceCertificate, Head, SignedFenced, KeeperId, LogError, LogResult, LossEvidence, Lsn, Next, NodeId, PoolId,
    Predecessor, Record, RootBasis, SegmentRef, Versioned, chain_base, chain_fold,
};

use super::keeper::{SegReply, SegRequest};
use super::memory::MemoryKeepers;
use super::port::KeeperPort;
use super::register::{MemoryRegisters, RegisterFaults};
use super::{Fresh, KeeperSet, Log, LogConfig};
use journal_contract::next::log::Feed;

const Q: Duration = Duration::from_millis(1000);

struct World {
    keepers: MemoryKeepers,
    registers: Arc<MemoryRegisters>,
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
        let keepers = MemoryKeepers::new(6, 3, u64::try_from(quiet.as_millis()).unwrap());
        let mut config = LogConfig::new(quiet);
        config.call_timeout = Duration::from_millis(200);
        config.retries = 1;
        config.fresh_deadline = Duration::from_secs(3);
        Self {
            keepers,
            registers: Arc::new(MemoryRegisters::new()),
            config,
        }
    }

    /// Keepers that expire empty segments after `expiry`.
    fn with_expiry(quiet: Duration, expiry: Duration) -> Self {
        let mut world = Self::new(quiet);
        world.keepers = MemoryKeepers::new(6, 3, u64::try_from(quiet.as_millis()).unwrap())
            .with_expiry(u64::try_from(expiry.as_millis()).unwrap())
            .unwrap();
        world
    }

    fn log_in(&self, n: u8, pool: PoolId) -> Log {
        Log::new(
            self.keepers
                .port(key(n), NodeId(u128::from(n)), cell(), pool.clone()),
            self.registers.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            pool,
            self.config.clone(),
            self.keepers.identities(),
        )
        .unwrap()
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
    fn node(&self, n: u8) -> Log {
        self.log(n)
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
    fn verifier(&self) -> Arc<dyn journal_contract::next::log::IdentityVerifier> {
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

async fn wake(log: &Log, db: &DbRef, n: u8) -> Versioned<Head> {
    let cold = log.create(db, Bytes::from_static(b"root")).await.unwrap();
    log.seal(db, cold.version, Next::Hot { writer: key(n), checkpoint: None })
        .await
        .unwrap()
}

fn members(segment: &SegmentRef) -> Vec<KeeperId> {
    segment.genesis.members.iter().map(|m| m.keeper).collect()
}

#[tokio::test(start_paused = true)]
async fn the_log_conforms_to_the_contract() {
    run(&World::new(Q)).await;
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
            a.seal(&db, cold.version, Next::Hot { writer: key(1), checkpoint: None }),
            b.seal(&db, cold.version, Next::Hot { writer: key(2), checkpoint: None }),
        );
        let (winner, loser, winner_log, loser_log) = match (ra, rb) {
            (Ok(head), Err(LogError::Moved { .. })) => (head, 2u8, a, b),
            (Err(LogError::Moved { .. }), Ok(head)) => (head, 1u8, b, a),
            other => panic!("round {round}: exactly one seal must win: {other:?}"),
        };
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
            loser_log.append(&segment, Lsn(1), vec![rec(b"x")]).await,
            Err(LogError::NotWriter)
        );
        assert_eq!(
            winner_log
                .append(&segment, Lsn(1), vec![rec(b"y")])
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a"), rec(b"b"), rec(b"c")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    assert_eq!(other.fence(&segment).await, Err(LogError::Unavailable));
    assert_eq!(
        other
            .seal(&db, head.version, Next::Hot { writer: key(2), checkpoint: None })
            .await,
        Err(LogError::Unavailable)
    );
    assert_eq!(writer.fence(&segment).await, Err(LogError::Unavailable));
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
    let moved = other
        .seal(&db, head.version, Next::Hot { writer: key(2), checkpoint: None })
        .await
        .unwrap();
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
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
                Next::End {
                    root: None,
                    successor: None,
                    lost: false,
                    evidence: None,
                    durable: None,
                }
            )
            .await,
        Err(LogError::Unavailable),
        "without the declaration a minority fence refuses"
    );
    let lost = |evidence| Next::End {
        root: None,
        successor: Some((pool(), DbId(3))),
        lost: true,
        evidence,
        durable: None,
    };
    let named = |keepers: &[KeeperId]| LossEvidence {
        keepers: keepers.to_vec(),
        statement: Bytes::from_static(b"terminated"),
    };
    for evidence in [None, Some(named(&m[..1])), Some(named(&[m[0], m[0]]))] {
        assert_eq!(
            writer.seal(&db, head.version, lost(evidence)).await,
            Err(LogError::UnprovenLoss),
            "a declared loss needs evidence naming two members"
        );
    }
    let ended = writer
        .seal(&db, head.version, lost(Some(named(&m[..2]))))
        .await
        .unwrap();
    let Head::End {
        lost: true,
        end: Lsn(0),
        chain,
        basis,
        ..
    } = ended.value.clone()
    else {
        panic!("expected a declared loss, got {:?}", ended.value)
    };
    // The loss carries its evidence and minority certificate, so any
    // reader re-checks it: the successor adopts on it.
    assert!(matches!(&basis, RootBasis::Lost { evidence, .. } if evidence.keepers == m[..2]));
    assert_eq!(ended.value.check_basis(&*world.keepers.identities()), Ok(()));
    let successor = world.db(3);
    writer
        .adopt(
            &successor,
            Bytes::from_static(b"r"),
            Lsn(0),
            chain,
            basis.clone(),
            Lsn(0),
            // `D′` is a new id: it starts at 1.
            journal_contract::next::log::HeadVersion(0),
        )
        .await
        .unwrap();
    // The same minority certificate as a plain park is refused.
    let RootBasis::Lost { certificate, .. } = basis else { unreachable!() };
    assert_eq!(
        writer
            .adopt(
                &world.db(4),
                Bytes::from_static(b"r"),
                Lsn(0),
                chain,
                RootBasis::sealed(&segment, Lsn(0), certificate),
                Lsn(0),
                journal_contract::next::log::HeadVersion(0),
            )
            .await,
        Err(LogError::InvalidFence)
    );
}

/// A declared loss keeps the newest durable flush root: D flushes at r,
/// the writer's seal covers r, two keepers are lost, and the declaration
/// names r. The End records `through = r` with the root's chain, proved by
/// the seal alone; acknowledged writes above r are lost. Forged durable
/// entries are refused before anything is fenced.
#[tokio::test(start_paused = true)]
async fn a_declared_loss_keeps_the_newest_durable_root() {
    use journal_contract::next::log::{DurableRoot, root_digest};
    let world = World::new(Q);
    let db = world.db(2);
    let writer = world.log(1);
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let records = [rec(b"a"), rec(b"b"), rec(b"c"), rec(b"d")];
    writer
        .append(&segment, Lsn(1), records[..2].to_vec())
        .await
        .unwrap();
    writer
        .append(&segment, Lsn(3), records[2..3].to_vec())
        .await
        .unwrap();
    // The flush root at r = 3, durable, with the writer's seal there.
    let r = Lsn(3);
    let chain = chain_fold(chain_base(segment.id), &records[..3]);
    let seal = writer.durable_seal(&segment, r).unwrap();
    assert_eq!((seal.last, seal.chain), (r, chain));
    assert!(seal.commit >= r);
    assert_eq!(
        writer.durable_seal(&segment, Lsn(1)),
        Err(LogError::NotFound),
        "1 is no batch end"
    );
    let root = Bytes::from_static(b"root@3");
    let durable = DurableRoot {
        root: root_digest(&root),
        through: r,
        chain,
        seal,
        last_masking: Lsn(0),
    };
    // Acknowledged above the root, then two keepers are lost.
    writer
        .append(&segment, Lsn(4), records[3..].to_vec())
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[0]);
    world.keepers.stop(m[1]);
    let evidence = Some(LossEvidence {
        keepers: m[..2].to_vec(),
        statement: Bytes::from_static(b"terminated"),
    });
    let declare = |durable: Option<DurableRoot>, root: Option<Bytes>, lost: bool| Next::End {
        root,
        successor: Some((pool(), DbId(3))),
        lost,
        evidence: if lost { evidence.clone() } else { None },
        durable,
    };
    // Forged entries: wrong chain, another key's seal, commit < through,
    // through not at a batch end, another root, and durable without loss.
    let other = super::sign_seal(
        &journal_contract::next::log::Signer::from_seed(&[9; 32]),
        segment.id,
        r,
        chain,
        r,
    );
    let mut low = seal;
    low.commit = Lsn(2);
    let forged = [
        DurableRoot {
            chain: [7; 32],
            ..durable
        },
        DurableRoot {
            seal: other,
            ..durable
        },
        DurableRoot { seal: low, ..durable },
        DurableRoot {
            through: Lsn(2),
            chain: chain_fold(chain_base(segment.id), &records[..2]),
            ..durable
        },
    ];
    for entry in forged {
        assert_eq!(
            writer
                .seal(&db, head.version, declare(Some(entry), Some(root.clone()), true))
                .await,
            Err(LogError::InvalidBasis),
            "{entry:?}"
        );
    }
    assert_eq!(
        writer
            .seal(
                &db,
                head.version,
                declare(Some(durable), Some(Bytes::from_static(b"other")), true)
            )
            .await,
        Err(LogError::InvalidBasis),
        "the End's root is the durable one"
    );
    assert_eq!(
        writer
            .seal(&db, head.version, declare(Some(durable), Some(root.clone()), false))
            .await,
        Err(LogError::InvalidBasis),
        "a durable root comes only with a declared loss"
    );
    let ended = writer
        .seal(&db, head.version, declare(Some(durable), Some(root.clone()), true))
        .await
        .unwrap();
    let Head::End {
        lost: true,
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
    assert_eq!(basis.sealed_at(), Some((segment.id, r)));
    assert_eq!(ended.value.recorded(), r);
    assert_eq!(ended.value.check_basis(&*world.keepers.identities()), Ok(()));
    // The successor adopts the durable root.
    writer
        .adopt(
            &world.db(3),
            root,
            r,
            chain,
            basis,
            Lsn(0),
            journal_contract::next::log::HeadVersion(0),
        )
        .await
        .unwrap();
}

/// Every reader of a stored head checks its root basis: a Cold stripped
/// of its basis, a non-lost End on a minority certificate, and an End
/// whose `lost` disagrees with its basis are refused by the wake path,
/// and the history walk does not take them as recorded ends.
#[tokio::test]
async fn a_stripped_or_minority_head_is_refused_by_the_wake_path() {
    use super::register::{Condition, RegisterStore, head_key};
    use journal_contract::next::log::{HeadRecord, HeadVersion};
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
                .put(&head_key(&record.db), Bytes::from(record.bytes()), Condition::Absent)
                .await
                .unwrap();
        }
    };
    // A real park, to take a genuine chain and a minority of its fence.
    let db = world.db(40);
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer.append(&segment, Lsn(1), vec![rec(b"a")]).await.unwrap();
    let chain = chain_fold(chain_base(segment.id), &[rec(b"a")]);
    let parked = writer
        .seal(
            &db,
            head.version,
            Next::Cold {
                root: Bytes::from_static(b"r@1"),
                through: Lsn(1),
                chain,
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    let Head::Cold { basis, .. } = parked.value.clone() else { panic!() };
    let RootBasis::Segment { certificate, .. } = basis.clone() else { panic!() };
    let mut minority = certificate.clone();
    minority.replies.truncate(1);
    let cold = |basis| Head::Cold {
        root: Bytes::from_static(b"r@1"),
        through: Lsn(1),
        chain,
        basis,
        last_masking: Lsn(0),
    };
    let cases = [
        (cold(RootBasis::Empty), LogError::InvalidBasis),
        (cold(RootBasis::sealed(&segment, Lsn(1), minority.clone())), LogError::InvalidFence),
    ];
    for (n, (forged, error)) in cases.into_iter().enumerate() {
        let target = world.db(41 + n as u128);
        plant(&target, forged).await;
        let current = writer.head(&target).await.unwrap().unwrap();
        assert_eq!(
            writer
                .seal(&target, current.version, Next::Hot { writer: key(1), checkpoint: None })
                .await,
            Err(error)
        );
    }
    // Ends: a minority certificate on a plain end, and `lost` without
    // the loss's basis. Neither is admitted where a basis is read.
    let end = |basis, lost| Head::End {
        end: Lsn(1),
        root: Some(Bytes::from_static(b"r@1")),
        chain,
        basis,
        successor: None,
        lost,
        last_masking: Lsn(0),
    };
    assert_eq!(
        end(RootBasis::sealed(&segment, Lsn(1), minority), false).check_basis(&*world.keepers.identities()),
        Err(LogError::InvalidFence)
    );
    assert_eq!(end(basis.clone(), true).check_basis(&*world.keepers.identities()), Err(LogError::UnprovenLoss));
    assert_eq!(end(basis, false).check_basis(&*world.keepers.identities()), Ok(()));
}

/// T2: a reader never answers a target that is not committed. A record
/// accepted by one keeper only (the writer then dies) is never served;
/// after a failover the reader answers on the new head.
#[tokio::test(start_paused = true)]
async fn t2_a_reader_never_answers_an_uncommitted_target() {
    let world = World::new(Q);
    let db = world.db(3);
    let writer = world.log(1);
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        writer
            .append(&segment, Lsn(2), vec![rec(b"only-one")])
            .await,
        Err(LogError::Unavailable)
    );
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(2)
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    drop(writer); // the writer dies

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
        Err(LogError::Unavailable) => {}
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
    let moved = other
        .seal(&db, current.version, Next::Hot { writer: key(2), checkpoint: None })
        .await
        .unwrap();
    let recorded = hot(&moved).genesis.floor();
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer.append(&segment, Lsn(1), vec![rec(b"a")]).await.unwrap();
    let reader = world.log(2);
    let target = |fresh: LogResult<Fresh>| match fresh {
        Ok(Fresh::Hot { query, .. }) => query.target,
        other => panic!("expected a hot read, got {other:?}"),
    };
    assert_eq!(target(reader.fresh(&db).await), Lsn(1));
    // The ack lands between the two reads.
    writer.append(&segment, Lsn(2), vec![rec(b"b")]).await.unwrap();
    assert_eq!(target(reader.fresh(&db).await), Lsn(2));
    // Concurrent reads invoked after the ack all see it.
    writer.append(&segment, Lsn(3), vec![rec(b"c")]).await.unwrap();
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let reader = world.log(3);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!(query.target, Lsn(1)),
        other => panic!("unexpected {other:?}"),
    }
    let moved = writer
        .seal(&db, head.version, Next::Hot { writer: key(1), checkpoint: None })
        .await
        .unwrap();
    let query = reader.query(&segment).await.unwrap();
    assert!(query.fenced);
    assert_eq!(query.answerable(Lsn(1)), Answer::Reread);
    let successor = hot(&moved);
    writer
        .append(&successor, Lsn(2), vec![rec(b"b")])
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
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

    // Readers: an all-unfenced quorum (m1, m2) answers.
    let reader = world.log(3);
    let query = reader.query(&segment).await.unwrap();
    assert!(!query.fenced, "an all-unfenced quorum answered: {query:?}");
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!(query.target, Lsn(1)),
        other => panic!("unexpected {other:?}"),
    }

    // The writer's append commits on m1, m2; m0 refuses Fenced.
    assert_eq!(
        writer
            .append(&segment, Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(writer.needs_reseal(segment.id));
    assert_eq!(
        writer.append(&segment, Lsn(3), vec![rec(b"c")]).await,
        Err(LogError::Fenced)
    );
    // Self-seal: fence as writer, recover, new members, CAS.
    let resealed = writer.reseal(&db).await.unwrap();
    let successor = hot(&resealed);
    assert_eq!(successor.genesis.base, Lsn(3));
    assert_eq!(
        writer
            .append(&successor, Lsn(3), vec![rec(b"c")])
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        writer
            .append(&segment, Lsn(2), vec![rec(b"timed-out")])
            .await,
        Err(LogError::Unavailable)
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    let chain = chain_fold(chain_base(segment.id), &[rec(b"a"), rec(b"timed-out")]);
    let park = |through| Next::Cold {
        root: Bytes::from_static(b"root@1"),
        through: Lsn(through),
        chain,
        leaves: Vec::new(),
        last_masking: Lsn(0),
    };
    assert_eq!(
        writer.seal(&db, head.version, park(1)).await,
        Err(LogError::TailBeyondRoot { end: Lsn(2) })
    );
    let parked = writer.seal(&db, head.version, park(2)).await.unwrap();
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    // One beacon round (one message per member) is lost.
    world.keepers.drop_beacons(3);
    let other = world.log(2);
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        match other.fence(&segment).await {
            Err(LogError::NotSilent { .. }) => {}
            other => panic!("a live writer looked silent: {other:?}"),
        }
    }
    assert!(!writer.needs_reseal(segment.id));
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
            Next::End {
                root: None,
                successor: None,
                lost: false,
                evidence: None,
                durable: None,
            }
        )
        .await,
        Err(LogError::Busy)
    );
    world.registers.fault(RegisterFaults {
        busy: 0,
        ambiguous: 1,
    });
    let ended = log
        .seal(
            &db,
            cold.version,
            Next::End {
                root: None,
                successor: None,
                lost: false,
                evidence: None,
                durable: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(ended.value, Head::End { .. }));
    assert!(world.registers.keys()[0].starts_with("head/pool/"));
}

/// A reader with no memory of the seals finds a sealed segment's recorded
/// end by walking predecessors from the head.
#[tokio::test(start_paused = true)]
async fn reads_of_old_segments_stop_at_the_recorded_end() {
    let world = World::new(Q);
    let db = world.db(9);
    let writer = world.log(1);
    let first = wake(&writer, &db, 1).await;
    let s1 = hot(&first);
    writer
        .append(&s1, Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let second = writer
        .seal(&db, first.version, Next::Hot { writer: key(1), checkpoint: None })
        .await
        .unwrap();
    let s2 = hot(&second);
    writer.append(&s2, Lsn(3), vec![rec(b"c")]).await.unwrap();
    let third = writer
        .seal(&db, second.version, Next::Hot { writer: key(1), checkpoint: None })
        .await
        .unwrap();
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[2]);
    writer
        .append(&segment, Lsn(3), vec![rec(b"c")])
        .await
        .unwrap();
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
    for forged in [rec(b"evil"), Record::masking(Bytes::from_static(b"c"))] {
        assert_eq!(
            attacker.call(m[2], repair(forged)).await,
            Ok(SegReply::Refused(super::keeper::SegRefusal::Forged))
        );
    }
    assert_eq!(
        world.keepers.state(m[2], segment.id).unwrap().accepted,
        Lsn(2)
    );

    // An honest seal recovers E = 3 with the writer's own record.
    let other = world.log(2);
    let moved = other
        .seal(&db, head.version, Next::Hot { writer: key(2), checkpoint: None })
        .await
        .unwrap();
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    for (at, bytes) in [(1, b"a"), (2, b"b"), (3, b"c")] {
        writer
            .append(&segment, Lsn(at), vec![rec(bytes)])
            .await
            .unwrap();
    }
    // A beacon carries the signed commit index 3.
    tokio::time::sleep(Duration::from_millis(50)).await;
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
                      seal: journal_contract::next::log::BatchSeal,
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
        sealer.admit(&successor(1, seal_at(1)), &segment).await,
        Err(LogError::InvalidFence)
    );
    // A forged keeper signature, or fewer than a quorum: refused.
    let mut forged = certificate.clone();
    forged.replies[0].signature.signature[0] ^= 1;
    assert_eq!(
        sealer.admit(&with_fence(3, seal_at(3), forged), &segment).await,
        Err(LogError::InvalidFence)
    );
    // A reply signed by a key the cell CA never issued for that keeper.
    let mut impostor = certificate.clone();
    impostor.replies[0] = SignedFenced::sign(
        &crate::stream::log::identity::TestIdentities::untrusted(impostor.replies[0].keeper, 9),
        segment.id,
        Lsn(3),
        seal_at(3).chain,
        impostor.replies[0].at_ms,
    )
    .unwrap();
    assert_eq!(
        sealer.admit(&with_fence(3, seal_at(3), impostor), &segment).await,
        Err(LogError::InvalidFence)
    );
    let mut minority = certificate.clone();
    minority.replies.truncate(1);
    assert_eq!(
        sealer.admit(&with_fence(3, seal_at(3), minority), &segment).await,
        Err(LogError::InvalidFence)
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
        sealer.admit(&with_fence(1, seal_at(1), lost_tail), &segment).await,
        Err(LogError::Corrupted)
    );
    // E = 3 bound to the seal at 1: refused.
    let mut unbound = successor(3, seal_at(3));
    if let Predecessor::Segment { seal, .. } = &mut unbound.predecessor {
        *seal = Some(seal_at(1));
    }
    assert_eq!(
        sealer.admit(&unbound, &segment).await,
        Err(LogError::Corrupted)
    );
    // The true end is admitted.
    assert_eq!(
        sealer.admit(&successor(3, seal_at(3)), &segment).await,
        Ok(())
    );
}

/// The chain's leaf digest is the history proofs' record digest: one
/// binding of the masking bit (CONTRACT §5a).
#[test]
fn the_chain_leaf_is_the_history_record_digest() {
    for record in [rec(b"x"), Record::masking(Bytes::from_static(b"x"))] {
        assert_eq!(
            journal_contract::next::log::leaf_digest(&record),
            journal_history::record_digest(&record)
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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let m = members(&segment);
    let appended = writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    assert_eq!(appended.end, Lsn(1));
    let w = &appended.witnessed;
    assert!(w.acks.len() >= 2);
    assert!(w.acks.iter().all(|(k, _)| m.contains(k)));
    assert_eq!(w.lo, w.acks.iter().map(|(_, t)| *t).min().unwrap());
    assert_eq!(w.hi, w.acks.iter().map(|(_, t)| *t).max().unwrap());
    assert!(w.lo > 0 && w.lo <= w.hi);

    // One keeper's clock is a day ahead, another's an hour behind: every
    // append is still accepted at the same positions.
    world.keepers.skew(m[0], 86_400_000_000);
    world.keepers.skew(m[1], -3_600_000_000);
    for at in 2..=4u64 {
        let appended = writer
            .append(&segment, Lsn(at), vec![rec(b"x")])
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
    let head = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    writer
        .append(&s1, Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let moved = writer.reseal(&db).await.unwrap();
    let s2 = hot(&moved);
    writer.append(&s2, Lsn(3), vec![rec(b"c")]).await.unwrap();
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
    // The first segment trimmed through 2, as after a root at 2.
    writer.trim(&s1, Lsn(2)).await.unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await.unwrap(),
        Feed::History { floor: Lsn(2) }
    );
    // A parked database is all history.
    let parked = writer
        .seal(
            &db,
            moved.version,
            Next::Cold {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: chain_fold(chain_base(s2.id), &[rec(b"c")]),
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    assert!(matches!(parked.value, Head::Cold { .. }));
    assert_eq!(
        reader.feed(&db, Lsn(2), 16).await.unwrap(),
        Feed::History { floor: Lsn(3) }
    );
}

/// The conformance export: a history of the Log (wake, appends, a fresh
/// read, a failover, a park) recorded, written as JSONL, read back and
/// checked as `contract/replay` checks it.
#[cfg(feature = "stream")]
#[tokio::test(start_paused = true)]
async fn an_exported_history_replays_and_checks() {
    use journal_contract::conformance::log_history::{Call, Recorder, VERSION, check};

    let world = World::new(Q);
    let db = world.db(44);
    let (a, b) = (world.log(1), world.log(2));
    let recorder = Recorder::new();
    let cold = recorder
        .create(&a, &db, Bytes::from_static(b"r"))
        .await
        .unwrap();
    let woke = recorder
        .seal(&a, &db, cold.version, Next::Hot { writer: key(1), checkpoint: None })
        .await
        .unwrap();
    let s1 = hot(&woke);
    recorder
        .append(&a, &s1, Lsn(1), vec![rec(b"a"), rec(b"b")])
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
    drop(a);
    tokio::time::sleep(Q * 2).await;
    let failed_over = recorder
        .seal(&b, &db, woke.version, Next::Hot { writer: key(2), checkpoint: None })
        .await
        .unwrap();
    let s2 = hot(&failed_over);
    recorder
        .append(&b, &s2, Lsn(3), vec![rec(b"c")])
        .await
        .unwrap();
    recorder
        .seal(
            &b,
            &db,
            failed_over.version,
            Next::Cold {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: chain_fold(chain_base(s2.id), &[rec(b"c")]),
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();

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
    let head = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    tokio::time::sleep(EXPIRY + Q).await;
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert!(state.fenced && state.accepted == segment.genesis.floor());
    }
    assert_eq!(
        writer.append(&segment, Lsn(1), vec![rec(b"a")]).await,
        Err(LogError::Expired)
    );
    assert!(writer.needs_reseal(segment.id));
    let moved = writer.reseal(&db).await.unwrap();
    let fresh = hot(&moved);
    assert_ne!(fresh.id, segment.id);
    assert_eq!(fresh.genesis.base, Lsn(1));
    assert_eq!(
        writer
            .append(&fresh, Lsn(1), vec![rec(b"a")])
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
        Ok(SegReply::Refused(super::keeper::SegRefusal::Fenced))
    );
}

/// A segment holding a record is never expired, however long it idles.
#[tokio::test(start_paused = true)]
async fn a_segment_with_a_record_is_never_expired() {
    let world = World::with_expiry(Q, EXPIRY);
    let db = world.db(46);
    let writer = world.log(1);
    let segment = hot(&wake(&writer, &db, 1).await);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    tokio::time::sleep(EXPIRY * 3).await;
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert!(!state.fenced && state.accepted == Lsn(1));
    }
    assert_eq!(
        writer
            .append(&segment, Lsn(2), vec![rec(b"b")])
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
    let segment = hot(&wake(&writer, &db, 1).await);
    tokio::time::sleep(EXPIRY / 2).await;
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
    }
    assert_eq!(
        writer
            .append(&segment, Lsn(1), vec![rec(b"a")])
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
    use super::hints::{HintState, KeeperHint, keeper_set};
    use std::collections::{BTreeMap, HashSet};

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
        formats: vec![journal_contract::next::log::LOG_FORMAT],
        state: HintState::Serving,
        expires_at_ms: 2_000,
        free: 100,
        day: 0,
        epochs: BTreeMap::new(),
        born: 0,
        since: 0,
        incarnation: 0,
        forgotten: 0,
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
        let hot = log
            .seal(&db, cold.version, Next::Hot { writer: key(1), checkpoint: None })
            .await
            .unwrap();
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
        log.append(&segment, Lsn(1), vec![rec(b"x")]).await.unwrap();
    }
    assert!(picked_dead_first > 0, "the hash did pick a dead keeper first, and fell over");
}

/// Q20: the writer learns the oldest epoch it still pins on keepers, so it
/// flushes and trims at least once per epoch.
#[tokio::test]
async fn the_writer_reports_the_oldest_epoch_it_pins_until_trimmed() {
    use super::epoch::{DAY_US, day_of};
    let world = World::new(Q);
    let log = world.log(1);
    let db = world.db(1);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let hot = log
        .seal(&db, cold.version, Next::Hot { writer: key(1), checkpoint: None })
        .await
        .unwrap();
    let segment = hot.value.segment().unwrap();
    assert_eq!(log.oldest_epoch_held(segment.id), None);
    let first = log.append(&segment, Lsn(1), vec![rec(b"a")]).await.unwrap();
    let day = day_of(first.witnessed.lo);
    log.append(&segment, Lsn(2), vec![rec(b"b")]).await.unwrap();
    for member in &segment.genesis.members {
        world.keepers.skew(member.keeper, DAY_US);
    }
    let later = log.append(&segment, Lsn(3), vec![rec(b"c")]).await.unwrap();
    assert_eq!(day_of(later.witnessed.lo), day + 1);
    assert_eq!(log.oldest_epoch_held(segment.id), Some(day), "an idle day-old record pins its epoch");
    log.trim(&segment, Lsn(2)).await.unwrap();
    assert_eq!(log.oldest_epoch_held(segment.id), Some(day + 1));
    // Each trim carries the writer's seal at its last batch end at or
    // below `through`; every member keeps the newest, verified.
    for member in &segment.genesis.members {
        let floors = world.keepers.floors(member.keeper);
        assert_eq!(floors.len(), 1);
        assert_eq!(floors[0].seal.through, Lsn(2));
        assert!(floors[0].seal.verifies(&segment.genesis, world.keepers.identities().as_ref()));
    }
    log.trim(&segment, Lsn(3)).await.unwrap();
    assert_eq!(log.oldest_epoch_held(segment.id), None);
    let floors = world.keepers.floors(segment.genesis.members[0].keeper);
    assert_eq!(floors[0].seal.through, Lsn(3));
}

/// SPEC r4 §5.6, Q7: after a zone loss every affected writer self-seals
/// onto the surviving zones, largest unflushed tail first, through
/// admission.
#[tokio::test]
async fn a_zone_loss_reseals_every_segment_paced_off_the_lost_zone() {
    use super::admission::Pacing;
    use super::recovery::ResealQueue;
    use std::collections::HashSet;

    let mut world = World::new(Q);
    world.keepers = MemoryKeepers::new(8, 4, u64::try_from(Q.as_millis()).unwrap());
    let log = world.log(1);
    let mut segments = Vec::new();
    for n in 1..=8 {
        let db = world.db(n);
        let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
        let hot = log
            .seal(&db, cold.version, Next::Hot { writer: key(1), checkpoint: None })
            .await
            .unwrap();
        segments.push((db, hot.value.segment().unwrap()));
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
        let head = result.unwrap();
        let segment = head.value.segment().unwrap();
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
    let won = winner
        .seal(&db, cold.version, Next::Hot { writer: key(1), checkpoint: None })
        .await
        .unwrap();
    assert!(matches!(
        loser
            .seal(&db, cold.version, Next::Hot { writer: key(2), checkpoint: None })
            .await,
        Err(LogError::Moved { .. })
    ));
    let segment = hot(&won);
    assert_eq!(
        loser
            .append(&segment, Lsn(1), vec![rec(b"x")])
            .await
            .map(|a| a.end),
        Err(LogError::NotWriter)
    );
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert_eq!(state.accepted, segment.genesis.floor());
    }
    assert_eq!(
        winner
            .append(&segment, Lsn(1), vec![rec(b"a")])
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
    use super::keeper::SegState;
    let scalars = |s: &SegState| [s.accepted, s.commit, s.last_masking, s.floor];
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
    let first = wake(&writer, &db, 1).await;
    let s1 = hot(&first);
    let masking = Record::masking(Bytes::from_static(b"m"));
    writer
        .append(&s1, Lsn(1), vec![rec(b"a"), masking, rec(b"b")])
        .await
        .unwrap();
    // Piggybacks commit 3.
    writer.append(&s1, Lsn(4), vec![rec(b"c")]).await.unwrap();
    let second = writer
        .seal(&db, first.version, Next::Hot { writer: key(1), checkpoint: None })
        .await
        .unwrap();
    let s2 = hot(&second);
    writer.append(&s2, Lsn(5), vec![rec(b"d")]).await.unwrap();
    let chain = members(&s2)
        .into_iter()
        .find_map(|k| world.keepers.state(k, s2.id)?.tip)
        .unwrap()
        .chain;
    writer
        .seal(
            &db,
            second.version,
            Next::Cold {
                root: Bytes::from_static(b"r5"),
                through: Lsn(5),
                chain,
                leaves: Vec::new(),
                last_masking: Lsn(2),
            },
        )
        .await
        .unwrap();
    let before: Vec<_> = members(&s1)
        .into_iter()
        .map(|k| (k, world.keepers.state(k, s1.id).unwrap()))
        .collect();
    assert!(before.iter().any(|(_, s)| s.last_masking == Lsn(2) && s.commit >= Lsn(3)));
    writer.drop_segment(&s1).await.unwrap();
    for (keeper, live) in &before {
        let Ok(SegReply::Fenced(tomb)) = port.call(*keeper, query(s1.id)).await else {
            panic!("expected a tombstone");
        };
        assert_eq!(tomb.accepted, live.accepted);
        no_decrease(live, &tomb);
    }

    // Expiry.
    let db = world.db(49);
    let segment = hot(&wake(&writer, &db, 1).await);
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
    let segment = hot(&wake(&writer, &db, 1).await);
    let m = members(&segment);
    // Position 1 commits on m0 and m1 (m2 never gets it); its seal
    // carries commit 0.
    world.keepers.cut(key(1), m[2], true);
    writer
        .append(&segment, Lsn(1), vec![rec(b"a")])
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
    assert_eq!(reader.fresh(&db).await.map(|_| ()), Err(LogError::Unavailable));

    // Once m0 is back, a quorum confirms position 1 again.
    world.keepers.restart(m[0]);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!(query.target, Lsn(1)),
        other => panic!("unexpected {other:?}"),
    }
}

// ---- floors a dead writer never signed (SPEC r4 §2.9) ------------------

mod dead_writers {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bytes::Bytes;
    use journal_contract::next::log::{
        FenceCertificate, Head, KeeperId, LOG_FORMAT, LogError, Lsn, Next, NodeId, RootBasis,
        SegmentId, Signer, chain_base, chain_fold,
    };

    use super::super::epoch::EpochScope;
    use super::super::hints::{
        DayManifest, ForgetView, HintState, KeeperHint, ManifestEntry, TrimFloors, forget_admitted,
    };
    use super::super::identity::{IdentitySigner, TestIdentities};
    use super::super::keeper::{
        FloorProof, FloorSeal, SegRefusal, SegReply, SegRequest, TRIM_NODE_CONTEXT,
    };
    use super::super::port::KeeperPort;
    use super::{Q, World, cell, hot, key, members, pool, rec, wake};

    /// The epoch in-process keepers label every record with (no store sets
    /// their day).
    const DAY: u32 = 0;

    /// Six keepers, and the identities they check (which also hold every
    /// keeper's manifest identity and the nodes').
    fn world() -> (World, Arc<TestIdentities>) {
        let world = World::new(Q);
        let identities = world.keepers.identities();
        (world, identities)
    }

    /// Node `n`'s log, with its identity (it co-signs successor floors and
    /// signs node floors).
    fn log(world: &World, identities: &TestIdentities, n: u8) -> super::super::Log {
        let log = world.log(n);
        log.set_identity(Arc::new(identities.issue_node(KeeperId(u128::from(n)), cell(), pool())));
        log
    }

    /// The signed manifests of `day` every keeper would publish now.
    fn manifests(world: &World, identities: &TestIdentities, day: u32) -> Vec<DayManifest> {
        world
            .keepers
            .members()
            .iter()
            .map(|m| {
                let entries = world
                    .keepers
                    .manifest(m.keeper, "cell", day)
                    .into_iter()
                    .map(|(pool, segment, held)| ManifestEntry { pool, segment, held })
                    .collect();
                DayManifest::sign(&identities.issue(m.keeper), "cell", day, entries, 0).unwrap()
            })
            .collect()
    }

    /// The forget gate of `day` over `manifests` and every keeper's floors
    /// now, every keeper live and born by `day`.
    fn forgettable(world: &World, identities: &TestIdentities, manifests: &[DayManifest], day: u32) -> bool {
        let members = world.keepers.members();
        let hints: Vec<KeeperHint> = members
            .iter()
            .map(|m| KeeperHint {
                keeper: m.keeper,
                zone: m.zone.clone(),
                address: String::new(),
                formats: vec![LOG_FORMAT],
                state: HintState::Serving,
                expires_at_ms: u64::MAX,
                free: 1,
                day,
                epochs: BTreeMap::new(),
                born: day,
                since: day,
                incarnation: 1,
                forgotten: 0,
            })
            .collect();
        let floors: Vec<TrimFloors> = members
            .iter()
            .map(|m| TrimFloors {
                keeper: m.keeper,
                floors: world
                    .keepers
                    .floors(m.keeper)
                    .into_iter()
                    .map(|f| (f.genesis, f.seal))
                    .collect(),
            })
            .collect();
        forget_admitted(
            &ForgetView {
                cell: "cell",
                hints: &hints,
                manifests,
                floors: &floors,
                retirements: &[],
                verifier: identities,
                now_ms: 0,
            },
            &EpochScope {
                cell: "cell".into(),
                pool: "pool".into(),
            },
            day,
        )
    }

    /// The floor every member of `segment` holds for it.
    fn floors_of(world: &World, segment: SegmentId, members: &[KeeperId]) -> Vec<FloorSeal> {
        members
            .iter()
            .filter_map(|k| {
                world
                    .keepers
                    .floors(*k)
                    .into_iter()
                    .find(|f| f.genesis.id() == segment)
                    .map(|f| f.seal)
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_dead_writers_successor_signs_its_floor_and_the_day_is_forgotten() {
        let (world, identities) = world();
        let db = world.db(1);
        let writer = world.log(1);
        let head = wake(&writer, &db, 1).await;
        let segment = hot(&head);
        writer
            .append(&segment, Lsn(1), vec![rec(b"a"), rec(b"b")])
            .await
            .unwrap();
        let day = DAY;
        // Its Announce of a root through 2 committed, then it died before
        // trimming: nobody holds a floor of S.
        drop(writer);
        tokio::time::sleep(Q * 2).await;
        let closed = manifests(&world, &identities, day);
        assert!(closed.iter().any(|m| m.entries.iter().any(|e| e.segment == segment.id)));
        assert!(!forgettable(&world, &identities, &closed, day), "S is held untrimmed");
        let next = log(&world, &identities, 2);
        let moved = next
            .seal(&db, head.version, Next::Hot { writer: key(2), checkpoint: None })
            .await
            .unwrap();
        let successor = hot(&moved);
        next.append(&successor, Lsn(3), vec![rec(b"c")]).await.unwrap();
        assert!(!forgettable(&world, &identities, &closed, day));
        // A successor made up under another key, by an identity the CA did
        // not issue, is refused.
        let forger = Signer::from_seed(&[9; 32]);
        let mut fake = successor.genesis.clone();
        fake.segment_key = forger.public_key();
        let chain = chain_fold(chain_base(segment.id), &[rec(b"a"), rec(b"b")]);
        let made_up = FloorSeal::successor(
            &forger,
            &TestIdentities::untrusted(KeeperId(2), 9),
            segment.id,
            Lsn(2),
            chain,
            vec![fake],
            0,
        )
        .unwrap();
        let port = world.keepers.port(key(9), NodeId(9), cell(), pool());
        assert_eq!(
            port.call(
                members(&segment)[0],
                SegRequest::Floor {
                    segment: segment.id,
                    seal: made_up,
                },
            )
            .await
            .unwrap(),
            SegReply::Refused(SegRefusal::Forged)
        );
        // The successor's root through 2 (or later) is announced: its trim
        // signs S's floor at E = 2, with the walk to S.
        next.trim(&successor, Lsn(2)).await.unwrap();
        let floors = floors_of(&world, segment.id, &members(&segment));
        assert_eq!(floors.len(), 3, "every member of S took it");
        for floor in &floors {
            assert_eq!(floor.through, Lsn(2));
            assert!(
                matches!(&floor.proof, FloorProof::Successor { walk, .. } if walk.len() == 1 && walk[0] == successor.genesis)
            );
            assert!(floor.verifies(&segment.genesis, identities.as_ref()));
            assert!(
                !floor.verifies(&segment.genesis, &TestIdentities::new()),
                "the identities are checked"
            );
        }
        assert!(forgettable(&world, &identities, &closed, day), "the day is forgotten");
    }

    #[tokio::test(start_paused = true)]
    async fn two_dead_writers_are_covered_by_the_third() {
        let (world, identities) = world();
        let db = world.db(2);
        let first = world.log(1);
        let head = wake(&first, &db, 1).await;
        let s = hot(&head);
        first.append(&s, Lsn(1), vec![rec(b"a")]).await.unwrap();
        let day = DAY;
        drop(first);
        tokio::time::sleep(Q * 2).await;
        let second = log(&world, &identities, 2);
        let head = second
            .seal(&db, head.version, Next::Hot { writer: key(2), checkpoint: None })
            .await
            .unwrap();
        let s1 = hot(&head);
        second.append(&s1, Lsn(2), vec![rec(b"b")]).await.unwrap();
        drop(second);
        tokio::time::sleep(Q * 2).await;
        let closed = manifests(&world, &identities, day);
        assert!(!forgettable(&world, &identities, &closed, day));
        let third = log(&world, &identities, 3);
        let head = third
            .seal(&db, head.version, Next::Hot { writer: key(3), checkpoint: None })
            .await
            .unwrap();
        let s2 = hot(&head);
        third.append(&s2, Lsn(3), vec![rec(b"c")]).await.unwrap();
        // A root through 1 covers S only: S′ (E = 2) waits.
        third.trim(&s2, Lsn(1)).await.unwrap();
        assert_eq!(floors_of(&world, s.id, &members(&s)).len(), 3);
        assert!(floors_of(&world, s1.id, &members(&s1)).is_empty());
        assert!(!forgettable(&world, &identities, &closed, day), "S′ holds day 0 uncovered");
        third.trim(&s2, Lsn(2)).await.unwrap();
        let on_s1 = floors_of(&world, s1.id, &members(&s1));
        let on_s = floors_of(&world, s.id, &members(&s));
        assert_eq!((on_s1.len(), on_s.len()), (3, 3));
        assert!(on_s1.iter().all(|f| f.through == Lsn(2)
            && matches!(&f.proof, FloorProof::Successor { walk, .. } if walk.len() == 1)));
        assert!(on_s.iter().all(|f| f.through == Lsn(1)
            && matches!(&f.proof, FloorProof::Successor { walk, .. }
                if *walk == vec![s2.genesis.clone(), s1.genesis.clone()])));
        assert!(forgettable(&world, &identities, &closed, day));
    }

    /// The head `writer`'s park left: a writer that died after its CAS has
    /// left the same (here another node parks the dead writer's segment,
    /// so no writer-signed floor follows the CAS).
    async fn parked(world: &World, n: u128) -> (journal_contract::next::log::DbRef, super::super::SegmentRef, Lsn, u32) {
        let db = world.db(n);
        let writer = world.log(1);
        let head = wake(&writer, &db, 1).await;
        let segment = hot(&head);
        writer
            .append(&segment, Lsn(1), vec![rec(b"a"), rec(b"b")])
            .await
            .unwrap();
        drop(writer);
        tokio::time::sleep(Q * 2).await;
        let parker = world.log(2);
        let chain = chain_fold(chain_base(segment.id), &[rec(b"a"), rec(b"b")]);
        parker
            .seal(
                &db,
                head.version,
                Next::Cold {
                    root: Bytes::from_static(b"root@2"),
                    through: Lsn(2),
                    chain,
                    leaves: Vec::new(),
                    last_masking: Lsn(0),
                },
            )
            .await
            .unwrap();
        (db, segment, Lsn(2), DAY)
    }

    #[tokio::test(start_paused = true)]
    async fn a_parker_signs_its_own_floor_and_seal_floor_covers_one_that_died() {
        let (world, identities) = world();
        // A live writer that parks signs its floor at E right after its CAS.
        let db = world.db(3);
        let writer = world.log(1);
        let head = wake(&writer, &db, 1).await;
        let segment = hot(&head);
        writer.append(&segment, Lsn(1), vec![rec(b"a")]).await.unwrap();
        writer
            .seal(
                &db,
                head.version,
                Next::Cold {
                    root: Bytes::from_static(b"root@1"),
                    through: Lsn(1),
                    chain: chain_fold(chain_base(segment.id), &[rec(b"a")]),
                    leaves: Vec::new(),
                    last_masking: Lsn(0),
                },
            )
            .await
            .unwrap();
        let floors = floors_of(&world, segment.id, &members(&segment));
        assert_eq!(floors.len(), 3);
        assert!(floors.iter().all(|f| f.through == Lsn(1)
            && matches!(f.proof, FloorProof::Parked { .. })
            && f.seals()));

        // One that died after its CAS left none.
        let (db, segment, end, day) = parked(&world, 4).await;
        assert!(floors_of(&world, segment.id, &members(&segment)).is_empty());
        let closed = manifests(&world, &identities, day);
        assert!(!forgettable(&world, &identities, &closed, day));
        // Any in-scope node attests it, with its identity.
        let node = world.log(5);
        assert_eq!(node.seal_floor(&db).await, Err(LogError::Unavailable), "no identity");
        node.set_identity(Arc::new(identities.issue_node(KeeperId(105), cell(), pool())));
        node.seal_floor(&db).await.unwrap();
        let floors = floors_of(&world, segment.id, &members(&segment));
        assert_eq!(floors.len(), 3);
        assert!(floors.iter().all(|f| f.through == end
            && matches!(f.proof, FloorProof::Node { node: KeeperId(105), .. })));
        assert!(forgettable(&world, &identities, &closed, day), "the day is forgotten");
        node.seal_floor(&db).await.unwrap();
        // A node the cell's CA did not issue is refused.
        let (db, segment, ..) = parked(&world, 5).await;
        let forger = world.log(6);
        forger.set_identity(Arc::new(TestIdentities::untrusted(KeeperId(106), 3)));
        assert_eq!(forger.seal_floor(&db).await, Err(LogError::Corrupted));
        assert!(floors_of(&world, segment.id, &members(&segment)).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_node_floor_without_the_certificate_or_off_the_end_is_refused() {
        let (world, identities) = world();
        let (db, segment, end, _) = parked(&world, 6).await;
        let Head::Cold { basis, chain, .. } = world.log(2).head(&db).await.unwrap().unwrap().value
        else {
            panic!("expected a parked head");
        };
        let identity = identities.issue_node(KeeperId(107), cell(), pool());
        let port = world.keepers.port(key(7), NodeId(7), cell(), pool());
        let send = |seal: FloorSeal| {
            let port = port.clone();
            let keeper = members(&segment)[0];
            async move {
                port.call(
                    keeper,
                    SegRequest::Floor {
                        segment: segment.id,
                        seal,
                    },
                )
                .await
                .unwrap()
            }
        };
        // Without the certificate.
        let RootBasis::Segment {
            segment: id,
            base,
            members: named,
            end: recorded,
            ..
        } = basis.clone()
        else {
            panic!("a park's basis names its segment");
        };
        let bare = RootBasis::Segment {
            segment: id,
            base,
            members: named,
            end: recorded,
            certificate: FenceCertificate { replies: Vec::new() },
        };
        let bare = FloorSeal::node(&identity, &bare, end, chain, 9).unwrap();
        assert_eq!(send(bare).await, SegReply::Refused(SegRefusal::Forged));
        // Without the basis at all.
        let message = FloorSeal::node_message(segment.id, end, &chain, 9);
        let none = FloorSeal {
            through: end,
            chain,
            proof: FloorProof::Node {
                node: KeeperId(107),
                signed_at_ms: 9,
                basis: RootBasis::Empty,
                signature: identity.sign_identity(TRIM_NODE_CONTEXT, &message).unwrap(),
            },
        };
        assert_eq!(send(none).await, SegReply::Refused(SegRefusal::Forged));
        // At E′ ≠ E, with the certificate of E.
        let short = chain_fold(chain_base(segment.id), &[rec(b"a")]);
        let off = FloorSeal::node(&identity, &basis, Lsn(end.0 - 1), short, 9).unwrap();
        assert_eq!(send(off).await, SegReply::Refused(SegRefusal::Forged));
        let beyond = FloorSeal::node(&identity, &basis, Lsn(end.0 + 1), chain, 9).unwrap();
        assert_eq!(send(beyond).await, SegReply::Refused(SegRefusal::Forged));
        assert!(floors_of(&world, segment.id, &members(&segment)).is_empty());
        // At exactly E, with it: taken.
        let exact = FloorSeal::node(&identity, &basis, end, chain, 9).unwrap();
        assert!(matches!(send(exact).await, SegReply::State(_)));
    }

    /// A minority member holds position 3 of S, which no quorum accepted:
    /// the fence recovers E = 2. A writer's ordinary trim at 2 covers only
    /// up to 2 (the writer could still append); the successor's floor
    /// proves S sealed at 2, so it covers 3 too (T1(c)).
    #[tokio::test(start_paused = true)]
    async fn a_sealing_floor_covers_a_minority_copy_above_e_and_a_trim_does_not() {
        let (world, identities) = world();
        let db = world.db(7);
        let writer = world.log(1);
        let head = wake(&writer, &db, 1).await;
        let segment = hot(&head);
        let m = members(&segment);
        writer
            .append(&segment, Lsn(1), vec![rec(b"a"), rec(b"b")])
            .await
            .unwrap();
        // Position 3 reaches m2 only.
        world.keepers.cut(key(1), m[0], true);
        world.keepers.cut(key(1), m[1], true);
        assert!(writer.append(&segment, Lsn(3), vec![rec(b"c")]).await.is_err());
        assert_eq!(world.keepers.state(m[2], segment.id).unwrap().accepted, Lsn(3));
        world.keepers.cut(key(1), m[0], false);
        world.keepers.cut(key(1), m[1], false);
        // The writer trims through 2 (its root covers 2), then dies.
        writer.trim(&segment, Lsn(2)).await.unwrap();
        let on_m2 = floors_of(&world, segment.id, &[m[2]]);
        assert!(on_m2.len() == 1 && !on_m2[0].seals() && on_m2[0].through == Lsn(2));
        drop(writer);
        let closed = manifests(&world, &identities, DAY);
        let held_by_m2 = closed
            .iter()
            .find(|manifest| manifest.keeper == m[2])
            .and_then(|manifest| manifest.entries.iter().find(|e| e.segment == segment.id))
            .map(|e| e.held);
        assert_eq!(held_by_m2, Some(Lsn(3)));
        assert!(
            !forgettable(&world, &identities, &closed, DAY),
            "an ordinary trim at 2 does not cover m2's 3"
        );
        // The fence leaves m2 out, so E = 2.
        tokio::time::sleep(Q * 2).await;
        world.keepers.stop(m[2]);
        let next = log(&world, &identities, 2);
        let moved = next
            .seal(&db, head.version, Next::Hot { writer: key(2), checkpoint: None })
            .await
            .unwrap();
        world.keepers.restart(m[2]);
        let successor = hot(&moved);
        assert!(matches!(
            successor.genesis.predecessor,
            journal_contract::next::log::Predecessor::Segment { end: Lsn(2), .. }
        ));
        next.trim(&successor, Lsn(2)).await.unwrap();
        let floors = floors_of(&world, segment.id, &m);
        assert!(floors.iter().all(|f| f.seals() && f.through == Lsn(2)), "{floors:?}");
        assert!(
            forgettable(&world, &identities, &closed, DAY),
            "the sealing floor covers m2's copy above E"
        );
    }
}
