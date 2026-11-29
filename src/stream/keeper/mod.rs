//! A durable keeper for many streams. The keeper serializes decisions and WAL
//! rounds, and signs each round's committed statements once.
mod chain;
mod checkpoint;
mod checkpoint_bytes;
pub mod durability;
mod ledger;
#[cfg(test)]
pub(super) mod memory;
mod round;
mod rules;
mod state;
mod sweep;
mod timed;

mod wal;
mod wal_bytes;
mod wal_layout;

#[cfg(feature = "stream")]
pub use ledger::legacy::Authentication;
pub use round::History;
pub use rules::Limits;
#[cfg(feature = "stream")]
pub(super) use rules::record_charge;
pub use sweep::{Sweep, SweepError, sweep_idle};

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    path::Path,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use tokio::sync::{mpsc, oneshot, watch};

use self::{
    rules::Decision,
    state::Stream,
    wal::{FRAME_OVERHEAD, MAX_IDENTITY_BYTES, Round, Wal},
};
use journal_history::Leaf;
#[cfg(test)]
use journal_history::Signer;
use super::{
    codec,
    timed::{TimedOriginalClock, TimedOriginalVerifier},
    wire::*,
};

type CallResult = Result<Reply, TransportError>;

/// Optional policy for the authenticated certificate identity.
pub trait SealPolicy: Send + Sync + 'static {
    fn allow(&self, identity: &Identity, stream: StreamId, epoch: Epoch) -> bool;
}

impl<F> SealPolicy for F
where
    F: Fn(&Identity, StreamId, Epoch) -> bool + Send + Sync + 'static,
{
    fn allow(&self, identity: &Identity, stream: StreamId, epoch: Epoch) -> bool {
        self(identity, stream, epoch)
    }
}

struct Allow;
impl SealPolicy for Allow {
    fn allow(&self, _: &Identity, _: StreamId, _: Epoch) -> bool {
        true
    }
}

#[derive(Clone)]
pub struct Keeper {
    /// Each item is one envelope: a single request, or every request of a batch.
    work: mpsc::Sender<Vec<Work>>,
}

impl Keeper {
    pub fn open(path: &Path, keeper: KeeperId, limits: Limits, history: History) -> io::Result<Self> {
        Self::open_with_policy(path, keeper, limits, history, Arc::new(Allow))
    }

    pub fn open_with_policy(
        path: &Path,
        keeper: KeeperId,
        limits: Limits,
        history: History,
        policy: Arc<dyn SealPolicy>,
    ) -> io::Result<Self> {
        Self::start(Engine::open(path, keeper, limits, history, policy, None)?, limits)
    }

    /// Mount historical verification keys, and optionally the trusted local
    /// receiver clock and signing key for this keeper's original writes.
    pub fn open_with_timed_original(
        path: &Path,
        keeper: KeeperId,
        limits: Limits,
        history: History,
        policy: Arc<dyn SealPolicy>,
        verifier: Arc<dyn TimedOriginalVerifier>,
        clock: Option<Arc<dyn TimedOriginalClock>>,
    ) -> io::Result<Self> {
        let authority = timed::Authority { verifier, clock };
        let engine = Engine::open(path, keeper, limits, history, policy, Some(authority))?;
        Self::start(engine, limits)
    }

