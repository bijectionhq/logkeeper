//! Chain seal and chain observe over a virtual log (annex 2 §2.5).
//!
//! A log is a chain of segments joined by committed `Extend{next}` links.
//! A walk starts at a *witnessed* hint: a segment some of whose keepers hold
//! an accepted entry is on the chain, because records reach a successor only
//! after its `Extend` is chosen (H1). Hint sources, in order: the session's
//! cache, the log's archive hint register, then the log's root attempts
//! (`s₀`), of which the walk takes the highest a majority witnesses
//! (`chosen_root`). When every source is forgotten or unwitnessed, the walk starts
//! from the verified-terminal walk over the archive (AR5): from `s₀`, follow
//! each certified archived terminal whose successor's journal is anchored
//! and whose members are bound, to the first segment still at its keepers.
//!
//! Every hop over a committed `Extend` is checked under the region's anchor
//! set (AR5: `chain_link_ok` on the predecessor's certified chain and the
//! successor's anchor binding). A hop whose proof fails is refused; a hop
//! whose terminal is not certified yet keeps the keepers' majority evidence.
//!
//! `ChainClaim(b)`: from the start, hop over every segment whose `Extend` is
//! committed; claim the first that has none. If the adopted log there ends
//! with an accepted `Extend{n}`, the claim commits it together with
//! `Seal(b)` and the walk continues on `n`. Otherwise that segment is the
//! tail. A refusal from any segment is reported before any `Accept` to a
//! later one.
//!
//! `ChainObserve(mode)` runs the same walk read-only. `Acknowledged`
//! follows committed `Extend`s; `Linearizable` also probes every successor
//! an accepted `Extend` names and hops when it is on the chain.

use crate::stream::Body;
use std::sync::Arc;

use futures::{StreamExt, future::join_all, stream::FuturesUnordered};
use journal_contract::{BoxFuture, StreamId};
use journal_history::{
    LinkIndex, Lsn,
    attest::Leaf,
    kernel::{Ballot, Genesis, authority::majority},
};

use crate::stream::{
    keeper::kernel::{KReply, KRequest},
    kwire::{Reply, Request, Transport},
    proposer::{
        driver::{KernelCalls, RPC_TIMEOUT, RoundStop, drive_round, one, run_round},
        holder::Holder,
        observe::{Observe, ObserveMode, ObserveOutcome, ObservedView},
        outcome::Failure,
        seal::{Known, Seal, SealOutcome},
    },
};

/// A walk visits at most this many segments (LV10 bounds it by the extends
/// since the start; this only stops a corrupt or adversarial chain).
const MAX_HOPS: usize = 4096;
const OBSERVE_RETRIES: u32 = 32;

/// A record's leaf digest: over its bytes and its masking class (CONTRACT §5a).
pub(crate) fn leaf_of(body: &Body) -> [u8; 32] {
    Leaf::new(&body.bytes, body.masking).payload_sha256
}

/// A segment of a virtual log: its genesis and the id it certifies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Segment {
    pub(crate) genesis: Genesis,
    pub(crate) id: StreamId,
}

impl Segment {
    pub(crate) fn new(genesis: Genesis) -> Option<Self> {
        let id = genesis.stream_id().ok()?;
        Some(Self { genesis, id })
    }

    pub(crate) fn base(&self) -> Lsn {
        self.genesis.base
    }

    pub(crate) fn known(&self) -> Known {
        Known::new(self.genesis.clone(), self.id)
    }
}

/// Whether a hop over a committed `Extend` may be taken (AR5).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HopCheck {
    /// Certified and bound, or not certified yet: take the hop.
    Take,
    /// A supplied proof fails: refuse the walk.
    Refuse,
}

