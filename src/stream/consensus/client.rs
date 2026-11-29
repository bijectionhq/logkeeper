mod reading;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::stream::{FuturesUnordered, StreamExt};
use crate::stream::consensus::legacy::{
    CheckpointAnchor, CheckpointCustody, CheckpointHold, CheckpointInstallation, CheckpointReceipt,
    Epoch, JournalError, Lsn, RecoveryFence, Result, SealReceipt, StreamId, WriterFence,
    WriterSessionId,
};
use parking_lot::Mutex;
use tokio::time::{Instant, sleep};

use super::{
    Configuration, Credentials, Fence, Genesis, KeeperStatus, Keepers, MAX_RECORD, Sealed, invalid,
    network::{Lane, Reply, Request, Rpc},
    state::Outcome,
};
use crate::stream::consensus::{
    CATALOG_STREAM, CLUSTER_VERSION_AUTHENTICATED, Voters,
    authenticated::{
        Archive, CatalogHistory, CatalogRoot, Certification, Consistency, Inclusion,
        SignedHead, SignedStreamAuthority, Tree,
    },
    decode,
    keeper::authenticated::{AuthenticationRequest, HistoryPage, Included, authentication_value},
};

const ATTEMPT: Duration = Duration::from_millis(1200);
const ROUTE_FANOUT: usize = 16;
/// The longest one replicated catalog voter may take with a claim.
const CATALOG_WRITE_ATTEMPT: Duration = Duration::from_secs(3);

/// A journal client with authenticated, cached routes. An ordinary append and
/// head use the stream leader directly after discovery.
#[derive(Clone)]
pub struct Client {
    rpc: Rpc,
    catalog: uuid::Uuid,
    /// The replicated catalog's voters, which replace `catalog` when set.
    catalog_voters: Option<Voters>,
    /// The replicated catalog voter that last answered a claim.
    catalog_leader: Arc<Mutex<Option<uuid::Uuid>>>,
    deadline: Duration,
    routes: Arc<Mutex<BTreeMap<StreamId, Route>>>,
    /// Keepers in this client's failure domain, tried first for reads.
    local: Arc<BTreeSet<uuid::Uuid>>,
    /// Retired keeper identities that may still appear in historical stream
    /// genesis or pre-repair configurations.
    retired: Arc<BTreeSet<uuid::Uuid>>,
    /// The authenticated catalog root this client trusts, from outside the cluster.
    catalog_root: Option<CatalogRoot>,
}

#[derive(Clone)]
struct Route {
    genesis: Option<Genesis>,
    preferred: Option<(Configuration, uuid::Uuid)>,
    contacts: Vec<uuid::Uuid>,
    leader: Option<uuid::Uuid>,
}

impl Client {
    pub fn new(
        credentials: &Credentials,
        keepers: Keepers,
        catalog: uuid::Uuid,
        deadline: Duration,
    ) -> io::Result<Self> {
        if !keepers.contains_key(&catalog) || deadline.is_zero() {
            return Err(invalid("invalid catalog address or client deadline"));
        }
        let (tls, _) = credentials.client_protocols(Lane::Application.alpns())?;
        Ok(Self {
            rpc: Rpc::new(tls, keepers, Lane::Application),
            catalog,
            catalog_voters: None,
            catalog_leader: Arc::default(),
            deadline,
            routes: Arc::default(),
            local: Arc::default(),
            retired: Arc::default(),
            catalog_root: None,
        })
    }

    /// Verifies every authenticated head and proof against `root`. Without a
    /// pinned root the client refuses authenticated history.
    pub fn with_catalog_root(mut self, root: CatalogRoot) -> Self {
        self.catalog_root = Some(root);
        self
    }

    fn pinned_root(&self) -> Result<CatalogRoot> {
        self.catalog_root.ok_or(JournalError::Unsupported)
    }

    /// Uses the replicated catalog on `voters` instead of the single catalog
    /// keeper. Claims and lookups try them in order and follow leader hints.
    pub fn with_catalog_voters(mut self, voters: impl Into<Voters>) -> Self {
        self.catalog_voters = Some(voters.into());
        self
    }

    /// Reads go first to a voter among `keepers`, those in the client's own
    /// failure domain.
    pub fn with_local_keepers(mut self, keepers: BTreeSet<uuid::Uuid>) -> Self {
        self.local = Arc::new(keepers);
        self
    }

    #[cfg(test)]
    pub(super) fn set_transport_filter(
        &self,
        source: uuid::Uuid,
        filter: Option<super::network::TransportFilter>,
    ) {
        self.rpc.set_filter(source, filter);
    }

    /// Recognizes `retired` keeper identities in historical stream genesis and
    /// placement proofs without sending new traffic to retired keepers absent
    /// from `keepers`.
    pub fn with_retired(mut self, retired: BTreeSet<uuid::Uuid>) -> Self {
        self.retired = Arc::new(retired);
        self
    }

    /// Assigns and initializes a stream's unique genesis. Use the same ID, voter
    /// set, and quota when retrying an uncertain create.
    pub async fn create(&self, stream: StreamId, voters: Voters, quota_bytes: u64) -> Result<()> {
        self.create_stream(stream, voters, quota_bytes, false).await
    }

