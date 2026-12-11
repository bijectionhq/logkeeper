use bytes::Bytes;
use logkeeper_contract::BoxFuture;

/// The opaque version tag of a stored object (an S3 ETag).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Tag(pub String);

/// The condition of a put.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Condition {
    /// `If-None-Match: *`.
    Absent,
    /// `If-Match: <tag>`.
    Matches(Tag),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegisterError {
    /// The condition failed (`412`): another write won.
    Lost,
    /// Throttled (`SlowDown`, `503`): nothing happened; retry later.
    Busy,
    /// The outcome is unknown (a timeout or a dropped connection): the put
    /// may have taken effect. Re-read the register to resolve the outcome.
    Ambiguous,
    /// Anything else, definite.
    Failed(String),
}

/// Strongly consistent reads and conditional writes of tagged objects.
pub trait Objects: Send + Sync {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>>;

    /// A failed condition returns `Lost`. An ambiguous write may have taken
    /// effect and must be resolved by a read before assuming its outcome.
    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>>;

    /// A tag match can skip a download on stores with conditional GET.
    fn get_if_changed<'a>(
        &'a self,
        key: &'a str,
        known: Option<&'a Tag>,
    ) -> BoxFuture<'a, Result<TaggedObject, RegisterError>> {
        Box::pin(async move {
            Ok(match self.get(key).await? {
                Some((_, tag)) if known == Some(&tag) => TaggedObject::Unchanged,
                Some((bytes, tag)) => TaggedObject::Changed(bytes, tag),
                None => TaggedObject::Missing,
            })
        })
    }
}

/// The result of a conditional object read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaggedObject {
    Missing,
    Unchanged,
    Changed(Bytes, Tag),
}
