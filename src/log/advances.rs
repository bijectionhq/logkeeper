use logkeeper_proto::{OwnerRefusal, OwnerReply, OwnerRequest};
use std::time::Duration;

use logkeeper_contract::{
    AdvanceReplayPage, AdvanceReplayPoint, AdvanceRouting, AdvanceStream, AdvanceVector, BoxFuture,
    FeedKeyRange, HeldAdvance, KeeperId, MAX_ADVANCE_HOLD_MS, MAX_ADVANCES, OwnerCursor, OwnerPage,
    OwnerReadError, PoolFeed, ReadResult, Refusal, Scope,
};
use logkeeper_proto::{OwnerHold, SegRefusal, SegReply, SegRequest};

use crate::read_advance_owners;

use super::{Log, refusal_error};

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
        Box::pin(self.advances_from(stream, view, owners, cursor, None, interval, limit))
    }

    fn advance_position<'a>(
        &'a self,
        stream: &'a AdvanceStream,
        view: u64,
        owners: &'a [KeeperId],
    ) -> BoxFuture<'a, ReadResult<OwnerCursor>> {
        Box::pin(async move {
            self.check_advance_scope(stream)?;
            let scope = Refused::default();
            read_advance_owners(stream, owners, &stream.range, None, 1, |owner, _, _| {
                let scope = scope.clone();
                Box::pin(async move {
                    let request = SegRequest::Owner(OwnerRequest::Tail {
                        stream: stream.clone(),
                        epoch: view,
                        hold: None,
                    });
                    match self.call(owner, request).await {
                        Ok(SegReply::Owner(OwnerReply::Tail(next))) => Ok(OwnerPage {
                            entries: Vec::new(),
                            next,
                            complete_through: None,
                            successors: Vec::new(),
                        }),
                        reply => Err(scope.read_error(reply)),
                    }
                })
            })
            .await
            .map(|page| page.next)
            .map_err(|error| scope.refusal(error))
        })
    }

    fn await_advance<'a>(
        &'a self,
        view: u64,
        cursor: &'a OwnerCursor,
        bound: Duration,
    ) -> BoxFuture<'a, ReadResult<HeldAdvance>> {
        Box::pin(async move {
            self.check_advance_scope(&cursor.stream)?;
            let deadline = tokio::time::Instant::now() + bound;
            // One held read per keeper bound; a longer bound chains them.
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let hold_ms = u32::try_from(remaining.as_millis())
                    .unwrap_or(u32::MAX)
                    .min(MAX_ADVANCE_HOLD_MS);
                let request = SegRequest::Owner(OwnerRequest::Tail {
                    stream: cursor.stream.clone(),
                    epoch: view,
                    hold: Some(OwnerHold::after(cursor, hold_ms)),
                });
                let hold = Duration::from_millis(u64::from(hold_ms));
                match self.call_held(cursor.owner, request, hold).await {
                    Ok(SegReply::Owner(OwnerReply::Tail(tail)))
                        if tail.stream == cursor.stream
                            && tail.owner == cursor.owner
                            && (tail.generation != cursor.generation || tail.seq >= cursor.seq) =>
                    {
                        return Ok(HeldAdvance::Advanced { tail });
                    }
                    Ok(SegReply::Owner(OwnerReply::Elapsed)) => {
                        if hold_ms == 0 || tokio::time::Instant::now() >= deadline {
                            return Ok(HeldAdvance::Elapsed);
                        }
                    }
                    // R88: the owner serves another pool's feed only to that
                    // pool's storage domain; its `NotInScope` is the answer.
                    reply => return Err(answer(reply)),
                }
            }
        })
    }
}

impl Log {
    /// Discover only the keeper ranges intersecting the selection and the
    /// held predecessor cursors the client still has to drain.
    pub async fn advance_routes(
        &self,
        interval: &FeedKeyRange,
        held: &[AdvanceStream],
    ) -> ReadResult<AdvanceRouting> {
        let scope = Scope {
            cell: self.heads.cell.clone(),
            pool: self.heads.pool.clone(),
        };
        let request = SegRequest::Owner(OwnerRequest::Routes {
            scope,
            interval: interval.clone(),
            held: held.to_vec(),
        });
        let seeds: Vec<_> = self
            .segments
            .io
            .keepers
            .lock()
            .candidates
            .iter()
            .take(3)
            .map(|candidate| candidate.member.keeper)
            .collect();
        let mut failure = OwnerReadError::Unavailable;
        for keeper in seeds {
            match self.call(keeper, request.clone()).await {
                Ok(SegReply::Owner(OwnerReply::Routes(routes))) => return Ok(routes),
                reply => {
                    // A keeper's own refusal (R88: `NotInScope` outside the
                    // pool's storage domain) is the answer, not corruption.
                    if let Some(refused) = keeper_refusal(&reply) {
                        return Err(refused);
                    }
                    match read_error(reply) {
                        OwnerReadError::Busy => failure = OwnerReadError::Busy,
                        OwnerReadError::Invalid => return Err(Refusal::Corrupted),
                        _ => {}
                    }
                }
            }
        }
        Err(refusal(failure))
    }