    /// Interim (P5 serves history through the proof reads): also answer
    /// `Request::Authenticated` with the operator's legacy key set.
    /// `timed_original` optionally mounts timed-original authority as in
    /// `open_with_timed_original`.
    #[cfg(feature = "stream")]
    pub fn open_authenticated(
        path: &Path,
        keeper: KeeperId,
        limits: Limits,
        history: History,
        policy: Arc<dyn SealPolicy>,
        timed_original: Option<(
            Arc<dyn TimedOriginalVerifier>,
            Option<Arc<dyn TimedOriginalClock>>,
        )>,
        authentication: Authentication,
    ) -> io::Result<Self> {
        if authentication.signer.keeper() != keeper {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the history signer belongs to another keeper",
            ));
        }
        let authority =
            timed_original.map(|(verifier, clock)| timed::Authority { verifier, clock });
        let mut engine = Engine::open(path, keeper, limits, history, policy, authority)?;
        engine.ledger = engine.ledger.with_legacy(authentication)?;
        Self::start(engine, limits)
    }

    fn start(engine: Engine, limits: Limits) -> io::Result<Self> {
        let (work, incoming) = mpsc::channel::<Vec<Work>>(limits.round_requests);
        std::thread::Builder::new()
            .name("stream-keeper-wal".into())
            .spawn(move || {
                if let Err(error) = engine.run(incoming) {
                    eprintln!("stream keeper WAL stopped: {error}");
                }
            })?;
        Ok(Self { work })
    }

    /// Process one request from an already authenticated identity. An `Envelope` is
    /// admitted to a single round and answered with one reply per request, in order.
    pub async fn call(&self, identity: &Identity, request: Request) -> CallResult {
        if identity.as_str().is_empty() || identity.as_str().len() > MAX_IDENTITY_BYTES {
            return Ok(Reply::Refused(Refusal::Unauthorized));
        }
        let Request::Envelope(requests) = request else {
            let (work, result) = Work::new(identity, request.clone());
            self.work
                .send(vec![work])
                .await
                .map_err(|_| TransportError::Unreachable)?;
            return self.finish(identity, request, result).await;
        };
        if requests.is_empty()
            || requests
                .iter()
                .any(|r| matches!(r, Request::Envelope(_) | Request::StageOriginal { .. }))
        {
            return Ok(Reply::Refused(Refusal::Unauthorized));
        }
        let (works, results): (Vec<_>, Vec<_>) = requests
            .iter()
            .map(|request| Work::new(identity, request.clone()))
            .unzip();
        self.work
            .send(works)
            .await
            .map_err(|_| TransportError::Unreachable)?;
        let replies = futures::future::join_all(
            requests
                .into_iter()
                .zip(results)
                .map(|(request, result)| self.finish(identity, request, result)),
        )
        .await;
        Ok(Reply::Envelope(replies.into_iter().collect::<Result<_, _>>()?))
    }

    /// Wait for a request's first decision. A waiting read resubmits itself alone.
    async fn finish(
        &self,
        identity: &Identity,
        mut request: Request,
        result: oneshot::Receiver<Response>,
    ) -> CallResult {
        let wait = match request {
            Request::Read { wait_ms, .. } => Duration::from_millis(u64::from(wait_ms)),
            _ => Duration::ZERO,
        };
        let deadline = tokio::time::Instant::now() + wait;
        let mut result = result;
        loop {
            let (reply, changed) = result.await.map_err(|_| TransportError::Unreachable)?;
            let Some(mut changed) = changed else {
                return reply;
            };
            match tokio::time::timeout_at(deadline, changed.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(TransportError::Unreachable),
                Err(_) => {
                    // Sample once more at the deadline in case a head raced the timer.
                    if let Request::Read { wait_ms, .. } = &mut request {
                        *wait_ms = 0;
                    }
                }
            }
            let (work, next) = Work::new(identity, request.clone());
            self.work
                .send(vec![work])
                .await
                .map_err(|_| TransportError::Unreachable)?;
            result = next;
        }
    }
}

/// A round admits whole envelopes until it holds `round_requests` requests, so every
/// request of a batch is decided and synced in the same round.
fn admit(
    first: Vec<Work>,
    incoming: &mut mpsc::Receiver<Vec<Work>>,
    round_requests: usize,
) -> VecDeque<Work> {
    let mut pending = VecDeque::from(first);
    while pending.len() < round_requests {
        let Ok(work) = incoming.try_recv() else {
            break;
        };
        pending.extend(work);
    }
    pending
}

type Response = (CallResult, Option<watch::Receiver<()>>);
type Done = oneshot::Sender<Response>;

struct Work {
    request: Request,
    identity: Identity,
    done: Done,
    pending: Option<(Bytes, usize)>,
}

