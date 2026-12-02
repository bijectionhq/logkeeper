//! Packets use virtual time. A crash discards the engine and reopens the shipped WAL.
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Write},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use journal_contract::BoxFuture;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use tokio::sync::oneshot;

use super::playback::{Decision, Divergence, Schedule, Step, Tape, WalOutcome};
#[cfg(feature = "testing")]
use super::super::durability::SyncMode;
use super::super::{Allow, CallResult, Engine, Limits, Work};
use crate::stream::wire::*;

pub(super) const ENSEMBLE: [KeeperId; 3] = [KeeperId(1), KeeperId(2), KeeperId(3)];
pub(super) const LEARNER: KeeperId = KeeperId(4);
/// A second spare.
pub(super) const SPARE: KeeperId = KeeperId(5);
const KEEPERS: usize = 5;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Fault {
    RequestLoss,
    ReplyLoss,
    Duplicate,
    Delay(u64),
    Partition,
    CrashBefore,
    LoseUnsynced,
    Tear,
    CrashAfterSync,
    /// Not armed on a request: `seed_run` damages a synced frame of a stopped keeper.
    DamageSynced,
}

impl Fault {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::RequestLoss => "request loss",
            Self::ReplyLoss => "reply loss",
            Self::Duplicate => "duplication",
            Self::Delay(_) => "delay",
            Self::Partition => "partition",
            Self::CrashBefore => "crash before WAL write",
            Self::LoseUnsynced => "lost unsynced write",
            Self::Tear => "torn WAL write",
            Self::CrashAfterSync => "crash after WAL sync",
            Self::DamageSynced => "damaged synced WAL frame",
        }
    }
}

pub(super) type Coverage = BTreeMap<&'static str, usize>;

/// How a keeper reopened after a synced WAL frame was damaged.
#[derive(Debug)]
pub(super) enum Damage {
    /// The frame's header failed its check, so the keeper refused to open.
    Refused,
    /// The keeper opened and answers `NotFound` for these streams.
    Quarantined(std::collections::HashSet<StreamId>),
}

pub(super) struct Network {
    state: Mutex<State>,
    limits: Limits,
    root: TempDir,
    seed: u64,
    started: tokio::time::Instant,
    scheduled: tokio::sync::Notify,
}

struct State {
    nodes: [Option<Engine>; KEEPERS],
    /// The journal chain the network serves for the test anchor: the
    /// enrollments of the spares, certified by two journal members.
    journal: Vec<CertifiedLink>,
    isolated: Option<KeeperId>,
    slow: Option<(KeeperId, u64)>,
    /// Keepers lost for good. A second loss follows a repair of the first.
    lost: Vec<KeeperId>,
    /// Faults armed on keepers, at most one per keeper.
    faults: Vec<(KeeperId, Fault)>,
    random: u64,
    proposals: u128,
    sent: u64,
    newest: u64,
    coverage: Coverage,
    trace: Option<Trace>,
    tape: Option<Tape>,
    paused_delivery: Option<PausedDelivery>,
}

struct PausedDelivery {
    keeper: KeeperId,
    identity: Identity,
    reached: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

/// Every keeper effect with its durable images, for Lean's reference replay.
#[derive(Default)]
struct Trace {
    rows: Vec<String>,
    schedule: Vec<String>,
    events: Vec<serde_json::Value>,
    identities: Vec<Identity>,
    /// The durable images of a crashed keeper, compared with its reopened images.
    durable: [Option<BTreeMap<StreamId, String>>; KEEPERS],
}

struct Client {
    network: Arc<Network>,
    identity: Identity,
}

impl Network {
    pub(super) fn new(seed: u64, limits: Limits) -> Arc<Self> {
        // The simulator injects lost and torn writes itself. Ordinary fsync
        // is sufficient to realign the WAL and its durable boundary here.
        #[cfg(feature = "testing")]
        SyncMode::Fsync.install();
        let mut network = Self {
            root: tempfile::tempdir().unwrap(),
            limits,
            seed,
            started: tokio::time::Instant::now(),
            scheduled: tokio::sync::Notify::new(),
            state: Mutex::new(State {
                nodes: [None, None, None, None, None],
                journal: Vec::new(),
                isolated: None,
                slow: None,
                lost: Vec::new(),
                faults: Vec::new(),
                random: seed,
                proposals: 0,
                sent: 0,
                newest: 0,
                coverage: Coverage::new(),
                trace: None,
                tape: None,
                paused_delivery: None,
            }),
        };
        let [first, second, third] = ENSEMBLE.map(|keeper| Some(network.open(keeper)));
        network.state.get_mut().nodes = [first, second, third, None, None];
        Arc::new(network)
    }

    /// Enroll `keeper` in `zone` in the journal chain the network serves,
    /// and start it if it is not running.
    pub(super) fn enroll(&self, keeper: KeeperId, zone: &str) {
        self.enroll_member(crate::stream::wire::test_member(keeper), zone);
    }

    /// Enroll `member` in `zone`, or rotate its key, in the served journal.
    pub(super) fn enroll_member(&self, member: journal_history::Member, zone: &str) {
        let keeper = member.keeper;
        let anchor = crate::stream::wire::test_anchor();
        let mut state = self.state.lock();
        let mut chain = journal_history::JournalChain::new(&anchor);
        for link in &state.journal {
            chain.extend(link).expect("the served journal verifies");
        }
        let link = journal_history::next_link(
            &chain.chain().checkpoint(),
            Epoch(0),
            Lsn(0),
            journal_history::LinkKind::Enroll {
                member,
                zone: zone.to_owned(),
            },
        );
        let statement = link.commit();
        let shares = ENSEMBLE[..2]
            .iter()
            .map(|&signer| {
                journal_history::sign_round(
                    &crate::stream::keeper::test_signer(signer),
                    signer,
                    std::slice::from_ref(&statement),
                )
                .remove(0)
            })
            .collect();
        state.journal.push(CertifiedLink { link, shares });
        if state.nodes[slot(keeper)].is_none() && !state.lost.contains(&keeper) {
            state.nodes[slot(keeper)] = Some(self.open(keeper));
        }
    }

