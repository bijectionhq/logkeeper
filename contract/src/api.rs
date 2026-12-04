//! The log API ([`LogApi`]) and what it answers: [`Query`], [`Page`],
//! [`Appended`], [`Fresh`], the [`Feed`] (and [`feed_via`]), the keepers'
//! time witnesses ([`TimeWitness`], [`SignedWitness`], [`Witnessed`]), and
//! the drop gate ([`check_drop`], [`admit_drop`]).

use crate::basis::{Predecessor, RootBasis, RootFetch};
use bytes::Bytes;
use logkeeper_law as law;
use std::{future::Future, pin::Pin};

use crate::checkpoint::{Checkpoint, CheckpointEvidence, drop_admitted};
use crate::error::{ReadResult, Refusal, WriteResult};
use crate::genesis::SegmentRef;
use crate::head::{EndCause, Head, HeadVersion, Next, Versioned};
use crate::identity::{
    CellId, DbRef, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, Member, Scope,
};
use crate::segment::{BatchSeal, Digest32, FenceCertificate, Lsn, QUORUM, Record, SegmentId};
use crate::sign::SignKind;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One fresh-read query of a segment (`IDEAL.md` §0.3 item 1).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Query {
    pub fenced: bool,
    pub target: Lsn,
    pub commit: Lsn,
    pub last_masking: Lsn,
}

/// What a fresh reader does with one [`Query`] (one reader rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    Serve { cut: Lsn },
    Apply { target: Lsn },
    Requery,
    Reread,
}

impl Query {
    /// True iff the quorum was all unfenced and `commit >= target`.
    pub fn committed(&self) -> bool {
        !self.fenced && self.commit >= self.target
    }

    /// The single fresh-read rule: answer only from an all-unfenced quorum
    /// response received after invocation showing `commit >= target`.
    pub fn answerable(&self, applied: Lsn) -> Answer {
        if self.fenced {
            Answer::Reread
        } else if self.commit < self.target {
            Answer::Requery
        } else if applied < self.target {
            Answer::Apply {
                target: self.target,
            }
        } else {
            Answer::Serve { cut: self.target }
        }
    }
}

/// A page of committed, decrypted records of one segment, with the ciphertext
/// chain digest after the last record returned (or at `from - 1` if empty).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub records: Vec<(Lsn, Record)>,
    pub committed: Lsn,
    pub sealed: bool,
    /// Ciphertext chain digest at the end of `records` (or just before `from` if empty).
    pub chain: Digest32,
}

/// Keeper-witnessed wall time of one append (µs since the Unix epoch).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct TimeWitness {
    pub lo: i64,
    pub hi: i64,
    pub acks: Vec<(KeeperId, i64)>,
}

impl TimeWitness {
    pub fn of(acks: Vec<(KeeperId, i64)>) -> Self {
        let lo = acks.iter().map(|(_, t)| *t).min().unwrap_or(0);
        let hi = acks.iter().map(|(_, t)| *t).max().unwrap_or(0);
        Self { lo, hi, acks }
    }
}

/// One keeper's clock reading, signed under its CA-bound identity
/// (`SignKind::Witness`) for one cell and one caller nonce. It reads no
/// segment state and writes nothing.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SignedWitness {
    pub keeper: KeeperId,
    /// The zone this keeper's certificate names, as the keeper states it.
    pub zone: String,
    /// The keeper's wall clock when it answered, µs since the Unix epoch.
    pub at_us: i64,
    pub signature: IdentitySignature,
}

