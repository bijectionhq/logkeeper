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
    /// Interim (P5 serves history through the proof reads): the key set and
    /// signer of `Request::Authenticated`.
    #[cfg(feature = "stream")]
    legacy: Option<legacy::Authentication>,
}

/// The roots of one frontier, over the leaf hashes and, while the legacy
/// protocol lasts, over the legacy leaf hashes.
#[derive(Clone, Default)]
struct Frontiers {
    history: Frontier,
    #[cfg(feature = "stream")]
    legacy: crate::stream::authenticated::Frontier,
}

impl Frontiers {
    fn push(&mut self, leaf: &Leaf) {
        self.history.push(leaf.hash());
        #[cfg(feature = "stream")]
        self.legacy.push(legacy::leaf(leaf).hash());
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
            #[cfg(feature = "stream")]
            legacy: None,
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

    /// Answer a proof read: `Leaves`, `Path` or `Consistency`. Any holder
    /// serves it, members, learners and lone survivors alike.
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
        let head = state.view.head;
        let file = load(&mut self.files, &self.directory, id, state)?;
        let ingested = file.ingested;
        let gap = Refusal::Gap {
            head: Lsn(ingested),
        };
        let above = Refusal::AboveHead { head };
        match *request {
            Request::Leaves { from, max, .. } => {
                if from.0 == 0 || from > head {
                    return refuse(above);
                }
                if from.0 > ingested {
                    return refuse(gap);
                }
                let max = (max as usize).clamp(1, LEAF_PAGE) as u64;
                let end = head.0.min(ingested).min(from.0 + max - 1);
                Ok(Reply::Leaves {
                    leaves: read_leaves(&file.path, id, from.0, end)?,
                })
            }
            Request::Path { at, size, .. } => {
                if at.0 == 0 || at > size || size > head {
                    return refuse(above);
                }
                if size.0 > ingested {
                    return refuse(gap);
                }
                let tree = tree(&file.path, id, size.0)?;
                match (tree.leaf(at)?, tree.inclusion(at, size.0)) {
                    (Some(leaf), Ok(path)) => Ok(Reply::Path { leaf, path }),
                    _ => refuse(above),
                }
            }
            Request::Consistency { earlier, later, .. } => {
                if earlier > later || later > head {
                    return refuse(above);
                }
                if later.0 > ingested {
                    return refuse(gap);
                }
                let tree = tree(&file.path, id, later.0)?;
                match (tree.root_at(earlier.0), tree.consistency(earlier.0, later.0)) {
                    (Ok(root), Ok(path)) => Ok(Reply::Consistency { root, path }),
                    _ => refuse(above),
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

fn tree(path: &Path, id: StreamId, size: u64) -> io::Result<Tree<Leaf>> {
    let mut tree = Tree::default();
    tree.extend(read_leaves(path, id, 1, size)?)
        .map_err(|_| invalid("damaged history ledger"))?;
    Ok(tree)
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
            timing: Some(Timing {
                exclusive_cutoff_micros: original.exclusive_journal_cutoff_micros,
                receiver_certificate_sha256: original.original_receiver_certificate_sha256,
                quorum_sync_upper_micros: evidence.quorum_upper_micros(),
                evidence_sha256: evidence.digest(),
            }),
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

/// Interim (P5 deletes `stream::authenticated` and serves history through
/// the proof reads): `Request::Authenticated`, signed with the operator's
/// legacy key set.
#[cfg(feature = "stream")]
pub(super) mod legacy {
    use std::sync::Arc;

    use super::*;
    use crate::stream::authenticated::{
        self, Frontier, Head, KeeperKeys, SignedHead, Signer,
        protocol::{self, AuthReply, AuthRequest, LEAF_PAGE},
    };

    /// The operator-installed signing key of this keeper and the fleet's key set.
    pub struct Authentication {
        pub signer: Signer,
        pub keys: Arc<KeeperKeys>,
    }

    pub(super) fn leaf(leaf: &Leaf) -> authenticated::Leaf {
        authenticated::Leaf {
            stream: leaf.stream,
            at: leaf.at,
            writer_epoch: leaf.writer_epoch,
            payload_sha256: leaf.payload_sha256,
            timing: leaf.timing.map(|timing| authenticated::Timing {
                exclusive_cutoff_micros: timing.exclusive_cutoff_micros,
                receiver_certificate_sha256: timing.receiver_certificate_sha256,
                quorum_sync_upper_micros: timing.quorum_sync_upper_micros,
                evidence_sha256: timing.evidence_sha256,
            }),
        }
    }

    fn unleaf(leaf: &authenticated::Leaf) -> Leaf {
        Leaf {
            stream: leaf.stream,
            at: leaf.at,
            writer_epoch: leaf.writer_epoch,
            payload_sha256: leaf.payload_sha256,
            timing: leaf.timing.map(|timing| Timing {
                exclusive_cutoff_micros: timing.exclusive_cutoff_micros,
                receiver_certificate_sha256: timing.receiver_certificate_sha256,
                quorum_sync_upper_micros: timing.quorum_sync_upper_micros,
                evidence_sha256: timing.evidence_sha256,
            }),
        }
    }

    impl Ledger {
        pub(in crate::stream::keeper) fn with_legacy(
            mut self,
            authentication: Authentication,
        ) -> io::Result<Self> {
            if authentication.signer.journal() != authentication.keys.journal
                || !authentication.keys.valid()
            {
                return Err(invalid(
                    "the history signer and key set name different journals",
                ));
            }
            self.legacy = Some(authentication);
            Ok(self)
        }

        pub(in crate::stream::keeper) fn answer(
            &mut self,
            id: StreamId,
            state: Option<&Stream>,
            body: &[u8],
            reader: &mut ExtentReader,
        ) -> io::Result<Reply> {
            let Some(legacy) = self.legacy.as_ref() else {
                return protocol::encode(&AuthReply::Unsupported).map(Reply::Authenticated);
            };
            let journal = legacy.signer.journal();
            let signer_keeper = legacy.signer.keeper();
            let keys = legacy.keys.clone();
            let Ok(request) = protocol::decode::<AuthRequest>(body) else {
                return Ok(Reply::Refused(Refusal::Unauthorized));
            };
            let Some(state) = state else {
                return Ok(Reply::Refused(Refusal::NotFound));
            };
            if state.deleted {
                return Ok(Reply::Refused(Refusal::Deleted));
            }
            if state.departed {
                return Ok(Reply::Refused(Refusal::Departed));
            }
            self.ingest(id, state, reader, u64::MAX)?;
            let view = &state.view;
            let floor = view.floor;
            let head = view.head;
            let ingested = load(&mut self.files, &self.directory, id, state)?.ingested;
            let missing = AuthReply::Missing { ingested, floor };
            let reply = match request {
                AuthRequest::Status => AuthReply::Status {
                    ingested,
                    floor,
                    complete: ingested + 1 >= floor.0,
                },
                AuthRequest::Sign { size } => {
                    if !view.ensemble.contains(&signer_keeper) {
                        return Ok(Reply::Refused(Refusal::NotSynced));
                    }
                    if size > head.0 {
                        return Ok(Reply::Refused(Refusal::AboveHead { head }));
                    }
                    match self.legacy_root(id, state, size)? {
                        None => missing,
                        Some(root) => {
                            let head = Head {
                                journal,
                                stream: id,
                                size,
                                root,
                                ensemble: view.ensemble,
                            };
                            let signer = &self.legacy.as_ref().expect("legacy signer").signer;
                            AuthReply::Signed {
                                head,
                                signature: signer.sign(&head),
                            }
                        }
                    }
                }
                AuthRequest::Leaves { from, through } => {
                    if from.0 == 0 || from > head {
                        return Ok(Reply::Refused(Refusal::AboveHead { head }));
                    }
                    if from.0 > ingested {
                        missing
                    } else {
                        let end = through
                            .min(head.0)
                            .min(ingested)
                            .min(from.0 + LEAF_PAGE as u64 - 1);
                        let path = &load(&mut self.files, &self.directory, id, state)?.path;
                        AuthReply::Leaves(
                            read_leaves(path, id, from.0, end)?
                                .iter()
                                .map(leaf)
                                .collect(),
                        )
                    }
                }
                AuthRequest::Path { at, size } => {
                    if at.0 == 0 || at.0 > size || size > head.0 {
                        return Ok(Reply::Refused(Refusal::AboveHead { head }));
                    }
                    match self.legacy_tree(id, state, size)? {
                        None => missing,
                        Some(tree) => match (tree.leaf(at), tree.inclusion(at, size)) {
                            (Some(leaf), Ok(path)) => AuthReply::Path { leaf: *leaf, path },
                            _ => return Ok(Reply::Refused(Refusal::AboveHead { head })),
                        },
                    }
                }
                AuthRequest::Consistency { earlier, later } => {
                    if earlier > later || later > head.0 {
                        return Ok(Reply::Refused(Refusal::AboveHead { head }));
                    }
                    match self.legacy_tree(id, state, later)? {
                        None => missing,
                        Some(tree) => match tree.consistency(earlier, later) {
                            Ok(path) => AuthReply::Consistency(path),
                            Err(_) => return Ok(Reply::Refused(Refusal::AboveHead { head })),
                        },
                    }
                }
                AuthRequest::Seed { from, leaves, head } => {
                    let leaves: Vec<Leaf> = leaves.iter().map(unleaf).collect();
                    let size = head.as_ref().map(|signed| signed.head.size);
                    let accept = |size: u64, roots: &Frontiers| {
                        head.is_some_and(|signed: SignedHead| {
                            signed.head.stream == id
                                && signed.head.journal == journal
                                && signed.head.size == size
                                && signed.head.root == roots.legacy.root()
                                && signed.verify(&keys).is_ok()
                        })
                    };
                    match self.seed(id, state, reader, from.0, &leaves, size, accept)? {
                        Ok(ingested) => AuthReply::Seeded { ingested },
                        Err(refusal) => return Ok(Reply::Refused(refusal)),
                    }
                }
            };
            Ok(Reply::Authenticated(protocol::encode(&reply)?))
        }

        fn legacy_root(
            &mut self,
            id: StreamId,
            state: &Stream,
            size: u64,
        ) -> io::Result<Option<authenticated::Hash>> {
            let file = load(&mut self.files, &self.directory, id, state)?;
            if size == file.ingested {
                return Ok(Some(file.frontiers.legacy.root()));
            }
            if size > file.ingested {
                return Ok(None);
            }
            let mut frontier = Frontier::default();
            for stored in read_leaves(&file.path, id, 1, size)? {
                frontier.push(leaf(&stored).hash());
            }
            Ok(Some(frontier.root()))
        }

        fn legacy_tree(
            &mut self,
            id: StreamId,
            state: &Stream,
            size: u64,
        ) -> io::Result<Option<authenticated::Tree>> {
            let file = load(&mut self.files, &self.directory, id, state)?;
            if size > file.ingested {
                return Ok(None);
            }
            let mut tree = authenticated::Tree::default();
            tree.extend(read_leaves(&file.path, id, 1, size)?.iter().map(leaf))
                .map_err(|_| invalid("damaged history ledger"))?;
            Ok(Some(tree))
        }
    }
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
