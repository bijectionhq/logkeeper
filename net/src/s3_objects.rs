use std::fmt;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::SharedHttpClient;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::operation::list_objects_v2::ListObjectsV2Error;
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;
use logkeeper_contract::BoxFuture;

use logkeeper_proto::{Bucket, Condition, Objects, RegisterError, Tag, TaggedObject, Versioning};

const MAX_KEY_BYTES: usize = 1024;
const LIST_PAGE_LIMIT: usize = 1000;

/// Opaque S3 continuation token for the same bucket and prefix.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Continuation(String);

impl Continuation {
    pub fn new(token: impl Into<String>) -> Result<Self, ListError> {
        let token = token.into();
        if token.trim().is_empty() {
            return Err(ListError::InvalidContinuation);
        }
        Ok(Self(token))
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// A listed key and the metadata supplied by S3.
#[derive(Debug)]
pub struct ListedObject {
    pub key: String,
    pub size: Option<i64>,
    pub e_tag: Option<String>,
}

/// One S3 listing page. Pass `next` back with the same bucket and prefix to continue.
#[derive(Debug)]
pub struct Page {
    pub keys_with_metadata: Vec<ListedObject>,
    pub next: Option<Continuation>,
}

#[derive(Debug)]
pub enum ListError {
    InvalidBucket,
    InvalidPrefix,
    InvalidLimit,
    InvalidContinuation,
    InvalidKey,
    PageLimitExceeded,
    MissingTruncationStatus,
    TruncatedWithoutContinuation,
    Request(Box<SdkError<ListObjectsV2Error>>),
}

impl fmt::Display for ListError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidBucket => "an S3 bucket is required",
            Self::InvalidPrefix => "object prefix exceeds the S3 key limit",
            Self::InvalidLimit => "S3 listing limit must be between 1 and 1000",
            Self::InvalidContinuation => "S3 continuation token is blank",
            Self::InvalidKey => "S3 listing returned an invalid key for the requested prefix",
            Self::PageLimitExceeded => "S3 listing exceeded the requested page limit",
            Self::MissingTruncationStatus => "S3 listing did not report whether it was truncated",
            Self::TruncatedWithoutContinuation => "truncated S3 listing did not advance",
            Self::Request(error) => return fmt::Display::fmt(error, f),
        };
        f.write_str(message)
    }
}