impl SignedWitness {
    /// `cell (u16 length ‖ bytes) ‖ keeper u128 ‖ zone (u16 length ‖ bytes)
    /// ‖ at_us i64 ‖ nonce 32`.
    pub fn message(
        cell: &CellId,
        keeper: KeeperId,
        zone: &str,
        at_us: i64,
        nonce: &[u8; 32],
    ) -> Vec<u8> {
        fn put(out: &mut Vec<u8>, text: &str) {
            out.extend_from_slice(&u16::try_from(text.len()).unwrap_or(u16::MAX).to_be_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        let mut out = Vec::with_capacity(2 + cell.as_str().len() + 16 + 2 + zone.len() + 8 + 32);
        put(&mut out, cell.as_str());
        out.extend_from_slice(&keeper.0.to_be_bytes());
        put(&mut out, zone);
        out.extend_from_slice(&at_us.to_be_bytes());
        out.extend_from_slice(nonce);
        out
    }

    pub fn sign(
        signer: &dyn IdentitySigner,
        cell: &CellId,
        zone: &str,
        at_us: i64,
        nonce: &[u8; 32],
    ) -> std::io::Result<Self> {
        let keeper = signer.keeper();
        let message = Self::message(cell, keeper, zone, at_us, nonce);
        Ok(Self {
            keeper,
            zone: zone.to_owned(),
            at_us,
            signature: signer.sign(SignKind::Witness, &message)?,
        })
    }

    /// Whether this is `keeper`'s signature over `(cell, keeper, zone, at_us,
    /// nonce)`, by an identity valid at `at_us`.
    pub fn verifies(
        &self,
        cell: &CellId,
        nonce: &[u8; 32],
        verifier: &dyn IdentityVerifier,
    ) -> bool {
        let message = Self::message(cell, self.keeper, &self.zone, self.at_us, nonce);
        let at_ms = u64::try_from(self.at_us.max(0) / 1000).unwrap_or(0);
        verifier.verify_identity(
            self.keeper,
            at_ms,
            SignKind::Witness,
            &message,
            &self.signature,
        )
    }
}

/// How far above the lower median of a witness's answers one may be and
/// still count toward its `lo`/`hi` ([`Witnessed::inliers`]), and how far a
/// keeper's wall clock may move past its last signed witness time before it
/// refuses to sign: ten minutes.
pub const MAX_WITNESS_STEP: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// What [`LogApi::witness`] returns: keeper-witnessed time (`lo = min`,
/// `hi = max` over the [`Witnessed::inliers`]) and every signed answer
/// behind it.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Witnessed {
    pub time: TimeWitness,
    pub answers: Vec<SignedWitness>,
}

impl Witnessed {
    /// The time of `answers`: `lo`/`hi` over their [`Witnessed::inliers`].
    /// Every answer stays in `answers`, dropped ones included.
    pub fn of(answers: Vec<SignedWitness>) -> Self {
        Self {
            time: TimeWitness::of(
                Self::inliers(&answers)
                    .iter()
                    .map(|a| (a.keeper, a.at_us))
                    .collect(),
            ),
            answers,
        }
    }

    /// The answers that count toward `lo` and `hi`: those at most
    /// [`MAX_WITNESS_STEP`] above the lower median of their times
    /// ([`law::witness_inliers`]). A keeper stuck far in the future (its
    /// persisted last signed time ahead of every clock) is dropped while it
    /// is a minority; the least time is always kept, so `lo` never moves.
    pub fn inliers(answers: &[SignedWitness]) -> Vec<SignedWitness> {
        let times: Vec<i64> = answers.iter().map(|a| a.at_us).collect();
        let max_step = i64::try_from(MAX_WITNESS_STEP.as_micros()).unwrap_or(i64::MAX);
        match law::witness_inliers(&times, max_step) {
            Some(inliers) => answers
                .iter()
                .zip(inliers.keep)
                .filter(|(_, keep)| *keep)
                .map(|(answer, _)| answer.clone())
                .collect(),
            None => Vec::new(),
        }
    }

