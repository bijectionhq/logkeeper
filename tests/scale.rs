//! Operation costs stay constant as the cell grows. The workload runs with
//! 10 and 1,000 keepers, and with keys from 10 and 10,000 other
//! databases' keys, through counting ports (testkit `CountingPort`,
//! `CountingRegisters`, `CountingSegmentKeys`); each count is asserted
//! equal across sizes or within the bound below.
//! The hint layer alone also runs at 100,000 simulated keepers.
//!
//! | Operation | Bound |
//! |---|---|
//! | append | 1 head GET and 3 members |
//! | seal (Hot) | genesis to 3 + fence 3 + head CAS + K_S create |
//! | fence | 1 head GET and 3 members |
//! | witness | ≤ 2 × (QUORUM + 1); `bounded_time` ≤ 1 round per WITNESS_REUSE |
//! | placement (choose) | ≤ 2 × zones scored |
//! | hint refresh (per node) | steady state exactly NODE_BUCKETS × zones GETs, no listing (S6, S8) |
//! | hint summary | ≤ MAX_BUCKET_MEMBERS (64) members (S6) |
//! | member address lookup | ≤ MEMBER_LOOKUP_READS GETs per zone once, then cached |
//! | orphan GC (per winning seal) | that db's K_S prefix only |
//!
//! Hint buckets (S6): a zone's buckets form a trie that splits as keepers
//! join; no bucket count is configured, so every cell size uses the same
//! layout and the same `NODE_BUCKETS`.

use logkeeper_contract::Zone;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use logkeeper::{
    BucketDepths, KeeperSet, Log, LogConfig, MemoryRegisters, NODE_BUCKETS, Objects,
    keeper_set_ranked, node_hints,
};
use logkeeper_contract::{
    Birth, CellId, DbId, DbRef, KeeperId, Key32, Lsn, Next, NoRoots, NodeId, PoolId, QUORUM,
    Record, Scope, SegmentId, Writer,
};
use logkeeper_proto::{
    BucketSummary, HintBucket, HintState, KeeperHint, MAX_BUCKET_MEMBERS, hint_members_key,
};
use logkeeper_testkit::{
    CountingPort, CountingRegisters, CountingSegmentKeys, MemoryHints, MemoryKeepers,
    MemorySegmentKeys,
};

const Q: Duration = Duration::from_millis(1000);
const ZONES: u128 = 3;
/// The hints' clock: they expire far later.
const NOW_MS: u64 = 1;

fn cell_id() -> CellId {
    CellId::new("cell").unwrap()
}

/// Keeper `k`'s IPv6 endpoint in hints (member networking is IPv6 only).
fn hint_address(k: u128) -> String {
    let ip = std::net::Ipv6Addr::from((0xfd00_u128 << 112) | (k & ((1 << 112) - 1)));
    std::net::SocketAddrV6::new(ip, 5448, 0, 0).to_string()
}

fn pool() -> PoolId {
    PoolId::new("pool").unwrap()
}

fn db(n: u128) -> DbRef {
    DbRef {
        cell: cell_id(),
        pool: pool(),
        db: DbId(n),
    }
}

fn rec(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes), [0; 32])
}

/// One cell and one node over counting ports.
struct Cell {
    memory: MemoryKeepers,
    port: Arc<CountingPort>,
    hints: Arc<CountingRegisters>,
    registers: Arc<CountingRegisters>,
    keys: Arc<CountingSegmentKeys>,
    memory_keys: Arc<MemorySegmentKeys>,
    log: Log,
    listed: usize,
}

/// What one operation cost, by `<port>.<kind>`.
type Cost = BTreeMap<String, usize>;