    /// The ensemble `keeper`'s copy of `stream` names after its chain tail.
    pub(super) fn ensemble(&self, keeper: KeeperId, stream: StreamId) -> Option<[KeeperId; 3]> {
        self.state.lock().nodes[slot(keeper)]
            .as_ref()?
            .streams
            .get(&stream)?
            .ensemble()
    }

    /// Whether `keeper` dropped its records of `stream` on a `Discard`.
    pub(super) fn departed(&self, keeper: KeeperId, stream: StreamId) -> bool {
        self.state.lock().nodes[slot(keeper)]
            .as_ref()
            .and_then(|engine| engine.streams.get(&stream))
            .is_some_and(|stream| stream.departed)
    }

    /// Restart `keeper` with the newer history key `signer`, keeping its old one.
    pub(super) fn rekey(&self, keeper: KeeperId, signer: journal_history::Signer) {
        let mut state = self.state.lock();
        drop(state.nodes[slot(keeper)].take());
        let history = super::super::History::new(
            vec![crate::stream::keeper::test_signer(keeper), signer],
            None,
        )
        .unwrap();
        state.nodes[slot(keeper)] = Some(
            Engine::open(
                &self.root.path().join(keeper.0.to_string()),
                keeper,
                self.limits,
                history,
                Arc::new(Allow),
                None,
            )
            .unwrap(),
        );
    }

    /// `keeper`'s view of `stream`.
    pub(super) fn view(&self, keeper: KeeperId, stream: StreamId) -> Option<StreamView> {
        Some(
            self.state.lock().nodes[slot(keeper)]
                .as_ref()?
                .streams
                .get(&stream)?
                .view
                .clone(),
        )
    }

    /// Stop `keeper` for good, keeping its disk.
    pub(super) fn stop(&self, keeper: KeeperId) {
        self.state.lock().nodes[slot(keeper)] = None;
    }

    fn open(&self, keeper: KeeperId) -> Engine {
        Engine::open_test(
            &self.root.path().join(keeper.0.to_string()),
            keeper,
            self.limits,
            Arc::new(Allow),
        )
        .unwrap()
    }

    pub(super) fn client(self: &Arc<Self>, identity: &Identity) -> Arc<dyn Transport> {
        Arc::new(Client {
            network: self.clone(),
            identity: identity.clone(),
        })
    }

    pub(super) fn next_proposal(&self) -> u128 {
        let mut state = self.state.lock();
        state.proposals += 1;
        state.proposals
    }

    pub(super) fn arm(&self, keeper: KeeperId, fault: Fault) {
        let mut state = self.state.lock();
        self.control(&mut state, format!("arm {} {fault:?}", keeper.0));
        assert!(state.faults.iter().all(|(armed, _)| *armed != keeper));
        state.faults.push((keeper, fault));
        if matches!(fault, Fault::Partition) {
            assert!(state.isolated.replace(keeper).is_none());
        }
    }

    /// Hold one append in transit while all keepers continue serving other packets.
    pub(super) fn pause_next_append(
        &self,
        keeper: KeeperId,
        identity: &Identity,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, arrived) = oneshot::channel();
        let (resume, wait) = oneshot::channel();
        assert!(self.state.lock().paused_delivery.replace(PausedDelivery {
            keeper, identity: identity.clone(), reached, resume: wait,
        }).is_none());
        (arrived, resume)
    }

    async fn wait_if_paused(&self, packet: &Packet) {
        let paused = {
            let mut state = self.state.lock();
            if state.paused_delivery.as_ref().is_some_and(|pause| {
                pause.keeper == packet.keeper && pause.identity == packet.identity
                    && matches!(&packet.request, Request::Append { entries, .. } if !entries.is_empty())
            }) {
                state.paused_delivery.take()
            } else {
                None
            }
        };
        if let Some(paused) = paused {
            let _ = paused.reached.send(());
            let _ = paused.resume.await;
        }
    }

    /// Drop the armed faults that no request fired, and end any partition.
    pub(super) fn heal(&self) {
        let mut state = self.state.lock();
        self.synchronous_effect(&mut state.tape, Step::Control { action: "heal".to_owned() });
        state.faults.clear();
        state.isolated = None;
        state.slow = None;
    }

    pub(super) fn isolate(&self, keeper: Option<KeeperId>) {
        let mut state = self.state.lock();
        self.control(&mut state, format!("isolate {}", keeper.map_or(0, |id| id.0)));
        state.isolated = keeper;
    }

    /// Delay both sides of every packet on this lane across the whole phase.
    pub(super) fn slow(&self, keeper: KeeperId, milliseconds: u64) {
        let mut state = self.state.lock();
        self.control(&mut state, format!("slow {} {milliseconds}", keeper.0));
        state.slow = Some((keeper, milliseconds));
    }

    pub(super) fn lose_disk(&self, keeper: KeeperId) {
        let mut state = self.state.lock();
        self.control(&mut state, format!("lose_disk {}", keeper.0));
        let lost = state.nodes[slot(keeper)]
            .take()
            .expect("lost keeper was running");
        let images = state.trace.as_mut().map(|trace| trace.images(&lost));
        drop(lost);
        fs::remove_dir_all(self.root.path().join(keeper.0.to_string())).unwrap();
        self.mark_lost(&mut state, keeper, images);
        state.hit("disk loss");
    }

