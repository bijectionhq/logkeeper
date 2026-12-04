//! SCALE-v1 S5 (`docs/endgame/SCALE-v1.md`): every operation's cost is
//! constant in the size of the cell. One workload runs on a cell of 10 and of
//! 1,000 keepers, and on a cell holding 10 and 10,000 other databases' keys,
//! through counting ports (testkit `CountingPort`, `CountingHints`,
//! `CountingRegisters`, `CountingSegmentKeys`); each row of the S5 table is
//! asserted equal across sizes, or within its stated bound:
//!
//! | Operation | Bound |
//! |---|---|
//! | append | 3 members |
//! | seal (Hot) | genesis to 3 + fence 3 + head CAS + K_S create |
//! | fence | 3 members |
//! | witness | ≤ 2 × (QUORUM + 1); `bounded_time` ≤ 1 round per WITNESS_REUSE |
//! | placement (choose) | ≤ 2 × zones scored |
//! | hint refresh (per node) | ≤ (NODE_BUCKETS + 2) × zones GETs, 1 zone listing |
//! | orphan GC (per winning seal) | that db's K_S prefix only |
//!
//! Hint buckets: `B` is a cell constant fixed at creation. The 1,000-keeper
//! cell uses the default `HINT_BUCKETS` (64, about five keepers per bucket
//! per zone); the 10-keeper cell is created with `B = 1` (a cell of three or
//! four keepers per zone would leave most of 64 buckets empty). Both are read
//! with the same `NODE_BUCKETS`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use logkeeper::{
    BucketDepths, HintStore, KeeperSet, Log, LogConfig, MemoryHints, MemoryRegisters,
    NODE_BUCKETS, keeper_set_ranked, node_hints,
};
use logkeeper_contract::{
    CellId, DbId, DbRef, Key32, KeeperId, Lsn, Next, NoRoots, NodeId, PoolId, QUORUM, Record,
    Scope, SegmentId, Writer,
};
use logkeeper_proto::{HintState, KeeperHint};
use logkeeper_testkit::{
    CountingHints, CountingPort, CountingRegisters, CountingSegmentKeys, MemoryKeepers,
    MemorySegmentKeys,
};

const Q: Duration = Duration::from_millis(1000);
const ZONES: u128 = 3;
/// The hints' clock: they expire far later.
const NOW_MS: u64 = 1;

fn cell_id() -> CellId {
    CellId::new("cell").unwrap()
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
    Record::plain(Bytes::from_static(bytes))
}

/// One cell and one node over counting ports.
struct Cell {
    memory: MemoryKeepers,
    port: Arc<CountingPort>,
    hints: Arc<CountingHints>,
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
                format!("{:032x}", member.keeper.0),
                HintState::Active,
                u64::MAX / 2,
                1_000,
            )
            .with_load(u64::try_from(member.keeper.0 % 5).unwrap(), 100);
            store.publish_at("cell", &hint, 0).await.unwrap();
        }
        let memory_keys = Arc::new(MemorySegmentKeys::new());
        // Other databases' keys: one leftover each, never this node's.
        for n in 0..other_dbs {
            memory_keys
                .plant(
                    &db(1_000_000 + n),
                    SegmentId((0xbeef_u128 << 64) | n),
                    None,
                    &Key32::random().unwrap(),
                )
                .unwrap();
        }
        let port = CountingPort::new(memory.port([1; 32], NodeId(1), cell_id(), pool()));
        let hints = CountingHints::new(store);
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
    fn zones(&self) -> Vec<String> {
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
        cell.log.config().node_buckets,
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
        assert_eq!(chosen.iter().map(|m| m.zone.as_str()).collect::<HashSet<_>>().len(), 3);
        let max = placement.entry("scored".into()).or_default();
        *max = (*max).max(scored);
    }
    costs.insert("placement", placement);

    // Create, then wake (seal a cold head Hot): genesis, K_S, head CAS.
    let db = db(42);
    let cold = cell.log.create(&db, Bytes::from_static(b"r")).await.unwrap();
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
        writer.append(Lsn(at), vec![rec(b"x")]).await.unwrap();
        cell.settle().await;
        let cost = cell.take();
        let entry = append.entry("keeper.append".into()).or_default();
        *entry = (*entry).max(n(&cost, "keeper.append"));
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
    assert_eq!(n(refresh, "hints.children") + n(refresh, "hints.get_prefix"), 0, "{label}: no listing");
    assert!(
        n(refresh, "hints.get") <= (NODE_BUCKETS + 2) * zones,
        "{label}: refresh GETs {refresh:?}"
    );
    let scored = n(&costs["placement"], "scored");
    assert!(scored >= zones && scored <= 2 * zones, "{label}: scored {scored}");
    assert_eq!(n(&costs["append"], "keeper.append"), 3, "{label}: append to 3 members");
    let seal = &costs["seal_cold"];
    assert_eq!(n(seal, "keeper.genesis"), 3, "{label}: {seal:?}");
    assert_eq!(n(seal, "keys.create"), 1, "{label}: {seal:?}");
    assert_eq!(n(seal, "register.put"), 1, "{label}: one head CAS {seal:?}");
    let reseal = &costs["reseal"];
    assert!((2..=3).contains(&n(reseal, "keeper.fence")), "{label}: {reseal:?}");
    assert_eq!(n(reseal, "keeper.genesis"), 3, "{label}: {reseal:?}");
    assert_eq!(n(reseal, "keys.create"), 1, "{label}: {reseal:?}");
    assert_eq!(n(reseal, "register.put"), 1, "{label}: {reseal:?}");
    assert!(n(reseal, "keys.list") <= 1, "{label}: one listing of the db's prefix {reseal:?}");
    assert!((2..=3).contains(&n(&costs["fence"], "keeper.fence")), "{label}: {:?}", costs["fence"]);
    let witness = n(&costs["witness"], "keeper.witness");
    assert_eq!(witness, QUORUM + 1, "{label}: one keeper per zone, none failing");
    assert!(witness <= 2 * (QUORUM + 1));
    assert_eq!(n(&costs["bounded_time_reused"], "keeper.witness"), 0, "{label}: reused");
    assert_eq!(n(&costs["bounded_time_fresh"], "keeper.witness"), QUORUM + 1, "{label}");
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
    // A refresh reads a bounded number of buckets in both cells.
    let zones = usize::try_from(ZONES).unwrap();
    for costs in [&small, &large] {
        assert!(n(&costs["refresh"], "hints.get") <= (NODE_BUCKETS + 2) * zones);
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
    assert!(n(&many["reseal"], "keys.listed_entries") <= 2, "{:?}", many["reseal"]);
}