    /// The number of distinct zones among `answers`.
    pub fn zones(answers: &[SignedWitness]) -> usize {
        answers
            .iter()
            .map(|a| a.zone.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len()
    }

    /// A verifier's check: every answer is a distinct keeper's verified
    /// signature for `(cell, nonce)`, the [`Witnessed::inliers`] span at
    /// least [`QUORUM`] distinct zones, and `time` is theirs. Returns the
    /// time.
    pub fn check(
        &self,
        cell: &CellId,
        nonce: &[u8; 32],
        verifier: &dyn IdentityVerifier,
    ) -> ReadResult<TimeWitness> {
        let keepers: std::collections::HashSet<KeeperId> =
            self.answers.iter().map(|a| a.keeper).collect();
        if keepers.len() != self.answers.len()
            || !self
                .answers
                .iter()
                .all(|a| a.verifies(cell, nonce, verifier))
        {
            return Err(Refusal::Corrupted);
        }
        let inliers = Self::inliers(&self.answers);
        if Self::zones(&inliers) < QUORUM {
            return Err(Refusal::Unreachable);
        }
        let time = TimeWitness::of(inliers.iter().map(|a| (a.keeper, a.at_us)).collect());
        if time != self.time {
            return Err(Refusal::Corrupted);
        }
        Ok(time)
    }
}

/// A committed append: its last position, the ciphertext chain digest at `end`,
/// and the keeper-witnessed time.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Appended {
    pub end: Lsn,
    /// Ciphertext chain digest of the segment at `end`.
    pub chain: Digest32,
    pub witnessed: TimeWitness,
}

/// What a fresh read may answer from.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fresh {
    Hot {
        head: Versioned<Head>,
        segment: SegmentRef,
        query: Query,
    },
    Settled(Versioned<Head>),
}

/// The log interface (`Log` in Logkeeper, `MemoryLog` as the reference).
/// The [`RootFetch`] that [`Checkpoint::verify`] uses is fixed when an
/// implementation is constructed (API-v1 condition 4).
pub trait LogApi: Send + Sync {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>>;

    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>>;

    #[allow(clippy::too_many_arguments)]
    fn adopt<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>>;

    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>>;

    fn append<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, WriteResult<Appended>>;

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>>;

    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>>;

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Page>>;

    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>>;

    /// Reclaims a prefix of `segment` covered by a verified [`Checkpoint`]
    /// (`coverage.db == *segment.db()`, `Checkpoint::verify`), advancing the
    /// keepers' lowest retained position `base` up to `min(coverage.through, accepted) + 1`.
    fn trim<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>>;

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>>;

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        members: &'a [Member],
    ) -> BoxFuture<'a, ReadResult<SegmentRef>>;

    /// Writer self-seal onto a fresh segment, optionally carrying a handover
    /// [`Checkpoint`] (Ruling 3).
    fn reseal<'a>(
        &'a self,
        db: &'a DbRef,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>>;

    /// True when the writer must self-seal: a member fenced, expired, or
    /// degraded, or the segment reached `D_seg` (`segment_lifetime`).
    fn needs_reseal(&self, segment: SegmentId) -> bool;

    /// Writer only: a [`Checkpoint`] for the durable root digest `root` and
    /// `last_masking` at `through`, which is either a committed batch end of
    /// `segment` (`Committed`, a fresh writer `BatchSeal`), or lies in a
    /// sealed predecessor `P` of `segment`'s own chain (at most 64 links):
    /// `through == E(P)` gives `Sealed` with the link's quorum fence
    /// certificate; a batch end below `E(P)` gives `Committed` with `P`'s
    /// writer seal (`commit = E(P)`) only if this writer wrote `P`, else
    /// `Needed { through: E(P) }`. `NotFound` outside the chain or off a
    /// batch end; `InvalidBasis` if `last_masking` is outside
    /// `[masking_base, through]` of the named segment (SPEC §3.3).
    fn checkpoint(
        &self,
        segment: &SegmentRef,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint>;

    /// Writer only: the seal `checkpoint` would put in `Committed` evidence
    /// for the batch end `through` of `segment` (this writer's current
    /// segment): signed by `segment`'s writer key (`SignKind::Batch`),
    /// `last = through`, the chain at `through`, `commit >= through`.
    /// `NotFound` if `through` is not a batch end of `segment`,
    /// `Uncommitted { commit }` until it is committed, `NotWriter` if this is not
    /// `segment`'s writer. A caller keeps it with a pending cut, so that any
    /// later writer can build the checkpoint with
    /// [`Checkpoint::committed_from`] even after this writer is gone.
    fn committed_seal(&self, segment: &SegmentRef, through: Lsn) -> ReadResult<BatchSeal>;

    /// Deletes `K_S` from the key home, then asks keepers to drop `segment`'s
    /// bytes. Refuses unless `segment` is fenced, not needed by the head, and
    /// `coverage` passes [`Checkpoint::verify`] for `segment.db()` with
    /// `coverage.through >= E(S)` (`IDEAL.md` §0.1, §0.2).
    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>>;

    /// Keeper-witnessed wall time for `scope.cell`, with no write and no
    /// segment: one round to the cell's keepers, each answering its clock
    /// signed over `(cell, keeper, zone, at_us, nonce)` (`SignKind::Witness`).
    /// Needs verified answers from [`QUORUM`] distinct zones, else
    /// `Unreachable`; a scope of another cell than the caller's is
    /// `NotInScope`. Any pool of the cell may ask (`control` included).
    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, ReadResult<Witnessed>>;

    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Feed>> {
        Box::pin(feed_via(self, db, from, max))
    }
}