    /// Stop `keeper`, flip one bit in a synced WAL frame carrying the entry that holds
    /// `payload`, and restart it. `pick` chooses the frame and the bit, within the fragment
    /// header when `header`, else after it. A keeper that refuses
    /// to open is lost like a lost disk. One that opens has quarantined the frame's stream
    /// and answers a seal for it from `prober` with `NotFound`.
    pub(super) fn damage_synced(
        &self,
        keeper: KeeperId,
        payload: &Bytes,
        pick: u64,
        header: bool,
        prober: &Identity,
    ) -> Damage {
        let mut state = self.state.lock();
        state.note(format_args!("damage_synced {} {pick}", keeper.0));
        self.synchronous_effect(&mut state.tape, Step::Control { action: format!("damage_synced {} {pick} {header}", keeper.0) });
        let running = state.nodes[slot(keeper)].take().expect("damaged keeper was running");
        let images = state.trace.as_mut().map(|trace| trace.images(&running));
        drop(running);
        let dir = self.root.path().join(keeper.0.to_string());
        let frames = wal_frames(&dir, payload);
        assert!(!frames.is_empty(), "no synced WAL frame holds the record to damage");
        let (path, body) = &frames[(pick % frames.len() as u64) as usize];
        let mut bytes = fs::read(path).unwrap();
        // The stream, flags and header check: the bytes a damaged frame must not be trusted for.
        const HEADER: usize = 21;
        let offset = if header {
            (pick >> 16) as usize % HEADER
        } else {
            HEADER + (pick >> 16) as usize % (body.len() - HEADER)
        };
        bytes[body.start + offset] ^= 1 << ((pick >> 8) % 8);
        if body.end < bytes.len() {
            state.hit("damaged frame before valid frames");
        }
        fs::write(path, bytes).unwrap();
        state.hit(Fault::DamageSynced.name());
        match Engine::open_test(&dir, keeper, self.limits, Arc::new(Allow)) {
            Ok(mut engine) => {
                let quarantined = engine.wal.quarantined.clone();
                for &stream in &quarantined {
                    assert!(!engine.streams.contains_key(&stream), "a quarantined stream kept its state");
                }
                let mut seal = |stream| {
                    let (work, mut result) = Work::new(
                        prober,
                        Request::Seal {
                            stream,
                            epoch: Epoch(u64::MAX),
                            proposal: 1,
                            chain_head: LinkIndex(0),
                            certified: None,
                        },
                    );
                    engine.process(VecDeque::from([work])).unwrap();
                    result.try_recv().unwrap().0.unwrap()
                };
                for &stream in &quarantined {
                    assert_eq!(seal(stream), Reply::Refused(Refusal::NotFound), "a quarantined stream promised");
                }
                if let (Some(trace), Some(images)) = (&mut state.trace, images) {
                    let absent = trace_image(None, KeeperId(0), &mut Vec::new());
                    for (stream, before) in &images {
                        if quarantined.contains(stream) {
                            trace.rows.push(format!("lose 0 {} 0 {before} {absent}", keeper.0));
                        }
                    }
                }
                state.nodes[slot(keeper)] = Some(engine);
                if state.nodes[slot(LEARNER)].is_none() && !state.lost.contains(&LEARNER) {
                    state.nodes[slot(LEARNER)] = Some(self.open(LEARNER));
                }
                state.hit("damaged stream quarantined");
                Damage::Quarantined(quarantined)
            }
            Err(error) => {
                assert_eq!(
                    error.kind(),
                    io::ErrorKind::InvalidData,
                    "a damaged WAL must be refused as invalid data: {error}"
                );
                self.mark_lost(&mut state, keeper, images);
                state.hit("damaged WAL refused");
                Damage::Refused
            }
        }
    }

    /// Whether a WAL frame of `keeper` carries the entry that holds `payload`. A checkpoint
    /// moves records out of the WAL.
    /// Finish every running keeper's checkpoint, whose worker retires WAL segments off the
    /// simulated schedule. Until a keeper next processes a request, its WAL files stay put.
    pub(super) fn settle_checkpoints(&self) {
        let mut state = self.state.lock();
        for engine in state.nodes.iter_mut().flatten() {
            engine.drain_checkpoints().unwrap();
        }
    }

    pub(super) fn wal_holds(&self, keeper: KeeperId, payload: &Bytes) -> bool {
        let _state = self.state.lock();
        !wal_frames(&self.root.path().join(keeper.0.to_string()), payload).is_empty()
    }

    /// Count `keeper`, whose durable images were `images`, as lost for good and start the learner.
    fn mark_lost(
        &self,
        state: &mut State,
        keeper: KeeperId,
        images: Option<BTreeMap<StreamId, String>>,
    ) {
        assert!(!state.lost.contains(&keeper), "{keeper:?} was lost twice");
        state.lost.push(keeper);
        if let (Some(trace), Some(images)) = (&mut state.trace, images) {
            let absent = trace_image(None, KeeperId(0), &mut Vec::new());
            for before in images.values() {
                trace.rows.push(format!("lose 0 {} 0 {before} {absent}", keeper.0));
            }
            trace.durable[slot(keeper)] = None;
        }
        if state.nodes[slot(LEARNER)].is_none() && !state.lost.contains(&LEARNER) {
            state.nodes[slot(LEARNER)] = Some(self.open(LEARNER));
        }
    }

    pub(super) fn restart_survivors(&self) {
        self.restart(&ENSEMBLE);
    }