impl Work {
    fn new(identity: &Identity, request: Request) -> (Self, oneshot::Receiver<Response>) {
        let (done, result) = oneshot::channel();
        let work = Self {
            identity: identity.clone(),
            request,
            done,
            pending: None,
        };
        (work, result)
    }

    fn seal_identity(&self) -> Option<&Identity> {
        matches!(self.request, Request::Seal { .. }).then_some(&self.identity)
    }

    fn is_mutation(&self) -> bool {
        !matches!(
            self.request,
            Request::Check { .. }
                | Request::Read { .. }
                | Request::Recover { .. }
                | Request::ProveOriginal { .. }
                | Request::List { .. }
                | Request::Chain { .. }
                | Request::Leaves { .. }
                | Request::Path { .. }
                | Request::Consistency { .. }
                | Request::Authenticated { .. }
        )
    }

    /// The tail a learner must hold to admit itself with this request's reply.
    fn assigned(&self) -> Option<Lsn> {
        match &self.request {
            Request::Append { at, entries, .. } => rules::last(*at, state::record_count(entries)),
            Request::Sync {
                from,
                entries,
                complete: true,
                ..
            } => rules::last(*from, state::record_count(entries)),
            _ => None,
        }
    }
}

/// A reply waiting for its round's sync and signature.
struct Pending {
    done: Done,
    response: Response,
    /// The stream whose shares the reply carries.
    stream: Option<StreamId>,
    assigned: Option<Lsn>,
    /// Answer only after this stream's erased files are durably retired.
    erased: Option<StreamId>,
}

/// The request as the WAL keeps it: a Sync's leaves fill the ledger and are
/// not replayed.
fn logged(request: &Request) -> std::borrow::Cow<'_, Request> {
    match request {
        Request::Sync { leaves, .. } if !leaves.is_empty() => {
            let mut request = request.clone();
            if let Request::Sync { leaves, .. } = &mut request {
                leaves.clear();
            }
            std::borrow::Cow::Owned(request)
        }
        _ => std::borrow::Cow::Borrowed(request),
    }
}

/// A deterministic history key for keeper `keeper` in tests.
#[cfg(test)]
pub(crate) fn test_signer(keeper: KeeperId) -> Signer {
    let mut seed = [0; 32];
    seed[..16].copy_from_slice(&keeper.0.to_be_bytes());
    seed[16..].copy_from_slice(b"logkeeper/test\0\0");
    Signer::from_seed(&seed)
}

/// Write [`test_signer`]'s key for `keeper` as a PKCS#8 v1 file under `dir`.
#[cfg(test)]
pub(crate) fn test_history_key(dir: &Path, keeper: KeeperId) -> std::path::PathBuf {
    const PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    let mut seed = [0; 32];
    seed[..16].copy_from_slice(&keeper.0.to_be_bytes());
    seed[16..].copy_from_slice(b"logkeeper/test\0\0");
    let path = dir.join(format!("history-{:032x}.pk8", keeper.0));
    std::fs::write(&path, [&PREFIX[..], &seed].concat()).expect("write a test history key");
    path
}

/// The history of [`test_signer`].
#[cfg(test)]
pub(crate) fn test_history(keeper: KeeperId) -> History {
    History::new(vec![test_signer(keeper)], None).expect("a test history key")
}

struct Engine {
    keeper: KeeperId,
    limits: Limits,
    policy: Arc<dyn SealPolicy>,
    history: History,
    wal: Wal,
    streams: HashMap<StreamId, Stream>,
    /// Replies waiting for an erasing checkpoint: an interim `Delete`, or the
    /// publication that commits a `Delete` link.
    deletions: HashMap<StreamId, Vec<(Done, Response)>>,
    rotating_deletions: HashMap<StreamId, Vec<(Done, Response)>>,
    recovering: bool,
    timed_authority: Option<timed::Authority>,
    stages: timed::Stages,
    ledger: ledger::Ledger,
}

