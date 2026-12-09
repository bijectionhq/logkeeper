//! What the log's role traits answer: [`Query`], [`Page`],
//! [`Appended`], [`Fresh`], the [`Feed`], the keepers' time witnesses
//! ([`TimeWitness`], [`SignedWitness`], [`Witnessed`]), and the drop check
//! ([`check_drop`]).

use crate::basis::RootFetch;
use logkeeper_law as law;
use std::{future::Future, pin::Pin};

use crate::checkpoint::{Checkpoint, drop_admitted};
use crate::error::{ReadResult, Refusal};
use crate::genesis::SegmentRef;
use crate::head::{Head, Versioned};
use crate::identity::{CellId, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, Zone};
use crate::segment::{BatchSeal, Digest32, Lsn, QUORUM, Record};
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

/// The inclusive recovery cut on the quorum-verified held seal chain.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RecoveryBound {
    pub through: Lsn,
    /// The supplied held seal at `through`, with its ciphertext chain digest.
    pub seal: BatchSeal,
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
    pub zone: Zone,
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
        zone: &Zone,
        at_us: i64,
        nonce: &[u8; 32],
    ) -> Vec<u8> {
        fn put(out: &mut Vec<u8>, text: &str) {
            out.extend_from_slice(&u16::try_from(text.len()).unwrap_or(u16::MAX).to_be_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        let mut out = Vec::with_capacity(2 + cell.as_str().len() + 16 + 2 + zone.as_str().len() + 8 + 32);
        put(&mut out, cell.as_str());
        out.extend_from_slice(&keeper.0.to_be_bytes());
        put(&mut out, zone.as_str());
        out.extend_from_slice(&at_us.to_be_bytes());
        out.extend_from_slice(nonce);
        out
    }

    pub fn sign(
        signer: &dyn IdentitySigner,
        cell: &CellId,
        zone: &Zone,
        at_us: i64,
        nonce: &[u8; 32],
    ) -> std::io::Result<Self> {
        let keeper = signer.keeper();
        let message = Self::message(cell, keeper, zone, at_us, nonce);
        Ok(Self {
            keeper,
            zone: zone.clone(),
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

/// `WITNESS_REUSE` (SCALE-v1 S3): how long `Clock::bounded_time` may reuse a
/// witnessed interval, widened, before it asks the keepers again: one second.
pub const WITNESS_REUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// The drift bound of a node's local monotonic clock against keepers' wall
/// time while it reuses a witnessed interval (S3), in parts per million:
/// each end of the interval widens by `ceil(elapsed × ppm / 10^6)`.
pub const WITNESS_DRIFT_PPM: u64 = 1_000;

/// What `Clock::witness` returns: keeper-witnessed time (`lo = min`,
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

/// One append in a writer's ordered pipeline (API-v1 §5.4), returned by
/// [`Writer::send`](crate::Writer::send): its span `[at, last]`, fixed
/// when `send` returned, and the future of its outcome.
///
/// The outcome is classified as every append's is (API-v1 §5.2). The
/// pipeline adds three rules:
/// - the outcomes of one writer's sends complete in position order;
/// - the committed ones form a prefix of the sends;
/// - once one fails, every later one still in the pipeline fails too, as
///   [`WriteError::for_later_append`](crate::WriteError::for_later_append)
///   says.
///
/// Dropping a `Pending` does not withdraw its append: the batch is still
/// sent, and its outcome still orders every later one.
#[must_use = "dropping a Pending does not withdraw its append; await it to learn its outcome"]
pub struct Pending {
    at: Lsn,
    last: Lsn,
    outcome: BoxFuture<'static, crate::error::WriteResult<Appended>>,
}

impl Pending {
    /// An append that claimed `[at, last]`. An empty batch has `last = at - 1`.
    pub fn new(at: Lsn, last: Lsn, outcome: BoxFuture<'static, crate::error::WriteResult<Appended>>) -> Self {
        Self { at, last, outcome }
    }

    /// Its first position.
    pub fn at(&self) -> Lsn {
        self.at
    }

    /// Its last position (`at - 1` for an empty batch).
    pub fn last(&self) -> Lsn {
        self.last
    }
}

impl Future for Pending {
    type Output = crate::error::WriteResult<Appended>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        self.outcome.as_mut().poll(cx)
    }
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pending")
            .field("at", &self.at)
            .field("last", &self.last)
            .finish_non_exhaustive()
    }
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

