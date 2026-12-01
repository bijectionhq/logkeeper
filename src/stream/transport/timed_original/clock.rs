//! Verify the receiver certificate and consume fresh, independently signed
//! clock bounds from the keeper's private local clock service.

use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use futures::{StreamExt, stream};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    runtime::Handle,
    time::timeout,
};

use super::{ClockConfig, KeeperId, StreamId, invalid, read_mount, verify_signature};
use crate::stream::timed::{TimedOriginal, TimedOriginalClock};

const RECEIVER_PURPOSE: &str = "bijection.rtdb.durable-acceptance-clock.v4";
const MAX_RECEIVER_CERTIFICATE_BYTES: u64 = 4096;
const MAX_SIGNER_BYTES: u64 = 256;
const CLOCK_CHALLENGE_DOMAIN: &[u8] = b"logkeeper/stream/original-clock/v1\0";
const QUORUM_CHALLENGE_DOMAIN: &[u8] = b"logkeeper/stream/quorum-clock/v1\0";
const NANOS_PER_MICRO: u64 = 1000;
const CLOCK_READING_BYTES: usize = 16;
const CLOCK_SIGNATURE_BYTES: usize = 64;
const CLOCK_SAMPLES_IN_FLIGHT: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    statement: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReceiverStatement {
    purpose: String,
    deployment: String,
    source: String,
    cell: String,
    rtdb_image: String,
    service_scope: String,
    max_stage_to_durable_lag_ns: u64,
    max_journal_clock_error_ns: u64,
    expires_at_ns: u64,
    evidence_sha256: String,
}

#[derive(Clone, Copy)]
struct Receiver {
    stream: StreamId,
    certificate_sha256: [u8; 32],
    evidence_sha256: [u8; 32],
    max_error_ns: u64,
    expires_ns: u64,
}

impl Receiver {
    fn load(
        path: &Path,
        stream: StreamId,
        policy: &ReceiverPolicy,
        exact: Option<(uuid::Uuid, &str)>,
    ) -> io::Result<Self> {
        let invalid_receiver = || invalid("invalid timed-original receiver certificate or binding");
        let bytes = read_mount(path, MAX_RECEIVER_CERTIFICATE_BYTES, false)?;
        let envelope: Envelope = serde_json::from_slice(&bytes).map_err(|_| invalid_receiver())?;
        let signature = decode_hex::<64>(&envelope.signature).ok_or_else(invalid_receiver)?;
        if !verify_signature(&policy.issuer, envelope.statement.as_bytes(), &signature) {
            return Err(invalid_receiver());
        }
        let statement: ReceiverStatement =
            serde_json::from_str(&envelope.statement).map_err(|_| invalid_receiver())?;
        let evidence_sha256 = digest(&statement.evidence_sha256).ok_or_else(invalid_receiver)?;
        let deployment = uuid::Uuid::parse_str(&statement.deployment)
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or_else(invalid_receiver)?;
        if stream.0 == 0
            || statement.purpose != RECEIVER_PURPOSE
            || statement.source != uuid::Uuid::from_u128(stream.0).to_string()
            || statement.cell != policy.cell
            || statement.rtdb_image != policy.image
            || digest(&statement.service_scope).is_none()
            || exact.is_some_and(|(id, scope)| id != deployment || scope != statement.service_scope)
            || statement.max_journal_clock_error_ns == 0
            || statement.max_journal_clock_error_ns > statement.max_stage_to_durable_lag_ns
            || statement.max_stage_to_durable_lag_ns >= statement.expires_at_ns
            || statement.expires_at_ns > i64::MAX as u64
        {
            return Err(invalid_receiver());
        }
        Ok(Self {
            stream,
            certificate_sha256: Sha256::digest(bytes).into(),
            evidence_sha256,
            max_error_ns: statement.max_journal_clock_error_ns,
            expires_ns: statement.expires_at_ns,
        })
    }

