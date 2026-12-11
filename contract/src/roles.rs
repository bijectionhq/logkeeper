//! The role traits (API-v1 §2.2, conditions 3 and 4): [`Heads`] (authority
//! acts on the head register), [`HeadReads`], [`SegmentReads`], [`Writer`] (the capability to
//! write one segment), [`Maintenance`] (keeper-side hygiene and fencing) and
//! [`Clock`] (keeper-witnessed time); what a seal installed ([`Sealed`]) and a
//! failed reseal ([`ResealFailed`]); and the helpers generic over a log,
//! [`feed_via`] and [`admit_drop`].
//!
//! Every trait is object-safe: a consumer holds `Arc<dyn HeadReads>` or
//! `Box<dyn Writer>` over either implementation (`logkeeper::Log`,
//! `logkeeper_testkit::MemoryLog`).

use crate::{ColdImage, Cut};
use std::fmt;
use std::time::Duration;

use bytes::Bytes;
use logkeeper_law as law;

use crate::advances::{AdvanceStream, FeedKeyRange, HeldAdvance, OwnerCursor, OwnerPage};
use crate::api::{
    BoxFuture, Feed, Fresh, Page, Pending, Query, RecoveryBound, Witnessed,
};
use crate::basis::{DurablePoint, Predecessor, RootBasis, RootFetch};
use crate::checkpoint::{Checkpoint, CheckpointEvidence};
use crate::error::{ReadResult, Refusal, WriteError, WriteResult};
use crate::genesis::SegmentRef;
use crate::head::{
    Birth, EndCause, Head, HeadVersion, Next, RetireUnborn, RetireUnbornOutcome, Versioned,
};
use crate::identity::{DbRef, IdentityVerifier, KeeperId, Member, Scope};
use crate::plain::PlainBatch;
use crate::segment::{BatchSeal, Digest32, FenceCertificate, Lsn, Record, SegmentId};

// ---- What a seal installed --------------------------------------------------

/// What a seal installed.
#[allow(clippy::large_enum_variant)]
pub enum Sealed {
    /// `Next::Hot`: the head, and the only capability to write its segment.
    Hot {
        head: Versioned<Head>,
        writer: Box<dyn Writer>,
    },
    /// Every other `Next`.
    Settled(Versioned<Head>),
}

impl Sealed {
    /// The head the seal installed.
    pub fn head(&self) -> &Versioned<Head> {
        match self {
            Sealed::Hot { head, .. } | Sealed::Settled(head) => head,
        }
    }

    /// The head, dropping a writer (which zeroizes its keys).
    pub fn into_head(self) -> Versioned<Head> {
        match self {
            Sealed::Hot { head, .. } | Sealed::Settled(head) => head,
        }
    }

    /// The head and the writer, if the seal installed one.
    pub fn into_parts(self) -> (Versioned<Head>, Option<Box<dyn Writer>>) {
        match self {
            Sealed::Hot { head, writer } => (head, Some(writer)),
            Sealed::Settled(head) => (head, None),
        }
    }
}

impl fmt::Debug for Sealed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Sealed::Hot { head, writer } => formatter
                .debug_struct("Hot")
                .field("head", head)
                .field("writer", writer)
                .finish(),
            Sealed::Settled(head) => formatter.debug_tuple("Settled").field(head).finish(),
        }
    }
}

/// Two seal results are equal when they installed the same head and, for
/// `Hot`, a writer of the same segment (tests compare results this way; a
/// writer itself is never compared or copied).
impl PartialEq for Sealed {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Sealed::Hot { head: a, writer: x }, Sealed::Hot { head: b, writer: y }) => {
                a == b && x.segment().id == y.segment().id
            }
            (Sealed::Settled(a), Sealed::Settled(b)) => a == b,
            _ => false,
        }
    }
}

