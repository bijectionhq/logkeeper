use logkeeper_contract::{
    AdvanceInterval, AdvancePage, Advances, BoxFuture, KeeperId, MAX_ADVANCE_INTERVALS, MAX_ADVANCES,
    PoolFeed, ReadResult, Refusal, Scope,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};

use super::{Log, refusal_error};

impl PoolFeed for Log {
    fn advances<'a>(
        &'a self,
        keeper: KeeperId,
        scope: &'a Scope,
        intervals: &'a [AdvanceInterval],
        limit: usize,
    ) -> BoxFuture<'a, ReadResult<Advances>> {
        Box::pin(async move {
            if self.heads.cell != scope.cell || self.heads.pool != scope.pool || scope.pool.is_reserved() {
                return Err(Refusal::NotInScope);
            }
            if intervals.is_empty() || intervals.len() > MAX_ADVANCE_INTERVALS as usize
                || intervals.iter().any(|interval| !interval.range.valid())
            {
                return Err(Refusal::InvalidBasis);
            }
            let limit = limit.min(MAX_ADVANCES as usize);
            let request = SegRequest::Advances { scope: scope.clone(), intervals: intervals.to_vec(), limit: limit as u32 };
            let answer = match self.call(keeper, request).await.map_err(|_| Refusal::Unreachable)? {
                SegReply::Advances(answer) => answer,
                SegReply::Refused(SegRefusal::CursorExpired { interval, floor }) => {
                    let valid = intervals.get(interval as usize).is_some_and(|request| {
                        floor.scope == *scope && floor.range == request.range
                    });
                    return Err(if valid { Refusal::CursorExpired { interval, floor } } else { Refusal::Corrupted });
                }
                SegReply::Refused(refusal) => return Err(refusal_error(refusal)),
                _ => return Err(Refusal::Corrupted),
            };
            if answer.pages.len() != intervals.len() || !answer.pages.iter().zip(intervals)
                .all(|(page, interval)| page_verifies(page, keeper, scope, interval, limit))
            {
                return Err(Refusal::Corrupted);
            }
            Ok(answer)
        })
    }
}

fn page_verifies(
    page: &AdvancePage,
    keeper: KeeperId,
    scope: &Scope,
    interval: &AdvanceInterval,
    limit: usize,
) -> bool {
    let next = &page.next;
    if page.entries.len() > limit || next.scope != *scope || next.range != interval.range
        || interval.cursor.as_ref().is_some_and(|cursor| {
            next.generation != cursor.generation || cursor.scope != *scope
                || !cursor.range.valid() || !cursor.range.covers(&interval.range)
        })
    {
        return false;
    }
    let mut last = interval.cursor.as_ref().map_or(0, |cursor| cursor.sequence);
    for entry in &page.entries {
        if entry.sequence <= last || !interval.range.contains(&entry.feed_key) || !entry.verifies(keeper, scope) {
            return false;
        }
        last = entry.sequence;
    }
    next.sequence >= last && ((page.entries.is_empty() && limit != 0) || next.sequence == last)
}
