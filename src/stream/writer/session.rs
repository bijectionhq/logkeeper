//! An asynchronous writer session over the kernel proposer machines.

mod authority;
mod certification;
mod holder;
#[cfg(all(test, feature = "testing"))]
mod tests;
mod watch;

use std::{collections::HashMap, future::Future, sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::next::{
    BoxFuture, Epoch, Genesis, Guard, Journal, JournalError, Lsn, Mode, Page, Reader, Result,
    StreamId, Tenure, View,
};
use journal_history::{
    KeeperId,
    attest::{Anchor, Authority, JournalProof, Leaf, VerifiedChain},
    kernel::{Ballot, Genesis as KernelGenesis, Member, Zone},
};
use parking_lot::{Mutex, RwLock};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use super::super::{
    kwire::Transport,
    placement::{MemberStatus, due, kernel::destination},
    proposer::{
        access, create,
        driver::{
            RPC_TIMEOUT,
            next::{KernelCalls, RoundStop, contract_error, drive_round},
        },
        holder::Success,
        observe::{Observe, ObserveFrontier, ObserveMode, ObserveOutcome, ObservedView},
        outcome::Failure,
        read,
        seal::{Known, RetiredBallots, Seal, SealOutcome, SealRoute},
    },
};
pub(crate) use authority::NetworkAuthority;
use authority::{Basis, Cache, Proofs};
use holder::{Command, HolderHandle, ProposedRefusal};

/// Supplies proof material from the deployment's named keeper endpoints.
/// The session authenticates every returned proof against its own anchor.
pub trait AuthoritySource: Send + Sync {
    fn locate(&self, stream: StreamId) -> BoxFuture<'_, Result<Authority>>;
    fn roster(&self) -> BoxFuture<'_, Result<JournalProof>>;
}

/// A next journal handle. Clones share a proposal and the same stream sessions.
#[derive(Clone)]
pub struct Writer(Arc<Session>);

struct Session {
    transport: Arc<dyn Transport>,
    proofs: Proofs,
    proposal: u128,
    streams: Mutex<HashMap<StreamId, Arc<Stream>>>,
    shutdown: CancellationToken,
}

impl Session {
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {}
                _ = task => {}
            }
        });
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[derive(Default)]
struct Stream {
    authority: Cache,
    elections: AsyncMutex<Elections>,
    holder: RwLock<Option<HolderHandle>>,
}

#[derive(Default)]
struct Elections {
    retired: RetiredBallots,
    retries: HashMap<Ballot, Election>,
}

struct Election {
    seal: Seal<Bytes>,
    calls: KernelCalls,
    guard: Guard,
}

struct Observation {
    calls: KernelCalls,
    frontier: ObserveFrontier,
}

impl Writer {
    fn observation(&self, stream: StreamId) -> Observation {
        Observation {
            calls: KernelCalls::new(self.0.transport.clone(), stream),
            frontier: ObserveFrontier::default(),
        }
    }

    /// Open a session over the deployment's named keeper endpoints.
    pub fn from_keepers(
        transport: Arc<dyn Transport>,
        anchor: Arc<Anchor>,
        keepers: Vec<KeeperId>,
    ) -> Self {
        let proofs = Arc::new(NetworkAuthority::new(
            anchor.clone(),
            transport,
            move || keepers.clone(),
        ));
        Self::new(proofs.clone(), anchor, proofs)
    }

    pub fn new(
        transport: Arc<dyn Transport>,
        anchor: Arc<Anchor>,
        proofs: Arc<dyn AuthoritySource>,
    ) -> Self {
        Self::with_proposal(transport, anchor, proofs, uuid::Uuid::new_v4().as_u128())
    }

    pub(crate) fn with_proposal(
        transport: Arc<dyn Transport>,
        anchor: Arc<Anchor>,
        proofs: Arc<dyn AuthoritySource>,
        proposal: u128,
    ) -> Self {
        Self(Arc::new(Session {
            transport,
            proofs: Proofs::new(anchor, proofs),
            proposal,
            streams: Mutex::default(),
            shutdown: CancellationToken::new(),
        }))
    }

    pub fn anchor(&self) -> &Anchor {
        &self.0.proofs.anchor
    }

    pub async fn verified_chain(&self, stream: StreamId) -> Result<VerifiedChain> {
        let state = self.stream(stream);
        Ok(self.locate(stream, &state).await?.chain().clone())
    }