/// A failed [`Writer::reseal`]. `writer` is returned only when the refusal
/// was decided before any fence request was sent, so the segment is still
/// writable; never for an `Ended` head.
pub struct ResealFailed {
    pub error: WriteError,
    pub writer: Option<Box<dyn Writer>>,
}

impl fmt::Debug for ResealFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResealFailed")
            .field("error", &self.error)
            .field("writer", &self.writer)
            .finish()
    }
}

impl fmt::Debug for dyn Writer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Writer")
            .field("segment", &self.segment().id)
            .finish_non_exhaustive()
    }
}

// ---- The five role traits ---------------------------------------------------

/// Authority acts on the head register. Each is a write.
pub trait Heads: Send + Sync {
    /// Publishes an initial cold image with an empty annex, create-only.
    fn birth<'a>(
        &'a self,
        db: &'a DbRef,
        birth: Birth,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>>;

    /// Occupies an absent head key permanently or returns the ordinary head that won it.
    fn retire_unborn(&self, order: RetireUnborn)
    -> BoxFuture<'_, WriteResult<RetireUnbornOutcome>>;

    /// Changes the head's lifecycle state and carries its annex forward.
    /// `Next::Hot` returns the only [`Writer`] of the new segment.
    /// On `HeadMoved`, compare the original head observation with the
    /// returned one using [`Versioned::differs_only_by_annex`] to decide
    /// whether to retry at its version.
    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, WriteResult<Sealed>>;

    /// Replaces the opaque annex on a Hot or Cold head by versioned CAS.
    /// Success advances the register version and preserves the entire head
    /// state. End is final. The annex may carry at most [`crate::MAX_HEAD_ANNEX`]
    /// bytes. An ambiguous put is settled by re-reading the annex. This
    /// write is not a lifecycle event.
    fn set_annex<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        annex: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>>;
}

/// Pool seal advances routed to the owners of a feed-key shard.
pub trait PoolFeed: Send + Sync {
    /// Use the ranked owners from the current membership snapshot. Resume on
    /// the issuing owner when possible. The interval stays fixed until a
    /// caller narrows it or reconciles it from authoritative heads.
    fn advances<'a>(
        &'a self,
        stream: &'a AdvanceStream,
        view: u64,
        owners: &'a [KeeperId],
        cursor: Option<&'a OwnerCursor>,
        interval: &'a FeedKeyRange,
        limit: usize,
    ) -> BoxFuture<'a, ReadResult<OwnerPage>>;

    /// Read the exclusive tail of a ready stream without fetching evidence.
    fn advance_position<'a>(
        &'a self,
        stream: &'a AdvanceStream,
        view: u64,
        owners: &'a [KeeperId],
    ) -> BoxFuture<'a, ReadResult<OwnerCursor>>;

    /// Wait at `cursor.owner`, under pool view `view`, for its tail of
    /// `cursor.stream` to pass `cursor` ([`OwnerCursor::passed_by`]) or for
    /// the range to close, and answer [`HeldAdvance::Advanced`] with the
    /// tail; or answer [`HeldAdvance::Elapsed`] once `bound` elapses first.
    /// The owner holds the read and wakes it on its own append: nothing
    /// polls. A bound over [`crate::MAX_ADVANCE_HOLD_MS`] is served by
    /// successive holds. Dropping the future cancels the read. An owner
    /// move, a view the owner no longer serves, or a cap on held reads ends
    /// it with the refusal [`Self::advance_position`] gives.
    fn await_advance<'a>(
        &'a self,
        view: u64,
        cursor: &'a OwnerCursor,
        bound: Duration,
    ) -> BoxFuture<'a, ReadResult<HeldAdvance>>;
}

/// Database reads that begin at the head register.
pub trait HeadReads: Send + Sync {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>>;

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>>;

    /// Read a page from the database's current lineage.
    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Feed>>;
}

