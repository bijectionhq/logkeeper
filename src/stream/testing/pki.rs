//! A generated CA, TLS identities and Ed25519 keys for a test cluster.

use std::{
    io,
    path::{Path, PathBuf},
};

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    SanType,
};
use sha2::{Digest as _, Sha256};

use crate::stream::{transport::Credentials, wire::KeeperId};

/// A CA whose certificate is `ca.pem` under its directory.
pub(super) struct Pki {
    issuer: Issuer<'static, KeyPair>,
    dir: PathBuf,
}

impl Pki {
    /// A CA in `dir`, created on first use and reloaded afterwards, so a
    /// persistent cluster keeps trusting the credentials it issued.
    pub(super) fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let key_path = dir.join("ca-key.pem");
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "logkeeper test cluster");
        let key = match std::fs::read_to_string(&key_path) {
            Ok(pem) => KeyPair::from_pem(&pem).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let key = KeyPair::generate().map_err(io::Error::other)?;
                let certificate = params.self_signed(&key).map_err(io::Error::other)?;
                write_private(&key_path, key.serialize_pem().as_bytes())?;
                std::fs::write(dir.join("ca.pem"), certificate.pem())?;
                key
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            issuer: Issuer::new(params, key),
            dir: dir.to_path_buf(),
        })
    }

    pub(super) fn ca(&self) -> PathBuf {
        self.dir.join("ca.pem")
    }

    /// A keeper's server and client identity, `urn:logkeeper:keeper:UUID`.
    pub(super) fn keeper(&self, keeper: KeeperId, dir: &Path) -> io::Result<Credentials> {
        let uri = format!("urn:logkeeper:keeper:{}", uuid::Uuid::from_u128(keeper.0));
        self.issue(
            dir,
            &uri,
            vec![
                ExtendedKeyUsagePurpose::ServerAuth,
                ExtendedKeyUsagePurpose::ClientAuth,
            ],
        )
    }

    /// Loopback kernel endpoint with a DNS name bound to the named keeper.
    pub(super) fn kernel_keeper(&self, keeper: KeeperId, dir: &Path) -> io::Result<Credentials> {
        let credentials = Credentials::from_directory(dir);
        if credentials.certificate.exists() && credentials.private_key.exists() {
            if !credentials.ca.is_file() {
                std::fs::copy(self.ca(), &credentials.ca)?;
            }
            return Ok(credentials);
        }
        std::fs::create_dir_all(dir)?;
        let key = KeyPair::generate().map_err(io::Error::other)?;
        let uri = format!("urn:logkeeper:keeper:{}", uuid::Uuid::from_u128(keeper.0));
        let mut params =
            CertificateParams::new(vec![kernel_keeper_name(keeper)]).map_err(io::Error::other)?;
        params
            .subject_alt_names
            .push(SanType::URI(uri.try_into().map_err(io::Error::other)?));
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let certificate = params
            .signed_by(&key, &self.issuer)
            .map_err(io::Error::other)?;
        write_private(&credentials.private_key, key.serialize_pem().as_bytes())?;
        std::fs::write(&credentials.certificate, certificate.pem())?;
        std::fs::copy(self.ca(), &credentials.ca)?;
        Ok(credentials)
    }

    /// A client identity for `principal`, a `urn:logkeeper:client:NAME` URI,
    /// in `dir` as `certificate.pem`, `private-key.pem` and `ca.pem`.
    pub(super) fn client(&self, principal: &str, dir: &Path) -> io::Result<Credentials> {
        self.issue(dir, principal, vec![ExtendedKeyUsagePurpose::ClientAuth])
    }

    fn issue(
        &self,
        dir: &Path,
        uri: &str,
        purposes: Vec<ExtendedKeyUsagePurpose>,
    ) -> io::Result<Credentials> {
        let credentials = Credentials::from_directory(dir);
        if credentials.certificate.exists() && credentials.private_key.exists() {
            return Ok(credentials);
        }
        std::fs::create_dir_all(dir)?;
        let key = KeyPair::generate().map_err(io::Error::other)?;
        let mut params = CertificateParams::default();
        params.subject_alt_names = vec![SanType::URI(uri.try_into().map_err(io::Error::other)?)];
        params.extended_key_usages = purposes;
        let certificate = params
            .signed_by(&key, &self.issuer)
            .map_err(io::Error::other)?;
        write_private(&credentials.private_key, key.serialize_pem().as_bytes())?;
        std::fs::write(&credentials.certificate, certificate.pem())?;
        std::fs::copy(self.ca(), &credentials.ca)?;
        Ok(credentials)
    }
}

pub(super) fn kernel_keeper_name(keeper: KeeperId) -> String {
    format!("{}.logkeeper.test", uuid::Uuid::from_u128(keeper.0))
}

/// An Ed25519 private key as PKCS#8 v1 DER, from its 32-byte seed.
pub(super) fn ed25519_pkcs8(seed: &[u8; 32]) -> Vec<u8> {
    const PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    [&PREFIX[..], seed].concat()
}

/// 32 bytes derived from `seed` and `label`, or fresh random bytes without a seed.
pub(super) fn derive(seed: Option<u64>, label: &str) -> [u8; 32] {
    match seed {
        Some(seed) => Sha256::new()
            .chain_update(b"logkeeper/testing\0")
            .chain_update(seed.to_be_bytes())
            .chain_update(label.as_bytes())
            .finalize()
            .into(),
        None => {
            let mut bytes = [0; 32];
            ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
                .expect("the system random source works");
            bytes
        }
    }
}

/// A nonzero random-version UUID derived like [`derive`].
pub(super) fn derive_id(seed: Option<u64>, label: &str) -> u128 {
    let bytes = derive(seed, label);
    uuid::Builder::from_random_bytes(bytes[..16].try_into().expect("16 bytes"))
        .into_uuid()
        .as_u128()
}

pub(super) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}
