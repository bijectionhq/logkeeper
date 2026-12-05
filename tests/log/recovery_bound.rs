use logkeeper_contract::{BatchSeal, Lsn, RecoveryBound, Refusal, Signer, Unknown, UnknownCause, WriteError};

use super::support::{Q, World, hot, members, rec, wake};

#[tokio::test(start_paused = true)]
async fn recovery_bound_requires_a_matching_quorum() {
    let world = World::new(Q);
    let db = world.db(943);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&segment);
    let signer = log.writer_signer(segment.id).unwrap();
    world.keepers.forge_appends(segment.id, signer, &m[..2]);

    let error = writer.append(Lsn(2), vec![rec(b"b"), rec(b"c")]).await.unwrap_err();
    let WriteError::Unknown(Unknown {
        cause: UnknownCause::Equivocated { held: Some(held), sent },
    }) = error else {
        panic!("expected an unknown equivocation with evidence, got {error:?}");
    };
    let reader = world.log(2);
    assert_eq!(
        reader.recovery_bound(&segment, &held).await,
        Ok(RecoveryBound { through: Lsn(3), seal: *held }),
    );
    assert_eq!(reader.recovery_bound(&segment, &sent).await, Err(Refusal::Corrupted));

    // Both remaining keepers answer and hold the position, but their split
    // and unsplit histories disagree. A single verified path is insufficient.
    world.keepers.stop(m[1]);
    assert_eq!(reader.recovery_bound(&segment, &held).await, Err(Refusal::Unreachable));
}

#[tokio::test(start_paused = true)]
async fn recovery_bound_refuses_the_wrong_key_and_a_signed_bad_link() {
    let world = World::new(Q);
    let db = world.db(944);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    writer.append(Lsn(2), vec![rec(b"b")]).await.unwrap();
    let held = writer.committed_seal(Lsn(2)).unwrap();
    let signer = log.writer_signer(segment.id).unwrap();
    let wrong_key = Signer::generate();
    let wrong_signature = BatchSeal::sign_batch(
        &wrong_key, segment.id, held.last, held.previous_last, held.previous, held.chain, held.plain_root, held.commit,
    );
    let mut wrong_previous = held.previous;
    wrong_previous[0] ^= 1;
    let unlinked = BatchSeal::sign_batch(
        &signer, segment.id, held.last, held.previous_last, wrong_previous, held.chain, held.plain_root, held.commit,
    );
    assert!(unlinked.verifies_batch(&segment.genesis.header()));
    for seal in [wrong_signature, unlinked] {
        assert_eq!(log.recovery_bound(&segment, &seal).await, Err(Refusal::Corrupted));
    }
    // A re-signature with a later commit names the same stored batch.
    assert_eq!(
        log.recovery_bound(&segment, &held).await,
        Ok(RecoveryBound { through: Lsn(2), seal: held }),
    );
}