/// Reads addressed to a segment and its keepers.
pub trait SegmentReads: Send + Sync {
    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>>;

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Page>>;

    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>>;

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        members: &'a [Member],
    ) -> BoxFuture<'a, ReadResult<SegmentRef>>;

    /// HEADS-v1 H3: one query round of `segment`'s members. The verified
    /// writer seal (`genesis.segment_key`, `SignKind::Batch`) with the
    /// highest `last` at or below the quorum's committed position
    /// (`Query::commit`), from the responders' tip and signed seals: the
    /// seal at `target` once the quorum is all unfenced and `commit >=
    /// target`. `None` for an empty segment; `Corrupted` if records are
    /// held but no verifying seal is. Never fences, seals or writes.
    fn latest_seal<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, ReadResult<Option<BatchSeal>>>;

    /// HEADS-v1 H4: the seals of batches ending in `(after, committed]`,
    /// ascending, at most `max`, from one keeper read. Each is verified
    /// and its chain checked against the records read; consecutive seals
    /// link (`BatchSeal::links_onto`), else `Corrupted` (equivocation
    /// evidence). `Trimmed { base }` when `after + 1` is below a keeper's
    /// base. Page with `after = ` the last seal's `last`.
    fn seals_after<'a>(
        &'a self,
        segment: &'a SegmentRef,
        after: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Vec<BatchSeal>>>;

    /// HEADS-v1 H9: the writer's seal of the batch holding `at`
    /// (`previous_last < at <= last <= committed`), read from the keepers,
    /// of a live or fenced segment not yet dropped. `Trimmed { base }` once
    /// `at` is below a keeper's base, `Punctured` once the segment is
    /// dropped, `NotFound` above `committed` or below `genesis.base`. The
    /// seal's own `commit` field may be below `last`.
    fn seal_holding<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
    ) -> BoxFuture<'a, ReadResult<BatchSeal>>;

    /// The signed batch holding `at` and all of its opaque commitments.
    /// Works without `K_S` and after ciphertext trim, until the segment is
    /// dropped. The batch must be committed. Callers verify plaintext openings.
    fn plain_batch<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
    ) -> BoxFuture<'a, ReadResult<PlainBatch>>;

    /// EQUIV-RECOVER: verify the chain from `segment`'s genesis through the
    /// held batch on a quorum. The cut is `held.last`, inclusive, with the
    /// supplied seal as evidence. `Corrupted` for an invalid held seal or a
    /// quorum that rejects its chain. `Unreachable` when a quorum cannot
    /// establish a result, `Trimmed` for a removed prefix, and `Punctured`
    /// once dropped. This read leaves fencing and quarantine to the caller.
    fn recovery_bound<'a>(
        &'a self,
        segment: &'a SegmentRef,
        held: &'a BatchSeal,
    ) -> BoxFuture<'a, ReadResult<RecoveryBound>>;
}

/// The capability to write one segment, returned only by
/// [`Heads::seal`]`(Next::Hot)` and [`Writer::reseal`]. Not `Clone`, not
/// `Copy`. Dropping it zeroizes its signer, its data key `K_S` and the
/// signers of its own sealed predecessors, and stops its beacons. Dropping
/// it does not fence the segment. Holding it never implies liveness: any
/// member may have fenced the segment, and only a `send` or
/// `needs_reseal` tells.
///
/// A writer cannot be cloned:
///
/// ```rust,compile_fail
/// fn twice(w: Box<dyn logkeeper_contract::Writer>) -> (Box<dyn logkeeper_contract::Writer>, Box<dyn logkeeper_contract::Writer>) {
///     (w.clone(), w)
/// }
/// ```
pub trait Writer: Send + Sync {
    fn segment(&self) -> &SegmentRef;

