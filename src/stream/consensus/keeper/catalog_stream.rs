//! The replicated catalog: a consensus stream of its own, hosted on the three
//! `catalog_voters` in distinct failure domains.
//!
//! Its genesis comes from configuration, so it needs no catalog to exist.
//! Only its leader appends, as a fixed internal writer, each record at exactly
//! head + 1, so a lost race is a conflict and the next attempt re-reads. Each
//! replica folds the applied records into the entries the single-keeper
//! catalog keeps, with the same rules.
//!
//! - Any replica answers a lookup that its fold finds. Its fold may lag the
//!   leader, but a genesis never changes and contacts are only hints. Only
//!   the leader, after a read barrier, answers that a stream is unknown.
//! - Claims and stages go to the leader, which takes a read barrier and
//!   catches its fold up first. A follower answers with its leader.
//! - The configured `catalog` keeper seeds the stream once, as its leader:
//!   a checkpoint of its single-keeper catalog, which may be empty, then a
//!   `Seeded` marker. Until then the catalog refuses claims, stages and
//!   negative lookups. Another leader hands leadership to the seeder.
//! - When more than `COMPACT_AFTER` records follow the last checkpoint, the
//!   leader appends a checkpoint of every entry and trims what precedes it.
//!   A replica whose next record was trimmed folds again from the floor,
//!   which is always the first record of a complete checkpoint.
//! - Catalog signing history is archived on the shared proof mount before
//!   the leader trims it. A checkpoint retains the genesis and archive head.
//! - The stream is never parked or deleted. Repair replaces its voters like
//!   any stream's, and its own entry records the staged move.


