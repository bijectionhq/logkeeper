use std::sync::Arc;
use std::time::Duration;

use logkeeper_contract::{KeeperId, Key32, Refusal, SegmentRef, Signer, chain_base};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use parking_lot::Mutex;
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::port::{KeeperPort, PortError};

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
            beaconed: pred_end,
            last_activity: now,
            ends: Arc::default(),
            pipeline: Pipeline::new(segment.genesis.members.len()),
            encryptions: 0,
        };
        let writer = Arc::new(Self {
            segment,
            created_at: now,
            state: Mutex::new(state),
            lanes,
            notify: Notify::new(),
            staged: Notify::new(),
            // EG5.1: a positive bound; `LogConfig::validate` refuses zero.
            capacity: Arc::new(Semaphore::new(tuning.pipeline_depth.max(1))),
            stop,
            tuning,
        });
        tokio::spawn(beacons(writer.clone()));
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

async fn beacons(writer: Arc<WriterCore>) {
    let config = writer.tuning;
    loop {
        let idle_at = writer.state.lock().last_activity + config.beacon_interval;
        let notified = tokio::select! {
            _ = writer.stop.cancelled() => return,
            _ = writer.notify.notified() => true,
            _ = tokio::time::sleep_until(idle_at) => false,
        };
        if notified {
            tokio::time::sleep(config.beacon_delay).await;
        }
        let receivers = {
            let mut state = writer.state.lock();
            let signer = match &state.lifecycle {
                Lifecycle::Live(keys) | Lifecycle::Degraded(keys) => keys.signer.clone(),
                Lifecycle::Broken(_, _) | Lifecycle::Released => return,
            };
            let now = Instant::now();
            if writer.created_at.elapsed() >= config.segment_lifetime {
                state.lifecycle.break_with(Refusal::Expired);
                return;
            }
            let due = state.commit > state.beaconed
                || now >= state.last_activity + config.beacon_interval;
            if !due {
                continue;
            }
            state.beaconed = state.commit;
            state.last_activity = now;
            let request = SegRequest::Beacon {
                segment: writer.segment.id,
                // HEADS-v1 H1: the last batch end re-signed from `ends`, its
                // span and `previous` kept (the empty beacon before any
                // batch): a keeper refuses any other `previous` at that end.
                seal: state.beacon_end(&writer.segment).seal(&signer, writer.segment.id, state.commit),
            };
            writer.post(&request)
        };
        for receiver in receivers {
            let watch = Arc::downgrade(&writer);
            tokio::spawn(async move {
                let error = match receiver.await {
                    Ok(Ok(SegReply::Refused(SegRefusal::Fenced))) => Refusal::Fenced,
                    Ok(Ok(SegReply::Refused(SegRefusal::Expired | SegRefusal::NotFound))) => {
                        Refusal::Expired
                    }
                    // HEADS-v1, "Equivocation reaches the writer": another
                    // holder of the writer key signed a disagreeing seal.
                    // The capability is compromised: its next append
                    // refuses `Fenced` before sending, and it reseals.
                    Ok(Ok(SegReply::Refused(SegRefusal::Equivocated { .. }))) => Refusal::Fenced,
                    _ => return,
                };
                if let Some(writer) = watch.upgrade() {
                    writer.mark(error);
                }
            });
        }
    }
}
