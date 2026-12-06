use std::{collections::{BTreeMap, HashMap}, sync::Arc};

use logkeeper_contract::{
    AdvanceStream, BatchSeal, FeedKeyRange, KeeperId, OwnerCursor, OwnerPage, OwnerReadError, SealAdvance,
    SegmentGenesis, SegmentId, SourceAdvance, SourceIncarnation,
};
use logkeeper_keeper::OwnerStream;

#[derive(Default)]
pub(crate) struct AdvanceFeeds {
    observations: Vec<(KeeperId, i64, SealAdvance)>,
    owners: HashMap<(AdvanceStream, KeeperId), Feed>,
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
