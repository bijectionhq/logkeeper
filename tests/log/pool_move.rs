use bytes::Bytes;
use logkeeper_contract::{
    Birth, ColdImage, Cut, FeedKey,
    CellId, DbId, DbRef, EndCause, Ending, Head, HeadVersion, Lsn, Next, PoolId, Predecessor,
    Refusal, RootBasis, WriteError,
};

use super::support::{Q, World, hot, hot_parts, rec, sealed_head, wake};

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
        .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .unwrap()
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
    let Head::Cold(ColdImage {
        root: parked_root,
        basis: parked_basis,
        cut: Cut { through: parked_through, chain: parked_chain, .. },
    }) = parked.value.clone()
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
    let adopted = Head::Cold(ColdImage {
        root: root.clone(),
        basis: basis.clone(),
        cut: Cut { through: end, chain, last_masking },
    });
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
        new.birth(
            &other_db,
            Birth {
                feed_key: FeedKey::for_database(other_db.db),
                after: ended.version,
                image: ColdImage {
                    root: root.clone(),
                    basis: basis.clone(),
                    cut: Cut {
                        through: end,
                        chain,
                        last_masking,
                    },
                },
            },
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
        .birth(
            &moved_db,
            Birth {
                feed_key: FeedKey::for_database(moved_db.db),
                after: ended.version,
                image: ColdImage {
                    root: root.clone(),
                    basis: basis.clone(),
                    cut: Cut {
                        through: end,
                        chain,
                        last_masking,
                    },
                },
            },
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
    moved_writer.send(Lsn(3), vec![rec(b"c")]).unwrap().await.unwrap();
}
