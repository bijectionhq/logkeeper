use std::sync::Arc;
use std::time::Duration;

use logkeeper::{KeeperSet, Log};
use logkeeper_contract::{CellId, KeeperId, Lsn, NoRoots, NodeId, Refusal, Scope};

use super::support::{Q, World, cell, hot, key, members, pool, rec, wake};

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
