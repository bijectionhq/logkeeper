//! A durable keeper for many streams. The keeper serializes decisions and WAL
//! rounds, and signs each round's committed statements once.
mod admission;
pub(crate) mod attest;
mod chain;
mod checkpoint;
mod checkpoint_bytes;
pub mod durability;
#[cfg(not(feature = "testing"))]
pub(crate) mod engine;
#[cfg(feature = "testing")]
pub mod engine;
mod gate;
pub mod kernel;
mod ledger;
mod life;
mod membership;
#[cfg(feature = "stream")]
pub mod offline;
mod plan;
#[cfg(test)]
pub(super) mod memory;
pub(crate) mod metrics;
mod read_io;
mod restore;
mod round;
mod rules;
mod scrub;
mod sigma;
mod state;
mod store_id;
mod timed;

mod wal;
mod wal_bytes;
mod wal_layout;
mod wal_replay;

#[cfg(feature = "stream")]
pub(super) use wal_bytes::{decode_u128, encode_u128};

pub use round::History;
pub use rules::Limits;
pub use scrub::Scrub;
#[cfg(feature = "stream")]

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::Bytes;
use tokio::{runtime::Handle, sync::{mpsc, oneshot, watch}, task::{JoinError, JoinSet}};

use self::{
    admission::{Admission, RoundBudget},
    ledger::proof::{Proof, ProofQuery},
    membership::Membership,
    rules::Decision,
    state::Stream,
    wal::{FRAME_OVERHEAD, MAX_IDENTITY_BYTES, Round, Wal},
};
#[cfg(test)]
use journal_history::Signer;
use super::{
    codec,
    timed::TimedOriginalClock,
    traffic::Traffic,
    wire::*,
};

type CallResult = Result<Reply, TransportError>;

const MAX_PENDING_PROOFS: usize = 64;
const MAX_CLOCK_SAMPLES_IN_FLIGHT: usize = 64;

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
    admission: Admission,
    /// Scrapes waiting for the WAL thread's gauges.
    scrapes: mpsc::Sender<oneshot::Sender<metrics::Gauges>>,
    /// Scrub metadata requests for the WAL thread.
    scrubs: scrub::Asks,
    metrics: Arc<metrics::Metrics>,
}

