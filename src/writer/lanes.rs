use std::sync::Arc;
use std::time::Duration;

use logkeeper_contract::{KeeperId, Key32, QUORUM, Refusal, SegmentRef, Signer, chain_base};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use parking_lot::Mutex;
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{KeeperPort, PortError};

use super::{Job, Lifecycle, Pipeline, SealedPredecessor, Secrets, WriterCore, WriterState, WriterTuning};

impl WriterCore {
    pub(crate) fn start(
        segment: SegmentRef,
        signer: Signer,
        data_key: Key32,
        predecessors: Vec<SealedPredecessor>,
        port: Arc<dyn KeeperPort>,
        tuning: WriterTuning,
    ) -> Arc<Self> {
        let stop = CancellationToken::new();
        let lanes = segment.genesis.members.iter().map(|member| {
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(lane(port.clone(), tuning, member.keeper, rx, stop.clone()));
            tx
        }).collect();
        let now = Instant::now();
        let pred_end = segment.genesis.predecessor_end();
        let state = WriterState {
            next: segment.genesis.base,
            chain: chain_base(segment.id),
            commit: pred_end,
            lifecycle: Lifecycle::Live(Secrets { signer: Arc::new(signer), data_key, predecessors }),
            commit_published: pred_end,
            publishing_commit: false,
            ends: Arc::default(),
            pipeline: Pipeline::new(segment.genesis.members.len()),
            encryptions: 0,
        };
        let writer = Arc::new(Self {
            segment,
            created_at: now,
            state: Mutex::new(state),
            lanes,
            staged: Notify::new(),
            // EG5.1: a positive bound; `LogConfig::validate` refuses zero.
            capacity: Arc::new(Semaphore::new(tuning.pipeline_depth.max(1))),
            stop,
            tuning,
        });
        writer
    }
}

async fn lane(
    port: Arc<dyn KeeperPort>,
    config: WriterTuning,
    keeper: KeeperId,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    stop: CancellationToken,
) {
    loop {
        let (request, reply) = tokio::select! {
            _ = stop.cancelled() => return,
            job = jobs.recv() => match job { Some(job) => job, None => return },
        };
        let mut outcome = Err(PortError::Unreachable);
        for attempt in 0..=config.retries {
            outcome =
                match tokio::time::timeout(config.call_timeout, port.call(keeper, request.clone()))
                    .await
                {
                    Ok(reply) => reply,
                    Err(_) => Err(PortError::TimedOut),
                };
            match &outcome {
                Ok(_) => break,
                Err(_) if matches!(request, SegRequest::Beacon { .. }) => break,
                Err(_) if attempt < config.retries => {
                    tokio::time::sleep(Duration::from_millis(5 << attempt)).await;
                }
                Err(_) => {}
            }
        }
        let _ = reply.send(outcome);
    }
}


impl WriterCore {
    /// Start a delivery only when an acknowledged commit still needs
    /// durable publication. Once it reaches a quorum the worker exits.
    pub(super) fn publish_commit(self: &Arc<Self>) {
        let start = {
            let mut state = self.state.lock();
            if state.commit <= state.commit_published || state.publishing_commit {
                return;
            }
            state.publishing_commit = true;
            Arc::clone(self)
        };
        tokio::spawn(async move {
            let _ = start.stop.run_until_cancelled(start.deliver_commits()).await;
        });
    }

    async fn deliver_commits(&self) {
        let mut backoff = Duration::from_millis(5);
        loop {
            let (commit, receivers) = {
                let mut state = self.state.lock();
                if state.commit <= state.commit_published || self.created_at.elapsed() >= self.tuning.segment_lifetime {
                    state.publishing_commit = false;
                    return;
                }
                let signer = match &state.lifecycle {
                    Lifecycle::Live(keys) | Lifecycle::Degraded(keys) => &keys.signer,
                    Lifecycle::Broken(_, _) | Lifecycle::Released => {
                        state.publishing_commit = false;
                        return;
                    }
                };
                let commit = state.commit;
                let end = state.ends.iter().rev().find(|end| end.last == commit)
                    .expect("acknowledged batch end retained");
                let request = SegRequest::Beacon {
                    segment: self.segment.id,
                    seal: end.seal(signer, self.segment.id, commit),
                };
                (commit, self.post(&request))
            };
            let mut stored = 0;
            for reply in futures::future::join_all(receivers).await {
                match reply {
                    Ok(Ok(SegReply::State(held))) if held.commit >= commit => stored += 1,
                    Ok(Ok(SegReply::Refused(SegRefusal::Fenced | SegRefusal::Equivocated { .. }))) => {
                        self.mark(Refusal::Fenced);
                    }
                    Ok(Ok(SegReply::Refused(SegRefusal::Expired | SegRefusal::NotFound))) => {
                        self.mark(Refusal::Expired);
                    }
                    _ => {}
                }
            }
            if stored >= QUORUM {
                let mut state = self.state.lock();
                state.commit_published = state.commit_published.max(commit);
                backoff = Duration::from_millis(5);
            } else {
                tokio::time::sleep(backoff).await;
                backoff = backoff.saturating_mul(2).min(Duration::from_secs(2));
            }
        }
    }
}