    #[cfg(feature = "testing")]
    pub(crate) async fn verified_authority(
        &self,
        stream: StreamId,
    ) -> Result<(VerifiedChain, Authority)> {
        let state = self.stream(stream);
        let basis = self.locate(stream, &state).await?;
        Ok((basis.chain().clone(), basis.source().clone()))
    }

    fn stream(&self, stream: StreamId) -> Arc<Stream> {
        self.0.streams.lock().entry(stream).or_default().clone()
    }

    fn ballot(&self, epoch: Epoch, tenure: Tenure) -> Ballot {
        Ballot {
            epoch: epoch.0,
            identity: self.0.transport.identity_id(),
            proposal: self.0.proposal,
            tenure,
        }
    }

    async fn locate(&self, stream: StreamId, state: &Stream) -> Result<Arc<Basis>> {
        self.0.proofs.locate(stream, &state.authority).await
    }

    async fn basis(&self, stream: StreamId, state: &Stream) -> Result<Arc<Basis>> {
        match state.authority.get() {
            Some(basis) => Ok(basis),
            None => self.locate(stream, state).await,
        }
    }

    async fn create_stream(&self, genesis: Genesis) -> Result<StreamId> {
        let stream = genesis.stream_id();
        let genesis =
            KernelGenesis::decode(genesis.as_bytes()).map_err(|_| JournalError::Corrupted)?;
        let state = self.stream(stream);
        let journal = if genesis.roster_at == Lsn(0) {
            JournalProof::default()
        } else {
            self.0.proofs.source.roster().await?
        };
        if (journal.roster_records.len() as u64) < genesis.roster_at.0 {
            return Err(JournalError::Unavailable);
        }
        let source = Authority {
            journal,
            genesis,
            links: Vec::new(),
        };
        let basis = Basis::verify(self.anchor(), stream, source)?;
        let joined = create::join(self.0.transport.clone(), stream, &basis.source().genesis).await;
        if matches!(joined, Err(JournalError::Unavailable)) {
            self.locate(stream, &state)
                .await
                .map_err(|error| match error {
                    JournalError::NotFound => JournalError::Unavailable,
                    error => error,
                })?;
        } else {
            joined?;
            state.authority.install(self.anchor(), basis)?;
        }
        let view = self
            .observe(
                stream,
                &state,
                ObserveMode::Linearizable(None),
                &mut self.observation(stream),
            )
            .await?;
        if view.ended {
            return Err(JournalError::Ended { size: view.head });
        }
        Ok(stream)
    }

    async fn observe(
        &self,
        stream: StreamId,
        state: &Stream,
        mode: ObserveMode,
        operation: &mut Observation,
    ) -> Result<ObservedView> {
        let mut basis = self.basis(stream, state).await?;
        loop {
            let mut observe =
                Observe::new(known(&basis), mode, 32).with_frontier(operation.frontier);
            let stopped = drive_round(&mut operation.calls, |event| observe.advance(event)).await;
            operation.frontier = observe.frontier();
            operation.calls.clear_pending_observations();
            match stopped {
                RoundStop::Resolved(ObserveOutcome::Observed { view, .. }) => {
                    return Ok(view);
                }
                RoundStop::Resolved(ObserveOutcome::Refused(Failure::Unavailable))
                | RoundStop::Locate
                | RoundStop::Exhausted => {
                    let next = self
                        .locate(stream, state)
                        .await
                        .map_err(|error| match error {
                            JournalError::NotFound => JournalError::Unavailable,
                            error => error,
                        })?;
                    if Arc::ptr_eq(&basis, &next) {
                        return Err(JournalError::Unavailable);
                    }
                    basis = next;
                }
                RoundStop::Resolved(ObserveOutcome::Refused(failure)) => {
                    return Err(contract_error(failure));
                }
            }
        }
    }

