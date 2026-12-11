//! R88 garbage collection across pools of one storage domain: a drop is
//! covered along a recorded `Moved` edge by the target pool's checkpoint,
//! a split parent's segments stay until every successor re-roots, and a
//! moved predecessor's key is never an orphan.

use std::sync::Arc;

use bytes::Bytes;
use logkeeper::{Objects, RegisterError, Tag, head_key};
use logkeeper_contract::{
    Birth, BoxFuture, Checkpoint, CheckpointEvidence, ColdImage, Cut, DbId, DbRef, DomainId, EndCause, Ending,
    FeedKey, Head, Lsn, Next, PoolId, Refusal, RootBasis, SegmentKeys, WriteError,
    root_digest,
};
use logkeeper_proto::{Condition, TaggedObject};

use super::support::{Q, World, hot, hot_parts, rec, sealed_head, wake};

/// R88 test 10. `p`'s database ends `Moved { to: (q, db) }` and `q` wakes
/// and writes it. A checkpoint of the database in `q`, the edge's target,
/// covers a drop of `p`'s fenced segment, sent by a node of `q` (`Drop` is a
/// domain verb). The same database in a pool off the edge, another database
/// id, or a checkpoint whose segment names another storage domain never
/// covers.
#[tokio::test(start_paused = true)]
async fn a_moved_segment_is_dropped_under_the_target_pools_checkpoint() {
    let world = World::new(Q);
    let pool_q = PoolId::new("pool-q").unwrap();
    let db = world.db(70);
    let moved_db = DbRef {
        pool: pool_q.clone(),
        ..db.clone()
    };
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    let s_old = hot(&head);
    let app = w.send(Lsn(1), vec![rec(b"a"), rec(b"b")]).unwrap().await.unwrap();
    let root_p = Bytes::from_static(b"p@2");
    let parked = sealed_head(
        old.seal(
            &db,
            head.version,
            Next::Park {
                root: root_p.clone(),
                through: Lsn(2),
                chain: app.chain,
                last_masking: Lsn(0),
            },
        )
        .await,
    );
    let Head::Cold(ColdImage { basis, cut, .. }) = parked.value.clone() else {
        panic!("expected a parked head, got {:?}", parked.value)
    };
    world
        .roots
        .put(root_p.clone(), db.clone(), cut.through, cut.chain, basis.clone());
    let ended = sealed_head(
        old.seal(
            &db,
            parked.version,
            Next::End(Ending::Moved {
                to: (pool_q.clone(), db.db),
                checkpoint: None,
            }),
        )
        .await,
    );
    assert!(matches!(&ended.value, Head::End { cause: EndCause::Moved { .. }, .. }));

    let new = world.log_in(2, pool_q.clone());
    let cold = new
        .birth(
            &moved_db,
            Birth {
                feed_key: FeedKey::for_database(moved_db.db),
                after: ended.version,
                image: ColdImage {
                    root: root_p.clone(),
                    basis: basis.clone(),
                    cut: Cut {
                        through: cut.through,
                        chain: cut.chain,
                        last_masking: cut.last_masking,
                    },
                },
            },
        )
        .await
        .unwrap();
    let (woke, moved_writer) = hot_parts(
        new.seal(&moved_db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(hot(&woke).genesis.base, Lsn(3));
    let app_q = moved_writer
        .send(Lsn(3), vec![rec(b"c")])
        .unwrap()
        .await
        .unwrap();
    let root_q = Bytes::from_static(b"q@3");
    let cp_q = moved_writer
        .checkpoint(Lsn(3), root_digest(&root_q), Lsn(0))
        .unwrap();
    world.roots.put(
        root_q,
        moved_db.clone(),
        Lsn(3),
        app_q.chain,
        RootBasis::Checkpoint(Box::new(cp_q.clone())),
    );
    let invalid = Err(WriteError::Definite(Refusal::InvalidBasis));

    // Another database id at the edge's pool never covers.
    let mut other_db = cp_q.clone();
    other_db.db = DbRef {
        db: DbId(71),
        ..moved_db.clone()
    };
    assert_eq!(new.drop_segment(&s_old, &other_db).await, invalid);
    // The same database in a pool the edge does not name never covers.
    let mut off_edge = cp_q.clone();
    off_edge.db = DbRef {
        pool: PoolId::new("pool-r").unwrap(),
        ..moved_db.clone()
    };
    assert_eq!(new.drop_segment(&s_old, &off_edge).await, invalid);
    // A checkpoint whose segment names another storage domain never covers.
    let mut other_domain = cp_q.clone();
    match &mut other_domain.evidence {
        CheckpointEvidence::Committed { genesis, .. } | CheckpointEvidence::Sealed { genesis, .. } => {
            genesis.domain = DomainId::new("elsewhere").unwrap();
        }
    }
    assert_eq!(new.drop_segment(&s_old, &other_domain).await, invalid);
    assert!(
        world.segment_keys.has_live(s_old.id),
        "a refused drop leaves the moved segment's key"
    );

    // The target pool's checkpoint, through 3 >= E(S) = 2, covers it.
    assert_eq!(new.drop_segment(&s_old, &cp_q).await, Ok(()));
    assert!(world.segment_keys.is_deleted(s_old.id));
    // The moved database still reads and writes in its new pool.
    moved_writer.send(Lsn(4), vec![rec(b"d")]).unwrap().await.unwrap();
}

/// Registers whose head reads of one pool fail: that pool's heads are
/// unreadable to the node over them.
struct UnreadablePool {
    inner: Arc<dyn Objects>,
    prefix: String,
}

impl Objects for UnreadablePool {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        if key.starts_with(&self.prefix) {
            return Box::pin(async { Err(RegisterError::Failed("unreachable".into())) });
        }
        self.inner.get(key)
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        self.inner.put_if(key, bytes, condition)
    }

    fn get_if_changed<'a>(
        &'a self,
        key: &'a str,
        known: Option<&'a Tag>,
    ) -> BoxFuture<'a, Result<TaggedObject, RegisterError>> {
        if key.starts_with(&self.prefix) {
            return Box::pin(async { Err(RegisterError::Failed("unreachable".into())) });
        }
        self.inner.get_if_changed(key, known)
    }
}