/// One step of a change feed.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feed {
    Records {
        records: Vec<(Lsn, Record)>,
        committed: Lsn,
    },
    History {
        /// Records at or below `through` live in immutable history.
        through: Lsn,
    },
}

pub async fn feed_via<L: LogApi + ?Sized>(
    log: &L,
    db: &DbRef,
    from: Lsn,
    max: usize,
) -> ReadResult<Feed> {
    let head = log.head(db).await?.ok_or(Refusal::NotFound)?;
    let mut segment = match head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis),
        // TERM-v1 (API-v1 §4.4): a terminal end from Hot keeps its fenced
        // final segment; feeds walk down from it, and `read` caps at `end`.
        Head::End {
            end,
            cause:
                EndCause::Terminal {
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
        Head::Cold { through, .. } | Head::End { end: through, .. } => {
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
        match log.predecessor(&segment).await? {
            Some(older) => segment = older,
            None => {
                return Ok(Feed::History {
                    through: segment.genesis.predecessor_end(),
                });
            }
        }
    }
    match log.read(&segment, from, max).await {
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

/// Whole drop check before deleting `K_S`: `coverage` is of `segment.db()`,
/// [`drop_admitted`], and [`Checkpoint::verify`] succeeds. Returns
/// `Err(Refusal::Needed { through: end })` when `coverage.through < end`.
pub fn check_drop(
    segment: &SegmentRef,
    end: Lsn,
    coverage: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: &dyn RootFetch,
) -> ReadResult<()> {
    if coverage.db != *segment.db() {
        return Err(Refusal::InvalidBasis);
    }
    if !drop_admitted(coverage, end) {
        return Err(Refusal::Needed { through: end });
    }
    coverage
        .verify(verifier, fetch)
        .map(|_| ())
        .map_err(Into::into)
}

/// The full async drop guard (`IDEAL.md` §0.1, §0.2) used by [`LogApi::drop_segment`]:
/// confirms `segment` is fenced and not the active head, determines `E(S)`,
/// and runs [`check_drop`].
pub async fn admit_drop<L: LogApi + ?Sized>(
    log: &L,
    segment: &SegmentRef,
    coverage: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: &dyn RootFetch,
) -> ReadResult<()> {
    let db = segment.db();
    if coverage.db != *db {
        return Err(Refusal::InvalidBasis);
    }
    coverage.verify(verifier, fetch)?;
    let head = log.head(db).await?.ok_or(Refusal::NotFound)?;
    let mut recorded_end = None;
    if let Head::Hot { genesis, .. } = &head.value {
        let mut current = SegmentRef::new(genesis.clone());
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
                Predecessor::Segment { .. } => match log.predecessor(&current).await {
                    Ok(Some(older)) => current = older,
                    Ok(None) | Err(Refusal::NotFound) => break,
                    Err(e) => return Err(e),
                },
            }
        }
    }
    let query = log.query(segment).await?;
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
    if !drop_admitted(coverage, end) {
        return Err(Refusal::Needed { through: end });
    }
    Ok(())
}