    /// API-v1 §5.4, the ordered pipeline: claims `[at, at + records.len())`
    /// and queues the batch for sending, in one step, before it returns.
    /// Sends therefore claim positions in call order, and one writer may keep
    /// several appends in flight. Each record carries the caller's opaque
    /// `Record::plain_commit`, and its payload is sealed under `K_S`.
    ///
    /// A refusal here is definite, and nothing was claimed or sent. These
    /// refusals are the pre-send ones of API-v1 §5.2:
    /// - `Gap { accepted }` when `at` is not the next unclaimed position;
    /// - `TooLarge`, a roll due (`Expired`), a broken or degraded writer, or
    ///   payload sealing failed;
    /// - `Busy` when the pipeline already holds its bound of unresolved
    ///   appends. Wait with [`Writer::ready`] and send again.
    ///
    /// The batch is sent only after a fresh head read, started after this
    /// call, names this writer's segment. One read covers every batch claimed
    /// before it began. The returned [`Pending`] resolves to the outcome
    /// (API-v1 §5.2), in position order. If an earlier append fails, every
    /// later one still pending fails as
    /// [`WriteError::for_later_append`] says, and the writer refuses new
    /// sends until it is resealed, or, after a failure nothing of which was
    /// sent, until the caller sends again from the failed position.
    fn send(&self, at: Lsn, records: Vec<Record>) -> WriteResult<Pending>;

    /// Resolves once [`Writer::send`] would not refuse `Busy`: the
    /// backpressure of the bounded pipeline. A writer whose `send` never
    /// refuses `Busy` keeps this default, which is always ready.
    fn ready(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::ready(()))
    }

    /// SPEC §3.3: a [`Checkpoint`] for the durable root digest `root` and
    /// `last_masking` at `through`, a committed batch end of this writer's
    /// segment or a point in one of its sealed predecessors.
    fn checkpoint(&self, through: Lsn, root: Digest32, last_masking: Lsn)
    -> ReadResult<Checkpoint>;

    /// SPEC §3.3 "Capturing a cut's evidence", for this writer's segment:
    /// `Uncommitted { commit }` until `through` is committed.
    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal>;

    /// HEADS-v1 H8: a fresh writer seal of the batch holding `at`
    /// (`previous_last < at <= last`), in this writer's segment (`commit`
    /// = the writer's commit; `Uncommitted { commit }` while below `last`)
    /// or in a sealed predecessor whose signer it still holds (`commit =
    /// E(P)`). `Needed { through: E(P) }` in a predecessor this process did
    /// not write; `NotFound` otherwise (an evicted batch end included).
    fn committed_seal_holding(&self, at: Lsn) -> ReadResult<BatchSeal>;

    /// A member fenced, expired or degraded the segment, or `D_seg` or `2^30`
    /// was reached.
    fn needs_reseal(&self) -> bool;

    /// Self-seal onto a fresh segment and `K_S`, consuming this writer.
    fn reseal(
        self: Box<Self>,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>>;
}

/// Keeper-side hygiene and fencing. Each is idempotent.
pub trait Maintenance: Send + Sync {
    fn fence<'a>(&'a self, segment: &'a SegmentRef)
    -> BoxFuture<'a, WriteResult<FenceCertificate>>;

    /// Reclaims a prefix of `segment` covered by a verified [`Checkpoint`]
    /// (`coverage.db == *segment.db()`, `Checkpoint::verify`), advancing the
    /// keepers' lowest retained position up to `min(coverage.through, accepted) + 1`.
    fn trim<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>>;

    /// Deletes `K_S` from the key home, then asks keepers to drop `segment`'s
    /// bytes. Refuses unless `segment` is fenced, not needed by the head, and
    /// `coverage` passes [`Checkpoint::verify`] for `segment.db()` with
    /// `coverage.through >= E(S)` (`IDEAL.md` §0.1, §0.2).
    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>>;
}