    fn allows(&self, original: &TimedOriginal) -> bool {
        let max_cutoff = (self.expires_ns - self.max_error_ns) / NANOS_PER_MICRO;
        original.stream == self.stream
            && original.receiver_certificate_sha256 == self.certificate_sha256
            && u64::try_from(original.exclusive_cutoff_micros)
                .is_ok_and(|cutoff| (1..=max_cutoff).contains(&cutoff))
    }
}

struct ReceiverPolicy {
    issuer: [u8; 32],
    cell: String,
    image: String,
}

enum Receivers {
    Fixed(Receiver),
    Mounted {
        directory: PathBuf,
        policy: ReceiverPolicy,
    },
}

impl Receivers {
    fn load(config: &ClockConfig) -> io::Result<Self> {
        if config.cell.is_empty() || config.rtdb_image.is_empty() {
            return Err(invalid("timed-original clock requires a cell and image"));
        }
        let policy = ReceiverPolicy {
            issuer: config.receiver_issuer_key,
            cell: config.cell.clone(),
            image: config.rtdb_image.clone(),
        };
        match (
            config.receiver_certificate_file.as_deref(),
            config.deployment,
            config.source,
            config.service_scope.as_deref(),
            config.receiver_certificates_directory.as_ref(),
        ) {
            (Some(path), Some(deployment), Some(source), Some(scope), None)
                if !deployment.is_nil() && !source.is_nil() =>
            {
                let stream = StreamId(source.as_u128());
                Ok(Self::Fixed(Receiver::load(
                    path,
                    stream,
                    &policy,
                    Some((deployment, scope)),
                )?))
            }
            (None, None, None, None, Some(directory))
                if directory.is_absolute()
                    && fs::metadata(directory).is_ok_and(|metadata| {
                        metadata.is_dir() && metadata.permissions().mode() & 0o022 == 0
                    }) =>
            {
                Ok(Self::Mounted {
                    directory: directory.clone(),
                    policy,
                })
            }
            _ => Err(invalid(
                "configure one exact receiver or one protected receiver certificate directory",
            )),
        }
    }

    fn get(&self, stream: StreamId) -> Option<Receiver> {
        match self {
            Self::Fixed(receiver) => (stream == receiver.stream).then_some(*receiver),
            Self::Mounted { directory, policy } => {
                let path = directory.join(format!("{}.json", uuid::Uuid::from_u128(stream.0)));
                Receiver::load(&path, stream, policy, None).ok()
            }
        }
    }
}

pub(super) struct Clock {
    keeper: KeeperId,
    receivers: Receivers,
    signer: Ed25519KeyPair,
    socket: PathBuf,
    clock_key: [u8; 32],
    timeout: Duration,
    runtime: Handle,
}