/// R88 test 11. A split sealed from Hot keeps its final segment until every
/// successor, in another pool of the domain, re-roots onto a checkpoint of
/// its own: refused while the successor is unborn, while it rests on an
/// empty birth, and while its head is unreadable; admitted once it parked
/// with its own sealed checkpoint.
#[tokio::test(start_paused = true)]
async fn a_hot_split_parent_survives_until_every_successor_reroots() {
    let world = World::new(Q);
    let pool_b = PoolId::new("pool-b").unwrap();
    let parent = world.db(72);
    let child = DbRef {
        pool: pool_b.clone(),
        db: DbId(73),
        ..parent.clone()
    };
    let log = world.log(1);
    let (head, w) = wake(&log, &parent, 1).await;
    let last = hot(&head);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    drop(w);
    let split = sealed_head(
        log.seal(
            &parent,
            head.version,
            Next::End(Ending::Split {
                expected_end: Lsn(1),
                successors: vec![(child.clone(), [7; 32])],
            }),
        )
        .await,
    );
    assert_eq!(split.value.split_segment().map(|h| h.id()), Some(last.id));
    let root = Bytes::from_static(b"parent@1");
    let coverage = Checkpoint {
        root: root_digest(&root),
        ..split.value.checkpoint().unwrap().clone()
    };
    world.roots.put(
        root,
        parent.clone(),
        coverage.through,
        coverage.chain,
        RootBasis::Checkpoint(Box::new(coverage.clone())),
    );
    let kept = Err(WriteError::Definite(Refusal::Needed { through: Lsn(1) }));

    // Unborn successor: it may still read the parent.
    assert_eq!(log.drop_segment(&last, &coverage).await, kept);

    // Born on an empty root: not re-rooted yet.
    let child_log = world.log_in(3, pool_b.clone());
    let cold = child_log
        .birth(&child, Birth::empty(child.db, Bytes::from_static(b"child")))
        .await
        .unwrap();
    assert_eq!(log.drop_segment(&last, &coverage).await, kept);

    // Hot on its own first segment, its chain resting on the empty birth.
    let (woke, cw) = hot_parts(
        child_log
            .seal(&child, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let app = cw.send(Lsn(1), vec![rec(b"x")]).unwrap().await.unwrap();
    assert_eq!(log.drop_segment(&last, &coverage).await, kept);

    // Parked on its own sealed checkpoint: it re-rooted.
    let parked = sealed_head(
        child_log
            .seal(
                &child,
                woke.version,
                Next::Park {
                    root: Bytes::from_static(b"child@1"),
                    through: Lsn(1),
                    chain: app.chain,
                    last_masking: Lsn(0),
                },
            )
            .await,
    );
    assert!(matches!(parked.value, Head::Cold(_)));

    // An unreadable successor head keeps the parent (fail closed).
    let blind = world.log_over(
        4,
        Arc::new(UnreadablePool {
            inner: world.registers.clone(),
            prefix: head_key(&child)
                .rsplit_once('/')
                .map(|(dir, _)| dir.to_owned())
                .unwrap(),
        }),
    );
    assert!(blind.head(&child).await.is_err());
    assert_eq!(blind.drop_segment(&last, &coverage).await, kept);
    assert!(world.segment_keys.has_live(last.id));

    // Every successor re-rooted: the parent's final segment drops.
    assert_eq!(log.drop_segment(&last, &coverage).await, Ok(()));
    assert!(world.segment_keys.is_deleted(last.id));
}

/// R88 test 12 (client). After a move, the database's key prefix holds
/// keys of both pools. The listing reports each with its pool, and orphan
/// collection by the target pool's node never deletes the moved
/// predecessor's key: its new head chain names it (through the `Moved`
/// edge for `drop_orphan_key`).
#[tokio::test(start_paused = true)]
async fn a_moved_predecessor_key_is_listed_with_its_pool_and_never_an_orphan() {
    let world = World::new(Q);
    let pool_q = PoolId::new("pool-q").unwrap();
    let db = world.db(74);
    let moved_db = DbRef {
        pool: pool_q.clone(),
        ..db.clone()
    };
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    let s_old = hot(&head);
    let app = w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let root_p = Bytes::from_static(b"p@1");
    let parked = sealed_head(
        old.seal(
            &db,
            head.version,
            Next::Park {
                root: root_p.clone(),
                through: Lsn(1),
                chain: app.chain,
                last_masking: Lsn(0),
            },
        )
        .await,
    );
    let Head::Cold(ColdImage { basis, cut, .. }) = parked.value.clone() else {
        panic!("expected a parked head, got {:?}", parked.value)
    };
    world
        .roots
        .put(root_p.clone(), db.clone(), cut.through, cut.chain, basis.clone());
    let ended = sealed_head(
        old.seal(
            &db,
            parked.version,
            Next::End(Ending::Moved {
                to: (pool_q.clone(), db.db),
                checkpoint: None,
            }),
        )
        .await,
    );
    let new = world.log_in(2, pool_q.clone());
    let cold = new
        .birth(
            &moved_db,
            Birth {
                feed_key: FeedKey::for_database(moved_db.db),
                after: ended.version,
                image: ColdImage {
                    root: root_p,
                    basis,
                    cut,
                },
            },
        )
        .await
        .unwrap();
    let (woke, _moved_writer) = hot_parts(
        new.seal(&moved_db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let s_new = hot(&woke);

    let mut listed = world.segment_keys.list(db.db).await.unwrap();
    listed.sort_by_key(|key| key.segment.0);
    let mut expected = vec![
        (s_old.id, PoolId::new("pool").unwrap()),
        (s_new.id, pool_q.clone()),
    ];
    expected.sort_by_key(|(segment, _)| segment.0);
    assert_eq!(
        listed
            .iter()
            .map(|key| (key.segment, key.pool.clone()))
            .collect::<Vec<_>>(),
        expected,
        "one listing spans both pools, each key with its wrapping pool"
    );
    // The moved predecessor sits below the new chain's base: it is no
    // orphan of the new head, which the `Moved` edge leads to.
    assert!(matches!(
        new.drop_orphan_key(&s_old).await,
        Err(WriteError::Definite(Refusal::Needed { .. }))
    ));
    assert!(world.segment_keys.has_live(s_old.id));
}

/// R88 test 10, live move. `q` takes `p`'s hot database over without a
/// flush (`Log::take_over`): `head/p` ends `Moved { to: (q, db), last: S }`
/// rootless, and `head/q`'s first segment continues `S`. `admit_drop` walks
/// the edge to `head/q`'s chain, which names `S` as its predecessor, so a
/// checkpoint of the database in `q` through `E(S)` or beyond covers the drop
/// of `S`; a checkpoint off the edge does not.
#[tokio::test(start_paused = true)]
async fn a_live_moved_segment_is_dropped_under_the_target_pools_checkpoint() {
    let world = World::new(Q);
    let pool_q = PoolId::new("pool-q").unwrap();
    let db = world.db(75);
    let moved_db = DbRef {
        pool: pool_q.clone(),
        ..db.clone()
    };
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    let s_old = hot(&head);
    world.keepers.drop_beacons(3);
    w.send(Lsn(1), vec![rec(b"a"), rec(b"b")]).unwrap().await.unwrap();
    // A non-writer fence waits out `q` of silence.
    tokio::time::sleep(Q * 2).await;

    let new = world.log_in(2, pool_q.clone());
    let (taken, moved_writer) = hot_parts(new.take_over(&db, head.version).await.unwrap());
    assert_eq!(hot(&taken).genesis.base, Lsn(3));
    let ended = new.head(&db).await.unwrap().unwrap();
    assert!(matches!(
        &ended.value,
        Head::End { root: None, cause: EndCause::Moved { last: Some(_), .. }, .. }
    ));
    let app_q = moved_writer
        .send(Lsn(3), vec![rec(b"c")])
        .unwrap()
        .await
        .unwrap();
    let root_q = Bytes::from_static(b"q@3 live");
    let cp_q = moved_writer
        .checkpoint(Lsn(3), root_digest(&root_q), Lsn(0))
        .unwrap();
    world.roots.put(
        root_q,
        moved_db.clone(),
        Lsn(3),
        app_q.chain,
        RootBasis::Checkpoint(Box::new(cp_q.clone())),
    );

    // The same database in a pool the edge does not name never covers.
    let mut off_edge = cp_q.clone();
    off_edge.db = DbRef {
        pool: PoolId::new("pool-r").unwrap(),
        ..moved_db.clone()
    };
    assert_eq!(
        new.drop_segment(&s_old, &off_edge).await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    assert!(world.segment_keys.has_live(s_old.id));

    // The target pool's checkpoint, through 3 >= E(S) = 2, covers it.
    assert_eq!(new.drop_segment(&s_old, &cp_q).await, Ok(()));
    assert!(world.segment_keys.is_deleted(s_old.id));
    moved_writer.send(Lsn(4), vec![rec(b"d")]).unwrap().await.unwrap();
}

/// R88 test 12, live move. After `Log::take_over`, the database's key prefix
/// holds `K_S` wrapped under pool `p` and `K_S'` under pool `q`: one listing
/// authenticates both, each with its pool, and `S`'s key is no orphan of
/// `head/q`'s chain, which `drop_orphan_key` reaches through the `Moved` edge.
#[tokio::test(start_paused = true)]
async fn a_live_moved_predecessor_key_is_listed_with_its_pool_and_never_an_orphan() {
    let world = World::new(Q);
    let pool_q = PoolId::new("pool-q").unwrap();
    let db = world.db(76);
    let old = world.log(1);
    let (head, w) = wake(&old, &db, 1).await;
    let s_old = hot(&head);
    world.keepers.drop_beacons(3);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    tokio::time::sleep(Q * 2).await;

    let new = world.log_in(2, pool_q.clone());
    let (taken, _moved_writer) = hot_parts(new.take_over(&db, head.version).await.unwrap());
    let s_new = hot(&taken);

    let mut listed = world.segment_keys.list(db.db).await.unwrap();
    listed.sort_by_key(|key| key.segment.0);
    let mut expected = vec![
        (s_old.id, PoolId::new("pool").unwrap()),
        (s_new.id, pool_q.clone()),
    ];
    expected.sort_by_key(|(segment, _)| segment.0);
    assert_eq!(
        listed
            .iter()
            .map(|key| (key.segment, key.pool.clone()))
            .collect::<Vec<_>>(),
        expected,
        "one listing spans both pools, each key with its wrapping pool"
    );
    assert!(matches!(
        new.drop_orphan_key(&s_old).await,
        Err(WriteError::Definite(Refusal::Needed { .. }))
    ));
    assert!(world.segment_keys.has_live(s_old.id));
}