    /// Crash and reopen every keeper of `keepers` that is not lost, including one that
    /// a fault already stopped.
    pub(super) fn restart(&self, keepers: &[KeeperId]) {
        let mut state = self.state.lock();
        for &keeper in keepers {
            if state.lost.contains(&keeper) {
                continue;
            }
            self.control(&mut state, format!("restart {}", keeper.0));
            let state = &mut *state;
            let running = state.nodes[slot(keeper)].take();
            let before = state.trace.as_mut().map(|trace| match &running {
                Some(running) => trace.images(running),
                None => trace.durable[slot(keeper)].take().unwrap_or_default(),
            });
            drop(running);
            let engine = self.open(keeper);
            if let (Some(trace), Some(before)) = (&mut state.trace, before) {
                let after = trace.images(&engine);
                for stream in before.keys().chain(after.keys()).collect::<std::collections::BTreeSet<_>>() {
                    let image = |images: &BTreeMap<StreamId, String>| {
                        images.get(stream).cloned().unwrap_or_else(|| trace_image(None, KeeperId(0), &mut Vec::new()))
                    };
                    let row = format!("reopen 0 {} 0 {} {}", keeper.0, image(&before), image(&after));
                    trace.rows.push(row);
                }
            }
            state.nodes[slot(keeper)] = Some(engine);
            state.hit("reopened WAL");
        }
    }

    pub(super) fn hit(&self, name: &'static str) {
        self.state.lock().hit(name);
    }

    pub(super) fn coverage(&self) -> Coverage {
        self.state.lock().coverage.clone()
    }

    pub(super) fn record_trace(&self) {
        self.state.lock().trace = Some(Trace::default());
    }

    pub(super) fn tape(&self, tape: Tape) {
        let mut state = self.state.lock();
        assert!(state.tape.replace(tape).is_none());
    }

    pub(super) fn finish_tape(&self) {
        if let Some(tape) = &mut self.state.lock().tape { tape.finish(); }
    }

    pub(super) fn tape_deadline(&self) {
        if let Some(tape) = &mut self.state.lock().tape {
            tape.deadline();
        }
    }

    pub(super) fn saved_schedule(&self) -> Option<Schedule> {
        self.state.lock().tape.as_ref().map(|tape| tape.schedule().clone())
    }

    pub(super) fn schedule_failure(&self) -> Option<Divergence> {
        self.state.lock().tape.as_ref().and_then(|tape| tape.failure().cloned())
    }

    fn tick_ms(&self) -> u64 { self.started.elapsed().as_millis() as u64 }

    fn control(&self, state: &mut State, action: String) {
        state.note(format_args!("{action}"));
        self.synchronous_effect(&mut state.tape, Step::Control { action });
    }

    pub(super) async fn idle(&self, name: &str, advance_ms: u64) {
        sleep(advance_ms).await;
        self.scheduled_effect(Step::Clock { name: name.to_owned(), advance_ms }).await;
    }

    fn synchronous_effect(&self, tape: &mut Option<Tape>, step: Step) {
        if let Some(tape) = tape {
            tape.step(self.tick_ms(), step);
            self.scheduled.notify_waiters();
        }
    }

    async fn scheduled_effect(&self, step: Step) {
        loop {
            let next = self.scheduled.notified();
            {
                let mut state = self.state.lock();
                let Some(tape) = &mut state.tape else { return };
                if tape.ready(&step) {
                    tape.step(self.tick_ms(), step);
                    self.scheduled.notify_waiters();
                    return;
                }
            }
            next.await;
        }
    }

    pub(super) fn write_trace(&self, seed: u64, out: &mut impl Write) -> io::Result<()> {
        writeln!(out, "seed {seed}")?;
        for row in &self.state.lock().trace.as_ref().unwrap().rows {
            writeln!(out, "{row}")?;
        }
        Ok(())
    }

    pub(super) fn write_schedule(&self, seed: u64, out: &mut impl Write) -> io::Result<()> {
        writeln!(out, "seed {seed}")?;
        for step in &self.state.lock().trace.as_ref().unwrap().schedule {
            writeln!(out, "{step}")?;
        }
        Ok(())
    }

    pub(super) fn event(
        &self,
        event: &'static str,
        prior: Option<u64>,
        evidence: serde_json::Value,
    ) -> u64 {
        let mut state = self.state.lock();
        let Some(trace) = state.trace.as_mut() else {
            return 0;
        };
        let seq = trace.events.len() as u64 + 1;
        let prior = prior.or_else(|| seq.checked_sub(1).filter(|&value| value != 0));
        trace.events.push(serde_json::json!({
            "schema_version": 1, "suite": "logkeeper", "seed": self.seed, "seq": seq,
            "owner": "logkeeper", "event": event, "operation_id": "healthy-core-recovery",
            "tick_ms": self.started.elapsed().as_millis() as u64,
            "stream_id": format!("{:032x}", super::STREAM.0),
            "actor": evidence.get("epoch").map_or("keeper-core", |_| "recovery-writer"),
            "epoch": evidence.get("epoch"), "position": evidence.get("position"),
            "prior": prior.into_iter().collect::<Vec<_>>(), "evidence": evidence,
        }));
        seq
    }

    pub(super) fn write_events(&self, out: &mut impl Write) -> io::Result<()> {
        for event in &self.state.lock().trace.as_ref().unwrap().events {
            serde_json::to_writer(&mut *out, event)?;
            writeln!(out)?;
        }
        Ok(())
    }

    /// Close a keeper before the independent offline audit opens its media.
    /// No packet can reach the keeper until its serving engine is restored.
    pub(super) fn audit_offline(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        positions: &[Lsn],
    ) -> io::Result<Option<Vec<Option<journal_history::Leaf>>>> {
        use super::super::offline;

        let mut state = self.state.lock();
        if state.tape.is_some() {
            self.synchronous_effect(&mut state.tape, Step::Control { action: format!("audit_offline {}", keeper.0) });
        }
        let Some(mut node) = state.nodes[slot(keeper)].take() else {
            return Ok(None);
        };
        if let Err(error) = node.drain_checkpoints() {
            state.nodes[slot(keeper)] = Some(node);
            return Err(error);
        }
        drop(node);
        let data = self.root.path().join(keeper.0.to_string());
        let audited = (|| {
            let report = offline::verify(&data, keeper)?;
            if !report.ok {
                return Err(io::Error::other(format!(
                    "offline verification failed for {keeper:?}: {:?}",
                    report.problems
                )));
            }
            offline::retained_leaves(&data, keeper, stream, positions)
        })();
        state.nodes[slot(keeper)] = Some(self.open(keeper));
        audited
    }