impl Clock {
    pub(super) fn load(
        config: ClockConfig,
        keeper: KeeperId,
        tls_public_key: &[u8],
        reserved: &[[u8; 32]],
        runtime: Handle,
    ) -> io::Result<Self> {
        let bytes = read_mount(&config.signer_pkcs8_file, MAX_SIGNER_BYTES, true)?;
        let signer = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&bytes)
            .map_err(|_| invalid("invalid timed-original keeper PKCS#8 signer"))?;
        let attestation = signer.public_key().as_ref();
        if attestation == tls_public_key {
            return Err(invalid("the attestation and TLS keys must be independent"));
        }
        let independent = |key: &[u8; 32]| {
            *key != [0; 32]
                && key.as_slice() != tls_public_key
                && key.as_slice() != attestation
                && !reserved.contains(key)
        };
        if config.receiver_issuer_key == config.clock_verification_key
            || !independent(&config.receiver_issuer_key)
            || !independent(&config.clock_verification_key)
        {
            return Err(invalid(
                "timed-original receiver and bound authorities need independent keys",
            ));
        }
        let receivers = Receivers::load(&config)?;
        if !config.clock_socket.is_absolute()
            || !fs::metadata(&config.clock_socket).is_ok_and(|meta| {
                meta.file_type().is_socket() && meta.permissions().mode() & 0o007 == 0
            })
            || !(1..=1000).contains(&config.clock_timeout_ms)
        {
            return Err(invalid(
                "timed-original signing requires an installed private clock socket and a bounded timeout",
            ));
        }
        Ok(Self {
            keeper,
            receivers,
            signer,
            socket: config.clock_socket,
            clock_key: config.clock_verification_key,
            timeout: Duration::from_millis(config.clock_timeout_ms),
            runtime,
        })
    }

    /// The attestation key that signs this keeper's stage samples.
    pub(super) fn public_key(&self) -> [u8; 32] {
        self.signer
            .public_key()
            .as_ref()
            .try_into()
            .expect("an Ed25519 public key has 32 bytes")
    }

    async fn clock_upper(&self, original: &TimedOriginal) -> Option<i64> {
        let receiver = self
            .receivers
            .get(original.stream)
            .filter(|receiver| receiver.allows(original))?;

        // Called immediately after the original local sync. The clock must
        // sample after receiving this unpredictable challenge.
        let mut request = CLOCK_CHALLENGE_DOMAIN.to_vec();
        request.extend_from_slice(&self.keeper.0.to_be_bytes());
        request.extend_from_slice(&original.encode());
        let (sampled_ns, error_ns) = self.read(&receiver, request).await?;
        let upper_ns = sampled_ns.checked_add(error_ns)?;
        let upper = i64::try_from(upper_ns.div_ceil(NANOS_PER_MICRO)).ok()?;
        (upper_ns < receiver.expires_ns && upper < original.exclusive_cutoff_micros)
            .then_some(upper)
    }

    fn clock_bounds(&self, stream: StreamId, challenge: &[u8; 32]) -> Option<(i64, i64)> {
        let receiver = self.receivers.get(stream)?;
        let mut request = QUORUM_CHALLENGE_DOMAIN.to_vec();
        request.extend_from_slice(&self.keeper.0.to_be_bytes());
        request.extend_from_slice(&stream.0.to_be_bytes());
        request.extend_from_slice(challenge);
        let (sampled_ns, error_ns) = self.runtime.block_on(self.read(&receiver, request))?;
        let upper_ns = sampled_ns.checked_add(error_ns)?;
        let lower_ns = sampled_ns.checked_sub(error_ns)?;
        let lower = i64::try_from(lower_ns / NANOS_PER_MICRO).ok()?;
        let upper = i64::try_from(upper_ns.div_ceil(NANOS_PER_MICRO)).ok()?;
        (upper_ns < receiver.expires_ns && lower > 0).then_some((lower, upper))
    }

    /// One fresh reading of the private clock for `request`, verified under
    /// the clock key: the sample and its error, both in nanoseconds.
    async fn read(&self, receiver: &Receiver, mut request: Vec<u8>) -> Option<(u64, u64)> {
        let mut nonce = [0; 32];
        SystemRandom::new().fill(&mut nonce).ok()?;
        request.extend_from_slice(&receiver.evidence_sha256);
        request.extend_from_slice(&nonce);
        let mut reply = [0; CLOCK_READING_BYTES + CLOCK_SIGNATURE_BYTES];
        timeout(self.timeout, async {
            let mut socket = UnixStream::connect(&self.socket).await?;
            socket.write_all(&request).await?;
            socket.read_exact(&mut reply).await?;
            Ok::<_, io::Error>(())
        })
        .await
        .ok()?
        .ok()?;
        let (reading, signature) = reply.split_at(CLOCK_READING_BYTES);
        request.extend_from_slice(reading);
        if !verify_signature(&self.clock_key, &request, signature.try_into().ok()?) {
            return None;
        }
        let sampled_ns = u64::from_be_bytes(reading[..8].try_into().ok()?);
        let error_ns = u64::from_be_bytes(reading[8..].try_into().ok()?);
        if sampled_ns == 0 || !(1..=receiver.max_error_ns).contains(&error_ns) {
            return None;
        }
        Some((sampled_ns, error_ns))
    }
}

impl TimedOriginalClock for Clock {
    fn authorize(&self, original: &TimedOriginal) -> bool {
        self.receivers
            .get(original.stream)
            .is_some_and(|receiver| receiver.allows(original))
    }

    fn sync_upper_micros(&self, original: &TimedOriginal) -> Option<i64> {
        self.runtime.block_on(self.clock_upper(original))
    }

