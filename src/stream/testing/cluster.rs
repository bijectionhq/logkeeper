//! [`Cluster`]: keepers on loopback TLS or in memory, with their anchor.

use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use journal_contract::{Epoch, Genesis, Identity, Journal, Lsn, StreamId};
use journal_history::{
    Anchor, Archive, Cut, Enrolled, Inclusion, JournalId, LinkIndex, Member, Signer,
};
use ring::signature::Ed25519KeyPair;
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use super::{
    clock::{Clock, Shared},
    dst::{Effect, Io, Owner, is_loss},
    faults::{Faults, Faulty, Memory, Node, Nodes},
    pki::{Pki, derive, derive_id, ed25519_pkcs8, write_private},
};
use crate::stream::{
    journal,
    keeper::{self, Keeper, Limits},
    repair::{Repairer, Report, Restorations},
    timed::TimedOriginalClock,
    transport::{self, Credentials, HistoryConfig, SyncMode, TcpTransport},
    wire::{KeeperId, Reply, Request, Transport},
    writer::Reconfiguration,
    writer::Writer,
};

/// The identity the harness itself writes with, for `journal init`,
/// [`Cluster::move_stream`] and [`Cluster::uncertified_tail`]. Every keeper
/// authorizes it.
pub const HARNESS_PRINCIPAL: &str = "urn:logkeeper:client:logkeeper-harness";
const PUBLICATION_READER: &str = "urn:logkeeper:client:logkeeper-peer-verifier";

/// The timed-original payload limit of the harness's journals.
pub const TIMED_PAYLOAD_BYTES: usize = 64 * 1024;

/// How long one keeper call may take before the transport gives up.
const CALL_DEADLINE: Duration = Duration::from_secs(5);
/// How long `journal init` waits for keepers to start.
const INIT_DEADLINE: Duration = Duration::from_secs(60);
/// How long a stopped keeper may take to release its media.
const RELEASE_DEADLINE: Duration = Duration::from_secs(30);

/// How a [`Cluster`] is made.
#[derive(Clone, Debug)]
pub struct Options {
    /// Keepers from the start. The first three form the journal ensemble;
    /// any others are enrolled after `journal init` (P6).
    pub keepers: usize,
    /// Further keepers, enrolled as spares (P6).
    pub spares: usize,
    /// Keeper `i` is in zone `zones[i % zones.len()]`.
    pub zones: Vec<String>,
    pub limits: Limits,
    /// Client identities (`urn:logkeeper:client:NAME`) every keeper
    /// authorizes as readers and writers.
    pub principals: Vec<String>,
    /// Install a test clock, receiver certificate and attestation keys.
    pub timed: bool,
    /// Exact receiver certificate digest to authorize in the test clock.
    pub receiver_certificate_sha256: Option<[u8; 32]>,
    /// Derive identities, keys and the journal ID from this seed. Without
    /// one they are random.
    pub seed: Option<u64>,
    /// Keep the cluster in this directory and reuse it on the next start, as
    /// `logkeeper dev` does. Without one it lives in a temporary directory.
    pub directory: Option<PathBuf>,
    /// Run `journal init`. Off leaves the keepers without a journal stream,
    /// for testing `logkeeper journal init` itself.
    pub initialize: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            keepers: 3,
            spares: 0,
            zones: ["zone-a", "zone-b", "zone-c"].map(str::to_owned).to_vec(),
            limits: Limits::default(),
            principals: Vec::new(),
            timed: false,
            receiver_certificate_sha256: None,
            seed: None,
            directory: None,
            initialize: true,
        }
    }
}

impl Options {
    /// Three keepers authorizing `principals`.
    pub fn new<S: Into<String>>(principals: impl IntoIterator<Item = S>) -> Self {
        Self::default().principals(principals)
    }

    /// The fixture `journal_contract::conformance` needs: its three caller
    /// identities and its limits.
    pub fn conformance() -> Self {
        let limits = journal_contract::conformance::LIMITS;
        Self::new((1..=3).map(|n| format!("urn:logkeeper:client:{n}"))).limits(Limits {
            stream_quota_bytes: limits.stream_quota_bytes,
            max_record_bytes: limits.max_record_bytes as u32,
            ..Limits::default()
        })
    }

    pub fn principals<S: Into<String>>(mut self, principals: impl IntoIterator<Item = S>) -> Self {
        self.principals
            .extend(principals.into_iter().map(Into::into));
        self
    }

    pub fn spares(mut self, spares: usize) -> Self {
        self.spares = spares;
        self
    }

    pub fn zones<S: Into<String>>(mut self, zones: impl IntoIterator<Item = S>) -> Self {
        self.zones = zones.into_iter().map(Into::into).collect();
        self
    }

    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn timed(mut self) -> Self {
        self.timed = true;
        self
    }

    /// Install a test clock that authorizes this particular receiver certificate.
    pub fn timed_for_receiver(mut self, certificate_sha256: [u8; 32]) -> Self {
        self.timed = true;
        self.receiver_certificate_sha256 = Some(certificate_sha256);
        self
    }

    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// A cluster with fresh random identities, keys and journal, sharing
    /// nothing with any other: the second cluster of a test of control
    /// versus application independence.
    pub fn independent(mut self) -> Self {
        self.seed = None;
        self.directory = None;
        self
    }

    pub fn directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    pub fn uninitialized(mut self) -> Self {
        self.initialize = false;
        self
    }
}