    pub async fn advances_from(
        &self,
        stream: &AdvanceStream,
        view: u64,
        owners: &[KeeperId],
        cursor: Option<&OwnerCursor>,
        delivered: Option<&AdvanceVector>,
        interval: &FeedKeyRange,
        limit: usize,
    ) -> ReadResult<OwnerPage> {
        self.check_advance_scope(stream)?;
        let scope = Refused::default();
        read_advance_owners(
            stream,
            owners,
            interval,
            cursor,
            limit,
            |owner, cursor, limit| {
                let scope = scope.clone();
                Box::pin(async move {
                    let request = SegRequest::Owner(OwnerRequest::Read {
                        stream: stream.clone(),
                        epoch: view,
                        cursor: cursor.cloned(),
                        delivered: delivered.cloned(),
                        interval: interval.clone(),
                        limit: limit as u32,
                    });
                    match self.call(owner, request).await {
                        // R88: every advance names this node's domain; an
                        // owner serving another domain's pool is corrupt.
                        Ok(SegReply::Owner(OwnerReply::Page(page)))
                            if page.entries.iter().all(|entry| {
                                entry.advance.evidence.genesis.domain == self.heads.domain
                            }) && delivered.is_none_or(|vector| {
                                page.entries.iter().all(|entry| {
                                    vector
                                        .get(&entry.advance.source)
                                        .is_none_or(|&before| entry.advance.src_seq > before)
                                })
                            }) =>
                        {
                            Ok(page)
                        }
                        Ok(SegReply::Refused(SegRefusal::Owner(OwnerRefusal::CursorExpired {
                            floor,
                        }))) => Err(OwnerReadError::CursorExpired { floor }),
                        reply => Err(scope.read_error(reply)),
                    }
                })
            },
        )
        .await
        .map_err(|error| scope.refusal(error))
    }

    pub async fn advance_replay_vector(&self, cursor: &OwnerCursor) -> ReadResult<AdvanceVector> {
        self.check_advance_scope(&cursor.stream)?;
        match self
            .call(
                cursor.owner,
                SegRequest::Owner(OwnerRequest::ReplayCursor {
                    cursor: cursor.clone(),
                }),
            )
            .await
        {
            Ok(SegReply::Owner(OwnerReply::ReplayCursor(vector))) => Ok(vector),
            Ok(SegReply::Refused(SegRefusal::NotFound)) => Err(Refusal::NotFound),
            Ok(SegReply::Refused(SegRefusal::Owner(OwnerRefusal::CursorExpired { floor })))
                if floor.stream == cursor.stream
                    && floor.owner == cursor.owner
                    && floor.generation == cursor.generation
                    && floor.seq > cursor.seq =>
            {
                Err(Refusal::CursorExpired { floor })
            }
            reply => Err(answer(reply)),
        }
    }

    pub async fn replay_advances(
        &self,
        stream: &AdvanceStream,
        view: u64,
        owners: &[KeeperId],
        interval: &FeedKeyRange,
        after: &AdvanceVector,
        through: &AdvanceVector,
        point: Option<AdvanceReplayPoint>,
        limit: usize,
    ) -> ReadResult<AdvanceReplayPage> {
        self.check_advance_scope(stream)?;
        let limit = limit.min(MAX_ADVANCES as usize);
        let mut expired = None;
        let mut unavailable = None;
        for &owner in owners {
            let request = SegRequest::Owner(OwnerRequest::Replay {
                stream: stream.clone(),
                epoch: view,
                interval: interval.clone(),
                after: after.clone(),
                through: through.clone(),
                point,
                limit: limit as u32,
            });
            match self.call(owner, request).await {
                Ok(SegReply::Owner(OwnerReply::ReplayPage(page))) => {
                    let mut prior = point;
                    if page.changes.len() > limit || page.more && page.changes.len() < limit {
                        return Err(Refusal::Corrupted);
                    }
                    for change in &page.changes {
                        let delivered = after.get(&change.point.source).copied().unwrap_or(0);
                        if !interval.contains(&change.feed_key)
                            || change.committed.0 == 0
                            || prior.is_some_and(|prior| prior >= change.point)
                            || change.point.sequence <= delivered
                            || through
                                .get(&change.point.source)
                                .is_none_or(|&upper| change.point.sequence > upper)
                        {
                            return Err(Refusal::Corrupted);
                        }
                        prior = Some(change.point);
                    }
                    return Ok(page);
                }
                Ok(SegReply::Refused(SegRefusal::Owner(OwnerRefusal::CursorExpired { floor })))
                    if floor.owner == owner && floor.stream == *stream =>
                {
                    expired.get_or_insert(floor);
                }
                reply => {
                    if let Some(refused) = keeper_refusal(&reply) {
                        return Err(refused);
                    }
                    match read_error(reply) {
                        OwnerReadError::Busy => unavailable = Some(Refusal::Busy),
                        OwnerReadError::Unavailable => {
                            unavailable.get_or_insert(Refusal::Unreachable);
                        }
                        _ => return Err(Refusal::Corrupted),
                    }
                }
            }
        }
        Err(unavailable
            .or_else(|| expired.map(|floor| Refusal::CursorExpired { floor }))
            .unwrap_or(Refusal::Unreachable))
    }

