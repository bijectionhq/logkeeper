//! The keeper's ledger: the leaves of each stream's committed records.
//!
//! Each stream has an append-only file of its leaves from LSN 1, kept beside
//! the WAL in `DATA/history/<stream>.leaves`. It is derived data: a leaf is
//! appended only for a record at or below the keeper's head, which is
//! committed and immutable, so every keeper holding a record derives the same
//! leaf. The ledger never changes the keeper's stream state or WAL, so it
//! needs no rollback.
//!
//! The leaves of retained records can be recomputed after a crash, so ordinary
//! ingestion does not sync. A trim is decided only after the leaves it discards
//! are durable. A keeper that never held a prefix (a learner, or a lagging
//! keeper that synced past a trimmed prefix) has a gap below its floor. A Sync
//! fills it from its first missing leaf; the leaves install once the root over
//! them and the keeper's own records equals the stored certified head's.
//! Departed and deleted streams remove their file. Design:
//! `verification/writer-driven-endgame.md`, sections 4.4, 5.3 and 8.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use bytes::Bytes;
use journal_history::{
    Leaf, Timing,
    merkle::{Frontier, Tree},
};
use sha2::{Digest as _, Sha256};

use super::{
    durability::{sync_data, sync_directory},
    state::{ExtentReader, Stream},
};
use crate::stream::wire::*;

const DIRECTORY: &str = "history";
const LEAF_BYTES: usize = 129;
const RECORD_BYTES: usize = 4 + LEAF_BYTES;
/// Most leaves one `Leaves` reply carries.
pub(super) const LEAF_PAGE: usize = 1024;

pub(super) struct Ledger {
    directory: PathBuf,
    files: HashMap<StreamId, Leaves>,
    seeds: HashMap<StreamId, Seeding>,
}

/// The root of one prefix of the leaves.
#[derive(Clone, Default)]
struct Frontiers {
    history: Frontier,
}

impl Frontiers {
    fn push(&mut self, leaf: &Leaf) {
        self.history.push(leaf.hash());
    }
}

/// The leaves `1..=ingested` of one stream. The file is opened per use, so a
/// keeper with many streams holds no descriptor per stream.
struct Leaves {
    path: PathBuf,
    ingested: u64,
    frontiers: Frontiers,
    dirty: bool,
}

/// Leaves `first..next` received in a Sync, staged on disk, not yet verified.
struct Seeding {
    path: PathBuf,
    file: File,
    next: u64,
    frontiers: Frontiers,
}

