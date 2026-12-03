//! Mount the same kernel keeper behind the two fixture transports.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use bytes::Bytes;
use journal_contract::{BoxFuture, Identity, Lsn, StreamId};
use journal_history::{
    Digest, KeeperId, Signer,
    attest::{Anchor, RosterEntry},
    kernel::IdentityId,
    stamp::Stamp,
};
use parking_lot::{Mutex, RwLock};
use tokio::{net::TcpListener, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

use super::{
    clock::StampClock,
    faults::Faults,
    media::{Media, Slot},
    options::Principals,
    socket::{self, Endpoint, Roles, Routes},
};
use crate::stream::{
    journal::sign_possession,
    keeper::{
        engine::{Caller, HistoryKeys, KernelKeeper, KernelKeeperConfig, Outputs},
        kernel::IdentityClass,
    },
    kwire::{Certified, Reply, Request, Transport, TransportError, codec},
    stamp::issue_stamp,
    testing::{dst::Io, pki::Pki},
    transport::{Credentials, identity_id, valid_client_uri},
    writer::session::NetworkAuthority,
};

type Endpoints = Arc<RwLock<HashMap<KeeperId, Endpoint>>>;
type SyncedRecords = Arc<RwLock<HashMap<(KeeperId, StreamId), Vec<(Lsn, Bytes)>>>>;

pub(super) struct Backend {
    pki: Option<Mutex<Pki>>,
    credential_root: PathBuf,
    roles: Roles,
    routes: Routes,
    endpoints: Endpoints,
    keepers: HashMap<KeeperId, Running>,
    clocks: HashMap<KeeperId, Arc<StampClock>>,
    faults: Arc<Faults>,
    scheduled: Option<Io>,
    clock_origin: Instant,
    synced: Option<SyncedRecords>,
}

struct Running {
    keeper: Option<KernelKeeper>,
    engine: Option<JoinHandle<io::Result<()>>>,
    shutdown: CancellationToken,
    server: Option<JoinHandle<io::Result<()>>>,
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.routes.write().clear();
        self.endpoints.write().clear();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Backend {
    pub(super) fn new(
        media: &Media,
        using_tls: bool,
        principals: &Principals,
        faults: Arc<Faults>,
        scheduled: Option<Io>,
    ) -> io::Result<Self> {
        let pki = using_tls
            .then(|| Pki::open(&media.path().join("pki")).map(Mutex::new))
            .transpose()?;
        let mut roles = HashMap::new();
        for (class, names) in [
            (IdentityClass::Client, &principals.clients),
            (IdentityClass::Writer, &principals.writers),
            (IdentityClass::Repairer, &principals.repairers),
        ] {
            for name in names {
                if !valid_client_uri(name) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "expected a named client identity",
                    ));
                }
                let previous = roles.insert(name.clone(), class);
                if previous == Some(IdentityClass::Writer) && class == IdentityClass::Repairer {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "a principal cannot be both writer and repairer",
                    ));
                }
            }
        }
        Ok(Self {
            pki,
            credential_root: media.path().join("clients"),
            roles: Arc::new(roles),
            routes: Arc::default(),
            endpoints: Arc::default(),
            keepers: HashMap::new(),
            clocks: HashMap::new(),
            faults,
            synced: scheduled.as_ref().map(|_| Arc::default()),
            scheduled,
            clock_origin: Instant::now(),
        })
    }

    pub(super) async fn boot(
        &mut self,
        media: &Media,
        slot: &mut Slot,
        enrollment: RosterEntry,
    ) -> io::Result<()> {
        if self.running(slot.keeper) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "keeper is already running",
            ));
        }
        let bind = if let Some(pki) = &self.pki {
            let credentials = pki
                .lock()
                .kernel_keeper(slot.keeper, &slot.identity(media).join("tls"))?;
            let (acceptor, tls_key) = socket::acceptor(slot.keeper, &credentials)?;
            let listener = TcpListener::bind(slot.address).await?;
            slot.address = listener.local_addr()?;
            Some((listener, acceptor, tls_key))
        } else {
            None
        };
        let clock = enrollment.attestation.map(|_| {
            self.clocks
                .entry(slot.keeper)
                .or_insert_with(|| {
                    Arc::new(if self.scheduled.is_some() {
                        StampClock::scheduled(self.clock_origin)
                    } else {
                        StampClock::default()
                    })
                })
                .clone()
        });
        let config = KernelKeeperConfig {
            keeper: slot.keeper,
            key: enrollment.member.key,
            reserve_bytes: 0,
        };
        let tls_key = bind.as_ref().map_or(&[][..], |(_, _, key)| key.as_slice());
        let outputs = Arc::new(FixtureOutputs::open(
            media.clone(),
            enrollment,
            &slot.history_keys(media)?,
            tls_key,
            clock.map(|clock| (clock, slot.attestation_key(media))),
            self.faults.clone(),
            self.synced.clone(),
        )?);
        let identity = slot.identity(media);
        let data = slot.data(media);
        let registered = slot.enrolled || identity.join("store_id").try_exists()?;
        let (keeper, engine) = match (registered, self.scheduled.clone()) {
            (true, Some(io)) => {
                KernelKeeper::reopen_scheduled(&identity, &data, config, outputs, io).await?
            }
            (false, Some(io)) => {
                KernelKeeper::enroll_scheduled(&identity, &data, config, outputs, io).await?
            }
            (true, None) => KernelKeeper::reopen(&identity, &data, config, outputs).await?,
            (false, None) => KernelKeeper::enroll(&identity, &data, config, outputs).await?,
        };
        slot.enrolled = true;
        let shutdown = CancellationToken::new();
        let endpoint: Endpoint = {
            let keeper = keeper.clone();
            let shutdown = shutdown.clone();
            Arc::new(move |identity, class, request| {
                let keeper = keeper.clone();
                let shutdown = shutdown.clone();
                Box::pin(async move {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => Err(TransportError::Unreachable),
                        reply = keeper.call(Caller { identity, class }, request) => reply,
                    }
                })
            })
        };
        let server = bind.map(|(listener, acceptor, _)| {
            self.routes.write().insert(slot.keeper, slot.address);
            tokio::spawn(socket::serve(
                listener,
                acceptor,
                self.roles.clone(),
                endpoint.clone(),
                shutdown.clone(),
            ))
        });
        self.endpoints.write().insert(slot.keeper, endpoint);
        self.keepers.insert(
            slot.keeper,
            Running {
                keeper: Some(keeper),
                engine: Some(engine),
                shutdown,
                server,
            },
        );
        Ok(())
    }

    pub(super) fn running(&self, keeper: KeeperId) -> bool {
        self.keepers.contains_key(&keeper)
    }

    pub(super) async fn stop(&mut self, keeper: KeeperId) -> io::Result<()> {
        self.endpoints.write().remove(&keeper);
        self.routes.write().remove(&keeper);
        let Some(mut running) = self.keepers.remove(&keeper) else {
            return Ok(());
        };
        running.shutdown.cancel();
        drop(running.keeper.take());
        let server = match running.server.take() {
            Some(server) => server
                .await
                .map_err(io::Error::other)
                .and_then(|result| result),
            None => Ok(()),
        };
        let engine = running.engine.take().expect("mounted kernel engine");
        let stopped = engine.await.map_err(io::Error::other)?;
        server.and(stopped)
    }

    pub(super) fn remove(&mut self, keeper: KeeperId) {
        self.clocks.remove(&keeper);
        if let Some(synced) = &self.synced {
            synced.write().retain(|(member, _), _| *member != keeper);
        }
    }

    pub(super) fn synced_records_at(
        &self,
        stream: StreamId,
        at: Lsn,
    ) -> io::Result<HashMap<KeeperId, Bytes>> {
        let records = self.synced.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "synced records require a scheduled cluster",
            )
        })?;
        Ok(records
            .read()
            .iter()
            .filter_map(|(&(keeper, stored_stream), accepted)| {
                if stored_stream != stream {
                    return None;
                }
                let index = accepted
                    .binary_search_by_key(&at, |(position, _)| *position)
                    .ok()?;
                Some((keeper, accepted[index].1.clone()))
            })
            .collect())
    }

    pub(super) fn address(&self, slot: &Slot) -> String {
        if self.pki.is_some() {
            slot.address.to_string()
        } else {
            "in-memory".to_owned()
        }
    }

    pub(super) fn credentials(&self, principal: &str) -> io::Result<Credentials> {
        self.role(principal)?;
        let pki = self.pki.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "socketless cluster has no TLS credentials",
            )
        })?;
        let identity = identity_id(&Identity::from(principal));
        let directory = self.credential_root.join(
            identity
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        );
        pki.lock().client(principal, &directory)
    }

    pub(super) fn transport(&self, principal: &str) -> io::Result<Arc<dyn Transport>> {
        let class = self.role(principal)?;
        if self.pki.is_some() {
            let credentials = self.credentials(principal)?;
            return Ok(Arc::new(socket::Client::open(
                &credentials,
                self.routes.clone(),
            )?));
        }
        let identity = identity_id(&Identity::from(principal));
        Ok(Arc::new(Memory {
            identity,
            class,
            endpoints: self.endpoints.clone(),
        }))
    }

    pub(super) fn proofs(
        &self,
        anchor: Arc<Anchor>,
        transport: Arc<dyn Transport>,
    ) -> Arc<NetworkAuthority> {
        let endpoints = self.endpoints.clone();
        Arc::new(NetworkAuthority::new(anchor, transport, move || {
            let mut ids: Vec<_> = endpoints.read().keys().copied().collect();
            ids.sort_unstable();
            ids
        }))
    }

    pub(super) fn clock(&self, keeper: KeeperId) -> io::Result<&StampClock> {
        self.clocks
            .get(&keeper)
            .map(Arc::as_ref)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "keeper has no stamp clock"))
    }

    fn role(&self, principal: &str) -> io::Result<IdentityClass> {
        self.roles.get(principal).copied().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "principal is outside the fixture ACL",
            )
        })
    }
}

