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
//! reaches the handle's operations through [`WriterHost`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use logkeeper_contract::{
    Appended, BatchSeal, BoxFuture, Checkpoint, Digest32, FenceCertificate, Key32, Lsn, ReadResult,
    Record, Refusal, ResealFailed, SegmentId, SegmentRef, Signer, WriteResult, Writer,
};
use logkeeper_proto::{SegReply, SegRequest};
use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::port::PortError;

/// One request on a member's lane and where its reply goes.
pub(crate) type Job = (SegRequest, oneshot::Sender<Result<SegReply, PortError>>);

/// Signs one batch seal (`SignKind::Batch`) with a segment writer key:
/// the batch `(previous_last, last]`, the chain digest `previous` at
/// `previous_last` and `chain` at `last` (HEADS-v1 H1).
pub fn sign_seal(
    signer: &Signer,
    segment: SegmentId,
    last: Lsn,
    previous_last: Lsn,
    previous: Digest32,
    chain: Digest32,
    commit: Lsn,
) -> BatchSeal {
    BatchSeal::sign_batch(signer, segment, last, previous_last, previous, chain, commit)
}

pub(crate) struct WriterState {
    pub(crate) next: Lsn,
    /// Ciphertext chain digest at `next - 1`.
    pub(crate) chain: Digest32,
    /// HEADS-v1: the last batch's `previous_last` and `previous` (for a
    /// segment with no batch yet, `base - 1` and `chain_base`), which a
    /// beacon at `next - 1` re-signs.
    pub(crate) previous_last: Lsn,
    pub(crate) previous: Digest32,
    pub(crate) commit: Lsn,
    pub(crate) broken: Option<Refusal>,
    pub(crate) beaconed: Lsn,
    pub(crate) last_activity: Instant,
    /// Every untrimmed batch this writer sealed, oldest first.
    pub(crate) ends: Arc<BatchEnds>,
    /// Total AES-256-GCM record encryptions performed under this segment's `K_S`,
    /// including unacknowledged or failed appends (`IDEAL.md` §0.1, `2^30` bound).
    pub(crate) encryptions: u64,
}

pub(crate) const MAX_BATCH_ENDS: usize = 1 << 16;

/// One batch a writer sealed: its span `(previous_last, last]` and the
/// chain digests at both ends. Re-signing it keeps all four (HEADS-v1 H1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BatchEnd {
    pub(crate) last: Lsn,
    pub(crate) previous_last: Lsn,
    pub(crate) previous: Digest32,
    pub(crate) chain: Digest32,
}

impl BatchEnd {
    /// Its seal under `signer` for `segment` with `commit`.
    pub(crate) fn seal(&self, signer: &Signer, segment: SegmentId, commit: Lsn) -> BatchSeal {
        sign_seal(signer, segment, self.last, self.previous_last, self.previous, self.chain, commit)
    }

    /// Whether its batch holds `at`.
    pub(crate) fn holds(&self, at: Lsn) -> bool {
        logkeeper_law::seal_holds(self.previous_last.0, self.last.0, at.0)
    }

    /// HEADS-v1 H1: whether a seal of `other` re-signs this end: same
    /// `last`, and `previous_last`, `previous` and `chain` kept
    /// (`logkeeper_law::reseal_admission`). A keeper holding one refuses the
    /// other `Equivocated` otherwise.
    pub(crate) fn keeps(&self, other: &BatchEnd) -> bool {
        self.last == other.last
            && matches!(
                logkeeper_law::reseal_admission(
                    self.previous_last.0,
                    other.previous_last.0,
                    self.previous == other.previous,
                    self.chain == other.chain,
                ),
                logkeeper_law::ResealAdmission::Admit
            )
    }
}