impl Cell {
    async fn new(keepers: u128, other_dbs: u128) -> Self {
        let memory = MemoryKeepers::new(keepers, ZONES, u64::try_from(Q.as_millis()).unwrap())
            .in_cell(cell_id())
            .unwrap();
        let store = Arc::new(MemoryHints::new());
        for member in memory.members() {
            let hint = KeeperHint::of(
                member.keeper,
                member.zone.clone(),
                [hint_address(member.keeper.0)],
                HintState::Active,
                u64::MAX / 2,
                1_000,
            )
            .with_load(u64::try_from(member.keeper.0 % 5).unwrap(), 100);
            store.join("cell", &hint, 0).await.unwrap();
        }
        let memory_keys = Arc::new(MemorySegmentKeys::new());
        // Other databases' keys: one leftover each, never this node's.
        for n in 0..other_dbs {
            memory_keys
                .plant(
                    &db(1_000_000 + n),
                    SegmentId((0xbeef_u128 << 64) | n),
                    logkeeper_contract::HeadVersion(1),
                    &Key32::random().unwrap(),
                )
                .unwrap();
        }
        let port = CountingPort::new(memory.port([1; 32], NodeId(1), cell_id(), pool()));
        let hints = CountingRegisters::new(store);
        let registers = CountingRegisters::new(Arc::new(MemoryRegisters::new()));
        let keys = CountingSegmentKeys::new(memory_keys.clone());
        let mut config = LogConfig::new(Q);
        config.call_timeout = Duration::from_millis(200);
        config.retries = 1;
        config.fresh_deadline = Duration::from_secs(3);
        let log = Log::new(
            port.clone(),
            registers.clone(),
            keys.clone(),
            KeeperSet::new(Vec::new()),
            cell_id(),
            logkeeper_testkit::test_domain(),
            pool(),
            config,
            memory.identities(),
            Arc::new(NoRoots),
        )
        .unwrap();
        let listed = memory_keys.listed_entries();
        Self {
            memory,
            port,
            hints,
            registers,
            keys,
            memory_keys,
            log,
            listed,
        }
    }

    /// Everything counted since the last call, by `<port>.<kind>`, and the
    /// key-home entries listings visited.
    fn take(&mut self) -> Cost {
        let mut cost = Cost::new();
        for (prefix, counts) in [
            ("keeper", self.port.counts.take()),
            ("hints", self.hints.counts.take()),
            ("register", self.registers.counts.take()),
            ("keys", self.keys.counts.take()),
        ] {
            for (kind, n) in counts {
                cost.insert(format!("{prefix}.{kind}"), n);
            }
        }
        let listed = self.memory_keys.listed_entries();
        if listed > self.listed {
            cost.insert("keys.listed_entries".into(), listed - self.listed);
        }
        self.listed = listed;
        cost
    }

