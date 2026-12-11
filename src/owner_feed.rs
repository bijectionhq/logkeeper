use logkeeper_contract::{
    AdvanceStream, BoxFuture, FeedKeyRange, KeeperId, MAX_ADVANCES, OwnerCursor, OwnerPage,
    OwnerReadError,
};

/// Poll the ranked owners from a cached membership snapshot. Transport failure
/// cannot establish that an owner has expired the cursor. Remove departed
/// owners from the snapshot before asking the remaining owners to agree.
pub async fn read_advance_owners<'a>(
    stream: &AdvanceStream,
    owners: &[KeeperId],
    interval: &FeedKeyRange,
    cursor: Option<&'a OwnerCursor>,
    limit: usize,
    mut read: impl FnMut(
        KeeperId,
        Option<&'a OwnerCursor>,
        usize,
    ) -> BoxFuture<'a, Result<OwnerPage, OwnerReadError>>,
) -> Result<OwnerPage, OwnerReadError> {
    if owners.len() > 3
        || owners
            .iter()
            .enumerate()
            .any(|(i, owner)| owners[..i].contains(owner))
        || !stream.valid()
        || !interval.valid()
        || !stream.range.covers(interval)
        || cursor.is_some_and(|cursor| {
            cursor.stream.scope != stream.scope
                || !cursor.stream.valid()
                || !cursor.stream.range.covers(&stream.range)
        })
    {
        return Err(OwnerReadError::Invalid);
    }

    let preferred = cursor
        .map(|cursor| cursor.owner)
        .filter(|owner| owners.contains(owner));
    let candidates = preferred.into_iter().chain(
        owners
            .iter()
            .copied()
            .filter(|owner| Some(*owner) != preferred),
    );
    let limit = limit.min(MAX_ADVANCES as usize);
    let mut floor = None;
    let mut incomplete = None;
    for owner in candidates {
        match read(owner, cursor, limit).await {
            Ok(page) if page_verifies(&page, owner, stream, interval, cursor, limit) => {
                return Ok(page);
            }
            Ok(_) | Err(OwnerReadError::Invalid) => return Err(OwnerReadError::Invalid),
            Err(OwnerReadError::CursorExpired { floor: found }) => {
                if found.owner != owner
                    || found.stream != *stream
                    || cursor.is_some_and(|before| {
                        before.owner == owner
                            && before.stream == *stream
                            && before.generation == found.generation
                            && found.seq <= before.seq
                    })
                {
                    return Err(OwnerReadError::Invalid);
                }
                floor.get_or_insert(found);
            }
            Err(OwnerReadError::Busy) => incomplete = Some(OwnerReadError::Busy),
            Err(OwnerReadError::Unavailable) => {
                incomplete.get_or_insert(OwnerReadError::Unavailable);
            }
        }
    }
    Err(incomplete
        .or_else(|| floor.map(|floor| OwnerReadError::CursorExpired { floor }))
        .unwrap_or(OwnerReadError::Unavailable))
}

fn page_verifies(
    page: &OwnerPage,
    owner: KeeperId,
    stream: &AdvanceStream,
    interval: &FeedKeyRange,
    cursor: Option<&OwnerCursor>,
    limit: usize,
) -> bool {
    if page.next.owner != owner || page.next.stream != *stream || page.entries.len() > limit {
        return false;
    }
    if !page.successors.is_empty()
        && (limit == 0
            || page.successors.len() > 2
            || page.successors.iter().any(|cursor| {
                cursor.seq != 0
                    || cursor.stream.birth <= stream.birth
                    || cursor.stream.scope != stream.scope
                    || !cursor.stream.valid()
            }))
    {
        return false;
    }
    let before = cursor.filter(|cursor| {
        cursor.owner == owner
            && cursor.stream == *stream
            && cursor.generation == page.next.generation
    });
    let mut last = before.map_or(0, |cursor| cursor.seq);
    if limit == 0 && before.is_some_and(|cursor| page.next.seq != cursor.seq) {
        return false;
    }
    for entry in &page.entries {
        let advance = &entry.advance;
        if entry.seq <= last
            || advance.src_seq == 0
            || !interval.contains(&advance.evidence.feed_key)
            || !advance
                .evidence
                .verifies(advance.source.keeper, &stream.scope)
        {
            return false;
        }
        last = entry.seq;
    }
    page.next.seq >= last && (page.entries.is_empty() || page.next.seq == last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::{CellId, PoolId, Scope};

    const A: KeeperId = KeeperId(1);
    const B: KeeperId = KeeperId(2);
    const C: KeeperId = KeeperId(3);

    fn stream() -> AdvanceStream {
        AdvanceStream {
            scope: Scope {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
            },
            birth: 1,
            range: FeedKeyRange::default(),
        }
    }

    fn cursor(owner: KeeperId, seq: u64) -> OwnerCursor {
        OwnerCursor {
            owner,
            generation: owner.0,
            seq,
            stream: stream(),
        }
    }

    fn expired(owner: KeeperId) -> Result<OwnerPage, OwnerReadError> {
        Err(OwnerReadError::CursorExpired {
            floor: cursor(owner, 25),
        })
    }

    fn empty(owner: KeeperId, seq: u64) -> Result<OwnerPage, OwnerReadError> {
        Ok(OwnerPage {
            entries: Vec::new(),
            next: cursor(owner, seq),
            complete_through: Some(12),
            successors: Vec::new(),
        })
    }

    async fn poll(
        saved: &OwnerCursor,
        replies: Vec<(KeeperId, Result<OwnerPage, OwnerReadError>)>,
    ) -> Result<OwnerPage, OwnerReadError> {
        let stream = stream();
        let mut replies = replies.into_iter();
        let result = read_advance_owners(
            &stream,
            &[A, B, C],
            &stream.range,
            Some(saved),
            1,
            |owner, seen, limit| {
                assert_eq!(seen, Some(saved), "every owner receives the same cursor");
                assert_eq!(limit, 1);
                let (expected, reply) = replies.next().expect("unexpected owner call");
                assert_eq!(owner, expected);
                Box::pin(async move { reply })
            },
        )
        .await;
        assert!(replies.next().is_none());
        result
    }

    #[tokio::test]
    async fn preferred_owner_serves_one_call_and_failover_keeps_the_same_cursor() {
        let saved = cursor(B, 20);
        assert_eq!(poll(&saved, vec![(B, empty(B, 20))]).await, empty(B, 20));
        assert_eq!(
            poll(
                &saved,
                vec![(B, Err(OwnerReadError::Busy)), (A, empty(A, 3))]
            )
            .await,
            empty(A, 3)
        );
        assert_eq!(
            poll(&saved, vec![(B, expired(B)), (A, empty(A, 3))]).await,
            empty(A, 3)
        );
    }

    #[tokio::test]
    async fn expiry_requires_every_live_owner_to_confirm() {
        let saved = cursor(B, 20);
        assert_eq!(
            poll(
                &saved,
                vec![(B, expired(B)), (A, expired(A)), (C, expired(C))]
            )
            .await,
            expired(B)
        );
        for error in [OwnerReadError::Busy, OwnerReadError::Unavailable] {
            assert_eq!(
                poll(
                    &saved,
                    vec![(B, expired(B)), (A, Err(error.clone())), (C, expired(C))]
                )
                .await,
                Err(error)
            );
        }
    }

    #[tokio::test]
    async fn a_floor_from_another_stream_or_owner_cannot_authorize_reconciliation() {
        let saved = cursor(B, 20);
        assert_eq!(
            poll(&saved, vec![(B, expired(A))]).await,
            Err(OwnerReadError::Invalid)
        );
    }
}