impl Engine {
    fn open(
        path: &Path,
        keeper: KeeperId,
        limits: Limits,
        history: History,
        policy: Arc<dyn SealPolicy>,
        timed_authority: Option<timed::Authority>,
    ) -> io::Result<Self> {
        if keeper.0 == 0
            || limits.round_bytes_per_stream <= FRAME_OVERHEAD
            || !(1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&limits.round_requests)
            || !rules::valid_limits(&limits)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid keeper identity or byte limits",
            ));
        }
        let (mut wal, mut streams) = Wal::open(path, keeper)?;
        for stream in streams.values_mut() {
            stream.signed = (stream.view.head, stream.view.chain_head);
        }
        timed::verify_retained(&streams, timed_authority.as_ref(), &mut wal.reader)?;
        let stages = timed::Stages::open(
            path,
            &streams,
            timed_authority
                .as_ref()
                .is_some_and(|authority| authority.clock.is_some()),
        )?;
        Ok(Self {
            keeper,
            limits,
            policy,
            history,
            wal,
            streams,
            deletions: HashMap::new(),
            rotating_deletions: HashMap::new(),
            recovering: false,
            timed_authority,
            stages,
            ledger: ledger::Ledger::open(path)?,
        })
    }

    /// Open with [`test_history`] and no timed authority, for simulations.
    #[cfg(test)]
    fn open_test(
        path: &Path,
        keeper: KeeperId,
        limits: Limits,
        policy: Arc<dyn SealPolicy>,
    ) -> io::Result<Self> {
        Self::open(path, keeper, limits, test_history(keeper), policy, None)
    }

    fn run(mut self, mut incoming: mpsc::Receiver<Vec<Work>>) -> io::Result<()> {
        self.maintain()?;
        loop {
            let event = futures::executor::block_on(async {
                tokio::select! {
                    biased;
                    _ = self.wal.rotation_ready() => Some(None),
                    first = incoming.recv() => first.map(Some),
                }
            });
            match event {
                Some(Some(first)) => {
                    if first.iter().any(Work::is_mutation) {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    self.process(admit(first, &mut incoming, self.limits.round_requests))?;
                }
                Some(None) => {
                    self.complete_rotation()?;
                    self.maintain()?;
                }
                None => return Ok(()),
            }
        }
    }

    fn complete_rotation(&mut self) -> io::Result<()> {
        self.wal.finish_rotation()?;
        self.recovering = false;
        for (done, response) in std::mem::take(&mut self.rotating_deletions)
            .into_values()
            .flatten()
        {
            let _ = done.send(response);
        }
        Ok(())
    }

    #[cfg(test)]
    fn drain_checkpoints(&mut self) -> io::Result<()> {
        while self.wal.rotating() {
            self.complete_rotation()?;
            self.maintain()?;
        }
        Ok(())
    }

    fn maintain(&mut self) -> io::Result<()> {
        if self.wal.rotation_finished() {
            self.complete_rotation()?;
        }
        if !self.wal.rotating()
            && (self.wal.bootstrap
                || !self.deletions.is_empty()
                || self.wal.uncheckpointed >= wal::SEGMENT_BYTES - FRAME_OVERHEAD as u64)
        {
            self.recovering = self.wal.bootstrap;
            self.wal
                .start_rotation(&self.streams, !self.deletions.is_empty())?;
            self.rotating_deletions = std::mem::take(&mut self.deletions);
        }
        Ok(())
    }

    fn process(&mut self, mut pending: VecDeque<Work>) -> io::Result<()> {
        self.maintain()?;
        // Bound the WAL suffix even if compaction runs slowly. Finish the admitted
        // work, then ask new mutations to retry while observations keep advancing.
        let backlogged = self.wal.uncheckpointed >= wal::MAX_WAL_SUFFIX_BYTES;
        while let Some(first) = pending.front() {
            if matches!(first.request, Request::StageOriginal { .. }) {
                let work = pending.pop_front().expect("staged request");
                let Request::StageOriginal {
                    stream,
                    original,
                    payload,
                } = work.request
                else {
                    unreachable!();
                };
                let reply = if original.stream != stream {
                    Ok(Reply::Refused(Refusal::Unauthorized))
                } else if backlogged {
                    Err(TransportError::TimedOut)
                } else {
                    Ok(timed::stage(
                        &mut self.stages,
                        self.timed_authority.as_ref(),
                        self.keeper,
                        self.streams.get(&stream),
                        &work.identity,
                        original,
                        payload,
                        &self.limits,
                    )?)
                };
                let _ = work.done.send((reply, None));
                continue;
            }
            if self.wal.remaining() <= FRAME_OVERHEAD {
                self.wal.roll_segment()?;
            }
            self.round(&mut pending, backlogged)?;
        }
        self.maintain()
    }

    /// Decide and buffer in arrival order per stream. Other streams can advance while a
    /// large mutation is fragmented. A round publishes all its results after one sync.
    fn round(&mut self, pending: &mut VecDeque<Work>, backlogged: bool) -> io::Result<()> {
        let mut buffer = Round::default();
        let mut charged = HashMap::<StreamId, usize>::new();
        let mut blocked = HashSet::new();
        let mut changed = HashSet::new();
        let mut replies: Vec<Pending> = Vec::new();
        let mut fills: Vec<(StreamId, Vec<Leaf>)> = Vec::new();
        let mut admitted = std::mem::take(pending);
        let reply = |done, response| Pending {
            done,
            response,
            stream: None,
            assigned: None,
            erased: None,
        };
        while let Some(mut work) = admitted.pop_front() {
            // Finish the preceding WAL work before sampling any original stage.
            if matches!(work.request, Request::StageOriginal { .. }) {
                pending.push_back(work);
                pending.append(&mut admitted);
                break;
            }
            if let Request::List {
                cursor,
                member,
                max,
            } = work.request
            {
                let listed = state::list(&self.streams, cursor, member, max);
                replies.push(reply(work.done, (Ok(listed), None)));
                continue;
            }
            if let Request::Authenticated { stream, request } = &work.request {
                let answer = self.authenticated(*stream, request);
                replies.push(reply(work.done, (answer, None)));
                continue;
            }
            if let Request::Leaves { stream, .. }
            | Request::Path { stream, .. }
            | Request::Consistency { stream, .. } = work.request
            {
                let answer = self
                    .ledger
                    .read(stream, self.streams.get(&stream), &work.request, &mut self.wal.reader)
                    .map_err(|_| TransportError::TimedOut);
                replies.push(reply(work.done, (answer, None)));
                continue;
            }
            let id = codec::stream(&work.request);
            if blocked.contains(&id) {
                pending.push_back(work);
                continue;
            }
            let shared = matches!(
                work.request,
                Request::Seal { .. }
                    | Request::Sync { .. }
                    | Request::Append { .. }
                    | Request::Check { .. }
            )
            .then_some(id);
            if work.pending.is_none() {
                let state = self.streams.get(&id);
                let seal_allowed = match work.request {
                    Request::Seal { epoch, .. } => self.policy.allow(&work.identity, id, epoch),
                    _ => true,
                };
                let timed_decision = if self.stages.blocks(&work.request) {
                    Some(Decision::Reply(Reply::Refused(Refusal::Unauthorized)))
                } else {
                    timed::check(
                        self.keeper,
                        self.timed_authority.as_ref(),
                        state,
                        &work.request,
                        &work.identity,
                        &mut self.wal.reader,
                    )?
                };
                let decision = match timed_decision {
                    Some(decision) => decision,
                    None => state::decide(
                        state,
                        self.keeper,
                        self.history.public(),
                        &work.request,
                        &work.identity,
                        seal_allowed,
                        &self.limits,
                        &mut self.wal.reader,
                    )?,
                };
                match decision {
                    // A repeated publication of a stream whose erasure is still
                    // running waits for it, so no writer learns that its `Delete`
                    // committed before the erasure is durable.
                    Decision::Reply(Reply::Refused(Refusal::Deleted))
                        if matches!(work.request, Request::Append { .. })
                            && (self.recovering
                                || self.deletions.contains_key(&id)
                                || self.rotating_deletions.contains_key(&id)) =>
                    {
                        let response = (Ok(Reply::Refused(Refusal::Deleted)), None);
                        if let Some(waiting) = self.deletions.get_mut(&id) {
                            waiting.push((work.done, response));
                        } else if self.recovering || self.rotating_deletions.contains_key(&id) {
                            self.rotating_deletions
                                .entry(id)
                                .or_default()
                                .push((work.done, response));
                        } else {
                            replies.push(reply(work.done, response));
                        }
                        continue;
                    }
                    Decision::Reply(answer) => {
                        if let (Request::Sync { leaves, .. }, Reply::Synced { .. }) =
                            (&work.request, &answer)
                            && !leaves.is_empty()
                        {
                            fills.push((id, leaves.clone()));
                        }
                        replies.push(Pending {
                            stream: shared,
                            assigned: work.assigned(),
                            ..reply(work.done, (Ok(answer), None))
                        });
                        continue;
                    }
                    Decision::Page { through } => {
                        let state = state.expect("page has state");
                        let (from, max, wait, recover) = match work.request {
                            Request::Recover { from, max, .. } => (from, max, false, true),
                            Request::Read {
                                from, max, wait_ms, ..
                            } => (from, max, wait_ms != 0, false),
                            _ => unreachable!(),
                        };
                        let changed =
                            (wait && max != 0 && from > through).then(|| state.changed.subscribe());
                        let page = if recover {
                            state.recover(id, from, max, through, &mut self.wal.reader)?
                        } else {
                            state.page(from, max, through, &mut self.wal.reader)?
                        };
                        replies.push(reply(work.done, (Ok(page), changed)));
                        continue;
                    }
                    Decision::Persist if backlogged => {
                        replies.push(reply(work.done, (Err(TransportError::TimedOut), None)));
                        continue;
                    }
                    Decision::Persist => {
                        // The leaves a trim discards are durable before the trim is.
                        if let (Request::Trim { through, .. }, Some(state)) = (&work.request, state)
                            && self
                                .ledger
                                .prepare_trim(id, state, *through, &mut self.wal.reader)
                                .is_err()
                        {
                            replies.push(reply(work.done, (Err(TransportError::TimedOut), None)));
                            continue;
                        }
                    }
                }
            }

            let charge = charged.entry(id).or_default();
            let budget = (self.limits.round_bytes_per_stream - *charge)
                .min(self.wal.remaining() - buffer.len());
            if budget <= FRAME_OVERHEAD {
                blocked.insert(id);
                pending.push_back(work);
                continue;
            }
            if work.pending.is_none() {
                let identity = work.seal_identity();
                match wal::entry(&logged(&work.request), identity) {
                    Ok(entry) => work.pending = Some((entry, 0)),
                    Err(error) => {
                        replies.push(reply(
                            work.done,
                            (Err(TransportError::Protocol(error.to_string())), None),
                        ));
                        continue;
                    }
                }
            }
            let (entry, offset) = work.pending.as_mut().expect("mutation encoded");
            let end = *offset + (budget - FRAME_OVERHEAD).min(entry.len() - *offset);
            let last = end == entry.len();
            buffer.push(id, *offset == 0, last, entry.slice(*offset..end));
            *charge += FRAME_OVERHEAD + end - *offset;
            *offset = end;
            if !last {
                blocked.insert(id);
                pending.push_back(work);
                continue;
            }

            let identity = work.seal_identity().cloned();
            let assigned = work.assigned();
            if let Request::Sync { leaves, .. } = &mut work.request
                && !leaves.is_empty()
            {
                fills.push((id, std::mem::take(leaves)));
            }
            let state = self.streams.entry(id).or_default();
            let deleted = state.deleted;
            let answer = state.apply(self.keeper, work.request, identity)?;
            let erased = (state.deleted && !deleted).then_some(id);
            self.wal.dirty.insert(id);
            changed.insert(id);
            replies.push(Pending {
                stream: shared,
                assigned,
                erased,
                ..reply(work.done, (Ok(answer), None))
            });
        }
        self.wal.write_round(&buffer)?;
        for &id in &changed {
            let state = &self.streams[&id];
            self.stages.retire(id, Some(state))?;
            // Leaves of retained records can be recomputed, so a failure here only
            // defers ingestion to the next round, trim or proof read. A durable
            // tombstone or departure retires the stream's ledger.
            if state.deleted || state.departed {
                self.ledger.remove(id);
            } else {
                let _ = self.ledger.ingest(id, state, &mut self.wal.reader, u64::MAX);
            }
        }
        for (id, leaves) in fills {
            if let Some(state) = self.streams.get(&id) {
                // A gap the leaves do not close leaves the ledger incomplete;
                // the writer syncs them again.
                let _ = self.ledger.fill(id, state, &mut self.wal.reader, &leaves);
            }
        }
        self.sign(&changed, &mut replies)?;
        for id in changed {
            self.streams[&id].changed.send_replace(());
        }
        for pending in replies {
            if let Some(stream) = pending.erased {
                self.deletions
                    .entry(stream)
                    .or_default()
                    .push((pending.done, pending.response));
            } else {
                let _ = pending.done.send(pending.response);
            }
        }
        Ok(())
    }

    /// Sign the round's statements once and give each reply its stream's
    /// shares and its own admission. Views also report the ledger and idle time.
    fn sign(&mut self, changed: &HashSet<StreamId>, replies: &mut [Pending]) -> io::Result<()> {
        let mut streams: Vec<StreamId> = changed
            .iter()
            .copied()
            .chain(replies.iter().filter_map(|pending| pending.stream))
            .collect();
        streams.sort_unstable();
        streams.dedup();
        let mut items = Vec::new();
        let mut admissions = Vec::new();
        for &id in &streams {
            let Some(state) = self.streams.get(&id) else {
                continue;
            };
            if changed.contains(&id) {
                let root = if state.deleted || state.departed {
                    None
                } else {
                    self.ledger.root(id, state, state.view.head.0)?
                };
                items.extend(round::statements(
                    self.keeper,
                    &self.history,
                    id,
                    state,
                    state.signed,
                    root,
                ));
            }
            let complete = self.ledger.complete(id, state)?;
            for (index, pending) in replies.iter().enumerate() {
                if pending.stream == Some(id)
                    && let Some(assigned) = pending.assigned
                    && let Some(item) =
                        round::admission(self.keeper, &self.history, id, state, assigned, complete)
                {
                    admissions.push((index, items.len()));
                    items.push(item);
                }
            }
        }
        let shares = if items.is_empty() {
            Vec::new()
        } else {
            round::sign(self.keeper, &self.history, &items)
        };
        for &id in changed {
            if let Some(state) = self.streams.get_mut(&id) {
                state.signed = (state.view.head, state.view.chain_head);
            }
        }
        for (index, pending) in replies.iter_mut().enumerate() {
            let Some(id) = pending.stream else {
                continue;
            };
            let stream_shares = round::certificates(id, &items, &shares);
            let admission = admissions
                .iter()
                .find(|(reply, _)| *reply == index)
                .map(|(_, item)| shares[*item].clone());
            if let (Ok(answer), _) = &mut pending.response {
                round::attach(answer, &stream_shares, admission);
                if let Reply::Sealed { view, .. } | Reply::Checked(view) = answer
                    && let Some(state) = self.streams.get(&id)
                {
                    view.ledger_complete = self.ledger.complete(id, state)?;
                    view.idle_ms = state.idle_ms();
                }
            }
        }
        Ok(())
    }
}

impl Engine {
    /// Answer an authenticated-history request without touching the WAL.
    #[cfg(feature = "stream")]
    fn authenticated(&mut self, id: StreamId, body: &Bytes) -> CallResult {
        self.ledger
            .answer(id, self.streams.get(&id), body, &mut self.wal.reader)
            .map_err(|_| TransportError::TimedOut)
    }

    #[cfg(not(feature = "stream"))]
    fn authenticated(&mut self, _: StreamId, _: &Bytes) -> CallResult {
        Ok(Reply::Refused(Refusal::Unauthorized))
    }
}

#[cfg(test)]
mod simulation;
#[cfg(test)]
mod tests;
