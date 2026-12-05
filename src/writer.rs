//! The writer capability (API-v1 §2.3, condition 3): [`WriterCore`], the
//! state of one segment this process writes, its [`Secrets`], and
//! [`WriterHandle`], the only way to append, which `Log::seal(Next::Hot)` and
//! `Writer::reseal` return as `Box<dyn Writer>`.
//!
//! Dropping the handle stops the core's beacons and lanes and takes its
//! secrets (the segment signer, `K_S`, and the signers of its own sealed
//! predecessors), which zeroize on drop. The core may outlive the handle
//! only until those tasks exit, and by then it holds no key.
//!
//! This module names nothing of `crate::log` (CRATE-GRAPH R8b): the log
//! supplies register, witness and keeper access through [`SegmentIo`].

mod append;
mod checkpoint;
mod lanes;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use logkeeper_contract::{
    Appended, BatchSeal, EMPTY_PLAIN_ROOT, BoxFuture, Checkpoint, Digest32, FenceCertificate, IdentityVerifier, KeeperId, Key32, Lsn, ReadResult,
    Record, Refusal, ResealFailed, SegmentId, SegmentRef, Signer, WriteError, WriteResult, Writer, roll_due,
};
use logkeeper_proto::{SegReply, SegRequest};
use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::port::PortError;

/// One request on a member's lane and where its reply goes.
type Job = (SegRequest, oneshot::Sender<Result<SegReply, PortError>>);

/// Signs one batch seal (`SignKind::Batch`) with a segment writer key:
/// the batch `(previous_last, last]`, the chain digest `previous` at
/// `previous_last` and `chain` at `last` (HEADS-v1 H1).
#[allow(clippy::too_many_arguments)]
pub fn sign_seal(
    signer: &Signer,
    segment: SegmentId,
    last: Lsn,
    previous_last: Lsn,
    previous: Digest32,
    chain: Digest32,
    plain_root: Digest32,
    commit: Lsn,
) -> BatchSeal {
    BatchSeal::sign_batch(signer, segment, last, previous_last, previous, chain, plain_root, commit)
}

struct WriterState {
    next: Lsn,
    /// Ciphertext chain digest at `next - 1`.
    chain: Digest32,
    commit: Lsn,
    lifecycle: Lifecycle,
    beaconed: Lsn,
    last_activity: Instant,
    /// Every untrimmed batch this writer sealed, oldest first.
    ends: Arc<BatchEnds>,
    /// Total AES-256-GCM record encryptions performed under this segment's `K_S`,
    /// including unacknowledged or failed appends (`IDEAL.md` §0.1, `2^30` bound).
    encryptions: u64,
}

const MAX_BATCH_ENDS: usize = 1 << 16;

/// One batch a writer sealed: its span `(previous_last, last]` and the
/// chain digests at both ends and the plaintext root. Re-signing it keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BatchEnd {
    last: Lsn,
    previous_last: Lsn,
    previous: Digest32,
    chain: Digest32,
    plain_root: Digest32,
}

impl BatchEnd {
    /// Its seal under `signer` for `segment` with `commit`.
    fn seal(&self, signer: &Signer, segment: SegmentId, commit: Lsn) -> BatchSeal {
        sign_seal(signer, segment, self.last, self.previous_last, self.previous, self.chain, self.plain_root, commit)
    }

    /// Whether its batch holds `at`.
    fn holds(&self, at: Lsn) -> bool {
        logkeeper_law::seal_holds(self.previous_last.0, self.last.0, at.0)
    }
}

impl WriterState {
    /// A beacon re-signs the stored batch end, or signs the empty batch.
    fn beacon_end(&self) -> BatchEnd {
        let last = Lsn(self.next.0 - 1);
        self.ends.back().copied().unwrap_or(BatchEnd {
            last,
            previous_last: last,
            previous: self.chain,
            chain: self.chain,
            plain_root: EMPTY_PLAIN_ROOT,
        })
    }
}

/// A writer's untrimmed batch ends, oldest first.
pub(crate) type BatchEnds = VecDeque<BatchEnd>;