impl Ledger {
    pub(super) fn open(data: &Path) -> io::Result<Self> {
        let directory = data.join(DIRECTORY);
        if !directory.is_dir() {
            fs::create_dir_all(&directory)?;
            sync_directory(data)?;
        }
        // Unverified seeds do not survive a restart. The writer syncs them again.
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "seed")
            {
                fs::remove_file(path)?;
            }
        }
        Ok(Self {
            directory,
            files: HashMap::new(),
            seeds: HashMap::new(),
        })
    }

    /// Append the leaves of newly committed records, up to `through` and the
    /// keeper's head. Stops at a gap below the floor.
    pub(super) fn ingest(
        &mut self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
        through: u64,
    ) -> io::Result<()> {
        if state.deleted || state.departed {
            return Ok(());
        }
        let file = load(&mut self.files, &self.directory, id, state)?;
        let limit = through.min(state.view.head.0);
        let mut bytes = Vec::new();
        while file.ingested < limit {
            let at = file.ingested + 1;
            if at < state.view.floor.0 {
                break;
            }
            let leaf = leaf_of(state, id, Lsn(at), reader)?;
            bytes.extend_from_slice(&encode_leaf(&leaf));
            file.frontiers.push(&leaf);
            file.ingested = at;
        }
        if !bytes.is_empty() {
            if let Err(error) = append(&file.path, &bytes) {
                // The file may hold a torn suffix. Reload it before the next use.
                self.files.remove(&id);
                return Err(error);
            }
            file.dirty = true;
        }
        Ok(())
    }

    /// Make every leaf a trim through `through` discards durable before the trim
    /// is decided. A keeper with a gap trims without them; it already needs a seed.
    pub(super) fn prepare_trim(
        &mut self,
        id: StreamId,
        state: &Stream,
        through: Lsn,
        reader: &mut ExtentReader,
    ) -> io::Result<()> {
        self.ingest(id, state, reader, through.0)?;
        let file = load(&mut self.files, &self.directory, id, state)?;
        if file.dirty {
            sync_data(&File::open(&file.path)?)?;
            file.dirty = false;
        }
        Ok(())
    }

    /// Forget a deleted or departed stream's leaves.
    pub(super) fn remove(&mut self, id: StreamId) {
        self.files.remove(&id);
        self.seeds.remove(&id);
        for extension in ["leaves", "seed"] {
            let _ = fs::remove_file(self.directory.join(file_name(id, extension)));
        }
    }

    /// Whether the keeper holds every leaf below its floor, so it can derive
    /// every leaf through its head.
    pub(super) fn complete(&mut self, id: StreamId, state: &Stream) -> io::Result<bool> {
        if state.deleted || state.departed {
            return Ok(false);
        }
        let file = load(&mut self.files, &self.directory, id, state)?;
        Ok(file.ingested + 1 >= state.view.floor.0)
    }

    /// Whether the stream's ledger is loaded and lacks leaves below its floor.
    /// It never loads one, so a scrape costs no I/O; a ledger loads on its
    /// stream's first round or proof read after a restart.
    pub(super) fn known_incomplete(&self, id: StreamId, state: &Stream) -> bool {
        !state.deleted
            && !state.departed
            && self
                .files
                .get(&id)
                .is_some_and(|file| file.ingested + 1 < state.view.floor.0)
    }

    /// The root of the committed leaves through `size`, or `None` when the
    /// ledger does not hold them.
    pub(super) fn root(
        &mut self,
        id: StreamId,
        state: &Stream,
        size: u64,
    ) -> io::Result<Option<Digest>> {
        let file = load(&mut self.files, &self.directory, id, state)?;
        if size == file.ingested {
            return Ok(Some(file.frontiers.history.root()));
        }
        if size > file.ingested {
            return Ok(None);
        }
        let mut frontier = Frontier::default();
        for leaf in read_leaves(&file.path, id, 1, size)? {
            frontier.push(leaf.hash());
        }
        Ok(Some(frontier.root()))
    }

    /// Derive the locally published root without updating the ledger or WAL.
    pub(super) fn published_root(
        &self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
    ) -> io::Result<Option<Digest>> {
        let head = state.view.head.0;
        if let Some(file) = self.files.get(&id).filter(|file| file.ingested == head) {
            return Ok(Some(file.frontiers.history.root()));
        }
        let mut frontier = Frontier::default();
        let floor = state.view.floor.0;
        if floor > 1 {
            let mut leaves = match File::open(self.directory.join(file_name(id, "leaves"))) {
                Ok(file) => BufReader::new(file),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            let mut record = [0; RECORD_BYTES];
            for at in 1..floor {
                match leaves.read_exact(&mut record) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                    Err(error) => return Err(error),
                }
                let Some(leaf) = decode_leaf(id, &record).filter(|leaf| leaf.at.0 == at) else {
                    return Ok(None);
                };
                frontier.push(leaf.hash());
            }
        }
        for at in floor..=head {
            frontier.push(leaf_of(state, id, Lsn(at), reader)?.hash());
        }
        Ok(Some(frontier.root()))
    }

    /// The leaves of the records above this keeper's head through its stored
    /// certified head, when its own records there are the certified ones: the
    /// root over its ledger and those records equals the certified root. Every
    /// record at or below a certified head is committed, so a lone survivor
    /// serves them although it never learned their publication (section 9).
    /// Empty otherwise. They are derived on each use and never stored.
    pub(super) fn above_head(
        &mut self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
    ) -> io::Result<Vec<Leaf>> {
        let view = &state.view;
        let Some(certified) = view
            .certified
            .as_ref()
            .and_then(|certificate| certificate.statement.head().copied())
            .filter(|head| {
                head.stream == id && view.head.0 < head.size && head.size <= view.tail.0
            })
        else {
            return Ok(Vec::new());
        };
        if state.deleted || state.departed {
            return Ok(Vec::new());
        }
        self.ingest(id, state, reader, u64::MAX)?;
        let file = load(&mut self.files, &self.directory, id, state)?;
        if file.ingested != view.head.0 {
            return Ok(Vec::new());
        }
        let mut frontier = file.frontiers.history.clone();
        let mut leaves = Vec::new();
        for at in view.head.0 + 1..=certified.size {
            let Ok(leaf) = leaf_of(state, id, Lsn(at), reader) else {
                return Ok(Vec::new());
            };
            frontier.push(leaf.hash());
            leaves.push(leaf);
        }
        Ok(if frontier.root() == certified.root {
            leaves
        } else {
            Vec::new()
        })
    }

    /// Answer a proof read: `Leaves`, `Path` or `Consistency`. Any holder
    /// serves it, members, learners and lone survivors alike, through its head
    /// or the certified head above it ([`Self::above_head`]).
    pub(super) fn read(
        &mut self,
        id: StreamId,
        state: Option<&Stream>,
        request: &Request,
        reader: &mut ExtentReader,
    ) -> io::Result<Reply> {
        let refuse = |refusal| Ok(Reply::Refused(refusal));
        let Some(state) = state else {
            return refuse(Refusal::NotFound);
        };
        if state.deleted {
            return refuse(Refusal::Deleted);
        }
        if state.departed {
            return refuse(Refusal::Departed);
        }
        self.ingest(id, state, reader, u64::MAX)?;
        let above = self.above_head(id, state, reader)?;
        let head = Lsn(state.view.head.0 + above.len() as u64);
        let file = load(&mut self.files, &self.directory, id, state)?;
        // The stored leaves, then the certified ones above the head.
        let ingested = if above.is_empty() {
            file.ingested
        } else {
            head.0
        };
        let stored = file.ingested;
        let leaves = |from: u64, through: u64| -> io::Result<Vec<Leaf>> {
            let mut leaves = read_leaves(&file.path, id, from, through.min(stored))?;
            leaves.extend(
                above
                    .iter()
                    .filter(|leaf| (from.max(stored + 1)..=through).contains(&leaf.at.0))
                    .copied(),
            );
            Ok(leaves)
        };
        let tree = |size: u64| -> io::Result<Tree<Leaf>> {
            let mut tree = Tree::default();
            tree.extend(leaves(1, size)?)
                .map_err(|_| invalid("damaged history ledger"))?;
            Ok(tree)
        };
        let gap = Refusal::Gap {
            head: Lsn(ingested),
        };
        let beyond = Refusal::AboveHead { head };
        match *request {
            Request::Leaves { from, max, .. } => {
                if from.0 == 0 || from > head {
                    return refuse(beyond);
                }
                if from.0 > ingested {
                    return refuse(gap);
                }
                let max = (max as usize).clamp(1, LEAF_PAGE) as u64;
                let end = head.0.min(ingested).min(from.0 + max - 1);
                Ok(Reply::Leaves {
                    leaves: leaves(from.0, end)?,
                })
            }
            Request::Path { at, size, .. } => {
                if at.0 == 0 || at > size || size > head {
                    return refuse(beyond);
                }
                if size.0 > ingested {
                    return refuse(gap);
                }
                let tree = tree(size.0)?;
                match (tree.leaf(at)?, tree.inclusion(at, size.0)) {
                    (Some(leaf), Ok(path)) => Ok(Reply::Path { leaf, path }),
                    _ => refuse(beyond),
                }
            }
            Request::Consistency { earlier, later, .. } => {
                if earlier > later || later > head {
                    return refuse(beyond);
                }
                if later.0 > ingested {
                    return refuse(gap);
                }
                let tree = tree(later.0)?;
                match (
                    tree.root_at(earlier.0),
                    tree.consistency(earlier.0, later.0),
                ) {
                    (Ok(root), Ok(path)) => Ok(Reply::Consistency { root, path }),
                    _ => refuse(beyond),
                }
            }
            _ => refuse(Refusal::Unauthorized),
        }
    }

    /// Fill the gap below the floor with a Sync's `leaves`, which start at the
    /// first missing leaf. They install once they reach the floor and the root
    /// over them and the keeper's own records through the stored certified
    /// head equals that head's root.
    pub(super) fn fill(
        &mut self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
        leaves: &[Leaf],
    ) -> io::Result<()> {
        let Some(first) = leaves.first() else {
            return Ok(());
        };
        if state.deleted || state.departed {
            return Ok(());
        }
        let certified = state
            .view
            .certified
            .as_ref()
            .and_then(|certificate| certificate.statement.head().copied())
            .filter(|head| head.stream == id);
        self.seed(
            id,
            state,
            reader,
            first.at.0,
            leaves,
            certified.map(|head| head.size),
            |_, roots| certified.is_some_and(|head| head.root == roots.history.root()),
        )
        .map(drop)
    }

    /// Stage leaves from `from`, restarting the seed when `from` is the first
    /// missing leaf. Once the seed reaches the floor and `size` is known, the
    /// frontiers through `size` over the seed and the keeper's own records go
    /// to `accept`, and the seed installs when it accepts.
    #[allow(clippy::too_many_arguments)]
    fn seed(
        &mut self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
        from: u64,
        leaves: &[Leaf],
        size: Option<u64>,
        accept: impl FnOnce(u64, &Frontiers) -> bool,
    ) -> io::Result<Result<u64, Refusal>> {
        let floor = state.view.floor.0;
        let local_head = state.view.head.0;
        let file = load(&mut self.files, &self.directory, id, state)?;
        let ingested = file.ingested;
        if ingested + 1 >= floor {
            self.abandon(id);
            return Ok(Ok(ingested));
        }
        if from == ingested + 1 {
            let path = self.directory.join(file_name(id, "seed"));
            let handle = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)?;
            self.seeds.insert(
                id,
                Seeding {
                    path,
                    file: handle,
                    next: ingested + 1,
                    frontiers: file.frontiers.clone(),
                },
            );
        }
        let Some(seeding) = self.seeds.get_mut(&id) else {
            return Ok(Err(Refusal::Gap {
                head: Lsn(ingested),
            }));
        };
        if from != seeding.next {
            return Ok(Err(Refusal::Gap {
                head: Lsn(seeding.next - 1),
            }));
        }
        let mut bytes = Vec::with_capacity(leaves.len() * RECORD_BYTES);
        let mut frontiers = seeding.frontiers.clone();
        let mut next = seeding.next;
        for leaf in leaves {
            if leaf.stream != id || leaf.at.0 != next || next >= floor || !leaf.valid() {
                self.abandon(id);
                return Ok(Err(Refusal::Conflict {
                    head: Lsn(ingested),
                }));
            }
            bytes.extend_from_slice(&encode_leaf(leaf));
            frontiers.push(leaf);
            next += 1;
        }
        seeding.file.write_all(&bytes)?;
        seeding.frontiers = frontiers;
        seeding.next = next;
        let Some(size) = size.filter(|_| seeding.next == floor) else {
            return Ok(Ok(ingested));
        };

        // Install only leaves a certified root and this keeper's own retained
        // records confirm.
        if size + 1 < floor || size > local_head {
            return Ok(Ok(ingested));
        }
        let mut extended = seeding.frontiers.clone();
        for at in floor..=size {
            extended.push(&leaf_of(state, id, Lsn(at), reader)?);
        }
        if !accept(size, &extended) {
            self.abandon(id);
            return Ok(Err(Refusal::Conflict {
                head: Lsn(ingested),
            }));
        }
        // The staged bytes are read back through the page cache and become durable
        // with the file's sync below, so the staging file itself needs no sync: a
        // crash before that sync leaves at most a prefix of verified leaves, and an
        // unverified seed is discarded on restart anyway.
        let seeding = self.seeds.remove(&id).expect("staged seed");
        let mut staged = Vec::new();
        File::open(&seeding.path)?.read_to_end(&mut staged)?;
        let file = loaded(&mut self.files, id)?;
        if let Err(error) =
            append(&file.path, &staged).and_then(|()| sync_data(&File::open(&file.path)?))
        {
            self.files.remove(&id);
            return Err(error);
        }
        file.frontiers = seeding.frontiers;
        file.ingested = floor - 1;
        file.dirty = false;
        let _ = fs::remove_file(&seeding.path);
        self.ingest(id, state, reader, u64::MAX)?;
        Ok(Ok(loaded(&mut self.files, id)?.ingested))
    }

    fn abandon(&mut self, id: StreamId) {
        if let Some(seeding) = self.seeds.remove(&id) {
            let _ = fs::remove_file(seeding.path);
        }
    }
}