/// Keeper-witnessed time. Writes nothing.
pub trait Clock: Send + Sync {
    /// Keeper-witnessed wall time for `scope.cell`: verified answers from a
    /// quorum of distinct zones, else `Unreachable`; another cell is
    /// `NotInScope`. Always a fresh round: every answer is signed over the
    /// caller's `nonce`, which is how a caller proves freshness
    /// ([`Witnessed::check`]). Never reused.
    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, ReadResult<Witnessed>>;

    /// Keeper-witnessed wall time for `scope.cell` with no caller nonce
    /// (SCALE-v1 S3): an implementation may answer from a witnessed
    /// interval it obtained (by `witness` or from append acks) at most
    /// [`WITNESS_REUSE`](crate::WITNESS_REUSE) ago, widened at both ends by
    /// the local time elapsed and a drift bound (`lo` down, `hi` up), never
    /// wider than [`MAX_WITNESS_STEP`](crate::MAX_WITNESS_STEP); else it asks
    /// the keepers again. Its `answers` are the anchoring round's (if any),
    /// signed over that round's nonce, so the result is not
    /// [`Witnessed::check`]-able against any nonce of the caller's: use
    /// `witness` when freshness must be proved.
    fn bounded_time<'a>(&'a self, scope: &'a Scope) -> BoxFuture<'a, ReadResult<Witnessed>>;
}

// ---- Helpers generic over a log ---------------------------------------------

pub async fn feed_via(
    heads: &(impl HeadReads + ?Sized),
    segments: &(impl SegmentReads + ?Sized),
    db: &DbRef,
    from: Lsn,
    max: usize,
) -> ReadResult<Feed> {
    let head = heads.head(db).await?.ok_or(Refusal::NotFound)?;
    let mut segment = match head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis),
        ref split @ Head::End {
            end,
            root: None,
            cause: EndCause::Split { .. },
            ..
        } => {
            if from > end {
                return Ok(Feed::Records {
                    records: Vec::new(),
                    committed: end,
                });
            }
            let header = split.split_segment().ok_or(Refusal::Corrupted)?;
            segments.genesis(header.id(), &header.members).await?
        }
        // TERM-v1 (API-v1 §4.4): a terminal end from Hot keeps its fenced
        // final segment; feeds walk down from it, and `read` caps at `end`.
        // An R88 live move keeps it the same way.
        Head::End {
            end,
            cause:
                EndCause::Terminal {
                    last: Some(last), ..
                }
                | EndCause::Moved {
                    last: Some(last), ..
                },
            ..
        } => {
            if from > end {
                return Ok(Feed::Records {
                    records: Vec::new(),
                    committed: end,
                });
            }
            SegmentRef::new(*last)
        }
        Head::Cold(ColdImage {
            cut: Cut { through, .. },
            ..
        })
        | Head::End { end: through, .. } => {
            return Ok(if from <= through {
                Feed::History { through }
            } else {
                Feed::Records {
                    records: Vec::new(),
                    committed: through,
                }
            });
        }
    };
    while from < segment.genesis.base {
        match segments.predecessor(&segment).await? {
            Some(older) => segment = older,
            None => {
                return Ok(Feed::History {
                    through: segment.genesis.predecessor_end(),
                });
            }
        }
    }
    match segments.read(&segment, from, max).await {
        Ok(page) => Ok(Feed::Records {
            records: page.records,
            committed: page.committed,
        }),
        Err(Refusal::Trimmed { base }) => Ok(Feed::History {
            through: Lsn(base.0.saturating_sub(1)),
        }),
        Err(Refusal::Punctured) => Ok(Feed::History {
            through: segment.genesis.predecessor_end(),
        }),
        Err(error) => Err(error),
    }
}

