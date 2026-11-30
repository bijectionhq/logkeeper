use sha2::{Digest, Sha256};

use super::StreamId;

const KEYED: &[u8] = b"logkeeper/keyed-genesis/v1\0";
const NAMESPACE: &[u8] = b"logkeeper/keyed-namespace/v1\0";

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
        self.address(b"logkeeper/stream-key/v1\0")
    }

    fn address(self, domain: &[u8]) -> StreamId {
        let mut hash = Sha256::new();
        hash.update(domain);
        hash.update(self.bytes());
        StreamId(u128::from_be_bytes(
            hash.finalize()[..16].try_into().unwrap(),
        ))
    }
}
use bytes::Bytes;

/// A keyed genesis and its separately authenticated opening evidence.
#[derive(Clone, Copy, Debug)]
pub struct KeyedGenesis<'a> {
    pub key: StreamKey,
    pub placement: &'a [u8],
    pub opening: &'a [u8],
    pub namespace: bool,
    binding: &'a [u8],
}

impl<'a> KeyedGenesis<'a> {
    pub(super) fn binding_bytes(self) -> &'a [u8] {
        self.binding
    }

    pub(super) fn stream_id(self) -> StreamId {
        if self.namespace {
            self.key.address(NAMESPACE)
        } else {
            self.key.stream_id()
        }
    }
}

pub(super) fn encode(
    key: StreamKey,
    placement: &[u8],
    opening: &[u8],
    namespace: bool,
) -> Option<Bytes> {
    if placement.is_empty() || opening.is_empty() {
        return None;
    }
    let length = u32::try_from(placement.len()).ok()?;
    let mut bytes = if namespace { NAMESPACE } else { KEYED }.to_vec();
    bytes.extend_from_slice(&key.bytes());
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(placement);
    bytes.extend_from_slice(opening);
    Some(bytes.into())
}

pub(super) fn decode(bytes: &[u8]) -> Option<KeyedGenesis<'_>> {
    let namespace = bytes.starts_with(NAMESPACE);
    let rest = bytes.strip_prefix(if namespace { NAMESPACE } else { KEYED })?;
    let (key, rest) = rest.split_at_checked(64)?;
    let key = StreamKey::from_bytes(key.try_into().ok()?)?;
    let (length, rest) = rest.split_at_checked(4)?;
    let length = u32::from_be_bytes(length.try_into().ok()?) as usize;
    let (placement, opening) = rest.split_at_checked(length)?;
    if placement.is_empty() || opening.is_empty() {
        return None;
    }
    Some(KeyedGenesis {
        key,
        placement,
        opening,
        namespace,
        binding: &bytes[..bytes.len() - opening.len()],
    })
}