fn file_name(id: StreamId, extension: &str) -> String {
    format!("{:032x}.{extension}", id.0)
}

fn loaded(files: &mut HashMap<StreamId, Leaves>, id: StreamId) -> io::Result<&mut Leaves> {
    files
        .get_mut(&id)
        .ok_or_else(|| invalid("history ledger is not loaded"))
}

/// Load a stream's leaves on first use. A torn or damaged suffix is cut, and
/// leaves above the keeper's head are dropped; both are recomputed from
/// retained records or, below the floor, synced again.
fn load<'a>(
    files: &'a mut HashMap<StreamId, Leaves>,
    directory: &Path,
    id: StreamId,
    state: &Stream,
) -> io::Result<&'a mut Leaves> {
    if !files.contains_key(&id) {
        let path = directory.join(file_name(id, "leaves"));
        let created = !path.exists();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        if created {
            sync_directory(directory)?;
        }
        let mut leaves = Leaves {
            path,
            ingested: 0,
            frontiers: Frontiers::default(),
            dirty: false,
        };
        let length = file.metadata()?.len();
        {
            let mut reader = BufReader::new(&mut file);
            let mut record = [0; RECORD_BYTES];
            while (leaves.ingested + 1) * (RECORD_BYTES as u64) <= length
                && leaves.ingested < state.view.head.0
            {
                reader.read_exact(&mut record)?;
                let Some(leaf) =
                    decode_leaf(id, &record).filter(|leaf| leaf.at.0 == leaves.ingested + 1)
                else {
                    break;
                };
                leaves.frontiers.push(&leaf);
                leaves.ingested += 1;
            }
        }
        let kept = leaves.ingested * RECORD_BYTES as u64;
        if kept != length {
            file.set_len(kept)?;
            leaves.dirty = true;
        }
        files.insert(id, leaves);
    }
    loaded(files, id)
}

