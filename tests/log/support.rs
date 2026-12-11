use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use logkeeper::{KeeperPort, KeeperSet, Log, LogConfig};
use logkeeper_contract::{
    Birth, CellId, DbId, DbRef, FetchedRoot, Head, KeeperId, Lsn, Next, NodeId, PoolId, Record,
    RootBasis, RootFetch, Sealed, SegmentRef, Versioned, Writer, root_digest,
};
use logkeeper_proto::{SegReply, SegRequest};
use logkeeper_testkit::FaultRegisters;
use logkeeper_testkit::conformance::LogHarness;
use logkeeper_testkit::{MemoryKeepers, MemorySegmentKeys};
use parking_lot::Mutex;

pub(super) const Q: Duration = Duration::from_millis(1000);

#[derive(Default)]
pub(super) struct TestRoots(Mutex<HashMap<(DbRef, [u8; 32]), FetchedRoot>>);

impl TestRoots {
    pub(super) fn put(
        &self,
        bytes: Bytes,
        db: DbRef,
        through: Lsn,
        chain: [u8; 32],
        basis: RootBasis,
    ) {
        self.0.lock().insert(
            (db.clone(), root_digest(&bytes)),
            FetchedRoot {
                bytes,
                db,
                through,
                chain,
                basis,
            },
        );
    }

    /// Forgets every root: each later fetch fails definitely.
    pub(super) fn forget_all(&self) {
        self.0.lock().clear();
    }
}

impl RootFetch for TestRoots {
    fn fetch_root(&self, parent: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        self.0.lock().get(&(parent.clone(), *digest)).cloned()
    }
}

pub(super) struct World {
    pub(super) keepers: MemoryKeepers,
    pub(super) registers: Arc<FaultRegisters>,
    pub(super) segment_keys: Arc<MemorySegmentKeys>,
    pub(super) roots: Arc<TestRoots>,
    pub(super) config: LogConfig,
}

pub(super) fn cell() -> CellId {
    CellId::new("cell").unwrap()
}

pub(super) fn pool() -> PoolId {
    PoolId::new("pool").unwrap()
}

pub(super) fn key(n: u8) -> [u8; 32] {
    [n; 32]
}

impl World {
    pub(super) fn new(quiet: Duration) -> Self {
        let keepers = MemoryKeepers::new(6, 3, u64::try_from(quiet.as_millis()).unwrap())
            .in_cell(cell())
            .unwrap();
        let mut config = LogConfig::new(quiet);
        config.call_timeout = Duration::from_millis(200);
        config.retries = 1;
        config.fresh_deadline = Duration::from_secs(3);
        Self {
            keepers,
            registers: Arc::new(FaultRegisters::default()),
            segment_keys: Arc::new(MemorySegmentKeys::new()),
            roots: Arc::new(TestRoots::default()),
            config,
        }
    }

    /// `n` keepers over `zones` zones.
    pub(super) fn with_keepers(quiet: Duration, n: u128, zones: u128) -> Self {
        let mut world = Self::new(quiet);
        world.keepers = MemoryKeepers::new(n, zones, u64::try_from(quiet.as_millis()).unwrap())
            .in_cell(cell())
            .unwrap();
        world
    }

    pub(super) fn with_expiry(quiet: Duration, expiry: Duration) -> Self {
        let mut world = Self::new(quiet);
        world.keepers = MemoryKeepers::new(6, 3, u64::try_from(quiet.as_millis()).unwrap())
            .with_expiry(u64::try_from(expiry.as_millis()).unwrap())
            .unwrap()
            .in_cell(cell())
            .unwrap();
        world
    }

    /// Node `n`'s log in `pool`, over `roots` (fixed for its life).
    pub(super) fn log_with(&self, n: u8, pool: PoolId, roots: Arc<dyn RootFetch>) -> Log {
        Log::new(
            self.keepers
                .port(key(n), NodeId(u128::from(n)), cell(), pool.clone()),
            self.registers.clone(),
            self.segment_keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            logkeeper_testkit::test_domain(),
            pool,
            self.config.clone(),
            self.keepers.identities(),
            roots,
        )
        .unwrap()
    }

