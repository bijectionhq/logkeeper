use std::{collections::{BTreeMap, HashMap}, sync::Arc, time::Duration};

use logkeeper_contract::{
    AdvanceStream, BatchSeal, FeedKeyRange, HeldAdvance, KeeperId, OwnerCursor, OwnerPage, OwnerReadError, SealAdvance,
    SegmentGenesis, SegmentId, SourceAdvance, SourceIncarnation,
};
use logkeeper_keeper::OwnerStream;
use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct AdvanceFeeds {
    observations: Vec<(KeeperId, i64, SealAdvance)>,
    owners: HashMap<(AdvanceStream, KeeperId), Feed>,
    /// Notified on every recorded observation: what a held read waits on.
    changed: Arc<Notify>,
}

/// A held tail read over the fixture feeds, as a keeper owner holds it:
/// wait until `position` passes `cursor` or `bound` elapses, woken by each
/// recorded observation. Nothing polls.
pub(crate) async fn hold(
    changed: Arc<Notify>, cursor: &OwnerCursor, bound: Duration,
    position: impl Fn() -> Result<OwnerCursor, OwnerReadError>,
) -> Result<HeldAdvance, OwnerReadError> {
    let deadline = tokio::time::Instant::now() + bound;
    loop {
        let mut notified = std::pin::pin!(changed.notified());
        // Registered before the tail is read, so no observation is missed.
        notified.as_mut().enable();
        let tail = position()?;
        if tail.generation == cursor.generation && tail.seq < cursor.seq {
            return Err(OwnerReadError::Invalid);
        }
        if cursor.passed_by(&tail) {
            return Ok(HeldAdvance::Advanced { tail });
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            return Ok(HeldAdvance::Elapsed);
        }
    }
}

struct Feed {
    state: OwnerStream,
    seen: usize,
    sources: BTreeMap<SourceIncarnation, u64>,
}

impl AdvanceFeeds {
    pub(crate) fn record(
        &mut self, keeper: KeeperId, segment: SegmentId, genesis: Arc<SegmentGenesis>,
        seal: BatchSeal, at_us: i64,
    ) {
        let sequence = self.observations.len() as u64 + 1;
        let evidence = SealAdvance {
            sequence, segment, db: genesis.db.clone(), feed_key: genesis.feed_key.clone(), seal, genesis,
        };
        self.observations.push((keeper, at_us, evidence));
        self.changed.notify_waiters();
    }

    /// The storage domain of `scope`'s pool as its forwarded geneses name it
    /// (R88), or `None` if none was forwarded or two disagree (fail closed).
    pub(crate) fn pool_domain(
        &self, scope: &logkeeper_contract::Scope,
    ) -> Option<logkeeper_contract::DomainId> {
        let mut domains = self
            .observations
            .iter()
            .filter(|(_, _, evidence)| evidence.db.cell == scope.cell && evidence.db.pool == scope.pool)
            .map(|(_, _, evidence)| &evidence.genesis.domain);
        let first = domains.next()?.clone();
        domains.all(|domain| *domain == first).then_some(first)
    }

    pub(crate) fn changed(&self) -> Arc<Notify> {
        Arc::clone(&self.changed)
    }

    pub(crate) fn page(
        &mut self, stream: &AdvanceStream, keeper: KeeperId, cursor: Option<&OwnerCursor>,
        interval: &FeedKeyRange, limit: usize,
    ) -> Result<OwnerPage, OwnerReadError> {
        self.feed(stream, keeper).state.page(cursor, interval, limit)
    }

    pub(crate) fn position(
        &mut self, stream: &AdvanceStream, keeper: KeeperId,
    ) -> Result<OwnerCursor, OwnerReadError> {
        self.feed(stream, keeper).state.position()
    }

    fn feed(&mut self, stream: &AdvanceStream, keeper: KeeperId) -> &mut Feed {
        let feed = self.owners.entry((stream.clone(), keeper)).or_insert_with(|| {
            let mut state = OwnerStream::new(stream.clone(), keeper, keeper.0);
            assert!(state.begin_backfill(SourceIncarnation { keeper, incarnation: 1 }, 0, 0));
            Feed { state, seen: 0, sources: BTreeMap::new() }
        });
        for (keeper, at_us, evidence) in &self.observations[feed.seen..] {
            if evidence.db.cell != stream.scope.cell || evidence.db.pool != stream.scope.pool
                || !stream.range.contains(&evidence.feed_key)
            {
                continue;
            }
            let source = SourceIncarnation { keeper: *keeper, incarnation: 1 };
            let state = &mut feed.state;
            let seq = feed.sources.entry(source).or_insert_with(|| {
                assert!(state.begin_backfill(source, 0, 0));
                0
            });
            *seq += 1;
            feed.state.ingest(SourceAdvance {
                source, src_seq: *seq, accepted_at_us: *at_us, evidence: evidence.clone(),
            }).expect("valid fixture advance");
        }
        feed.seen = self.observations.len();
        feed
    }
}
