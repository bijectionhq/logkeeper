//! Pure archive policy (annex 2 §2.7; Verus `stream_archive`).
//!
//! - `may_upload`: any member holding a committed, certified slice above its
//!   confirmed cut may upload it (`uploads_only_committed_certified`).
//! - `upload_rank`: the member ranked first by rendezvous over the slice
//!   uploads; the others follow after a delay each (the follower rule).
//! - `recover_point`: AR4, `max(archive cut, max S_k)`.
//! - `log_cut`: the monotone virtual-log archive cut (`View.archived`).
//! - `successor_attempt`, `chosen_root`: the root rule (I2 with I7).
//! - `records_reachable`, `disposal_granted`, `grant_matured`: the
//!   collector's reachability and horizon (SPEC §5.5, §5.8, `H_arch`).

use std::time::{Duration, SystemTime};

use journal_history::attest::Link as Envelope;
use journal_history::kernel::{Genesis, Link, LinkKind, authority};
use journal_history::{Digest, KeeperId, LinkIndex, Lsn, ProofError, StreamId};
use sha2::{Digest as _, Sha256};

/// Most record positions in one slice.
pub const MAX_SLICE_RECORDS: u64 = 4096;
/// Largest records slice body; the uploader shrinks a slice to fit.
pub const MAX_SLICE_BYTES: usize = 256 * 1024 * 1024;

/// A keeper's read-only view of one hosted segment's committed state, as
/// the archive uploader needs it. Supplied by the keeper shell through
/// `SegmentSource::committed` (lane A).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommittedView {
    pub genesis: Genesis,
    /// `genesis.base`: the segment's first record is `base + 1`.
    pub base: Lsn,
    /// Virtual position of the last committed record (`base` if none).
    pub cut: Lsn,
    /// First retained record position (`σ.floor`). Records below it are
    /// trimmed; their leaves are kept until forgotten.
    pub floor: Lsn,
    /// Leaves at or below this position are replaced by the frontier
    /// (`ForgetLeaves`). At least `base`.
    pub forgotten: Lsn,
    /// Highest position covered by a stored `Committed` certificate.
    pub certified: Lsn,
    /// Committed links in index order: `links[i]` has `LinkIndex(i + 1)`.
    pub links: Vec<Link>,
    /// The committed terminal (`Extend` or `End`), if any.
    pub terminal: Option<Link>,
}

impl CommittedView {
    /// A segment holds a committed entry: it is witnessed, so a successor
    /// member may create its hint.
    pub fn witnessed(&self) -> bool {
        !self.links.is_empty() || self.cut > self.base
    }

    /// The segment's virtual end once a terminal is committed.
    pub fn end(&self) -> Option<Lsn> {
        self.terminal.as_ref().map(|link| link.at)
    }
}

/// The slice `(from, to]` this member may upload now, or `None`.
///
/// `archived` is this member's confirmed cut; `rank` is its effective rank
/// for the slice starting at `archived` (0 = upload now). The slice lies
/// within the committed and certified prefix and holds at most
/// `MAX_SLICE_RECORDS` positions. The uploader then ends it at the highest
/// certificate not above `to`.
pub fn may_upload(view: &CommittedView, archived: Lsn, rank: usize) -> Option<(Lsn, Lsn)> {
    if rank != 0 {
        return None;
    }
    let from = archived.max(view.base).max(view.forgotten);
    let ready = view.cut.min(view.certified);
    (ready > from).then(|| (from, Lsn(ready.0.min(from.0.saturating_add(MAX_SLICE_RECORDS)))))
}

/// This member's rendezvous rank among the segment's members for the slice
/// starting at `from`: 0 uploads first.
pub fn upload_rank(genesis: &Genesis, segment: StreamId, from: Lsn, me: KeeperId) -> Option<usize> {
    let score = |keeper: KeeperId| -> Digest {
        let mut hash = Sha256::new();
        hash.update(b"logkeeper/archive/rank\0");
        hash.update(segment.0.to_be_bytes());
        hash.update(from.0.to_be_bytes());
        hash.update(keeper.0.to_be_bytes());
        hash.finalize().into()
    };
    let mine = score(me);
    genesis
        .members
        .iter()
        .any(|(member, _)| member.keeper == me)
        .then(|| {
            genesis
                .members
                .iter()
                .filter(|(member, _)| member.keeper != me && score(member.keeper) > mine)
                .count()
        })
}

/// The effective rank after `waited` follower delays: a member of rank `r`
/// uploads once `r` delays have passed without the object appearing. A
/// committed terminal makes the slice urgent for every member (the old
/// tail's independence after an extend depends on it).
pub fn effective_rank(rank: usize, waited: u32, urgent: bool) -> usize {
    if urgent { 0 } else { rank.saturating_sub(waited as usize) }
}

/// AR4: after majority loss of a segment, every position at or below
/// `max(archive cut, max S_k)` is committed; the declared loss is the
/// suffix above it.
pub fn recover_point(archive_cut: Lsn, survivors: &[Lsn]) -> Lsn {
    survivors.iter().copied().fold(archive_cut, Lsn::max)
}

