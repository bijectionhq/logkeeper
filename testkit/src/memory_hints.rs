use bytes::Bytes;
use logkeeper::{HintStore, MemoryRegisters, RegisterStore};
use logkeeper_contract::BoxFuture;
use logkeeper_proto::{Condition, KeeperHint, Objects, RegisterError, Tag, publish_hint};

/// In-memory hints with the same conditional writes as the keeper publisher.
#[derive(Default)]
pub struct MemoryHints(MemoryRegisters);

impl MemoryHints {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn join(
        &self,
        cell: &str,
        hint: &KeeperHint,
        now_ms: u64,
    ) -> Result<(), RegisterError> {
        publish_hint(self, cell, hint, now_ms, &mut 0).await
    }

    pub fn keys(&self) -> Vec<String> {
        self.0.keys()
    }
}

impl HintStore for MemoryHints {
    fn get(&self, key: String) -> BoxFuture<'_, Result<Option<Vec<u8>>, RegisterError>> {
        Box::pin(async move { Ok(self.0.get(&key).await?.map(|(bytes, _)| bytes.to_vec())) })
    }
}

impl Objects for MemoryHints {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        self.0.get(key)
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        self.0.put(key, bytes, condition)
    }
}