    /// Creates an immutable history after the cluster has finalized version 4.
    pub async fn create_immutable(
        &self,
        stream: StreamId,
        voters: Voters,
        quota_bytes: u64,
    ) -> Result<()> {
        self.create_stream(stream, voters, quota_bytes, true).await
    }

    /// Creates a stream with a fresh authenticated immutable genesis.
    pub async fn create_authenticated(
        &self,
        stream: StreamId,
        voters: Voters,
        quota_bytes: u64,
    ) -> Result<()> {
        if self.cluster_version().await? < CLUSTER_VERSION_AUTHENTICATED {
            return Err(JournalError::Unsupported);
        }
        self.create_mode(stream, voters, quota_bytes, true, true)
            .await
    }

    pub(super) async fn create_stream(
        &self,
        stream: StreamId,
        voters: Voters,
        quota_bytes: u64,
        immutable: bool,
    ) -> Result<()> {
        self.create_mode(stream, voters, quota_bytes, immutable, false)
            .await
    }

    async fn create_mode(
        &self,
        stream: StreamId,
        mut voters: Voters,
        quota_bytes: u64,
        immutable: bool,
        authenticated: bool,
    ) -> Result<()> {
        voters.sort_unstable();
        let genesis = Genesis {
            stream,
            voters,
            quota_bytes,
            immutable,
            authenticated,
        };
        if !genesis.valid(self.rpc.keepers()) || voters.iter().any(|id| self.retired.contains(id)) {
            return Err(JournalError::Unavailable);
        }
        let end = Instant::now() + self.deadline;
        let attempt = match self.catalog_voters {
            Some(_) => CATALOG_WRITE_ATTEMPT,
            None => self.deadline,
        };
        let reply = self
            .ask_catalog(Request::Claim(genesis), end, attempt)
            .await?;
        self.install_route(stream, reply)?;
        let bootstrap = async {
            let mut calls =
                FuturesUnordered::from_iter(voters.into_iter().map(|keeper| async move {
                    while !remaining(end).is_zero() {
                        if matches!(
                            self.rpc
                                .call_application(
                                    keeper,
                                    Request::Bootstrap(stream),
                                    remaining(end).min(ATTEMPT),
                                )
                                .await,
                            Ok(Reply::Decision(Outcome::Unit))
                        ) {
                            break;
                        }
                        sleep(Duration::from_millis(25).min(remaining(end))).await;
                    }
                }));
            while calls.next().await.is_some() {}
            std::future::pending::<Result<Outcome>>().await
        };
        let uncertain = AtomicBool::default();
        let outcome = tokio::select! {
            result = self.decide(Request::Create(stream), end, ATTEMPT, &uncertain) => result?,
            result = bootstrap => result?,
        };
        unit(outcome)
    }

