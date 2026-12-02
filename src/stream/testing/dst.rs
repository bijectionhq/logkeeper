//! One controllable effect queue for embedded keepers and their callers.
use std::{future::Future, io, sync::Arc};

use serde::{Deserialize, Serialize};
use tokio::{
    runtime::Builder,
    sync::{Notify, mpsc, oneshot},
    time::Instant,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    Host,
    Rtdb,
    Logkeeper,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Effect {
    pub owner: Owner,
    pub endpoint: String,
    pub operation: String,
}

impl Effect {
    pub fn new(owner: Owner, endpoint: impl Into<String>, operation: impl Into<String>) -> Self {
        Self {
            owner,
            endpoint: endpoint.into(),
            operation: operation.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Complete,
    Lose,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Decision {
    pub tick: u64,
    pub ready: Vec<Effect>,
    pub chosen: usize,
    pub outcome: Outcome,
}

struct Waiting {
    effect: Effect,
    release: oneshot::Sender<Outcome>,
}

#[derive(Clone)]
pub struct Io(mpsc::UnboundedSender<Waiting>);

impl Io {
    /// A cancelled operation leaves the queue without a completion.
    pub async fn wait(&self, effect: Effect) -> io::Result<Outcome> {
        let (release, outcome) = oneshot::channel();
        self.0
            .send(Waiting { effect, release })
            .map_err(|_| stopped())?;
        outcome.await.map_err(|_| stopped())
    }

    pub async fn complete(&self, effect: Effect) -> io::Result<()> {
        match self.wait(effect).await? {
            Outcome::Complete => Ok(()),
            Outcome::Lose => Err(io::Error::other(Lost)),
        }
    }

    /// Wait at a storage boundary and return a scheduled I/O error on loss.
    ///
    /// A failed sync does not alter the live file. The crash test selects
    /// the durable bytes separately when it reconstructs the disk image.
    pub async fn complete_storage(&self, effect: Effect) -> io::Result<()> {
        match self.wait(effect).await? {
            Outcome::Complete => Ok(()),
            #[cfg(any(target_os = "linux", target_vendor = "apple"))]
            Outcome::Lose => Err(io::Error::from_raw_os_error(libc::EIO)),
            #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
            Outcome::Lose => Err(io::Error::other("simulated storage I/O failure")),
        }
    }
}

pub struct Scheduler {
    inbox: mpsc::UnboundedReceiver<Waiting>,
    waiting: Vec<Waiting>,
    random: u64,
    origin: Instant,
    trace: Vec<Decision>,
    quiescence: Quiescence,
}

/// Signals when the runtime has polled all runnable tasks. The scheduler uses
/// this boundary to collect ready effects without advancing virtual time.
#[derive(Clone, Default)]
pub struct Quiescence(Arc<Notify>);

impl Quiescence {
    /// Call before building the paused, current-thread Tokio runtime.
    pub fn install(&self, builder: &mut Builder) {
        let parked = self.0.clone();
        builder.on_thread_park(move || parked.notify_waiters());
    }
}

impl Scheduler {
    /// Construct inside the single-thread, paused runtime that owns the workload.
    pub fn new(seed: u64, quiescence: Quiescence) -> (Self, Io) {
        let (send, inbox) = mpsc::unbounded_channel();
        (
            Self {
                inbox,
                waiting: Vec::new(),
                random: seed,
                origin: Instant::now(),
                trace: Vec::new(),
                quiescence,
            },
            Io(send),
        )
    }

    /// Run under the chosen seed. On replay, verify the entire ready set and
    /// virtual tick before releasing each recorded effect.
    pub async fn drive<T>(
        &mut self,
        work: impl Future<Output = T>,
        replay: Option<&[Decision]>,
        mut inject: impl FnMut(&Effect) -> Outcome,
    ) -> io::Result<T> {
        self.drive_with(
            work,
            replay,
            |ready, chosen| (chosen, inject(&ready[chosen])),
            |_, _| (),
        )
        .await
    }

    /// Explore a legal choice from the ready set. The observer sees the actual
    /// decision in both recording and replay, including injected losses.
    pub async fn drive_with<T>(
        &mut self,
        work: impl Future<Output = T>,
        replay: Option<&[Decision]>,
        mut choose: impl FnMut(&[Effect], usize) -> (usize, Outcome),
        mut observed: impl FnMut(&Effect, Outcome),
    ) -> io::Result<T> {
        let mut work = std::pin::pin!(work);
        loop {
            if self.waiting.is_empty() {
                tokio::select! {
                    biased;
                    result = &mut work => return self.finish(result, replay),
                    waiting = self.inbox.recv() => self.waiting.push(waiting.ok_or_else(stopped)?),
                }
            }
            // Let the runtime finish polling work made runnable by the last completion.
            tokio::select! {
                biased;
                result = &mut work => return self.finish(result, replay),
                () = self.quiescence.0.notified() => {},
            }
            while let Ok(waiting) = self.inbox.try_recv() {
                self.waiting.push(waiting);
            }
            self.waiting.retain(|waiting| !waiting.release.is_closed());
            if self.waiting.is_empty() {
                continue;
            }
            self.waiting
                .sort_by(|left, right| left.effect.cmp(&right.effect));
            let ready: Vec<_> = self
                .waiting
                .iter()
                .map(|waiting| waiting.effect.clone())
                .collect();
            let tick =
                u64::try_from(self.origin.elapsed().as_millis()).map_err(io::Error::other)?;
            let (chosen, outcome) = match replay {
                Some(replay) => {
                    let expected = replay.get(self.trace.len()).ok_or_else(|| {
                        divergence(
                            self.trace.len(),
                            format_args!("recording ended before tick {tick} with {ready:?} ready"),
                        )
                    })?;
                    if expected.tick != tick {
                        return Err(divergence(
                            self.trace.len(),
                            format_args!("expected tick {}, reached tick {tick}", expected.tick),
                        ));
                    }
                    if expected.ready != ready {
                        return Err(divergence(
                            self.trace.len(),
                            format_args!("expected {:?} ready, got {ready:?}", expected.ready),
                        ));
                    }
                    if expected.chosen >= ready.len() {
                        return Err(divergence(
                            self.trace.len(),
                            format_args!(
                                "recorded choice {} is outside the ready set of {} effects",
                                expected.chosen,
                                ready.len()
                            ),
                        ));
                    }
                    (expected.chosen, expected.outcome)
                }
                None => {
                    let default = (draw(&mut self.random) % ready.len() as u64) as usize;
                    let (chosen, outcome) = choose(&ready, default);
                    if chosen >= ready.len() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "schedule choice outside ready set",
                        ));
                    }
                    (chosen, outcome)
                }
            };
            let waiting = self.waiting.remove(chosen);
            observed(&waiting.effect, outcome);
            self.trace.push(Decision {
                tick,
                ready,
                chosen,
                outcome,
            });
            let _ = waiting.release.send(outcome);
        }
    }

    pub fn trace(&self) -> &[Decision] {
        &self.trace
    }

    fn finish<T>(&self, result: T, replay: Option<&[Decision]>) -> io::Result<T> {
        if let Some(expected) = replay.filter(|expected| self.trace.len() != expected.len()) {
            return Err(divergence(
                self.trace.len(),
                format_args!(
                    "work ended before the {} recorded effects were exhausted",
                    expected.len()
                ),
            ));
        }
        Ok(result)
    }
}

fn draw(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut bits = *state;
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    bits ^ (bits >> 31)
}

#[derive(Debug)]
struct Lost;

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("scheduled I/O loss")
    }
}

