//! The Log's [`KeeperPort`] over the keeper transport (mTLS, `kwire`): each
//! [`SegRequest`] goes through `logkeeper_net::call`, which sends it
//! as a `wire` body. The keeper derives the caller from
//! the peer certificate.
//!
//! Only the adapter stays here: it implements the Log's own port and maps
//! `TransportError` to `PortError`. The wire glue is `logkeeper-net`'s.

use std::sync::Arc;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::{KeeperId, KeyDigest, NodeId};

use logkeeper_net::{Transport, TransportError};
use logkeeper_proto::{SegReply, SegRequest};

use crate::{KeeperPort, PortError};

pub struct TransportPort {
    transport: Arc<dyn Transport>,
}

impl TransportPort {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self { transport }
    }
}

impl KeeperPort for TransportPort {
    fn key(&self) -> KeyDigest {
        self.transport.identity_id()
    }

    fn node(&self) -> NodeId {
        NodeId(self.transport.node_id().0)
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: SegRequest,
    ) -> BoxFuture<'_, Result<SegReply, PortError>> {
        Box::pin(async move {
            logkeeper_net::call(self.transport.as_ref(), keeper, &request)
                .await
                .map_err(|error| match error {
                    TransportError::TimedOut => PortError::TimedOut,
                    // A reply that does not decode is a `Protocol` error; a
                    // keeper with no IPv6 member address (R128) is never
                    // dialed.
                    TransportError::Unreachable { .. }
                    | TransportError::Protocol(_)
                    | TransportError::NotMember(_) => PortError::Unreachable,
                })
        })
    }
}

#[cfg(all(test, feature = "stream"))]
mod tests {
    //! The Log over real segment stores (files) and the kwire segment
    //! bodies, through `logkeeper_net::answer_segment`; only TLS is
    //! skipped.

    use std::collections::HashMap;
    use std::path::Path;
    use std::time::Duration;

    use bytes::Bytes;
    use logkeeper_contract::{
        Birth, CellId, DbId, DbRef, Head, Lsn, Member, Next, PoolId, Record, Zone,
    };
    use logkeeper_contract::{Caller, Scope};
    use logkeeper_contract::{ColdImage, Cut};
    use logkeeper_testkit::MemorySegmentKeys;
    use parking_lot::Mutex;

    use logkeeper_net::SegmentService;

