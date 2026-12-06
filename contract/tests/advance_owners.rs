use logkeeper_contract::{AdvanceStream, CellId, FeedKey, FeedKeyRange, KeeperId, PoolId, Scope};

fn stream(cell: &str, pool: &str, range: FeedKeyRange) -> AdvanceStream {
    AdvanceStream {
        scope: Scope {
            cell: CellId::new(cell).unwrap(),
            pool: PoolId::new(pool).unwrap(),
        },
        range,
    }
}

#[test]
fn owner_ranking_is_independent_of_membership_order_and_duplicates() {
    let stream = stream("cell", "pool", FeedKeyRange::default());
    let members: Vec<_> = (1..=16).map(KeeperId).collect();
    let expected = [KeeperId(1), KeeperId(15), KeeperId(7)];
    assert_eq!(stream.owners(&members), expected);

    let mut reordered = members.clone();
    reordered.reverse();
    reordered.extend(members);
    assert_eq!(stream.owners(&reordered), expected);
}

#[test]
fn owner_ranking_uses_both_range_endpoints_and_the_full_scope() {
    let members: Vec<_> = (1..=16).map(KeeperId).collect();
    let boundary = FeedKey::new(b"m".as_slice()).unwrap();
    let left = FeedKeyRange { start: FeedKey::default(), end: Some(boundary.clone()) };
    let right = FeedKeyRange { start: boundary, end: None };

    assert_eq!(stream("cell", "pool", left).owners(&members), [KeeperId(14), KeeperId(8), KeeperId(10)]);
    assert_eq!(stream("cell", "pool", right).owners(&members), [KeeperId(3), KeeperId(9), KeeperId(16)]);
    assert_eq!(
        stream("cell", "other", FeedKeyRange::default()).owners(&members),
        [KeeperId(11), KeeperId(2), KeeperId(1)],
    );
    assert_eq!(
        stream("other", "pool", FeedKeyRange::default()).owners(&members),
        [KeeperId(16), KeeperId(7), KeeperId(15)],
    );
}

#[test]
fn owner_ranking_selects_only_available_members() {
    let stream = stream("cell", "pool", FeedKeyRange::default());
    assert!(stream.owners(&[]).is_empty());
    assert_eq!(stream.owners(&[KeeperId(7), KeeperId(7), KeeperId(15)]), [KeeperId(15), KeeperId(7)]);
}
