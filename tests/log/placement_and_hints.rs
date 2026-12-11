use logkeeper_contract::Zone;
use std::time::Duration;

use bytes::Bytes;
use logkeeper::KeeperSet;
use logkeeper_contract::{Birth, DbRef, KeeperId, Lsn, Next};
use logkeeper_testkit::MemoryKeepers;

use super::support::{Q, World, hot_parts, rec};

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
    let zones: Vec<Zone> = live
        .iter()
        .map(|m| m.zone.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let hint = |keeper: KeeperId, zone: &Zone| KeeperHint {
        keeper,
        zone: zone.clone(),
        address: String::new(),
        formats: vec![logkeeper_contract::LOG_FORMAT],
        state: HintState::Active,
        expires_at_ms: 2_000,
        free: 100,
        load: 0,
        capacity: 1,
    };
    let mut hints: Vec<KeeperHint> = live.iter().map(|m| hint(m.keeper, &m.zone)).collect();
    // A dead keeper per zone whose hints have not expired yet.
    let dead: HashSet<KeeperId> = (0..zones.len())
        .map(|i| KeeperId(900 + i as u128))
        .collect();
    for (i, zone) in zones.iter().enumerate() {
        hints.push(hint(KeeperId(900 + i as u128), zone));
    }
    let log = world.log(1);
    log.set_keepers(keeper_set(&hints, 1_000));
    let mut picked_dead_first = 0;
    for n in 1..=24 {
        let db = world.db(n);
        let cold = log
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
        let (hot, w) = hot_parts(
            log.seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        let segment = hot.value.segment().unwrap();
        let members: HashSet<KeeperId> = segment.genesis.members.iter().map(|m| m.keeper).collect();
        assert_eq!(members.len(), 3);
        assert!(members.is_disjoint(&dead), "no dead keeper is a member");
        let zones: HashSet<&str> = segment
            .genesis
            .members
            .iter()
            .map(|m| m.zone.as_str())
            .collect();
        assert_eq!(zones.len(), 3);
        for member in &segment.genesis.members {
            assert!(
                world.keepers.state(member.keeper, segment.id).is_some(),
                "created at every member"
            );
        }
        let first = keeper_set(&hints, 1_000)
            .choose(segment.genesis.nonce, &HashSet::new())
            .unwrap();
        if first.iter().any(|m| dead.contains(&m.keeper)) {
            picked_dead_first += 1;
        }
        w.append(Lsn(1), vec![rec(b"x")]).await.unwrap();
    }
    assert!(
        picked_dead_first > 0,
        "the hash did pick a dead keeper first, and fell over"
    );
}

/// SCALE-v1 S1, the design partner's condition: a stale bucket `_members`
/// summary still lists withdrawn keepers (stopped, their entries not yet past
/// TTL). Placement may pick one; its genesis is refused (unreachable), the
/// keeper is excluded, the next candidate of its zone is chosen, and the
/// head is installed only on three live members.
#[tokio::test]
async fn a_stale_bucket_summary_naming_a_withdrawn_keeper_never_installs_it() {
    use logkeeper::{BucketDepths, HintStore, keeper_set, node_hints};
    use logkeeper_proto::{BucketSummary, HintBucket, HintState, KeeperHint, hint_members_key};
    use logkeeper_testkit::MemoryHints;
    use std::collections::HashSet;

    let world = World::new(Q);
    let log = world.log(1);
    let store = MemoryHints::new();
    // A few keepers per zone: every keeper of a zone shares the root leaf.
    for member in world.keepers.members() {
        let hint = KeeperHint::of(
            member.keeper,
            member.zone.clone(),
            "",
            HintState::Active,
            2_000,
            100,
        );
        store.join("cell", &hint, 0).await.unwrap();
    }
    // Withdraw one keeper per zone: it stops answering, and its summary
    // entry stays until its TTL.
    let mut withdrawn = HashSet::new();
    let mut seen_zones = HashSet::new();
    for member in world.keepers.members() {
        if seen_zones.insert(member.zone.clone()) {
            world.keepers.stop(member.keeper);
            withdrawn.insert(member.keeper);
        }
    }
    for zone in &seen_zones {
        let Some(BucketSummary::Leaf(summary)) = BucketSummary::decode(
            &store
                .get(hint_members_key("cell", zone, HintBucket::ROOT))
                .await
                .unwrap()
                .unwrap(),
        ) else {
            panic!("a root leaf");
        };
        assert!(
            summary
                .hints
                .iter()
                .any(|hint| withdrawn.contains(&hint.keeper)),
            "stale"
        );
    }
    let mut depths = BucketDepths::default();
    let zones: Vec<Zone> = seen_zones.iter().cloned().collect();
    let read = node_hints(
        &store,
        "cell",
        &zones,
        log.node(),
        logkeeper::NODE_BUCKETS,
        &mut depths,
        1_000,
    )
    .await
    .unwrap();
    let hints: Vec<KeeperHint> = read.into_iter().map(|ranked| ranked.hint).collect();
    assert!(hints.iter().any(|hint| withdrawn.contains(&hint.keeper)));
    log.set_keepers(keeper_set(&hints, 1_000));

    let mut picked_withdrawn_first = 0;
    for n in 1..=24 {
        let db = world.db(n);
        let cold = log
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
        let (hot, w) = hot_parts(
            log.seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        let segment = hot.value.segment().unwrap();
        let members: HashSet<KeeperId> = segment.genesis.members.iter().map(|m| m.keeper).collect();
        assert_eq!(members.len(), 3);
        assert!(
            members.is_disjoint(&withdrawn),
            "a withdrawn keeper is never installed"
        );
        let zones: HashSet<&str> = segment
            .genesis
            .members
            .iter()
            .map(|m| m.zone.as_str())
            .collect();
        assert_eq!(zones.len(), 3);
        for member in &segment.genesis.members {
            assert!(
                world.keepers.state(member.keeper, segment.id).is_some(),
                "a live member holds it"
            );
        }
        let first = keeper_set(&hints, 1_000)
            .choose(segment.genesis.nonce, &HashSet::new())
            .unwrap();
        if first.iter().any(|m| withdrawn.contains(&m.keeper)) {
            picked_withdrawn_first += 1;
        }
        w.append(Lsn(1), vec![rec(b"x")]).await.unwrap();
    }
    assert!(
        picked_withdrawn_first > 0,
        "the stale summary did lead placement to a withdrawn keeper first"
    );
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
        let cold = log
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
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
    let queue = ResealQueue::new(
        Pacing {
            rate: 100.0,
            burst: 2,
            in_flight: 2,
        },
        Duration::from_millis(10),
    );
    let done = log
        .reseal_paced(&queue, affected.clone(), |db| {
            u64::try_from(db.db.0).unwrap() * 1000
        })
        .await;
    assert_eq!(done.len(), affected.len());
    for (db, result) in done {
        // Each reseal returns the new segment's only writer.
        let (head, writer) = hot_parts(result.unwrap());
        let segment = head.value.segment().unwrap();
        assert_eq!(writer.segment(), &segment);
        assert!(
            segment
                .genesis
                .members
                .iter()
                .all(|m| !dead.contains(&m.keeper)),
            "{db:?} left the lost zone"
        );
        let zones: HashSet<&str> = segment
            .genesis
            .members
            .iter()
            .map(|m| m.zone.as_str())
            .collect();
        assert_eq!(zones.len(), 3);
    }
}

/// SCALE-v1.1 S7: a keeper whose hint says `Draining` is never chosen, so
/// never installed, though it is live and answers.
#[tokio::test]
async fn a_draining_keeper_is_never_installed() {
    use logkeeper::keeper_set;
    use logkeeper_proto::{HintState, KeeperHint};
    use std::collections::HashSet;

    let world = World::new(Q);
    let log = world.log(1);
    let mut draining = HashSet::new();
    let mut zones = HashSet::new();
    let hints: Vec<KeeperHint> = world
        .keepers
        .members()
        .into_iter()
        .map(|m| {
            let state = if zones.insert(m.zone.clone()) {
                draining.insert(m.keeper);
                world.keepers.drain(m.keeper, true);
                HintState::Draining
            } else {
                HintState::Active
            };
            KeeperHint::of(m.keeper, m.zone, "", state, 2_000, 100)
        })
        .collect();
    log.set_keepers(keeper_set(&hints, 1_000));
    for n in 1..=24 {
        let db = world.db(n);
        let cold = log
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
        let (hot, w) = hot_parts(
            log.seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        let segment = hot.value.segment().unwrap();
        let members: HashSet<KeeperId> = segment.genesis.members.iter().map(|m| m.keeper).collect();
        assert_eq!(members.len(), 3);
        assert!(
            members.is_disjoint(&draining),
            "a draining keeper is never installed"
        );
        w.append(Lsn(1), vec![rec(b"x")]).await.unwrap();
    }
    // `choose` never returns them for any nonce.
    let set = keeper_set(&hints, 1_000);
    for nonce in 0..64u128 {
        if let Some(chosen) = set.choose(nonce, &HashSet::new()) {
            assert!(chosen.iter().all(|m| !draining.contains(&m.keeper)));
        }
    }
}

/// SCALE-v1.1 S7: a stale summary still says `Active` for a keeper that is
/// now draining. Placement may pick it; its genesis is refused `Draining`
/// (definite: it holds nothing), the keeper is excluded, the round retries
/// on another keeper of its zone, and the head is installed only on three
/// keepers that took the segment.
#[tokio::test]
async fn a_stale_active_summary_for_a_draining_keeper_retries_elsewhere() {
    use logkeeper::keeper_set;
    use logkeeper_contract::SegmentId;
    use logkeeper_proto::{HintState, KeeperHint};
    use std::collections::HashSet;

    let world = World::new(Q);
    let log = world.log(1);
    let hints: Vec<KeeperHint> = world
        .keepers
        .members()
        .into_iter()
        .map(|m| KeeperHint::of(m.keeper, m.zone, "", HintState::Active, 2_000, 100))
        .collect();
    let mut draining = HashSet::new();
    let mut zones = HashSet::new();
    for m in world.keepers.members() {
        if zones.insert(m.zone.clone()) {
            world.keepers.drain(m.keeper, true);
            draining.insert(m.keeper);
        }
    }
    log.set_keepers(keeper_set(&hints, 1_000));
    let mut picked_draining_first = 0;
    for n in 1..=24 {
        let db = world.db(n);
        let cold = log
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
        let (hot, w) = hot_parts(
            log.seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        let segment = hot.value.segment().unwrap();
        let members: HashSet<KeeperId> = segment.genesis.members.iter().map(|m| m.keeper).collect();
        assert_eq!(members.len(), 3);
        assert!(
            members.is_disjoint(&draining),
            "a draining keeper is never installed"
        );
        for member in &segment.genesis.members {
            assert!(
                world.keepers.state(member.keeper, segment.id).is_some(),
                "a member holds it"
            );
        }
        let first = keeper_set(&hints, 1_000)
            .choose(segment.genesis.nonce, &HashSet::new())
            .unwrap();
        if first.iter().any(|m| draining.contains(&m.keeper)) {
            picked_draining_first += 1;
        }
        // The refusal was definite: a draining keeper holds no segment.
        for keeper in &draining {
            let none: Option<SegmentId> =
                world.keepers.state(*keeper, segment.id).map(|_| segment.id);
            assert_eq!(none, None);
        }
        w.append(Lsn(1), vec![rec(b"x")]).await.unwrap();
    }
    assert!(
        picked_draining_first > 0,
        "the stale summary did pick a draining keeper first"
    );
}