    pub(crate) async fn seal_with_tenure(
        &self,
        stream: StreamId,
        epoch: Epoch,
        tenure: Tenure,
        guard: Guard,
    ) -> Result<Lsn> {
        let ballot = self.ballot(epoch, tenure);
        let state = self.stream(stream);
        let mut elections = state.elections.lock().await;
        let current = state.holder.read().clone();
        match elections
            .retired
            .route(ballot, current.as_ref().map(HolderHandle::ballot))
        {
            SealRoute::Publish => {
                let holder = current.as_ref().expect("route selected the open holder");
                let Success::Published(head) = holder.call(Command::Publish).await? else {
                    return Err(JournalError::Unavailable);
                };
                holder.certify();
                return Ok(head);
            }
            SealRoute::Retired => {
                return Err(contract_error(elections.retired.retired_outcome(ballot)));
            }
            SealRoute::Elect => {}
        }

        let mut basis = self.basis(stream, &state).await?;
        let attempt = elections
            .retries
            .entry(ballot)
            .or_insert_with(|| self.election(stream, &basis, ballot, guard));
        if attempt.guard != guard && !attempt.calls.sent_accept() {
            *attempt = self.election(stream, &basis, ballot, guard);
        }
        loop {
            // Keep the machine in the stream cache while driving it. Cancelling
            // the caller can leave an Accept in flight at a keeper.
            let attempt = elections
                .retries
                .get_mut(&ballot)
                .expect("seal attempt was installed");
            match drive_round(&mut attempt.calls, |event| attempt.seal.advance(event)).await {
                RoundStop::Resolved(SealOutcome::Sealed { holder, head, .. }) => {
                    let calls = elections
                        .retries
                        .remove(&ballot)
                        .expect("completed seal attempt")
                        .calls;
                    if let Some(previous) = current {
                        elections.retired.retire(previous.ballot(), Some(ballot));
                        previous.retire(holder.published_entries().to_vec(), ballot);
                    }
                    let obsolete: Vec<_> = elections
                        .retries
                        .keys()
                        .copied()
                        .filter(|old| old.epoch < ballot.epoch)
                        .collect();
                    for old in obsolete {
                        elections.retries.remove(&old);
                        elections.retired.retire(old, Some(ballot));
                    }
                    let incidents = (tenure == Tenure::Writer)
                        .then(|| watch::start(&self.0, &state, stream, ballot));
                    let refresh = certification::start(&self.0, &state, stream, ballot);
                    let replacement =
                        HolderHandle::start(calls, ballot, holder, incidents, refresh);
                    *state.holder.write() = Some(replacement.clone());
                    replacement.certify();
                    return Ok(head);
                }
                RoundStop::Resolved(SealOutcome::Refused(Failure::Unavailable))
                | RoundStop::Locate
                | RoundStop::Exhausted => {
                    // A fresh basis can restart promise/fetch. An attempted
                    // install keeps the holder and exact seed for this ballot.
                    if attempt.calls.sent_accept() {
                        return Err(JournalError::Unavailable);
                    }
                    let Ok(next) = self.locate(stream, &state).await else {
                        return Err(JournalError::Unavailable);
                    };
                    if Arc::ptr_eq(&basis, &next) {
                        return Err(JournalError::Unavailable);
                    }
                    basis = next;
                    elections
                        .retries
                        .insert(ballot, self.election(stream, &basis, ballot, guard));
                }
                RoundStop::Resolved(SealOutcome::Refused(failure)) => {
                    elections.retries.remove(&ballot);
                    if matches!(failure, Failure::Fenced(_)) {
                        return Err(access::seal_fence(ballot, &known(&basis)));
                    }
                    if let Failure::Active { quiet_ms } = failure
                        && tenure == Tenure::Writer
                    {
                        let observed = self.confirm_published_cut(stream, &state, ballot).await;
                        return Err(access::confirm_writer_activity(
                            ballot,
                            guard,
                            quiet_ms,
                            observed.as_ref(),
                        ));
                    }
                    return Err(contract_error(failure));
                }
            }
        }
    }

    fn election(&self, stream: StreamId, basis: &Basis, ballot: Ballot, guard: Guard) -> Election {
        Election {
            seal: Seal::new(known(basis), ballot, guard, |bytes| {
                Leaf::new(bytes).payload_sha256
            }),
            calls: KernelCalls::new(self.0.transport.clone(), stream),
            guard,
        }
    }