enum Root {
    Temporary(tempfile::TempDir),
    Kept(PathBuf),
}

impl Root {
    fn path(&self) -> &Path {
        match self {
            Self::Temporary(dir) => dir.path(),
            Self::Kept(path) => path,
        }
    }
}

enum Backend {
    Tls(Pki),
    Memory(Arc<Nodes>),
}

enum Running {
    Tls {
        stop: CancellationToken,
        task: JoinHandle<io::Result<()>>,
    },
    Memory(Option<JoinHandle<io::Result<()>>>),
}

struct Slot {
    id: KeeperId,
    zone: String,
    address: SocketAddr,
    /// The keeper's Prometheus exporter, over TLS.
    metrics: SocketAddr,
    /// Wipes so far, which name the next identity.
    generation: u32,
    lost: bool,
    running: Option<Running>,
}

/// Keepers in process with their journal anchor (H1, H2).
pub struct Cluster {
    root: Root,
    options: Options,
    backend: Backend,
    slots: Vec<Slot>,
    anchor: Option<Anchor>,
    faults: Arc<Faults>,
    clock: Option<Arc<Shared>>,
    scheduled: Option<Io>,
    proposals: AtomicU64,
}

impl Cluster {
    /// Keepers on loopback TLS (H1).
    pub async fn start(options: Options) -> io::Result<Self> {
        Self::launch(options, false, None, None).await
    }

    /// Timed loopback keepers whose test clock reads a signed decimal offset
    /// in microseconds on each sample. An invalid or missing file disables samples.
    pub async fn start_with_clock_offset_file(options: Options, path: PathBuf) -> io::Result<Self> {
        if !options.timed {
            return Err(invalid("a clock offset file requires timed keepers"));
        }
        Self::launch(options, false, Some(path), None).await
    }

    /// The same keepers behind a socketless in-memory transport (H2). Its
    /// keepers keep their WAL in a temporary directory, as a test cluster
    /// does; a seed fixes every identity, key and the journal ID.
    pub async fn in_memory(options: Options) -> io::Result<Self> {
        Self::launch(options, true, None, None).await
    }

    /// Start socketless signed keepers whose journal operations use the caller's effect queue.
    pub async fn scheduled(options: Options, io: Io) -> io::Result<Self> {
        if options.timed {
            return Err(invalid("the scheduled cluster serves ordinary appends"));
        }
        Self::launch(options, true, None, Some(io)).await
    }

    async fn launch(
        mut options: Options,
        memory: bool,
        clock_offset_file: Option<PathBuf>,
        scheduled: Option<Io>,
    ) -> io::Result<Self> {
        if options.keepers < 3 || options.zones.is_empty() {
            return Err(invalid("a cluster needs three keepers and a zone"));
        }
        if options.principals.iter().any(|p| !valid_principal(p)) {
            return Err(invalid("principals are urn:logkeeper:client:NAME URIs"));
        }
        if options.principals.iter().any(|p| p == PUBLICATION_READER) {
            return Err(invalid("the publication peer verifier principal is reserved"));
        }
        if !options.principals.iter().any(|p| p == HARNESS_PRINCIPAL) {
            options.principals.push(HARNESS_PRINCIPAL.to_owned());
        }
        // A full flush costs milliseconds on macOS; tests share one drive.
        SyncMode::installed().unwrap_or(SyncMode::Fsync).install();
        let root = match &options.directory {
            Some(path) => {
                std::fs::create_dir_all(path)?;
                Root::Kept(path.canonicalize()?)
            }
            None => Root::Temporary(tempfile::tempdir()?),
        };
        let backend = if memory {
            Backend::Memory(Arc::default())
        } else {
            Backend::Tls(Pki::open(&root.path().join("pki"))?)
        };
        let clock = options.timed.then(|| {
            Arc::new(Shared {
                certificate: options
                    .receiver_certificate_sha256
                    .unwrap_or_else(|| derive(options.seed, "receiver-certificate")),
                offset: Default::default(),
                offset_file: clock_offset_file,
                late: Default::default(),
            })
        });
        let mut cluster = Self {
            slots: Vec::new(),
            anchor: None,
            faults: Arc::default(),
            clock,
            scheduled,
            proposals: AtomicU64::new(0),
            backend,
            options,
            root,
        };
        cluster.slots = match cluster.load_state()? {
            Some(slots) => slots,
            None => (0..cluster.options.keepers + cluster.options.spares)
                .map(|index| Slot {
                    id: KeeperId(derive_id(
                        cluster.options.seed,
                        &format!("keeper/{index}/0"),
                    )),
                    zone: cluster.options.zones[index % cluster.options.zones.len()].clone(),
                    address: SocketAddr::from(([127, 0, 0, 1], 0)),
                    metrics: SocketAddr::from(([127, 0, 0, 1], 0)),
                    generation: 0,
                    lost: false,
                    running: None,
                })
                .collect(),
        };
        let mut listeners = Vec::new();
        if matches!(cluster.backend, Backend::Tls(_)) {
            for (index, slot) in cluster.slots.iter_mut().enumerate() {
                if !slot.lost {
                    let listener = bind(slot.address).await?;
                    slot.address = listener.local_addr()?;
                    listeners.push((index, listener));
                }
            }
        }
        if listeners.is_empty() {
            for index in 0..cluster.slots.len() {
                if !cluster.slots[index].lost {
                    cluster.boot(index).await?;
                }
            }
        } else {
            for (index, listener) in listeners {
                cluster.boot_at(index, Some(listener)).await?;
            }
        }
        cluster.save_state()?;
        match std::fs::File::open(cluster.anchor_file()) {
            Ok(mut file) => cluster.anchor = Some(Anchor::read(&mut file)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if cluster.options.initialize {
                    cluster.initialize().await?;
                }
            }
            Err(error) => return Err(error),
        }
        Ok(cluster)
    }

