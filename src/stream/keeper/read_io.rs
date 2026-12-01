//! Bounded payload work and reply buffers for ordinary Read and Recover.

use std::{
    collections::VecDeque,
    io,
    sync::{Arc, mpsc},
    thread,
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{
    Done,
    metrics::Metrics,
    state::{ExtentReader, PagePlan},
};
use crate::stream::{codec::MAX_FRAME_BYTES, wire::TransportError};

const SLOTS: usize = 4;
pub(super) const READ_JOBS: usize = 2 * SLOTS;
const BYTES: [usize; 2] = [3 * MAX_FRAME_BYTES, MAX_FRAME_BYTES];
const QUANTA: [usize; 2] = [8 * 1024 * 1024, 4 * 1024 * 1024];

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Recover,
    Read,
}

pub(super) struct Reads {
    slots: [Arc<Semaphore>; 2],
    bytes: [Arc<Semaphore>; 2],
    worker: Option<Worker>,
    #[cfg(feature = "testing")]
    scheduled: Option<Scheduled>,
    #[cfg(test)]
    pub gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| Arc::new(Semaphore::new(SLOTS))),
            bytes: BYTES.map(|bytes| Arc::new(Semaphore::new(bytes))),
            worker: None,
            #[cfg(feature = "testing")]
            scheduled: None,
            #[cfg(test)]
            gate: None,
        }
    }
}

pub(super) struct Credit {
    _slot: OwnedSemaphorePermit,
    _bytes: OwnedSemaphorePermit,
}

pub(super) struct Job {
    pub kind: Kind,
    pub page: PagePlan,
    pub credit: Credit,
    pub done: Done,
}

impl Job {
    fn run(self, metrics: &Metrics) {
        if self.done.is_closed() {
            return;
        }
        let result = self
            .page
            .read(&mut ExtentReader::default())
            .map_err(|error| {
                metrics.corrupt(&error);
                eprintln!("stream keeper payload read failed: {error}");
                TransportError::Unreachable
            });
        let credit = result.is_ok().then_some(self.credit);
        let _ = self.done.send((result, None, credit));
    }
}

impl Reads {
    pub fn start(&mut self, metrics: Arc<Metrics>) -> io::Result<()> {
        self.worker = Some(Worker::start(
            metrics,
            #[cfg(test)]
            self.gate.take(),
        )?);
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub fn start_scheduled(&mut self, metrics: Arc<Metrics>, io: super::wal::ScheduledIo) {
        let (send, mut receive) = tokio::sync::mpsc::channel(READ_JOBS);
        let task = tokio::spawn(async move {
            let mut queue = Queue::default();
            loop {
                if queue.jobs.iter().all(VecDeque::is_empty) {
                    let Some(job) = receive.recv().await else { break };
                    queue.push(job);
                }
                let permission = io.wait("payload.read").await;
                while let Ok(job) = receive.try_recv() {
                    queue.push(job);
                }
                let job = queue.pop().expect("admitted payload job");
                if permission.is_ok() {
                    job.run(&metrics);
                }
            }
        });
        self.scheduled = Some(Scheduled { send, task });
    }

    pub fn slot(&self, kind: Kind) -> Option<OwnedSemaphorePermit> {
        self.slots[kind as usize].clone().try_acquire_owned().ok()
    }

    pub fn charge(&self, kind: Kind, slot: OwnedSemaphorePermit, bytes: usize) -> Option<Credit> {
        let bytes = u32::try_from(bytes).ok()?;
        let permits = self.bytes[kind as usize].clone().try_acquire_many_owned(bytes).ok()?;
        Some(Credit {
            _slot: slot,
            _bytes: permits,
        })
    }

    pub fn outstanding(&self) -> (usize, usize) {
        (
            READ_JOBS - self.slots.iter().map(|lane| lane.available_permits()).sum::<usize>(),
            BYTES.iter().zip(&self.bytes).map(|(limit, lane)| limit - lane.available_permits()).sum(),
        )
    }

    pub fn submit(&self, job: Job, _metrics: &Metrics) {
        if let Some(worker) = &self.worker {
            // Every queued job owns one of READ_JOBS slots. Publication can
            // never wait for the worker or for a consumer to drop a reply.
            match worker.send.try_send(job) {
                Ok(()) | Err(mpsc::TrySendError::Disconnected(_)) => {}
                Err(mpsc::TrySendError::Full(_)) => unreachable!("payload job holds a slot"),
            }
            return;
        }
        #[cfg(feature = "testing")]
        if let Some(worker) = &self.scheduled {
            match worker.send.try_send(job) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    unreachable!("payload job holds a slot")
                }
            }
            return;
        }
        // Direct reducer tests and simulation advance deterministically.
        #[cfg(test)]
        job.run(_metrics);
        #[cfg(not(test))]
        unreachable!("keeper payload worker started before WAL admission");
    }
}

#[cfg(feature = "testing")]
struct Scheduled {
    send: tokio::sync::mpsc::Sender<Job>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(feature = "testing")]
impl Drop for Scheduled {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Worker {
    send: mpsc::SyncSender<Job>,
    thread: Option<thread::JoinHandle<()>>,
}

#[derive(Default)]
struct Queue {
    jobs: [VecDeque<Job>; 2],
    deficit: [usize; 2],
    next: usize,
}

impl Queue {
    fn push(&mut self, job: Job) {
        self.jobs[job.kind as usize].push_back(job);
    }

    fn pop(&mut self) -> Option<Job> {
        while self.jobs.iter().any(|lane| !lane.is_empty()) {
            let lane = self.next;
            if let Some(front) = self.jobs[lane].front() {
                let cost = front.page.charge();
                if self.deficit[lane] < cost {
                    self.deficit[lane] += QUANTA[lane];
                }
                if self.deficit[lane] >= cost {
                    self.deficit[lane] -= cost;
                    let job = self.jobs[lane].pop_front();
                    if self.jobs[lane].front().is_none_or(|next| next.page.charge() > self.deficit[lane]) {
                        if self.jobs[lane].is_empty() {
                            self.deficit[lane] = 0;
                        }
                        self.next = (lane + 1) % self.jobs.len();
                    }
                    return job;
                }
            } else {
                self.deficit[lane] = 0;
            }
            self.next = (lane + 1) % self.jobs.len();
        }
        None
    }
}

impl Worker {
    fn start(
        metrics: Arc<Metrics>,
        #[cfg(test)] mut gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    ) -> io::Result<Self> {
        let (send, receive) = mpsc::sync_channel::<Job>(READ_JOBS);
        let thread = thread::Builder::new()
            .name("stream-keeper-read".into())
            .spawn(move || {
                let mut queue = Queue::default();
                loop {
                    if queue.jobs.iter().all(VecDeque::is_empty) {
                        let Ok(job) = receive.recv() else { break };
                        queue.push(job);
                    }
                    while let Ok(job) = receive.try_recv() {
                        queue.push(job);
                    }
                    let job = queue.pop().expect("an admitted payload job");
                    #[cfg(test)]
                    if let Some((entered, release)) = gate.take() {
                        let _ = entered.send(());
                        let _ = release.recv();
                    }
                    job.run(&metrics);
                }
            })?;
        Ok(Self {
            send,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let (closed, _) = mpsc::sync_channel(0);
        drop(std::mem::replace(&mut self.send, closed));
        let _ = self.thread.take().expect("payload thread").join();
    }
}