    /// Read the payload from the actual keeper state or extent, even before its
    /// commit watermark has been published. Never send these probes to a writer.
    pub(super) fn copies(
        &self,
        keepers: &[KeeperId],
        stream: StreamId,
        at: Lsn,
        payload: &Bytes,
        committed: bool,
    ) -> usize {
        let mut state = self.state.lock();
        keepers
            .iter()
            .filter(|&&keeper| {
                let Some(node) = &mut state.nodes[slot(keeper)] else {
                    return false;
                };
                let Some(stream) = node.streams.get(&stream) else {
                    return false;
                };
                if stream.deleted || at < stream.view.floor {
                    return false;
                }
                let through = if committed {
                    stream.view.head
                } else {
                    stream.view.tail
                };
                matches!(
                    stream.page(at, 1, through, &mut node.wal.reader).unwrap(),
                    Reply::Records { records, .. } if records == [(at, payload.clone())]
                )
            })
            .count()
    }

    fn deliver(&self, packet: &Packet) -> CallResult {
        let mut state = self.state.lock();
        let Packet {
            serial,
            keeper,
            identity,
            request,
            fault,
            ..
        } = packet;
        state.note(format_args!("deliver {serial} {}", keeper.0));
        if *serial < state.newest {
            state.hit("reordering");
        }
        state.newest = state.newest.max(*serial);
        if state.isolated == Some(*keeper) || state.lost.contains(keeper) {
            return Err(TransportError::Unreachable);
        }
        let state = &mut *state;
        let node = &mut state.nodes[slot(*keeper)];
        if matches!(fault, Some(Fault::CrashBefore)) {
            self.synchronous_effect(&mut state.tape, Step::Wal {
                packet_id: *serial, outcome: WalOutcome::CrashBeforeWrite, durable_round_bytes: Vec::new(),
            });
            if let (Some(trace), Some(engine)) = (&mut state.trace, node.as_ref()) {
                trace.durable[slot(*keeper)] = Some(trace.images(engine));
            }
            *node = None;
            *state.coverage.entry("crashed").or_default() += 1;
            return Err(TransportError::Unreachable);
        }
        let Some(engine) = node else {
            return Err(TransportError::Unreachable);
        };
        let stream = crate::stream::codec::stream(request);
        // The per-stream replay covers the ordinary operations of the Study 119
        // schema. Listings, joins, proof reads, discards and enrollment have no
        // row in it.
        let traced = !engine.wal.quarantined.contains(&stream) && matches!(
            request,
            Request::Create { .. }
                | Request::Seal { .. }
                | Request::Prepare { .. }
                | Request::Sync { .. }
                | Request::Append { .. }
                | Request::Trim { .. }
                | Request::Check { .. }
                | Request::Recover { .. }
                | Request::Read { .. }
        );
        let before = state.trace.as_mut().filter(|_| traced).map(|trace| {
            let caller = trace.identity(identity);
            (caller, trace.images(engine))
        });
        engine.wal.retain_unsynced = match fault {
            Some(Fault::LoseUnsynced) => Some(0),
            Some(Fault::Tear) => Some(packet.cut),
            _ => None,
        };
        let (work, mut result) = Work::new(identity, request.clone());
        let rounds = engine.wal.rounds.len();
        let outcome = engine.process(VecDeque::from([work]));
        if outcome.is_ok() {
            engine.drain_proofs();
        }
        if state.tape.is_some() {
            let durable_round_bytes = engine.wal.rounds[rounds..].to_vec();
            let wal = match (&outcome, fault) {
                (Ok(()), Some(Fault::CrashAfterSync)) if !durable_round_bytes.is_empty() => Some(WalOutcome::CrashAfterSync),
                (Ok(()), _) if !durable_round_bytes.is_empty() => Some(WalOutcome::Durable),
                (Err(error), Some(Fault::LoseUnsynced)) if is_cut(error) => Some(WalOutcome::LostUnsynced),
                (Err(error), Some(Fault::Tear)) if is_cut(error) => Some(WalOutcome::Torn),
                _ => None,
            };
            if let Some(outcome) = wal {
                self.synchronous_effect(&mut state.tape, Step::Wal { packet_id: *serial, outcome, durable_round_bytes });
            }
        }
        let mut record = |reply: Option<&CallResult>, engine: &Engine| {
            if let (Some(trace), Some((caller, before))) = (&mut state.trace, &before) {
                let after = trace.images(engine);
                let image = |images: &BTreeMap<StreamId, String>| {
                    images.get(&stream).cloned().unwrap_or_else(|| trace_image(None, KeeperId(0), &mut Vec::new()))
                };
                let (before, after) = (image(before), image(&after));
                let row = trace_row(
                    packet,
                    *caller,
                    &before,
                    &after,
                    request,
                    reply,
                    engine.streams.get(&stream),
                    &mut trace.identities,
                );
                trace.rows.push(row);
            }
        };
        match outcome {
            Ok(()) if matches!(fault, Some(Fault::CrashAfterSync)) => {
                assert!(engine.wal.rounds.len() > rounds, "crash missed WAL sync");
                record(None, engine);
                if let Some(trace) = &mut state.trace {
                    trace.durable[slot(*keeper)] = Some(trace.images(engine));
                }
                state.nodes[slot(*keeper)] = None;
                *state.coverage.entry("crashed").or_default() += 1;
                Err(TransportError::Unreachable)
            }
            Ok(()) => {
                // A publication that commits a `Delete` is answered after the
                // erasing checkpoint.
                let reply = match result.try_recv() {
                    Ok(reply) => reply.0,
                    Err(_) => {
                        engine.drain_checkpoints().expect("finish delete compaction");
                        result.try_recv().expect("keeper must finish work").0
                    }
                };
                record(Some(&reply), engine);
                if matches!(request, Request::Append { head, .. } if head.0 != 0)
                    && matches!(reply, Ok(Reply::Appended { .. }))
                {
                    state.hit("head publication");
                }
                reply
            }
            Err(error) if is_cut(&error) => {
                assert!(
                    result.try_recv().is_err(),
                    "durability: a success reply escaped a failed WAL sync"
                );
                if let (Some(trace), Some((_, before))) = (&mut state.trace, before) {
                    trace.durable[slot(*keeper)] = Some(before);
                }
                state.nodes[slot(*keeper)] = None;
                state.hit("crashed");
                Err(TransportError::Unreachable)
            }
            Err(error) => panic!("unexpected keeper I/O error: {error}"),
        }
    }
}