impl std::error::Error for ListError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Request(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// List one bounded page of S3 objects. An empty prefix lists from the bucket root.
pub async fn list_page(
    client: &Client,
    bucket: &str,
    prefix: &str,
    after: Option<Continuation>,
    limit: usize,
) -> Result<Page, ListError> {
    if bucket.trim().is_empty() {
        return Err(ListError::InvalidBucket);
    }
    if prefix.len() > MAX_KEY_BYTES {
        return Err(ListError::InvalidPrefix);
    }
    if !(1..=LIST_PAGE_LIMIT).contains(&limit) {
        return Err(ListError::InvalidLimit);
    }

    let after = after.map(Continuation::into_string);
    let page = client
        .list_objects_v2()
        .bucket(bucket)
        .set_prefix((!prefix.is_empty()).then(|| prefix.to_owned()))
        .max_keys(limit as i32)
        .set_continuation_token(after.clone())
        .send()
        .await
        .map_err(|error| ListError::Request(Box::new(error)))?;
    let next = match page.is_truncated() {
        Some(false) => None,
        Some(true) => Some(
            page.next_continuation_token()
                .filter(|next| Some(*next) != after.as_deref())
                .and_then(|next| Continuation::new(next).ok())
                .ok_or(ListError::TruncatedWithoutContinuation)?,
        ),
        None => return Err(ListError::MissingTruncationStatus),
    };
    if page.contents().len() > limit {
        return Err(ListError::PageLimitExceeded);
    }
    let keys_with_metadata = page
        .contents()
        .iter()
        .map(|object| {
            let key = object
                .key()
                .filter(|key| valid_key_length(key) && key.starts_with(prefix))
                .ok_or(ListError::InvalidKey)?;
            Ok(ListedObject {
                key: key.to_owned(),
                size: object.size(),
                e_tag: object.e_tag().map(str::to_owned),
            })
        })
        .collect::<Result<_, ListError>>()?;
    Ok(Page {
        keys_with_metadata,
        next,
    })
}

/// S3 objects with tagged reads and conditional writes through [`Objects`].
///
/// [`Objects::get`] returns the bytes and ETag, and [`Objects::put_if`]
/// supports both create-only writes and replacement by ETag.
#[derive(Clone, Debug)]
pub struct S3Objects {
    client: Client,
    bucket: String,
}

impl S3Objects {
    pub fn new(client: Client, bucket: impl Into<String>) -> Self {
        Self {
            client,
            bucket: bucket.into(),
        }
    }

    /// Use the ambient AWS configuration (region, credentials) over the
    /// embedding process's HTTP transport `http`, which also carries the
    /// credential providers' calls. Logkeeper links no HTTP client of its own.
    pub async fn from_env(bucket: impl Into<String>, http: SharedHttpClient) -> Self {
        let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .http_client(http)
            .load()
            .await;
        Self::new(Client::new(&config), bucket)
    }

    /// Use the ambient AWS configuration over the AWS SDK's own HTTPS client
    /// (feature `default-https`, for the keeper binary only).
    #[cfg(feature = "default-https")]
    pub async fn from_env_default_https(bucket: impl Into<String>) -> Self {
        let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        Self::new(Client::new(&config), bucket)
    }

    /// Delete only the object with the supplied ETag. S3 returns
    /// [`RegisterError::Lost`] for a failed precondition.
    pub async fn delete_if_match(&self, key: &str, tag: &Tag) -> Result<(), RegisterError> {
        validate_key(key)?;
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .if_match(match_tag(tag)?)
            .send()
            .await
            .map_err(classify)?;
        Ok(())
    }
}

fn valid_key_length(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_BYTES
}

fn validate_key(key: &str) -> Result<(), RegisterError> {
    if !valid_key_length(key) {
        return Err(RegisterError::Failed("invalid S3 object key length".into()));
    }
    Ok(())
}

fn match_tag(tag: &Tag) -> Result<&str, RegisterError> {
    let tag = tag.0.as_str();
    if tag.trim().is_empty() || tag.trim() == "*" {
        return Err(RegisterError::Failed("an object ETag is required".into()));
    }
    Ok(tag)
}

fn classify<E: std::error::Error + Send + Sync + 'static>(
    error: SdkError<E, aws_sdk_s3::config::http::HttpResponse>,
) -> RegisterError {
    let status = error.raw_response().map(|r| r.status().as_u16());
    match (&error, status) {
        (_, Some(412)) => RegisterError::Lost,
        // 409 ConditionalRequestConflict: a concurrent conditional write
        // is in flight; nothing happened here.
        (_, Some(409)) | (_, Some(503)) | (_, Some(429)) => RegisterError::Busy,
        (SdkError::TimeoutError(_), _)
        | (SdkError::DispatchFailure(_), _)
        | (SdkError::ResponseError(_), _) => RegisterError::Ambiguous,
        (_, Some(code)) if code >= 500 => RegisterError::Ambiguous,
        _ => RegisterError::Failed(error.to_string()),
    }
}

fn classify_read<E: std::error::Error + Send + Sync + 'static>(
    error: SdkError<E, aws_sdk_s3::config::http::HttpResponse>,
) -> RegisterError {
    match classify(error) {
        // A read changes nothing. A transport failure can be retried.
        RegisterError::Ambiguous => RegisterError::Busy,
        other => other,
    }
}