/// The archive's hint objects for one log (`archive/<log>/hint`, `root`)
/// and the region's anchors. Hints are untrusted: absent, stale or wrong
/// costs only time.
pub(crate) trait HintSource: Send + Sync {
    /// Witnessed segments' geneses, newest (highest base) first.
    fn hints(&self, log: StreamId) -> BoxFuture<'_, Vec<Genesis>>;
    /// The log's root attempts (I2 with I7), highest attempt first: each a
    /// first segment of the log. The walk starts from the highest attempt a
    /// majority of its members observes (`archive::chosen_root`).
    fn roots(&self, log: StreamId) -> BoxFuture<'_, Vec<Genesis>>;
    /// AR5: the verified-terminal walk from `s₀` over the archive, to the
    /// first segment whose terminal is not archived (or the ended one).
    fn located(&self, log: StreamId) -> BoxFuture<'_, Option<Genesis>>;
    /// AR5: check the hop `pred` → `next` across `pred`'s committed
    /// `Extend{next}`.
    fn hop<'a>(&'a self, pred: &'a Segment, next: &'a Genesis) -> BoxFuture<'a, HopCheck>;
}

/// One checked hop: the successor segment, or `Unavailable` when its proof
/// fails or it does not certify.
async fn hop(hints: &dyn HintSource, pred: &Segment, next: &Genesis) -> Result<Segment, Failure> {
    let segment = Segment::new(next.clone()).ok_or(Failure::Unavailable)?;
    match hints.hop(pred, next).await {
        HopCheck::Take => Ok(segment),
        HopCheck::Refuse => Err(Failure::Unavailable),
    }
}

/// Where a walk starts.
pub(crate) struct Start<'a> {
    pub(crate) log: StreamId,
    /// The session's cache, newest first.
    pub(crate) cached: Vec<Segment>,
    pub(crate) hints: &'a dyn HintSource,
}

pub(crate) struct ChainSealed {
    pub(crate) tail: Segment,
    pub(crate) holder: Holder<Body>,
    pub(crate) calls: KernelCalls,
    pub(crate) head: Lsn,
    pub(crate) floor: Lsn,
    pub(crate) ended: Option<Lsn>,
    /// Every segment the walk visited, oldest first; the tail is last.
    pub(crate) walked: Vec<Segment>,
}

pub(crate) struct ChainObserved {
    pub(crate) view: ObservedView,
    /// Every segment the walk visited, oldest first; the tail is last.
    pub(crate) walked: Vec<Segment>,
}

enum Observed {
    View(ObservedView),
    /// A majority of the segment's members lack it: forgotten, never created
    /// or below a create floor.
    Missing,
    Refused(Failure),
}

async fn observe(transport: &Arc<dyn Transport>, segment: &Segment, mode: ObserveMode) -> Observed {
    let mut calls = KernelCalls::new(transport.clone(), segment.id);
    let mut machine = Observe::new(segment.known(), mode, OBSERVE_RETRIES);
    match drive_round(&mut calls, |event| machine.advance(event)).await {
        RoundStop::Resolved(ObserveOutcome::Observed { view, .. }) => Observed::View(view),
        RoundStop::Resolved(ObserveOutcome::Refused(failure)) => Observed::Refused(failure),
        RoundStop::Locate => Observed::Missing,
        RoundStop::Exhausted => Observed::Refused(Failure::Unavailable),
    }
}

/// Step 1: the first source whose segment a majority observes and that is on
/// the chain. A hint below the forget horizon answers `Missing`.
async fn witness(
    transport: &Arc<dyn Transport>,
    start: &Start<'_>,
) -> Result<(Segment, ObservedView), Failure> {
    let mut tried = Vec::<StreamId>::new();
    for segment in start.cached.iter().cloned() {
        if let Some(found) = witnessed(transport, start.log, segment, &mut tried).await {
            return found;
        }
    }
    for genesis in start.hints.hints(start.log).await {
        if let Some(segment) = Segment::new(genesis)
            && let Some(found) = witnessed(transport, start.log, segment, &mut tried).await
        {
            return found;
        }
    }
    // I2 with I7: `chosen_root` over the attempts a majority witnesses.
    // Attempts come highest first, so the first one witnessed is the highest
    // committed one; a higher attempt no majority joined (a creator that
    // crashed after its root was written, or a lying `supersedes`) is
    // skipped, never taken as the log's start.
    for genesis in start.hints.roots(start.log).await {
        if let Some(segment) = Segment::new(genesis)
            && let Some(found) = witnessed(transport, start.log, segment, &mut tried).await
        {
            return found;
        }
    }
    // Every source is unknown, forgotten or unwitnessed: every hint lies
    // below the forget horizon. The verified-terminal walk (AR5) locates the
    // first segment still at its keepers; it is on the chain by its
    // certified predecessor, so it needs no witnessed entry.
    let segment = start
        .hints
        .located(start.log)
        .await
        .and_then(Segment::new)
        .filter(|segment| segment.genesis.log_id() == start.log)
        .ok_or(Failure::Unavailable)?;
    match observe(transport, &segment, ObserveMode::Acknowledged).await {
        Observed::View(view) => Ok((segment, view)),
        Observed::Refused(failure) => Err(failure),
        Observed::Missing => Err(Failure::Unavailable),
    }
}