fn is_cut(error: &io::Error) -> bool {
    error.to_string() == "simulated crash before WAL sync"
}

impl State {
    fn hit(&mut self, name: &'static str) {
        *self.coverage.entry(name).or_default() += 1;
    }

    fn note(&mut self, event: std::fmt::Arguments<'_>) {
        if let Some(trace) = &mut self.trace {
            trace.schedule.push(event.to_string());
        }
    }
}

struct Packet {
    serial: u64,
    keeper: KeeperId,
    request: Request,
    identity: Identity,
    fault: Option<Fault>,
    cut: usize,
}

impl Trace {
    fn identity(&mut self, identity: &Identity) -> usize {
        match self.identities.iter().position(|known| known == identity) {
            Some(index) => index + 1,
            None => {
                self.identities.push(identity.clone());
                self.identities.len()
            }
        }
    }

    fn images(&mut self, engine: &Engine) -> BTreeMap<StreamId, String> {
        engine
            .streams
            .iter()
            .map(|(id, stream)| (*id, trace_image(Some(stream), engine.keeper, &mut self.identities)))
            .collect()
    }
}

/// One run of records of one epoch, as the trace schema lists them.
struct Run {
    epoch: Epoch,
    first: Lsn,
    last: Lsn,
}

/// The epoch runs of `records` from `from`.
fn runs<'a>(from: Lsn, records: impl Iterator<Item = &'a super::super::state::Record>) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for (index, record) in records.enumerate() {
        let lsn = Lsn(from.0 + index as u64);
        match runs.last_mut() {
            Some(run) if run.epoch == record.epoch => run.last = lsn,
            _ => runs.push(Run {
                epoch: record.epoch,
                first: lsn,
                last: lsn,
            }),
        }
    }
    runs
}

fn trace_runs(row: &mut String, runs: &[Run]) {
    use std::fmt::Write;
    write!(row, " {}", runs.len()).unwrap();
    for run in runs {
        write!(row, " {} {} {}", run.epoch.0, run.first.0, run.last.0).unwrap();
    }
}

/// The view, with the ensemble and the epoch runs of `stream`, the keeper's
/// state after the request.
fn trace_view(
    row: &mut String,
    view: &StreamView,
    stream: Option<&super::super::state::Stream>,
    keeper: KeeperId,
    identities: &mut Vec<Identity>,
) {
    use std::fmt::Write;
    let (promised, owner) = view.promised.as_ref().map_or((0, 0), |(epoch, owner, _)| {
        let index = match identities.iter().position(|known| known == owner) {
            Some(index) => index + 1,
            None => {
                identities.push(owner.clone());
                identities.len()
            }
        };
        (u128::from(epoch.0) + 1, index)
    });
    let ensemble = stream
        .and_then(super::super::state::Stream::ensemble)
        .unwrap_or([KeeperId(0); 3]);
    write!(
        row,
        " {promised} {owner} {} {} {} {} {} {} {} {}",
        view.synced.map_or(0, |epoch| u128::from(epoch.0) + 1),
        view.floor.0,
        view.tail.0,
        view.head.0,
        u8::from(!ensemble.contains(&keeper)),
        ensemble[0].0,
        ensemble[1].0,
        ensemble[2].0,
    )
    .unwrap();
    let held = stream.map_or_else(Vec::new, |stream| runs(stream.view.floor, stream.records.iter()));
    trace_runs(row, &held);
}

/// `exists deleted` then the view, then `0` or `1 floor from tail runs` for a staged Sync.
fn trace_image(
    stream: Option<&super::super::state::Stream>,
    keeper: KeeperId,
    identities: &mut Vec<Identity>,
) -> String {
    use std::fmt::Write;
    let Some(stream) = stream else {
        return "0 0 0 0 0 1 0 0 1 0 0 0 0 0".into();
    };
    let mut row = format!("1 {}", u8::from(stream.deleted));
    trace_view(&mut row, &stream.view, Some(stream), keeper, identities);
    match &stream.staging {
        None => row.push_str(" 0"),
        Some(staging) => {
            write!(row, " 1 {} {} {}", staging.floor.0, staging.from.0, staging.tail().0).unwrap();
            trace_runs(&mut row, &runs(staging.from, staging.records.iter()));
        }
    }
    row
}

