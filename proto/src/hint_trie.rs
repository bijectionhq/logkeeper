use bytes::Bytes;
use logkeeper_contract::{BoxFuture, Zone};

use crate::hint::{
    BucketMembers, BucketStep, BucketSummary, HINT_HASH_BITS, HintBucket, KeeperHint, LeafWrite,
    MAX_BUCKET_READS, bucket_step, hint_hash, hint_key, hint_members_key, leaf_write,
};
use crate::objects::{Condition, Objects, RegisterError};

/// CAS attempts on a leaf per round. Successful splits do not count.
const MEMBERS_ATTEMPTS: usize = 3;

/// Walk a zone's trie for `hash` from cached depth `start`. A missing or
/// undecodable leaf is empty. The read-only path uses a unit tag.
pub async fn walk_leaf<'a, T>(
    mut get: impl FnMut(String) -> BoxFuture<'a, Result<Option<(Bytes, T)>, RegisterError>>,
    cell: &str,
    zone: &Zone,
    hash: u64,
    start: u32,
) -> Result<(HintBucket, BucketMembers, Option<T>), RegisterError> {
    let mut bucket = HintBucket::of(hash, start);
    let mut descending = false;
    for _ in 0..MAX_BUCKET_READS {
        let (summary, tag) = match get(hint_members_key(cell, zone, bucket)).await? {
            Some((bytes, tag)) => (BucketSummary::decode(&bytes), Some(tag)),
            None => (None, None),
        };
        match bucket_step(hash, bucket, descending, summary.as_ref()) {
            BucketStep::Found | BucketStep::Empty => {
                let members = match summary {
                    Some(BucketSummary::Leaf(members)) => members,
                    _ => BucketMembers::default(),
                };
                return Ok((bucket, members, tag));
            }
            BucketStep::Read {
                bucket: next,
                descending: down,
            } => {
                bucket = next;
                descending = down;
            }
        }
    }
    Ok((bucket, BucketMembers::default(), None))
}

/// Change one keeper's membership by CAS. Publish both children before
/// the parent points to them. Children are created conditionally so a
/// losing splitter cannot overwrite a live child. Entries missing from
/// a child staged during a race return on their next renewal.
pub async fn join_leaf(
    objects: &dyn Objects,
    cell: &str,
    zone: &Zone,
    hash: u64,
    depth: &mut u32,
    change: impl Fn(BucketMembers) -> BucketMembers,
) -> Result<Option<HintBucket>, RegisterError> {
    let (mut lost, mut splits) = (0, 0);
    'rewrite: while lost < MEMBERS_ATTEMPTS && splits <= HINT_HASH_BITS {
        let (bucket, members, tag) = walk_leaf(
            |key| Box::pin(async move { objects.get(&key).await }),
            cell,
            zone,
            hash,
            *depth,
        )
        .await?;
        let summary = match leaf_write(bucket, change(members)) {
            LeafWrite::Leaf(members) => BucketSummary::Leaf(members),
            LeafWrite::Split { depth, children } => {
                for (child, members) in children {
                    let key = hint_members_key(cell, zone, child);
                    let bytes =
                        Bytes::from(BucketSummary::Leaf(members).bytes().ok_or_else(|| {
                            RegisterError::Failed("hint leaf exceeds wire bounds".into())
                        })?);
                    match objects.put_if(&key, bytes, Condition::Absent).await {
                        Ok(_) | Err(RegisterError::Lost) => {}
                        Err(RegisterError::Busy) => {
                            lost += 1;
                            continue 'rewrite;
                        }
                        Err(error) => return Err(error),
                    }
                }
                BucketSummary::Split { depth }
            }
        };
        let key = hint_members_key(cell, zone, bucket);
        let condition = tag.map_or(Condition::Absent, Condition::Matches);
        match (
            objects
                .put_if(
                    &key,
                    Bytes::from(summary.bytes().ok_or_else(|| {
                        RegisterError::Failed("hint summary exceeds wire bounds".into())
                    })?),
                    condition,
                )
                .await,
            summary,
        ) {
            (
                Ok(_),
                BucketSummary::Split {
                    depth: parent_depth,
                },
            ) => {
                splits += 1;
                *depth = parent_depth + 1;
            }
            (Ok(_), BucketSummary::Leaf(_)) => {
                *depth = bucket.depth();
                return Ok(Some(bucket));
            }
            (Err(RegisterError::Lost | RegisterError::Busy), _) => lost += 1,
            (Err(error), _) => return Err(error),
        }
    }
    Ok(None)
}

/// Store the separate per-keeper hint in the leaf's directory by CAS.
pub async fn put_hint(
    objects: &dyn Objects,
    cell: &str,
    bucket: HintBucket,
    hint: &KeeperHint,
) -> Result<(), RegisterError> {
    let key = hint_key(cell, bucket, hint);
    let bytes = Bytes::from(
        hint.bytes()
            .ok_or_else(|| RegisterError::Failed("hint exceeds wire bounds".into()))?,
    );
    for _ in 0..MEMBERS_ATTEMPTS {
        let condition = match objects.get(&key).await? {
            Some((_, tag)) => Condition::Matches(tag),
            None => Condition::Absent,
        };
        match objects.put_if(&key, bytes.clone(), condition).await {
            Ok(_) => return Ok(()),
            Err(RegisterError::Lost | RegisterError::Busy) => {}
            Err(error) => return Err(error),
        }
    }
    Err(RegisterError::Lost)
}

/// Join or renew a keeper's membership, then publish its individual hint.
pub async fn publish_hint(
    objects: &dyn Objects,
    cell: &str,
    hint: &KeeperHint,
    now_ms: u64,
    depth: &mut u32,
) -> Result<(), RegisterError> {
    let hash = hint_hash(hint.keeper);
    let written = join_leaf(objects, cell, &hint.zone, hash, depth, |members| {
        members.join(hint, now_ms)
    })
    .await?;
    let bucket = written.unwrap_or_else(|| HintBucket::of(hash, *depth));
    put_hint(objects, cell, bucket, hint).await
}