    use super::*;
    use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings};

    use crate::log::{KeeperSet, Log, LogConfig};
    use crate::register::MemoryRegisters;

    const QUIET_MS: u64 = 1_000;

    /// A keeper's store as the connection's service, as `logkeeper-server`'s
    /// `KeeperService` serves it (this crate never links the server).
    struct Served(Arc<SegmentStore>);

    impl SegmentService for Served {
        fn step(&self, caller: &Caller, request: SegRequest) -> std::io::Result<SegReply> {
            self.0.step(caller, request)
        }

        fn hold(
            &self,
            caller: &Caller,
            request: SegRequest,
        ) -> std::io::Result<logkeeper_net::Hold> {
            Ok(match self.0.hold(caller, request)? {
                logkeeper_keeper::Held::Answer(reply) => logkeeper_net::Hold::Answer(reply),
                logkeeper_keeper::Held::Wait(wake) => logkeeper_net::Hold::Wait(Box::pin(wake)),
            })
        }
    }

    struct Loopback {
        caller: Caller,
        stores: Arc<Mutex<HashMap<KeeperId, Arc<SegmentStore>>>>,
    }

    impl Transport for Loopback {
        fn identity_id(&self) -> logkeeper_contract::IdentityId {
            self.caller.key
        }
        fn node_id(&self) -> logkeeper_contract::NodeId {
            self.caller.node
        }
        fn call(
            &self,
            keeper: KeeperId,
            body: Bytes,
        ) -> BoxFuture<'_, Result<Bytes, TransportError>> {
            Box::pin(async move {
                let store = self
                    .stores
                    .lock()
                    .get(&keeper)
                    .cloned()
                    .ok_or(TransportError::Unreachable { attempted: Vec::new() })?;
                let store: Arc<dyn SegmentService> = Arc::new(Served(store));
                logkeeper_net::answer_segment(Some(store), &self.caller, body).await
            })
        }
    }

    /// The keepers' identities, trusted by the log's verifier.
    fn identities() -> Arc<logkeeper_testkit::TestIdentities> {
        static IDS: std::sync::OnceLock<Arc<logkeeper_testkit::TestIdentities>> =
            std::sync::OnceLock::new();
        Arc::clone(IDS.get_or_init(Default::default))
    }

    fn members() -> Vec<Member> {
        (1..=3)
            .map(|k| Member {
                keeper: KeeperId(k),
                zone: Zone::new(format!("z{k}")).unwrap(),
            })
            .collect()
    }

    fn open(dir: &Path) -> Arc<Mutex<HashMap<KeeperId, Arc<SegmentStore>>>> {
        let mut stores = HashMap::new();
        for m in members() {
            let identity = KeeperIdentity::signed(
                m.zone,
                CellId::new("cell"),
                Arc::new(identities().issue(m.keeper)),
                identities(),
            );
            let mut settings = StoreSettings::new(identity, QUIET_MS);
            settings.capacity = 64;
            let store = SegmentStore::open(&dir.join(format!("{}", m.keeper.0)), settings).unwrap();
            stores.insert(m.keeper, Arc::new(store));
        }
        Arc::new(Mutex::new(stores))
    }

    fn log(
        stores: Arc<Mutex<HashMap<KeeperId, Arc<SegmentStore>>>>,
        registers: Arc<MemoryRegisters>,
        keys: Arc<MemorySegmentKeys>,
    ) -> Log {
        let cell = CellId::new("cell").unwrap();
        let domain = logkeeper_contract::DomainId::new("domain").unwrap();
        let pool = PoolId::new("pool").unwrap();
        let caller = Caller {
            key: [1; 32],
            node: logkeeper_contract::NodeId(1),
            scope: Scope {
                cell: cell.clone(),
                pool: pool.clone(),
            },
            domain: Some(domain.clone()),
        };
        let port = Arc::new(TransportPort::new(Arc::new(Loopback { caller, stores })));
        let mut config = LogConfig::new(Duration::from_millis(QUIET_MS));
        config.call_timeout = Duration::from_millis(500);
        Log::new(
            port,
            registers,
            keys,
            KeeperSet::new(members()),
            cell,
            domain,
            pool,
            config,
            identities(),
            Arc::new(logkeeper_contract::NoRoots),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn the_log_runs_over_segment_stores_and_survives_their_restart() {
        let dir = tempfile::tempdir().unwrap();
        let registers = Arc::new(MemoryRegisters::new());
        let db = DbRef {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
            db: DbId(1),
        };
        let keys = Arc::new(MemorySegmentKeys::new());
        let stores = open(dir.path());
        let handles: Vec<_> = stores.lock().values().map(Arc::downgrade).collect();
        let first = log(stores.clone(), registers.clone(), keys.clone());
        let cold = first
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
        let woke = first
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap();
        let (woke, writer) = woke.into_parts();
        let writer = writer.expect("a wake installs a writer");
        let segment = woke.value.segment().unwrap();
        let appended = writer
            .send(
                Lsn(1),
                vec![
                    Record::plain(Bytes::from_static(b"a"), [0; 32]),
                    Record::masking(Bytes::from_static(b"m"), [0; 32]),
                ],
            )
            .unwrap()
            .await
            .unwrap();
        // The writer holds the first log alive: drop both and wait for
        // cancelled writer tasks and in-flight calls to release the stores.
        drop(writer);
        drop(first);
        stores.lock().clear();
        drop(stores);
        while handles.iter().any(|store| store.strong_count() > 0) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Every keeper restarts from its file (no keys needed on keepers).
        let second = log(open(dir.path()), registers, keys);
        let query = second.query(&segment).await.unwrap();
        assert_eq!(query.target, Lsn(2));
        let parked = second
            .seal(
                &db,
                woke.version,
                Next::Park {
                    root: Bytes::from_static(b"r@2"),
                    through: Lsn(2),
                    chain: appended.chain,
                    last_masking: Lsn(2),
                },
            )
            .await
            .unwrap()
            .into_head();
        assert!(matches!(
            parked.value,
            Head::Cold(ColdImage {
                cut: Cut {
                    through: Lsn(2),
                    last_masking: Lsn(2),
                    ..
                },
                ..
            })
        ));
        let page = second.read(&segment, Lsn(1), 10).await.unwrap();
        assert_eq!(page.records.len(), 2);
        assert_eq!(page.records[0].1.bytes.as_ref(), b"a");
        assert_eq!(page.records[1].1.bytes.as_ref(), b"m");
        assert!(page.records[1].1.masking);
        assert_eq!(page.chain, appended.chain);
    }

    /// `witness` over the segment wire: signed, encoded, decoded and
    /// verified, and no keeper file grows.
    #[tokio::test]
    async fn a_witness_crosses_the_wire_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let wal = |k: u128| {
            std::fs::metadata(
                dir.path()
                    .join(format!("{k}"))
                    .join("wal-00000000000000000001"),
            )
            .unwrap()
            .len()
        };
        let log = log(
            open(dir.path()),
            Arc::new(MemoryRegisters::new()),
            Arc::new(MemorySegmentKeys::new()),
        );
        let before: Vec<u64> = (1..=3).map(wal).collect();
        let scope = Scope {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
        };
        let witnessed = log.witness(&scope, [3; 32]).await.unwrap();
        assert_eq!(witnessed.answers.len(), 3);
        assert!(0 < witnessed.time.lo && witnessed.time.lo <= witnessed.time.hi);
        assert!(
            witnessed
                .check(&scope.cell, &[3; 32], identities().as_ref())
                .is_ok()
        );
        assert!(
            witnessed
                .check(&scope.cell, &[4; 32], identities().as_ref())
                .is_err()
        );
        assert_eq!((1..=3).map(wal).collect::<Vec<_>>(), before);
    }
}
