//! Persistent test media and enrolled member keys.

use std::{
    fs, io,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
};

use journal_history::{KeeperId, Signer, attest::RosterEntry, kernel::Member};
use serde::{Deserialize, Serialize};

use crate::stream::testing::pki::{derive, derive_id, ed25519_pkcs8, write_private};

#[derive(Clone)]
pub(super) struct Media {
    path: PathBuf,
    _temporary: Option<Arc<tempfile::TempDir>>,
}

impl Media {
    pub(super) fn open(path: Option<&Path>) -> io::Result<Self> {
        if let Some(path) = path {
            fs::create_dir_all(path)?;
            return Ok(Self {
                path: path.canonicalize()?,
                _temporary: None,
            });
        }
        let temporary = tempfile::tempdir()?;
        Ok(Self {
            path: temporary.path().to_owned(),
            _temporary: Some(Arc::new(temporary)),
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn keeper(&self, keeper: KeeperId) -> PathBuf {
        self.path
            .join("keepers")
            .join(uuid::Uuid::from_u128(keeper.0).to_string())
    }

    pub(super) fn load_slots(&self) -> io::Result<Option<Vec<Slot>>> {
        match fs::read(self.path.join("slots.json")) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn save_slots(&self, slots: &[Slot]) -> io::Result<()> {
        let temp = self.path.join("slots.tmp");
        fs::write(&temp, serde_json::to_vec_pretty(slots)?)?;
        fs::rename(temp, self.path.join("slots.json"))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Slot {
    pub(super) keeper: KeeperId,
    pub(super) zone: String,
    pub(super) address: SocketAddr,
    pub(super) generation: u64,
    pub(super) lost: bool,
    #[serde(default)]
    pub(super) enrolled: bool,
    #[serde(default)]
    pub(super) history_generation: u64,
}

impl Slot {
    pub(super) fn new(index: usize, generation: u64, zone: String, seed: Option<u64>) -> Self {
        Self {
            keeper: KeeperId(derive_id(
                seed,
                &format!("next/keeper/{index}/{generation}"),
            )),
            zone,
            address: (Ipv4Addr::LOCALHOST, 0).into(),
            generation,
            lost: false,
            enrolled: false,
            history_generation: 0,
        }
    }

    pub(super) fn identity(&self, media: &Media) -> PathBuf {
        media.keeper(self.keeper).join("identity")
    }

    pub(super) fn data(&self, media: &Media) -> PathBuf {
        media.keeper(self.keeper).join("data")
    }

    pub(super) fn history_key(&self, media: &Media) -> PathBuf {
        self.history_key_at(media, self.history_generation)
    }

    fn history_key_at(&self, media: &Media, generation: u64) -> PathBuf {
        self.identity(media)
            .join(format!("history-{generation:016x}.pk8"))
    }

    pub(super) fn history_keys(&self, media: &Media) -> io::Result<Vec<PathBuf>> {
        let mut keys = Vec::new();
        for generation in 0..=self.history_generation {
            let path = self.history_key_at(media, generation);
            if path.try_exists()? {
                keys.push(path);
            }
        }
        Ok(keys)
    }

    pub(super) fn provision_history_key(&self, media: &Media, seed: Option<u64>) -> io::Result<()> {
        self.history_signer(media, seed, true).map(drop)
    }

    fn history_signer(&self, media: &Media, seed: Option<u64>, create: bool) -> io::Result<Signer> {
        fixture_signer(
            &self.history_key(media),
            seed,
            self.keeper,
            &format!("history/{}", self.history_generation),
            create,
        )
    }

    pub(super) fn attestation_key(&self, media: &Media) -> PathBuf {
        self.identity(media).join("attestation.pk8")
    }

    pub(super) fn roster_entry(
        &self,
        media: &Media,
        seed: Option<u64>,
        timed: bool,
    ) -> io::Result<RosterEntry> {
        let history = self.history_signer(media, seed, !self.enrolled)?;
        let attestation = if timed {
            let signer = fixture_signer(
                &self.attestation_key(media),
                seed,
                self.keeper,
                "stamp",
                !self.enrolled,
            )?;
            Some(signer.public_key())
        } else {
            None
        };
        Ok(RosterEntry {
            member: Member {
                keeper: self.keeper,
                key: history.public_key(),
            },
            zone: self.zone.clone(),
            attestation,
        })
    }
}

fn fixture_signer(
    path: &Path,
    seed: Option<u64>,
    keeper: KeeperId,
    purpose: &str,
    create: bool,
) -> io::Result<Signer> {
    let key = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path.parent().expect("an identity directory"))?;
            let seed = derive(seed, &format!("next/key/{:032x}/{purpose}", keeper.0));
            let key = ed25519_pkcs8(&seed);
            write_private(path, &key)?;
            key
        }
        Err(error) => return Err(error),
    };
    Signer::from_pkcs8(&key).map_err(io::Error::other)
}
