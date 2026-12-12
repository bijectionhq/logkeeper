use aws_sdk_s3::Client;
use aws_sdk_s3::config::SharedHttpClient;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;
use logkeeper_contract::BoxFuture;

use logkeeper_proto::{Bucket, Condition, Objects, RegisterError, Tag, TaggedObject, Versioning};

const MAX_KEY_BYTES: usize = 1024;
const LIST_PAGE_LIMIT: i32 = 1000;

/// One S3 listing page. Pass `next` back with the same prefix to continue.
#[derive(Debug)]
pub struct ObjectPage {
    pub keys: Vec<String>,
    pub next: Option<String>,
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

    /// List one bounded page of keys with the given prefix.
    pub async fn list_prefix(
        &self,
        prefix: &str,
        page_token: Option<&str>,
    ) -> Result<ObjectPage, RegisterError> {
        if prefix.len() > MAX_KEY_BYTES {
            return Err(RegisterError::Failed(
                "object prefix exceeds the S3 key limit".into(),
            ));
        }
        let page = self
            .client
            .list_objects_v2()
            .bucket(&self.bucket)
            .prefix(prefix)
            .max_keys(LIST_PAGE_LIMIT)
            .set_continuation_token(page_token.map(str::to_owned))
            .send()
            .await
            .map_err(classify_read)?;
        if page.contents().len() > LIST_PAGE_LIMIT as usize {
            return Err(RegisterError::Failed(
                "object listing exceeded its page limit".into(),
            ));
        }
        let keys = page
            .contents()
            .iter()
            .map(|object| {
                let key = object
                    .key()
                    .filter(|key| key.starts_with(prefix))
                    .ok_or_else(|| {
                        RegisterError::Failed(format!("invalid object while listing {prefix:?}"))
                    })?;
                validate_key(key)?;
                Ok(key.to_owned())
            })
            .collect::<Result<_, RegisterError>>()?;
        let next = if page.is_truncated() == Some(true) {
            let token = page
                .next_continuation_token()
                .filter(|next| !next.is_empty() && Some(*next) != page_token)
                .ok_or_else(|| {
                    RegisterError::Failed(format!("listing {prefix:?} did not advance"))
                })?;
            Some(token.to_owned())
        } else {
            None
        };
        Ok(ObjectPage { keys, next })
    }
}

fn validate_key(key: &str) -> Result<(), RegisterError> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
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
                let page = self.list_prefix(prefix, continuation.as_deref()).await?;
                keys.extend(page.keys);
                continuation = page.next;
                if continuation.is_none() {
                    return Ok(keys);
                }
            }
        })
    }
}