use std::{
    collections::BTreeMap,
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use crate::stream::consensus::legacy::{Epoch, JournalError, Lsn, StreamId};
use openraft::{
    ServerState,
    async_runtime::WatchReceiver,
    errors::{InitializeError, RaftError},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{Mutex, MutexGuard},
    time::Instant,
};
use uuid::Uuid;

use super::authenticated::{Authority as SigningAuthority, authentication_reply};
use super::{AuthenticationPeerRequest, AuthenticationRequest};
use super::{Engine, Group, REQUEST_TIMEOUT, Reply, Request, failure, invalid};
use crate::stream::consensus::CLUSTER_VERSION_AUTHENTICATED;
use crate::stream::consensus::Voters;
use crate::stream::consensus::authenticated::{
    CatalogAuthority, CatalogHistory, QuorumSignature, SignedAuthority, SignedStreamAuthority,
    StreamAuthority, VoterKeys,
};
use crate::stream::consensus::{
    Fence, Genesis, MAX_RECORD, MAX_RECORDS_PER_PAGE, Stage, authority, catalog, decisions, decode,
    encode,
    state::{Command, Outcome},
    storage::CatalogEntry,
};

/// The catalog stream's reserved ID.
pub(in crate::stream::consensus) use crate::stream::consensus::CATALOG_STREAM as STREAM;
const FENCE: Fence = Fence {
    epoch: Epoch(1),
    writer: Uuid::from_u128(0x6361_7461_6c6f_672d_7772_6974_6572_0001),
};
const OWNER: &str = "urn:logkeeper:internal:catalog";
const QUOTA_BYTES: u64 = 1 << 30;
const PART_BYTES: usize = 1 << 20;
/// Records after the last checkpoint that trigger compaction.
#[cfg(not(test))]
const COMPACT_AFTER: u64 = 1024;
#[cfg(test)]
pub(super) const COMPACT_AFTER: u64 = 16;
#[cfg(not(test))]
const TEND_INTERVAL: Duration = Duration::from_secs(1);
#[cfg(test)]
const TEND_INTERVAL: Duration = Duration::from_millis(100);
const ATTEMPT: Duration = Duration::from_secs(2);
/// Keeper records per checkpoint record.
const KEEPERS_PER_RECORD: usize = 64;
const STREAM_AUTHORITIES_PER_RECORD: usize = 256;

/// The authentication state a compaction rewrites after its checkpoint.
struct RetainedAuthentication {
    history: CatalogHistory,
    pending: Option<CatalogAuthority>,
    streams: Vec<SignedStreamAuthority>,
    pending_stream: Option<StreamAuthority>,
}

impl RetainedAuthentication {
    fn records(self) -> Vec<CatalogRecord> {
        let mut records = vec![CatalogRecord::AuthenticationGenesis(self.history.genesis)];
        records.extend(self.history.transitions.into_iter().map(CatalogRecord::AuthenticationCertified));
        records.extend(self.pending.map(CatalogRecord::AuthenticationPending));
        records.extend(
            self.streams
                .chunks(STREAM_AUTHORITIES_PER_RECORD)
                .map(|part| CatalogRecord::StreamAuthorities(part.to_vec())),
        );
        records.extend(self.pending_stream.map(CatalogRecord::StreamAuthorityPending));
        records
    }
}

#[cfg(test)]
pub(in crate::stream::consensus) fn trace_catalog_change(
    payload: &[u8],
) -> Option<authority::Change> {
    match crate::stream::consensus::decode(payload).expect("applied catalog record") {
        CatalogRecord::Authority(change) => Some(change),
        _ => None,
    }
}

#[derive(Serialize, Deserialize)]
enum CatalogRecord {
    Claim(Genesis),
    Stage(Stage),
    Contacts(StreamId, Vec<Uuid>),
    /// Entries as they stood when the checkpoint was taken. A checkpoint
    /// may span several records, each of which replaces the entries it holds.
    Checkpoint(Vec<CatalogEntry>),
    /// The seed checkpoint is complete.
    Seeded,
    /// Advances the finalized cluster feature level monotonically. Only
    /// appended once finalized past V1, so N-1 binaries can read the catalog
    /// stream before finalize.
    ClusterVersion(u32),
    /// A change to the configuration authority's keeper records. Only
    /// appended once `CLUSTER_VERSION_LEASES` is finalized.
    Authority(authority::Change),
    /// Keeper records as they stood when a checkpoint was taken; each
    /// replaces the records it holds. Only appended with leases finalized.
    Keepers(Vec<(Uuid, authority::KeeperRecord)>),
    /// The latest recovery of each stream, as a checkpoint held them.
    Recoveries(Vec<authority::RecoveryRecord>),
    AuthenticationGenesis(CatalogAuthority),
    AuthenticationPending(CatalogAuthority),
    AuthenticationCertified(SignedAuthority),
    /// A stream roster revision awaiting the catalog roster's signatures.
    StreamAuthorityPending(StreamAuthority),
    /// Certified stream roster revisions, in order within each stream.
    StreamAuthorities(Vec<SignedStreamAuthority>),
}

struct Fold {
    entries: BTreeMap<StreamId, CatalogEntry>,
    next: Lsn,
    /// Records applied since the last checkpoint record.
    tail: u64,
    seeded: bool,
    cluster_version: u32,
    authority: authority::Records,
    authentication: Option<CatalogHistory>,
    pending_authentication: Option<CatalogAuthority>,
    /// Each authenticated stream's certified roster chain.
    stream_authorities: BTreeMap<StreamId, Vec<SignedStreamAuthority>>,
    pending_stream_authority: Option<StreamAuthority>,
}

impl Fold {
    fn new(genesis: &Genesis, next: Lsn) -> Self {
        let own = CatalogEntry {
            genesis: genesis.clone(),
            contacts: genesis.voters.into_iter().collect(),
            staged: None,
        };
        Self {
            entries: BTreeMap::from([(STREAM, own)]),
            next,
            tail: 0,
            // Only compaction trims, and it follows the seed.
            seeded: next > Lsn(1),
            cluster_version: crate::stream::consensus::CLUSTER_VERSION_V1,
            authority: authority::Records::default(),
            authentication: None,
            pending_authentication: None,
            stream_authorities: BTreeMap::new(),
            pending_stream_authority: None,
        }
    }

    fn enforced(&self) -> bool {
        self.cluster_version >= crate::stream::consensus::CLUSTER_VERSION_LEASES
    }

    /// Applies one record by the single-keeper catalog's rules: the first
    /// claim wins, and a stage or contacts need an entry.
    fn apply(&mut self, record: CatalogRecord) -> Result<(), JournalError> {
        self.tail += 1;
        match record {
            CatalogRecord::Claim(genesis) => {
                self.entries
                    .entry(genesis.stream)
                    .or_insert_with(|| CatalogEntry {
                        contacts: genesis.voters.into_iter().collect(),
                        genesis,
                        staged: None,
                    });
            }
            CatalogRecord::Stage(stage) => {
                if let Some(entry) = self.entries.get_mut(&stage.stream) {
                    entry.staged = Some(stage);
                    entry.contacts = entry.ordered_contacts().into_iter().collect();
                }
            }
            CatalogRecord::Contacts(stream, contacts) => {
                if let Some(entry) = self.entries.get_mut(&stream) {
                    entry.contacts.extend(contacts);
                    entry.contacts = entry.ordered_contacts().into_iter().collect();
                }
            }
            CatalogRecord::Checkpoint(entries) => {
                self.tail = 0;
                for entry in entries {
                    self.entries.insert(entry.genesis.stream, entry);
                }
            }
            CatalogRecord::Seeded => self.seeded = true,
            CatalogRecord::ClusterVersion(version) => {
                self.cluster_version = self.cluster_version.max(version);
            }
            CatalogRecord::Authority(change) => {
                // A recovery installs its membership with its fence.
                if let authority::Change::Recover { stage, .. } = &change
                    && let Some(entry) = self.entries.get_mut(&stage.stream)
                {
                    entry.staged = Some(stage.clone());
                    entry.contacts = entry.ordered_contacts().into_iter().collect();
                }
                self.authority.apply(&change);
            }
            CatalogRecord::Keepers(records) => {
                self.authority.keepers.extend(records);
            }
            CatalogRecord::Recoveries(records) => {
                self.authority
                    .recoveries
                    .extend(records.into_iter().map(|record| (record.stream, record)));
            }
            CatalogRecord::AuthenticationGenesis(genesis) => {
                self.cluster_version = self.cluster_version.max(CLUSTER_VERSION_AUTHENTICATED);
                match &self.authentication {
                    Some(history) if history.genesis == genesis => (),
                    None if genesis.valid()
                        && genesis.revision == 0
                        && genesis.predecessor_sha256.is_none() =>
                    {
                        self.authentication = Some(CatalogHistory {
                            genesis,
                            transitions: Vec::new(),
                        });
                    }
                    _ => return Err(JournalError::Corrupted),
                }
            }
            CatalogRecord::AuthenticationPending(pending) => {
                let previous = self
                    .authentication
                    .as_ref()
                    .ok_or(JournalError::Corrupted)?
                    .latest();
                if !pending.valid()
                    || pending.revision != previous.revision.saturating_add(1)
                    || pending.predecessor_sha256 != Some(previous.digest())
                    || pending.catalog != previous.catalog
                    || self
                        .pending_authentication
                        .as_ref()
                        .is_some_and(|prior| *prior != pending)
                {
                    return Err(JournalError::Corrupted);
                }
                self.pending_authentication = Some(pending);
            }
            CatalogRecord::AuthenticationCertified(certified) => {
                let history = self
                    .authentication
                    .as_mut()
                    .ok_or(JournalError::Corrupted)?;
                if certified.authority.revision <= history.latest().revision {
                    let index = certified
                        .authority
                        .revision
                        .checked_sub(1)
                        .and_then(|index| usize::try_from(index).ok())
                        .ok_or(JournalError::Corrupted)?;
                    if history.transitions.get(index) != Some(&certified) {
                        return Err(JournalError::Corrupted);
                    }
                } else {
                    if certified.verify(history.latest()).is_err() {
                        return Err(JournalError::Corrupted);
                    }
                    if self
                        .pending_authentication
                        .as_ref()
                        .is_some_and(|pending| *pending != certified.authority)
                    {
                        return Err(JournalError::Corrupted);
                    }
                    self.pending_authentication = None;
                    history.transitions.push(certified);
                }
            }
            CatalogRecord::StreamAuthorityPending(pending) => {
                let history = self.authentication.as_ref().ok_or(JournalError::Corrupted)?;
                let chain = self.stream_authorities.get(&pending.stream).map_or(&[][..], Vec::as_slice);
                if !pending.valid()
                    || pending.catalog != history.genesis.catalog
                    || pending.revision != chain.len() as u64
                    || pending.predecessor_sha256 != chain.last().map(|prior| prior.authority.digest())
                    || pending.catalog_sha256 != history.latest().digest()
                    || self.pending_stream_authority.as_ref().is_some_and(|prior| *prior != pending)
                {
                    return Err(JournalError::Corrupted);
                }
                self.pending_stream_authority = Some(pending);
            }
            CatalogRecord::StreamAuthorities(certified) => {
                let history = self.authentication.as_ref().ok_or(JournalError::Corrupted)?;
                for signed in certified {
                    let stream = signed.authority.stream;
                    let chain = self.stream_authorities.entry(stream).or_default();
                    let revision = usize::try_from(signed.authority.revision)
                        .map_err(|_| JournalError::Corrupted)?;
                    if revision < chain.len() {
                        if chain[revision] != signed {
                            return Err(JournalError::Corrupted);
                        }
                        continue;
                    }
                    chain.push(signed);
                    if history.verify_stream(stream, chain).is_err() {
                        return Err(JournalError::Corrupted);
                    }
                    let signed = chain.last().unwrap();
                    if self
                        .pending_stream_authority
                        .as_ref()
                        .is_some_and(|pending| *pending == signed.authority)
                    {
                        self.pending_stream_authority = None;
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) struct CatalogStream {
    genesis: Genesis,
    /// The single-keeper catalog, which seeds this stream.
    seeder: Uuid,
    fold: Mutex<Fold>,
    /// Serializes this keeper's appends.
    writing: Mutex<()>,
    sealed: AtomicBool,
    /// The keeper that last answered a write, tried first.
    leader: parking_lot::Mutex<Option<Uuid>>,
}

impl CatalogStream {
    pub fn matches(&self, genesis: &Genesis) -> bool {
        self.genesis == *genesis
    }

    pub fn new(voters: Voters, seeder: Uuid) -> Self {
        let genesis = Genesis {
            stream: STREAM,
            voters,
            quota_bytes: QUOTA_BYTES,
            immutable: false,
            authenticated: false,
        };
        Self {
            fold: Mutex::new(Fold::new(&genesis, Lsn(1))),
            genesis,
            seeder,
            writing: Mutex::default(),
            sealed: AtomicBool::new(false),
            leader: parking_lot::Mutex::default(),
        }
    }
}

impl CatalogStream {
    /// The configured voters of the catalog stream.
    pub fn voters(&self) -> Voters {
        self.genesis.voters
    }
}

fn found(entry: &CatalogEntry) -> Reply {
    Reply::Catalog(entry.genesis.clone(), entry.ordered_contacts())
}

fn conflict() -> Reply {
    failure(JournalError::Conflict { head: Lsn(0) })
}

fn is_conflict(reply: &Reply) -> bool {
    matches!(
        reply,
        Reply::Decision(Outcome::Refused(JournalError::Conflict { .. }))
    )
}

fn describe(reply: &Reply) -> String {
    match reply {
        Reply::Decision(Outcome::Refused(error)) => format!("{error:?}"),
        Reply::Leader(_) => "leadership moved".into(),
        _ => "unexpected reply".into(),
    }
}

/// Splits entries into checkpoint records of about `PART_BYTES`.
fn parts(entries: Vec<CatalogEntry>) -> io::Result<Vec<Vec<CatalogEntry>>> {
    let mut parts = vec![Vec::new()];
    let mut bytes = 0;
    for entry in entries {
        let size = encode(&entry)?.len();
        if bytes + size > PART_BYTES && !parts.last().unwrap().is_empty() {
            parts.push(Vec::new());
            bytes = 0;
        }
        bytes += size;
        parts.last_mut().unwrap().push(entry);
    }
    Ok(parts)
}

impl Engine {
    fn catalog_stream(&self) -> io::Result<&CatalogStream> {
        self.catalog_stream
            .as_ref()
            .ok_or_else(|| invalid("keeper has no replicated catalog"))
    }

    /// The catalog's voters as this keeper knows them: the finalized
    /// membership of its catalog replica, which counts a catalog grown from
    /// three to five; the configured genesis without one; one for a single
    /// catalog keeper.
    pub(super) async fn catalog_voter_count(&self) -> usize {
        let Some(catalog) = &self.catalog_stream else {
            return 1;
        };
        self.catalog_group()
            .await
            .and_then(|group| group.state.finalized())
            .map_or(catalog.genesis.voters.len(), |configuration| {
                configuration.voters.len()
            })
    }

    async fn catalog_group(&self) -> Option<std::sync::Arc<Group>> {
        self.groups.lock().await.get(&STREAM).cloned()
    }

    /// Answers a catalog request from this keeper's replica.
    pub(super) async fn serve_catalog_stream(&self, request: Request) -> io::Result<Reply> {
        self.require_media()?;
        let catalog = self.catalog_stream()?;
        let Some(group) = self.catalog_group().await else {
            return Ok(Reply::Leader(None));
        };
        match request {
            Request::Claim(genesis) => self.claim_replicated(catalog, &group, genesis).await,
            Request::Locate(stream) => self.locate_replicated(catalog, &group, stream).await,
            Request::Stage(stage) => self.stage_replicated(catalog, &group, stage).await,
            Request::Staging(stream) => self.staged_replicated(catalog, &group, stream).await,
            Request::ClusterVersion => self.cluster_version_replicated(catalog, &group).await,
            Request::FinalizeVersion(target) => {
                self.finalize_version_replicated(catalog, &group, target)
                    .await
            }
            Request::Authentication {
                request: AuthenticationRequest::History { from },
                ..
            } => Ok(self.catalog_history_page(catalog, &group, from).await),
            Request::Authentication {
                request: AuthenticationRequest::StreamAuthority { stream },
                ..
            } => Ok(self.stream_authority_chain(catalog, &group, stream).await),
            Request::AuthenticationPeer(AuthenticationPeerRequest::Authority {
                stream,
                configuration,
            }) => Ok(self
                .ensure_stream_authority(catalog, &group, stream, configuration)
                .await),
            Request::AuthenticationPeer(AuthenticationPeerRequest::HeadAuthority {
                stream,
                digest,
            }) => Ok(self.head_authority(catalog, &group, stream, digest).await),
            Request::RenewLease { .. } => {
                self.renew_replicated(catalog, &group, request, true).await
            }
            Request::FenceKeeper(keeper) => {
                self.authority_write(catalog, &group, authority::Change::Fence { keeper })
                    .await
            }
            Request::NamedStreams(keeper) => {
                let (fold, _) = match self.leading(catalog, &group, false).await {
                    Ok(view) => view,
                    Err(reply) => return Ok(reply),
                };
                if !fold.seeded {
                    return Ok(failure(JournalError::Unavailable));
                }
                Ok(Reply::Named(crate::stream::consensus::catalog::named(
                    fold.entries.values(),
                    keeper,
                )))
            }
            Request::RecoverStream {
                stage,
                dead,
                record,
            } => {
                self.recover_replicated(catalog, &group, stage, dead, record, None)
                    .await
            }
            Request::RecoverStreamFrom {
                stage,
                dead,
                record,
                writer,
            } => {
                self.recover_replicated(catalog, &group, stage, dead, record, Some(writer))
                    .await
            }
            _ => Err(invalid("invalid catalog request")),
        }
    }

    /// Answers a lease renewal from this keeper's catalog replica.
    pub(super) async fn serve_renewal(&self, request: Request, forward: bool) -> io::Result<Reply> {
        self.require_media()?;
        let catalog = self.catalog_stream()?;
        let Some(group) = self.catalog_group().await else {
            return Ok(Reply::Leader(None));
        };
        self.renew_replicated(catalog, &group, request, forward)
            .await
    }

    /// Asks the replicated catalog, starting with this keeper when it holds
    /// a replica, then the last writer and the configured voters, then the
    /// other keepers, since repair may have replaced every configured voter.
    pub(super) async fn ask_catalog_stream(&self, request: Request) -> io::Result<Reply> {
        let catalog = self.catalog_stream()?;
        let mut order = Vec::new();
        if self.catalog_group().await.is_some() {
            order.push(self.id);
        }
        order.extend(*catalog.leader.lock());
        order.extend(catalog.genesis.voters);
        order.extend(self.placement.domains().keys().copied());
        let end = Instant::now() + REQUEST_TIMEOUT;
        let write = !matches!(
            request,
            Request::Locate(_) | Request::Staging(_) | Request::ClusterVersion
        );
        let answer = super::super::catalog::ask(&order, end, |keeper| {
            let request = request.clone();
            async move {
                if keeper == self.id {
                    self.serve_catalog_stream(request).await
                } else {
                    let budget = end.saturating_duration_since(Instant::now()).min(ATTEMPT);
                    self.rpc.call_application(keeper, request, budget).await
                }
            }
        })
        .await;
        Ok(match answer {
            Some((keeper, reply)) => {
                if write || !catalog.genesis.voters.contains(&keeper) {
                    *catalog.leader.lock() = Some(keeper);
                }
                reply
            }
            None => failure(JournalError::Unavailable),
        })
    }

    /// The fold, caught up with this replica's applied records, and the
    /// applied head.
    async fn caught_up<'a>(
        &self,
        catalog: &'a CatalogStream,
        group: &Group,
    ) -> Result<(MutexGuard<'a, Fold>, Lsn), JournalError> {
        let mut fold = catalog.fold.lock().await;
        loop {
            let head = match group.state.head() {
                Ok(head) => head,
                Err(JournalError::NotFound) => Lsn(0),
                Err(error) => return Err(error),
            };
            if fold.next > head {
                return Ok((fold, head));
            }
            match group.state.page(fold.next, MAX_RECORDS_PER_PAGE).await {
                Ok(page) if page.records.is_empty() => return Ok((fold, page.head)),
                Ok(page) => {
                    for (at, bytes) in page.records {
                        let Ok(record) = decode::<CatalogRecord>(&bytes) else {
                            // Only keepers write the catalog, and its records
                            // are checksummed, so a committed record that does
                            // not decode is a keeper bug or a version skew.
                            crate::stream::consensus::logging::critical!(
                                "keeper {} cannot read catalog record {} of stream {}",
                                self.id,
                                at.0,
                                crate::stream::consensus::logging::stream_uuid(STREAM)
                            );
                            return Err(JournalError::Unavailable);
                        };
                        fold.apply(record)?;
                        fold.next = Lsn(at.0 + 1);
                    }
                }
                Err(JournalError::Trimmed { floor }) => *fold = Fold::new(&catalog.genesis, floor),
                Err(error) => return Err(error),
            }
        }
    }

    /// The fold as of a read barrier on the leader. A writer first creates
    /// the stream and seals its internal fence, once per keeper process.
    async fn leading<'a>(
        &self,
        catalog: &'a CatalogStream,
        group: &Group,
        write: bool,
    ) -> Result<(MutexGuard<'a, Fold>, Lsn), Reply> {
        group.barrier(Instant::now() + REQUEST_TIMEOUT).await?;
        if write && !catalog.sealed.load(Ordering::Acquire) {
            let seal = Command::Seal {
                expected: Epoch(0),
                writer: FENCE.writer,
                owner: OWNER.into(),
            };
            for command in [Command::Create, seal] {
                match group.write(command).await {
                    Reply::Decision(Outcome::Unit | Outcome::Sealed(_)) => (),
                    reply => return Err(reply),
                }
            }
            catalog.sealed.store(true, Ordering::Release);
        }
        self.caught_up(catalog, group).await.map_err(failure)
    }

    async fn append_catalog(
        &self,
        group: &Group,
        head: Lsn,
        record: &CatalogRecord,
    ) -> Result<Lsn, Reply> {
        let payload = encode(record).map_err(|_| failure(JournalError::Unavailable))?;
        if payload.len() > MAX_RECORD {
            return Err(failure(JournalError::TooLarge { max: MAX_RECORD }));
        }
        match group
            .write(Command::Append {
                fence: FENCE,
                owner: OWNER.into(),
                at: Lsn(head.0 + 1),
                payload: payload.into(),
            })
            .await
        {
            Reply::Decision(Outcome::At(at)) => Ok(at),
            reply => Err(reply),
        }
    }

    /// Appends a checkpoint of `entries` after `head` and returns the
    /// position of its first record and the new head.
    async fn checkpoint(
        &self,
        group: &Group,
        head: Lsn,
        entries: Vec<CatalogEntry>,
    ) -> Result<(Lsn, Lsn), Reply> {
        let parts = parts(entries).map_err(|_| failure(JournalError::Unavailable))?;
        let mut at = head;
        for part in parts {
            at = self
                .append_catalog(group, at, &CatalogRecord::Checkpoint(part))
                .await?;
        }
        Ok((Lsn(head.0 + 1), at))
    }

    async fn claim_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        genesis: Genesis,
    ) -> io::Result<Reply> {
        if genesis.stream == STREAM || !self.placement.genesis(&genesis) {
            return Ok(conflict());
        }
        let _writing = catalog.writing.lock().await;
        for _ in 0..3 {
            let (fold, head) = match self.leading(catalog, group, true).await {
                Ok(view) => view,
                Err(reply) => return Ok(reply),
            };
            if !fold.seeded {
                return Ok(failure(JournalError::Unavailable));
            }
            if genesis.authenticated && fold.authentication.is_none() {
                return Ok(failure(JournalError::Unsupported));
            }
            // Five voters need every keeper to read their roster.
            if !crate::stream::consensus::decisions::creates_replication(
                genesis.voters.len(),
                fold.cluster_version,
                crate::stream::consensus::CLUSTER_VERSION_REPLICATION,
            ) {
                return Ok(failure(JournalError::Unsupported));
            }
            if let Some(existing) = fold.entries.get(&genesis.stream) {
                return Ok(if existing.genesis == genesis {
                    found(existing)
                } else {
                    conflict()
                });
            }
            drop(fold);
            match self
                .append_catalog(group, head, &CatalogRecord::Claim(genesis.clone()))
                .await
            {
                Ok(_) => {
                    let (fold, _) = self
                        .caught_up(catalog, group)
                        .await
                        .map_err(|_| invalid("claimed catalog entry is not readable"))?;
                    return Ok(fold
                        .entries
                        .get(&genesis.stream)
                        .map_or_else(|| failure(JournalError::Unavailable), found));
                }
                Err(reply) if is_conflict(&reply) => continue,
                Err(reply) => return Ok(reply),
            }
        }
        Ok(failure(JournalError::Unavailable))
    }

    async fn stage_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        stage: Stage,
    ) -> io::Result<Reply> {
        if !self.placement.stage(&stage) {
            return Err(invalid("invalid staged placement"));
        }
        let _writing = catalog.writing.lock().await;
        for _ in 0..3 {
            let (fold, head) = match self.leading(catalog, group, true).await {
                Ok(view) => view,
                Err(reply) => return Ok(reply),
            };
            if !fold.seeded {
                return Ok(failure(JournalError::Unavailable));
            }
            let entry = fold
                .entries
                .get(&stage.stream)
                .ok_or_else(|| invalid("missing catalog entry"))?;
            if !catalog::admits_stage(entry, &stage) {
                return Ok(catalog::stage_conflict());
            }
            if entry.staged.as_ref() == Some(&stage) {
                drop(fold);
                if stage.stream == STREAM
                    && let Err(reply) = self
                        .certify_catalog_roster(catalog, group, stage.target)
                        .await
                {
                    return Ok(reply);
                }
                return Ok(Reply::Staged(stage));
            }
            drop(fold);
            match self
                .append_catalog(group, head, &CatalogRecord::Stage(stage.clone()))
                .await
            {
                Ok(_) => {
                    if stage.stream == STREAM
                        && let Err(reply) = self
                            .certify_catalog_roster(catalog, group, stage.target)
                            .await
                    {
                        return Ok(reply);
                    }
                    return Ok(Reply::Staged(stage));
                }
                Err(reply) if is_conflict(&reply) => continue,
                Err(reply) => return Ok(reply),
            }
        }
        Ok(failure(JournalError::Unavailable))
    }

    async fn catalog_history_page(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        from: usize,
    ) -> Reply {
        let (fold, _) = match self.leading(catalog, group, false).await {
            Ok(view) => view,
            Err(reply) => return reply,
        };
        let Some(history) = &fold.authentication else {
            return failure(JournalError::Unsupported);
        };
        if from > history.transitions.len() {
            return failure(JournalError::NotFound);
        }
        let to = history
            .transitions
            .len()
            .min(from.saturating_add(super::authenticated::HISTORY_PAGE));
        authentication_reply(&super::authenticated::HistoryPage {
            genesis: history.genesis.clone(),
            transitions: history.transitions[from..to].to_vec(),
            more: to < history.transitions.len(),
        })
    }

    async fn head_authority(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        stream: StreamId,
        digest: super::super::authenticated::Hash,
    ) -> Reply {
        let (fold, _) = match self.leading(catalog, group, false).await {
            Ok(view) => view,
            Err(reply) => return reply,
        };
        let Some(history) = &fold.authentication else {
            return failure(JournalError::Unsupported);
        };
        let latest = history.latest();
        let Some(last) = fold
            .stream_authorities
            .get(&stream)
            .and_then(|chain| chain.last())
            .map(|signed| &signed.authority)
            .filter(|last| last.digest() == digest && history.catalog_roster_current(last.catalog_sha256))
        else {
            return failure(JournalError::Unavailable);
        };
        authentication_reply(&SigningAuthority {
            catalog: latest.catalog,
            digest,
            voters: last.voters.clone(),
        })
    }

    pub(super) async fn stream_authority(
        &self,
        stream: StreamId,
        configuration: super::super::Configuration,
    ) -> io::Result<Reply> {
        self.serve_catalog_stream(Request::AuthenticationPeer(
            AuthenticationPeerRequest::Authority {
                stream,
                configuration,
            },
        ))
        .await
    }

    pub(super) async fn authority_share(&self, proposed: &CatalogAuthority) -> io::Result<Reply> {
        let catalog = self.catalog_stream()?;
        let Some(group) = self.catalog_group().await else {
            return Ok(failure(JournalError::Unavailable));
        };
        let (fold, _) = match self.caught_up(catalog, &group).await {
            Ok(view) => view,
            Err(error) => return Ok(failure(error)),
        };
        let Some(authentication) = &self.authentication else {
            return Ok(failure(JournalError::Unsupported));
        };
        if fold.pending_authentication.as_ref() != Some(proposed)
            || fold
                .authentication
                .as_ref()
                .and_then(|history| history.latest().catalog_voters.key(self.id))
                .copied()
                != Some(authentication.public_key())
        {
            return Ok(failure(JournalError::Unavailable));
        }
        Ok(authentication_reply(
            &authentication.sign(self.id, &proposed.statement()),
        ))
    }

    async fn certify_authority(
        &self,
        group: &Group,
        head: Lsn,
        previous: &CatalogAuthority,
        proposed: CatalogAuthority,
    ) -> Result<(), Reply> {
        use futures::stream::{FuturesUnordered, StreamExt};
        let signers = previous
            .successor_signers(&proposed)
            .ok_or_else(|| failure(JournalError::Unavailable))?;
        let request = AuthenticationPeerRequest::AuthorityShare(proposed.clone());
        let mut voters = FuturesUnordered::from_iter(
            signers.keepers().into_iter().map(|keeper| {
                let request = request.clone();
                let proposed = &proposed;
                async move {
                    let reply = if keeper == self.id {
                        self.authority_share(proposed).await
                    } else {
                        self.rpc
                            .call_application(
                                keeper,
                                Request::AuthenticationPeer(request),
                                REQUEST_TIMEOUT,
                            )
                            .await
                    };
                    reply
                        .ok()
                        .and_then(|reply| {
                            super::authenticated::authentication_value::<QuorumSignature>(reply)
                                .ok()
                        })
                        .filter(|signature| signature.keeper == keeper)
                }
            }),
        );
        let mut signatures = Vec::new();
        let statement = proposed.statement();
        while let Some(signature) = voters.next().await {
            if let Some(signature) = signature {
                signatures.push(signature);
                signatures.sort_by_key(|signature| signature.keeper);
                if signers.verify(&statement, &signatures).is_ok() {
                    drop(voters);
                    self.append_catalog(
                        group,
                        head,
                        &CatalogRecord::AuthenticationCertified(SignedAuthority {
                            authority: proposed,
                            signatures,
                        }),
                    )
                    .await?;
                    return Ok(());
                }
            }
        }
        Err(failure(JournalError::Unavailable))
    }

    async fn ensure_stream_authority(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        stream: StreamId,
        configuration: super::super::Configuration,
    ) -> Reply {
        let requester = configuration.voters;
        let _writing = catalog.writing.lock().await;
        loop {
            let (fold, head) = match self.leading(catalog, group, true).await {
                Ok(view) => view,
                Err(reply) => return reply,
            };
            let Some(history) = &fold.authentication else {
                return failure(JournalError::Unsupported);
            };
            let latest = history.latest().clone();
            if let Some(proposed) = fold.pending_authentication.clone() {
                drop(fold);
                if let Err(reply) = self.certify_authority(group, head, &latest, proposed).await {
                    return reply;
                }
                continue;
            }
            if let Some(settled) = Self::settled_catalog_roster(group, &latest) {
                drop(fold);
                let Some(revision) = latest.revision.checked_add(1) else {
                    return failure(JournalError::Unavailable);
                };
                let next = CatalogAuthority {
                    catalog: latest.catalog,
                    revision,
                    predecessor_sha256: Some(latest.digest()),
                    catalog_voters: settled,
                    };
                if let Err(reply) = self
                    .append_catalog(group, head, &CatalogRecord::AuthenticationPending(next))
                    .await
                {
                    return reply;
                }
                continue;
            }
            if let Some(proposed) = fold.pending_stream_authority.clone() {
                drop(fold);
                if let Err(reply) = self.certify_stream_authority(group, head, &latest, proposed).await {
                    return reply;
                }
                continue;
            }
            let Some(entry) = fold.entries.get(&stream) else {
                return failure(JournalError::NotFound);
            };
            let admitted = match &entry.staged {
                Some(stage) => {
                    (requester == stage.old && configuration.revision == stage.source)
                        || (requester == stage.target
                            && stage.source.checked_add(1) == Some(configuration.revision))
                }
                None => requester == entry.genesis.voters,
            };
            if !entry.genesis.authenticated || !admitted {
                return failure(JournalError::Unsupported);
            }
            let chain = fold.stream_authorities.get(&stream);
            let last = chain.and_then(|chain| chain.last()).map(|signed| signed.authority.clone());
            let previous_stream = last.as_ref().map(|authority| authority.voters.clone());
            let last_current = last
                .as_ref()
                .is_some_and(|authority| history.catalog_roster_current(authority.catalog_sha256));
            if let Some(prior) = &previous_stream
                && prior.keepers().into_iter().ne(requester.into_iter())
                && entry
                    .staged
                    .as_ref()
                    .is_some_and(|stage| requester == stage.old)
            {
                return failure(JournalError::Unavailable);
            }
            drop(fold);
            let catalog_voters = async {
                if matches!(latest.catalog_voters, VoterKeys::Joint { .. }) {
                    return Ok(latest.catalog_voters.clone());
                }
                let voters = Voters::new(&latest.catalog_voters.keepers())
                    .ok_or(JournalError::Unavailable)?;
                self.roster_keys(voters, Some(&latest.catalog_voters)).await
            };
            let (catalog_voters, stream_voters) = match tokio::try_join!(
                catalog_voters,
                self.roster_keys(requester, previous_stream.as_ref()),
            ) {
                Ok(keys) => keys,
                Err(error) => return failure(error),
            };
            if !catalog_voters.valid() || !stream_voters.valid() {
                return failure(JournalError::Unavailable);
            }
            if catalog_voters != latest.catalog_voters {
                let Some(revision) = latest.revision.checked_add(1) else {
                    return failure(JournalError::Unavailable);
                };
                let next = CatalogAuthority {
                    catalog: latest.catalog,
                    revision,
                    predecessor_sha256: Some(latest.digest()),
                    catalog_voters,
                };
                if let Err(reply) = self
                    .append_catalog(group, head, &CatalogRecord::AuthenticationPending(next))
                    .await
                {
                    return reply;
                }
                continue;
            }
            if let Some(last) = last.as_ref().filter(|last| last_current && last.voters == stream_voters) {
                return authentication_reply(&SigningAuthority {
                    catalog: latest.catalog,
                    digest: last.digest(),
                    voters: stream_voters,
                });
            }
            let next = StreamAuthority {
                catalog: latest.catalog,
                stream,
                revision: last.as_ref().map_or(0, |last| last.revision + 1),
                predecessor_sha256: last.as_ref().map(StreamAuthority::digest),
                catalog_sha256: latest.digest(),
                voters: stream_voters,
            };
            if let Err(reply) = self
                .append_catalog(group, head, &CatalogRecord::StreamAuthorityPending(next))
                .await
            {
                return reply;
            }
        }
    }

    /// Collects the catalog roster's signatures over a pending stream roster
    /// revision and commits it.
    async fn certify_stream_authority(
        &self,
        group: &Group,
        head: Lsn,
        catalog: &CatalogAuthority,
        proposed: StreamAuthority,
    ) -> Result<(), Reply> {
        use futures::stream::{FuturesUnordered, StreamExt};
        let signers = &catalog.catalog_voters;
        let request = AuthenticationPeerRequest::StreamAuthorityShare(proposed.clone());
        let mut voters = FuturesUnordered::from_iter(signers.keepers().into_iter().map(|keeper| {
            let request = request.clone();
            let proposed = &proposed;
            async move {
                let reply = if keeper == self.id {
                    self.stream_authority_share(proposed).await
                } else {
                    self.rpc
                        .call_application(keeper, Request::AuthenticationPeer(request), REQUEST_TIMEOUT)
                        .await
                };
                reply
                    .ok()
                    .and_then(|reply| super::authenticated::authentication_value::<QuorumSignature>(reply).ok())
                    .filter(|signature| signature.keeper == keeper)
            }
        }));
        let statement = proposed.statement();
        let mut signatures = Vec::new();
        while let Some(signature) = voters.next().await {
            if let Some(signature) = signature {
                signatures.push(signature);
                signatures.sort_by_key(|signature| signature.keeper);
                if signers.verify(&statement, &signatures).is_ok() {
                    drop(voters);
                    self.append_catalog(
                        group,
                        head,
                        &CatalogRecord::StreamAuthorities(vec![SignedStreamAuthority {
                            authority: proposed,
                            signatures,
                        }]),
                    )
                    .await?;
                    return Ok(());
                }
            }
        }
        Err(failure(JournalError::Unavailable))
    }

    /// Signs a pending stream roster revision as a member of the catalog
    /// roster it names.
    pub(super) async fn stream_authority_share(&self, proposed: &StreamAuthority) -> io::Result<Reply> {
        let catalog = self.catalog_stream()?;
        let Some(group) = self.catalog_group().await else {
            return Ok(failure(JournalError::Unavailable));
        };
        let (fold, _) = match self.caught_up(catalog, &group).await {
            Ok(view) => view,
            Err(error) => return Ok(failure(error)),
        };
        let Some(authentication) = &self.authentication else {
            return Ok(failure(JournalError::Unsupported));
        };
        let signer = fold.authentication.as_ref().and_then(|history| {
            let latest = history.latest();
            (latest.digest() == proposed.catalog_sha256).then(|| latest.catalog_voters.key(self.id).copied())
        });
        if fold.pending_stream_authority.as_ref() != Some(proposed)
            || signer.flatten() != Some(authentication.public_key())
        {
            return Ok(failure(JournalError::Unavailable));
        }
        Ok(authentication_reply(
            &authentication.sign(self.id, &proposed.statement()),
        ))
    }

    async fn stream_authority_chain(&self, catalog: &CatalogStream, group: &Group, stream: StreamId) -> Reply {
        let (fold, _) = match self.leading(catalog, group, false).await {
            Ok(view) => view,
            Err(reply) => return reply,
        };
        if fold.authentication.is_none() {
            return failure(JournalError::Unsupported);
        }
        authentication_reply(&fold.stream_authorities.get(&stream).cloned().unwrap_or_default())
    }

    /// The stable catalog roster a joint one settles to once the catalog's
    /// own membership change completed or was abandoned.
    fn settled_catalog_roster(group: &Group, latest: &CatalogAuthority) -> Option<VoterKeys> {
        let (_, configuration, _, membership) = group.state.placement().ok()?;
        if membership.membership().get_joint_config().len() != 1 {
            return None;
        }
        latest
            .catalog_voters
            .settles_to(&configuration.voters.into_iter().collect::<Vec<_>>())
    }

    async fn certify_catalog_roster(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        target: Voters,
    ) -> Result<(), Reply> {
        loop {
            let (fold, head) = self.leading(catalog, group, true).await?;
            let Some(history) = &fold.authentication else {
                return Ok(());
            };
            let latest = history.latest().clone();
            if let Some(proposed) = fold.pending_authentication.clone() {
                drop(fold);
                self.certify_authority(group, head, &latest, proposed)
                    .await?;
                continue;
            }
            drop(fold);
            let catalog_voters = self
                .roster_keys(target, Some(&latest.catalog_voters))
                .await
                .map_err(failure)?;
            if !catalog_voters.valid() {
                return Err(failure(JournalError::Unavailable));
            }
            let catalog_voters = if catalog_voters == latest.catalog_voters.settled_roster() {
                catalog_voters
            } else {
                latest.catalog_voters.joining(&catalog_voters)
            };
            if catalog_voters == latest.catalog_voters {
                return Ok(());
            }
            let next = CatalogAuthority {
                catalog: latest.catalog,
                revision: latest
                    .revision
                    .checked_add(1)
                    .ok_or_else(|| failure(JournalError::Unavailable))?,
                predecessor_sha256: Some(latest.digest()),
                catalog_voters,
            };
            self.append_catalog(group, head, &CatalogRecord::AuthenticationPending(next))
                .await?;
        }
    }

    async fn cluster_version_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
    ) -> io::Result<Reply> {
        let (fold, _) = match self.leading(catalog, group, false).await {
            Ok(view) => view,
            Err(reply) => return Ok(reply),
        };
        if !fold.seeded {
            return Ok(failure(JournalError::Unavailable));
        }
        let version = fold.cluster_version;
        self.disk.set_write_version(version);
        Ok(Reply::ClusterVersion(version))
    }

    async fn finalize_version_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        target: u32,
    ) -> io::Result<Reply> {
        if target < crate::stream::consensus::CLUSTER_VERSION_V1
            || target > crate::stream::consensus::CLUSTER_VERSION_CURRENT
        {
            return Ok(failure(JournalError::Unsupported));
        }
        let _writing = catalog.writing.lock().await;
        for _ in 0..3 {
            let (fold, head) = match self.leading(catalog, group, true).await {
                Ok(view) => view,
                Err(reply) => return Ok(reply),
            };
            if !fold.seeded {
                return Ok(failure(JournalError::Unavailable));
            }
            if target < fold.cluster_version {
                return Ok(conflict());
            }
            let establish_root = target == CLUSTER_VERSION_AUTHENTICATED
                && fold.authentication.is_none()
                && self.authentication.is_some();
            if target == fold.cluster_version && !establish_root {
                self.disk.set_write_version(target);
                return Ok(Reply::ClusterVersion(target));
            }
            drop(fold);
            let record = if establish_root {
                let Some(configuration) = group.state.finalized() else {
                    return Ok(failure(JournalError::Unavailable));
                };
                let catalog_voters = match self.roster_keys(configuration.voters, None).await {
                    Ok(keys) => keys,
                    Err(error) => return Ok(failure(error)),
                };
                let genesis = CatalogAuthority {
                    catalog: self.catalog_id,
                    revision: 0,
                    predecessor_sha256: None,
                    catalog_voters,
                    };
                if !genesis.valid() {
                    return Ok(failure(JournalError::Unavailable));
                }
                CatalogRecord::AuthenticationGenesis(genesis)
            } else {
                CatalogRecord::ClusterVersion(target)
            };
            match self.append_catalog(group, head, &record).await {
                Ok(_) => {
                    let _ = self.caught_up(catalog, group).await;
                    self.disk.set_write_version(target);
                    return Ok(Reply::ClusterVersion(target));
                }
                Err(reply) if is_conflict(&reply) => continue,
                Err(reply) => return Ok(reply),
            }
        }
        Ok(failure(JournalError::Unavailable))
    }

    async fn locate_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        stream: StreamId,
    ) -> io::Result<Reply> {
        if let Ok((fold, _)) = self.caught_up(catalog, group).await
            && let Some(entry) = fold.entries.get(&stream)
        {
            return Ok(found(entry));
        }
        let (fold, _) = match self.leading(catalog, group, false).await {
            Ok(view) => view,
            Err(reply) => return Ok(reply),
        };
        Ok(match fold.entries.get(&stream) {
            Some(entry) => found(entry),
            None if !fold.seeded => failure(JournalError::Unavailable),
            None => failure(JournalError::NotFound),
        })
    }

    /// The latest move staged for `stream`, read on the leader: a copy that
    /// a lagging replica certified could miss the recovery that fenced it.
    async fn staged_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        stream: StreamId,
    ) -> io::Result<Reply> {
        let (fold, _) = match self.leading(catalog, group, false).await {
            Ok(view) => view,
            Err(reply) => return Ok(reply),
        };
        Ok(match fold.entries.get(&stream) {
            Some(entry) => entry
                .staged
                .clone()
                .map_or(Reply::Decision(Outcome::Unit), Reply::Staged),
            None if !fold.seeded => failure(JournalError::Unavailable),
            None => failure(JournalError::NotFound),
        })
    }

    /// Answers a lease renewal on the leader after a read barrier, so a
    /// renewal answered after a recovery or a fence committed sees it. The
    /// first enforced renewal of a keeper or media incarnation enrolls it.
    /// A follower forwards the renewal to its leader once.
    pub(super) async fn renew_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        request: Request,
        forward: bool,
    ) -> io::Result<Reply> {
        let Request::RenewLease {
            keeper,
            incarnation,
            epoch,
        } = request.clone()
        else {
            return Err(invalid("invalid lease renewal"));
        };
        let metrics = group.raft.metrics().borrow_watched().clone();
        if metrics.state != ServerState::Leader {
            let leader = metrics.current_leader.map(Uuid::from_u128);
            return Ok(match leader {
                Some(leader) if forward && leader != self.id => self
                    .rpc
                    .call_application(leader, request, ATTEMPT)
                    .await
                    .unwrap_or_else(|_| Reply::Leader(Some(leader))),
                leader => Reply::Leader(leader),
            });
        }
        let lease = (
            self.lease.duration().as_millis() as u64,
            self.lease.margin().as_millis() as u64,
        );
        let enrollment = {
            let (fold, _) = match self.leading(catalog, group, false).await {
                Ok(view) => view,
                Err(reply) => return Ok(reply),
            };
            if !fold.seeded {
                return Ok(failure(JournalError::Unavailable));
            }
            let enforced = fold.enforced();
            match fold
                .authority
                .pending(keeper, incarnation, lease.0, lease.1)
            {
                Some(change) if enforced => change,
                _ => {
                    return Ok(Reply::Lease(fold.authority.grant(
                        keeper,
                        incarnation,
                        epoch,
                        enforced,
                        lease.0,
                        lease.1,
                    )));
                }
            }
        };
        let mut change = Some(enrollment);
        // An enrollment may be followed by a record of this lease.
        while let Some(pending) = change.take() {
            match self.authority_write(catalog, group, pending).await? {
                Reply::Decision(Outcome::Unit) => (),
                reply => return Ok(reply),
            }
            let (fold, _) = self
                .caught_up(catalog, group)
                .await
                .map_err(|_| invalid("enrolled keeper record is not readable"))?;
            change = fold
                .authority
                .pending(keeper, incarnation, lease.0, lease.1)
                .filter(|next| matches!(next, authority::Change::Lease { .. }));
        }
        let (fold, _) = self
            .caught_up(catalog, group)
            .await
            .map_err(|_| invalid("enrolled keeper record is not readable"))?;
        Ok(Reply::Lease(fold.authority.grant(
            keeper,
            incarnation,
            epoch,
            fold.enforced(),
            lease.0,
            lease.1,
        )))
    }

    /// Appends one change to the authority's records on the leader. Refused
    /// as unsupported until leases are finalized.
    async fn authority_write(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        change: authority::Change,
    ) -> io::Result<Reply> {
        let _writing = catalog.writing.lock().await;
        let record = CatalogRecord::Authority(change);
        for _ in 0..3 {
            let (fold, head) = match self.leading(catalog, group, true).await {
                Ok(view) => view,
                Err(reply) => return Ok(reply),
            };
            if !fold.seeded {
                return Ok(failure(JournalError::Unavailable));
            }
            if !fold.enforced() {
                return Ok(failure(JournalError::Unsupported));
            }
            // A recovery checks its source against the committed move at the
            // head it appends after, as a stage does.
            if let CatalogRecord::Authority(authority::Change::Recover { stage, .. }) = &record
                && !fold
                    .entries
                    .get(&stage.stream)
                    .is_some_and(|entry| catalog::admits_stage(entry, stage))
            {
                return Ok(catalog::stage_conflict());
            }
            drop(fold);
            match self.append_catalog(group, head, &record).await {
                Ok(_) => return Ok(Reply::Decision(Outcome::Unit)),
                Err(reply) if is_conflict(&reply) => continue,
                Err(reply) => return Ok(reply),
            }
        }
        Ok(failure(JournalError::Unavailable))
    }

    /// An operator recovery's catalog transaction, in one record: the
    /// recovered membership, the fence of every voter it leaves (and, from
    /// `writer`, of every other survivor), and the epoch bumps of the
    /// keepers the operator declared dead.
    async fn recover_replicated(
        &self,
        catalog: &CatalogStream,
        group: &Group,
        stage: Stage,
        dead: Vec<Uuid>,
        record: authority::RecoveryRecord,
        writer: Option<Uuid>,
    ) -> io::Result<Reply> {
        let lost = authority::fenced_by(&stage);
        let fenced = authority::fenced_from(&stage, writer);
        if stage.stream == STREAM
            || !authority::describes(&record, &stage)
            || !stage.recovery()
            || !self.placement.stage(&stage)
            || dead.iter().any(|keeper| !lost.contains(keeper))
        {
            return Err(invalid("invalid recovery stage"));
        }
        let change = authority::recovery_change(stage.clone(), dead, record, writer)
            .ok_or_else(|| invalid("a recovery's writer must be one of its survivors"))?;
        let wait_ms = decisions::recovery_wait(
            self.lease.duration().as_millis() as u64,
            self.lease.margin().as_millis() as u64,
        )
        .ok_or_else(|| invalid("lease duration overflows"))?;
        let done = {
            let (fold, _) = match self.leading(catalog, group, false).await {
                Ok(view) => view,
                Err(reply) => return Ok(reply),
            };
            if !fold.seeded {
                return Ok(failure(JournalError::Unavailable));
            }
            let entry = fold
                .entries
                .get(&stage.stream)
                .ok_or_else(|| invalid("missing catalog entry"))?;
            if !catalog::admits_stage(entry, &stage) {
                return Ok(catalog::stage_conflict());
            }
            entry.staged.as_ref() == Some(&stage) && fold.authority.recovered(&stage, &fenced)
        };
        if !done {
            match self.authority_write(catalog, group, change).await? {
                Reply::Decision(Outcome::Unit) => (),
                reply => return Ok(reply),
            }
        }
        let (fold, _) = self
            .caught_up(catalog, group)
            .await
            .map_err(|_| invalid("recovered catalog entry is not readable"))?;
        let wait_ms = fold.authority.recovery_wait(&fenced, wait_ms);
        Ok(Reply::Recovered(authority::Recovered {
            record: fold
                .authority
                .recoveries
                .get(&stage.stream)
                .copied()
                .unwrap_or(record),
            unleased: fold.authority.unleased(&lost),
            fenced,
            wait_ms,
            written: !done,
        }))
    }

    /// Registers and initializes this keeper's catalog replica, then seeds
    /// and compacts the catalog while this keeper leads it.
    pub(super) async fn tend_catalog_stream(&self) {
        let Ok(catalog) = self.catalog_stream() else {
            return;
        };
        let mut bootstrapped = !catalog.genesis.voters.contains(&self.id);
        let mut schedule = tokio::time::interval(TEND_INTERVAL);
        schedule.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = self.stop.cancelled() => return,
                _ = schedule.tick() => (),
            }
            if !bootstrapped {
                match self.bootstrap_catalog_stream(catalog).await {
                    Ok(()) => bootstrapped = true,
                    Err(error) => {
                        if let Some(dropped) = crate::stream::consensus::logging::rate_limit(
                            "catalog.bootstrap_deferred",
                            Some(STREAM),
                        ) {
                            tracing::warn!(
                                keeper = %self.id,
                                stream = %crate::stream::consensus::logging::stream_uuid(STREAM),
                                error = %error,
                                dropped = dropped,
                                "catalog bootstrap deferred"
                            );
                        }
                    }
                }
            }
            self.tend(catalog).await;
        }
    }

    /// Initializing is idempotent, so every configured voter initializes.
    /// A copy this keeper retired stays retired.
    async fn bootstrap_catalog_stream(&self, catalog: &CatalogStream) -> io::Result<()> {
        if self.disk.genesis(STREAM).is_some()
            && self
                .disk
                .ownership(STREAM)
                .is_some_and(|book| book.generation().is_none())
        {
            return Ok(());
        }
        if self.disk.genesis(STREAM).is_none() {
            self.check_identity().await;
        }
        let group = self.group(catalog.genesis.clone()).await?;
        match group
            .raft
            .initialize(self.nodes(catalog.genesis.voters))
            .await
        {
            Ok(()) | Err(RaftError::APIError(InitializeError::NotAllowed(_))) => Ok(()),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    async fn tend(&self, catalog: &CatalogStream) {
        let Some(group) = self.catalog_group().await else {
            return;
        };
        if group.raft.metrics().borrow_watched().state != ServerState::Leader {
            return;
        }
        // The leader keeps reminding while the live catalog has three voters.
        if group
            .state
            .finalized()
            .is_some_and(|configuration| configuration.voters.len() == 3)
            && let Some(dropped) =
                crate::stream::consensus::logging::rate_limit("catalog.three_voters", Some(STREAM))
        {
            tracing::warn!(
                keeper = %self.id,
                dropped = dropped,
                "the catalog runs three voters and survives the loss of only one: grow it to five \
                 (docs/deployment.md, \"Growing the catalog from three to five voters\")"
            );
        }
        if let Ok((fold, _)) = self.caught_up(catalog, &group).await
            && fold.seeded
            && fold.tail <= COMPACT_AFTER
        {
            return;
        }
        let Ok(_writing) = catalog.writing.try_lock() else {
            return;
        };
        let Ok((fold, head)) = self.leading(catalog, &group, true).await else {
            return;
        };
        if !fold.seeded {
            drop(fold);
            if self.id == catalog.seeder {
                self.seed(&group, head).await;
            } else {
                hand_to_seeder(&group, catalog.seeder).await;
            }
        } else if fold.tail > COMPACT_AFTER {
            let entries = fold.entries.values().cloned().collect();
            let cluster_version = fold.cluster_version;
            let keepers = fold
                .authority
                .keepers
                .iter()
                .map(|(keeper, record)| (*keeper, record.clone()))
                .collect::<Vec<_>>();
            let recoveries = fold.authority.recoveries.values().copied().collect();
            let authentication = fold.authentication.clone().map(|history| RetainedAuthentication {
                history,
                pending: fold.pending_authentication.clone(),
                streams: fold.stream_authorities.values().flatten().cloned().collect(),
                pending_stream: fold.pending_stream_authority.clone(),
            });
            drop(fold);
            self.compact(
                &group,
                head,
                entries,
                keepers,
                recoveries,
                cluster_version,
                authentication,
            )
            .await;
        }
    }

    /// Imports the single-keeper catalog's entries, once.
    async fn seed(&self, group: &Group, head: Lsn) {
        let entries = self
            .disk
            .catalog_entries()
            .into_iter()
            .filter(|entry| entry.genesis.stream != STREAM)
            .collect::<Vec<_>>();
        let cluster_version = self.disk.cluster_version();
        let count = entries.len();
        let seeded = async {
            let (_, mut head) = self.checkpoint(group, head, entries).await?;
            if cluster_version > crate::stream::consensus::CLUSTER_VERSION_V1 {
                head = self
                    .append_catalog(group, head, &CatalogRecord::ClusterVersion(cluster_version))
                    .await?;
            }
            self.append_catalog(group, head, &CatalogRecord::Seeded)
                .await
        }
        .await;
        match seeded {
            Ok(_) => tracing::info!(
                keeper = %self.id,
                stream = %crate::stream::consensus::logging::stream_uuid(STREAM),
                entries = count,
                "seeded replicated catalog"
            ),
            Err(reply) => {
                if let Some(dropped) = crate::stream::consensus::logging::rate_limit(
                    "catalog.seed_deferred",
                    Some(STREAM),
                ) {
                    tracing::warn!(
                        keeper = %self.id,
                        stream = %crate::stream::consensus::logging::stream_uuid(STREAM),
                        reason = %describe(&reply),
                        dropped = dropped,
                        "catalog seed deferred"
                    );
                }
            }
        }
    }

    async fn compact(
        &self,
        group: &Group,
        head: Lsn,
        entries: Vec<CatalogEntry>,
        keepers: Vec<(Uuid, authority::KeeperRecord)>,
        recoveries: Vec<authority::RecoveryRecord>,
        cluster_version: u32,
        authentication: Option<RetainedAuthentication>,
    ) {
        let compacted = async {
            let (first, mut last) = self.checkpoint(group, head, entries).await?;
            // Keeper records exist only once leases are finalized.
            for part in keepers.chunks(KEEPERS_PER_RECORD) {
                last = self
                    .append_catalog(group, last, &CatalogRecord::Keepers(part.to_vec()))
                    .await?;
            }
            for part in recoveries.chunks(KEEPERS_PER_RECORD) {
                last = self
                    .append_catalog(group, last, &CatalogRecord::Recoveries(part.to_vec()))
                    .await?;
            }
            if let Some(authentication) = authentication {
                for record in authentication.records() {
                    last = self.append_catalog(group, last, &record).await?;
                }
            } else if cluster_version > crate::stream::consensus::CLUSTER_VERSION_V1 {
                self.append_catalog(group, last, &CatalogRecord::ClusterVersion(cluster_version))
                    .await?;
            }
            match group
                .write(Command::Trim {
                    fence: FENCE,
                    owner: OWNER.into(),
                    through: Lsn(first.0 - 1),
                })
                .await
            {
                Reply::Decision(Outcome::Unit) => Ok(()),
                reply => Err(reply),
            }
        }
        .await;
        if let Err(reply) = compacted {
            if let Some(dropped) = crate::stream::consensus::logging::rate_limit(
                "catalog.compaction_deferred",
                Some(STREAM),
            ) {
                tracing::warn!(
                    keeper = %self.id,
                    stream = %crate::stream::consensus::logging::stream_uuid(STREAM),
                    reason = %describe(&reply),
                    dropped = dropped,
                    "catalog compaction deferred"
                );
            }
        }
    }
}

/// Hands leadership of the unseeded catalog to its seeder once the seeder
/// has matched the log.
async fn hand_to_seeder(group: &Group, seeder: Uuid) {
    let metrics = group.raft.metrics().borrow_watched().clone();
    let matched = metrics
        .replication
        .as_ref()
        .and_then(|progress| progress.get(&seeder.as_u128()).copied().flatten())
        .map(|log| log.index);
    if matched.is_some() && matched == metrics.last_log_index {
        let _ = group.raft.trigger().transfer_leader(seeder.as_u128()).await;
    }
}

/// Requests a client may not send to the catalog stream, which only its
/// leader writes.
pub(super) fn internal(request: &Request) -> bool {
    request.stream() == STREAM
        && matches!(
            request,
            Request::Bootstrap(_)
                | Request::Create(_)
                | Request::Seal { .. }
                | Request::Append { .. }
                | Request::AppendBatch { .. }
                | Request::StageOriginal { .. }
                | Request::AppendOriginal { .. }
                | Request::Trim { .. }
                | Request::TrimCheckpoint { .. }
                | Request::InstallCheckpoint { .. }
                | Request::Delete(_)
                | Request::AcknowledgeRecovery(_)
                | Request::Written { .. }
                | Request::OffloadStatus { .. }
                | Request::Restore { .. }
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair as _};

    #[test]
    fn compacted_authentication_folds_without_the_proof_mount() {
        let key = |seed: u8| Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let keeper = |seed: u8| Uuid::from_u128(seed.into());
        let roster = |seeds: [u8; 3]| {
            VoterKeys::Stable(
                seeds
                    .map(|seed| (keeper(seed), key(seed).public_key().as_ref().try_into().unwrap()))
                    .into(),
            )
        };
        let sign = |seeds: [u8; 2], statement: &[u8]| {
            seeds
                .map(|seed| QuorumSignature { keeper: keeper(seed), signature: key(seed).sign(statement).as_ref().to_vec() })
                .to_vec()
        };
        let catalog = Uuid::from_u128(11);
        let genesis = CatalogAuthority { catalog, revision: 0, predecessor_sha256: None, catalog_voters: roster([1, 2, 3]) };
        let rotated = CatalogAuthority {
            catalog,
            revision: 1,
            predecessor_sha256: Some(genesis.digest()),
            catalog_voters: roster([1, 2, 4]),
        };
        let rotation = SignedAuthority { signatures: sign([1, 2], &rotated.statement()), authority: rotated.clone() };
        let stream_authority = |stream: u128| StreamAuthority {
            catalog,
            stream: StreamId(stream),
            revision: 0,
            predecessor_sha256: None,
            catalog_sha256: rotated.digest(),
            voters: roster([5, 6, 7]),
        };
        let certified = |stream| {
            let authority = stream_authority(stream);
            SignedStreamAuthority { signatures: sign([1, 4], &authority.statement()), authority }
        };
        let own = Genesis {
            stream: STREAM,
            voters: Voters::from([1, 2, 3].map(Uuid::from_u128)),
            quota_bytes: QUOTA_BYTES,
            immutable: false,
            authenticated: false,
        };
        let mut live = Fold::new(&own, Lsn(1));
        for record in [
            CatalogRecord::AuthenticationGenesis(genesis),
            CatalogRecord::AuthenticationCertified(rotation),
            CatalogRecord::StreamAuthorities(vec![certified(7)]),
            CatalogRecord::StreamAuthorities(vec![certified(8)]),
            CatalogRecord::StreamAuthorityPending(stream_authority(9)),
        ] {
            live.apply(decode(&encode(&record).unwrap()).unwrap()).unwrap();
        }
        let retained = || RetainedAuthentication {
            history: live.authentication.clone().unwrap(),
            pending: live.pending_authentication.clone(),
            streams: live.stream_authorities.values().flatten().cloned().collect(),
            pending_stream: live.pending_stream_authority.clone(),
        };

        let mut restarted = Fold::new(&own, Lsn(1));
        restarted.apply(CatalogRecord::Checkpoint(Vec::new())).unwrap();
        for record in retained().records() {
            restarted.apply(decode(&encode(&record).unwrap()).unwrap()).unwrap();
        }
        assert_eq!(restarted.authentication, live.authentication);
        assert_eq!(restarted.stream_authorities, live.stream_authorities);
        assert_eq!(restarted.pending_stream_authority, live.pending_stream_authority);

        let before = (live.authentication.clone(), live.stream_authorities.clone());
        for record in retained().records() {
            live.apply(record).unwrap();
        }
        assert_eq!((live.authentication.clone(), live.stream_authorities.clone()), before);

        let forged = StreamAuthority { catalog_sha256: [9; 32], ..stream_authority(10) };
        let forged = SignedStreamAuthority { signatures: sign([1, 4], &forged.statement()), authority: forged };
        assert!(restarted.apply(CatalogRecord::StreamAuthorities(vec![forged])).is_err());
    }

    #[test]
    fn the_fold_keeps_the_first_claim_and_restarts_from_a_checkpoint() {
        let ids = [1, 2, 3, 4].map(Uuid::from_u128);
        let own = Genesis {
            stream: STREAM,
            voters: Voters::from([ids[0], ids[1], ids[2]]),
            quota_bytes: QUOTA_BYTES,
            immutable: false,
            authenticated: false,
        };
        let genesis = |voters| Genesis {
            stream: StreamId(7),
            voters,
            quota_bytes: 4096,
            immutable: false,
            authenticated: false,
        };
        let first = genesis(Voters::from([ids[0], ids[1], ids[2]]));
        let stage = Stage {
            stream: StreamId(7),
            source: 1,
            old: first.voters,
            target: Voters::from([ids[0], ids[1], ids[3]]),
        };
        let mut fold = Fold::new(&own, Lsn(1));
        for record in [
            CatalogRecord::Checkpoint(Vec::new()),
            CatalogRecord::Seeded,
            CatalogRecord::Claim(first.clone()),
            CatalogRecord::Claim(genesis(Voters::from([ids[0], ids[1], ids[3]]))),
            CatalogRecord::Stage(stage.clone()),
            CatalogRecord::Contacts(StreamId(8), vec![ids[3]]),
        ] {
            fold.apply(decode(&encode(&record).unwrap()).unwrap())
                .unwrap();
        }
        assert!(fold.seeded);
        // Every record after the checkpoint counts toward compaction.
        assert_eq!(fold.tail, 5);
        let entry = &fold.entries[&StreamId(7)];
        assert_eq!(entry.genesis, first);
        assert_eq!(entry.staged.as_ref(), Some(&stage));
        assert_eq!(entry.ordered_contacts(), [ids[0], ids[1], ids[3], ids[2]]);
        assert!(!fold.entries.contains_key(&StreamId(8)));

        let checkpoint = fold.entries.values().cloned().collect();
        let mut restarted = Fold::new(&own, Lsn(9));
        assert!(restarted.seeded);
        restarted
            .apply(CatalogRecord::Checkpoint(checkpoint))
            .unwrap();
        assert_eq!(restarted.tail, 0);
        assert_eq!(
            restarted.entries[&StreamId(7)].ordered_contacts(),
            entry.ordered_contacts()
        );
        assert_eq!(restarted.entries[&STREAM].genesis, own);
    }
}
