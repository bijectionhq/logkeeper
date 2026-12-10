use aws_sdk_s3::Client;
use bytes::Bytes;
use logkeeper_contract::BoxFuture;
use logkeeper_net::{S3Objects, SharedHttpClient};
use logkeeper_proto::Objects;

use crate::hints::HintStore;
use crate::register::{Condition, RegisterError, RegisterStore, Tag};

/// S3 registers. The bucket policy should require a conditional header
/// on every PutObject under head/ (SPEC r4 §3.1, Q18).
#[derive(Clone, Debug)]
pub struct S3Registers(S3Objects);

impl S3Registers {
    pub fn new(client: Client, bucket: impl Into<String>) -> Self {
        Self(S3Objects::new(client, bucket))
    }

    /// See [`S3Objects::from_env`]: `http` is the embedding process's transport.
    pub async fn from_env(bucket: impl Into<String>, http: SharedHttpClient) -> Self {
        Self(S3Objects::from_env(bucket, http).await)
    }
}

impl RegisterStore for S3Registers {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        self.0.get(key)
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        self.0.put_if(key, bytes, condition)
    }
}

impl HintStore for S3Registers {
    fn get(&self, key: String) -> BoxFuture<'_, Result<Option<Vec<u8>>, RegisterError>> {
        Box::pin(async move { Ok(self.0.get(&key).await?.map(|(bytes, _)| bytes.to_vec())) })
    }
}