    /// Node `n`'s log in `pool`, its certificate naming storage domain
    /// `domain` (R88: another domain than the test domain is out of scope).
    pub(super) fn log_in_domain(&self, n: u8, pool: PoolId, domain: logkeeper_contract::DomainId) -> Log {
        Log::new(
            self.keepers.port_in(
                key(n),
                NodeId(u128::from(n)),
                cell(),
                Some(domain.clone()),
                pool.clone(),
            ),
            self.registers.clone(),
            self.segment_keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            domain,
            pool,
            self.config.clone(),
            self.keepers.identities(),
            self.roots.clone(),
        )
        .unwrap()
    }

    pub(super) fn log_in(&self, n: u8, pool: PoolId) -> Log {
        self.log_with(n, pool, self.roots.clone())
    }

    pub(super) fn log(&self, n: u8) -> Log {
        self.log_in(n, pool())
    }

    pub(super) fn db(&self, n: u128) -> DbRef {
        DbRef {
            cell: cell(),
            pool: pool(),
            db: DbId(n),
        }
    }
}

impl LogHarness for World {
    type Log = Log;
    fn node_with(&self, n: u8, roots: Arc<dyn RootFetch>) -> Log {
        self.log_with(n, pool(), roots)
    }
    fn node_in(&self, n: u8, pool: PoolId) -> Log {
        self.log_in(n, pool)
    }
    fn outsider(&self) -> Log {
        self.log_in(0xee, PoolId::new("elsewhere").unwrap())
    }
    fn stranger(&self) -> Log {
        self.log_in_domain(
            0xef,
            PoolId::new("strangers").unwrap(),
            logkeeper_contract::DomainId::new("other-domain").unwrap(),
        )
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
    fn verifier(&self) -> Arc<dyn logkeeper_contract::IdentityVerifier> {
        self.keepers.identities()
    }
}

pub(super) fn rec(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes), [0; 32])
}

pub(super) fn hot(head: &Versioned<Head>) -> SegmentRef {
    match &head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
        other => panic!("expected hot, got {other:?}"),
    }
}

/// The head and the only writer a `seal(Next::Hot)` installed.
pub(super) fn hot_parts(sealed: Sealed) -> (Versioned<Head>, Box<dyn Writer>) {
    match sealed.into_parts() {
        (head, Some(writer)) => (head, writer),
        (head, None) => panic!("expected a hot seal, got {head:?}"),
    }
}