/// `verb serial keeper caller before after request-fields reply-tag reply-fields`.
fn trace_row(
    packet: &Packet,
    caller: usize,
    before: &str,
    after: &str,
    request: &Request,
    reply: Option<&CallResult>,
    state: Option<&super::super::state::Stream>,
    identities: &mut Vec<Identity>,
) -> String {
    use std::fmt::Write;
    let ensemble = |e: &[KeeperId; 3]| format!("{} {} {}", e[0].0, e[1].0, e[2].0);
    let (verb, fields) = match request {
        Request::Create { genesis, .. } => (
            "create",
            ensemble(
                &journal_history::StreamGenesis::parse(genesis)
                    .expect("simulated geneses parse")
                    .ensemble
                    .map(|member| member.keeper),
            ),
        ),
        Request::Seal { epoch, .. } | Request::Prepare { epoch, .. } => (
            "seal",
            format!(
                "{} {}",
                epoch.0,
                ensemble(&state.and_then(super::super::state::Stream::ensemble).unwrap_or([KeeperId(0); 3]))
            ),
        ),
        Request::Sync { epoch, floor, from, entries, head, complete, .. } => {
            let records = super::super::state::record_count(entries);
            let mut fields = format!(
                "{} {} {} {} {} {}",
                epoch.0, floor.0, from.0, records, head.0, u8::from(*complete)
            );
            // The epoch of a record comes from the chain's `Seal` links, so the
            // runs the request carried are the ones the keeper gave its records.
            let carried = state.map_or_else(Vec::new, |stream| {
                let (first, held) = match &stream.staging {
                    Some(staging) => (staging.from, &staging.records),
                    None => (stream.view.floor, &stream.records),
                };
                let skip = from.0.saturating_sub(first.0) as usize;
                runs(*from, held.iter().skip(skip).take(records))
            });
            trace_runs(&mut fields, &carried);
            ("sync", fields)
        }
        Request::Append { epoch, at, entries, head, .. } => (
            "append",
            format!(
                "{} {} {} {}",
                epoch.0,
                at.0,
                super::super::state::record_count(entries),
                head.0
            ),
        ),
        Request::Trim { epoch, through, .. } => ("trim", format!("{} {}", epoch.0, through.0)),
        Request::Check { epoch, .. } => ("check", format!("{}", epoch.0)),
        Request::Recover { epoch, from, max, .. } => {
            ("recover", format!("{} {} {}", epoch.0, from.0, max))
        }
        Request::Read { from, max, .. } => ("read", format!("{} {}", from.0, max)),
        Request::List { .. } => unreachable!("listings observe no stream and are not traced"),
        Request::StageOriginal { .. }
        | Request::SampleClock { .. }
        | Request::Join { .. }
        | Request::Chain { .. }
        | Request::Leaves { .. }
        | Request::Path { .. }
        | Request::Consistency { .. }
        | Request::HeadShare { .. }
        | Request::FinishPublication { .. }
        | Request::Discard { .. }
        | Request::Damaged { .. }
        | Request::Restore { .. }
        | Request::Enrollment => {
            unreachable!("the trace schema covers ordinary operations")
        }
        Request::MarkReplay {
            epoch, through, at, ..
        } => ("mark_replay", format!("{} {} {}", epoch.0, through.0, at.0)),
        Request::Envelope(_) => unreachable!("the simulator delivers single requests"),
    };
    let mut row = format!(
        "{verb} {} {} {caller} {before} {after} {fields}",
        packet.serial, packet.keeper.0
    );
    match reply {
        None => row.push_str(" 10"),
        Some(Err(_)) => row.push_str(" 11"),
        Some(Ok(reply)) => match reply {
            Reply::Refused(_) => row.push_str(" 0"),
            Reply::Created => row.push_str(" 1"),
            Reply::Sealed { view, .. } => {
                row.push_str(" 2");
                trace_view(&mut row, view, state, packet.keeper, identities);
            }
            Reply::Synced { tail, .. } => write!(row, " 3 {}", tail.0).unwrap(),
            Reply::Appended { tail, .. } => write!(row, " 4 {}", tail.0).unwrap(),
            Reply::Trimmed { floor, .. } => write!(row, " 5 {}", floor.0).unwrap(),
            Reply::Checked(view) => {
                row.push_str(" 6");
                trace_view(&mut row, view, state, packet.keeper, identities);
            }
            Reply::Records { floor, records, head } => {
                write!(row, " 7 {} {} {}", floor.0, head.0, records.len()).unwrap();
                for (lsn, _) in records {
                    write!(row, " {}", lsn.0).unwrap();
                }
            }
            Reply::Entries { floor, entries, head } => {
                let Request::Recover { from, .. } = request else {
                    unreachable!("only a recovery is answered with entries")
                };
                let records = super::super::state::record_count(entries) as u64;
                write!(row, " 7 {} {} {records}", floor.0, head.0).unwrap();
                for lsn in from.0..from.0 + records {
                    write!(row, " {lsn}").unwrap();
                }
            }
            Reply::Listed { .. } => unreachable!("listings are not traced"),
            Reply::OriginalSample(_)
            | Reply::ClockSample(_)
            | Reply::Joined
            | Reply::Chain { .. }
            | Reply::HeadShare(_)
            | Reply::Leaves { .. }
            | Reply::Path { .. }
            | Reply::Consistency { .. }
            | Reply::Discarded
            | Reply::Damaged { .. }
            | Reply::Restored
            | Reply::Enrollment { .. } => {
                unreachable!("the trace schema covers ordinary operations")
            }
            Reply::Envelope(_) => unreachable!("the simulator delivers single requests"),
        },
    }
    row
}

