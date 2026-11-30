//! Bounded payload work and reply buffers for ordinary Read and Recover.

use std::{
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

pub(super) const READ_JOBS: usize = 8;
const READ_BYTES: usize = 4 * MAX_FRAME_BYTES;

pub(super) struct Reads {
    slots: Arc<Semaphore>,
    bytes: Arc<Semaphore>,
    worker: Option<Worker>,
    #[cfg(test)]
    pub gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(READ_JOBS)),
            bytes: Arc::new(Semaphore::new(READ_BYTES)),
            worker: None,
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

    pub fn slot(&self) -> Option<OwnedSemaphorePermit> {
        self.slots.clone().try_acquire_owned().ok()
    }

    pub fn charge(&self, slot: OwnedSemaphorePermit, bytes: usize) -> Option<Credit> {
        let bytes = u32::try_from(bytes).ok()?;
        let permits = self.bytes.clone().try_acquire_many_owned(bytes).ok()?;
        Some(Credit {
            _slot: slot,
            _bytes: permits,
        })
    }

    pub fn outstanding(&self) -> (usize, usize) {
        (
            READ_JOBS - self.slots.available_permits(),
            READ_BYTES - self.bytes.available_permits(),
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
        // Direct reducer tests and simulation advance deterministically.
        #[cfg(test)]
        job.run(_metrics);
        #[cfg(not(test))]
        unreachable!("keeper payload worker started before WAL admission");
    }
}

struct Worker {
    send: mpsc::SyncSender<Job>,
    thread: Option<thread::JoinHandle<()>>,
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
                while let Ok(job) = receive.recv() {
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