    fn sync_upper_micros_group(&self, originals: &[TimedOriginal]) -> Vec<Option<i64>> {
        self.runtime.block_on(
            stream::iter(originals)
                .map(|original| self.clock_upper(original))
                .buffered(CLOCK_SAMPLES_IN_FLIGHT)
                .collect(),
        )
    }

    fn bounds_micros(&self, stream: StreamId, challenge: &[u8; 32]) -> Option<(i64, i64)> {
        self.clock_bounds(stream, challenge)
    }

    fn sign(&self, statement: &[u8]) -> Option<[u8; 64]> {
        self.signer.sign(statement).as_ref().try_into().ok()
    }
}

fn digest(value: &str) -> Option<[u8; 32]> {
    decode_hex(value).filter(|digest| *digest != [0; 32])
}

fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    let digit = |value| match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    };
    if value.len() != 2 * N {
        return None;
    }
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(value.as_bytes().chunks_exact(2)) {
        *byte = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn certificate(issuer: &Ed25519KeyPair, stream: StreamId, evidence: &str) -> Vec<u8> {
        let bytes = |value: u128| uuid::Uuid::from_u128(value).to_string();
        let statement = json!({
            "purpose": RECEIVER_PURPOSE,
            "deployment": bytes(123),
            "source": bytes(stream.0),
            "cell": "shared-cell",
            "rtdbImage": "test-image",
            "serviceScope": "04".repeat(32),
            "maxStageToDurableLagNs": 100_000,
            "maxJournalClockErrorNs": 1_000,
            "expiresAtNs": 1_000_000_000,
            "evidenceSha256": evidence,
        })
        .to_string();
        let signature = issuer
            .sign(statement.as_bytes())
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        serde_json::to_vec(&json!({"statement":statement,"signature":signature})).unwrap()
    }

    #[test]
    fn protected_mount_admits_exact_streams_and_observes_certificate_rotation() {
        let directory = tempfile::tempdir().unwrap();
        let issuer = Ed25519KeyPair::from_seed_unchecked(&[3; 32]).unwrap();
        let receiver_issuer_key = issuer.public_key().as_ref().try_into().unwrap();
        let config = ClockConfig {
            signer_pkcs8_file: PathBuf::new(),
            receiver_certificate_file: None,
            receiver_certificates_directory: Some(directory.path().to_owned()),
            receiver_issuer_key,
            deployment: None,
            source: None,
            cell: "shared-cell".into(),
            rtdb_image: "test-image".into(),
            service_scope: None,
            clock_socket: PathBuf::new(),
            clock_verification_key: [2; 32],
            clock_timeout_ms: 10,
        };
        let receivers = Receivers::load(&config).unwrap();
        let first = StreamId(12);
        let second = StreamId(34);
        let filename = |stream: StreamId| {
            directory
                .path()
                .join(format!("{}.json", uuid::Uuid::from_u128(stream.0)))
        };
        let first_certificate = certificate(&issuer, first, &"05".repeat(32));
        let second_certificate = certificate(&issuer, second, &"06".repeat(32));
        fs::write(filename(first), &first_certificate).unwrap();
        fs::write(filename(second), &second_certificate).unwrap();

        let original = TimedOriginal {
            stream: first,
            epoch: crate::stream::wire::Epoch(1),
            at: crate::stream::wire::Lsn(1),
            payload_sha256: [7; 32],
            exclusive_cutoff_micros: 10_000,
            receiver_certificate_sha256: Sha256::digest(&first_certificate).into(),
        };
        assert!(receivers.get(first).unwrap().allows(&original));
        assert!(receivers.get(second).unwrap().allows(&TimedOriginal {
            stream: second,
            receiver_certificate_sha256: Sha256::digest(&second_certificate).into(),
            ..original
        }));
        assert!(!receivers.get(second).unwrap().allows(&TimedOriginal {
            stream: second,
            ..original
        }));
        assert!(receivers.get(StreamId(56)).is_none());

        let replacement = directory.path().join("replacement");
        fs::write(&replacement, &second_certificate).unwrap();
        fs::rename(&replacement, filename(first)).unwrap();
        assert!(receivers.get(first).is_none());
        let next = certificate(&issuer, first, &"08".repeat(32));
        fs::write(&replacement, &next).unwrap();
        fs::rename(&replacement, filename(first)).unwrap();
        assert!(!receivers.get(first).unwrap().allows(&original));
        assert!(receivers.get(first).unwrap().allows(&TimedOriginal {
            receiver_certificate_sha256: Sha256::digest(&next).into(),
            ..original
        }));
    }
    #[tokio::test]
    async fn one_keeper_samples_two_commissioned_streams_concurrently() {
        let directory = tempfile::tempdir().unwrap();
        let sockets = directory.path().join("clock");
        let listener = tokio::net::UnixListener::bind(&sockets).unwrap();
        fs::set_permissions(&sockets, fs::Permissions::from_mode(0o700)).unwrap();
        let signer = directory.path().join("keeper.der");
        fs::write(
            &signer,
            Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .unwrap()
                .as_ref(),
        )
        .unwrap();
        fs::set_permissions(&signer, fs::Permissions::from_mode(0o600)).unwrap();
        let issuer = Ed25519KeyPair::from_seed_unchecked(&[3; 32]).unwrap();
        let clock_authority = Ed25519KeyPair::from_seed_unchecked(&[4; 32]).unwrap();
        let clock = Clock::load(
            ClockConfig {
                signer_pkcs8_file: signer,
                receiver_certificate_file: None,
                receiver_certificates_directory: Some(directory.path().to_owned()),
                receiver_issuer_key: issuer.public_key().as_ref().try_into().unwrap(),
                deployment: None,
                source: None,
                cell: "shared-cell".into(),
                rtdb_image: "test-image".into(),
                service_scope: None,
                clock_socket: sockets,
                clock_verification_key: clock_authority.public_key().as_ref().try_into().unwrap(),
                clock_timeout_ms: 500,
            },
            KeeperId(1),
            &[1; 32],
            &[],
            Handle::current(),
        )
        .unwrap();
        let originals = [StreamId(12), StreamId(34)].map(|stream| {
            let evidence = if stream == StreamId(12) { "05" } else { "06" };
            let signed = certificate(&issuer, stream, &evidence.repeat(32));
            fs::write(
                directory
                    .path()
                    .join(format!("{}.json", uuid::Uuid::from_u128(stream.0))),
                &signed,
            )
            .unwrap();
            TimedOriginal {
                stream,
                epoch: crate::stream::wire::Epoch(1),
                at: crate::stream::wire::Lsn(1),
                payload_sha256: [7; 32],
                exclusive_cutoff_micros: 10_000,
                receiver_certificate_sha256: Sha256::digest(&signed).into(),
            }
        });
        let server = async {
            let mut requests = Vec::new();
            for _ in originals {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request =
                    vec![0; CLOCK_CHALLENGE_DOMAIN.len() + 16 + originals[0].encode().len() + 64];
                socket.read_exact(&mut request).await.unwrap();
                let offset = CLOCK_CHALLENGE_DOMAIN.len() + 16;
                let original =
                    TimedOriginal::decode(&request[offset..offset + originals[0].encode().len()])
                        .unwrap();
                let evidence = if original == originals[0] {
                    [5; 32]
                } else {
                    assert_eq!(original, originals[1]);
                    [6; 32]
                };
                assert_eq!(request[request.len() - 64..request.len() - 32], evidence);
                requests.push((socket, request));
            }
            for (mut socket, mut request) in requests {
                let reading = [1_000_000_u64.to_be_bytes(), 1_000_u64.to_be_bytes()].concat();
                request.extend_from_slice(&reading);
                socket.write_all(&reading).await.unwrap();
                socket
                    .write_all(clock_authority.sign(&request).as_ref())
                    .await
                    .unwrap();
            }
        };
        let writer = tokio::task::spawn_blocking(move || clock.sync_upper_micros_group(&originals));
        let (witnesses, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(writer, server)
        })
        .await
        .unwrap();
        assert_eq!(witnesses.unwrap(), vec![Some(1001), Some(1001)]);
    }
}