/// Most sealed predecessors a writer remembers for `Writer::checkpoint` (the
/// predecessor walk limit, as in `recorded_end`).
pub(crate) const MAX_PREDECESSORS: usize = 64;

/// A sealed predecessor in a writer's own chain, remembered at install so
/// `Writer::checkpoint` can cover a cut taken in it (RTDB resumes a pending
/// cut across a self-seal or roll).
#[derive(Clone)]
pub(crate) struct SealedPredecessor {
    pub(crate) segment: SegmentRef,
    /// Its recorded end `E` and the chain at `E`, from the successor's link.
    pub(crate) end: Lsn,
    pub(crate) chain: Digest32,
    /// The link's quorum fence certificate, which proves `(end, chain)`.
    pub(crate) fence: FenceCertificate,
    /// The predecessor's own writer key and batch ends, kept only when this
    /// process wrote it (a self-seal), so a batch end below `E` can be
    /// covered by a `Committed` seal of that writer.
    pub(crate) own: Option<(Arc<Signer>, Arc<BatchEnds>)>,
}

/// Every key a writer holds while its handle lives.
struct Secrets {
    signer: Arc<Signer>,
    data_key: Key32,
    predecessors: Vec<SealedPredecessor>,
}

enum Lifecycle {
    Live(Secrets),
    Degraded(Secrets),
    Broken(Refusal, Secrets),
    Released,
}

impl Lifecycle {
    fn secrets(&self) -> Option<&Secrets> {
        match self {
            Self::Live(secrets) | Self::Degraded(secrets) | Self::Broken(_, secrets) => Some(secrets),
            Self::Released => None,
        }
    }

    fn break_with(&mut self, refusal: Refusal) {
        let state = std::mem::replace(self, Self::Released);
        *self = match state {
            Self::Live(keys) | Self::Degraded(keys) => Self::Broken(refusal, keys),
            Self::Broken(_, keys) if refusal == Refusal::Fenced => Self::Broken(refusal, keys),
            state => state,
        };
    }

    fn degrade(&mut self) {
        let state = std::mem::replace(self, Self::Released);
        *self = match state {
            Self::Live(keys) => Self::Degraded(keys),
            state => state,
        };
    }
}

#[derive(Clone, Copy)]
pub(crate) struct WriterTuning {
    pub(crate) call_timeout: Duration,
    pub(crate) retries: u32,
    pub(crate) beacon_interval: Duration,
    pub(crate) beacon_delay: Duration,
    pub(crate) segment_lifetime: Duration,
    pub(crate) max_segment_records: u64,
}

/// One segment this process writes after its winning CAS.
pub(crate) struct WriterCore {
    segment: SegmentRef,
    created_at: Instant,
    state: Mutex<WriterState>,
    lanes: Vec<mpsc::UnboundedSender<Job>>,
    notify: Notify,
    stop: CancellationToken,
    tuning: WriterTuning,
}

impl WriterCore {
    pub(crate) fn mark(&self, error: Refusal) {
        self.state.lock().lifecycle.break_with(error);
    }

    pub(crate) fn halt(&self) {
        self.stop.cancel();
    }

    fn send(&self, request: &SegRequest) -> Vec<oneshot::Receiver<Result<SegReply, PortError>>> {
        self.lanes
            .iter()
            .map(|lane| {
                let (tx, rx) = oneshot::channel();
                let _ = lane.send((request.clone(), tx));
                rx
            })
            .collect()
    }

    #[cfg(feature = "testing")]
    pub(crate) fn signer(&self) -> Option<Arc<Signer>> {
        Some(self.state.lock().lifecycle.secrets()?.signer.clone())
    }

    pub(crate) fn released(&self) -> bool {
        matches!(self.state.lock().lifecycle, Lifecycle::Released)
    }

    pub(crate) fn trim_ends(&self, through: Lsn) {
        let mut state = self.state.lock();
        let ends = Arc::make_mut(&mut state.ends);
        while ends.get(1).is_some_and(|end| end.last <= through) {
            ends.pop_front();
        }
    }