/// The counting ports count what passes, and the 1,000-keeper cell's node
/// keeps only its buckets' keepers.
#[tokio::test(start_paused = true)]
async fn a_large_cells_node_holds_only_its_buckets() {
    let cell = Cell::new(1_000, 0).await;
    let read = node_hints(cell.hints.as_ref(), "cell", &cell.zones(), NodeId(1), NODE_BUCKETS, &mut BucketDepths::default(), NOW_MS)
        .await
        .unwrap();
    let keepers: HashSet<KeeperId> = read.iter().map(|r| r.hint.keeper).collect();
    // About five keepers per bucket, three buckets per zone, three zones.
    assert!(keepers.len() < 120, "{} keepers held of 1,000", keepers.len());
    assert!(keepers.len() >= 9);
}

/// A port that resolves each keeper's address through `discovery` before
/// calling it, as the TLS transport does: a keeper it cannot locate is
/// unreachable.
#[cfg(feature = "stream")]
struct DiscoveringPort {
    inner: Arc<dyn logkeeper::KeeperPort>,
    discovery: Arc<logkeeper::HintDiscovery>,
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
    ) -> logkeeper_contract::BoxFuture<'_, Result<logkeeper_proto::SegReply, logkeeper::PortError>> {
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

    let mut a = Cell::new(1_000, 0).await;
    let read_a = node_hints(a.hints.as_ref(), "cell", &a.zones(), NodeId(1), NODE_BUCKETS, &mut BucketDepths::default(), NOW_MS)
        .await
        .unwrap();
    a.log.set_keepers(keeper_set_ranked(&read_a, NOW_MS));
    let db = db(7);
    let cold = a.log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (head, writer) = a
        .log
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_parts();
    let writer = writer.expect("a hot seal");
    writer.append(Lsn(1), vec![rec(b"x")]).await.unwrap();
    let segment = head.value.segment().expect("hot");
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let members: HashSet<KeeperId> = segment.genesis.members.iter().map(|m| m.keeper).collect();

    // Node B: the first node id whose own leaves miss a member.
    let (b, read_b) = {
        let mut found = None;
        for n in 2..200u128 {
            let read = node_hints(a.hints.as_ref(), "cell", &a.zones(), NodeId(n), NODE_BUCKETS, &mut BucketDepths::default(), NOW_MS)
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
    let zones: Vec<String> = a
        .memory
        .members()
        .into_iter()
        .map(|m| m.zone)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let (memory, hints, registers, keys) =
        (a.memory.clone(), a.hints.clone(), a.registers.clone(), a.keys.clone());
    let node_b = |lookup: bool| {
        let mut discovery = HintDiscovery::new(read_b.iter().map(|r| (r.hint.keeper, r.hint.address.clone())));
        if lookup {
            discovery = discovery.with_lookup(Arc::new(MemberLookup::new(hints.clone(), "cell")));
        }
        discovery.set_zones(zones.clone());
        let port = DiscoveringPort {
            inner: memory.port([2; 32], NodeId(b), cell_id(), pool()),
            discovery: Arc::new(discovery),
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
            pool(),
            config,
            memory.identities(),
            Arc::new(NoRoots),
        )
        .unwrap()
    };

    // Without the lookup, B reaches at most the members it knows.
    let blind = node_b(false);
    let known: HashSet<KeeperId> = read_b.iter().map(|r| r.hint.keeper).collect();
    if members.intersection(&known).count() < 2 {
        assert!(blind.read(&segment, Lsn(1), 16).await.is_err() || blind.fence(&segment).await.is_err());
    }

    a.take();
    let b_log = node_b(true);
    b_log.read(&segment, Lsn(1), 16).await.expect("B reads A's segment");
    let lookup_gets = n(&a.take(), "hints.get");
    let unknown = members.difference(&known).count();
    assert!(
        lookup_gets <= unknown * zones.len() * logkeeper_law::MEMBER_LOOKUP_READS as usize,
        "{lookup_gets} GETs for {unknown} unknown members"
    );
    b_log.fence(&segment).await.expect("B fences A's segment");
    assert_eq!(n(&a.take(), "hints.get"), 0, "cached until the hints' TTL");
}