    /// The cell's zones, as a node is configured with them (S8).
    fn zones(&self) -> Vec<Zone> {
        self.memory
            .members()
            .into_iter()
            .map(|m| m.zone)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Lets every lane deliver what the operation sent (paused clock).
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn n(cost: &Cost, key: &str) -> usize {
    cost.get(key).copied().unwrap_or(0)
}

/// One cell's costs per operation. Beacons are left out: they are a writer's
/// background traffic to its own three members, not an operation's cost.
async fn workload(keepers: u128, other_dbs: u128) -> BTreeMap<&'static str, Cost> {
    let mut cell = Cell::new(keepers, other_dbs).await;
    let mut costs = BTreeMap::new();
    cell.take();

    // Hint refresh: the node reads its buckets.
    let read = node_hints(
        cell.hints.as_ref(),
        "cell",
        &cell.zones(),
        cell.log.node(),
        NODE_BUCKETS,
        &mut BucketDepths::default(),
        NOW_MS,
    )
    .await
    .unwrap();
    costs.insert("refresh", cell.take());
    let set = keeper_set_ranked(&read, NOW_MS);
    cell.log.set_keepers(set.clone());

    // Placement: candidates scored per choice.
    let mut placement = Cost::new();
    for nonce in 0..32u128 {
        let (chosen, scored) = set.choose_scored(nonce, &HashSet::new());
        let chosen = chosen.expect("three zones");
        assert_eq!(
            chosen
                .iter()
                .map(|m| m.zone.as_str())
                .collect::<HashSet<_>>()
                .len(),
            3
        );
        let max = placement.entry("scored".into()).or_default();
        *max = (*max).max(scored);
    }
    costs.insert("placement", placement);

    // Create, then wake (seal a cold head Hot): genesis, K_S, head CAS.
    let db = db(42);
    let cold = cell
        .log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    cell.settle().await;
    costs.insert("create", cell.take());
    let (head, writer) = cell
        .log
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_parts();
    let writer = writer.expect("a hot seal");
    cell.settle().await;
    costs.insert("seal_cold", cell.take());

    // Appends: one batch each to the three members.
    let mut append = Cost::new();
    for at in 1..=3u64 {
        writer.send(Lsn(at), vec![rec(b"x")]).unwrap().await.unwrap();
        cell.settle().await;
        let cost = cell.take();
        for kind in ["register.get", "keeper.append"] {
            let entry = append.entry(kind.into()).or_default();
            *entry = (*entry).max(n(&cost, kind));
        }
    }
    costs.insert("append", append);

    // Reseal Hot over a silent writer: fence, genesis, head CAS, K_S, and
    // the orphan collection's listing of this database's prefix only.
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    cell.take();
    let (next, writer) = cell
        .log
        .seal(&db, head.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_parts();
    let writer = writer.expect("a hot seal");
    cell.settle().await;
    let mut reseal = cell.take();
    reseal.retain(|kind, _| kind != "keeper.beacon");
    costs.insert("reseal", reseal);

    // Fence the new segment once its writer is silent.
    let segment = next.value.segment().expect("hot");
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    cell.take();
    cell.log.fence(&segment).await.unwrap();
    cell.settle().await;
    costs.insert("fence", cell.take());

    // Witness: one fresh round; bounded_time reuses it within the window,
    // then asks again past it.
    let scope = Scope {
        cell: cell_id(),
        pool: pool(),
    };
    cell.take();
    cell.log.witness(&scope, [1; 32]).await.unwrap();
    costs.insert("witness", cell.take());
    cell.log.bounded_time(&scope).await.unwrap();
    costs.insert("bounded_time_reused", cell.take());
    tokio::time::advance(Duration::from_millis(1_100)).await;
    cell.log.bounded_time(&scope).await.unwrap();
    costs.insert("bounded_time_fresh", cell.take());
    let _ = cell.port.take_keepers();
    costs
}

fn assert_table_bounds(costs: &BTreeMap<&'static str, Cost>, label: &str) {
    let zones = usize::try_from(ZONES).unwrap();
    let refresh = &costs["refresh"];
    assert_eq!(
        n(refresh, "hints.children") + n(refresh, "hints.get_prefix"),
        0,
        "{label}: no listing"
    );
    assert!(
        n(refresh, "hints.get") >= NODE_BUCKETS * zones,
        "{label}: refresh GETs {refresh:?}"
    );
    assert!(
        refresh
            .keys()
            .all(|kind| !kind.starts_with("hints.") || kind == "hints.get"),
        "{label}: a refresh only GETs {refresh:?}"
    );
    let scored = n(&costs["placement"], "scored");
    assert!(
        scored >= zones && scored <= 2 * zones,
        "{label}: scored {scored}"
    );
    assert_eq!(
        n(&costs["append"], "keeper.append"),
        3,
        "{label}: append to 3 members"
    );
    assert_eq!(
        n(&costs["append"], "register.get"),
        1,
        "{label}: append checks the head"
    );
    let seal = &costs["seal_cold"];
    assert_eq!(n(seal, "keeper.genesis"), 3, "{label}: {seal:?}");
    assert_eq!(n(seal, "keys.create"), 1, "{label}: {seal:?}");
    assert_eq!(n(seal, "register.put"), 1, "{label}: one head CAS {seal:?}");
    let reseal = &costs["reseal"];
    assert!(
        (2..=3).contains(&n(reseal, "keeper.fence")),
        "{label}: {reseal:?}"
    );
    assert_eq!(n(reseal, "keeper.genesis"), 3, "{label}: {reseal:?}");
    assert_eq!(n(reseal, "keys.create"), 1, "{label}: {reseal:?}");
    assert_eq!(n(reseal, "register.put"), 1, "{label}: {reseal:?}");
    assert!(
        n(reseal, "keys.list") <= 1,
        "{label}: one listing of the db's prefix {reseal:?}"
    );
    assert!(
        (2..=3).contains(&n(&costs["fence"], "keeper.fence")),
        "{label}: {:?}",
        costs["fence"]
    );
    assert_eq!(
        n(&costs["fence"], "register.get"),
        1,
        "{label}: fence checks the head"
    );
    let witness = n(&costs["witness"], "keeper.witness");
    assert_eq!(
        witness,
        QUORUM + 1,
        "{label}: one keeper per zone, none failing"
    );
    assert!(witness <= 2 * (QUORUM + 1));
    assert_eq!(
        n(&costs["bounded_time_reused"], "keeper.witness"),
        0,
        "{label}: reused"
    );
    assert_eq!(
        n(&costs["bounded_time_fresh"], "keeper.witness"),
        QUORUM + 1,
        "{label}"
    );
}

/// The operations whose cost must be identical across cell sizes.
const EQUAL: [&str; 9] = [
    "create",
    "seal_cold",
    "append",
    "reseal",
    "fence",
    "witness",
    "bounded_time_reused",
    "bounded_time_fresh",
    "placement",
];

/// S5: 10 versus 1,000 keepers.
#[tokio::test(start_paused = true)]
async fn per_operation_cost_is_constant_in_the_number_of_keepers() {
    let small = workload(10, 10).await;
    let large = workload(1_000, 10).await;
    assert_table_bounds(&small, "10 keepers");
    assert_table_bounds(&large, "1,000 keepers");
    for op in EQUAL {
        if op == "placement" {
            // Bounded, not equal: a bucket of one candidate scores one.
            continue;
        }
        assert_eq!(small[op], large[op], "{op}: 10 versus 1,000 keepers");
    }
    // A first refresh walks down once: bounded by the trie's depth.
    let zones = usize::try_from(ZONES).unwrap();
    for costs in [&small, &large] {
        let gets = n(&costs["refresh"], "hints.get");
        assert!(gets <= NODE_BUCKETS * zones * logkeeper_law::MAX_BUCKET_READS as usize);
    }
}

/// S5 and S4: 10 versus 10,000 other databases. Nothing this node does
/// reads another database's keys: every count, the key-home entries its
/// orphan collection lists included, is equal.
#[tokio::test(start_paused = true)]
async fn per_operation_cost_is_constant_in_the_number_of_databases() {
    let few = workload(10, 10).await;
    let many = workload(10, 10_000).await;
    assert_table_bounds(&few, "10 databases");
    assert_table_bounds(&many, "10,000 databases");
    for op in EQUAL.iter().chain(["refresh"].iter()) {
        assert_eq!(few[op], many[op], "{op}: 10 versus 10,000 databases");
    }
    // The orphan collection after the winning reseal visits this
    // database's two keys at most.
    assert!(
        n(&many["reseal"], "keys.listed_entries") <= 2,
        "{:?}",
        many["reseal"]
    );
}

/// The counting ports count what passes, and the 1,000-keeper cell's node
/// keeps only its buckets' keepers.
#[tokio::test(start_paused = true)]
async fn a_large_cells_node_holds_only_its_buckets() {
    let cell = Cell::new(1_000, 0).await;
    let read = node_hints(
        cell.hints.as_ref(),
        "cell",
        &cell.zones(),
        NodeId(1),
        NODE_BUCKETS,
        &mut BucketDepths::default(),
        NOW_MS,
    )
    .await
    .unwrap();
    let keepers: HashSet<KeeperId> = read.iter().map(|r| r.hint.keeper).collect();
    // At most 64 keepers per leaf, three leaves per zone, three zones.
    assert!(
        keepers.len() <= 3 * 3 * MAX_BUCKET_MEMBERS,
        "{} keepers held of 1,000",
        keepers.len()
    );
    assert!(keepers.len() >= 9);
}

/// A port that resolves each keeper's address through `discovery` before
/// calling it, as the TLS transport does: a keeper it cannot locate is
/// unreachable.
#[cfg(feature = "stream")]
struct DiscoveringPort {
    inner: Arc<dyn logkeeper::KeeperPort>,
    discovery: Arc<dyn logkeeper_net::Discovery>,
}

#[cfg(feature = "stream")]
impl logkeeper::KeeperPort for DiscoveringPort {
    fn key(&self) -> logkeeper_contract::KeyDigest {
        self.inner.key()
    }

    fn node(&self) -> NodeId {
        self.inner.node()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: logkeeper_proto::SegRequest,
    ) -> logkeeper_contract::BoxFuture<'_, Result<logkeeper_proto::SegReply, logkeeper::PortError>>
    {
        Box::pin(async move {
            logkeeper_net::Discovery::locate(self.discovery.as_ref(), keeper)
                .await
                .map_err(|_| logkeeper::PortError::Unreachable)?;
            self.inner.call(keeper, request).await
        })
    }
}

/// S6 member lookup (RTDB re-pin): node B never had some member of a
/// segment node A placed in its own leaves; it still fences and reads the
/// segment, resolving that member's hint in a bounded number of GETs, then
/// from its cache. Without the lookup it cannot.
#[cfg(feature = "stream")]
#[tokio::test(start_paused = true)]
async fn a_node_reaches_the_members_of_a_segment_another_node_placed() {
    use logkeeper::{HintDiscovery, MemberLookup};
    use logkeeper_contract::{Ending, Refusal};

    let mut a = Cell::new(1_000, 0).await;
    let read_a = node_hints(
        a.hints.as_ref(),
        "cell",
        &a.zones(),
        NodeId(1),
        NODE_BUCKETS,
        &mut BucketDepths::default(),
        NOW_MS,
    )
    .await
    .unwrap();
    a.log.set_keepers(keeper_set_ranked(&read_a, NOW_MS));
    let db = db(7);
    let cold = a
        .log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    let (head, writer) = a
        .log
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_parts();
    let writer = writer.expect("a hot seal");
    writer.send(Lsn(1), vec![rec(b"x")]).unwrap().await.unwrap();
    let segment = head.value.segment().expect("hot");
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let members: HashSet<KeeperId> = segment.genesis.members.iter().map(|m| m.keeper).collect();

    // Node B: the first node id whose own leaves miss a member.
    let (b, read_b) = {
        let mut found = None;
        for n in 2..200u128 {
            let read = node_hints(
                a.hints.as_ref(),
                "cell",
                &a.zones(),
                NodeId(n),
                NODE_BUCKETS,
                &mut BucketDepths::default(),
                NOW_MS,
            )
            .await
            .unwrap();
            let known: HashSet<KeeperId> = read.iter().map(|r| r.hint.keeper).collect();
            if !members.is_subset(&known) {
                found = Some((n, read));
                break;
            }
        }
        found.expect("some node's leaves miss a member")
    };
    let zones: Vec<Zone> = a
        .memory
        .members()
        .into_iter()
        .map(|m| m.zone)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let (memory, hints, registers, keys) = (
        a.memory.clone(),
        a.hints.clone(),
        a.registers.clone(),
        a.keys.clone(),
    );
    let seed = || {
        read_b
            .iter()
            .flat_map(|ranked| {
                ranked
                    .hint
                    .addresses
                    .iter()
                    .map(move |address| (ranked.hint.keeper, address.clone()))
            })
    };
    let node_b = |discovery: Arc<dyn logkeeper_net::Discovery>| {
        let port = DiscoveringPort {
            inner: memory.port([2; 32], NodeId(b), cell_id(), pool()),
            discovery,
        };
        let mut config = LogConfig::new(Q);
        config.call_timeout = Duration::from_millis(200);
        config.retries = 1;
        Log::new(
            Arc::new(port),
            registers.clone(),
            keys.clone(),
            keeper_set_ranked(&read_b, NOW_MS),
            cell_id(),
            logkeeper_testkit::test_domain(),
            pool(),
            config,
            memory.identities(),
            Arc::new(NoRoots),
        )
        .unwrap()
    };

    // Without the lookup, B reaches at most the members it knows.
    let blind = node_b(Arc::new(logkeeper_net::StaticDiscovery::new(seed())));
    let known: HashSet<KeeperId> = read_b.iter().map(|r| r.hint.keeper).collect();
    if members.intersection(&known).count() < 2 {
        assert!(
            blind.read(&segment, Lsn(1), 16).await.is_err() || blind.fence(&segment).await.is_err()
        );
    }

    a.take();
    let b_log = node_b(Arc::new(HintDiscovery::new(
        seed(),
        MemberLookup::new(hints, cell_id(), zones.clone()),
    )));
    // Fence contacts every member and resolves their addresses.
    b_log.fence(&segment).await.expect("B fences A's segment");
    let lookup_gets = n(&a.take(), "hints.get");
    let unknown = members.difference(&known).count();
    assert!(
        lookup_gets > 0
            && lookup_gets <= unknown * zones.len() * logkeeper_law::MEMBER_LOOKUP_READS as usize,
        "{lookup_gets} GETs for {unknown} unknown members"
    );
    // A terminal head records the recovered end and makes the fenced segment
    // readable. Both operations reuse the addresses resolved by the fence.
    assert_eq!(b_log.read(&segment, Lsn(1), 16).await, Err(Refusal::Fenced));
    b_log
        .seal(
            &db,
            head.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(1),
                memo: Bytes::new(),
            }),
        )
        .await
        .expect("B records A's segment end");
    let page = b_log
        .read(&segment, Lsn(1), 16)
        .await
        .expect("B reads A's segment");
    assert_eq!(page.records, vec![(Lsn(1), rec(b"x"))]);
    assert_eq!(n(&a.take(), "hints.get"), 0, "cached until the hints' TTL");
}

