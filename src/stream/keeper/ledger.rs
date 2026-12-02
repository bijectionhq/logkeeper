//! The keeper's ledger: the leaves of each stream's committed records.
//!
//! Each stream has an append-only file of its leaves from LSN 1, kept beside
//! the WAL in `DATA/history/<stream>.leaves`. It is derived data: a leaf is
//! appended only for a record at or below the keeper's head, which is
//! committed and immutable, so every keeper holding a record derives the same
//! leaf. The ledger never changes the keeper's stream state or WAL, so it
//! needs no rollback.
//!
//! The leaves of retained records can be recomputed after a crash. Periodic
//! durable frontier checkpoints bound the tail scanned on first use. A trim
//! is decided only after its leaf prefix and frontier are durable. A keeper
//! that never held a prefix (a learner, or a lagging
//! keeper that synced past a trimmed prefix) has a gap below its floor. A Sync
//! fills it from its first missing leaf; the leaves install once the root over
//! them and the keeper's own records equals the stored certified head's.
//! Departed and deleted streams remove their file. Design:
//! `verification/writer-driven-endgame.md`, sections 4.4, 5.3 and 8.

pub(super) mod proof;

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use bytes::Bytes;
use journal_history::{Leaf, Timing, TreeHead, merkle::Frontier};
use sha2::{Digest as _, Sha256};

use super::{
    durability::{sync_data, sync_directory},
    state::{ExtentReader, Stream, original},
    wal::atomic_file,
};
use crate::stream::{codec, wire::*};

const DIRECTORY: &str = "history";
const LEAF_BYTES: usize = 129;
pub(super) const RECORD_BYTES: usize = 4 + LEAF_BYTES;
pub(super) const FRONTIER_INTERVAL: u64 = 4096;
const FRONTIER_MAGIC: &[u8; 8] = b"LKFRTIER";
const FRONTIER_HEADER: usize = 8 + 16 + 8;
const MAX_FRONTIER_BYTES: usize = FRONTIER_HEADER + u64::BITS as usize * 32 + 4;
const SEED_COPY_RECORDS: usize = 256;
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
    durable: u64,
    torn: bool,
    #[cfg(test)]
    replayed: u64,
}

impl Leaves {
    fn append(&mut self, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
        let mut file = OpenOptions::new().append(true).open(&self.path)?;
        if self.torn {
            file.set_len(leaf_offset(self.ingested)?)?;
        }
        self.torn = true;
        write(&mut file)?;
        self.torn = false;
        Ok(())
    }

    fn checkpoint(&mut self, id: StreamId) -> io::Result<()> {
        if self.ingested > self.durable {
            // Publish coverage only after the exact leaf prefix is durable.
            sync_data(&File::open(&self.path)?)?;
            let frontier = encode_frontier(id, &self.frontiers.history);
            atomic_file(&self.path.with_extension("frontier"), |file| {
                file.write_all(&frontier)
            })?;
            self.durable = self.ingested;
        }
        Ok(())
    }
}

