//! In-process cluster tests: real keepers (`KernelKeeper`) over temporary
//! directories, reached through a loopback transport that answers each
//! request as the keeper's TLS server does (`transport::answer`, including
//! the root decision on `Create`), one in-memory archive bucket, and one
//! journal anchor. Sessions are ordinary [`Keepers`] handles.

use crate::stream::Body;
mod fork;
mod masking;
mod release;
mod walk;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use parking_lot::Mutex;
use tokio::task::JoinHandle;

use journal_contract::{BoxFuture, Durability, Epoch, Journal, Reader, StreamId, Tenure};
use journal_contract::next::{Genesis as Root, GenesisSpec, Mode, View};
use journal_history::{
    Digest, JournalId, KeeperId, Lsn, NodeId,
    attest::{Anchor, RosterEntry, stamp::Stamp},
    kernel::{
        Caller, CellId, Genesis, IdentityId, Member, Params, PoolId, Role, Scope, ShareKey,
        StreamConfig,
    },
};
use tempfile::TempDir;

use super::{Keepers, Network};
use crate::stream::{
    archive::{Archive, ArchiveConfig, MemoryStore, ObjectStore},
    keeper::{
        KernelKeeper, KernelKeeperConfig, Outputs,
        kernel::{KReply, KRequest},
    },
    kwire::{Reply, Request, Transport, TransportError},
    transport::{Roots, answer},
};

/// The genesis `q_W` of every test log: the cell floor, which a genesis may
/// not undercut (`params_ok`).
pub(super) const QUIET_MS: u64 = journal_history::kernel::Q_CELL_MS;

/// Zones of the five keepers: the anchor's 2/2/1, and one per zone for a
/// three-member data segment.
const ZONES: [&str; 5] = ["za", "za", "zb", "zb", "zc"];

struct NoOutputs;

impl Outputs for NoOutputs {
    fn stamp(&self, _challenge: Digest) -> Option<Stamp> {
        None
    }

    fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])> {
        None
    }
}

struct Node {
    keeper: KernelKeeper,
    roots: Arc<Roots>,
    join: JoinHandle<std::io::Result<()>>,
    key: [u8; 32],
}

fn keeper_config(journal: JournalId, keeper: KeeperId, key: [u8; 32]) -> KernelKeeperConfig {
    KernelKeeperConfig {
        keeper,
        key,
        journal,
        cell: scope().cell,
        reserve_bytes: 0,
        q_cell_ms: QUIET_MS,
    }
}

/// Five keepers, one archive bucket and the journal they are enrolled in.
pub(super) struct Cluster {
    nodes: Mutex<HashMap<KeeperId, Node>>,
    down: Mutex<HashSet<KeeperId>>,
    pub(super) store: Arc<MemoryStore>,
    pub(super) anchor: Anchor,
    pub(super) scope: Scope,
    pub(super) journal: JournalId,
    _dirs: TempDir,
}

pub(super) fn keeper_id(index: usize) -> KeeperId {
    KeeperId(index as u128 + 1)
}

fn scope() -> Scope {
    Scope {
        cell: CellId::new("cell").unwrap(),
        pool: PoolId::new("pool").unwrap(),
    }
}

impl Cluster {
    pub(super) async fn start() -> Arc<Self> {
        let dirs = tempfile::tempdir().unwrap();
        let journal = JournalId(7);
        let store = Arc::new(MemoryStore::new());
        let initial: Vec<RosterEntry> = ZONES
            .iter()
            .enumerate()
            .map(|(index, zone)| RosterEntry {
                member: Member {
                    keeper: keeper_id(index),
                    key: [index as u8 + 1; 32],
                },
                zone: (*zone).into(),
                attestation: None,
            })
            .collect();
        let mut nodes = HashMap::new();
        for entry in &initial {
            let keeper = entry.member.keeper;
            let root = dirs.path().join(format!("{:032x}", keeper.0));
            let key = entry.member.key;
            let (kernel, join) = KernelKeeper::enroll(
                &root.join("identity"),
                &root.join("data"),
                keeper_config(journal, keeper, key),
                Arc::new(NoOutputs),
            )
            .await
            .unwrap();
            let roots = Arc::new(Roots {
                archive: Arc::new(Archive::keeper(
                    store.clone() as Arc<dyn ObjectStore>,
                    keeper,
                    ArchiveConfig::default(),
                )),
                keeper,
            });
            nodes.insert(
                keeper,
                Node {
                    keeper: kernel,
                    roots,
                    join,
                    key,
                },
            );
        }
        let params = Params {
            n: 5,
            quiet_ms: QUIET_MS,
            quota_bytes: 1 << 20,
            max_record_bytes: 4096,
            max_batch_bytes: 64 * 1024,
        };
        let anchor = Anchor::new(journal, params, scope(), initial).unwrap();
        let cluster = Arc::new(Self {
            nodes: Mutex::new(nodes),
            down: Mutex::default(),
            store,
            anchor,
            scope: scope(),
            journal,
            _dirs: dirs,
        });
        // The journal's own log: its anchored first segment, joined by
        // every member. An empty journal log folds to the initial roster.
        let steward = cluster.transport(Role::Node, 100);
        let genesis = cluster.anchor.genesis().clone();
        let id = cluster.anchor.stream();
        for (member, _) in &genesis.members {
            let reply = steward
                .kernel(member.keeper, id, KRequest::Join { genesis: genesis.clone() })
                .await;
            assert_eq!(reply, Some(KReply::Joined), "anchor join at {:?}", member.keeper);
        }
        cluster
    }