/// Every leaf of `zone`'s trie, by a walk of its `Split` summaries from the
/// root (GETs only), with its member count.
async fn trie_leaves(store: &dyn Objects, zone: &Zone) -> Vec<(HintBucket, usize)> {
    let mut leaves = Vec::new();
    let mut pending = vec![HintBucket::ROOT];
    while let Some(bucket) = pending.pop() {
        let (bytes, _) = store
            .get(&hint_members_key("cell", zone, bucket))
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("S8: {} is always written", bucket.name()));
        match BucketSummary::decode(&bytes).expect("a summary") {
            BucketSummary::Leaf(members) => leaves.push((bucket, members.hints.len())),
            BucketSummary::Split { depth } => {
                assert_eq!(depth, bucket.depth());
                pending.extend([bucket.child(false).unwrap(), bucket.child(true).unwrap()]);
            }
        }
    }
    leaves
}

/// The hint layer of a cell of `keepers` simulated keepers over `ZONES`
/// zones (no keeper state machines: 100,000 of those would test memory,
/// not scale).
async fn hint_cell(keepers: u128) -> Arc<CountingRegisters> {
    let store = Arc::new(MemoryHints::new());
    for k in 1..=keepers {
        let hint = KeeperHint::of(
            KeeperId(k),
            Zone::new(format!("z{}", k % ZONES)).unwrap(),
            [hint_address(k)],
            HintState::Active,
            u64::MAX / 2,
            1_000,
        )
        .with_load(u64::try_from(k % 5).unwrap(), 100);
        store.join("cell", &hint, 0).await.unwrap();
    }
    CountingRegisters::new(store)
}

