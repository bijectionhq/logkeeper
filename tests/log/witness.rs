use std::sync::Arc;
use std::time::Duration;

use logkeeper::{KeeperSet, Log};
use logkeeper_contract::{CellId, KeeperId, Lsn, NoRoots, NodeId, QUORUM, Refusal, Scope};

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
        .send(Lsn(1), vec![rec(b"a")])
        .unwrap()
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
            .send(Lsn(at), vec![rec(b"x")])
            .unwrap()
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
/// write. It asks `QUORUM + 1` zones, one keeper each (SCALE-v1 S3), needs a
/// quorum of distinct zones, and keepers refuse a caller of another cell.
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
    // Six keepers over three zones: one keeper of each zone answers.
    assert_eq!(witnessed.answers.len(), QUORUM + 1);
    let zones: std::collections::HashSet<&str> =
        witnessed.answers.iter().map(|a| a.zone.as_str()).collect();
    assert_eq!(zones.len(), QUORUM + 1);
    assert!(witnessed.time.lo <= witnessed.time.hi);
    assert_eq!(
        witnessed.check(&cell(), &nonce, verifier.as_ref()),
        Ok(witnessed.time.clone())
    );
    assert_eq!(
        witnessed.check(&cell(), &[8; 32], verifier.as_ref()),
        Err(Refusal::Corrupted)
    );

    // Nothing was written anywhere.
    for member in world.keepers.members() {
        assert!(world.keepers.wal(member.keeper).is_empty());
    }
    assert!(world.keepers.all().is_empty());

    // A zone whose first keeper is down answers through its second.
    world.keepers.stop(KeeperId(1));
    let second = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(second.answers.len(), QUORUM + 1);
    assert!(second.answers.iter().all(|a| a.keeper != KeeperId(1)));
    world.keepers.restart(KeeperId(1));

    // Zones z0 = {1, 4}, z1 = {2, 5}, z2 = {3, 6}: two zones answer, one does not.
    world.keepers.stop(KeeperId(1));
    world.keepers.stop(KeeperId(4));
    let two = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(two.answers.len(), 2);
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
        logkeeper_testkit::test_domain(),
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

/// `lo`/`hi` are the min/max of the asked keepers' own clocks; a keeper
/// whose clock goes back signs its last time again, one whose clock jumps
/// more than `MAX_WITNESS_STEP` ahead refuses, and the rest still answer.
/// Three keepers in three zones: every keeper is asked.
#[tokio::test(start_paused = true)]
async fn a_witness_spans_the_keepers_clocks_and_bounds_their_steps() {
    let world = World::with_keepers(Q, 3, 3);
    let log = world.log(1);
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    let nonce = [7; 32];
    world.keepers.skew(KeeperId(1), 300_000_000);
    let skewed = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(skewed.answers.len(), 3);
    assert!(skewed.time.hi - skewed.time.lo >= 300_000_000);
    assert_eq!(
        skewed.time.hi,
        skewed.answers.iter().map(|a| a.at_us).max().unwrap()
    );
    let signed = |w: &logkeeper_contract::Witnessed, k: u128| {
        w.answers.iter().find(|a| a.keeper == KeeperId(k)).map(|a| a.at_us)
    };
    world.keepers.skew(KeeperId(1), -3_600_000_000);
    world.keepers.skew(KeeperId(2), 3_600_000_000);
    let bounded = log.witness(&scope, nonce).await.unwrap();
    assert_eq!(signed(&bounded, 1), signed(&skewed, 1));
    assert_eq!(signed(&bounded, 2), None);
    assert_eq!(bounded.answers.len(), 2);
    assert!(bounded.time.hi < bounded.time.lo + 3_600_000_000);
}