    /// A node's transport: a caller in the cluster scope with node id `node`.
    pub(super) fn transport(self: &Arc<Self>, role: Role, node: u128) -> Arc<Loopback> {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(&node.to_be_bytes());
        key[31] = 0xa5;
        Arc::new(Loopback {
            cluster: self.clone(),
            caller: Caller {
                key,
                node: NodeId(node),
                role,
                scope: self.scope.clone(),
                journal: matches!(role, Role::Steward).then_some(self.journal),
            },
        })
    }

    /// A database node's session.
    pub(super) fn session(self: &Arc<Self>, node: u128) -> (Keepers, Arc<Loopback>) {
        let transport = self.transport(Role::Node, node);
        let keepers = Keepers::open(
            self.journal,
            Network {
                transport: transport.clone(),
                store: Some(self.store.clone()),
                anchors: vec![self.anchor.clone()],
            },
        );
        (keepers, transport)
    }

    /// The keeper stops answering (its process and disk stay).
    pub(super) fn stop(&self, keeper: KeeperId) {
        self.down.lock().insert(keeper);
    }

    pub(super) fn restart(&self, keeper: KeeperId) {
        self.down.lock().remove(&keeper);
    }

    fn root_dir(&self, keeper: KeeperId) -> PathBuf {
        self._dirs.path().join(format!("{:032x}", keeper.0))
    }

    /// The keeper's process restarts: its engine stops, and the keeper
    /// reopens its state from disk (WAL replay over any checkpoint).
    pub(super) async fn reboot(&self, keeper: KeeperId) {
        let node = self.nodes.lock().remove(&keeper).expect("a cluster keeper");
        let Node {
            keeper: kernel,
            roots,
            join,
            key,
        } = node;
        drop(kernel);
        join.await.unwrap().unwrap();
        let root = self.root_dir(keeper);
        let (kernel, join) = KernelKeeper::reopen(
            &root.join("identity"),
            &root.join("data"),
            keeper_config(self.journal, keeper, key),
            Arc::new(NoOutputs),
        )
        .await
        .unwrap();
        self.nodes.lock().insert(
            keeper,
            Node {
                keeper: kernel,
                roots,
                join,
                key,
            },
        );
    }

    /// A root genesis in the cluster's scope.
    pub(super) fn root(&self, nonce: u128) -> Root {
        Root::new(
            self.journal,
            GenesisSpec {
                nonce,
                writer_scope: self.scope.clone(),
                reader_scope: self.scope.clone(),
                quota_bytes: 1 << 20,
                quiet_ms: QUIET_MS,
                config: StreamConfig {
                    share: ShareKey(1),
                    read_fanout: 1,
                },
                max_record_bytes: 4096,
                max_batch_bytes: 64 * 1024,
                durability: Durability::Quorum,
                fork: None,
            },
        )
    }
}

/// Answers each call as the keeper's server would for `caller`.
pub(super) struct Loopback {
    cluster: Arc<Cluster>,
    pub(super) caller: Caller,
}

impl Loopback {

    /// One kernel request to one keeper; `None` if it does not answer.
    pub(super) async fn kernel(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        request: KRequest<Body>,
    ) -> Option<KReply<Body>> {
        match self.call(keeper, Request::kernel(stream, request)).await {
            Ok(Reply::Kernel { kernel, .. }) => Some(kernel),
            _ => None,
        }
    }
}

impl Transport for Loopback {
    fn identity_id(&self) -> IdentityId {
        self.caller.key
    }

    fn node_id(&self) -> NodeId {
        self.caller.node
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            if self.cluster.down.lock().contains(&keeper) {
                return Err(TransportError::Unreachable);
            }
            let (kernel, roots) = {
                let nodes = self.cluster.nodes.lock();
                let node = nodes.get(&keeper).ok_or(TransportError::Unreachable)?;
                (node.keeper.clone(), node.roots.clone())
            };
            answer(&kernel, Some(&roots), self.caller.clone(), request).await
        })
    }
}

/// The log's first segment as the keepers hold it: the root attempt the
/// archive records last (tests create logs only through keepers).
pub(super) async fn first_segment(cluster: &Cluster, log: StreamId) -> Genesis {
    Archive::reader(cluster.store.clone())
        .latest_root(log)
        .await
        .unwrap()
        .expect("a root attempt")
        .1
}

pub(super) async fn head(keepers: &Keepers, log: StreamId) -> View {
    Reader::head(keepers, log, Mode::Linearizable).await.unwrap()
}

pub(super) async fn claim(keepers: &Keepers, log: StreamId, epoch: u64) -> journal_contract::Result<Lsn> {
    Journal::claim(keepers, log, Epoch(epoch), Tenure::Writer).await
}
