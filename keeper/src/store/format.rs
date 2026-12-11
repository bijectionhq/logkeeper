// All keeper store files cut over together.
use logkeeper_proto::wire::STORE_VERSION;

pub(super) const fn store_magic(kind: &[u8; 7]) -> [u8; 8] {
    [
        kind[0],
        kind[1],
        kind[2],
        kind[3],
        kind[4],
        kind[5],
        kind[6],
        STORE_VERSION,
    ]
}

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use super::durability;

const MAX_FRAME: usize = 256 << 20;

pub(super) fn corrupt(detail: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("keeper store: {detail}"),
    )
}

/// Make new directories and the parent entries that name them durable.
pub(super) fn ensure_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let parent = dir
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_dir(parent)?;
    match std::fs::create_dir(dir) {
        Ok(()) => durability::sync_directory(parent),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {
            durability::sync_directory(parent)
        }
        Err(e) => Err(e),
    }
}

/// Publish a complete file and sync its name. A leftover temp file is never read.
pub(super) fn publish(
    dir: &Path,
    name: &str,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    let mut file = File::create(&tmp)?;
    write(&mut file)?;
    durability::sync_file(&file)?;
    drop(file);
    std::fs::rename(tmp, dir.join(name))?;
    durability::sync_directory(dir)
}

pub(super) fn frame(out: &mut impl Write, body: &[u8]) -> io::Result<()> {
    if body.len() > MAX_FRAME {
        return Err(corrupt("frame exceeds size limit"));
    }
    out.write_all(&(body.len() as u32).to_be_bytes())?;
    out.write_all(&crc32fast::hash(body).to_be_bytes())?;
    out.write_all(body)
}

pub(super) enum Frame {
    Eof,
    Torn,
    Complete(Vec<u8>),
}

pub(super) fn read_frame(input: &mut impl Read) -> io::Result<Frame> {
    let mut bytes = [0; 8];
    if !read_complete(input, &mut bytes[..1])? {
        return Ok(Frame::Eof);
    }
    if !read_complete(input, &mut bytes[1..])? {
        return Ok(Frame::Torn);
    }
    let len = u32::from_be_bytes(bytes[..4].try_into().expect("fixed width")) as usize;
    let crc = u32::from_be_bytes(bytes[4..].try_into().expect("fixed width"));
    if len > MAX_FRAME {
        return Err(corrupt("invalid frame length"));
    }
    // Allocate up to the bytes actually present, even for a torn large frame.
    let mut body = Vec::new();
    if input.take(len as u64).read_to_end(&mut body)? != len {
        return Ok(Frame::Torn);
    }
    if crc32fast::hash(&body) != crc {
        return Err(corrupt("frame checksum mismatch"));
    }
    Ok(Frame::Complete(body))
}

pub(super) fn required_frame(input: &mut impl Read) -> io::Result<Vec<u8>> {
    match read_frame(input)? {
        Frame::Complete(body) => Ok(body),
        Frame::Eof | Frame::Torn => Err(corrupt("incomplete checkpoint frame")),
    }
}

fn read_complete(input: &mut impl Read, bytes: &mut [u8]) -> io::Result<bool> {
    match input.read_exact(bytes) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).open(path)
}