impl std::error::Error for Lost {}

pub(in crate::stream) fn is_loss(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| cause.is::<Lost>())
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "effect scheduler stopped")
}

fn divergence(step: usize, reason: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("effect replay diverged at {step}: {reason}"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn concurrent(io: Io) -> [Outcome; 3] {
        let request = |owner| io.wait(Effect::new(owner, "fixture", "write"));
        let (host, rtdb, keeper) = tokio::join!(
            request(Owner::Host),
            request(Owner::Rtdb),
            request(Owner::Logkeeper)
        );
        [host.unwrap(), rtdb.unwrap(), keeper.unwrap()]
    }

    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    #[test]
    fn storage_loss_injects_eio_on_replay() {
        let quiescence = Quiescence::default();
        let mut runtime = Builder::new_current_thread();
        quiescence.install(&mut runtime);
        runtime
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let effect = Effect::new(Owner::Logkeeper, "keeper", "wal.sync");
                let (mut scheduler, io) = Scheduler::new(1, quiescence.clone());
                let result = scheduler
                    .drive(io.complete_storage(effect.clone()), None, |_| Outcome::Lose)
                    .await
                    .unwrap();
                assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
                let (mut replay, io) = Scheduler::new(1, quiescence);
                let result = replay
                    .drive(io.complete_storage(effect), Some(scheduler.trace()), |_| {
                        unreachable!("the replay outcome comes from the recording")
                    })
                    .await
                    .unwrap();
                assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
                assert_eq!(replay.trace(), scheduler.trace());
            });
    }

    #[test]
    fn replays_all_owners_and_detects_a_missing_ready_effect() {
        let run = |replay: Option<&[Decision]>| {
            let quiescence = Quiescence::default();
            let mut runtime = Builder::new_current_thread();
            quiescence.install(&mut runtime);
            runtime
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
                .block_on(async {
                    let (mut scheduler, io) = Scheduler::new(9, quiescence);
                    let result = scheduler
                        .drive(concurrent(io), replay, |effect| {
                            if effect.owner == Owner::Rtdb {
                                Outcome::Lose
                            } else {
                                Outcome::Complete
                            }
                        })
                        .await;
                    (result, scheduler.trace().to_vec())
                })
        };
        let (outcome, trace) = run(None);
        assert_eq!(
            outcome.unwrap(),
            [Outcome::Complete, Outcome::Lose, Outcome::Complete]
        );
        assert_eq!(trace[0].ready.len(), 3);
        assert!(trace.iter().all(|decision| decision.tick == 0));
        let (outcome, replayed) = run(Some(&trace));
        assert_eq!(
            outcome.unwrap(),
            [Outcome::Complete, Outcome::Lose, Outcome::Complete]
        );
        assert_eq!(replayed, trace);
        let mut missing = trace.clone();
        missing[0].ready.pop();
        let mut wrong_tick = trace.clone();
        wrong_tick[0].tick += 1;
        let mut wrong_index = trace.clone();
        wrong_index[0].chosen = wrong_index[0].ready.len();
        let short = trace[..2].to_vec();
        let mut long = trace.clone();
        long.push(trace[2].clone());
        for (tape, message) in [
            (missing, "diverged at 0"),
            (wrong_tick, "expected tick"),
            (wrong_index, "outside the ready set"),
            (short, "recording ended"),
            (long, "work ended before"),
        ] {
            assert!(
                run(Some(&tape))
                    .0
                    .unwrap_err()
                    .to_string()
                    .contains(message)
            );
        }
    }

    #[test]
    #[cfg(tokio_unstable)]
    fn signed_keepers_cold_open_the_same_replay_after_a_wal_publication_loss() {
        use std::cell::Cell;

        use bytes::Bytes;
        use journal_contract::{Epoch, Journal, Lsn};
        use journal_history::History as _;

        use crate::stream::testing::{Cluster, Options};

        const WRITER: &str = "urn:logkeeper:client:scheduled-writer";
        const SUCCESSOR: &str = "urn:logkeeper:client:scheduled-successor";
        let run = |replay: Option<&[Decision]>| {
            let quiescence = Quiescence::default();
            let mut runtime = Builder::new_current_thread();
            quiescence.install(&mut runtime);
            runtime
                .enable_time()
                .start_paused(true)
                .rng_seed(tokio::runtime::RngSeed::from_bytes(b"keeper effect replay"))
                .build()
                .unwrap()
                .block_on(async {
                    let (mut scheduler, io) = Scheduler::new(22, quiescence);
                    let armed = Cell::new(None);
                    let fired = Cell::new(false);
                    let workload = async {
                        let mut cluster =
                            Cluster::scheduled(Options::new([WRITER, SUCCESSOR]).seed(22), io)
                                .await
                                .unwrap();
                        let writer = cluster.journal(WRITER).unwrap();
                        let successor = cluster.journal(SUCCESSOR).unwrap();
                        let stream = writer.create(cluster.genesis(17)).await.unwrap();
                        writer.seal(stream, Epoch(1)).await.unwrap();
                        let first = Bytes::from_static(b"before publication loss");
                        writer
                            .append(stream, Epoch(1), Lsn(1), vec![first.clone()])
                            .await
                            .unwrap();
                        let original = writer.inclusion(stream, Lsn(1), Lsn(1)).await.unwrap();
                        let outsider = cluster.keepers()[0];
                        armed.set(Some(outsider.0));
                        let second = Bytes::from_static(b"during publication loss");
                        writer
                            .append(stream, Epoch(1), Lsn(2), vec![second.clone()])
                            .await
                            .unwrap();
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        cluster.shutdown().await.unwrap();
                        for keeper in cluster
                            .keepers()
                            .into_iter()
                            .filter(|&keeper| keeper != outsider)
                        {
                            cluster.restart(keeper).await.unwrap();
                        }
                        assert_eq!(successor.seal(stream, Epoch(2)).await.unwrap(), Lsn(2));
                        let page = successor
                            .read(stream, Lsn(1), 2, Duration::ZERO)
                            .await
                            .unwrap();
                        assert_eq!(page.records, [(Lsn(1), first), (Lsn(2), second)]);
                        let reopened = successor.inclusion(stream, Lsn(1), Lsn(1)).await.unwrap();
                        assert!(original.cut.same_prefix(&reopened.cut));
                        assert_eq!(
                            original.verify(cluster.anchor()).unwrap(),
                            reopened.verify(cluster.anchor()).unwrap()
                        );
                        successor
                            .append(stream, Epoch(2), Lsn(3), vec![Bytes::from_static(b"probe")])
                            .await
                            .unwrap();
                        cluster.shutdown().await.unwrap();
                    };
                    let result = scheduler
                        .drive(
                            tokio::time::timeout(Duration::from_secs(90), workload),
                            replay,
                            |effect| {
                                if !fired.get()
                                    && armed
                                        .get()
                                        .is_some_and(|id| effect.endpoint == format!("{id:032x}"))
                                    && effect.owner == Owner::Logkeeper
                                    && effect.operation == "wal.publish_end"
                                {
                                    fired.set(true);
                                    Outcome::Lose
                                } else {
                                    Outcome::Complete
                                }
                            },
                        )
                        .await;
                    result.unwrap().unwrap();
                    scheduler.trace().to_vec()
                })
        };
        let trace = run(None);
        assert_eq!(
            trace
                .iter()
                .filter(|step| step.outcome == Outcome::Lose)
                .count(),
            1
        );
        assert!(
            trace
                .iter()
                .any(|step| step.ready[step.chosen].operation == "checkpoint.write")
        );
        assert_eq!(run(Some(&trace)), trace);
    }
}