    pub async fn seal(
        &self,
        stream: StreamId,
        expected: Epoch,
        writer: uuid::Uuid,
    ) -> Result<Sealed> {
        if writer.is_nil() {
            return Err(JournalError::Unavailable);
        }
        match self
            .operation(Request::Seal {
                stream,
                expected,
                writer,
            })
            .await?
        {
            Outcome::Sealed(sealed) => Ok(sealed),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Checks the catalog-claimed history mode without opening a writer.
    pub async fn require_immutable(&self, stream: StreamId) -> Result<()> {
        let route = self.route(stream, Instant::now() + self.deadline).await?;
        match route.genesis {
            Some(genesis) if genesis.immutable => Ok(()),
            Some(_) => Err(JournalError::Unsupported),
            None => Err(JournalError::Unavailable),
        }
    }

    pub async fn require_authenticated(&self, stream: StreamId) -> Result<()> {
        let route = self.route(stream, Instant::now() + self.deadline).await?;
        match route.genesis {
            Some(genesis) if genesis.authenticated => Ok(()),
            Some(_) => Err(JournalError::Unsupported),
            None => Err(JournalError::Unavailable),
        }
    }

    pub async fn catalog_history(&self) -> Result<CatalogHistory> {
        let root = self.pinned_root()?;
        if self.cluster_version().await? < CLUSTER_VERSION_AUTHENTICATED {
            return Err(JournalError::Unsupported);
        }
        let end = Instant::now() + self.deadline;
        let mut transitions = Vec::new();
        let mut genesis = None;
        loop {
            let from = transitions.len();
            let reply = self
                .ask_catalog(
                    Request::Authentication {
                        stream: CATALOG_STREAM,
                        request: AuthenticationRequest::History { from },
                    },
                    end,
                    ATTEMPT,
                )
                .await?;
            let page: HistoryPage = authentication_value(reply)?;
            if genesis
                .as_ref()
                .is_some_and(|genesis| *genesis != page.genesis)
            {
                return Err(JournalError::Corrupted);
            }
            genesis = Some(page.genesis);
            transitions.extend(page.transitions);
            if !page.more {
                let history = CatalogHistory {
                    genesis: genesis.unwrap(),
                    transitions,
                };
                history.verify(root).map_err(|_| JournalError::Corrupted)?;
                return Ok(history);
            }
            if from == transitions.len() {
                return Err(JournalError::Corrupted);
            }
        }
    }

    /// The verified catalog history and `stream`'s roster chain, which
    /// together certify the stream's heads.
    pub async fn certification(&self, stream: StreamId) -> Result<Certification> {
        let history = self.catalog_history().await?;
        let chain: Vec<SignedStreamAuthority> = if stream == CATALOG_STREAM {
            Vec::new()
        } else {
            let reply = self
                .ask_catalog(
                    Request::Authentication {
                        stream: CATALOG_STREAM,
                        request: AuthenticationRequest::StreamAuthority { stream },
                    },
                    Instant::now() + self.deadline,
                    ATTEMPT,
                )
                .await?;
            authentication_value(reply)?
        };
        history
            .verify_stream(stream, &chain)
            .map_err(|_| JournalError::Corrupted)?;
        Ok(Certification { history, stream: chain })
    }

    pub async fn authenticated_head(
        &self,
        stream: StreamId,
        size: Option<u64>,
    ) -> Result<(SignedHead, Certification)> {
        let head: SignedHead = self
            .authentication(stream, AuthenticationRequest::Head { size })
            .await?;
        if head.head.stream != stream || size.is_some_and(|size| size != head.head.size) {
            return Err(JournalError::Corrupted);
        }
        let certification = self.certification(stream).await?;
        head.verify(self.pinned_root()?, &certification)
            .map_err(|_| JournalError::Corrupted)?;
        Ok((head, certification))
    }

    pub async fn inclusion(
        &self,
        stream: StreamId,
        at: Lsn,
        size: Option<u64>,
    ) -> Result<Inclusion> {
        let included: Included = self
            .authentication(stream, AuthenticationRequest::Inclusion { at, size })
            .await?;
        if included.leaf.stream != stream
            || included.leaf.at != at
            || size.is_some_and(|size| size != included.signed_head.head.size)
        {
            return Err(JournalError::Corrupted);
        }
        let proof = Inclusion {
            leaf: included.leaf,
            path: included.path,
            signed_head: included.signed_head,
            certification: self.certification(stream).await?,
        };
        proof
            .verify(self.pinned_root()?)
            .map_err(|_| JournalError::Corrupted)?;
        Ok(proof)
    }

    pub async fn consistency(&self, earlier: SignedHead, later: SignedHead) -> Result<Consistency> {
        let stream = earlier.head.stream;
        if later.head.stream != stream || earlier.head.size > later.head.size {
            return Err(JournalError::Conflict {
                head: Lsn(later.head.size),
            });
        }
        let path = self
            .authentication(
                stream,
                AuthenticationRequest::Consistency {
                    earlier: earlier.head.size,
                    later: later.head.size,
                },
            )
            .await?;
        let proof = Consistency {
            earlier,
            later,
            path,
            certification: self.certification(stream).await?,
        };
        proof
            .verify(self.pinned_root()?)
            .map_err(|_| JournalError::Corrupted)?;
        Ok(proof)
    }

    pub async fn authenticated_archive(
        &self,
        stream: StreamId,
        size: Option<u64>,
    ) -> Result<Archive> {
        let (signed_head, certification) = self.authenticated_head(stream, size).await?;
        let through = signed_head.head.size;
        let mut tree = Tree::default();
        while tree.size() < through {
            let page: Vec<crate::stream::consensus::authenticated::Leaf> = self
                .authentication(
                    stream,
                    AuthenticationRequest::ArchivePage {
                        from: Lsn(tree.size() + 1),
                        through,
                    },
                )
                .await?;
            if page.is_empty() {
                return Err(JournalError::Corrupted);
            }
            tree.extend(page).map_err(|_| JournalError::Corrupted)?;
        }
        let archive = Archive {
            tree,
            signed_head,
            certification,
        };
        archive
            .verify(self.pinned_root()?)
            .map_err(|_| JournalError::Corrupted)?;
        Ok(archive)
    }

    async fn authentication<T: serde::de::DeserializeOwned>(
        &self,
        stream: StreamId,
        request: AuthenticationRequest,
    ) -> Result<T> {
        self.require_authenticated(stream).await?;
        match self
            .operation(Request::Authentication { stream, request })
            .await?
        {
            Outcome::Authentication(bytes) => decode(&bytes).map_err(|_| JournalError::Corrupted),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Seals an immutable stream for this authenticated writer session.
    pub async fn seal_session(
        &self,
        stream: StreamId,
        expected_writer_epoch: Epoch,
        writer_session_id: WriterSessionId,
    ) -> Result<SealReceipt> {
        match self
            .operation(Request::SealSession {
                stream,
                expected_writer_epoch,
                writer_session_id,
            })
            .await?
        {
            Outcome::Sealed(sealed)
                if expected_writer_epoch.0.checked_add(1) == Some(sealed.fence.epoch.0)
                    && sealed.fence.writer.as_u128() == writer_session_id.0 =>
            {
                Ok(SealReceipt {
                    fence: WriterFence {
                        stream,
                        writer_epoch: sealed.fence.epoch,
                        writer_session_id,
                    },
                    sealed_head_lsn: sealed.head,
                })
            }
            _ => Err(JournalError::Unavailable),
        }
    }

    pub async fn append(
        &self,
        stream: StreamId,
        fence: Fence,
        at: Lsn,
        payload: Bytes,
    ) -> Result<Lsn> {
        self.append_after(stream, fence, at, payload, false).await
    }

    /// Appends like `append`; `retried` says that an earlier call of the
    /// same append returned `Unavailable`, so it may have taken effect.
    pub(super) async fn append_after(
        &self,
        stream: StreamId,
        fence: Fence,
        at: Lsn,
        payload: Bytes,
        retried: bool,
    ) -> Result<Lsn> {
        if payload.len() > MAX_RECORD {
            return Err(JournalError::TooLarge { max: MAX_RECORD });
        }
        let request = Request::Append {
            stream,
            fence,
            at,
            payload: payload.clone(),
        };
        self.write_records(request, stream, fence, at, vec![payload], retried)
            .await
    }

    /// Sends an append or a batch. An attempt that went unanswered may have
    /// committed the records before a competing seal or a trim, and then a
    /// retry is refused `Fenced` or `Trimmed` although the records are in
    /// the stream: such a refusal is not definite. The keeper then says
    /// whether records of this writer's epoch hold exactly these payloads.
    /// When none do, or another epoch's records do, no attempt committed and
    /// none can, so the refusal stands. When they do, the outcome is unknown,
    /// not a success: an earlier, identical call may have written them, and
    /// a call that began after the fencing seal cannot have taken effect.
    /// When an operator recovery since this writer's epoch kept less than
    /// the records, an attempt may have committed and been erased by it: the
    /// keeper answers `Recovered` with the lowest loss point, which this
    /// returns, or `Unavailable`, and never a definite refusal.
    async fn write_records(
        &self,
        request: Request,
        stream: StreamId,
        fence: Fence,
        at: Lsn,
        payloads: Vec<Bytes>,
        retried: bool,
    ) -> Result<Lsn> {
        let uncertain = AtomicBool::new(retried);
        let end = Instant::now() + self.deadline;
        let refusal = match self
            .decide(request, end, ATTEMPT, &uncertain)
            .await
            .and_then(position)
        {
            Err(refusal @ (JournalError::Fenced { .. } | JournalError::Trimmed { .. }))
                if uncertain.load(Ordering::Relaxed) =>
            {
                refusal
            }
            result => return result,
        };
        let written = Request::Written {
            stream,
            fence,
            at,
            payloads,
        };
        let check = Instant::now() + self.deadline;
        match self
            .decide(written, check, ATTEMPT, &AtomicBool::default())
            .await
            .and_then(position)
        {
            Err(JournalError::Conflict { .. }) => Err(refusal),
            Err(recovered @ JournalError::Recovered { .. }) => Err(recovered),
            Ok(_) | Err(_) => Err(JournalError::Unavailable),
        }
    }

    /// Appends a contiguous group from `at` in one committed entry and
    /// returns its last LSN. The keeper applies the whole group or none of
    /// it. Use at most 256 records and 4 MiB of payload per call.
    pub async fn append_batch(
        &self,
        stream: StreamId,
        fence: Fence,
        at: Lsn,
        payloads: Vec<Bytes>,
    ) -> Result<Lsn> {
        self.append_batch_after(stream, fence, at, payloads, false)
            .await
    }

    /// Appends like `append_batch`; `retried` says that an earlier call of
    /// the same batch returned `Unavailable`.
    pub(super) async fn append_batch_after(
        &self,
        stream: StreamId,
        fence: Fence,
        at: Lsn,
        payloads: Vec<Bytes>,
        retried: bool,
    ) -> Result<Lsn> {
        if !super::state::valid_batch(&payloads) {
            return Err(JournalError::TooLarge { max: MAX_RECORD });
        }
        let request = Request::AppendBatch {
            stream,
            fence,
            at,
            payloads: payloads.clone(),
        };
        self.write_records(request, stream, fence, at, payloads, retried)
            .await
    }

    pub async fn head(&self, stream: StreamId) -> Result<Lsn> {
        position(self.operation(Request::Head(stream)).await?)
    }

    /// Discards records through `through`. A trim whose attempt went
    /// unanswered may have taken effect before a competing seal, so a
    /// `Fenced` refusal of its retry leaves the outcome unknown.
    pub async fn trim(&self, stream: StreamId, fence: Fence, through: Lsn) -> Result<()> {
        self.commit_trim(Request::Trim {
            stream,
            fence,
            through,
        })
        .await
    }

    pub async fn trim_checkpoint(
        &self,
        stream: StreamId,
        fence: Fence,
        anchor: CheckpointAnchor,
    ) -> Result<()> {
        self.commit_trim(Request::TrimCheckpoint {
            stream,
            fence,
            anchor,
        })
        .await
    }

    pub async fn install_checkpoint(
        &self,
        stream: StreamId,
        fence: Fence,
        checkpoint: CheckpointInstallation,
    ) -> Result<CheckpointReceipt> {
        let uncertain = AtomicBool::default();
        let request = Request::InstallCheckpoint {
            stream,
            fence,
            checkpoint,
        };
        match self
            .decide(request, Instant::now() + self.deadline, ATTEMPT, &uncertain)
            .await
        {
            Ok(Outcome::Checkpoint(Some(receipt))) => Ok(receipt),
            Err(JournalError::Fenced { .. } | JournalError::Conflict { .. })
                if uncertain.load(Ordering::Relaxed) =>
            {
                Err(JournalError::Unavailable)
            }
            Err(error) => Err(error),
            Ok(_) => Err(JournalError::Unavailable),
        }
    }

    pub async fn selected_checkpoint(&self, stream: StreamId) -> Result<Option<CheckpointReceipt>> {
        match self.operation(Request::SelectedCheckpoint(stream)).await? {
            Outcome::Checkpoint(receipt) => Ok(receipt),
            _ => Err(JournalError::Unavailable),
        }
    }

    pub async fn checkpoint_custody(&self, stream: StreamId) -> Result<Option<CheckpointCustody>> {
        self.request_checkpoint_custody(stream, None).await
    }

    pub async fn retain_checkpoint(
        &self,
        stream: StreamId,
        hold: CheckpointHold,
    ) -> Result<CheckpointCustody> {
        self.change_checkpoint_custody(
            stream,
            CheckpointCustody {
                hold,
                released: false,
            },
        )
        .await
    }

    pub async fn release_checkpoint(
        &self,
        stream: StreamId,
        hold: CheckpointHold,
    ) -> Result<CheckpointCustody> {
        self.change_checkpoint_custody(
            stream,
            CheckpointCustody {
                hold,
                released: true,
            },
        )
        .await
    }

    async fn change_checkpoint_custody(
        &self,
        stream: StreamId,
        order: CheckpointCustody,
    ) -> Result<CheckpointCustody> {
        match self.request_checkpoint_custody(stream, Some(order)).await? {
            Some(custody) if custody == order => Ok(custody),
            _ => Err(JournalError::Unavailable),
        }
    }

    async fn request_checkpoint_custody(
        &self,
        stream: StreamId,
        change: Option<CheckpointCustody>,
    ) -> Result<Option<CheckpointCustody>> {
        if self.cluster_version().await? < super::CLUSTER_VERSION_CHECKPOINT_CUSTODY {
            return Err(JournalError::Unsupported);
        }
        match self
            .operation(Request::CheckpointCustody { stream, change })
            .await?
        {
            Outcome::CheckpointCustody(custody) => Ok(custody),
            _ => Err(JournalError::Unavailable),
        }
    }

    async fn commit_trim(&self, request: Request) -> Result<()> {
        let uncertain = AtomicBool::default();
        match self
            .decide(request, Instant::now() + self.deadline, ATTEMPT, &uncertain)
            .await
            .and_then(unit)
        {
            Err(JournalError::Fenced { .. }) if uncertain.load(Ordering::Relaxed) => {
                Err(JournalError::Unavailable)
            }
            result => result,
        }
    }

    pub async fn delete(&self, stream: StreamId) -> Result<()> {
        unit(self.operation(Request::Delete(stream)).await?)
    }

    /// Clears the recovery fence an operator recovery left on `stream`, so
    /// writers can seal again, and returns the head. Administrators only.
    /// Idempotent: without a recovery fence it only returns the head.
    pub async fn acknowledge_recovery(&self, stream: StreamId) -> Result<Lsn> {
        position(self.operation(Request::AcknowledgeRecovery(stream)).await?)
    }

    pub async fn recovery_fence(&self, stream: StreamId) -> Result<Option<RecoveryFence>> {
        match self.operation(Request::RecoveryFence(stream)).await? {
            Outcome::RecoveryFence(fence) => Ok(fence),
            _ => Err(JournalError::Unavailable),
        }
    }

    pub async fn acknowledge_recovery_with_marker(
        &self,
        stream: StreamId,
        fence: RecoveryFence,
        payload: Bytes,
    ) -> Result<Lsn> {
        position(
            self.operation(Request::AcknowledgeRecoveryWithMarker {
                stream,
                fence,
                payload,
            })
            .await?,
        )
    }

    /// The leader's offload progress of `stream`. With `flush`, the leader
    /// first uploads every record committed when it was asked, which an
    /// online backup or export needs. Administrators only.
    pub async fn offload_status(
        &self,
        stream: StreamId,
        flush: bool,
    ) -> Result<super::OffloadStatus> {
        match self
            .operation(Request::OffloadStatus { stream, flush })
            .await?
        {
            Outcome::Offload(status) => Ok(status),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Points `stream`, freshly created and never sealed, at the records
    /// `floor..=head` already in the offload store under its lineage 0,
    /// and fences writers below `epoch`. `logkeeper admin import-stream`
    /// and `restore-stream` put the records there first.
    pub async fn restore_from_offload(
        &self,
        stream: StreamId,
        floor: Lsn,
        head: Lsn,
        epoch: crate::stream::consensus::legacy::Epoch,
    ) -> Result<Lsn> {
        position(
            self.operation(Request::Restore {
                stream,
                restore: super::state::Restore {
                    lineage: 1,
                    floor,
                    head,
                    epoch,
                    replace: true,
                },
            })
            .await?,
        )
    }

    /// Stages a timed original on one signing voter and returns its signed
    /// sync sample. Stage on the first two voters of the sorted roster.
    pub(super) async fn stage_original(
        &self,
        keeper: uuid::Uuid,
        revision: u64,
        original: crate::stream::consensus::original::TimedOriginal,
        payload: Bytes,
        session: Option<WriterFence>,
    ) -> Result<crate::stream::consensus::original::TimedSample> {
        let encoded = original.encode().to_vec();
        let request = match session {
            Some(fence) => Request::StageSessionOriginal {
                fence,
                revision,
                original: encoded,
                payload,
            },
            None => Request::StageOriginal {
                stream: original.stream,
                revision,
                original: encoded,
                payload,
            },
        };
        match self.keeper_operation(keeper, request).await? {
            Reply::Decision(outcome) => match decision(outcome)? {
                Outcome::OriginalSample(sample) => {
                    crate::stream::consensus::original::TimedSample::decode(&sample)
                        .ok_or(JournalError::Unavailable)
                }
                _ => Err(JournalError::Unavailable),
            },
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Appends a timed original with the evidence of its two signing voters.
    pub(super) async fn append_original(
        &self,
        stream: StreamId,
        fence: Fence,
        evidence: &crate::stream::consensus::original::TimedEvidence,
        payload: Bytes,
    ) -> Result<Lsn> {
        position(
            self.operation(Request::AppendOriginal {
                stream,
                fence,
                evidence: evidence.encode().to_vec(),
                payload,
            })
            .await?,
        )
    }

    /// The retained evidence of the timed record at `at`.
    pub(super) async fn prove_original(
        &self,
        stream: StreamId,
        at: Lsn,
    ) -> Result<crate::stream::consensus::original::TimedEvidence> {
        match self
            .operation(Request::ProveOriginal { stream, at })
            .await?
        {
            Outcome::OriginalEvidence(evidence) => {
                crate::stream::consensus::original::TimedEvidence::decode(&evidence)
                    .ok_or(JournalError::Unavailable)
            }
            _ => Err(JournalError::Unavailable),
        }
    }

    pub(super) async fn attest_original(
        &self,
        original: crate::stream::consensus::original::TimedOriginal,
        verifier: &dyn crate::stream::consensus::original::TimedOriginalVerifier,
    ) -> Result<crate::stream::consensus::original::TimedCommitment> {
        use crate::stream::consensus::original::TimedCommitment;

        if self.cluster_version().await? < super::CLUSTER_VERSION_TIMED_COMMITMENT {
            return Err(JournalError::Unsupported);
        }
        match self
            .operation(Request::AttestOriginal {
                stream: original.stream,
                at: original.at,
            })
            .await?
        {
            Outcome::TimedCommitment(bytes) => TimedCommitment::decode(&bytes)
                .filter(|proof| proof.verify(self.catalog, original, verifier).is_some())
                .ok_or(JournalError::Unavailable),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Reads the local generation to use in a conditional retirement.
    pub async fn replica_generation(&self, stream: StreamId, keeper: uuid::Uuid) -> Result<u64> {
        match self
            .keeper_operation(keeper, Request::LocalCopy(stream))
            .await?
        {
            Reply::Generation(generation) => Ok(generation),
            Reply::Decision(Outcome::Refused(error)) => Err(error),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Retires one exact local copy after its keeper verifies fresh exclusion
    /// with the current placement authority.
    pub async fn retire_copy(
        &self,
        stream: StreamId,
        keeper: uuid::Uuid,
        authority: uuid::Uuid,
        revision: u64,
        generation: u64,
    ) -> Result<()> {
        match self
            .keeper_operation(
                keeper,
                Request::RetireCopy {
                    stream,
                    authority,
                    revision,
                    generation,
                },
            )
            .await?
        {
            Reply::Decision(outcome) => unit(decision(outcome)?),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Asks the stream's leader to hand leadership to `keeper`. The leader
    /// does so when `keeper` has matched its log and no hand-off happened in
    /// the last minute; either way the call succeeds.
    pub async fn prefer_leader(&self, stream: StreamId, keeper: uuid::Uuid) -> Result<()> {
        unit(decision(
            self.operation(Request::PreferLeader { stream, keeper })
                .await?,
        )?)
    }

    /// Reads the finalized cluster feature level from the catalog.
    pub async fn cluster_version(&self) -> Result<u32> {
        let end = Instant::now() + self.deadline;
        match self
            .ask_catalog(Request::ClusterVersion, end, ATTEMPT)
            .await?
        {
            Reply::ClusterVersion(version) => Ok(version),
            Reply::Decision(Outcome::Refused(error)) => Err(error),
            Reply::Unsupported(_) => Err(JournalError::Unsupported),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Advances the finalized cluster feature level to `version`.
    /// Administrators only. `Unsupported` when a keeper in the inventory
    /// lacks `version`; `Unavailable`, worth retrying, when one did not
    /// answer.
    pub async fn finalize_version(&self, version: u32) -> Result<u32> {
        let end = Instant::now() + self.deadline;
        let attempt = match self.catalog_voters {
            Some(_) => CATALOG_WRITE_ATTEMPT,
            None => self.deadline,
        };
        match self
            .ask_catalog(Request::FinalizeVersion(version), end, attempt)
            .await?
        {
            Reply::ClusterVersion(finalized) => Ok(finalized),
            Reply::Decision(Outcome::Refused(error)) => Err(error),
            Reply::Unsupported(_) => Err(JournalError::Unsupported),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Bumps `keeper`'s epoch in the catalog, which ends every liveness
    /// lease it holds: it stops leading and serving until it rejoins under
    /// the new epoch and certifies its copies again. Administrators only;
    /// refused as unsupported until leases are finalized.
    pub async fn fence_keeper(&self, keeper: uuid::Uuid) -> Result<()> {
        let end = Instant::now() + self.deadline;
        let attempt = match self.catalog_voters {
            Some(_) => CATALOG_WRITE_ATTEMPT,
            None => self.deadline,
        };
        match self
            .ask_catalog(Request::FenceKeeper(keeper), end, attempt)
            .await?
        {
            Reply::Decision(outcome) => unit(decision(outcome)?),
            Reply::Unsupported(_) => Err(JournalError::Unsupported),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// Clears a durable corruption quarantine marker for `stream` on `keeper`.
    /// Administrators only.
    pub async fn clear_quarantine(&self, keeper: uuid::Uuid, stream: StreamId) -> Result<()> {
        match self
            .keeper_operation(keeper, Request::ClearQuarantine(stream))
            .await?
        {
            Reply::Decision(outcome) => unit(decision(outcome)?),
            Reply::Unsupported(_) => Err(JournalError::Unsupported),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// The status `keeper` reports about itself and its replica of `stream`.
    pub async fn keeper_status(
        &self,
        keeper: uuid::Uuid,
        stream: StreamId,
    ) -> Result<KeeperStatus> {
        match self
            .keeper_operation(keeper, Request::KeeperStatus(stream))
            .await?
        {
            Reply::Status(status) if status.keeper == keeper => Ok(status),
            _ => Err(JournalError::Unavailable),
        }
    }

    /// The keeper that last decided a request on `stream`, which was its
    /// leader then.
    pub fn leader(&self, stream: StreamId) -> Option<uuid::Uuid> {
        self.routes
            .lock()
            .get(&stream)
            .and_then(|route| route.leader)
    }

    /// The voters the catalog assigned to `stream`, or `None` when the
    /// catalog has none.
    pub(super) async fn claimed_voters(&self, stream: StreamId) -> Result<Option<Voters>> {
        let end = Instant::now() + self.deadline;
        match self.refresh(stream, end).await {
            Ok(route) => Ok(route.genesis.map(|genesis| genesis.voters)),
            Err(JournalError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn keeper_operation(&self, keeper: uuid::Uuid, request: Request) -> Result<Reply> {
        let deadline = Instant::now() + self.deadline;
        // Drop any old pooled channels before opening a fresh one after a restart.
        for _ in 0..5 {
            let budget = remaining(deadline).min(ATTEMPT);
            if budget.is_zero() {
                break;
            }
            match self
                .rpc
                .call_application(keeper, request.clone(), budget)
                .await
            {
                Ok(Reply::Unsupported(_)) => return Err(JournalError::Unsupported),
                Ok(reply) => return Ok(reply),
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    return Err(JournalError::Unsupported);
                }
                Err(_) => (),
            }
        }
        Err(JournalError::Unavailable)
    }

    /// Reads the finalized configuration through the stream's leader.
    pub async fn configuration(&self, stream: StreamId) -> Result<Configuration> {
        configuration(self.operation(Request::Configuration(stream)).await?)
    }

    /// Replaces the voters at the expected finalized revision. Retry with the
    /// same revision and target after uncertainty. Once a later replacement
    /// finalizes, an older revision conflicts.
    pub async fn replace(
        &self,
        stream: StreamId,
        expected: u64,
        mut voters: Voters,
    ) -> Result<Configuration> {
        voters.sort_unstable();
        configuration(
            self.operation(Request::Replace {
                stream,
                expected,
                voters,
            })
            .await?,
        )
    }

    async fn operation(&self, request: Request) -> Result<Outcome> {
        self.decide(
            request,
            Instant::now() + self.deadline,
            ATTEMPT,
            &AtomicBool::default(),
        )
        .await
    }

    /// Sends `request` until a keeper decides it. Sets `uncertain` when an
    /// attempt went unanswered or was answered `Unavailable`, so it may
    /// have taken effect before the deciding one.
    async fn decide(
        &self,
        request: Request,
        end: Instant,
        attempt: Duration,
        uncertain: &AtomicBool,
    ) -> Result<Outcome> {
        let stream = request.stream();
        let mut route = self.route(stream, end).await?;
        let mut saw_corrupted = false;
        let mut saw_unavailable = false;
        while !remaining(end).is_zero() {
            let mut visited = BTreeSet::new();
            let mut contacts = route.contacts.iter().copied();
            let mut preferred = route.leader;
            let call = |keeper| {
                let request = request.clone();
                async move {
                    let reply = self
                        .rpc
                        .call_application(keeper, request, remaining(end).min(attempt))
                        .await;
                    (keeper, reply)
                }
            };
            while !remaining(end).is_zero() {
                let mut calls = FuturesUnordered::new();
                if let Some(leader) = preferred.take()
                    && visited.insert(leader)
                {
                    calls.push(call(leader));
                } else {
                    for keeper in contacts
                        .by_ref()
                        .filter(|id| visited.insert(*id))
                        .take(ROUTE_FANOUT)
                    {
                        calls.push(call(keeper));
                    }
                }
                if calls.is_empty() {
                    break;
                }
                while let Some((keeper, reply)) = calls.next().await {
                    match reply {
                        Ok(Reply::Leader(Some(leader)))
                            if self.rpc.keepers().contains_key(&leader)
                                && visited.insert(leader) =>
                        {
                            saw_unavailable = true;
                            calls.push(call(leader));
                        }
                        Ok(Reply::Decision(Outcome::Refused(JournalError::Corrupted))) => {
                            saw_corrupted = true;
                        }
                        Ok(Reply::Unsupported(_)) => return Err(JournalError::Unsupported),
                        Err(ref error) if error.kind() == io::ErrorKind::Unsupported => {
                            return Err(JournalError::Unsupported);
                        }
                        Ok(Reply::Decision(Outcome::Refused(JournalError::Unavailable)))
                        | Err(_) => {
                            saw_unavailable = true;
                            uncertain.store(true, Ordering::Relaxed);
                        }
                        Ok(Reply::Decision(outcome)) => {
                            self.routes
                                .lock()
                                .entry(stream)
                                .or_insert_with(|| route.clone())
                                .leader = Some(keeper);
                            return decision(outcome);
                        }
                        _ => saw_unavailable = true,
                    }
                }
            }
            sleep(Duration::from_millis(25).min(remaining(end))).await;
            route = self.resolve(stream, end).await?;
            route.leader = None;
        }
        if saw_corrupted && !saw_unavailable {
            Err(JournalError::Corrupted)
        } else {
            Err(JournalError::Unavailable)
        }
    }

    async fn route(&self, stream: StreamId, end: Instant) -> Result<Route> {
        let cached = self.routes.lock().get(&stream).cloned();
        match cached {
            Some(route) => Ok(route),
            None => self.resolve(stream, end).await,
        }
    }

    async fn resolve(&self, stream: StreamId, end: Instant) -> Result<Route> {
        match self.refresh(stream, end).await {
            Err(JournalError::Unavailable) => Ok(Route {
                genesis: None,
                preferred: None,
                contacts: self.rpc.keepers().keys().copied().collect(),
                leader: None,
            }),
            result => result,
        }
    }

    async fn refresh(&self, stream: StreamId, end: Instant) -> Result<Route> {
        let reply = self
            .ask_catalog(
                Request::Locate(stream),
                Instant::now() + remaining(end) / 4,
                ATTEMPT,
            )
            .await?;
        self.install_route(stream, reply)
    }

    /// Asks the catalog keeper, or the replicated catalog's voters until one
    /// answers, giving each call at most `attempt`. Repair may have replaced
    /// every configured voter, so the other keepers follow them.
    async fn ask_catalog(
        &self,
        request: Request,
        end: Instant,
        attempt: Duration,
    ) -> Result<Reply> {
        let Some(voters) = self.catalog_voters else {
            for _ in 0..3 {
                let budget = remaining(end).min(attempt);
                if budget.is_zero() {
                    break;
                }
                match self
                    .rpc
                    .call_application(self.catalog, request.clone(), budget)
                    .await
                {
                    Ok(Reply::Unsupported(_)) => return Err(JournalError::Unsupported),
                    Ok(reply) => return Ok(reply),
                    Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                        return Err(JournalError::Unsupported);
                    }
                    Err(_) => sleep(Duration::from_millis(25).min(remaining(end))).await,
                }
            }
            return Err(JournalError::Unavailable);
        };
        let order = self
            .catalog_leader
            .lock()
            .iter()
            .copied()
            .chain(voters)
            .chain(self.rpc.keepers().keys().copied())
            .collect::<Vec<_>>();
        let claim = matches!(request, Request::Claim(_));
        let (keeper, reply) = super::catalog::ask(&order, end, |keeper| {
            let request = request.clone();
            async move {
                self.rpc
                    .call_application(keeper, request, remaining(end).min(attempt))
                    .await
            }
        })
        .await
        .ok_or(JournalError::Unavailable)?;
        if matches!(reply, Reply::Unsupported(_)) {
            return Err(JournalError::Unsupported);
        }
        // A keeper found past the configured voters is remembered for every
        // request, since they no longer host the catalog.
        if claim || !voters.contains(&keeper) {
            *self.catalog_leader.lock() = Some(keeper);
        }
        Ok(reply)
    }

    fn install_route(&self, stream: StreamId, reply: Reply) -> Result<Route> {
        match reply {
            Reply::Catalog(genesis, contacts)
                if genesis.stream == stream
                    && genesis.valid_with_retired(self.rpc.keepers(), &self.retired) =>
            {
                let mut routes = self.routes.lock();
                let route = routes.entry(stream).or_insert_with(|| Route {
                    genesis: Some(genesis.clone()),
                    contacts: Vec::new(),
                    leader: None,
                    preferred: None,
                });
                if route
                    .genesis
                    .as_ref()
                    .is_some_and(|known| known != &genesis)
                {
                    return Err(JournalError::Unavailable);
                }
                route.genesis = Some(genesis);
                route.contacts = contacts
                    .into_iter()
                    .filter(|id| self.rpc.keepers().contains_key(id))
                    .collect();
                Ok(route.clone())
            }
            Reply::Decision(Outcome::Refused(error)) => Err(error),
            _ => Err(JournalError::Unavailable),
        }
    }
}

fn remaining(end: Instant) -> Duration {
    end.saturating_duration_since(Instant::now())
}

fn decision(outcome: Outcome) -> Result<Outcome> {
    match outcome {
        Outcome::Refused(error) => Err(error),
        success => Ok(success),
    }
}

fn unit(outcome: Outcome) -> Result<()> {
    match outcome {
        Outcome::Unit => Ok(()),
        _ => Err(JournalError::Unavailable),
    }
}

fn configuration(outcome: Outcome) -> Result<Configuration> {
    match outcome {
        Outcome::Configuration(configuration) => Ok(configuration),
        _ => Err(JournalError::Unavailable),
    }
}

fn position(outcome: Outcome) -> Result<Lsn> {
    match outcome {
        Outcome::At(position) => Ok(position),
        _ => Err(JournalError::Unavailable),
    }
}
