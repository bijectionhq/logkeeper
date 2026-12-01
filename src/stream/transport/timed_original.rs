//! The keeper's timed-original clock mount: the receiver certificate, the
//! private clock service and the attestation key that signs stage samples.
//! Readers verify those samples against the attestation key the journal chain
//! names for this keeper, so there is no trust file.

use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use tokio::runtime::Handle;

use super::{KeeperId, StreamId, invalid};
use crate::stream::timed::TimedOriginalClock;

#[cfg(unix)]
mod clock;

/// The `clock` section of a keeper configuration.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockConfig {
    signer_pkcs8_file: PathBuf,
    receiver_certificate_file: Option<PathBuf>,
    receiver_certificates_directory: Option<PathBuf>,
    receiver_issuer_key: [u8; 32],
    deployment: Option<uuid::Uuid>,
    source: Option<uuid::Uuid>,
    cell: String,
    rtdb_image: String,
    service_scope: Option<String>,
    clock_socket: PathBuf,
    clock_verification_key: [u8; 32],
    clock_timeout_ms: u64,
}

impl ClockConfig {
    /// Loads the clock and returns it with its attestation public key. The
    /// receiver issuer and clock verification keys must be independent of the
    /// TLS key, of the attestation key and of every key in `reserved`.
    pub(crate) fn load(
        self,
        keeper: KeeperId,
        tls_public_key: &[u8],
        reserved: &[[u8; 32]],
        runtime: Handle,
    ) -> io::Result<(Arc<dyn TimedOriginalClock>, [u8; 32])> {
        load_clock(self, keeper, tls_public_key, reserved, runtime)
    }
}

#[cfg(unix)]
fn load_clock(
    config: ClockConfig,
    keeper: KeeperId,
    tls_public_key: &[u8],
    reserved: &[[u8; 32]],
    runtime: Handle,
) -> io::Result<(Arc<dyn TimedOriginalClock>, [u8; 32])> {
    let clock = clock::Clock::load(config, keeper, tls_public_key, reserved, runtime)?;
    let key = clock.public_key();
    Ok((Arc::new(clock), key))
}

#[cfg(not(unix))]
fn load_clock(
    _: ClockConfig,
    _: KeeperId,
    _: &[u8],
    _: &[[u8; 32]],
    _: Handle,
) -> io::Result<(Arc<dyn TimedOriginalClock>, [u8; 32])> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "timed-original signing requires a private Unix clock socket",
    ))
}

pub(crate) fn verify_signature(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(message, signature)
        .is_ok()
}

pub(crate) fn read_mount(path: &Path, limit: u64, private_key: bool) -> io::Result<Vec<u8>> {
    if !path.is_absolute() {
        return Err(invalid("timed-original mount path must be absolute"));
    }
    if !std::fs::metadata(path)?.is_file() {
        return Err(invalid("timed-original mount is not a regular file"));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(invalid("invalid timed-original mount file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // A private signer can be mounted root-owned and read-only to the
        // daemon's group. Public mounts still need protected integrity.
        let forbidden = if private_key { 0o037 } else { 0o022 };
        if metadata.permissions().mode() & forbidden != 0 {
            return Err(invalid("unsafe permissions on timed-original mount file"));
        }
    }
    #[cfg(not(unix))]
    let _ = private_key;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("timed-original mount file exceeds its size limit"));
    }
    Ok(bytes)
}