    /// R88 `Domain`: any data pool of this cell. A stream names no domain,
    /// so the owner decides it from this node's certificate (it serves
    /// another pool's feed only to that pool's domain), and every page entry
    /// is checked against this node's domain ([`Self::advances_from`]).
    fn check_advance_scope(&self, stream: &AdvanceStream) -> ReadResult<()> {
        if self.heads.cell != stream.scope.cell || stream.scope.pool.is_reserved() {
            return Err(Refusal::NotInScope);
        }
        Ok(())
    }
}

fn read_error(reply: Result<SegReply, crate::PortError>) -> OwnerReadError {
    match reply {
        Ok(SegReply::Refused(SegRefusal::Busy)) => OwnerReadError::Busy,
        Ok(SegReply::Refused(SegRefusal::PeerExpired | SegRefusal::Stopping)) | Err(_) => {
            OwnerReadError::Unavailable
        }
        _ => OwnerReadError::Invalid,
    }
}

/// A keeper's own refusal of an owner-feed request, as the caller's typed
/// refusal ([`refusal_error`], shared with every segment call): R88's
/// `NotInScope` outside the pool's storage domain, `NotFound`, and the rest.
/// `Malformed` is answered as the deterministic [`Refusal::Malformed`], not
/// through [`refusal_error`] (which makes it `Unreachable` for quorum calls):
/// the feed has one owner, so its `Malformed` is a judgement of the request,
/// and retrying it cannot succeed. `None` for the answers [`read_error`] classifies (`Busy`, an unavailable
/// keeper) and for `CursorExpired`, which every caller admits only after
/// checking its floor (an unchecked floor is `Corrupted`). `Corrupted` thus
/// means only a reply that fails its integrity checks, never a refusal.
fn keeper_refusal(reply: &Result<SegReply, crate::PortError>) -> Option<Refusal> {
    match reply {
        Ok(SegReply::Refused(
            SegRefusal::Busy | SegRefusal::PeerExpired | SegRefusal::Stopping | SegRefusal::Owner(_),
        )) => None,
        Ok(SegReply::Refused(SegRefusal::Malformed)) => Some(Refusal::Malformed),
        Ok(SegReply::Refused(refused)) => Some(refusal_error(refused.clone())),
        _ => None,
    }
}

/// The caller's refusal for an answer that is not the expected reply.
fn answer(reply: Result<SegReply, crate::PortError>) -> Refusal {
    keeper_refusal(&reply).unwrap_or_else(|| refusal(read_error(reply)))
}

/// The keeper refusal that ended an owner read. [`read_advance_owners`]
/// sees it as `Invalid`, which ends the read at once; the caller then
/// answers the keeper's refusal itself, not `Corrupted`.
#[derive(Clone, Default)]
struct Refused(std::sync::Arc<std::sync::Mutex<Option<Refusal>>>);

impl Refused {
    fn read_error(&self, reply: Result<SegReply, crate::PortError>) -> OwnerReadError {
        if let Some(refused) = keeper_refusal(&reply) {
            *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(refused);
        }
        read_error(reply)
    }

    fn refusal(&self, error: OwnerReadError) -> Refusal {
        let refused = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        match (error, refused) {
            (OwnerReadError::Invalid, Some(refused)) => refused,
            (error, _) => refusal(error),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// R88: a feed owner's `Malformed` is the deterministic
    /// `Refusal::Malformed`; the same answer from one member of a quorum call
    /// stays `Unreachable` (that member counts as unavailable), never
    /// `Malformed`.
    #[test]
    fn a_feed_malformed_is_definite_and_a_quorum_member_malformed_is_not() {
        let malformed = Ok(SegReply::Refused(SegRefusal::Malformed));
        assert_eq!(keeper_refusal(&malformed), Some(Refusal::Malformed));
        assert_eq!(answer(malformed), Refusal::Malformed);
        assert_eq!(refusal_error(SegRefusal::Malformed), Refusal::Unreachable);
    }
}