/// Creates `db` and wakes it on `log`: the hot head and its only writer.
/// Keep the writer bound for as long as the segment must beacon.
pub(super) async fn wake(log: &Log, db: &DbRef, _n: u8) -> (Versioned<Head>, Box<dyn Writer>) {
    let cold = log
        .birth(db, Birth::empty(db.db, Bytes::from_static(b"root")))
        .await
        .unwrap();
    hot_parts(
        log.seal(db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    )
}

/// The head a seal installed, its writer (if any) dropped.
pub(super) fn sealed_head(result: logkeeper_contract::WriteResult<Sealed>) -> Versioned<Head> {
    result.unwrap().into_head()
}

pub(super) fn members(segment: &SegmentRef) -> Vec<KeeperId> {
    segment.genesis.members.iter().map(|m| m.keeper).collect()
}

/// A port that answers `Append` to the keepers in `expire` with
/// `Refused(Expired)`, and to the keepers in `fence` with `Refused(Fenced)`,
/// without delivering it: those keepers never hold the batch. With `full`
/// set, it answers every `Genesis` with `Refused(Full)` without delivering
/// it. Everything else goes through.
pub(super) struct ExpiringPort {
    inner: Arc<dyn KeeperPort>,
    pub(super) expire: Mutex<std::collections::HashSet<KeeperId>>,
    pub(super) fence: Mutex<std::collections::HashSet<KeeperId>>,
    pub(super) missing: Mutex<std::collections::HashSet<KeeperId>>,
    pub(super) full: std::sync::atomic::AtomicBool,
    pub(super) corrupt_commit: std::sync::atomic::AtomicBool,
}

impl KeeperPort for ExpiringPort {
    fn key(&self) -> logkeeper_contract::KeyDigest {
        self.inner.key()
    }

    fn node(&self) -> NodeId {
        self.inner.node()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: SegRequest,
    ) -> logkeeper_contract::BoxFuture<'_, Result<SegReply, logkeeper::PortError>> {
        if matches!(request, SegRequest::Append { .. }) && self.expire.lock().contains(&keeper) {
            return Box::pin(async { Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Expired)) });
        }
        if matches!(request, SegRequest::Append { .. }) && self.fence.lock().contains(&keeper) {
            return Box::pin(async { Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Fenced)) });
        }
        if matches!(request, SegRequest::Append { .. }) && self.missing.lock().contains(&keeper) {
            return Box::pin(async {
                Ok(SegReply::Refused(logkeeper_proto::SegRefusal::NotFound))
            });
        }
        if matches!(request, SegRequest::Genesis { .. })
            && self.full.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Box::pin(async { Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Full)) });
        }
        if self
            .corrupt_commit
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Box::pin(async move {
                let mut reply = self.inner.call(keeper, request).await?;
                match &mut reply {
                    SegReply::Records { records, .. } => {
                        if let Some((_, record)) = records.first_mut() {
                            record.plain_commit[0] ^= 1;
                        }
                    }
                    SegReply::PlainBatch(batch) => batch.commits[0][0] ^= 1,
                    _ => {}
                }
                Ok(reply)
            });
        }
        self.inner.call(keeper, request)
    }
}

impl World {
    pub(super) fn expiring_log(&self, n: u8) -> (Log, Arc<ExpiringPort>) {
        let port = Arc::new(ExpiringPort {
            inner: self
                .keepers
                .port(key(n), NodeId(u128::from(n)), cell(), pool()),
            expire: Mutex::new(Default::default()),
            fence: Mutex::new(Default::default()),
            missing: Mutex::new(Default::default()),
            full: std::sync::atomic::AtomicBool::new(false),
            corrupt_commit: std::sync::atomic::AtomicBool::new(false),
        });
        let log = Log::new(
            port.clone(),
            self.registers.clone(),
            self.segment_keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            logkeeper_testkit::test_domain(),
            pool(),
            self.config.clone(),
            self.keepers.identities(),
            self.roots.clone(),
        )
        .unwrap();
        (log, port)
    }
}

impl World {
    /// Node `n`'s log with its heads in `registers`.
    pub(super) fn log_over(&self, n: u8, registers: Arc<dyn logkeeper::Objects>) -> Log {
        Log::new(
            self.keepers
                .port(key(n), NodeId(u128::from(n)), cell(), pool()),
            registers,
            self.segment_keys.clone(),
            KeeperSet::new(self.keepers.members()),
            cell(),
            logkeeper_testkit::test_domain(),
            pool(),
            self.config.clone(),
            self.keepers.identities(),
            self.roots.clone(),
        )
        .unwrap()
    }

    /// Asserts that no member of `segment` accepted a position above `end`:
    /// nothing a refused append carried reached any keeper.
    pub(super) fn assert_none_above(&self, segment: &SegmentRef, end: Lsn) {
        for keeper in members(segment) {
            let accepted = self.keepers.state(keeper, segment.id).unwrap().accepted;
            assert!(
                accepted <= end,
                "{keeper:?} accepted {accepted:?} > {end:?}"
            );
        }
    }
}