impl WriterState {
    /// HEADS-v1 H1: the batch end a beacon re-signs at `next - 1`: the last
    /// of `ends` when it ends there, so the re-signature reuses its stored
    /// `previous_last` and `previous`, else (no batch yet) the empty beacon's
    /// `(base - 1, base - 1]` over `chain_base`. `previous_last` and
    /// `previous` mirror the last end; asserted.
    pub(crate) fn beacon_end(&self) -> BatchEnd {
        let tip = BatchEnd {
            last: Lsn(self.next.0 - 1),
            previous_last: self.previous_last,
            previous: self.previous,
            chain: self.chain,
        };
        match self.ends.back() {
            Some(end) if end.last == tip.last => {
                debug_assert!(end.keeps(&tip), "a beacon re-signs the last batch end as stored");
                *end
            }
            _ => tip,
        }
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

/// Every key a writer holds: taken (and so zeroized: `Signer` and `Key32`
/// zeroize on drop) when its handle drops.
pub(crate) struct Secrets {
    pub(crate) signer: Arc<Signer>,
    /// Per-segment data key `K_S` used to seal every payload before `append`.
    pub(crate) data_key: Key32,
    /// Sealed predecessors of the segment, newest first, with the signers of
    /// those this process wrote.
    pub(crate) predecessors: Vec<SealedPredecessor>,
}

/// One segment this process writes: installed by its own winning CAS.
pub(crate) struct WriterCore {
    pub(crate) segment: SegmentRef,
    /// `None` once the handle dropped: nothing may sign or seal any more.
    pub(crate) secrets: Mutex<Option<Secrets>>,
    pub(crate) created_at: Instant,
    pub(crate) state: Mutex<WriterState>,
    pub(crate) lanes: Vec<mpsc::UnboundedSender<Job>>,
    pub(crate) notify: Notify,
    pub(crate) stop: CancellationToken,
    pub(crate) degraded: AtomicBool,
}

impl WriterCore {
    pub(crate) fn mark(&self, error: Refusal) {
        let mut state = self.state.lock();
        if state.broken.is_none() || error == Refusal::Fenced {
            state.broken = Some(error);
        }
    }

    pub(crate) fn send(&self, request: &SegRequest) -> Vec<oneshot::Receiver<Result<SegReply, PortError>>> {
        self.lanes
            .iter()
            .map(|lane| {
                let (tx, rx) = oneshot::channel();
                let _ = lane.send((request.clone(), tx));
                rx
            })
            .collect()
    }

    /// The segment signer, while the handle lives.
    pub(crate) fn signer(&self) -> Option<Arc<Signer>> {
        self.secrets.lock().as_ref().map(|secrets| secrets.signer.clone())
    }

    /// Whether the handle dropped (its keys are gone).
    pub(crate) fn released(&self) -> bool {
        self.secrets.lock().is_none()
    }

    pub(crate) fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::Relaxed)
    }
}

/// What a [`WriterHandle`] asks of the log that installed it.
pub(crate) trait WriterHost: Send + Sync {
    fn append<'a>(
        &'a self,
        core: &'a Arc<WriterCore>,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, WriteResult<Appended>>;
    fn checkpoint(&self, core: &WriterCore, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint>;
    fn committed_seal(&self, core: &WriterCore, through: Lsn) -> ReadResult<BatchSeal>;
    fn committed_seal_holding(&self, core: &WriterCore, at: Lsn) -> ReadResult<BatchSeal>;
    fn needs_reseal(&self, core: &WriterCore) -> bool;
    /// Self-seals `handle`'s segment, consuming it.
    fn reseal(
        &self,
        handle: WriterHandle,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>>;
    /// Forgets the core (the handle dropped).
    fn release(&self, segment: SegmentId);
}

/// The capability to write one segment. Not `Clone`, not `Copy`: the only
/// way to append. Dropping it stops the beacons and lanes and zeroizes the
/// keys; it does not fence the segment.
pub(crate) struct WriterHandle {
    pub(crate) host: Arc<dyn WriterHost>,
    pub(crate) core: Arc<WriterCore>,
}

impl Writer for WriterHandle {
    fn segment(&self) -> &SegmentRef {
        &self.core.segment
    }

    fn append<'a>(&'a self, at: Lsn, records: Vec<Record>) -> BoxFuture<'a, WriteResult<Appended>> {
        self.host.append(&self.core, at, records)
    }

    fn checkpoint(&self, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint> {
        self.host.checkpoint(&self.core, through, root, last_masking)
    }

    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal> {
        self.host.committed_seal(&self.core, through)
    }

    fn committed_seal_holding(&self, at: Lsn) -> ReadResult<BatchSeal> {
        self.host.committed_seal_holding(&self.core, at)
    }

    fn needs_reseal(&self) -> bool {
        self.host.needs_reseal(&self.core)
    }

    fn reseal(
        self: Box<Self>,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>> {
        let host = self.host.clone();
        host.reseal(*self, checkpoint)
    }
}

impl Drop for WriterHandle {
    fn drop(&mut self) {
        self.core.stop.cancel();
        // Taking the secrets drops the last handle-side copy of every key.
        drop(self.core.secrets.lock().take());
        self.host.release(self.core.segment.id);
    }
}