struct Inputs {
    incoming: mpsc::Receiver<Vec<Work>>,
    scraped: mpsc::Receiver<oneshot::Sender<metrics::Gauges>>,
    scrubbed: scrub::Asked,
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
        Self::start(Engine::open(path, keeper, limits, history, policy, None)?)
    }

    /// Mount the receiver clock and attestation key that sign this keeper's
    /// stage samples. Readers verify them against the attestation key its
    /// chains name.
    pub fn open_with_clock(
        path: &Path,
        keeper: KeeperId,
        limits: Limits,
        history: History,
        policy: Arc<dyn SealPolicy>,
        clock: Arc<dyn TimedOriginalClock>,
    ) -> io::Result<Self> {
        let engine = Engine::open(path, keeper, limits, history, policy, Some(clock))?;
        Self::start(engine)
    }

    fn channels(metrics: Arc<metrics::Metrics>) -> (Self, Inputs) {
        let (work, incoming) = mpsc::channel(admission::QUEUED_ENVELOPES);
        let (scrapes, scraped) = mpsc::channel(1);
        let (scrubs, scrubbed) = mpsc::channel(1);
        let keeper = Self {
            work,
            admission: Admission::default(),
            scrapes,
            scrubs,
            metrics,
        };
        (keeper, Inputs { incoming, scraped, scrubbed })
    }

    fn start(mut engine: Engine) -> io::Result<Self> {
        let metrics = engine.metrics.clone();
        let (keeper, inputs) = Self::channels(metrics.clone());
        engine.reads.start(metrics.clone())?;
        if engine.clock.is_some() {
            engine.clock_queries = Some(JoinSet::new());
        }
        std::thread::Builder::new()
            .name("stream-keeper-wal".into())
            .spawn(move || {
                if let Err(error) = futures::executor::block_on(engine.run(inputs)) {
                    metrics.corrupt(&error);
                    eprintln!("stream keeper WAL stopped: {error}");
                }
            })?;
        Ok(keeper)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn open_scheduled(
        path: &Path,
        keeper_id: KeeperId,
        limits: Limits,
        history: History,
        effects: super::testing::dst::Io,
    ) -> io::Result<(Self, tokio::task::JoinHandle<io::Result<()>>)> {
        let mut engine = Engine::open(path, keeper_id, limits, history, Arc::new(Allow), None)?;
        let (keeper, inputs) = Self::channels(engine.metrics.clone());
        let port = wal::ScheduledIo::new(keeper_id, effects);
        engine.reads.start_scheduled(engine.metrics.clone(), port.clone());
        engine.wal.schedule(port);
        Ok((keeper, tokio::spawn(engine.run(inputs))))
    }

    /// Start the background scrub of this keeper's acknowledged data. It
    /// reports damage through the corruption metrics and the log, marks the
    /// damaged committed records for `Damaged`, and stops with the keeper.
    pub fn start_scrub(&self, config: Scrub) -> io::Result<()> {
        scrub::spawn(self.scrubs.clone(), Arc::clone(&self.metrics), config)
    }

    /// One unpaced scrub pass now, returning its findings.
    #[cfg(feature = "testing")]
    pub(crate) async fn scrub_now(&self) -> io::Result<u64> {
        let asks = self.scrubs.clone();
        let metrics = Arc::clone(&self.metrics);
        tokio::task::spawn_blocking(move || {
            let data = metrics.data().to_owned();
            let mut pacer = scrub::Pacer::unpaced();
            scrub::pass(&mut scrub::Remote(asks), &data, &metrics, &mut pacer).findings
        })
        .await
        .map_err(io::Error::other)
    }

    /// Process one request from an already authenticated identity. An `Envelope` is
    /// admitted to a single round and answered with one reply per request, in order.
    pub async fn call(&self, identity: &Identity, request: Request) -> CallResult {
        self.call_buffered(identity, request)
            .await
            .map(|answer| answer.reply)
    }

    pub(super) async fn call_buffered(
        &self,
        identity: &Identity,
        request: Request,
    ) -> Result<BufferedReply, TransportError> {
        let kinds = metrics::kinds(&request);
        let result = self.decide(identity, request).await;
        self.metrics
            .requests(&kinds, result.as_ref().map(|answer| &answer.reply));
        result
    }

    async fn decide(
        &self,
        identity: &Identity,
        request: Request,
    ) -> Result<BufferedReply, TransportError> {
        if identity.as_str().is_empty() || identity.as_str().len() > MAX_IDENTITY_BYTES {
            return Ok(Reply::Refused(Refusal::Unauthorized).into());
        }
        // The node answers enrollment requests with its configured roster entry.
        if matches!(request, Request::Enrollment) {
            return Ok(Reply::Refused(Refusal::Unauthorized).into());
        }
        let class = Traffic::of(&request);
        let Request::Envelope(requests) = request else {
            let Some(credit) = self.admission.admit(class, std::slice::from_ref(&request)) else {
                return Ok(Reply::Refused(Refusal::Busy).into());
            };
            let (work, result) = Work::admitted(identity, request.clone(), class, credit);
            self.work
                .send(vec![work])
                .await
                .map_err(|_| TransportError::Unreachable)?;
            let (reply, credit) = self.finish(identity, request, result).await?;
            return Ok(BufferedReply {
                reply,
                _credits: credit.into_iter().collect(),
            });
        };
        if requests.is_empty()
            || requests.len() > codec::MAX_ENVELOPE_REQUESTS
            || requests
                .iter()
                .any(|r| {
                    matches!(
                        r,
                        Request::Envelope(_)
                            | Request::StageOriginal { .. }
                            | Request::SampleClock { .. }
                            | Request::Enrollment
                    )
                })
        {
            return Ok(Reply::Refused(Refusal::Unauthorized).into());
        }
        let Some(credit) = self.admission.admit(class, &requests) else {
            return Ok(Reply::Envelope(vec![Reply::Refused(Refusal::Busy); requests.len()]).into());
        };
        let (works, results): (Vec<_>, Vec<_>) = requests
            .iter()
            .map(|request| Work::admitted(identity, request.clone(), class, credit.clone()))
            .unzip();
        drop(credit);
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
        let mut ordered = Vec::with_capacity(replies.len());
        let mut credits = Vec::new();
        for result in replies {
            let (reply, credit) = result?;
            ordered.push(reply);
            credits.extend(credit);
        }
        Ok(BufferedReply {
            reply: Reply::Envelope(ordered),
            _credits: credits,
        })
    }

    /// Wait for a request's first decision. A waiting read resubmits itself alone.
    async fn finish(
        &self,
        identity: &Identity,
        mut request: Request,
        result: oneshot::Receiver<Response>,
    ) -> Result<(Reply, Option<read_io::Credit>), TransportError> {
        let wait = match request {
            Request::Read { wait_ms, .. } => Duration::from_millis(u64::from(wait_ms)),
            _ => Duration::ZERO,
        };
        let deadline = tokio::time::Instant::now() + wait;
        let mut result = result;
        loop {
            let (reply, changed, credit) = result.await.map_err(|_| TransportError::Unreachable)?;
            let Some(mut changed) = changed else {
                return Ok((reply?, credit));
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
            let class = Traffic::of(&request);
            let Some(credit) = self.admission.admit(class, std::slice::from_ref(&request)) else {
                return Ok((Reply::Refused(Refusal::Busy), None));
            };
            let (work, next) = Work::admitted(identity, request.clone(), class, credit);
            self.work
                .send(vec![work])
                .await
                .map_err(|_| TransportError::Unreachable)?;
            result = next;
        }
    }
}

/// Keeps payload credits until the server finishes sending the reply.
pub(super) struct BufferedReply {
    pub reply: Reply,
    _credits: Vec<read_io::Credit>,
}

impl From<Reply> for BufferedReply {
    fn from(reply: Reply) -> Self {
        Self {
            reply,
            _credits: Vec::new(),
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

type Response = (
    CallResult,
    Option<watch::Receiver<()>>,
    Option<read_io::Credit>,
);
type Done = oneshot::Sender<Response>;

struct Work {
    request: Request,
    identity: Identity,
    done: Done,
    pending: Option<(Bytes, usize)>,
    queued: Instant,
    class: Traffic,
    _credit: Option<Arc<admission::Credit>>,
    clock_runtime: Option<Handle>,
}

impl Work {
    fn new(identity: &Identity, request: Request) -> (Self, oneshot::Receiver<Response>) {
        let (done, result) = oneshot::channel();
        let clock_runtime = matches!(request, Request::SampleClock { .. }).then(Handle::try_current).and_then(Result::ok);
        let work = Self {
            identity: identity.clone(),
            class: Traffic::of(&request),
            request,
            done,
            pending: None,
            queued: Instant::now(),
            _credit: None,
            clock_runtime,
        };
        (work, result)
    }

    fn admitted(
        identity: &Identity, request: Request, class: Traffic, credit: Arc<admission::Credit>,
    ) -> (Self, oneshot::Receiver<Response>) {
        let (mut work, result) = Self::new(identity, request);
        work.class = class;
        work._credit = Some(credit);
        (work, result)
    }

    fn seal_identity(&self) -> Option<&Identity> {
        matches!(self.request, Request::Seal { .. } | Request::Prepare { .. }).then_some(&self.identity)
    }

    fn is_mutation(&self) -> bool {
        !matches!(
            self.request,
            Request::Check { .. }
                | Request::HeadShare { .. }
                | Request::SampleClock { .. }
                | Request::Read { .. }
                | Request::Recover { .. }
                | Request::List { .. }
                | Request::Damaged { .. }
                | Request::Chain { .. }
                | Request::Leaves { .. }
                | Request::Path { .. }
                | Request::Consistency { .. }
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

struct StageRound {
    streams: HashSet<StreamId>,
    ready: oneshot::Receiver<io::Result<timed::WrittenBatch>>,
    replies: Vec<(Done, Option<Arc<admission::Credit>>)>,
}

type CompletedClockSample = (timed::ClockQuery, Work, Reply);

struct Engine {
    keeper: KeeperId,
    limits: Limits,
    policy: Arc<dyn SealPolicy>,
    history: History,
    // Join the payload worker before releasing the WAL directory lock.
    reads: read_io::Reads,
    stage_round: Option<StageRound>,
    stage_writer: Option<timed::StageWriter>,
    wal: Wal,
    streams: HashMap<StreamId, Stream>,
    membership: Membership,
    /// Replies waiting for an erasing checkpoint: an interim `Delete`, or the
    /// publication that commits a `Delete` link.
    deletions: HashMap<StreamId, Vec<(Done, Response)>>,
    rotating_deletions: HashMap<StreamId, Vec<(Done, Response)>>,
    /// `Restore` replies waiting for a checkpoint, and those its running
    /// checkpoint makes durable.
    restorations: Vec<restore::Waiting>,
    rotating_restorations: Vec<restore::Waiting>,
    recovering: bool,
    clock: Option<Arc<dyn TimedOriginalClock>>,
    clock_queries: Option<JoinSet<CompletedClockSample>>,
    stages: timed::Stages,
    ledger: ledger::Ledger,
    proofs: VecDeque<(Proof, Done)>,
    metrics: Arc<metrics::Metrics>,
}

impl Engine {
    fn open(
        path: &Path,
        keeper: KeeperId,
        limits: Limits,
        history: History,
        policy: Arc<dyn SealPolicy>,
        clock: Option<Arc<dyn TimedOriginalClock>>,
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
        // Own link shares are checkpointed, not logged: sign again every
        // committed link whose share the last checkpoint missed, so this keeper
        // serves its share of every link it committed.
        let items: Vec<round::Item> = streams
            .iter()
            .flat_map(|(&id, state)| round::links(keeper, &history, id, state, LinkIndex(0)))
            .collect();
        if !items.is_empty() {
            let shares = round::sign(keeper, &history, &items);
            wal.dirty
                .extend(round::keep(keeper, &mut streams, &items, &shares));
            wal.bootstrap = true;
        }
        timed::verify_retained(&streams, &mut wal.reader)?;
        let stages = timed::Stages::open(path, &streams, clock.is_some())?;
        let membership = Membership::rebuild(&streams);
        let stage_writer = clock.as_ref().map(|clock| timed::StageWriter::spawn(keeper, Arc::clone(clock))).transpose()?;
        Ok(Self {
            keeper,
            limits,
            policy,
            history,
            reads: read_io::Reads::default(),
            stage_round: None,
            stage_writer,
            wal,
            streams,
            membership,
            deletions: HashMap::new(),
            rotating_deletions: HashMap::new(),
            restorations: Vec::new(),
            rotating_restorations: Vec::new(),
            recovering: false,
            clock,
            clock_queries: None,
            stages,
            ledger: ledger::Ledger::open(path)?,
            proofs: VecDeque::new(),
            metrics: Arc::new(metrics::Metrics::new(path.to_owned())),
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

    async fn run(mut self, inputs: Inputs) -> io::Result<()> {
        let Inputs { mut incoming, mut scraped, mut scrubbed } = inputs;
        enum Event {
            Rotation,
            TimedStage(io::Result<timed::WrittenBatch>),
            ClockSample(Result<CompletedClockSample, JoinError>),
            Scrape(oneshot::Sender<metrics::Gauges>),
            Scrub(scrub::Query, oneshot::Sender<scrub::Answer>),
            Work(Vec<Work>),
            Continue,
            Proof,
        }
        let mut pending = VecDeque::new();
        self.maintain(&pending)?;
        let mut closed = false;
        loop {
            if closed && pending.is_empty() && self.stage_round.is_none() && self.proofs.is_empty()
                && self.clock_queries.as_ref().is_none_or(JoinSet::is_empty) {
                return Ok(());
            }
            let runnable = pending.iter().any(|work| !self.waits_for_stage(&work.request));
            let event = tokio::select! {
                biased;
                result = Self::stage_ready(&mut self.stage_round) => Some(Event::TimedStage(result)),
                _ = self.wal.rotation_ready() => Some(Event::Rotation),
                result = Self::clock_ready(&mut self.clock_queries) => Some(Event::ClockSample(result)),
                Some(scrape) = scraped.recv() => Some(Event::Scrape(scrape)),
                Some((query, answer)) = scrubbed.recv() => Some(Event::Scrub(query, answer)),
                first = incoming.recv(), if !closed => first.map(Event::Work),
                _ = std::future::ready(()), if runnable => Some(Event::Continue),
                _ = std::future::ready(()), if !self.proofs.is_empty() => Some(Event::Proof),
            };
            match event {
                Some(Event::Scrape(scrape)) => {
                    let _ = scrape.send(self.gauges());
                }
                Some(Event::Scrub(query, answer)) => {
                    let _ = answer.send(self.answer_scrub(query));
                }
                Some(Event::Work(first)) => {
                    if pending.is_empty() && first.iter().any(Work::is_mutation) {
                        self.batch().await?;
                    }
                    pending.extend(admit(first, &mut incoming, self.limits.round_requests));
                    self.advance_round(&mut pending).await?;
                }
                Some(Event::Continue) => self.advance_round(&mut pending).await?,
                Some(Event::TimedStage(result)) => self.complete_stage(result?)?,
                Some(Event::ClockSample(Ok((query, work, answer)))) => {
                    let _ = work.done.send((Ok(query.finish(&self.streams, answer)), None, None));
                }
                Some(Event::ClockSample(Err(_))) => {}
                Some(Event::Rotation) => {
                    self.complete_rotation()?;
                    self.maintain(&pending)?;
                }
                Some(Event::Proof) => {}
                None => closed = true,
            }
            // Give proofs a slice even under steady writes, and check for
            // newly admitted writes before running another slice.
            self.advance_proof();
        }
    }

    async fn batch(&mut self) -> io::Result<()> {
        #[cfg(feature = "testing")]
        if let Some(io) = self.wal.effects() {
            return io.wait("batch").await;
        }
        std::thread::sleep(Duration::from_micros(200));
        Ok(())
    }

    async fn stage_ready(stage: &mut Option<StageRound>) -> io::Result<timed::WrittenBatch> {
        if let Some(stage) = stage {
            (&mut stage.ready).await.map_err(io::Error::other)?
        } else {
            std::future::pending().await
        }
    }

    async fn clock_ready(queries: &mut Option<JoinSet<CompletedClockSample>>) -> Result<CompletedClockSample, JoinError> {
        if let Some(queries) = queries && let Some(result) = queries.join_next().await {
            return result;
        }
        std::future::pending().await
    }

    fn sample_clock(&mut self, work: Work, stream: StreamId, challenge: [u8; 32]) {
        if work.done.is_closed() { return; }
        let Some(clock) = self.clock.clone() else {
            let _ = work.done.send((Ok(Reply::Refused(Refusal::Unauthorized)), None, None));
            return;
        };
        let query = match timed::ClockQuery::prepare(self.keeper, self.streams.get(&stream), stream, challenge) {
            Ok(query) => query,
            Err(error) => {
                let _ = work.done.send((Ok(Reply::Refused(error)), None, None));
                return;
            }
        };
        if let Some(tasks) = self.clock_queries.as_mut() {
            if tasks.len() >= MAX_CLOCK_SAMPLES_IN_FLIGHT {
                let _ = work.done.send((Ok(Reply::Refused(Refusal::Busy)), None, None));
                return;
            }
            if let Some(runtime) = work.clock_runtime.clone() {
                tasks.spawn_blocking_on(move || {
                    let answer = query.sample(clock.as_ref());
                    (query, work, answer)
                }, &runtime);
                return;
            }
        }
        let _ = work.done.send((Ok(query.sample(clock.as_ref())), None, None));
    }

    fn waits_for_stage(&self, request: &Request) -> bool {
        self.stage_round.as_ref().is_some_and(|round| {
            matches!(request, Request::StageOriginal { .. })
                || round.streams.contains(&codec::stream(request))
        })
    }

    fn complete_stage(&mut self, written: timed::WrittenBatch) -> io::Result<()> {
        let round = self.stage_round.take().expect("active timed stage writer");
        let answers = self.stages.install(written)?;
        for ((reply, _credit), answer) in round.replies.into_iter().zip(answers) {
            let _ = reply.send((Ok(answer), None, None));
        }
        Ok(())
    }

    fn advance_proof(&mut self) {
        let Some((proof, done)) = self.proofs.front_mut() else {
            return;
        };
        if done.is_closed() {
            self.proofs.pop_front();
            return;
        }
        let answer = match proof.advance(self.streams.get(&proof.stream), &mut self.wal.reader) {
            Ok(None) => return,
            Ok(Some(reply)) => Ok(reply),
            Err(error) => {
                self.metrics.corrupt(&error);
                Err(TransportError::TimedOut)
            }
        };
        let (_, done) = self.proofs.pop_front().expect("the current proof");
        let _ = done.send((answer, None, None));
    }

    #[cfg(test)]
    fn drain_proofs(&mut self) {
        while !self.proofs.is_empty() {
            self.advance_proof();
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
        for waiting in std::mem::take(&mut self.rotating_restorations) {
            if waiting.rewritten {
                self.metrics.repaired();
            }
            let _ = waiting.done.send((Ok(Reply::Restored), None, None));
        }
        Ok(())
    }

    #[cfg(test)]
    fn drain_checkpoints(&mut self) -> io::Result<()> {
        while self.wal.rotating() {
            self.complete_rotation()?;
            self.maintain(&VecDeque::new())?;
        }
        Ok(())
    }

    fn maintain(&mut self, pending: &VecDeque<Work>) -> io::Result<()> {
        if self.wal.rotation_finished() {
            self.complete_rotation()?;
        }
        // A checkpoint starts a fresh WAL suffix, so every retained entry must have all its fragments.
        if !self.wal.rotating()
            && (self.wal.bootstrap
                || !self.deletions.is_empty()
                || !self.restorations.is_empty()
                || self.wal.uncheckpointed >= wal::SEGMENT_BYTES - FRAME_OVERHEAD as u64)
            && pending.iter().all(|work| work.pending.is_none())
        {
            self.recovering = self.wal.bootstrap;
            self.wal
                .start_rotation(&self.streams, !self.deletions.is_empty())?;
            self.rotating_deletions = std::mem::take(&mut self.deletions);
            self.rotating_restorations = std::mem::take(&mut self.restorations);
        }
        Ok(())
    }

    /// Whether `request` names a stream this keeper lost to a damaged WAL frame.
    /// It answers as a keeper that never held the stream, and never again
    /// promises, accepts, joins or signs for it (section 15.2).
    fn quarantines(&self, request: &Request) -> bool {
        !matches!(
            request,
            Request::List { .. } | Request::Damaged { .. } | Request::Envelope(_) | Request::Enrollment
        )
            && self.wal.quarantined.contains(&codec::stream(request))
    }

    #[cfg(test)]
    fn process(&mut self, mut pending: VecDeque<Work>) -> io::Result<()> {
        while !pending.is_empty() || self.stage_round.is_some() {
            if pending.iter().any(|work| !self.waits_for_stage(&work.request)) {
                self.process_round(&mut pending)?;
            } else {
                let written = futures::executor::block_on(Self::stage_ready(&mut self.stage_round))?;
                self.complete_stage(written)?;
            }
        }
        self.maintain(&pending)
    }

    #[cfg(test)]
    fn process_round(&mut self, pending: &mut VecDeque<Work>) -> io::Result<()> {
        use futures::FutureExt as _;
        self.advance_round(pending)
            .now_or_never()
            .expect("a direct keeper round completes synchronously")
    }

    async fn advance_round(&mut self, pending: &mut VecDeque<Work>) -> io::Result<()> {
        self.maintain(pending)?;
        // Bound the WAL suffix even if compaction runs slowly. Finish the admitted
        // work, then ask new mutations to retry while observations keep advancing.
        let backlogged = self.wal.uncheckpointed >= wal::MAX_WAL_SUFFIX_BYTES;
        if !pending.is_empty() {
            if self.wal.remaining() <= FRAME_OVERHEAD {
                self.wal.roll_segment()?;
            }
            self.round(pending, backlogged).await?;
        }
        self.maintain(pending)
    }

    /// Decide and buffer in arrival order per stream. Other streams can advance while a
    /// large mutation is fragmented. A round publishes its results after the WAL and its durable end are synced.
    async fn round(&mut self, pending: &mut VecDeque<Work>, backlogged: bool) -> io::Result<()> {
        let first = pending.front().expect("a pending round").class;
        let contended = pending.iter().any(|work| work.class != first);
        let mut admission = RoundBudget::new(contended, self.limits.round_requests);
        let mut buffer = Round::default();
        let mut charged = HashMap::<StreamId, usize>::new();
        let mut blocked = HashSet::new();
        let mut changed = HashSet::new();
        let mut replies: Vec<Pending> = Vec::new();
        let mut fills = Vec::new();
        let mut pages = Vec::new();
        let mut plans = 0;
        let mut first_writes = Vec::new();
        let mut restoring = Vec::new();
        let mut timed = Vec::new();
        let mut observations = Vec::new();
        let mut admitted = std::mem::take(pending);
        let reply = |done, response| Pending {
            done,
            response,
            stream: None,
            assigned: None,
            erased: None,
        };
        while let Some(mut work) = admitted.pop_front() {
            let id = codec::stream(&work.request);
            if self.waits_for_stage(&work.request) {
                blocked.insert(id);
                pending.push_back(work);
                continue;
            }
            if self.quarantines(&work.request) {
                replies.push(reply(work.done, (Ok(Reply::Refused(Refusal::NotFound)), None, None)));
                continue;
            }
            if blocked.contains(&id) || !admission.take_request(work.class) {
                blocked.insert(id);
                pending.push_back(work);
                continue;
            }
            if matches!(work.request, Request::SampleClock { .. } | Request::HeadShare { .. }) {
                blocked.insert(id);
                observations.push(work);
                continue;
            }
            if let Request::FinishPublication { epoch, proposal, published, records, .. } = &work.request {
                if changed.contains(&id) {
                    blocked.insert(id);
                    pending.push_back(work);
                    continue;
                }
                match self.finish_publication(id, *epoch, *proposal, published, records) {
                    Ok(Ok((request, identity))) => {
                        work.request = request;
                        work.identity = identity;
                    }
                    Ok(Err(answer)) => {
                        replies.push(reply(work.done, (Ok(answer), None, None)));
                        continue;
                    }
                    Err(error) => {
                        self.metrics.corrupt(&error);
                        replies.push(reply(work.done, (Err(TransportError::TimedOut), None, None)));
                        continue;
                    }
                }
            }
            if let Request::StageOriginal { stream, original, payload } = &work.request {
                if changed.contains(&id) {
                    blocked.insert(id);
                    pending.push_back(work);
                    continue;
                }
                if backlogged {
                    replies.push(reply(work.done, (Err(TransportError::TimedOut), None, None)));
                    continue;
                }
                let prepared = if *stream != original.stream {
                    Err(Reply::Refused(Refusal::Unauthorized))
                } else {
                    timed::prepare(
                        &self.stages, self.clock.as_deref(), self.keeper, self.streams.get(&id),
                        &work.identity, *original, payload.clone(), &self.limits,
                    )
                };
                match prepared {
                    Err(answer) => replies.push(reply(work.done, (Ok(answer), None, None))),
                    Ok(stage) if stage.bytes() > admission.bytes_left(work.class) => {
                        blocked.insert(id);
                        pending.push_back(work);
                    }
                    Ok(stage) => {
                        admission.write(work.class, stage.bytes());
                        blocked.insert(id);
                        timed.push((stage, work.done, work._credit));
                    }
                }
                continue;
            }
            if let Request::List {
                cursor,
                member,
                max,
            } = work.request
            {
                let listed = self.membership.list(&self.streams, cursor, member, max);
                replies.push(reply(work.done, (Ok(listed), None, None)));
                continue;
            }
            if let Request::Damaged { cursor, max } = work.request {
                let listed = self.damaged(cursor, max);
                replies.push(reply(work.done, (Ok(listed), None, None)));
                continue;
            }
            if let Request::Restore { stream, at, ref record } = work.request {
                match self.restore(stream, at, record.clone()) {
                    restore::Restoration::Reply(answer) => {
                        replies.push(reply(work.done, (Ok(answer), None, None)));
                    }
                    restore::Restoration::Durable { rewritten } => {
                        restoring.push(restore::Waiting {
                            done: work.done,
                            rewritten,
                        });
                    }
                }
                continue;
            }
            if let Some((stream, query)) = ProofQuery::of(&work.request) {
                // Capture the cut in arrival order. The run loop starts the
                // scan after this round's preceding changes are durable.
                let answer = match self.ledger.proof(stream, self.streams.get(&stream), query) {
                    Ok(proof) if self.proofs.len() < MAX_PENDING_PROOFS => {
                        self.proofs.push_back((proof, work.done));
                        continue;
                    }
                    Ok(_) => Err(TransportError::TimedOut),
                    Err(refusal) => Ok(Reply::Refused(refusal)),
                };
                replies.push(reply(work.done, (answer, None, None)));
                continue;
            }
            if let Request::Leaves { stream, from, max } = work.request {
                let answer = self
                    .ledger
                    .page(
                        stream,
                        self.streams.get(&stream),
                        from,
                        max,
                        &mut self.wal.reader,
                    )
                    .map_err(|error| {
                        self.metrics.corrupt(&error);
                        TransportError::TimedOut
                    });
                replies.push(reply(work.done, (answer, None, None)));
                continue;
            }
            let shared = matches!(
                work.request,
                Request::Seal { .. }
                    | Request::Prepare { .. }
                    | Request::Sync { .. }
                    | Request::Append { .. }
                    | Request::Check { .. }
            )
            .then_some(id);
            if work.pending.is_none() {
                let state = self.streams.get(&id);
                let seal_allowed = match work.request {
                    Request::Seal { epoch, .. } | Request::Prepare { epoch, .. } => self.policy.allow(&work.identity, id, epoch),
                    _ => true,
                };
                let decision = if self.stages.blocks(&work.request) {
                    Decision::Reply(Reply::Refused(Refusal::Unauthorized))
                } else {
                    state::decide(
                        state,
                        self.keeper,
                        self.history.public(),
                        &work.request,
                        &work.identity,
                        seal_allowed,
                        &self.limits,
                        &mut self.wal.reader,
                    )?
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
                        let response = (Ok(Reply::Refused(Refusal::Deleted)), None, None);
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
                        if let (Request::Sync { floor, leaves, .. }, Reply::Synced { .. }) =
                            (&mut work.request, &answer)
                        {
                            fills.push((id, *floor, std::mem::take(leaves)));
                        }
                        replies.push(Pending {
                            stream: shared,
                            assigned: work.assigned(),
                            ..reply(work.done, (Ok(answer), None, None))
                        });
                        continue;
                    }
                    Decision::Page { through } => {
                        if work.done.is_closed() {
                            continue;
                        }
                        let state = state.expect("page has state");
                        let (from, max, wait, recover) = match work.request {
                            Request::Recover { from, max, .. } => (from, max, false, Some(id)),
                            Request::Read {
                                from, max, wait_ms, ..
                            } => (from, max, wait_ms != 0, None),
                            _ => unreachable!(),
                        };
                        // Certified-suffix validation belongs to the ledger. Pin
                        // the page only after the served head has been established.
                        let through = if recover.is_some() {
                            through
                        } else {
                            let above = self
                                .ledger
                                .above_head(id, state, &mut self.wal.reader)
                                .map_or(0, |leaves| leaves.len() as u64);
                            Lsn(through.0.max(state.view.head.0 + above))
                        };
                        let has_records = from <= through && max != 0;
                        let has_tail_links = recover.is_some()
                            && from.0.checked_sub(1) == Some(through.0)
                            && state
                                .chain
                                .as_ref()
                                .and_then(|chain| chain.links().last())
                                .is_some_and(|link| link.link.at == through);
                        if !has_records && !has_tail_links {
                            let changed = (wait && max != 0).then(|| state.changed.subscribe());
                            let answer = if recover.is_some() {
                                Reply::Entries {
                                    floor: state.view.floor,
                                    head: state.view.head,
                                    entries: Vec::new(),
                                }
                            } else {
                                Reply::Records {
                                    floor: state.view.floor,
                                    head: through,
                                    records: Vec::new(),
                                }
                            };
                            replies.push(reply(work.done, (Ok(answer), changed, None)));
                            continue;
                        }
                        let busy = || (Ok(Reply::Refused(Refusal::Busy)), None, None);
                        let kind = if recover.is_some() { read_io::Kind::Recover } else { read_io::Kind::Read };
                        let Some(slot) = (plans < read_io::READ_JOBS)
                            .then(|| self.reads.slot(kind))
                            .flatten()
                        else {
                            replies.push(reply(work.done, busy()));
                            continue;
                        };
                        plans += 1;
                        let page = match state.plan_page(from, max, through, recover) {
                            Ok(page) => page,
                            Err(error) => {
                                self.metrics.corrupt(&error);
                                let result = Err(TransportError::Protocol(error.to_string()));
                                replies.push(reply(work.done, (result, None, None)));
                                continue;
                            }
                        };
                        if let Some(credit) = self.reads.charge(kind, slot, page.charge()) {
                            pages.push(read_io::Job {
                                kind,
                                page,
                                credit,
                                done: work.done,
                            });
                        } else {
                            replies.push(reply(work.done, busy()));
                        }
                        continue;
                    }
                    Decision::Persist if backlogged => {
                        replies.push(reply(
                            work.done,
                            (Err(TransportError::TimedOut), None, None),
                        ));
                        continue;
                    }
                    Decision::Persist => {
                        if let Some(state) = state {
                            let through = match &work.request {
                                Request::Trim { through, .. } => Some(*through),
                                Request::Sync {
                                    floor, complete, ..
                                } if *complete
                                    || rules::installs_floor(&state.view, &work.request) =>
                                {
                                    let floor = state.staged_floor(*floor);
                                    (floor > state.view.floor).then(|| Lsn(floor.0 - 1))
                                }
                                _ => None,
                            };
                            if let Some(through) = through {
                                // Checkpoint only the leaves of a durable WAL view.
                                if changed.contains(&id) {
                                    blocked.insert(id);
                                    pending.push_back(work);
                                    continue;
                                }
                                if self
                                    .ledger
                                    .prepare_trim(id, state, through, &mut self.wal.reader)
                                    .is_err()
                                {
                                    replies.push(reply(
                                        work.done,
                                        (Err(TransportError::TimedOut), None, None),
                                    ));
                                    continue;
                                }
                            }
                        }
                    }
                }
            }

            let charge = charged.entry(id).or_default();
            let budget = (self.limits.round_bytes_per_stream - *charge)
                .min(self.wal.remaining() - buffer.len())
                .min(admission.bytes_left(work.class));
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
                            (Err(TransportError::Protocol(error.to_string())), None, None),
                        ));
                        continue;
                    }
                }
            }
            let (entry, offset) = work.pending.as_mut().expect("mutation encoded");
            let end = wal_replay::fragment_end(*offset, entry.len(), budget - FRAME_OVERHEAD)
                .ok_or_else(|| codec::invalid("invalid keeper WAL fragment window"))?;
            let last = end == entry.len();
            if *offset == 0 {
                first_writes.push(work.queued);
            }
            buffer.push(id, *offset == 0, last, entry.slice(*offset..end));
            let bytes = FRAME_OVERHEAD + end - *offset;
            *charge += bytes;
            admission.write(work.class, bytes);
            *offset = end;
            if !last {
                blocked.insert(id);
                pending.push_back(work);
                continue;
            }

            let identity = work.seal_identity().cloned();
            let assigned = work.assigned();
            if let Request::Sync { floor, leaves, .. } = &mut work.request {
                fills.push((id, *floor, std::mem::take(leaves)));
            }
            let state = self.streams.entry(id).or_default();
            let deleted = state.deleted;
            let answer = self
                .membership
                .apply(id, state, self.keeper, work.request, identity)?;
            let erased = (state.deleted && !deleted).then_some(id);
            self.wal.dirty.insert(id);
            changed.insert(id);
            replies.push(Pending {
                stream: shared,
                assigned,
                erased,
                ..reply(work.done, (Ok(answer), None, None))
            });
        }
        let before_wal = Instant::now();
        for queued in first_writes {
            self.metrics.before_wal(before_wal.duration_since(queued));
        }
        let started = Instant::now();
        self.wal.write_round(&buffer).await?;
        for &id in &changed {
            let state = &self.streams[&id];
            self.stages.retire(id, state);
            // Leaves of retained records can be recomputed, so a failure here only
            // defers ingestion to the next round, trim or proof read. A durable
            // tombstone or departure retires the stream's ledger.
            if state.deleted || state.departed {
                self.ledger.remove(id);
            } else {
                let _ = self.ledger.ingest_durable(id, state, &mut self.wal.reader);
            }
        }
        for (id, floor, leaves) in fills {
            if let Some(state) = self.streams.get(&id) {
                // A gap the leaves do not close leaves the ledger incomplete;
                // the writer syncs them again.
                let _ = self
                    .ledger
                    .fill(id, state, &mut self.wal.reader, floor, &leaves);
            }
        }
        self.sign(&changed, &mut replies)?;
        if buffer.len() != 0 {
            self.metrics.round(started.elapsed());
        }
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
        for page in pages {
            self.reads.submit(page, &self.metrics);
        }
        for work in observations {
            let answer = match work.request {
                Request::HeadShare { stream } => self.head_share(stream).map_err(|error| {
                    self.metrics.corrupt(&error);
                    TransportError::TimedOut
                }),
                Request::SampleClock { stream, challenge } => {
                    self.sample_clock(work, stream, challenge);
                    continue;
                }
                _ => unreachable!("a durable-head observation"),
            };
            let _ = work.done.send((answer, None, None));
        }
        if !timed.is_empty() {
            let (stages, replies): (Vec<_>, Vec<_>) = timed.into_iter()
                .map(|(stage, reply, credit)| (stage, (reply, credit))).unzip();
            let streams = stages.iter().map(timed::Staging::stream).collect();
            let batch = self.stages.allocate(stages)?;
            let ready = self.stage_writer.as_ref().expect("clock admitted the timed stages").submit(batch)?;
            self.stage_round = Some(StageRound { streams, ready, replies });
        }
        self.stages.reap()?;
        self.restorations.extend(restoring);
        Ok(())
    }

    fn finish_publication(
        &mut self,
        stream: StreamId,
        epoch: Epoch,
        proposal: u128,
        published: &journal_history::Certificate,
        records: &[Bytes],
    ) -> io::Result<Result<(Request, Identity), Reply>> {
        let Some(state) = self.streams.get(&stream) else {
            return Ok(Err(Reply::Refused(Refusal::NotFound)));
        };
        let view = &state.view;
        let conflict = || Reply::Refused(Refusal::Conflict { head: view.head });
        if state.deleted || state.departed {
            return Ok(Err(Reply::Refused(if state.deleted {
                Refusal::Deleted
            } else {
                Refusal::Departed
            })));
        }
        let Some((promised, identity, nonce)) = &view.promised else {
            return Ok(Err(conflict()));
        };
        if (*promised, *nonce) != (epoch, proposal) || view.synced != Some(epoch) {
            return Ok(Err(conflict()));
        }
        let (Some(chain), Some(head), [share]) = (
            state.chain.as_ref(),
            published.statement.head(),
            published.shares.as_slice(),
        ) else {
            return Ok(Err(conflict()));
        };
        if chain.grant().is_some() || head.stream != stream
            || head.link != view.chain_head
            || head.link != view.chain_tail
            || chain.digest(head.link) != Some(head.digest)
            || share.keeper == self.keeper
            || chain.member(head.link, self.keeper).is_none()
            || chain.member(head.link, share.keeper).is_none_or(|member| {
                share.verify(&published.statement, &member.key).is_err()
            })
        {
            return Ok(Err(conflict()));
        }
        let through = Lsn(head.size);
        if through <= view.head {
            return Ok(Err(Reply::Checked(view.clone())));
        }
        if self.stages.blocks_publication(stream, epoch, through)
            || self.ledger.accepted_root(stream, state, through, (epoch, records), &mut self.wal.reader)?
                != Some(head.root)
        {
            return Ok(Err(conflict()));
        }
        let Some(at) = (through.0 - records.len() as u64).checked_add(1).map(Lsn) else {
            return Ok(Err(conflict()));
        };
        // Log the existing publication transition once its extra admission checks pass.
        Ok(Ok((Request::Append {
            stream,
            epoch,
            at,
            entries: records_entries(records.to_vec()),
            head: through,
            chain_head: head.link,
            certified: None,
        }, identity.clone())))
    }

    fn head_share(&mut self, stream: StreamId) -> io::Result<Reply> {
        let Some(state) = self.streams.get(&stream) else {
            return Ok(Reply::Refused(Refusal::NotFound));
        };
        if state.deleted || state.departed {
            return Ok(Reply::Refused(if state.deleted {
                Refusal::Deleted
            } else {
                Refusal::Departed
            }));
        }
        let root = self
            .ledger
            .published_root(stream, state, &mut self.wal.reader)?;
        let Some(item) = round::published_head(self.keeper, &self.history, stream, state, root)
        else {
            return Ok(Reply::Refused(Refusal::NotSynced));
        };
        let shares = round::sign(self.keeper, &self.history, std::slice::from_ref(&item));
        Ok(Reply::HeadShare(Certificate {
            statement: item.statement,
            shares,
        }))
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
        // Checkpoints persist the kept shares; a restart before one signs again.
        self.wal
            .dirty
            .extend(round::keep(self.keeper, &mut self.streams, &items, &shares));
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
            if let (Ok(answer), _, _) = &mut pending.response {
                round::attach(answer, &stream_shares, admission);
                if let Reply::Sealed { view, .. } | Reply::Checked(view) = answer
                    && let Some(state) = self.streams.get(&id)
                {
                    view.ledger_complete = self.ledger.complete(id, state)?;
                    view.idle_ms = state.idle_ms();
                    view.can_finish_publication = true;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod simulation;
#[cfg(test)]
mod tests;
