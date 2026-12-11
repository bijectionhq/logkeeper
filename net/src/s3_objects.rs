use aws_sdk_s3::Client;
use aws_sdk_s3::config::SharedHttpClient;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;
use logkeeper_contract::BoxFuture;

use logkeeper_proto::{Condition, ConditionalObjects, Objects, RegisterError, Tag, TaggedObject};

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
            let request = self
                .client
                .put_object()
                .bucket(&self.bucket)
                .key(key)
                .body(ByteStream::from(bytes));
            let request = match condition {
                Condition::Absent => request.if_none_match("*"),
                Condition::Matches(tag) => request.if_match(tag.0),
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
}

impl ConditionalObjects for S3Objects {
    fn get_if_changed<'a>(
        &'a self,
        key: &'a str,
        known: Option<&'a Tag>,
    ) -> BoxFuture<'a, Result<TaggedObject, RegisterError>> {
        Box::pin(async move {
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
                Err(error) => Err(match classify(error) {
                    // A read changes nothing: an unknown outcome is a retry.
                    RegisterError::Ambiguous => RegisterError::Busy,
                    other => other,
                }),
            }
        })
    }
}