/// 10, 1,000 and 100,000 simulated keepers. Every
/// summary holds at most 64 members; a refresh only GETs (no listing); once
/// the node's depths are cached, a refresh is exactly `NODE_BUCKETS` GETs per
/// zone, equal across the three sizes; placement still scores at most two
/// per zone.
#[tokio::test]
async fn hint_refresh_is_constant_from_ten_to_a_hundred_thousand_keepers() {
    let zones: Vec<Zone> = (0..ZONES)
        .map(|z| Zone::new(format!("z{z}")).unwrap())
        .collect();
    let mut steady = Vec::new();
    for keepers in [10u128, 1_000, 100_000] {
        let hints = hint_cell(keepers).await;
        for zone in &zones {
            let leaves = trie_leaves(hints.as_ref(), zone).await;
            assert!(!leaves.is_empty());
            assert!(
                leaves
                    .iter()
                    .all(|(_, members)| *members <= MAX_BUCKET_MEMBERS),
                "{keepers} keepers: a summary past 64 in {zone}"
            );
            let total: usize = leaves.iter().map(|(_, members)| members).sum();
            assert_eq!(
                total as u128,
                (1..=keepers)
                    .filter(|k| format!("z{}", k % ZONES) == zone.as_str())
                    .count() as u128
            );
        }
        hints.counts.take();
        let mut depths = BucketDepths::default();
        let first = node_hints(
            hints.as_ref(),
            "cell",
            &zones,
            NodeId(1),
            NODE_BUCKETS,
            &mut depths,
            NOW_MS,
        )
        .await
        .unwrap();
        let cold = hints.counts.take();
        assert!(
            cold.keys().all(|kind| *kind == "get"),
            "{keepers}: {cold:?}"
        );
        let again = node_hints(
            hints.as_ref(),
            "cell",
            &zones,
            NodeId(1),
            NODE_BUCKETS,
            &mut depths,
            NOW_MS,
        )
        .await
        .unwrap();
        assert_eq!(again, first);
        let warm = hints.counts.take();
        assert!(
            warm.keys().all(|kind| *kind == "get"),
            "{keepers}: zero listings {warm:?}"
        );
        assert_eq!(
            warm.get("get").copied().unwrap_or(0),
            NODE_BUCKETS * zones.len(),
            "{keepers} keepers"
        );
        steady.push(warm);
        let set = keeper_set_ranked(&first, NOW_MS);
        for nonce in 0..16u128 {
            let (chosen, scored) = set.choose_scored(nonce, &HashSet::new());
            assert_eq!(chosen.expect("three zones").len(), 3);
            assert!(scored <= 2 * zones.len());
        }
    }
    assert!(steady.windows(2).all(|w| w[0] == w[1]), "{steady:?}");
}

