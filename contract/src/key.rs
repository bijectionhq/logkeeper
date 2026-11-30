use sha2::{Digest, Sha256};

use super::StreamId;

/// An exact address within a commissioned opening namespace.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StreamKey {
    journal: u128,
    namespace: StreamId,
    key: [u8; 32],
}

impl StreamKey {
    pub fn new(journal: u128, namespace: StreamId, key: [u8; 32]) -> Option<Self> {
        (journal != 0 && namespace.0 != 0).then_some(Self {
            journal,
            namespace,
            key,
        })
    }

    pub fn journal(self) -> u128 {
        self.journal
    }

    pub fn namespace(self) -> StreamId {
        self.namespace
    }

    pub fn bytes(self) -> [u8; 64] {
        let mut bytes = [0; 64];
        bytes[..16].copy_from_slice(&self.journal.to_be_bytes());
        bytes[16..32].copy_from_slice(&self.namespace.0.to_be_bytes());
        bytes[32..].copy_from_slice(&self.key);
        bytes
    }

    pub fn from_bytes(bytes: [u8; 64]) -> Option<Self> {
        Self::new(
            u128::from_be_bytes(bytes[..16].try_into().unwrap()),
            StreamId(u128::from_be_bytes(bytes[16..32].try_into().unwrap())),
            bytes[32..].try_into().unwrap(),
        )
    }

    pub fn stream_id(self) -> StreamId {
        let mut hash = Sha256::new();
        hash.update(b"logkeeper/stream-key/v1\0");
        hash.update(self.bytes());
        StreamId(u128::from_be_bytes(
            hash.finalize()[..16].try_into().unwrap(),
        ))
    }
}