/// The full async drop guard (`IDEAL.md` §0.1, §0.2) used by
/// [`Maintenance::drop_segment`]: confirms `segment` is fenced and not the
/// active head, determines `E(S)`, and checks the verified checkpoint covers it.
///
/// R88, across pools of one storage domain:
/// - **Moved edge.** When `S`'s head is `End { cause: Moved { to } }` for the
///   same database id, the head at `to` (any pool of the domain) is walked
///   for `S` exactly as `S`'s own Hot head would be, and a checkpoint of the
///   database at `to` covers `S` ([`law::drop_coverage_admitted`]): same cell
///   and id, pool `to.0`, the same storage domain, `through >= E(S)`. No other
///   pool, database or domain covers. An unreadable target head fails closed.
/// - **Split from Hot.** The parent's final segment and every segment below
///   it stay until every successor head, in whatever pool, was read, names no
///   checkpoint of the parent's database, and rests on a verified checkpoint
///   of its own ([`law::split_successor_releases`]). An unborn or unreadable
///   successor head, or a successor chain that cannot be walked, keeps them
///   (`Needed` through the parent's end).
pub async fn admit_drop(
    heads: &(impl HeadReads + ?Sized),
    segments: &(impl SegmentReads + ?Sized),
    segment: &SegmentRef,
    coverage: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: &dyn RootFetch,
) -> ReadResult<()> {
    let db = segment.db();
    // Another database never covers: refused before any read.
    if !coverage.db.same_database(db) {
        return Err(Refusal::InvalidBasis);
    }
    let head = heads.head(db).await?.ok_or(Refusal::NotFound)?;
    // The recorded `Moved` edge of the same database, if `S`'s head ended in one.
    let moved_to = match &head.value {
        Head::End {
            cause: EndCause::Moved { to, .. },
            ..
        } if to.1 == db.db => Some(DbRef {
            cell: db.cell.clone(),
            pool: to.0.clone(),
            db: to.1,
        }),
        _ => None,
    };
    let along_moved = moved_to.as_ref() == Some(&coverage.db);
    if !law::drop_coverage_admitted(
        coverage.db == *db,
        along_moved,
        coverage.db.same_database(db),
        coverage.genesis().domain == segment.genesis.domain,
    ) {
        return Err(Refusal::InvalidBasis);
    }
    coverage.verify(verifier, fetch)?;
    // The Hot head whose chain may still name `S`: `S`'s own, or the one at
    // the end of its `Moved` edge.
    let walk_from = match &head.value {
        Head::Hot { genesis, .. } => Some(genesis.clone()),
        _ => match &moved_to {
            Some(to) => match heads.head(to).await? {
                Some(Versioned {
                    value: Head::Hot { genesis, .. },
                    ..
                }) => Some(genesis),
                _ => None,
            },
            None => None,
        },
    };
    let mut recorded_end = None;
    if let Some(genesis) = walk_from {
        let mut current = SegmentRef::new(genesis);
        loop {
            if current.id == segment.id {
                return Err(Refusal::Needed {
                    through: coverage.through,
                });
            }
            match &current.genesis.predecessor {
                Predecessor::Empty | Predecessor::Checkpoint(_) | Predecessor::Root { .. } => {
                    break;
                }
                Predecessor::Segment { id, end, .. } if *id == segment.id => {
                    recorded_end = Some(*end);
                    break;
                }
                Predecessor::Segment { .. } => match segments.predecessor(&current).await {
                    Ok(Some(older)) => current = older,
                    Ok(None) | Err(Refusal::NotFound) => break,
                    Err(e) => return Err(e),
                },
            }
        }
    }
    // A split from Hot (rootless, its final segment in the sealed checkpoint).
    if let Head::End {
        end,
        cause: EndCause::Split { successors },
        ..
    } = &head.value
        && head.value.split_segment().is_some()
    {
        for (successor, _) in successors {
            if !successor_releases_parent(heads, segments, successor, db, verifier).await {
                return Err(Refusal::Needed { through: *end });
            }
        }
    }
    let query = segments.query(segment).await?;
    if !query.fenced {
        return Err(Refusal::NotFenced);
    }
    let sealed_through = matches!(
        &coverage.evidence,
        CheckpointEvidence::Sealed { genesis, .. } if genesis.id() == segment.id
    )
    .then_some(coverage.through.0);
    let end = Lsn(law::drop_end(
        recorded_end.map(|e: Lsn| e.0),
        sealed_through,
        query.target.0,
    ));
    if !logkeeper_law::drop_covers(coverage.through.0, end.0) {
        return Err(Refusal::Needed { through: end });
    }
    Ok(())
}