/// A hint store that, after `after` GETs, lets more keepers join first:
/// enough to split leaves while a node's refresh is under way.
struct SplitMidRefresh {
    inner: Arc<MemoryHints>,
    gets: std::sync::atomic::AtomicUsize,
    after: usize,
    joining: parking_lot::Mutex<Vec<KeeperHint>>,
}

impl Objects for SplitMidRefresh {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> logkeeper_contract::BoxFuture<
        'a,
        Result<Option<(Bytes, logkeeper::Tag)>, logkeeper::RegisterError>,
    > {
        Box::pin(async move {
            if self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.after {
                let joining = std::mem::take(&mut *self.joining.lock());
                for hint in &joining {
                    self.inner.join("cell", hint, 0).await?;
                }
            }
            self.inner.get(key).await
        })
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: logkeeper::Condition,
    ) -> logkeeper_contract::BoxFuture<'a, Result<logkeeper::Tag, logkeeper::RegisterError>> {
        self.inner.put_if(key, bytes, condition)
    }
}

/// A split that lands in the middle of a refresh is
/// followed. The node read zone `z0`'s root leaf; before it reads `z1` and
/// `z2`, keepers join and split their roots; the node finds `Split` at its
/// cached root, descends, and reads members of the right zone only, each
/// leaf within 64.
#[tokio::test]
async fn a_split_seen_mid_refresh_is_followed() {
    let zones: Vec<Zone> = (0..ZONES)
        .map(|z| Zone::new(format!("z{z}")).unwrap())
        .collect();
    let hint = |k: u128| {
        KeeperHint::of(
            KeeperId(k),
            Zone::new(format!("z{}", k % ZONES)).unwrap(),
            [hint_address(k)],
            HintState::Active,
            u64::MAX / 2,
            1_000,
        )
    };
    let inner = Arc::new(MemoryHints::new());
    // 50 keepers per zone: each zone is one root leaf.
    for k in 1..=150u128 {
        inner.join("cell", &hint(k), 0).await.unwrap();
    }
    let mut depths = BucketDepths::default();
    let before = node_hints(
        inner.as_ref(),
        "cell",
        &zones,
        NodeId(1),
        NODE_BUCKETS,
        &mut depths,
        NOW_MS,
    )
    .await
    .unwrap();
    assert_eq!(before.len(), 150, "three root leaves of 50");
    // 40 more per zone join just before the node's second GET: zone z0's
    // first point has read its old root leaf, the rest find `Split`.
    let store = SplitMidRefresh {
        inner: inner.clone(),
        gets: Default::default(),
        after: 2,
        joining: parking_lot::Mutex::new((151..=270u128).map(hint).collect()),
    };
    let during = node_hints(
        &store,
        "cell",
        &zones,
        NodeId(1),
        NODE_BUCKETS,
        &mut depths,
        NOW_MS,
    )
    .await
    .unwrap();
    for ranked in &during {
        assert_eq!(
            ranked.hint.zone.as_str(),
            format!("z{}", ranked.hint.keeper.0 % ZONES)
        );
    }
    for zone in &zones[1..] {
        let got: Vec<&KeeperHint> = during
            .iter()
            .map(|r| &r.hint)
            .filter(|h| &h.zone == zone)
            .collect();
        assert!(!got.is_empty(), "{zone}: the split was followed");
        let leaves = trie_leaves(inner.as_ref(), zone).await;
        assert!(leaves.len() >= 2, "{zone} split");
        assert!(
            leaves
                .iter()
                .all(|(_, members)| *members <= MAX_BUCKET_MEMBERS)
        );
        assert!(got.len() <= NODE_BUCKETS * MAX_BUCKET_MEMBERS);
    }
    // The next refresh starts at the new depths: one GET per target.
    let after = node_hints(
        &store,
        "cell",
        &zones,
        NodeId(1),
        NODE_BUCKETS,
        &mut depths,
        NOW_MS,
    )
    .await
    .unwrap();
    assert!(!after.is_empty());
    let gets_before = store.gets.load(std::sync::atomic::Ordering::SeqCst);
    let _ = node_hints(
        &store,
        "cell",
        &zones,
        NodeId(1),
        NODE_BUCKETS,
        &mut depths,
        NOW_MS,
    )
    .await
    .unwrap();
    assert_eq!(
        store.gets.load(std::sync::atomic::Ordering::SeqCst) - gets_before,
        NODE_BUCKETS * zones.len()
    );
}

