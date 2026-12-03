//! Bind an enrolled identity directory to a single keeper data directory.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use journal_history::KeeperId;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

use super::{
    durability::probe_full_sync,
    wal::{atomic_file06, directories06},
};

const MAGIC: &[u8; 8] = b"LKKEEP06";
const OLD_MAGIC: &[u8; 8] = b"LKKEEP05";
const MARKER: &str = "store_id";
const LOCK: &str = "LOCK";
const RECORD_BYTES: usize = MAGIC.len() + 16 + 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StoreMount {
    Enroll,
    Reopen,
}

pub(super) struct StoreIdentity {
    _identity_lock: File,
    _data_lock: File,
}

impl StoreIdentity {
    /// A fresh store becomes eligible to serve only after `initialize` has
    /// durably published its initial WAL and both enrollment files are durable.
    pub fn open(
        identity: &Path,
        data: &Path,
        keeper: KeeperId,
        mount: StoreMount,
        initialize: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Self> {
        directories06(identity)?;
        directories06(data)?;
        if identity.canonicalize()? == data.canonicalize()? {
            return Err(invalid(
                "keeper identity and data directories must be separate",
            ));
        }
        let identity_lock = lock(identity)?;
        let data_lock = lock(data)?;
        probe_full_sync(data, &data_lock)?;
        if data.join("KEEPER").try_exists()? {
            return Err(invalid(
                "unsupported keeper storage format: LKKEEP06 requires fresh data",
            ));
        }
        match (read(identity)?, read(data)?) {
            (Some(enrolled), Some(stored)) if mount == StoreMount::Reopen => {
                check_store(&enrolled, &stored, keeper)?;
            }
            (None, None) if mount == StoreMount::Enroll && empty(data)? => {
                initialize()?;
                let mut record = [0; RECORD_BYTES];
                record[..8].copy_from_slice(MAGIC);
                record[8..24].copy_from_slice(&keeper.0.to_be_bytes());
                record[24..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
                write(data, &record)?;
                write(identity, &record)?;
            }
            _ => {
                return Err(invalid(
                    "keeper identity and data must have matching store_id files",
                ));
            }
        }
        Ok(Self {
            _identity_lock: identity_lock,
            _data_lock: data_lock,
        })
    }
}

fn lock(dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))?;
    fs2::FileExt::try_lock_exclusive(&file)?;
    Ok(file)
}

fn empty(data: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(data)? {
        if entry?.file_name() != LOCK {
            return Ok(false);
        }
    }
    Ok(true)
}

fn read(dir: &Path) -> io::Result<Option<[u8; RECORD_BYTES]>> {
    let mut file = match File::open(dir.join(MARKER)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = [0; RECORD_BYTES];
    file.read_exact(&mut bytes[..MAGIC.len()])?;
    if &bytes[..MAGIC.len()] == OLD_MAGIC {
        return Err(invalid("unsupported keeper storage format LKKEEP05"));
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(invalid("invalid store_id format"));
    }
    file.read_exact(&mut bytes[MAGIC.len()..])?;
    if file.read(&mut [0])? != 0 {
        return Err(invalid("invalid store_id length"));
    }
    Ok(Some(bytes))
}

fn write(dir: &Path, record: &[u8; RECORD_BYTES]) -> io::Result<()> {
    atomic_file06(&dir.join(MARKER), |file| file.write_all(record))
}

fn check_store(
    enrolled: &[u8; RECORD_BYTES],
    stored: &[u8; RECORD_BYTES],
    keeper: KeeperId,
) -> io::Result<()> {
    if enrolled != stored || stored[8..24] != keeper.0.to_be_bytes() {
        return Err(invalid("keeper store_id mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_nd20() -> io::Result<()> {
        store_id_mismatch_refuses()
    }

    #[test]
    fn store_id_mismatch_refuses() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let identity = root.path().join("identity");
        let data = root.path().join("data");
        let another = root.path().join("another");
        let keeper = KeeperId(1);
        assert!(
            StoreIdentity::open(
                &identity,
                &data,
                keeper,
                StoreMount::Reopen,
                || unreachable!()
            )
            .is_err()
        );
        let mounted = StoreIdentity::open(&identity, &data, keeper, StoreMount::Enroll, || Ok(()))?;
        assert!(
            StoreIdentity::open(
                &identity,
                &data,
                keeper,
                StoreMount::Reopen,
                || unreachable!()
            )
            .is_err()
        );
        drop(mounted);
        assert!(
            StoreIdentity::open(
                &identity,
                &data,
                keeper,
                StoreMount::Enroll,
                || unreachable!()
            )
            .is_err()
        );
        drop(StoreIdentity::open(
            &identity,
            &data,
            keeper,
            StoreMount::Reopen,
            || unreachable!(),
        )?);
        assert!(
            StoreIdentity::open(
                &identity,
                &data,
                KeeperId(2),
                StoreMount::Reopen,
                || unreachable!()
            )
            .is_err()
        );
        assert!(
            StoreIdentity::open(
                &identity,
                &another,
                keeper,
                StoreMount::Reopen,
                || unreachable!()
            )
            .is_err()
        );
        let other_identity = root.path().join("other_identity");
        drop(StoreIdentity::open(
            &other_identity,
            &another,
            keeper,
            StoreMount::Enroll,
            || Ok(()),
        )?);
        let error = StoreIdentity::open(
            &identity,
            &another,
            keeper,
            StoreMount::Reopen,
            || unreachable!(),
        )
        .err();
        assert!(error.is_some_and(|error| error.to_string().contains("store_id mismatch")));
        Ok(())
    }

    #[test]
    fn legacy_format_refused() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let identity = root.path().join("identity");
        let data = root.path().join("data");
        fs::create_dir(&data)?;
        fs::write(data.join("KEEPER"), OLD_MAGIC)?;
        let error = StoreIdentity::open(
            &identity,
            &data,
            KeeperId(1),
            StoreMount::Reopen,
            || unreachable!(),
        )
        .err();
        assert!(error.is_some_and(|error| error.to_string().contains("LKKEEP06")));
        Ok(())
    }
}