impl Transport for Client {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn call(&self, keeper: KeeperId, request: Request) -> BoxFuture<'_, CallResult> {
        Box::pin(async move {
            let network = self.network.clone();
            if let Request::Chain { stream, from } = &request {
                let anchor = crate::stream::wire::test_anchor();
                let state = network.state.lock();
                if *stream == anchor.stream() && !state.journal.is_empty() {
                    return Ok(Reply::Chain {
                        genesis: anchor.genesis().clone(),
                        roster: Vec::new(),
                        links: state
                            .journal
                            .iter()
                            .filter(|link| link.link.index >= *from)
                            .cloned()
                            .collect(),
                    });
                }
            }
            let (mut packet, delivery, response) = {
                let mut state = network.state.lock();
                state.sent += 1;
                let armed = state.faults.iter().position(|(target, _)| *target == keeper);
                let fault = if let Some(armed) = armed
                    && matches!(&request, Request::Append { entries, .. } if !entries.is_empty())
                {
                    let fault = state.faults.remove(armed).1;
                    state.hit(fault.name());
                    Some(fault)
                } else {
                    None
                };
                let serial = state.sent;
                let slow = state
                    .slow
                    .filter(|(target, _)| *target == keeper)
                    .map_or(0, |(_, ms)| ms);
                if slow != 0 {
                    state.hit("fail-slow packet");
                }
                let decision = if let Some(tape) = &mut state.tape {
                    let encoded = crate::stream::codec::encode_request(&request).expect("encode scheduled packet");
                    let decision = tape.packet(network.tick_ms(), self.identity.as_str().to_owned(), format!("{:032x}", keeper.0), serial,
                        &encoded, slow, fault);
                    network.scheduled.notify_waiters();
                    decision
                } else {
                    let jitter = random(&mut state.random);
                    Decision { delivery_ms: 1 + jitter % 7 + slow, response_ms: 1 + (jitter >> 8) % 7 + slow,
                        cut: 1 + (jitter % 120) as usize, fault }
                };
                let Decision { delivery_ms: delivery, response_ms: response, cut, fault } = decision;
                state.note(format_args!(
                    "send {serial} {} {delivery} {response} {cut} {fault:?}",
                    keeper.0,
                ));
                (
                    Packet {
                        serial,
                        keeper,
                        request,
                        identity: self.identity.clone(),
                        fault,
                        cut,
                    },
                    delivery,
                    response,
                )
            };
            let (done, reply) = tokio::sync::oneshot::channel();
            // A caller that drops its future cannot recall a transmitted packet.
            tokio::spawn(async move {
                let extra = match packet.fault {
                    Some(Fault::Delay(milliseconds)) => milliseconds,
                    _ => 0,
                };
                sleep(delivery + extra).await;
                if matches!(packet.fault, Some(Fault::RequestLoss)) {
                    network.scheduled_effect(Step::DropRequest { packet_id: packet.serial }).await;
                    network.state.lock().note(format_args!("drop_request {}", packet.serial));
                    let _ = done.send(Err(TransportError::TimedOut));
                    return;
                }
                network.wait_if_paused(&packet).await;
                network.scheduled_effect(Step::Deliver { packet_id: packet.serial, duplicate: false }).await;
                let result = network.deliver(&packet);
                sleep(response).await;
                let duplicate = matches!(packet.fault, Some(Fault::Duplicate));
                let capacity = matches!(
                    result,
                    Ok(Reply::Refused(
                        Refusal::Full { .. } | Refusal::TooLarge { .. }
                    ))
                );
                let drop_reply = matches!(packet.fault, Some(Fault::ReplyLoss))
                    || (duplicate && capacity);
                network.scheduled_effect(Step::Reply { packet_id: packet.serial, dropped: drop_reply }).await;
                let action = if drop_reply { "drop_reply" } else { "reply" };
                network.state.lock().note(format_args!("{action} {}", packet.serial));
                let reply = if drop_reply { Err(TransportError::TimedOut) } else { result };
                let _ = done.send(reply);
                if duplicate {
                    sleep(9).await;
                    packet.fault = None;
                    network.scheduled_effect(Step::Deliver { packet_id: packet.serial, duplicate: true }).await;
                    let _ = network.deliver(&packet);
                    network.hit("duplicate delivered");
                }
            });
            reply.await.unwrap()
        })
    }
}

fn slot(keeper: KeeperId) -> usize {
    keeper.0 as usize - 1
}

pub(super) async fn sleep(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

pub(super) fn random(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_add(0x9e3779b97f4a7c15);
    let mut bits = *seed;
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d049bb133111eb);
    bits ^ (bits >> 31)
}


/// The frames in the WAL segments under `dir` that carry an entry holding `payload`, in
/// WAL order.
fn wal_frames(dir: &std::path::Path, payload: &[u8]) -> Vec<(std::path::PathBuf, std::ops::Range<usize>)> {
    let mut frames = Vec::new();
    for entry in fs::read_dir(dir.join("segments")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "seg") {
            continue;
        }
        // A finishing checkpoint retires segments.
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let holding = frames_holding(&bytes, payload);
        frames.extend(holding.into_iter().map(|body| (path.clone(), body)));
    }
    frames.sort_by_key(|(path, body)| (path.clone(), body.start));
    frames
}

/// The body ranges of the frames in `segment` that carry an entry holding `payload`.
fn frames_holding(segment: &[u8], payload: &[u8]) -> Vec<std::ops::Range<usize>> {
    use super::super::wal_bytes::{FRAME_HEADER_BYTES, decode_fragment};
    // The fragment flags of `wal.rs`.
    const START: u8 = 1;
    const END: u8 = 2;
    let mut holding = Vec::new();
    let mut open: BTreeMap<u128, (Vec<u8>, Vec<std::ops::Range<usize>>)> = BTreeMap::new();
    let mut at = 0;
    while at < segment.len() {
        let len = u32::from_be_bytes(segment[at..at + 4].try_into().unwrap()) as usize;
        let body = at + FRAME_HEADER_BYTES..at + FRAME_HEADER_BYTES + len;
        at = body.end;
        let (stream, flags, fragment) =
            decode_fragment(&segment[body.clone()]).expect("a synced frame decodes");
        // Entry fragments begin with their four-byte header check.
        let fragment = if flags <= START | END { &fragment[4..] } else { fragment };
        if flags & START != 0 {
            open.insert(stream, Default::default());
        }
        // A segment's continuation marker belongs to no entry.
        let Some((entry, frames)) = open.get_mut(&stream) else {
            continue;
        };
        entry.extend_from_slice(fragment);
        frames.push(body);
        if flags & END != 0 {
            let (entry, frames) = open.remove(&stream).unwrap();
            if entry.windows(payload.len()).any(|window| window == payload) {
                holding.extend(frames);
            }
        }
    }
    holding
}
