use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use logkeeper_contract::SegmentId;

use super::change::{Change, Published, Replay};
use super::checkpoint::{Checkpoint, Cuts};
use super::durability;
use super::format::{Frame, corrupt, frame, open_append, publish, read_frame};

const WAL_MAGIC: &[u8; 8] = &super::format::store_magic(b"LKSEGW:");
const HEADER_BYTES: u64 = 16;

pub(super) fn header(generation: u64) -> [u8; HEADER_BYTES as usize] {
    let mut bytes = [0; HEADER_BYTES as usize];
    bytes[..8].copy_from_slice(WAL_MAGIC);
    bytes[8..].copy_from_slice(&generation.to_be_bytes());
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
    pub(super) fn open(dir: &Path, state: &mut Published) -> io::Result<Self> {
        Self::open_with_sync(dir, state, durability::sync_data)
    }

    pub(super) fn open_with_sync(
        dir: &Path,
        state: &mut Published,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<Self> {
        validate_entries(dir)?;

        fs::create_dir_all(dir.join("slots"))?;
        fs::create_dir_all(dir.join("advances"))?;
        durability::sync_directory(dir)?;
        let cuts = Checkpoint::load(dir, state)?;
        let cut = cuts.cut;
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(digits) = name.strip_prefix("wal-") else {
                continue;
            };
            if name.ends_with(".tmp") {
                continue;
            }
            let generation = digits
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0 && name == wal_name(*n))
                .ok_or_else(|| corrupt("invalid WAL segment name"))?;
            files.insert(generation, entry.path());
        }
        let first = after(cut)?;
        let last = match files.last_key_value() {
            Some((&last, _)) if last >= first => last,
            _ if cut == 0 && cuts.slots.is_empty() && cuts.advances.is_empty() => {
                if !cuts.has_manifest {
                    super::source_wal::SourceWals::initialize(dir)?;
                    super::source_lease::SourceLeases::initialize(dir)?;
                    state.advances = crate::advances::AdvanceFeed::fresh()?;
                    Checkpoint {
                        cut: 0,
                        floor: 0,
                        slots: Vec::new(),
                        advance_generation: state.advances.generation(),
                        advances: Default::default(),
                    }
                    .save(dir)?;
                }
                let file = create_segment(dir, first)?;
                return Ok(Self {
                    dir: dir.to_owned(),
                    generation: first,
                    checkpointed: cut,
                    bytes: 0,
                    dirty: HashSet::new(),
                    file,
                });
            }
            _ => return Err(corrupt("missing WAL tail after checkpoint")),
        };
        if !cuts.has_manifest {
            let path = files
                .get(&first)
                .ok_or_else(|| corrupt("missing WAL generation"))?;
            read_header(&mut File::open(path)?, first)?;
            return Err(corrupt("missing keeper checkpoint generation"));
        }
        if cuts
            .slots
            .values()
            .chain(cuts.advances.values())
            .any(|generation| *generation >= last)
        {
            return Err(corrupt("checkpoint image beyond the closed WAL"));
        }
        let mut dirty = HashSet::new();
        for generation in first..=last {
            let path = files
                .get(&generation)
                .ok_or_else(|| corrupt("missing WAL generation"))?;
            replay(
                path,
                generation,
                generation == last,
                &cuts,
                state,
                &mut dirty,
            )?;
        }
        let path = files.get(&last).expect("last WAL exists");
        let file = open_append(path)?;
        let bytes = file.metadata()?.len() - HEADER_BYTES;
        // A complete frame can survive a process exit before its group sync.
        // Make the validated active tail durable before publishing its replay.
        if bytes != 0 {
            sync(&file)?;
        }
        for (_, path) in files.range(..=cut) {
            fs::remove_file(path)?;
        }
        durability::sync_directory(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
            generation: last,
            checkpointed: cut,
            bytes,
            dirty,
            file,
        })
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

/// Refuse unrecognized entries while allowing files a crash can leave
/// between a durable write and its atomic rename.
fn validate_entries(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let kind = entry.file_type()?;
        let known = name.to_str().is_some_and(|name| {
            if kind.is_dir() {
                return matches!(
                    name,
                    "slots" | "advances" | "advance-source" | "advance-lease" | "advance-owner"
                );
            }
            if !kind.is_file() {
                return false;
            }
            let name = name.strip_suffix(".tmp").unwrap_or(name);
            matches!(name, "keeper.lock" | "checkpoint" | "witness")
                || name
                    .strip_prefix("wal-")
                    .and_then(|digits| digits.parse::<u64>().ok())
                    .is_some_and(|n| n > 0 && name == wal_name(n))
        });
        if !known {
            return Err(corrupt(&format!(
                "unsupported keeper store entry {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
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
    generation
        .checked_add(1)
        .ok_or_else(|| corrupt("WAL generation overflow"))
}

fn read_header(input: &mut impl Read, generation: u64) -> io::Result<()> {
    let mut found = [0; HEADER_BYTES as usize];
    match input.read_exact(&mut found) {
        Ok(()) if found == header(generation) => Ok(()),
        Ok(()) => Err(corrupt("unsupported WAL format or wrong generation")),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            Err(corrupt("unsupported or incomplete WAL format"))
        }
        Err(e) => Err(e),
    }
}

fn replay(
    path: &Path,
    generation: u64,
    active: bool,
    cuts: &Cuts,
    state: &mut Published,
    dirty: &mut HashSet<SegmentId>,
) -> io::Result<()> {
    let file = OpenOptions::new().read(true).write(active).open(path)?;
    let mut input = BufReader::new(&file);
    read_header(&mut input, generation)?;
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
                let replay = if cuts.slots.get(&id).is_some_and(|cut| generation <= *cut) {
                    Replay::SlotCovered
                } else {
                    Replay::All
                };
                let advance_covered = change.advance_shard().is_some_and(|key| {
                    cuts.advances
                        .get(&key)
                        .is_some_and(|cut| generation <= *cut)
                });
                change
                    .apply(state, 0, replay, advance_covered)
                    .map_err(|refusal| corrupt(&format!("WAL replay refused: {refusal:?}")))?;
            }
        }
    }
}