    async fn mutate(&self, stream: StreamId, epoch: Epoch, command: Command) -> Result<Success> {
        let state = self.stream(stream);
        let ballot = self.ballot(epoch, Tenure::Writer);
        let holder = state.holder.read().clone();
        if let Some(holder) = holder
            && holder.ballot() == ballot
        {
            let first = match &command {
                Command::Append { at, records } if !records.is_empty() => Some(*at),
                _ => None,
            };
            return match holder.invoke(command).await {
                Ok(success) => {
                    holder.certify();
                    Ok(success)
                }
                Err(ProposedRefusal { failure, published }) => {
                    let unresolved_append_at = if failure == Failure::Unavailable {
                        first
                    } else {
                        None
                    };
                    if !access::requires_confirmation(failure) && unresolved_append_at.is_none() {
                        return Err(contract_error(failure));
                    }
                    Err(self
                        .confirm_refusal(
                            stream,
                            &state,
                            ballot,
                            failure,
                            published,
                            unresolved_append_at,
                        )
                        .await)
                }
            };
        }
        {
            let elections = state.elections.lock().await;
            if elections.retired.route(ballot, None) == SealRoute::Retired {
                return Err(contract_error(elections.retired.retired_outcome(ballot)));
            }
        }
        let basis = self.basis(stream, &state).await?;
        let mut failure =
            access::refusal(&*self.0.transport, stream, ballot, basis.chain().ensemble()).await;
        if matches!(failure, Failure::Unavailable)
            && let Ok(next) = self.locate(stream, &state).await
            && !Arc::ptr_eq(&basis, &next)
        {
            failure =
                access::refusal(&*self.0.transport, stream, ballot, next.chain().ensemble()).await;
        }
        if failure == Failure::Unauthorized {
            return Err(contract_error(failure));
        }
        Err(self
            .confirm_refusal(stream, &state, ballot, failure, None, None)
            .await)
    }

    async fn confirm_refusal(
        &self,
        stream: StreamId,
        state: &Stream,
        ballot: Ballot,
        failure: Failure,
        published: Option<access::PublishedCut>,
        unresolved_append_at: Option<Lsn>,
    ) -> JournalError {
        match self.confirm_published_cut(stream, state, ballot).await {
            Some(observed) => {
                access::confirm_refusal(ballot, failure, published, unresolved_append_at, &observed)
            }
            None => JournalError::Unavailable,
        }
    }

    async fn confirm_published_cut(
        &self,
        stream: StreamId,
        state: &Stream,
        ballot: Ballot,
    ) -> Option<ObservedView> {
        let mut observation = self.observation(stream);
        let confirmation = self.observe(
            stream,
            state,
            ObserveMode::Linearizable(Some(ballot)),
            &mut observation,
        );
        tokio::time::timeout(RPC_TIMEOUT, confirmation)
            .await
            .ok()?
            .ok()
    }

    pub(crate) async fn move_slot(
        &self,
        stream: StreamId,
        slot: usize,
        replacement: (Member, Zone),
        roster_at: Lsn,
    ) -> Result<()> {
        let holder = self
            .stream(stream)
            .holder
            .read()
            .clone()
            .ok_or(JournalError::Unavailable)?;
        let slot = u8::try_from(slot).map_err(|_| JournalError::Unavailable)?;
        let result = holder
            .call(Command::Move {
                slot,
                replacement,
                roster_at,
                expected: None,
            })
            .await?;
        if !matches!(result, Success::Moved(_)) {
            return Err(JournalError::Unavailable);
        }
        holder.certify();
        Ok(())
    }

    pub(crate) async fn watch(
        &self,
        chain: &VerifiedChain,
        status: &[MemberStatus],
        unavailable: &[KeeperId],
        lane_timeout_ms: u64,
    ) -> Result<bool> {
        let holder = self
            .stream(chain.stream())
            .holder
            .read()
            .clone()
            .ok_or(JournalError::Unavailable)?;
        Self::watch_holder(&holder, chain, status, unavailable, lane_timeout_ms).await
    }

