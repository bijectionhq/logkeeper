//! The S3 implementation of [`ObjectStore`] (bucket `logkeeper-archive-<region>`,
//! OS-L4). Create-only puts use `If-None-Match: *`; the bucket policy denies
//! any `PutObject` without it, so no role can overwrite an archive object.
//! Only keepers may delete (the collector runs in the keeper, R5).

use std::io;
use std::time::{Duration, SystemTime};

use aws_sdk_s3::Client;
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;
use journal_contract::BoxFuture;

use super::store::{ObjectStore, Put};

/// Retries of a conditional `PUT` that S3 answers `409
/// ConditionalRequestConflict` (a concurrent conditional write in flight).
const CONFLICT_RETRIES: u32 = 8;
const CONFLICT_BACKOFF: Duration = Duration::from_millis(50);

#[derive(Clone, Debug)]
pub struct S3Store {
    client: Client,
    bucket: String,
}

impl S3Store {
    pub fn new(client: Client, bucket: impl Into<String>) -> Self {
        Self {
            client,
            bucket: bucket.into(),
        }
    }

    /// A store using the ambient AWS configuration (instance role, region).
    pub async fn from_env(bucket: impl Into<String>) -> Self {
        let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        Self::new(Client::new(&config), bucket)
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }
}

fn status<E>(error: &SdkError<E, aws_sdk_s3::config::http::HttpResponse>) -> Option<u16> {
    error.raw_response().map(|response| response.status().as_u16())
}

fn other(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::other(error)
}

impl ObjectStore for S3Store {
    fn put_create_only(&self, key: &str, bytes: Bytes) -> BoxFuture<'_, io::Result<Put>> {
        let key = key.to_owned();
        Box::pin(async move {
            let mut attempt = 0;
            loop {
                let sent = self
                    .client
                    .put_object()
                    .bucket(&self.bucket)
                    .key(&key)
                    .if_none_match("*")
                    .body(ByteStream::from(bytes.clone()))
                    .send()
                    .await;
                match sent {
                    Ok(_) => return Ok(Put::Created),
                    Err(error) => match status(&error) {
                        Some(412) => return Ok(Put::Exists),
                        Some(409) if attempt < CONFLICT_RETRIES => {
                            attempt += 1;
                            tokio::time::sleep(CONFLICT_BACKOFF * attempt).await;
                        }
                        _ => return Err(other(error)),
                    },
                }
            }
        })
    }

    fn get(&self, key: &str) -> BoxFuture<'_, io::Result<Option<Bytes>>> {
        let key = key.to_owned();
        Box::pin(async move {
            match self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(&key)
                .send()
                .await
            {
                Ok(output) => {
                    let body = output.body.collect().await.map_err(other)?;
                    Ok(Some(body.into_bytes()))
                }
                Err(SdkError::ServiceError(service)) if service.err().is_no_such_key() => Ok(None),
                Err(error) if status(&error) == Some(404) => Ok(None),
                Err(error) => Err(other(error)),
            }
        })
    }

    fn list(&self, prefix: &str) -> BoxFuture<'_, io::Result<Vec<String>>> {
        let prefix = prefix.to_owned();
        Box::pin(async move { self.list_from(&prefix, None).await })
    }

    fn list_after<'a>(
        &'a self,
        prefix: &'a str,
        after: &'a str,
    ) -> BoxFuture<'a, io::Result<Vec<String>>> {
        Box::pin(async move { self.list_from(prefix, Some(after)).await })
    }

    fn created(&self, key: &str) -> BoxFuture<'_, io::Result<Option<SystemTime>>> {
        let key = key.to_owned();
        Box::pin(async move {
            match self
                .client
                .head_object()
                .bucket(&self.bucket)
                .key(&key)
                .send()
                .await
            {
                // Objects are never overwritten, so `Last-Modified` is the
                // creation time.
                Ok(output) => match output.last_modified() {
                    Some(at) => SystemTime::try_from(*at).map(Some).map_err(other),
                    None => Err(io::Error::other("object without Last-Modified")),
                },
                Err(SdkError::ServiceError(service)) if service.err().is_not_found() => Ok(None),
                Err(error) if status(&error) == Some(404) => Ok(None),
                Err(error) => Err(other(error)),
            }
        })
    }

    fn delete(&self, key: &str) -> BoxFuture<'_, io::Result<()>> {
        let key = key.to_owned();
        Box::pin(async move {
            self.client
                .delete_object()
                .bucket(&self.bucket)
                .key(&key)
                .send()
                .await
                .map_err(other)?;
            Ok(())
        })
    }
}

impl S3Store {
    async fn list_from(&self, prefix: &str, after: Option<&str>) -> io::Result<Vec<String>> {
        let mut keys = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut request = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(prefix)
                .set_continuation_token(token.take());
            if let Some(after) = after {
                request = request.start_after(after);
            }
            let output = request.send().await.map_err(other)?;
            keys.extend(
                output
                    .contents()
                    .iter()
                    .filter_map(|object| object.key().map(str::to_owned)),
            );
            match output.next_continuation_token() {
                Some(next) if output.is_truncated().unwrap_or(false) => {
                    token = Some(next.to_owned());
                }
                _ => return Ok(keys),
            }
        }
    }
}