    /// `journal init` on the first three keepers, then the enrollment of
    /// the others.
    async fn initialize(&mut self) -> io::Result<()> {
        let transport = self.transport(HARNESS_PRINCIPAL)?;
        let keepers = self.ids();
        let journal = JournalId(derive_id(self.options.seed, "journal"));
        let first = keepers[..3].try_into().expect("at least three keepers");
        let anchor = journal::init(&*transport, first, journal, INIT_DEADLINE).await?;
        let mut file = Vec::new();
        anchor.write_to(&mut file)?;
        std::fs::write(self.anchor_file(), file)?;
        self.anchor = Some(anchor);
        // The first three form the anchor; the others join the roster.
        for keeper in keepers.into_iter().skip(3) {
            self.enroll(keeper).await?;
        }
        Ok(())
    }

    /// Enroll `keeper`, or its newest key, in the roster: a journal-stream
    /// `Enroll` link with the entry the keeper serves.
    async fn enroll(&self, keeper: KeeperId) -> io::Result<()> {
        let transport = self.transport(HARNESS_PRINCIPAL)?;
        let until = tokio::time::Instant::now() + INIT_DEADLINE;
        let enrolled = loop {
            match journal::enrolled(&*transport, keeper).await {
                Ok(enrolled) => break enrolled,
                Err(error) if tokio::time::Instant::now() >= until => return Err(error),
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        };
        self.journal(HARNESS_PRINCIPAL)?
            .enroll(enrolled.member, enrolled.zone)
            .await
            .map_err(journal_error)
    }

    fn slot_dir(&self, keeper: KeeperId) -> PathBuf {
        self.root
            .path()
            .join("keepers")
            .join(uuid::Uuid::from_u128(keeper.0).to_string())
    }

    /// The data directory of `keeper`, as its configuration names it.
    pub fn data_directory(&self, keeper: KeeperId) -> PathBuf {
        self.slot_dir(keeper).join("data")
    }

    /// The history key files of `keeper`, oldest first, created on first use.
    fn history_keys(&self, keeper: KeeperId) -> io::Result<Vec<PathBuf>> {
        let dir = self.slot_dir(keeper);
        std::fs::create_dir_all(&dir)?;
        let mut keys: Vec<PathBuf> = std::fs::read_dir(&dir)?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("history-") && name.ends_with(".pk8"))
            })
            .collect();
        if keys.is_empty() {
            keys.push(self.new_history_key(keeper, 0)?);
        }
        keys.sort();
        Ok(keys)
    }

    fn new_history_key(&self, keeper: KeeperId, number: usize) -> io::Result<PathBuf> {
        let uuid = uuid::Uuid::from_u128(keeper.0);
        let path = self
            .slot_dir(keeper)
            .join(format!("history-{number:04}.pk8"));
        let seed = derive(self.options.seed, &format!("history/{uuid}/{number}"));
        write_private(&path, &ed25519_pkcs8(&seed))?;
        Ok(path)
    }

    fn attestation(&self, keeper: KeeperId) -> Option<Ed25519KeyPair> {
        self.clock.as_ref()?;
        let uuid = uuid::Uuid::from_u128(keeper.0);
        let path = self.slot_dir(keeper).join("attestation.seed");
        let seed = match std::fs::read(&path) {
            Ok(bytes) => bytes.try_into().ok()?,
            Err(_) => {
                let seed = derive(self.options.seed, &format!("attestation/{uuid}"));
                write_private(&path, &seed).ok()?;
                seed
            }
        };
        Ed25519KeyPair::from_seed_unchecked(&seed).ok()
    }

    fn clock_for(&self, keeper: KeeperId) -> Option<(Arc<dyn TimedOriginalClock>, [u8; 32])> {
        let key = self.attestation(keeper)?;
        let clock = Clock {
            key,
            shared: self.clock.clone()?,
        };
        let public = clock.public_key();
        Some((Arc::new(clock), public))
    }

    /// Start the keeper of slot `index` on its media and address.
    async fn boot(&mut self, index: usize) -> io::Result<()> {
        self.boot_at(index, None).await
    }

    async fn boot_at(&mut self, index: usize, listener: Option<TcpListener>) -> io::Result<()> {
        let (id, zone) = (self.slots[index].id, self.slots[index].zone.clone());
        let data = self.data_directory(id);
        if let Some(io) = &self.scheduled {
            io.complete(Effect::new(Owner::Logkeeper, format!("{:032x}", id.0), "keeper.open")).await?;
        }
        std::fs::create_dir_all(&data)?;
        let keys = self.history_keys(id)?;
        let clock = self.clock_for(id);
        match &self.backend {
            Backend::Tls(pki) => {
                let tls = pki.keeper(id, &self.slot_dir(id).join("tls"))?;
                let listener = match listener {
                    Some(listener) => listener,
                    None => bind(self.slots[index].address).await?,
                };
                let address = listener.local_addr()?;
                self.slots[index].address = address;
                // The keeper binds its exporter itself: keep one free port per slot.
                if self.slots[index].metrics.port() == 0 {
                    self.slots[index].metrics =
                        std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
                }
                let metrics = self.slots[index].metrics;
                let config = transport::Config {
                    keeper: uuid::Uuid::from_u128(id.0),
                    listen: address,
                    metrics_listen: Some(metrics),
                    data,
                    zone,
                    tls,
                    clients: self.client_allowlist(),
                    writers: self.options.principals.clone(),
                    publication_peers: Some(self.publication_peers()?),
                    limits: self.options.limits,
                    history: HistoryConfig { keys },
                    clock: None,
                    sync_mode: SyncMode::current(),
                    scrub: Default::default(),
                };
                let stop = CancellationToken::new();
                let task = match clock {
                    Some((clock, attestation)) => tokio::spawn(config.serve_with_clock(
                        listener,
                        stop.clone(),
                        clock,
                        attestation,
                    )),
                    None => tokio::spawn(config.serve(listener, stop.clone())),
                };
                self.slots[index].running = Some(Running::Tls { stop, task });
            }
            Backend::Memory(nodes) => {
                let signers = keys
                    .iter()
                    .map(|path| {
                        Signer::from_pkcs8(&std::fs::read(path)?)
                            .map_err(|_| invalid("invalid history key"))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                let attestation = clock.as_ref().map(|(_, key)| *key);
                let enrollment =
                    journal::enrollment(id, signers.last().expect("a key"), attestation, &zone)?;
                let history = keeper::History::new(signers, attestation)?;
                let limits = self.options.limits;
                let policy: Arc<dyn keeper::SealPolicy> =
                    Arc::new(|_: &Identity, _: StreamId, _: Epoch| true);
                let (keeper, task) = if let Some(io) = self.scheduled.clone() {
                    let (keeper, task) =
                        Keeper::open_scheduled(&data, id, limits, history, io.clone())?;
                    if let Err(error) = io
                        .complete(Effect::new(
                            Owner::Logkeeper,
                            format!("{:032x}", id.0),
                            "keeper.replayed",
                        ))
                        .await
                    {
                        task.abort();
                        let _ = task.await;
                        return Err(error);
                    }
                    (keeper, Some(task))
                } else {
                    let keeper = tokio::task::spawn_blocking(move || match clock {
                        Some((clock, _)) => Keeper::open_with_clock(&data, id, limits, history, policy, clock),
                        None => Keeper::open_with_policy(&data, id, limits, history, policy),
                    }).await.map_err(io::Error::other)??;
                    (keeper, None)
                };
                nodes.keepers.lock().insert(
                    id,
                    Node {
                        keeper: Some(keeper),
                        enrollment,
                    },
                );
                self.slots[index].running = Some(Running::Memory(task));
            }
        }
        Ok(())
    }

    fn index(&self, keeper: KeeperId) -> io::Result<usize> {
        self.slots
            .iter()
            .position(|slot| slot.id == keeper)
            .ok_or_else(|| invalid("unknown keeper"))
    }

    fn ids(&self) -> Vec<KeeperId> {
        self.slots.iter().map(|slot| slot.id).collect()
    }

    /// Every keeper in journal URL order, spares and lost keepers included.
    pub fn keepers(&self) -> Vec<KeeperId> {
        self.ids()
    }

    /// The keepers after the first [`Options::keepers`].
    pub fn spares(&self) -> Vec<KeeperId> {
        self.ids()
            .split_off(self.options.keepers.min(self.slots.len()))
    }

    /// Where `keeper` serves its Prometheus metrics (section 12.3). Only
    /// keepers on TLS run an exporter.
    pub fn metrics_address(&self, keeper: KeeperId) -> Option<SocketAddr> {
        let slot = &self.slots[self.index(keeper).ok()?];
        match self.backend {
            Backend::Tls(_) if slot.metrics.port() != 0 => Some(slot.metrics),
            _ => None,
        }
    }

    /// The cluster's directory: keeper media, credentials, `url` and `anchor`.
    pub fn directory(&self) -> &Path {
        self.root.path()
    }

    /// The named journal URL, every keeper and spare included. Over
    /// [`Cluster::in_memory`] the addresses are placeholders.
    pub fn url(&self) -> String {
        let entries: Vec<(KeeperId, String)> = self
            .slots
            .iter()
            .map(|slot| {
                let address = match self.backend {
                    Backend::Tls(_) => slot.address.to_string(),
                    Backend::Memory(_) => "in-memory".to_owned(),
                };
                (slot.id, address)
            })
            .collect();
        transport::named_url(&entries)
    }

    /// The journal's trust anchor.
    pub fn anchor(&self) -> &Anchor {
        self.anchor
            .as_ref()
            .expect("the cluster ran journal init (Options::initialize)")
    }

    /// The anchor file `journal init` wrote.
    pub fn anchor_file(&self) -> PathBuf {
        self.root.path().join("anchor")
    }

    /// Client credentials for `principal` over TLS, issued once.
    pub fn credentials(&self, principal: &str) -> io::Result<Credentials> {
        let Backend::Tls(pki) = &self.backend else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "an in-memory cluster has no TLS credentials",
            ));
        };
        if !valid_principal(principal) {
            return Err(invalid("principals are urn:logkeeper:client:NAME URIs"));
        }
        pki.client(principal, &self.credentials_dir(principal))
    }

    /// Where [`Cluster::credentials`] writes `principal`'s files.
    pub fn credentials_dir(&self, principal: &str) -> PathBuf {
        let name: String = principal
            .trim_start_matches("urn:logkeeper:client:")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.root.path().join("clients").join(name)
    }

    /// A transport acting as `principal` through the cluster's faults.
    pub fn transport(&self, principal: &str) -> io::Result<Arc<dyn Transport>> {
        if !self.options.principals.iter().any(|p| p == principal) {
            return Err(invalid(
                "the cluster's keepers do not authorize this principal",
            ));
        }
        let inner: Arc<dyn Transport> = match &self.backend {
            Backend::Tls(_) => Arc::new(
                TcpTransport::open(&self.url(), &self.credentials(principal)?, CALL_DEADLINE)?.0,
            ),
            Backend::Memory(nodes) => Arc::new(Memory {
                nodes: nodes.clone(),
                identity: Identity::from(principal),
            }),
        };
        Ok(Arc::new(Faulty {
            inner,
            faults: self.faults.clone(),
            scheduled: self.scheduled.clone(),
        }))
    }

    /// A journal acting as `principal`. It serves [`Journal`],
    /// [`journal_history::History`] and, on a timed cluster, timed originals.
    pub fn journal(&self, principal: &str) -> io::Result<Writer> {
        let anchor = self
            .anchor
            .clone()
            .ok_or_else(|| invalid("the cluster has no journal yet"))?;
        let transport = self.transport(principal)?;
        let writer = if self.scheduled.is_some() {
            let nonce = self.proposals.fetch_add(1, Ordering::Relaxed);
            let proposal = derive_id(self.options.seed, &format!("proposal/{principal}/{nonce}"));
            Writer::new_with_proposal(transport, self.ids(), anchor, proposal)
        } else {
            Writer::new(transport, self.ids(), anchor)
        }
        .map_err(|error| io::Error::other(format!("{error:?}")))?;
        Ok(if self.clock.is_some() {
            writer.with_timed_original(TIMED_PAYLOAD_BYTES)
        } else {
            writer
        })
    }

    /// A genesis on the journal ensemble for `nonce`, which a journal of this
    /// cluster accepts, for fixtures that need IDs before any I/O.
    pub fn genesis(&self, nonce: u128) -> Genesis {
        let anchor = self.anchor();
        journal_history::genesis(
            anchor.journal(),
            &Identity::from_static(HARNESS_PRINCIPAL),
            nonce,
            LinkIndex(0),
            &anchor.ensemble(),
        )
    }

    /// Runs `journal_contract::conformance` against this cluster's journals.
    /// Start the cluster with [`Options::conformance`] (H8).
    pub async fn conformance(&self) {
        journal_contract::conformance::run(
            |identity| {
                Arc::new(
                    self.journal(identity.as_str())
                        .expect("a conformance principal is configured"),
                ) as Arc<dyn Journal>
            },
            |nonce| self.genesis(nonce),
        )
        .await;
    }

    fn client_allowlist(&self) -> Vec<String> {
        let mut readers = self.options.principals.clone();
        readers.push(PUBLICATION_READER.to_owned());
        readers
    }

    fn publication_peers(&self) -> io::Result<transport::PublicationPeers> {
        Ok(transport::PublicationPeers {
            url: self.url(),
            tls: self.credentials(PUBLICATION_READER)?,
        })
    }

    /// Writes `keeper`'s configuration as `logkeeper keeper --config` reads
    /// it, for running the CLI on its media. Over TLS only.
    pub fn config_file(&self, keeper: KeeperId) -> io::Result<PathBuf> {
        let slot = &self.slots[self.index(keeper)?];
        let tls = Credentials::from_directory(&self.slot_dir(keeper).join("tls"));
        let limits = self.options.limits;
        let json = serde_json::json!({
            "keeper": uuid::Uuid::from_u128(keeper.0),
            "listen": slot.address,
            "metrics_listen": slot.metrics,
            "data": self.data_directory(keeper),
            "zone": slot.zone,
            "tls": {
                "certificate": tls.certificate,
                "private_key": tls.private_key,
                "ca": tls.ca,
            },
            "clients": self.client_allowlist(),
            "writers": self.options.principals,
            "publication_peers": self.publication_peers()?,
            "limits": {
                "stream_quota_bytes": limits.stream_quota_bytes,
                "max_record_bytes": limits.max_record_bytes,
                "round_bytes_per_stream": limits.round_bytes_per_stream,
                "round_requests": limits.round_requests,
            },
            "history": { "keys": self.history_keys(keeper)? },
            "sync_mode": "fsync",
        });
        let path = self.slot_dir(keeper).join("keeper.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&json)?)?;
        Ok(path)
    }

    /// Stops `keeper` and waits until it released its media (H3).
    pub async fn stop(&mut self, keeper: KeeperId) -> io::Result<()> {
        let index = self.index(keeper)?;
        if let Some(io) = &self.scheduled {
            io.complete(Effect::new(
                Owner::Logkeeper,
                format!("{:032x}", keeper.0),
                "keeper.stop",
            ))
            .await?;
        }
        let running = self.slots[index]
            .running
            .take()
            .ok_or_else(|| invalid("the keeper is not running"))?;
        match running {
            Running::Tls { stop, task } => {
                stop.cancel();
                task.await.map_err(io::Error::other)??;
            }
            Running::Memory(task) => {
                if let Backend::Memory(nodes) = &self.backend
                    && let Some(node) = nodes.keepers.lock().get_mut(&keeper)
                {
                    node.keeper = None;
                }
                if let Some(task) = task {
                    task.abort();
                    match task.await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) if is_loss(&error) => {}
                        Err(error) if error.is_cancelled() => {}
                        Ok(Err(error)) => return Err(error),
                        Err(error) => return Err(io::Error::other(error)),
                    }
                    // Awaiting the scheduled actor also drops its WAL lock.
                    return Ok(());
                }
            }
        }
        released(&self.data_directory(keeper)).await
    }

    /// Starts a stopped keeper on its media and address (H3).
    pub async fn restart(&mut self, keeper: KeeperId) -> io::Result<()> {
        let index = self.index(keeper)?;
        if self.slots[index].running.is_some() || self.slots[index].lost {
            return Err(invalid("the keeper is running or lost"));
        }
        self.boot(index).await
    }

    /// Erases `keeper`'s media and starts a keeper with a new identity and
    /// keys in its place, on its address and zone (H3), enrolled in the
    /// roster. Returns the new ID.
    pub async fn wipe(&mut self, keeper: KeeperId) -> io::Result<KeeperId> {
        let index = self.index(keeper)?;
        if self.slots[index].running.is_some() {
            self.stop(keeper).await?;
        }
        std::fs::remove_dir_all(self.slot_dir(keeper))?;
        if let Backend::Memory(nodes) = &self.backend {
            nodes.keepers.lock().remove(&keeper);
        }
        let slot = &mut self.slots[index];
        slot.generation += 1;
        slot.lost = false;
        slot.id = KeeperId(derive_id(
            self.options.seed,
            &format!("keeper/{index}/{}", slot.generation),
        ));
        let id = slot.id;
        self.boot(index).await?;
        self.save_state()?;
        if self.anchor.is_some() {
            self.enroll(id).await?;
        }
        Ok(id)
    }

    /// Loses `keepers` for good: stopped with their media erased. Survivors
    /// keep their stored certified heads (H9).
    pub async fn lose(&mut self, keepers: &[KeeperId]) -> io::Result<()> {
        for &keeper in keepers {
            let index = self.index(keeper)?;
            if self.slots[index].running.is_some() {
                self.stop(keeper).await?;
            }
            std::fs::remove_dir_all(self.data_directory(keeper))?;
            self.slots[index].lost = true;
        }
        self.save_state()
    }

    /// `principal` and `keeper` can no longer reach each other, until
    /// [`Cluster::heal`] (H3).
    pub fn partition(&self, principal: &str, keeper: KeeperId) {
        self.faults
            .partitions
            .lock()
            .insert((principal.to_owned(), keeper));
    }

    /// Ends every partition, slowdown and certification suppression.
    pub fn heal(&self) {
        self.faults.heal();
    }

    /// Delays every call to `keeper` by `delay`, for a lagging member (H3).
    pub fn slow(&self, keeper: KeeperId, delay: Duration) {
        self.faults.slow.lock().insert(keeper, delay);
    }

    /// One repairer pass for `lost` (H3): every stream that names it is
    /// sealed by the harness identity and reconfigured onto a spare, and
    /// stale copies are discarded. The pass does not wait for a stream to be
    /// idle, so it acts at once.
    pub async fn repair_now(&self, lost: KeeperId) -> io::Result<Report> {
        let transport = self.transport(HARNESS_PRINCIPAL)?;
        let writer = self.journal(HARNESS_PRINCIPAL)?;
        let repairer = Repairer::new(transport, writer, self.ids(), Duration::ZERO);
        Ok(repairer.repair(lost, &[]).await)
    }

    /// One repairer pass that restores every damaged record a keeper lists
    /// from another member.
    pub async fn restore_now(&self) -> io::Result<Restorations> {
        let transport = self.transport(HARNESS_PRINCIPAL)?;
        let writer = self.journal(HARNESS_PRINCIPAL)?;
        let repairer = Repairer::new(transport, writer, self.ids(), Duration::ZERO);
        Ok(repairer.restore_damaged(&[]).await)
    }

    /// One unpaced scrub pass on the in-memory `keeper` now, returning its
    /// findings. Each damaged committed record it finds is listed by
    /// `Damaged` until it is restored.
    pub async fn scrub_now(&self, keeper: KeeperId) -> io::Result<u64> {
        let Backend::Memory(nodes) = &self.backend else {
            return Err(invalid("scrub_now needs the in-memory cluster"));
        };
        let keeper = nodes
            .keepers
            .lock()
            .get(&keeper)
            .and_then(|node| node.keeper.clone())
            .ok_or_else(|| invalid("the keeper is not running"))?;
        keeper.scrub_now().await
    }

    /// Takes `stream` over with the harness identity at a fresh epoch, so
    /// its active writer sees one `Fenced`, then reconfigures the first
    /// member that a roster spare can replace onto it, and returns that
    /// epoch (H3).
    pub async fn move_stream(&self, stream: StreamId) -> io::Result<Epoch> {
        let mover = self.journal(HARNESS_PRINCIPAL)?;
        let epoch = self.next_epoch(stream).await?;
        mover.seal(stream, epoch).await.map_err(journal_error)?;
        for member in mover.ensemble(stream).await.map_err(journal_error)? {
            match mover
                .reconfigure_lost(stream, member)
                .await
                .map_err(journal_error)?
            {
                Reconfiguration::Reconfigured => return Ok(epoch),
                Reconfiguration::Degraded => continue,
                Reconfiguration::Lost => break,
            }
        }
        Err(io::Error::other("no spare can take a member of the stream"))
    }

    /// An epoch above every promise a reachable keeper holds for `stream`.
    async fn next_epoch(&self, stream: StreamId) -> io::Result<Epoch> {
        let transport = self.transport(HARNESS_PRINCIPAL)?;
        let mut highest = 0;
        for slot in self.slots.iter().filter(|slot| slot.running.is_some()) {
            let request = Request::Check {
                stream,
                epoch: Epoch(0),
            };
            if let Ok(Reply::Checked(view)) = transport.call(slot.id, request).await
                && let Some((epoch, _, _)) = view.promised
            {
                highest = highest.max(epoch.0);
            }
        }
        Ok(Epoch(highest + 1))
    }

    /// Read one keeper's accepted and published positions for a fault assertion.
    pub async fn keeper_frontiers(&self, keeper: KeeperId, stream: StreamId) -> io::Result<(Lsn, Lsn)> {
        let reply = self.transport(HARNESS_PRINCIPAL)?
            .call(keeper, Request::Check { stream, epoch: Epoch(0) }).await
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        match reply {
            Reply::Checked(view) => Ok((view.tail, view.head)),
            other => Err(io::Error::other(format!("unexpected keeper reply: {other:?}"))),
        }
    }

    /// Persist one recovery promise without starting the rest of the election.
    pub async fn prepare_recovery_ballot(&self, principal: &str, keeper: KeeperId, stream: StreamId, ballot: Epoch, proposal: u128) -> io::Result<()> {
        let transport = self.transport(principal)?;
        let check = Request::Check { stream, epoch: Epoch(0) };
        let reply = transport.call(keeper, check).await.map_err(|error| io::Error::other(format!("{error:?}")))?;
        let Reply::Checked(view) = reply else { return Err(invalid("test voter did not report its chain head")); };
        let prepare = Request::Prepare { stream, epoch: ballot, proposal, chain_head: view.chain_head, certified: None };
        match transport.call(keeper, prepare).await.map_err(|error| io::Error::other(format!("{error:?}")))? {
            Reply::Sealed { .. } => Ok(()),
            _ => Err(invalid("test voter refused the recovery promise")),
        }
    }

    /// Drop publication above `through` on this route until the next `heal`.
    pub fn hold_publication(&self, principal: &str, keeper: KeeperId, stream: StreamId, through: Lsn) {
        self.faults.held_publication.lock().insert(
            (principal.to_owned(), keeper, stream),
            through,
        );
    }

    pub fn hold_authority_publication(&self, principal: &str, keeper: KeeperId, stream: StreamId, through: LinkIndex) {
        self.faults.held_authority.lock().insert((principal.to_owned(), keeper, stream), through);
    }

    /// Stops every journal of this cluster from piggybacking `stream`'s
    /// certified heads, then commits `n` single-record appends as the
    /// harness identity: survivors then hold `n` acknowledged commits after
    /// their stored certified head (H9). Returns the last LSN.
    /// [`Cluster::heal`] resumes certification.
    pub async fn uncertified_tail(&self, stream: StreamId, n: u64) -> io::Result<Lsn> {
        self.faults.uncertified.lock().insert(stream);
        let writer = self.journal(HARNESS_PRINCIPAL)?;
        let epoch = self.next_epoch(stream).await?;
        let mut last = writer.seal(stream, epoch).await.map_err(journal_error)?;
        for i in 0..n {
            let record = Bytes::from(format!("uncertified {i}"));
            last = writer
                .append(stream, epoch, Lsn(last.0 + 1), vec![record])
                .await
                .map_err(journal_error)?;
        }
        Ok(last)
    }

    /// Writes an invalid certified head into `keeper`'s stored view of
    /// `stream`, as a forged piggyback would (H9). The keeper restarts if it
    /// was running.
    pub async fn forge_certified_head(
        &mut self,
        keeper: KeeperId,
        stream: StreamId,
    ) -> io::Result<()> {
        let index = self.index(keeper)?;
        let running = self.slots[index].running.is_some();
        if running {
            self.stop(keeper).await?;
        }
        let data = self.data_directory(keeper);
        tokio::task::spawn_blocking(move || {
            keeper::offline::forge_certified(&data, keeper, stream)
        })
        .await
        .map_err(io::Error::other)??;
        if running {
            self.boot(index).await?;
        }
        Ok(())
    }

    /// Gives `keeper` a new newest history key, keeping the old ones,
    /// restarts it and re-enrolls it in the roster under that key. Writers
    /// then rotate the member key of each stream it serves
    /// (`rotate_authentication_key` before).
    pub async fn rotate_key(&mut self, keeper: KeeperId) -> io::Result<()> {
        let index = self.index(keeper)?;
        if self.slots[index].running.is_some() {
            self.stop(keeper).await?;
        }
        let number = self.history_keys(keeper)?.len();
        self.new_history_key(keeper, number)?;
        self.boot(index).await?;
        if self.anchor.is_some() {
            self.enroll(keeper).await?;
        }
        Ok(())
    }

    /// The SHA-256 of the receiver certificate the test clock authorizes,
    /// for building `TimedOriginal`s on a timed cluster (H4).
    pub fn receiver_certificate_sha256(&self) -> Option<[u8; 32]> {
        self.clock.as_ref().map(|clock| clock.certificate)
    }

    /// Moves every keeper's timed clock by `micros` (H4).
    pub fn shift_timed_clock(&self, micros: i64) {
        if let Some(clock) = &self.clock {
            clock.offset.fetch_add(micros, Ordering::SeqCst);
        }
    }

    /// Makes the next stage sample land on its original's cutoff, so that
    /// stage misses it (H4).
    pub fn late_sample(&self) {
        if let Some(clock) = &self.clock {
            clock.late.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The anchor of an independent journal: another journal ID and keys
    /// shared with no cluster (H5).
    pub fn foreign_anchor(&self) -> Anchor {
        let member = |zone: &str| {
            let (signer, _) = Signer::generate();
            Enrolled {
                member: Member {
                    keeper: KeeperId(uuid::Uuid::new_v4().as_u128()),
                    key: signer.public_key(),
                    attestation: None,
                },
                zone: zone.to_owned(),
            }
        };
        Anchor::new(
            journal::new_journal_id(),
            [member("zone-a"), member("zone-b"), member("zone-c")],
        )
        .expect("a valid foreign anchor")
    }

    /// Stops every keeper.
    pub async fn shutdown(&mut self) -> io::Result<()> {
        for keeper in self.ids() {
            let index = self.index(keeper)?;
            if self.slots[index].running.is_some() {
                self.stop(keeper).await?;
            }
        }
        Ok(())
    }

    fn state_file(&self) -> PathBuf {
        self.root.path().join("cluster.json")
    }

    fn save_state(&self) -> io::Result<()> {
        let slots: Vec<_> = self
            .slots
            .iter()
            .map(|slot| {
                serde_json::json!({
                    "keeper": uuid::Uuid::from_u128(slot.id.0),
                    "zone": slot.zone,
                    "address": slot.address,
                    "metrics": slot.metrics,
                    "generation": slot.generation,
                    "lost": slot.lost,
                })
            })
            .collect();
        let json = serde_json::json!({ "keepers": slots });
        std::fs::write(self.state_file(), serde_json::to_vec_pretty(&json)?)?;
        std::fs::write(self.root.path().join("url"), self.url() + "\n")
    }

    fn load_state(&self) -> io::Result<Option<Vec<Slot>>> {
        let bytes = match std::fs::read(self.state_file()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let json: serde_json::Value = serde_json::from_slice(&bytes)?;
        let slots = json["keepers"]
            .as_array()
            .ok_or_else(|| invalid("malformed cluster.json"))?
            .iter()
            .map(|slot| {
                let keeper: uuid::Uuid = serde_json::from_value(slot["keeper"].clone())?;
                Ok(Slot {
                    id: KeeperId(keeper.as_u128()),
                    zone: serde_json::from_value(slot["zone"].clone())?,
                    address: serde_json::from_value(slot["address"].clone())?,
                    metrics: serde_json::from_value(slot["metrics"].clone())?,
                    generation: serde_json::from_value(slot["generation"].clone())?,
                    lost: serde_json::from_value(slot["lost"].clone())?,
                    running: None,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Some(slots))
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        for slot in &self.slots {
            match &slot.running {
                Some(Running::Tls { stop, .. }) => stop.cancel(),
                Some(Running::Memory(Some(task))) => task.abort(),
                Some(Running::Memory(None)) | None => {}
            }
        }
    }
}

/// A signed-history value whose authentication a test breaks (H5).
pub trait Tamper {
    fn tamper(&mut self);
}

impl Tamper for Cut {
    fn tamper(&mut self) {
        self.root[0] ^= 1;
    }
}

impl Tamper for Archive {
    fn tamper(&mut self) {
        self.cut.root[0] ^= 1;
    }
}

impl Tamper for Inclusion {
    fn tamper(&mut self) {
        self.leaf.payload_sha256[0] ^= 1;
    }
}

/// Breaks `value` so that it no longer verifies against its anchor (H5).
pub fn tamper<T: Tamper>(value: &mut T) {
    value.tamper();
}

fn valid_principal(principal: &str) -> bool {
    principal
        .strip_prefix("urn:logkeeper:client:")
        .is_some_and(|name| !name.is_empty())
}

async fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    let mut attempts = 0;
    loop {
        match TcpListener::bind(address).await {
            Ok(listener) => return Ok(listener),
            Err(error) if attempts < 50 && error.kind() == io::ErrorKind::AddrInUse => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Waits until no keeper holds `data`'s lock: its WAL thread has stopped.
async fn released(data: &Path) -> io::Result<()> {
    let path = data.join("LOCK");
    let deadline = tokio::time::Instant::now() + RELEASE_DEADLINE;
    loop {
        let file = match std::fs::OpenOptions::new().write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if fs2::FileExt::try_lock_exclusive(&file).is_ok() {
            let _ = fs2::FileExt::unlock(&file);
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the stopped keeper still holds its media",
            ));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn journal_error(error: journal_contract::JournalError) -> io::Error {
    io::Error::other(format!("{error:?}"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
