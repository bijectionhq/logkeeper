//! Orphan `K_S` collection (KS-ORPHAN-v1, SCALE-v1 S4): after a winning Hot
//! CAS the writer lists its database's key prefix
//! (`keys/<domain>/db/<db>/seg/`) and deletes a key only if no head, root or
//! checkpoint names its segment and the head version it recorded (the version
//! its genesis attempt's CAS expected) is below the new head. A failed or
//! ambiguous CAS deletes nothing; a key without a recorded version is kept.

use logkeeper_contract::{ColdImage, Cut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use logkeeper::{Condition, KeeperSet, Log, Objects, RegisterError, Tag};
use logkeeper_contract::{
    Birth, Head, HeadVersion, Key32, Lsn, Next, NodeId, SegmentId, Unknown, UnknownCause,
    WriteError,
};

use super::support::{Q, World, cell, hot, hot_parts, key, pool, rec, sealed_head, wake};

/// A key a crashed process left: created, never installed, never recorded by
/// any live process.
fn leftover(n: u128) -> SegmentId {
    SegmentId((0xdead_u128 << 64) | n)
}

/// An orphan left by a process that crashed after creating its `K_S` and
/// before its CAS is found by listing and collected by the next winning seal
/// of any process: no in-process record is needed.
#[tokio::test(start_paused = true)]
async fn an_orphan_from_a_crashed_process_is_collected_by_the_next_winning_seal() {
    let world = World::new(Q);
    let db = world.db(900);
    let first = world.log(1);
    let (head, writer) = wake(&first, &db, 1).await;
    let s1 = hot(&head);
    // The crashed process prepared on top of `head` and died before its CAS.
    let crashed = leftover(1);
    world
        .segment_keys
        .plant(&db, crashed, head.version, &Key32::random().unwrap())
        .unwrap();
    drop(writer);
    drop(first);
    tokio::time::sleep(Q * 2).await;

    // A restarted node (no in-process orphan records) wins the next seal.
    let restarted = world.log(2);
    let (next, _w) = hot_parts(
        restarted
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let s2 = hot(&next);
    assert!(
        world.segment_keys.is_deleted(crashed),
        "the next winning seal collects the crashed process's orphan K_S"
    );
    assert!(world.segment_keys.has_live(s1.id), "the chain's keys stay");
    assert!(
        world.segment_keys.has_live(s2.id),
        "the installed key stays"
    );
    assert_eq!(world.segment_keys.shared_data_key(), None, "KEYREUSE-v1");
}

/// A register that takes the CAS, reports it ambiguous, and loses the subsequent reads.
struct AmbiguousRegisters {
    inner: Arc<dyn Objects>,
    ambiguous: AtomicBool,
    awaiting_recall: AtomicBool,
}

impl Objects for AmbiguousRegisters {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> logkeeper_contract::BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        if self.ambiguous.load(Ordering::Relaxed) && self.awaiting_recall.load(Ordering::Relaxed) {
            return Box::pin(async { Err(RegisterError::Failed("recall unavailable".into())) });
        }
        self.inner.get(key)
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        body: Bytes,
        condition: Condition,
    ) -> logkeeper_contract::BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            let tag = self.inner.put_if(key, body, condition).await?;
            if self.ambiguous.load(Ordering::Relaxed) {
                self.awaiting_recall.store(true, Ordering::Relaxed);
                return Err(RegisterError::Ambiguous);
            }
            Ok(tag)
        })
    }
}

/// A seal whose CAS is ambiguous (here: it landed, but the register did not
/// say so) deletes no `K_S`: not the orphans a win would collect, not its own.
#[tokio::test(start_paused = true)]
async fn an_ambiguous_cas_deletes_nothing() {
    let world = World::new(Q);
    let regs = Arc::new(AmbiguousRegisters {
        inner: world.registers.clone(),
        ambiguous: AtomicBool::new(false),
        awaiting_recall: AtomicBool::new(false),
    });
    let log = Log::new(
        world.keepers.port(key(1), NodeId(1), cell(), pool()),
        regs.clone(),
        world.segment_keys.clone(),
        KeeperSet::new(world.keepers.members()),
        cell(),
        logkeeper_testkit::test_domain(),
        pool(),
        world.config.clone(),
        world.keepers.identities(),
        world.roots.clone(),
    )
    .unwrap();
    let db = world.db(901);
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    // An orphan a won CAS from `cold.version` would collect.
    let orphan = leftover(2);
    world
        .segment_keys
        .plant(&db, orphan, cold.version, &Key32::random().unwrap())
        .unwrap();
    let deletes = world.segment_keys.deletes();
    regs.ambiguous.store(true, Ordering::Relaxed);
    assert_eq!(
        log.seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Register
        }))
    );
    assert_eq!(
        world.segment_keys.deletes(),
        deletes,
        "an ambiguous CAS deletes no K_S"
    );
    assert!(world.segment_keys.has_live(orphan));
    assert!(
        regs.awaiting_recall.load(Ordering::Relaxed),
        "the CAS landed"
    );
    regs.ambiguous.store(false, Ordering::Relaxed);
    let landed = hot(&log.head(&db).await.unwrap().unwrap());
    assert!(world.segment_keys.has_live(landed.id), "its own K_S stays");
}