impl Objects for S3Objects {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        Box::pin(async move {
            match self.get_if_changed(key, None).await? {
                TaggedObject::Changed(bytes, tag) => Ok(Some((bytes, tag))),
                TaggedObject::Missing => Ok(None),
                TaggedObject::Unchanged => Err(RegisterError::Failed(
                    "unconditional GET returned 304".into(),
                )),
            }
        })
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            validate_key(key)?;
            let request = self
                .client
                .put_object()
                .bucket(&self.bucket)
                .key(key)
                .body(ByteStream::from(bytes));
            let request = match condition {
                Condition::Absent => request.if_none_match("*"),
                Condition::Matches(tag) => request.if_match(match_tag(&tag)?),
            };
            match request.send().await {
                Ok(output) => output
                    .e_tag()
                    .filter(|tag| !tag.is_empty())
                    .map(|tag| Tag(tag.to_owned()))
                    .ok_or(RegisterError::Ambiguous),
                Err(error) => Err(classify(error)),
            }
        })
    }
    fn get_if_changed<'a>(
        &'a self,
        key: &'a str,
        known: Option<&'a Tag>,
    ) -> BoxFuture<'a, Result<TaggedObject, RegisterError>> {
        Box::pin(async move {
            validate_key(key)?;
            let request = self.client.get_object().bucket(&self.bucket).key(key);
            let request = match known {
                Some(tag) => request.if_none_match(tag.0.as_str()),
                None => request,
            };
            match request.send().await {
                Ok(output) => {
                    let tag = output
                        .e_tag()
                        .filter(|tag| !tag.is_empty())
                        .map(|tag| Tag(tag.to_owned()))
                        .ok_or_else(|| {
                            RegisterError::Failed("object response lacks an ETag".into())
                        })?;
                    let body = output
                        .body
                        .collect()
                        .await
                        .map_err(|e| RegisterError::Failed(e.to_string()))?;
                    Ok(TaggedObject::Changed(body.into_bytes(), tag))
                }
                Err(SdkError::ServiceError(service)) if service.err().is_no_such_key() => {
                    Ok(TaggedObject::Missing)
                }
                Err(error) if error.raw_response().map(|r| r.status().as_u16()) == Some(404) => {
                    Ok(TaggedObject::Missing)
                }
                Err(error) if error.raw_response().map(|r| r.status().as_u16()) == Some(304) => {
                    Ok(TaggedObject::Unchanged)
                }
                Err(error) => Err(classify_read(error)),
            }
        })
    }
}

impl Bucket for S3Objects {
    fn name(&self) -> &str {
        &self.bucket
    }

    fn versioning(&self) -> BoxFuture<'_, Result<Versioning, RegisterError>> {
        Box::pin(async move {
            let versioning = self
                .client
                .get_bucket_versioning()
                .bucket(&self.bucket)
                .send()
                .await
                .map_err(classify)?;
            // A suspended bucket still retains old object versions.
            Ok(
                if versioning.status().is_some() || versioning.mfa_delete().is_some() {
                    Versioning::Versioned
                } else {
                    Versioning::Unversioned
                },
            )
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), RegisterError>> {
        Box::pin(async move {
            validate_key(key)?;
            // S3 treats deleting a missing key as success. A missing bucket
            // must still fail because custody depends on both media.
            self.client
                .delete_object()
                .bucket(&self.bucket)
                .key(key)
                .send()
                .await
                .map_err(classify)?;
            Ok(())
        })
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<String>, RegisterError>> {
        Box::pin(async move {
            if !prefix.ends_with('/') {
                return Err(RegisterError::Failed(format!(
                    "invalid object prefix {prefix:?}"
                )));
            }
            let mut keys = Vec::new();
            let mut continuation = None;
            loop {
                let page = list_page(
                    &self.client,
                    &self.bucket,
                    prefix,
                    continuation,
                    LIST_PAGE_LIMIT,
                )
                .await
                .map_err(|error| match error {
                    ListError::Request(error) => classify_read(*error),
                    error => RegisterError::Failed(error.to_string()),
                })?;
                keys.extend(page.keys_with_metadata.into_iter().map(|object| object.key));
                continuation = page.next;
                if continuation.is_none() {
                    return Ok(keys);
                }
            }
        })
    }
}