    pub(crate) fn predecessor_material(
        &self,
    ) -> Option<(Arc<Signer>, Arc<BatchEnds>, Vec<SealedPredecessor>)> {
        let state = self.state.lock();
        let secrets = state.lifecycle.secrets()?;
        Some((secrets.signer.clone(), state.ends.clone(), secrets.predecessors.clone()))
    }

    fn needs_reseal(&self) -> bool {
        let state = self.state.lock();
        !matches!(state.lifecycle, Lifecycle::Live(_)) || roll_due(
            self.created_at.elapsed(),
            state.encryptions,
            self.tuning.segment_lifetime,
            self.tuning.max_segment_records,
        )
    }
}

/// A reseal refusal before any fence may return the original capability.
pub(crate) enum ResealRefusal {
    Retain(WriteError),
    Consume(WriteError),
}

/// Effects a writer needs from the node that installed it.
pub(crate) trait SegmentIo: Send + Sync {
    fn check_writer_epoch<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<()>>;
    fn recorded_end<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<Lsn>>>;
    fn note_acks(&self, acks: &[(KeeperId, i64)], sent_at: Instant);
    fn verifier(&self) -> &dyn IdentityVerifier;
    fn reseal<'a>(
        &'a self,
        segment: &'a SegmentRef,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'a, Result<Box<dyn Writer>, ResealRefusal>>;
    fn release(&self, segment: SegmentId);
}

/// The unique writer handle. Dropping it stops its tasks and releases its keys.
pub(crate) struct WriterHandle {
    io: Arc<dyn SegmentIo>,
    core: Arc<WriterCore>,
}

impl WriterHandle {
    pub(crate) fn new(core: Arc<WriterCore>, io: Arc<dyn SegmentIo>) -> Self {
        Self { core, io }
    }
}

impl Writer for WriterHandle {
    fn segment(&self) -> &SegmentRef {
        &self.core.segment
    }

    fn append<'a>(&'a self, at: Lsn, records: Vec<Record>) -> BoxFuture<'a, WriteResult<Appended>> {
        Box::pin(self.core.append(self.io.as_ref(), at, records))
    }

    fn checkpoint(&self, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint> {
        self.core.checkpoint(through, root, last_masking, self.io.verifier())
    }

    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal> {
        self.core.committed_seal(through)
    }

    fn committed_seal_holding(&self, at: Lsn) -> ReadResult<BatchSeal> {
        self.core.committed_seal_holding(at)
    }

    fn needs_reseal(&self) -> bool {
        self.core.needs_reseal()
    }

    fn reseal(
        self: Box<Self>,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>> {
        Box::pin(async move {
            match self.io.reseal(&self.core.segment, checkpoint).await {
                Ok(writer) => Ok(writer),
                Err(ResealRefusal::Retain(error)) => Err(ResealFailed { error, writer: Some(self) }),
                Err(ResealRefusal::Consume(error)) => Err(ResealFailed { error, writer: None }),
            }
        })
    }
}

impl Drop for WriterHandle {
    fn drop(&mut self) {
        self.core.halt();
        self.core.state.lock().lifecycle = Lifecycle::Released;
        self.io.release(self.core.segment.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_preserves_fence_and_cannot_reacquire_released_keys() {
        let mut lifecycle = Lifecycle::Live(Secrets {
            signer: Arc::new(Signer::from_seed(&[3; 32])),
            data_key: Key32::new([7; 32]),
            predecessors: Vec::new(),
        });
        lifecycle.degrade();
        assert!(matches!(lifecycle, Lifecycle::Degraded(_)));
        lifecycle.break_with(Refusal::Expired);
        lifecycle.break_with(Refusal::Fenced);
        lifecycle.degrade();
        lifecycle.break_with(Refusal::Expired);
        assert!(matches!(lifecycle, Lifecycle::Broken(Refusal::Fenced, _)));
        assert!(lifecycle.secrets().is_some());

        lifecycle = Lifecycle::Released;
        lifecycle.break_with(Refusal::Fenced);
        lifecycle.degrade();
        assert!(matches!(lifecycle, Lifecycle::Released));
        assert!(lifecycle.secrets().is_none());
    }
}
