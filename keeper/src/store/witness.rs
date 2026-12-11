use std::io::{self, Write};
use std::path::Path;

use super::format::publish;

const WITNESS_MAGIC: &[u8; 8] = &super::format::store_magic(b"LKWITN:");

/// Reads the last signed witness time, refusing damaged or unsupported files.
pub(super) fn read_witness(dir: &Path) -> io::Result<Option<i64>> {
    let bytes = match std::fs::read(dir.join("witness")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if bytes.len() < 8 || &bytes[..8] != WITNESS_MAGIC {
        return Err(super::format::corrupt("unsupported witness format"));
    }
    let body: [u8; 12] = bytes[8..]
        .try_into()
        .map_err(|_| super::format::corrupt("invalid witness length"))?;
    let at = &body[..8];
    let crc = u32::from_be_bytes(body[8..].try_into().expect("fixed width"));
    if crc32fast::hash(at) != crc {
        return Err(super::format::corrupt("witness checksum mismatch"));
    }
    Ok(Some(i64::from_be_bytes(
        at.try_into().expect("fixed width"),
    )))
}

pub(super) fn write_witness(dir: &Path, at_us: i64) -> io::Result<()> {
    let at = at_us.to_be_bytes();
    publish(dir, "witness", |file| {
        file.write_all(WITNESS_MAGIC)?;
        file.write_all(&at)?;
        file.write_all(&crc32fast::hash(&at).to_be_bytes())
    })
}