struct FixtureOutputs {
    // The engine owns its media until it finishes any outstanding WAL work.
    _media: Media,
    enrollment: RosterEntry,
    keys: HistoryKeys,
    stamp: Option<(Arc<StampClock>, Signer)>,
    faults: Arc<Faults>,
    synced: Option<SyncedRecords>,
}

impl FixtureOutputs {
    fn open(
        media: Media,
        enrollment: RosterEntry,
        history_paths: &[PathBuf],
        tls_key: &[u8],
        clock: Option<(Arc<StampClock>, PathBuf)>,
        faults: Arc<Faults>,
        synced: Option<SyncedRecords>,
    ) -> io::Result<Self> {
        let keys = HistoryKeys::open(history_paths, tls_key)?;
        let stamp = clock
            .map(|(clock, path)| read_signer(&path).map(|key| (clock, key)))
            .transpose()?;
        if enrollment.member.key != keys.newest().public_key()
            || enrollment.attestation != stamp.as_ref().map(|(_, key)| key.public_key())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the enrolled keys differ from the mounted keys",
            ));
        }
        Ok(Self {
            _media: media,
            enrollment,
            keys,
            stamp,
            faults,
            synced,
        })
    }
}

impl Outputs for FixtureOutputs {
    fn stamp(&self, challenge: Digest) -> Option<Stamp> {
        let (clock, signer) = self.stamp.as_ref()?;
        issue_stamp(
            self.enrollment.member.keeper,
            challenge,
            clock.bounds()?,
            |message| Some(signer.sign(message)),
        )
    }

    fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])> {
        let possession = sign_possession(self.enrollment.member.keeper, self.keys.newest());
        Some((self.enrollment.clone(), possession))
    }

    fn history_keys(&self) -> Option<&HistoryKeys> {
        Some(&self.keys)
    }

    fn allow_store(&self, stream: StreamId, attachment: &Certified) -> bool {
        self.faults
            .allow_store(stream, Lsn(attachment.head.statement.size))
    }

    fn capture_synced_media(&self) -> bool {
        self.synced.is_some()
    }

    fn synced_records(&self, stream: StreamId, records: Vec<(Lsn, Bytes)>) {
        if let Some(synced) = &self.synced {
            synced
                .write()
                .insert((self.enrollment.member.keeper, stream), records);
        }
    }
}

fn read_signer(path: &Path) -> io::Result<Signer> {
    Signer::from_pkcs8(&fs::read(path)?).map_err(io::Error::other)
}

struct Memory {
    identity: IdentityId,
    class: IdentityClass,
    endpoints: Endpoints,
}

impl Transport for Memory {
    fn identity_id(&self) -> IdentityId {
        self.identity
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let endpoint = self
                .endpoints
                .read()
                .get(&keeper)
                .cloned()
                .ok_or(TransportError::Unreachable)?;
            let mut frames = Vec::new();
            codec::write_request(&mut frames, &request)
                .await
                .map_err(wire_error)?;
            let request = codec::read_request(&mut frames.as_slice())
                .await
                .map_err(wire_error)?;
            let reply = endpoint(self.identity, self.class, request).await?;
            frames.clear();
            codec::write_reply(&mut frames, &reply)
                .await
                .map_err(wire_error)?;
            codec::read_reply(&mut frames.as_slice())
                .await
                .map_err(wire_error)
        })
    }
}

fn wire_error(error: io::Error) -> TransportError {
    TransportError::Protocol(error.to_string())
}