async fn witnessed(
    transport: &Arc<dyn Transport>,
    log: StreamId,
    segment: Segment,
    tried: &mut Vec<StreamId>,
) -> Option<Result<(Segment, ObservedView), Failure>> {
    if segment.genesis.log_id() != log || tried.contains(&segment.id) {
        return None;
    }
    tried.push(segment.id);
    match observe(transport, &segment, ObserveMode::Acknowledged).await {
        Observed::View(view) if view.on_chain || segment.genesis.prev.is_none() => {
            Some(Ok((segment, view)))
        }
        Observed::Refused(Failure::Unauthorized) => Some(Err(Failure::Unauthorized)),
        Observed::View(_) | Observed::Missing | Observed::Refused(_) => None,
    }
}

/// Run `ChainClaim(b)` from `start` to the tail. Each keeper decides the
/// claim itself (OD-SP5): fence, scope, and release-or-quiet.
pub(crate) async fn chain_claim(
    transport: Arc<dyn Transport>,
    start: Start<'_>,
    ballot: Ballot,
) -> Result<ChainSealed, Failure> {
    let (mut current, view) = witness(&transport, &start).await?;
    let mut view = Some(view);
    let mut walked = vec![current.clone()];
    for _ in 0..MAX_HOPS {
        // Step 2: hop over a committed Extend without sealing (VS3).
        if let Some(next) = view.as_ref().and_then(ObservedView::committed_next) {
            current = hop(start.hints, &current, next).await?;
            walked.push(current.clone());
            view = match observe(&transport, &current, ObserveMode::Acknowledged).await {
                Observed::View(view) => Some(view),
                Observed::Refused(Failure::Unauthorized) => return Err(Failure::Unauthorized),
                // A committed successor that has not answered yet: seal it,
                // which also learns its terminal.
                Observed::Missing | Observed::Refused(_) => None,
            };
            continue;
        }
        // Step 3: seal this segment.
        let mut calls = KernelCalls::new(transport.clone(), current.id);
        calls.certify(current.id, current.genesis.members.clone());
        let mut seal = Seal::new(current.known(), ballot, leaf_of);
        match drive_round(&mut calls, |event| seal.advance(event)).await {
            RoundStop::Resolved(SealOutcome::Sealed {
                holder,
                head,
                floor,
                ended,
                extended,
            }) => {
                if let Some(next) = extended {
                    current = hop(start.hints, &current, &next).await?;
                    walked.push(current.clone());
                    view = None;
                    continue;
                }
                return Ok(ChainSealed {
                    tail: current,
                    holder,
                    calls,
                    head,
                    floor,
                    ended,
                    walked,
                });
            }
            // Step 4: report from this segment, before any later Accept.
            RoundStop::Resolved(SealOutcome::Refused(failure)) => return Err(failure),
            RoundStop::Locate | RoundStop::Exhausted => return Err(Failure::Unavailable),
        }
    }
    Err(Failure::Unavailable)
}