fn append(path: &Path, bytes: &[u8]) -> io::Result<()> {
    OpenOptions::new().append(true).open(path)?.write_all(bytes)
}

fn read_leaves(path: &Path, id: StreamId, from: u64, through: u64) -> io::Result<Vec<Leaf>> {
    if from == 0 || from > through {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start((from - 1) * RECORD_BYTES as u64))?;
    let mut reader = BufReader::new(file);
    let mut record = [0; RECORD_BYTES];
    let mut leaves = Vec::with_capacity((through - from + 1).min(LEAF_PAGE as u64) as usize);
    for at in from..=through {
        reader.read_exact(&mut record)?;
        let leaf = decode_leaf(id, &record)
            .filter(|leaf| leaf.at.0 == at)
            .ok_or_else(|| invalid("damaged history ledger"))?;
        leaves.push(leaf);
    }
    Ok(leaves)
}

/// The leaf of the retained committed record at `at`.
pub(super) fn leaf_of(
    state: &Stream,
    id: StreamId,
    at: Lsn,
    reader: &mut ExtentReader,
) -> io::Result<Leaf> {
    let record = state
        .record(at)
        .ok_or_else(|| invalid("missing retained record for its leaf"))?;
    if record.timed {
        let (evidence, _) = record.original(reader, id, at)?;
        let original = evidence.origin.original;
        return Ok(Leaf {
            stream: id,
            at,
            writer_epoch: record.epoch,
            payload_sha256: original.payload_sha256,
            timing: Some(evidence.timing()),
        });
    }
    let payload: Bytes = record.read(reader)?;
    Ok(Leaf {
        stream: id,
        at,
        writer_epoch: record.epoch,
        payload_sha256: Sha256::digest(&payload).into(),
        timing: None,
    })
}

