use logkeeper_contract::{
    AdvanceRouting, AdvanceStream, Scope, BoxFuture, FeedKeyRange, KeeperId, OwnerCursor, OwnerPage, OwnerReadError,
    PoolFeed, ReadResult, Refusal,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};

use crate::poll_advance_owners;

use super::Log;

impl PoolFeed for Log {
    fn advances<'a>(
        &'a self,
        stream: &'a AdvanceStream,
        view: u64,
        owners: &'a [KeeperId],
        cursor: Option<&'a OwnerCursor>,
        interval: &'a FeedKeyRange,
        limit: usize,
    ) -> BoxFuture<'a, ReadResult<OwnerPage>> {
        Box::pin(async move {
            self.check_advance_scope(stream)?;
            poll_advance_owners(stream, owners, interval, cursor, limit, |owner, cursor, limit| {
                Box::pin(async move {
                    let request = SegRequest::ReadAdvances {
                        stream: stream.clone(),
                        view,
                        cursor: cursor.cloned(),
                        interval: interval.clone(),
                        limit: limit as u32,
                    };
                    match self.call(owner, request).await {
                        Ok(SegReply::OwnerPage(page)) => Ok(page),
                        Ok(SegReply::Refused(SegRefusal::CursorExpired { floor })) => {
                            Err(OwnerReadError::CursorExpired { floor })
                        }
                        reply => Err(read_error(reply)),
                    }
                })
            }).await.map_err(refusal)
        })
    }

    fn advance_position<'a>(
        &'a self,
        stream: &'a AdvanceStream,
        view: u64,
        owners: &'a [KeeperId],
    ) -> BoxFuture<'a, ReadResult<OwnerCursor>> {
        Box::pin(async move {
            self.check_advance_scope(stream)?;
            poll_advance_owners(stream, owners, &stream.range, None, 1, |owner, _, _| {
                Box::pin(async move {
                    let request = SegRequest::AdvancePosition { stream: stream.clone(), view };
                    match self.call(owner, request).await {
                        Ok(SegReply::AdvancePosition(next)) => Ok(OwnerPage {
                            entries: Vec::new(), next, complete_through: None, successors: Vec::new(),
                        }),
                        reply => Err(read_error(reply)),
                    }
                })
            }).await.map(|page| page.next).map_err(refusal)
        })
    }
}

impl Log {
    /// Discover only the keeper ranges intersecting the selection and the
    /// held predecessor cursors the client still has to drain.
    pub async fn advance_routes(&self, interval: &FeedKeyRange, held: &[AdvanceStream]) -> ReadResult<AdvanceRouting> {
        let scope = Scope { cell: self.heads.cell.clone(), pool: self.heads.pool.clone() };
        let request = SegRequest::AdvanceRoutes { scope, interval: interval.clone(), held: held.to_vec() };
        let seeds: Vec<_> = self.segments.io.keepers.lock().candidates.iter().take(3)
            .map(|candidate| candidate.member.keeper).collect();
        let mut failure = OwnerReadError::Unavailable;
        for keeper in seeds {
            match self.call(keeper, request.clone()).await {
                Ok(SegReply::AdvanceRoutes(routes)) => return Ok(routes),
                reply => match read_error(reply) {
                    OwnerReadError::Busy => failure = OwnerReadError::Busy,
                    OwnerReadError::Invalid => return Err(Refusal::Corrupted),
                    _ => {}
                }
            }
        }
        Err(refusal(failure))
    }

    fn check_advance_scope(&self, stream: &AdvanceStream) -> ReadResult<()> {
        if self.heads.cell != stream.scope.cell || self.heads.pool != stream.scope.pool
            || stream.scope.pool.is_reserved()
        {
            return Err(Refusal::NotInScope);
        }
        Ok(())
    }
}

fn read_error(reply: Result<SegReply, crate::PortError>) -> OwnerReadError {
    match reply {
        Ok(SegReply::Refused(SegRefusal::Unavailable)) => OwnerReadError::Busy,
        Err(_) => OwnerReadError::Unavailable,
        _ => OwnerReadError::Invalid,
    }
}

fn refusal(error: OwnerReadError) -> Refusal {
    match error {
        OwnerReadError::Busy => Refusal::Busy,
        OwnerReadError::Unavailable => Refusal::Unreachable,
        OwnerReadError::Invalid => Refusal::Corrupted,
        OwnerReadError::CursorExpired { floor } => Refusal::CursorExpired { floor },
    }
}