    async fn watch_holder(
        holder: &HolderHandle,
        chain: &VerifiedChain,
        status: &[MemberStatus],
        unavailable: &[KeeperId],
        lane_timeout_ms: u64,
    ) -> Result<bool> {
        let Some(command) = move_for(chain, status, unavailable, lane_timeout_ms)? else {
            return Ok(false);
        };
        let result = holder.call(command).await?;
        if !matches!(result, Success::Moved(_)) {
            return Err(JournalError::Unavailable);
        }
        holder.certify();
        Ok(true)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn can_move(
        chain: &VerifiedChain,
        status: &[MemberStatus],
        unavailable: &[KeeperId],
    ) -> Result<bool> {
        Ok(move_for(chain, status, unavailable, 0)?.is_some())
    }
}

impl Reader for Writer {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>> {
        Box::pin(async move {
            let state = self.stream(stream);
            let mut observation = self.observation(stream);
            if mode == Mode::Acknowledged {
                return self
                    .observe(stream, &state, ObserveMode::Acknowledged, &mut observation)
                    .await
                    .map(contract_view);
            }

            // Read the caller's ballot and observe under the same local
            // election lock. A concurrent seal can publish before replacing
            // the holder, so its epoch might otherwise be observed as foreign.
            let _elections = state.elections.lock().await;
            let mut caller = state
                .holder
                .read()
                .as_ref()
                .map(HolderHandle::ballot)
                .filter(|ballot| ballot.tenure == Tenure::Writer);
            let mut view = self
                .observe(
                    stream,
                    &state,
                    ObserveMode::Linearizable(caller),
                    &mut observation,
                )
                .await?;
            let attribute = async {
                while !view.mine
                    && view.tenure == Some(Tenure::Writer)
                    && let Some(epoch) = view.epoch
                {
                    let ballot = self.ballot(Epoch(epoch), Tenure::Writer);
                    if caller == Some(ballot) {
                        break;
                    }
                    // Attribute the published seal even before this session
                    // has installed its local holder.
                    caller = Some(ballot);
                    view = self
                        .observe(
                            stream,
                            &state,
                            ObserveMode::Linearizable(caller),
                            &mut observation,
                        )
                        .await?;
                }
                Ok(contract_view(view))
            };
            tokio::time::timeout(RPC_TIMEOUT, attribute)
                .await
                .map_err(|_| JournalError::Unavailable)?
        })
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>> {
        Box::pin(async move {
            let state = self.stream(stream);
            let basis = self.basis(stream, &state).await?;
            let result = read::next::run(
                &*self.0.transport,
                stream,
                &basis.keepers(),
                from,
                max,
                wait,
            )
            .await;
            if !matches!(result, Err(JournalError::Unavailable)) {
                return result;
            }
            let next = self.locate(stream, &state).await?;
            if Arc::ptr_eq(&basis, &next) {
                return result;
            }
            read::next::run(
                &*self.0.transport,
                stream,
                &next.keepers(),
                from,
                max,
                Duration::ZERO,
            )
            .await
        })
    }
}

impl Journal for Writer {
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>> {
        Box::pin(self.create_stream(genesis))
    }

    fn seal(&self, stream: StreamId, epoch: Epoch, guard: Guard) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(self.seal_with_tenure(stream, epoch, Tenure::Writer, guard))
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            match self
                .mutate(stream, epoch, Command::Append { at, records })
                .await?
            {
                Success::Appended(at) => Ok(at),
                _ => Err(JournalError::Unavailable),
            }
        })
    }

    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match self
                .mutate(stream, epoch, Command::Trim { through })
                .await?
            {
                Success::Trimmed => Ok(()),
                _ => Err(JournalError::Unavailable),
            }
        })
    }

    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match self.mutate(stream, epoch, Command::End { size }).await? {
                Success::Ended => Ok(()),
                _ => Err(JournalError::Unavailable),
            }
        })
    }
}

fn contract_view(view: ObservedView) -> View {
    View {
        head: view.head,
        floor: view.floor,
        epoch: view.epoch.map(Epoch),
        tenure: view.tenure,
        mine: view.mine,
        ended: view.ended,
        retained_bytes: Some(view.retained_bytes),
    }
}

fn known(basis: &Basis) -> Known {
    let source = basis.source();
    Known {
        genesis: source.genesis.clone(),
        links: source
            .links
            .iter()
            .map(|link| link.link.entry.clone())
            .collect(),
    }
}

fn move_for(
    chain: &VerifiedChain,
    status: &[MemberStatus],
    unavailable: &[KeeperId],
    lane_timeout_ms: u64,
) -> Result<Option<Command>> {
    let Some(cause) = due(status, lane_timeout_ms) else {
        return Ok(None);
    };
    let roster_at = chain.roster_end();
    let roster = chain.roster_at(roster_at).ok_or(JournalError::Corrupted)?;
    let Some((member, zone)) = destination(
        roster.map(|entry| (entry.member, &entry.zone)),
        chain.stream(),
        chain.ensemble(),
        cause,
        unavailable,
    ) else {
        return Ok(None);
    };
    let slot = cause.slot();
    let expected = chain.ensemble().get(slot).ok_or(JournalError::Corrupted)?.0;
    let slot = u8::try_from(slot).map_err(|_| JournalError::Corrupted)?;
    Ok(Some(Command::Move {
        slot,
        replacement: (member, zone.clone()),
        roster_at,
        expected: Some(expected),
    }))
}
