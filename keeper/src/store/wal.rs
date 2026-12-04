use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use logkeeper_contract::SegmentId;

use crate::core::Segments;

use super::change::Change;
use super::checkpoint::{Checkpoint, SlotCuts};
use super::durability;
use super::format::{Frame, corrupt, frame, open_append, publish, read_frame};

const WAL_MAGIC: &[u8; 8] = b"LKSEGW20";
const HEADER_BYTES: u64 = 17;

pub(super) fn header(generation: u64) -> [u8; HEADER_BYTES as usize] {
    let mut bytes = [0; HEADER_BYTES as usize];
    bytes[..8].copy_from_slice(WAL_MAGIC);
    bytes[8] = logkeeper_proto::wire::VERSION;
    bytes[9..].copy_from_slice(&generation.to_be_bytes());
    bytes
}

pub(super) struct Wal {
    pub dir: PathBuf,
    pub generation: u64,
    pub checkpointed: u64,
    pub bytes: u64,
    pub dirty: HashSet<SegmentId>,
    file: File,
}

impl Wal {
    pub(super) fn open(dir: &Path, segments: &mut Segments) -> io::Result<Self> {
        match fs::symlink_metadata(dir.join("segments.wal")) {
            Ok(_) => return Err(corrupt("unsupported legacy segments.wal format; segmented WAL required")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }

        fs::create_dir_all(dir.join("slots"))?;
        durability::sync_directory(dir)?;
        let (cut, slot_cuts) = Checkpoint::load(dir, segments)?;
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(digits) = name.strip_prefix("wal-") else { continue };
            if name.ends_with(".tmp") {
                continue;
            }
            let generation = digits.parse::<u64>().ok()
                .filter(|n| *n > 0 && name == wal_name(*n))
                .ok_or_else(|| corrupt("invalid WAL segment name"))?;
            files.insert(generation, entry.path());
        }
        let first = after(cut)?;
        let last = match files.last_key_value() {
            Some((&last, _)) if last >= first => last,
            _ if cut == 0 && slot_cuts.is_empty() => {
                let file = create_segment(dir, first)?;
                return Ok(Self {
                    dir: dir.to_owned(), generation: first, checkpointed: cut,
                    bytes: 0, dirty: HashSet::new(), file,
                });
            }
            _ => return Err(corrupt("missing WAL tail after checkpoint")),
        };
        if slot_cuts.values().any(|generation| *generation >= last) {
            return Err(corrupt("slot checkpoint beyond the closed WAL"));
        }
        let mut dirty = HashSet::new();
        for generation in first..=last {
            let path = files.get(&generation).ok_or_else(|| corrupt("missing WAL generation"))?;
            replay(path, generation, generation == last, &slot_cuts, segments, &mut dirty)?;
        }
        let path = files.get(&last).expect("last WAL exists");
        let file = open_append(path)?;
        let bytes = file.metadata()?.len() - HEADER_BYTES;
        for (_, path) in files.range(..=cut) {
            fs::remove_file(path)?;
        }
        durability::sync_directory(dir)?;
        Ok(Self { dir: dir.to_owned(), generation: last, checkpointed: cut, bytes, dirty, file })
    }

    pub(super) fn write(&mut self, changes: &[(Change, u64)]) -> io::Result<()> {
        let mut out = BufWriter::new(&self.file);
        for (change, _) in changes {
            let body = change.encode();
            frame(&mut out, &body)?;
            self.bytes += 8 + body.len() as u64;
            self.dirty.insert(change.id());
        }
        out.flush()
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        durability::sync_data(&self.file)
    }

    pub(super) fn rotate(&mut self) -> io::Result<()> {
        let next = after(self.generation)?;
        let file = create_segment(&self.dir, next)?;
        self.generation = next;
        self.bytes = 0;
        self.file = file;
        Ok(())
    }
}

pub(super) fn wal_name(generation: u64) -> String {
    format!("wal-{generation:020}")
}

pub(super) fn remove_covered(dir: &Path, previous: u64, cut: u64) -> io::Result<()> {
    for generation in after(previous)?..=cut {
        fs::remove_file(dir.join(wal_name(generation)))?;
    }
    durability::sync_directory(dir)
}

fn create_segment(dir: &Path, generation: u64) -> io::Result<File> {
    let name = wal_name(generation);
    publish(dir, &name, |file| file.write_all(&header(generation)))?;
    open_append(&dir.join(name))
}

fn after(generation: u64) -> io::Result<u64> {
    generation.checked_add(1).ok_or_else(|| corrupt("WAL generation overflow"))
}

fn replay(
    path: &Path,
    generation: u64,
    active: bool,
    slot_cuts: &SlotCuts,
    segments: &mut Segments,
    dirty: &mut HashSet<SegmentId>,
) -> io::Result<()> {
    let file = OpenOptions::new().read(true).write(active).open(path)?;
    let mut input = BufReader::new(&file);
    let mut found = [0; HEADER_BYTES as usize];
    match input.read_exact(&mut found) {
        Ok(()) if found == header(generation) => {}
        Ok(()) => return Err(corrupt("unsupported WAL format or wrong generation")),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(corrupt("unsupported or incomplete WAL format"));
        }
        Err(e) => return Err(e),
    }
    loop {
        let start = input.stream_position()?;
        match read_frame(&mut input)? {
            Frame::Eof => return Ok(()),
            Frame::Torn if active => {
                file.set_len(start)?;
                return durability::sync_file(&file);
            }
            Frame::Torn => return Err(corrupt("incomplete closed WAL segment")),
            Frame::Complete(body) => {
                let change = Change::decode(&body).ok_or_else(|| corrupt("invalid WAL event"))?;
                let id = change.id();
                dirty.insert(id);
                // The global floor still advances when this removal has
                // already been reflected in a newer per-slot checkpoint.
                if slot_cuts.get(&id).is_some_and(|cut| generation <= *cut) {
                    if let Change::Forget { issued_ms, .. } = change {
                        segments.restore_genesis_floor(issued_ms);
                    }
                } else {
                    change.apply(segments, 0);
                }
            }
        }
    }
}