/// I7 on the root: the attempt a creator writes next after `expired`
/// members of attempt `attempt`'s `n` answered `Join` with `Expired`, or
/// `None` while no majority has. A majority of `Expired` is final (create
/// floors only rise), so attempt `attempt` can never commit.
pub fn successor_attempt(attempt: u32, n: u8, expired: usize) -> Option<u32> {
    if authority::majority(n, expired) {
        attempt.checked_add(1)
    } else {
        None
    }
}

/// I2 with I7 for walkers: given each root attempt and whether a majority of
/// its members observe its genesis (it is committed), the attempt to start
/// from. At most one attempt is ever committed; taking the highest also
/// skips attempts a crashed creator left behind.
pub fn chosen_root(attempts: impl IntoIterator<Item = (u32, bool)>) -> Option<u32> {
    attempts
        .into_iter()
        .filter(|(_, committed)| *committed)
        .map(|(attempt, _)| attempt)
        .max()
}

/// The archive's live roots, per log (SPEC §2 "GC root", restated for the
/// cold tier):
///
/// - the root attempts and the hint register's value: where every walk
///   starts;
/// - from them, every segment's leaves and terminal: the signed history the
///   verified walk (AR1, AR5) follows (G10);
/// - the log floor: RTDB's trim bound (K = 2), so every position at or
///   above it.
///
/// A records slice over `(from, to]` is reachable from the keepers iff it
/// holds a position at or above the floor. Positions below it were trimmed:
/// no RTDB root, install or salvage reaches them (T5). The session's `read`
/// still may until the slice goes (CONTRACT §6), so the collector also
/// requires the slice object to be older than `H_arch` before it deletes it.
pub fn records_reachable(to: Lsn, floor: Lsn) -> bool {
    to >= floor
}

/// The final deletion grant (SPEC §5.8, CONTRACT §10): a committed
/// `End{dispose: true}` terminal. Once it is older than `H_arch`, nothing of
/// the log is reachable.
pub fn disposal_granted(terminal: Option<&Link>) -> bool {
    terminal.is_some_and(|link| matches!(link.kind, LinkKind::End { dispose: true }))
}

/// Allowance for the store's clock against this process's clock when an
/// object's creation time stands in for a log fact's time.
pub const CLOCK_MARGIN: Duration = Duration::from_secs(300);

/// Whether a grant evidenced by an object created at `created` (store clock)
/// is older than `horizon` at `now` (local clock). The evidence is created
/// only after the grant commits, so its age never overstates the grant's.
pub fn grant_matured(created: SystemTime, now: SystemTime, horizon: Duration) -> bool {
    now.duration_since(created)
        .is_ok_and(|age| age >= horizon.saturating_add(CLOCK_MARGIN))
}

/// One segment's contribution to the virtual-log archive cut.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SegmentCut {
    pub base: Lsn,
    /// The segment's virtual end, once its terminal is known.
    pub end: Option<Lsn>,
    /// Highest position verified on object storage (at least `base`).
    pub archived: Lsn,
}

/// The virtual-log archive cut over segments in ascending `base` order,
/// starting at a segment every earlier position of which is archived (a
/// forgotten predecessor is archived by the forget rule). The cut is the
/// first segment's archived position that does not reach its end.
pub fn log_cut(segments: &[SegmentCut]) -> Lsn {
    let mut cut = segments.first().map_or(Lsn(0), |segment| segment.base);
    for segment in segments {
        if segment.base != cut {
            break;
        }
        cut = segment.archived.max(segment.base);
        match segment.end {
            Some(end) if cut >= end => cut = end,
            _ => break,
        }
    }
    cut
}

/// The history envelopes of a segment's committed links: link `i + 1`
/// chains to link `i`, and link 1 to the genesis digest.
pub fn envelopes(
    segment: StreamId,
    genesis: &Genesis,
    links: &[Link],
) -> Result<Vec<Envelope>, ProofError> {
    let mut previous = genesis.digest()?;
    let mut out = Vec::with_capacity(links.len());
    for (offset, link) in links.iter().enumerate() {
        let envelope = Envelope {
            stream: segment,
            index: LinkIndex(offset as u64 + 1),
            previous,
            entry: link.clone(),
        };
        previous = envelope.digest()?;
        out.push(envelope);
    }
    Ok(out)
}

/// Links that a leaves slice `(from, to]` carries: those preceding a record
/// of the slice, `at ∈ [from, to)`.
pub fn slice_links(envelopes: &[Envelope], from: Lsn, to: Lsn) -> Vec<Envelope> {
    envelopes
        .iter()
        .filter(|link| link.entry.at >= from && link.entry.at < to)
        .cloned()
        .collect()
}

/// Links that a terminal object carries: those at the terminal position,
/// through link index `through`.
pub fn terminal_links(envelopes: &[Envelope], at: Lsn, through: LinkIndex) -> Vec<Envelope> {
    envelopes
        .iter()
        .filter(|link| link.entry.at == at && link.index <= through)
        .cloned()
        .collect()
}