/// The database's chain keys are never deleted, however many seals collect
/// orphans around them; the orphans beside them are.
#[tokio::test(start_paused = true)]
async fn the_chain_keys_of_the_database_are_never_deleted() {
    let world = World::new(Q);
    let db = world.db(902);
    let logs = [world.log(1), world.log(2)];
    let (mut head, mut writer) = wake(&logs[0], &db, 1).await;
    let mut chain = vec![hot(&head).id];
    let mut orphans = Vec::new();
    for round in 0..4u128 {
        // A loser beside every link: prepared on the current head, never installed.
        let orphan = leftover(10 + round);
        world
            .segment_keys
            .plant(&db, orphan, head.version, &Key32::random().unwrap())
            .unwrap();
        orphans.push(orphan);
        drop(writer);
        tokio::time::sleep(Q * 2).await;
        let next = &logs[usize::try_from(round % 2).unwrap() ^ 1];
        (head, writer) = hot_parts(
            next.seal(&db, head.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        chain.push(hot(&head).id);
        for id in &chain {
            assert!(world.segment_keys.has_live(*id), "chain key {id:?} deleted");
        }
    }
    for orphan in orphans {
        assert!(
            world.segment_keys.is_deleted(orphan),
            "orphan {orphan:?} kept"
        );
    }
}

/// An orphan whose recorded version is at or above the new head's belongs to
/// a successor that may still install: it is kept.
#[tokio::test(start_paused = true)]
async fn an_orphan_that_expected_the_new_head_or_later_is_kept() {
    let world = World::new(Q);
    let db = world.db(903);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let new_head = HeadVersion(head.version.0 + 1);
    let at_head = leftover(20);
    let above = leftover(21);
    for (id, expected) in [(at_head, new_head), (above, HeadVersion(new_head.0 + 5))] {
        world
            .segment_keys
            .plant(&db, id, expected, &Key32::random().unwrap())
            .unwrap();
    }
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let (next, _w) = hot_parts(
        world
            .log(2)
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(next.version, new_head);
    assert!(
        world.segment_keys.has_live(at_head),
        "expected == head: a successor's"
    );
    assert!(
        world.segment_keys.has_live(above),
        "expected > head: a successor's"
    );
}

/// A crash leftover is deleted only once the head has advanced past the
/// version it recorded: a seal that leaves the head at that version keeps
/// it, the next one collects it.
#[tokio::test(start_paused = true)]
async fn a_crash_leftover_is_deleted_only_after_the_head_advances_past_its_version() {
    let world = World::new(Q);
    let db = world.db(904);
    let logs = [world.log(1), world.log(2)];
    let (head, writer) = wake(&logs[0], &db, 1).await;
    let recorded = HeadVersion(head.version.0 + 1);
    let crashed = leftover(30);
    world
        .segment_keys
        .plant(&db, crashed, recorded, &Key32::random().unwrap())
        .unwrap();
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let (second, writer) = hot_parts(
        logs[1]
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(second.version, recorded);
    assert!(
        world.segment_keys.has_live(crashed),
        "the head is at the recorded version, not past it"
    );
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let (third, _w) = hot_parts(
        logs[0]
            .seal(&db, second.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert!(third.version > recorded);
    assert!(
        world.segment_keys.is_deleted(crashed),
        "the head advanced past the recorded version"
    );
}

/// A segment a checkpoint or root names is never collected: parked and woken
/// again, the parked segment is named by the checkpoint the new segment's
/// predecessor carries, and its `K_S` stays (until a covering drop). An orphan
/// beside it is collected.
#[tokio::test(start_paused = true)]
async fn an_orphan_named_by_a_checkpoint_or_root_is_kept() {
    let world = World::new(Q);
    let db = world.db(905);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let s1 = hot(&head);
    let app = writer
        .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .unwrap()
        .await
        .unwrap();
    let parked = sealed_head(
        log.seal(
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
    let Head::Cold(ColdImage {
        root,
        basis,
        cut: Cut { through, chain, .. },
    }) = parked.value.clone()
    else {
        panic!("expected a parked head, got {:?}", parked.value)
    };
    world.roots.put(root, db.clone(), through, chain, basis);
    drop(writer);
    // An orphan prepared against the parked head that lost.
    let orphan = leftover(40);
    world
        .segment_keys
        .plant(&db, orphan, parked.version, &Key32::random().unwrap())
        .unwrap();
    let (woken, _w) = hot_parts(
        world
            .log(2)
            .seal(&db, parked.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let s2 = hot(&woken);
    assert!(
        world.segment_keys.has_live(s1.id),
        "the segment the wake's checkpoint names keeps its K_S"
    );
    assert!(world.segment_keys.has_live(s2.id));
    assert!(
        world.segment_keys.is_deleted(orphan),
        "the unnamed orphan is collected"
    );
}

/// SCALE-v1 S4: orphan collection lists its own database's prefix only. A
/// cell holding many keys of other databases costs the seal nothing more.
#[tokio::test(start_paused = true)]
async fn orphan_listing_touches_only_that_databases_prefix() {
    let world = World::new(Q);
    let db = world.db(906);
    let log = world.log(1);
    // Many keys of other databases.
    for other in 0..200u128 {
        world
            .segment_keys
            .plant(
                &world.db(10_000 + other),
                leftover(1_000 + other),
                HeadVersion(1),
                &Key32::random().unwrap(),
            )
            .unwrap();
    }
    let (lists, visited) = (
        world.segment_keys.lists(),
        world.segment_keys.listed_entries(),
    );
    let (_head, _w) = wake(&log, &db, 1).await;
    let own = world.segment_keys.entries_of(&db);
    assert!(
        world.segment_keys.lists() > lists,
        "the winning seal listed its prefix"
    );
    let seen = world.segment_keys.listed_entries() - visited;
    assert!(
        seen <= own * (world.segment_keys.lists() - lists),
        "a listing visited {seen} entries; the database holds {own}"
    );
    assert!(seen < 200, "no other database's key was visited");
}