/// S3: a cell of thirty keepers is asked in `QUORUM + 1` zones, one keeper
/// each: the cost does not grow with the cell.
#[tokio::test(start_paused = true)]
async fn a_witness_in_a_large_cell_asks_one_keeper_per_zone() {
    let world = World::with_keepers(Q, 30, 3);
    let log = world.log(1);
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    for seed in 0..8u8 {
        let witnessed = log.witness(&scope, [seed; 32]).await.unwrap();
        assert_eq!(witnessed.answers.len(), QUORUM + 1);
        let zones: std::collections::HashSet<&str> =
            witnessed.answers.iter().map(|a| a.zone.as_str()).collect();
        assert_eq!(zones.len(), QUORUM + 1);
    }
}

/// S3, the design partner's condition: `bounded_time` reused 0.9 s later
/// gives an interval containing both bounds of a fresh witness taken then,
/// with no keeper asked; `witness` is never reused; past `WITNESS_REUSE` the
/// node asks again.
#[tokio::test(start_paused = true)]
async fn bounded_time_reuses_a_widened_interval_and_witness_never_does() {
    let world = World::with_keepers(Q, 3, 3);
    let log = world.log(1);
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    // Spread the clocks so the interval has a width.
    world.keepers.skew(KeeperId(2), 100_000);
    let first = log.bounded_time(&scope).await.unwrap();
    assert_eq!(first.answers.len(), 3);

    tokio::time::advance(Duration::from_millis(900)).await;
    let reused = log.bounded_time(&scope).await.unwrap();
    let fresh = log.witness(&scope, [3; 32]).await.unwrap();
    assert!(
        reused.time.lo <= fresh.time.lo && fresh.time.hi <= reused.time.hi,
        "reused {:?} contains fresh {:?}",
        (reused.time.lo, reused.time.hi),
        (fresh.time.lo, fresh.time.hi)
    );
    // Both ends widened around the elapsed time: lo down, hi up.
    assert!(reused.time.lo < first.time.lo + 900_000);
    assert!(reused.time.hi > first.time.hi + 900_000);
    assert_eq!(reused.answers, first.answers, "no new round");

    // With every keeper down, reuse still answers inside the window, and
    // `witness` (a fresh round over the caller's nonce) does not.
    for k in 1..=3 {
        world.keepers.stop(KeeperId(k));
    }
    tokio::time::advance(Duration::from_millis(500)).await;
    let anchored = log.bounded_time(&scope).await.unwrap();
    assert!(anchored.time.lo >= fresh.time.lo);
    assert_eq!(log.witness(&scope, [4; 32]).await, Err(Refusal::Unreachable));
    // Past the reuse window it asks again.
    tokio::time::advance(Duration::from_millis(600)).await;
    assert_eq!(log.bounded_time(&scope).await, Err(Refusal::Unreachable));
    for k in 1..=3 {
        world.keepers.restart(KeeperId(k));
    }
    assert!(log.bounded_time(&scope).await.is_ok());
}

/// S3: a writer's append acks seed `bounded_time`, so a writing node needs
/// no witness round; another cell is never answered from them.
#[tokio::test(start_paused = true)]
async fn append_acks_seed_bounded_time() {
    let world = World::new(Q);
    let db = world.db(42);
    let log = world.log(1);
    let (_, w) = wake(&log, &db, 1).await;
    let appended = w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    for member in world.keepers.members() {
        world.keepers.stop(member.keeper);
    }
    let scope = Scope {
        cell: cell(),
        pool: pool(),
    };
    let time = log.bounded_time(&scope).await.unwrap();
    assert!(time.answers.is_empty(), "from acks, unsigned");
    // Anchored at the acks: each end only widens outward from them as
    // local time passes (lo by elapsed − drift, hi by elapsed + drift).
    assert!(time.time.lo >= appended.witnessed.lo);
    assert!(time.time.hi >= appended.witnessed.hi);
    assert!(time.time.lo <= time.time.hi);
    let foreign = Scope {
        cell: CellId::new("other").unwrap(),
        pool: pool(),
    };
    assert_eq!(log.bounded_time(&foreign).await, Err(Refusal::Unreachable));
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