/// Leaves `first..next` received in a Sync, staged on disk, not yet verified.
struct Seeding {
    path: PathBuf,
    file: File,
    first: u64,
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
        // Unpublished files do not survive a restart. Sync the directory so a
        // frontier visible after a process crash stays published on power loss.
        for entry in fs::read_dir(&directory)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "seed" || extension == "tmp")
            {
                fs::remove_file(path)?;
            }
        }
        sync_directory(&directory)?;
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
        // Reads inside a journal round can see its pending WAL entries.
        self.ingest_through(id, state, reader, through, false)
    }

    /// Ingest once the WAL covering this view is durable.
    pub(super) fn ingest_durable(
        &mut self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
    ) -> io::Result<()> {
        self.ingest_through(id, state, reader, u64::MAX, true)
    }

    fn ingest_through(
        &mut self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
        through: u64,
        wal_durable: bool,
    ) -> io::Result<()> {
        if state.deleted || state.departed {
            return Ok(());
        }
        let file = load(&mut self.files, &self.directory, id, state)?;
        if wal_durable
            && (file.ingested - file.durable >= FRONTIER_INTERVAL
                || file.durable + 1 < state.view.floor.0)
        {
            file.checkpoint(id)?;
        }
        let limit = through.min(state.view.head.0);
        while file.ingested < limit && file.ingested + 1 >= state.view.floor.0 {
            let base = if wal_durable {
                file.durable
            } else {
                file.ingested
            };
            let boundary = base.saturating_add(FRONTIER_INTERVAL);
            let end = limit.min(boundary);
            let mut bytes = Vec::with_capacity((end - file.ingested) as usize * RECORD_BYTES);
            let mut frontiers = file.frontiers.clone();
            for at in file.ingested + 1..=end {
                let leaf = leaf_of(state, id, Lsn(at), reader)?;
                bytes.extend_from_slice(&encode_leaf(&leaf));
                frontiers.push(&leaf);
            }
            file.append(|file| file.write_all(&bytes))?;
            file.frontiers = frontiers;
            file.ingested = end;
            if wal_durable && end == boundary {
                file.checkpoint(id)?;
            }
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
        self.ingest_through(id, state, reader, through.0, true)?;
        load(&mut self.files, &self.directory, id, state)?.checkpoint(id)
    }

    /// Forget a deleted or departed stream's leaves.
    pub(super) fn remove(&mut self, id: StreamId) {
        self.files.remove(&id);
        self.seeds.remove(&id);
        for extension in ["leaves", "frontier", "seed", "tmp"] {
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
        Ok(file.durable + 1 >= state.view.floor.0)
    }

    /// How many leaves a loaded ledger has written for `id`. Those bytes stay
    /// in place until the stream's ledger is removed.
    pub(super) fn written(&self, id: StreamId) -> Option<u64> {
        self.files.get(&id).map(|file| file.ingested)
    }

    /// The stored leaf at `at`, or `None` when the ledger has not written it.
    /// A leaf that fails its checksum is `InvalidData`.
    pub(super) fn leaf(&mut self, id: StreamId, state: &Stream, at: Lsn) -> io::Result<Option<Leaf>> {
        let file = load(&mut self.files, &self.directory, id, state)?;
        if at.0 == 0 || at.0 > file.ingested {
            return Ok(None);
        }
        Ok(read_leaves(&file.path, id, at.0, at.0)?.pop())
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
                .is_some_and(|file| file.durable + 1 < state.view.floor.0)
    }

    #[cfg(test)]
    pub(in crate::stream::keeper) fn replayed_leaves(&self, id: StreamId) -> u64 {
        self.files[&id].replayed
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

    /// Extend the published frontier with retained acceptances and the proposed repair bytes.
    pub(super) fn accepted_root(
        &mut self,
        id: StreamId,
        state: &Stream,
        through: Lsn,
        repair: (Epoch, &[Bytes]),
        reader: &mut ExtentReader,
    ) -> io::Result<Option<Digest>> {
        let (epoch, copied) = repair;
        let span = through.0.saturating_sub(state.view.head.0);
        if span == 0
            || span > FRONTIER_INTERVAL
            || through.0.saturating_sub(state.view.tail.0) != copied.len() as u64
        {
            return Ok(None);
        }
        self.ingest_durable(id, state, reader)?;
        let file = loaded(&mut self.files, id)?;
        if file.ingested != state.view.head.0 || file.durable + 1 < state.view.floor.0 {
            return Ok(None);
        }
        let mut roots = file.frontiers.clone();
        let mut bytes = 0usize;
        for position in state.view.head.0 + 1..=through.0 {
            let at = Lsn(position);
            let leaf = if at <= state.view.tail {
                let Some(record) = state.record(at) else { return Ok(None); };
                bytes = bytes.saturating_add(record.len());
                if bytes > codec::PAGE_BYTES {
                    return Ok(None);
                }
                leaf_of(state, id, at, reader)?
            } else {
                let record = &copied[(position - state.view.tail.0 - 1) as usize];
                bytes = bytes.saturating_add(record.len());
                if bytes > codec::PAGE_BYTES {
                    return Ok(None);
                }
                leaf_from(id, at, epoch, false, record.clone())?
            };
            roots.push(&leaf);
        }
        Ok(Some(roots.history.root()))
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
        let Some(certified) = certified_suffix(id, state) else {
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

    /// Answer a `Leaves` page through the keeper's head or certified suffix.
    pub(super) fn page(
        &mut self,
        id: StreamId,
        state: Option<&Stream>,
        from: Lsn,
        max: u32,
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
        if from.0 == 0 || from > head {
            return refuse(Refusal::AboveHead { head });
        }
        if from.0 > ingested {
            return refuse(Refusal::Gap { head: Lsn(ingested) });
        }
        let max = (max as usize).clamp(1, LEAF_PAGE) as u64;
        let end = head.0.min(ingested).min(from.0.saturating_add(max - 1));
        let mut leaves = read_leaves(&file.path, id, from.0, end.min(file.ingested))?;
        let start = from.0.saturating_sub(file.ingested + 1) as usize;
        let stop = end.saturating_sub(file.ingested) as usize;
        leaves.extend_from_slice(&above[start..stop]);
        Ok(Reply::Leaves { leaves })
    }

    /// Stage a Sync's leaves even before the completing Sync publishes its floor.
    /// Install them only at the published floor, under the stored certified head.
    pub(super) fn fill(
        &mut self,
        id: StreamId,
        state: &Stream,
        reader: &mut ExtentReader,
        requested_floor: Lsn,
        mut leaves: &[Leaf],
    ) -> io::Result<()> {
        if state.deleted || state.departed || (leaves.is_empty() && !self.seeds.contains_key(&id)) {
            return Ok(());
        }
        let floor = state.view.floor.0;
        let target = requested_floor.0.max(floor);
        let file = load(&mut self.files, &self.directory, id, state)?;
        let missing = file.ingested + 1;
        if missing >= target {
            if file.durable + 1 < floor {
                file.checkpoint(id)?;
            }
            self.abandon(id);
            return Ok(());
        }
        // A spare can already hold a prefix of the pages the writer sends.
        if let Some(first) = leaves.first() {
            let held = missing.saturating_sub(first.at.0).min(leaves.len() as u64);
            leaves = &leaves[held as usize..];
        }
        if leaves.first().is_some_and(|leaf| leaf.at.0 == missing) {
            let path = self.directory.join(file_name(id, "seed"));
            let handle = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)?;
            self.seeds.insert(
                id,
                Seeding {
                    path,
                    file: handle,
                    first: missing,
                    next: missing,
                    frontiers: file.frontiers.clone(),
                },
            );
        }
        let Some(seeding) = self.seeds.get_mut(&id) else {
            return Ok(());
        };
        if seeding.first != missing {
            self.abandon(id);
            return Ok(());
        }
        if leaves.first().is_some_and(|leaf| leaf.at.0 != seeding.next) {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(leaves.len() * RECORD_BYTES);
        let mut frontiers = seeding.frontiers.clone();
        let mut next = seeding.next;
        for leaf in leaves {
            if leaf.stream != id || leaf.at.0 != next || next >= target || !leaf.valid() {
                self.abandon(id);
                return Ok(());
            }
            bytes.extend_from_slice(&encode_leaf(leaf));
            frontiers.push(leaf);
            next += 1;
        }
        if let Err(error) = seeding.file.write_all(&bytes) {
            self.abandon(id);
            return Err(error);
        }
        seeding.frontiers = frontiers;
        seeding.next = next;
        let Some(certified) = state
            .view
            .certified
            .as_ref()
            .and_then(|certificate| certificate.statement.head().copied())
            .filter(|head| {
                head.stream == id
                    && next == floor
                    && (floor - 1..=state.view.head.0).contains(&head.size)
            })
        else {
            return Ok(());
        };

        // Install only leaves a certified root and this keeper's own retained
        // records confirm.
        let mut extended = seeding.frontiers.clone();
        for at in floor..=certified.size {
            extended.push(&leaf_of(state, id, Lsn(at), reader)?);
        }
        if extended.history.root() != certified.root {
            self.abandon(id);
            return Ok(());
        }
        // Keep the old prefix in place. Only the exact, certified staged suffix
        // is copied. The checkpoint publishes it before an admission can use it.
        let mut seeding = self.seeds.remove(&id).expect("staged seed");
        let copied = file.append(|out| copy_seed(id, &mut seeding, out));
        let _ = fs::remove_file(&seeding.path);
        copied?;
        file.frontiers = seeding.frontiers;
        file.ingested = floor - 1;
        file.checkpoint(id)?;
        self.ingest_durable(id, state, reader)
    }

    fn abandon(&mut self, id: StreamId) {
        if let Some(seeding) = self.seeds.remove(&id) {
            let _ = fs::remove_file(seeding.path);
        }
    }

    /// The offline verifier audits the old bytes a live load can skip.
    pub(super) fn audit_frontier(&self, id: StreamId) -> io::Result<()> {
        let path = self.directory.join(file_name(id, "leaves"));
        let expected = read_frontier(&path, id)?;
        if expected.size() == 0 {
            return Ok(());
        }
        let mut reader = BufReader::new(File::open(path)?);
        let mut record = [0; RECORD_BYTES];
        let mut actual = Frontier::default();
        for at in 1..=expected.size() {
            reader.read_exact(&mut record)?;
            let leaf = decode_leaf(id, &record)
                .filter(|leaf| leaf.at.0 == at)
                .ok_or_else(|| invalid("damaged history ledger"))?;
            actual.push(leaf.hash());
        }
        if actual != expected {
            return Err(invalid("history ledger differs from its frontier"));
        }
        Ok(())
    }
}

fn copy_seed(id: StreamId, seed: &mut Seeding, out: &mut File) -> io::Result<()> {
    if seed.file.metadata()?.len() != leaf_offset(seed.next - seed.first)? {
        return Err(invalid("incorrect staged history length"));
    }
    seed.file.rewind()?;
    let mut buffer = [0; SEED_COPY_RECORDS * RECORD_BYTES];
    let mut first = seed.first;
    while first < seed.next {
        let count = (seed.next - first).min(SEED_COPY_RECORDS as u64) as usize;
        let bytes = &mut buffer[..count * RECORD_BYTES];
        seed.file.read_exact(bytes)?;
        for (index, record) in bytes.as_chunks::<RECORD_BYTES>().0.iter().enumerate() {
            if decode_leaf(id, record).is_none_or(|leaf| leaf.at.0 != first + index as u64) {
                return Err(invalid("damaged staged history leaf"));
            }
        }
        out.write_all(bytes)?;
        first += count as u64;
    }
    Ok(())
}

fn certified_suffix(id: StreamId, state: &Stream) -> Option<TreeHead> {
    let view = &state.view;
    view.certified
        .as_ref()
        .and_then(|certificate| certificate.statement.head().copied())
        .filter(|head| head.stream == id && view.head.0 < head.size && head.size <= view.tail.0)
}

fn file_name(id: StreamId, extension: &str) -> String {
    format!("{:032x}.{extension}", id.0)
}

fn loaded(files: &mut HashMap<StreamId, Leaves>, id: StreamId) -> io::Result<&mut Leaves> {
    files
        .get_mut(&id)
        .ok_or_else(|| invalid("history ledger is not loaded"))
}

/// Resume from the durable frontier and scan at most one ordinary ingest batch.
/// Bytes outside that batch, including a seed interrupted before publication,
/// can be recreated from retained records or a new Sync.
fn load<'a>(
    files: &'a mut HashMap<StreamId, Leaves>,
    directory: &Path,
    id: StreamId,
    state: &Stream,
) -> io::Result<&'a mut Leaves> {
    if !files.contains_key(&id) {
        let path = directory.join(file_name(id, "leaves"));
        let history = read_frontier(&path, id)?;
        let durable = history.size();
        // A first use can follow new decisions in this journal round. Bytes
        // beyond the previous durable head could belong to a failed round.
        let (Lsn(previous_head), _) = state.signed;
        let created = !path.exists();
        if durable > previous_head || (durable != 0 && created) {
            return Err(invalid("history frontier has no committed leaf prefix"));
        }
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
            ingested: durable,
            frontiers: Frontiers { history },
            durable,
            torn: false,
            #[cfg(test)]
            replayed: 0,
        };
        let length = file.metadata()?.len();
        let offset = leaf_offset(durable)?;
        if length < offset {
            return Err(invalid(
                "history ledger is shorter than its durable frontier",
            ));
        }
        if durable + 1 >= state.view.floor.0 {
            let end = previous_head
                .min(durable.saturating_add(FRONTIER_INTERVAL))
                .min(length / RECORD_BYTES as u64);
            file.seek(SeekFrom::Start(offset))?;
            let mut reader = BufReader::new(&mut file);
            let mut record = [0; RECORD_BYTES];
            for at in durable + 1..=end {
                reader.read_exact(&mut record)?;
                #[cfg(test)]
                {
                    leaves.replayed += 1;
                }
                let Some(leaf) = decode_leaf(id, &record).filter(|leaf| leaf.at.0 == at) else {
                    break;
                };
                leaves.frontiers.push(&leaf);
                leaves.ingested = at;
            }
        }
        let kept = leaf_offset(leaves.ingested)?;
        if kept != length {
            file.set_len(kept)?;
        }
        files.insert(id, leaves);
    }
    loaded(files, id)
}

fn leaf_offset(size: u64) -> io::Result<u64> {
    size.checked_mul(RECORD_BYTES as u64)
        .ok_or_else(|| invalid("invalid history ledger offset"))
}

fn encode_frontier(id: StreamId, frontier: &Frontier) -> Vec<u8> {
    let mut bytes =
        Vec::with_capacity(FRONTIER_HEADER + frontier.size().count_ones() as usize * 32 + 4);
    bytes.extend_from_slice(FRONTIER_MAGIC);
    bytes.extend_from_slice(&id.0.to_be_bytes());
    bytes.extend_from_slice(&frontier.size().to_be_bytes());
    for root in frontier.peaks() {
        bytes.extend_from_slice(&root);
    }
    let crc = crc32fast::hash(&bytes);
    bytes.extend_from_slice(&crc.to_be_bytes());
    bytes
}

fn read_frontier(path: &Path, id: StreamId) -> io::Result<Frontier> {
    let file = match File::open(path.with_extension("frontier")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Frontier::default()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FRONTIER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let damaged = || invalid("damaged history frontier");
    if !(FRONTIER_HEADER + 4..=MAX_FRONTIER_BYTES).contains(&bytes.len()) {
        return Err(damaged());
    }
    let (body, crc) = bytes.split_at(bytes.len() - 4);
    if crc32fast::hash(body).to_be_bytes() != crc
        || &body[..8] != FRONTIER_MAGIC
        || body[8..24] != id.0.to_be_bytes()
    {
        return Err(damaged());
    }
    let size = u64::from_be_bytes(body[24..FRONTIER_HEADER].try_into().unwrap());
    let (peaks, extra) = body[FRONTIER_HEADER..].as_chunks::<32>();
    if !extra.is_empty() {
        return Err(damaged());
    }
    Frontier::from_peaks(size, peaks).ok_or_else(damaged)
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
    leaf_from(id, at, record.epoch, record.timed, record.read(reader)?)
}

/// The leaf of the committed record at `at` whose stored bytes are `bytes`.
pub(super) fn leaf_from(
    id: StreamId,
    at: Lsn,
    epoch: Epoch,
    timed: bool,
    bytes: Bytes,
) -> io::Result<Leaf> {
    if timed {
        let (evidence, _) = original(bytes, id, at, epoch)?;
        let original = evidence.origin.original;
        return Ok(Leaf {
            stream: id,
            at,
            writer_epoch: epoch,
            payload_sha256: original.payload_sha256,
            timing: Some(evidence.timing()),
        });
    }
    Ok(Leaf {
        stream: id,
        at,
        writer_epoch: epoch,
        payload_sha256: Sha256::digest(&bytes).into(),
        timing: None,
    })
}

/// The stored leaves `from..=through` of `id` in the data directory `data`, for
/// a reader outside the WAL thread. It reads the leaves the ledger reports it has
/// written, `written`, or without that the leaves its published frontier covers:
/// bytes past them may be a torn tail the next load cuts. A leaf that fails its
/// checksum or names another position reads as `None`.
pub(super) fn stored_leaves(
    data: &Path,
    id: StreamId,
    from: u64,
    through: u64,
    written: Option<u64>,
) -> io::Result<Vec<(u64, Option<Leaf>)>> {
    let path = data.join(DIRECTORY).join(file_name(id, "leaves"));
    let written = match written {
        Some(written) => written,
        None => read_frontier(&path, id)?.size(),
    };
    let through = through.min(written);
    if from == 0 || from > through {
        return Ok(Vec::new());
    }
    let mut file = File::open(&path)?;
    file.seek(SeekFrom::Start(leaf_offset(from - 1)?))?;
    let mut reader = BufReader::new(file);
    let mut record = [0; RECORD_BYTES];
    let mut leaves = Vec::new();
    for at in from..=through {
        let leaf = match reader.read_exact(&mut record) {
            Ok(()) => decode_leaf(id, &record).filter(|leaf| leaf.at.0 == at),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => None,
            Err(error) => return Err(error),
        };
        leaves.push((at, leaf));
    }
    Ok(leaves)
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

/// A v6 floor may pass only records whose leaves already survive a crash.
pub(super) fn may_discard(through: u64, leaves_durable: u64) -> bool {
    super::plan::leaves_cover(through, leaves_durable)
}
pub(super) use keeper06::{LEAF_WORD, LeafCoverage, LeafFill, Ledger06};

mod keeper06 {
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Seek, SeekFrom, Write},
        path::{Path, PathBuf},
    };

    use crate::stream::{
        codec::invalid,
        keeper::wal_bytes::{checksum, encode_u32},
        wire::StreamId,
    };

    pub(in crate::stream::keeper) const LEAF_WORD: u64 = 36;

    pub(in crate::stream::keeper) struct LeafFill {
        pub stream: StreamId,
        /// The number of leaves the earlier image already retains.
        pub previous: u64,
        pub values: Vec<[u8; 32]>,
    }

    pub(in crate::stream::keeper) struct Ledger06 {
        root: PathBuf,
    }

    pub(in crate::stream::keeper) enum LeafCoverage {
        Complete,
        Missing { through: u64 },
        Damaged,
    }

    impl Ledger06 {
        pub fn open(data: &Path) -> io::Result<Self> {
            let root = data.join("leaves-v6");
            super::super::wal::directories06(&root)?;
            Ok(Self { root })
        }

        fn path(&self, stream: StreamId) -> PathBuf {
            self.root.join(format!("{:032x}.leaf", stream.0))
        }

        /// The old published image reads only `previous` words. A suffix from
        /// an abandoned floor change is replaced before publishing a new one.
        pub fn fill(&self, fill: &LeafFill) -> io::Result<u64> {
            if fill.values.is_empty() {
                return Ok(fill.previous);
            }
            let start = offset(fill.previous)?;
            let mut file = OpenOptions::new()
                .create(fill.previous == 0)
                .truncate(false)
                .read(true)
                .write(true)
                .open(self.path(fill.stream))?;
            if file.metadata()?.len() < start {
                return Err(invalid("LKKEEP06 leaf ledger has a gap"));
            }
            file.set_len(start)?;
            file.seek(SeekFrom::Start(start))?;
            let mut position = fill.previous;
            for leaf in &fill.values {
                position = position
                    .checked_add(1)
                    .ok_or_else(|| invalid("LKKEEP06 leaf ledger exhausted"))?;
                file.write_all(&encode_leaf_word(fill.stream, position, leaf))?;
            }
            super::super::durability::sync_full(&file)?;
            if fill.previous == 0 {
                super::super::durability::sync_full_directory(&self.root)?;
            }
            Ok(position)
        }

        #[cfg(test)]
        pub fn compare(
            &self,
            stream: StreamId,
            leaves: impl IntoIterator<Item = [u8; 32]>,
        ) -> io::Result<bool> {
            Ok(matches!(
                self.coverage(stream, leaves)?,
                LeafCoverage::Complete
            ))
        }

        pub fn coverage(
            &self,
            stream: StreamId,
            leaves: impl IntoIterator<Item = [u8; 32]>,
        ) -> io::Result<LeafCoverage> {
            let mut leaves = leaves.into_iter().peekable();
            if leaves.peek().is_none() {
                return Ok(LeafCoverage::Complete);
            }
            let mut file = match File::open(self.path(stream)) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(LeafCoverage::Missing { through: 0 });
                }
                Err(error) => return Err(error),
            };
            for (position, leaf) in (1..).zip(leaves) {
                let mut word = [0; LEAF_WORD as usize];
                match file.read_exact(&mut word) {
                    Ok(()) => (),
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        return Ok(LeafCoverage::Missing {
                            through: position - 1,
                        });
                    }
                    Err(error) => return Err(error),
                }
                if word != encode_leaf_word(stream, position, &leaf) {
                    return Ok(LeafCoverage::Damaged);
                }
            }
            Ok(LeafCoverage::Complete)
        }
    }

    fn offset(position: u64) -> io::Result<u64> {
        position
            .checked_mul(LEAF_WORD)
            .ok_or_else(|| invalid("LKKEEP06 leaf ledger too large"))
    }

    fn encode_leaf_word(
        stream: StreamId,
        position: u64,
        leaf: &[u8; 32],
    ) -> [u8; LEAF_WORD as usize] {
        let mut word = [0; LEAF_WORD as usize];
        let mut identity = [0; 24];
        identity[..16].copy_from_slice(&stream.0.to_be_bytes());
        identity[16..].copy_from_slice(&position.to_be_bytes());
        word[..32].copy_from_slice(leaf);
        word[32..].copy_from_slice(&encode_u32(checksum(&identity, leaf)));
        word
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keeps_the_published_prefix_and_replaces_the_unpublished_suffix() -> io::Result<()> {
            let scratch = tempfile::tempdir()?;
            let ledger = Ledger06::open(scratch.path())?;
            let stream = StreamId(2);
            let a = [1; 32];
            let b = [2; 32];
            let c = [3; 32];
            assert_eq!(
                ledger.fill(&LeafFill {
                    stream,
                    previous: 0,
                    values: vec![a, b]
                })?,
                2
            );
            assert_eq!(
                ledger.fill(&LeafFill {
                    stream,
                    previous: 1,
                    values: vec![c]
                })?,
                2
            );
            assert!(ledger.compare(stream, [a, c])?);
            assert!(!ledger.compare(stream, [a, b])?);
            assert!(!ledger.compare(StreamId(3), [a, c])?);
            assert!(!ledger.compare(stream, [a, c, a])?);
            Ok(())
        }
    }
}