/// RTDB's shape: one `KeeperDirectory` per cell, built with its public
/// constructor over the caller's own `Objects` store and a `HintDiscovery` with
/// no seed, shared by two pool logs. Each refresh places that log's new
/// segments on eligible keepers and teaches the shared discovery their
/// addresses (`HintDiscovery::learn`), so both logs reach the members they
/// placed through `Discovery::locate` alone.
#[cfg(feature = "stream")]
#[tokio::test(start_paused = true)]
async fn a_directory_built_with_its_constructor_refreshes_and_places() {
    use logkeeper::KeeperDirectory;
    use std::num::NonZeroUsize;

    let a = Cell::new(1_000, 0).await;
    let zones = a.zones();
    let hints: Arc<dyn logkeeper::Objects> = a.hints.clone();
    let directory = KeeperDirectory::new(
        hints,
        cell_id(),
        zones.clone(),
        NonZeroUsize::new(1).unwrap(),
        [],
    )
    .unwrap();
    let discovery = directory.discovery().clone();

    let pool_log = |node: u128, pool: PoolId| {
        let port = DiscoveringPort {
            inner: a
                .memory
                .port([2; 32], NodeId(node), cell_id(), pool.clone()),
            discovery: discovery.clone(),
        };
        let mut config = LogConfig::new(Q);
        config.call_timeout = Duration::from_millis(200);
        config.retries = 1;
        Log::new(
            Arc::new(port),
            a.registers.clone(),
            a.keys.clone(),
            KeeperSet::new(Vec::new()),
            cell_id(),
            logkeeper_testkit::test_domain(),
            pool,
            config,
            a.memory.identities(),
            Arc::new(NoRoots),
        )
        .unwrap()
    };
    let pools = [pool(), PoolId::new("pool2").unwrap()];
    for (i, pool) in pools.into_iter().enumerate() {
        let n = u128::try_from(i).unwrap();
        let log = pool_log(11 + n, pool.clone());
        let eligible = directory
            .refresh(&log)
            .await
            .expect("the directory refreshes");
        assert!(eligible >= QUORUM, "log {i}: {eligible} eligible keepers");
        a.hints.counts.take();
        assert_eq!(directory.refresh(&log).await.unwrap(), eligible);
        assert_eq!(a.hints.counts.get("get"), zones.len());

        let db = DbRef {
            cell: cell_id(),
            pool,
            db: DbId(100 + n),
        };
        let cold = log
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
        let (head, writer) = log
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .expect("placed on the refreshed keepers")
            .into_parts();
        let writer = writer.expect("a hot seal");
        writer.send(Lsn(1), vec![rec(b"x")]).unwrap().await.unwrap();
        let segment = head.value.segment().expect("hot");
        for member in &segment.genesis.members {
            logkeeper_net::Discovery::locate(discovery.as_ref(), member.keeper)
                .await
                .expect("a placed member resolves through the learned addresses");
        }
    }
}