fn encode_leaf(leaf: &Leaf) -> [u8; RECORD_BYTES] {
    let mut record = [0; RECORD_BYTES];
    let body = &mut record[4..];
    body[..8].copy_from_slice(&leaf.at.0.to_be_bytes());
    body[8..16].copy_from_slice(&leaf.writer_epoch.0.to_be_bytes());
    body[16..48].copy_from_slice(&leaf.payload_sha256);
    if let Some(timing) = leaf.timing {
        body[48] = 1;
        body[49..57].copy_from_slice(&timing.exclusive_cutoff_micros.to_be_bytes());
        body[57..89].copy_from_slice(&timing.receiver_certificate_sha256);
        body[89..97].copy_from_slice(&timing.quorum_sync_upper_micros.to_be_bytes());
        body[97..129].copy_from_slice(&timing.evidence_sha256);
    }
    let crc = crc32fast::hash(&record[4..]);
    record[..4].copy_from_slice(&crc.to_be_bytes());
    record
}

fn decode_leaf(stream: StreamId, record: &[u8; RECORD_BYTES]) -> Option<Leaf> {
    let body = &record[4..];
    if crc32fast::hash(body).to_be_bytes() != record[..4] {
        return None;
    }
    let field = |range: std::ops::Range<usize>| -> [u8; 8] { body[range].try_into().unwrap() };
    let hash = |range: std::ops::Range<usize>| -> Digest { body[range].try_into().unwrap() };
    let timing = match body[48] {
        0 if body[49..].iter().all(|byte| *byte == 0) => None,
        1 => Some(Timing {
            exclusive_cutoff_micros: i64::from_be_bytes(field(49..57)),
            receiver_certificate_sha256: hash(57..89),
            quorum_sync_upper_micros: i64::from_be_bytes(field(89..97)),
            evidence_sha256: hash(97..129),
        }),
        _ => return None,
    };
    let leaf = Leaf {
        stream,
        at: Lsn(u64::from_be_bytes(field(0..8))),
        writer_epoch: Epoch(u64::from_be_bytes(field(8..16))),
        payload_sha256: hash(16..48),
        timing,
    };
    leaf.valid().then_some(leaf)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_records_round_trip_and_reject_damage() {
        let stream = StreamId(9);
        let ordinary = Leaf {
            stream,
            at: Lsn(3),
            writer_epoch: Epoch(2),
            payload_sha256: [5; 32],
            timing: None,
        };
        let timed = Leaf {
            timing: Some(Timing {
                exclusive_cutoff_micros: 10,
                receiver_certificate_sha256: [6; 32],
                quorum_sync_upper_micros: 9,
                evidence_sha256: [7; 32],
            }),
            ..ordinary
        };
        for leaf in [ordinary, timed] {
            let mut record = encode_leaf(&leaf);
            assert_eq!(decode_leaf(stream, &record), Some(leaf));
            record[RECORD_BYTES - 1] ^= 1;
            assert_eq!(decode_leaf(stream, &record), None);
        }
        assert_eq!(RECORD_BYTES, 133);
    }
}