/// Run `ChainObserve(mode)` from `start` to the tail.
pub(crate) async fn chain_observe(
    transport: Arc<dyn Transport>,
    start: Start<'_>,
    mode: ObserveMode,
) -> Result<ChainObserved, Failure> {
    let (mut current, mut view) = witness(&transport, &start).await?;
    let mut walked = vec![current.clone()];
    let mut hops = 0;
    'walk: loop {
        hops += 1;
        if hops > MAX_HOPS {
            return Err(Failure::Unavailable);
        }
        if let Some(next) = view.committed_next() {
            let next = hop(start.hints, &current, next).await?;
            view = acknowledged(&transport, &next).await?;
            current = next;
            walked.push(current.clone());
            continue;
        }
        if let ObserveMode::Linearizable(_) = mode {
            // X21 lifted: an accepted Extend may already carry records on
            // its successor; hop when the successor is on the chain.
            for (next, committed) in view.named.clone() {
                if committed {
                    continue;
                }
                let Some(next) = Segment::new(next) else {
                    continue;
                };
                if let Observed::View(probe) =
                    observe(&transport, &next, ObserveMode::Acknowledged).await
                    && probe.on_chain
                {
                    view = probe;
                    current = next;
                    walked.push(current.clone());
                    continue 'walk;
                }
            }
            let fresh = match observe(&transport, &current, mode).await {
                Observed::View(fresh) => fresh,
                Observed::Missing => return Err(Failure::Unavailable),
                Observed::Refused(failure) => return Err(failure),
            };
            // The tail may have extended between the two observations.
            if fresh.committed_next().is_some() {
                view = fresh;
                continue;
            }
            view = fresh;
        }
        return Ok(ChainObserved { view, walked });
    }
}

async fn acknowledged(
    transport: &Arc<dyn Transport>,
    segment: &Segment,
) -> Result<ObservedView, Failure> {
    match observe(transport, segment, ObserveMode::Acknowledged).await {
        Observed::View(view) => Ok(view),
        Observed::Missing => Err(Failure::Unavailable),
        Observed::Refused(failure) => Err(failure),
    }
}

/// Observe one known segment (the tail a session holds, or one met during
/// backward navigation).
pub(crate) async fn observe_segment(
    transport: &Arc<dyn Transport>,
    segment: &Segment,
    mode: ObserveMode,
) -> Result<Option<ObservedView>, Failure> {
    match observe(transport, segment, mode).await {
        Observed::View(view) => Ok(Some(view)),
        Observed::Missing => Ok(None),
        Observed::Refused(failure) => Err(failure),
    }
}

/// Trim an older segment through `through` under `ballot`: directly when
/// this tenure still holds its promise there (its own extend), else after a
/// `Seal` (a keeper admits a promise on a segment with a committed terminal
/// without the release-or-quiet check).
pub(crate) async fn trim_segment(
    transport: &Arc<dyn Transport>,
    segment: &Segment,
    ballot: Ballot,
    through: Lsn,
) -> bool {
    let trims = || {
        join_all(segment.genesis.members.iter().map(|(member, _)| {
            one(
                &**transport,
                segment.id,
                member.keeper,
                KRequest::Trim { b: ballot, through },
            )
        }))
    };
    let trimmed = |replies: &[Option<KReply<Body>>]| {
        let count = replies
            .iter()
            .filter(|reply| matches!(reply, Some(KReply::Trimmed { floor }) if *floor > through))
            .count();
        majority(segment.genesis.params.n, count)
    };
    let replies = trims().await;
    if trimmed(&replies) {
        return true;
    }
    if !replies
        .iter()
        .any(|reply| matches!(reply, Some(KReply::Fenced { .. })))
    {
        return false;
    }
    let mut seal = Seal::new(segment.known(), ballot, leaf_of);
    match run_round(transport.clone(), segment.id, |event| seal.advance(event)).await {
        RoundStop::Resolved(SealOutcome::Sealed { .. }) => trimmed(&trims().await),
        _ => false,
    }
}

/// Backward navigation: the predecessor's genesis, from any member named in
/// `segment.genesis.prev.ensemble`. The genesis is self-certifying by its id.
pub(crate) async fn predecessor(
    transport: &Arc<dyn Transport>,
    segment: &Segment,
) -> Option<Segment> {
    let prev = segment.genesis.prev.as_ref()?;
    let stream = prev.stream;
    let mut asks = FuturesUnordered::new();
    for (member, _) in &prev.ensemble {
        let keeper = member.keeper;
        let transport = transport.clone();
        asks.push(async move {
            let request = Request::Chain {
                stream,
                from: LinkIndex(0),
            };
            tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await
        });
    }
    while let Some(answer) = asks.next().await {
        if let Ok(Ok(Reply::Chain { genesis, .. })) = answer
            && let Some(found) = Segment::new(genesis)
            && found.id == stream
        {
            return Some(found);
        }
    }
    None
}