/// Whether the split successor `successor` releases its parent `parent`'s
/// segments ([`law::split_successor_releases`]): its head is read, it names
/// no checkpoint of the parent's database, and it rests on a checkpoint of
/// its own database whose evidence verifies. A Hot successor's chain is
/// walked to its first checkpoint or root; a walk that cannot finish keeps
/// the parent (fail closed).
async fn successor_releases_parent(
    heads: &(impl HeadReads + ?Sized),
    segments: &(impl SegmentReads + ?Sized),
    successor: &DbRef,
    parent: &DbRef,
    verifier: &dyn IdentityVerifier,
) -> bool {
    let head = match heads.head(successor).await {
        Ok(Some(head)) => head,
        // Unborn, unreadable or out of scope: it may still read the parent.
        Ok(None) | Err(_) => return law::split_successor_releases(false, false, false),
    };
    let mut named: Vec<Checkpoint> = Vec::new();
    let read = match head.value {
        Head::Cold(image) => {
            basis_checkpoints(&image.basis, &mut named);
            true
        }
        Head::End { basis, .. } => {
            basis_checkpoints(&basis, &mut named);
            true
        }
        Head::Hot { genesis, .. } => {
            let mut current = SegmentRef::new(genesis);
            loop {
                predecessor_checkpoints(&current.genesis.predecessor, &mut named);
                match &current.genesis.predecessor {
                    Predecessor::Segment { .. } => match segments.predecessor(&current).await {
                        Ok(Some(older)) => current = older,
                        // A dropped or unreachable predecessor: the rest of
                        // the chain is not seen, so it may still name the parent.
                        Ok(None) | Err(_) => break false,
                    },
                    Predecessor::Empty | Predecessor::Checkpoint(_) | Predecessor::Root { .. } => {
                        break true;
                    }
                }
            }
        }
    };
    let names_parent = named.iter().any(|cp| cp.db.same_database(parent));
    let own_basis = named
        .iter()
        .any(|cp| cp.db.same_database(successor) && cp.verify_evidence(verifier).is_ok());
    law::split_successor_releases(read, names_parent, own_basis)
}

/// Every checkpoint a root basis carries: its own, a fork's parent, a
/// re-root's `prev`, a loss's durable point.
fn basis_checkpoints(basis: &RootBasis, out: &mut Vec<Checkpoint>) {
    match basis {
        RootBasis::Empty => {}
        RootBasis::Checkpoint(cp) => out.push((**cp).clone()),
        RootBasis::Fork { parent, .. } => out.push((**parent).clone()),
        RootBasis::Reroot { prev, .. } => out.push((**prev).clone()),
        RootBasis::Lost { durable, .. } => match durable {
            DurablePoint::Empty => {}
            DurablePoint::Fork { parent, .. } => out.push((**parent).clone()),
            DurablePoint::Checkpoint(cp) => out.push((**cp).clone()),
        },
    }
}

/// Every checkpoint a segment's predecessor carries: a wake's, a handover's,
/// or those of a root's basis.
fn predecessor_checkpoints(predecessor: &Predecessor, out: &mut Vec<Checkpoint>) {
    match predecessor {
        Predecessor::Empty => {}
        Predecessor::Checkpoint(cp) => out.push((**cp).clone()),
        Predecessor::Segment { checkpoint, .. } => {
            if let Some(cp) = checkpoint {
                out.push((**cp).clone());
            }
        }
        Predecessor::Root { basis, .. } => basis_checkpoints(basis, out),
    }
}
