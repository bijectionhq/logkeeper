//! INDEX selects a committed prefix of a row log and the first WAL segment to replay.
//! Each row replaces the previous row for its stream. Packs are reachable through
//! the latest rows, and only a durable INDEX can make a WAL prefix redundant.

use std::{
    collections::{HashMap, HashSet, VecDeque, hash_map::Entry},
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use bytes::{Buf, Bytes};

use super::chain::Chain;
use super::{
    checkpoint_bytes::{self, EXTENT_BYTES, Location},
    durability::{sync_directory, sync_file},
    state::{EXTENT_COPY_BYTES, Extent, ExtentReader, Payload, Record, Staging, Stream},
    wal::{SEGMENT_BYTES, atomic_file, read_frame, sequence},
    wal_bytes::{self, FRAME_HEADER_BYTES},
    wal_layout::{extent_fits, stored_length},
};
use crate::stream::{
    codec::{self, CheckpointChain, CheckpointStream, MAX_FRAME_BYTES, invalid},
    wire::{Epoch, Lsn, StreamId},
};

// Pack numbers occupy the low 63 bits. A timed extent uses the high bit.
const TIMED_EXTENT: u64 = 1 << 63;
const MANIFEST_MAGIC: &[u8; 8] = b"LKPACK04";
const MANIFEST_BODY_BYTES: usize = 24;
const MANIFEST_BYTES: usize = MANIFEST_MAGIC.len() + FRAME_HEADER_BYTES + MANIFEST_BODY_BYTES;

#[derive(Default)]
pub(super) struct Checkpoint {
    streams: HashMap<StreamId, Indexed>,
    log: Option<RowLog>,
    usage: IndexUsage,
    orphan_packs: Vec<PathBuf>,
    compaction_due: bool,
    #[cfg(test)]
    pub syncs: usize,
}

struct Indexed {
    snapshot: Snapshot,
    usage: RowUsage,
}

struct RowUsage {
    packs: HashSet<u64>,
    payload_bytes: u64,
    frame_bytes: u64,
}

#[derive(Default)]
struct IndexUsage {
    packs: HashMap<u64, PackUsage>,
    packed_bytes: u64,
    live_bytes: u64,
    index_bytes: u64,
}

#[derive(Default)]
struct PackUsage {
    rows: usize,
    bytes: u64,
    extent: Option<Arc<Extent>>,
}

impl IndexUsage {
    fn add(&mut self, row: &RowUsage) {
        self.live_bytes += row.payload_bytes;
        self.index_bytes += row.frame_bytes;
        for &seq in &row.packs {
            self.packs.entry(seq).or_default().rows += 1;
        }
    }

    fn remove(&mut self, row: &RowUsage, unused: &mut Vec<u64>) {
        self.live_bytes -= row.payload_bytes;
        self.index_bytes -= row.frame_bytes;
        for seq in &row.packs {
            let pack = self.packs.get_mut(seq).expect("indexed pack");
            pack.rows -= 1;
            if pack.rows == 0 {
                unused.push(*seq);
            }
        }
    }

    fn set_pack(&mut self, extent: Arc<Extent>, bytes: u64) {
        let pack = self.packs.get_mut(&extent.sequence).expect("indexed pack");
        pack.bytes = bytes;
        pack.extent = Some(extent);
        self.packed_bytes += bytes;
    }
}

impl Snapshot {
    fn encode(&self, pack: &mut Pack) -> io::Result<(Vec<u8>, RowUsage)> {
        let view = codec::encode_checkpoint_stream(&self.row)?;
        let retained =
            stored_length(self.records.len()).ok_or_else(|| invalid("too many indexed records"))?;
        let staged = match &self.staged {
            Some((from, floor, records)) if from.0 != 0 => {
                let count = stored_length(records.len())
                    .ok_or_else(|| invalid("too many indexed records"))?;
                Some((from.0, floor.0, count))
            }
            Some(_) => return Err(invalid("invalid stream index")),
            None => None,
        };
        let capacity = checkpoint_bytes::stream_index_len(
            view.len(),
            retained,
            staged.map(|(_, _, count)| count),
        )
        .ok_or_else(|| invalid("stream index too large"))?;
        let mut body = Vec::new();
        body.try_reserve_exact(capacity).map_err(io::Error::other)?;
        if !checkpoint_bytes::encode_stream_index_prefix(
            &mut body,
            self.stream.0,
            self.deleted,
            &view,
            retained,
        ) {
            return Err(invalid("invalid stream index"));
        }
        let mut packs = HashSet::new();
        let mut bytes = pack.index(&mut packs, &self.records, &mut body)?;
        checkpoint_bytes::encode_staged_index_prefix(&mut body, staged);
        if let Some((_, _, records)) = &self.staged {
            bytes += pack.index(&mut packs, records, &mut body)?;
        }
        debug_assert_eq!(body.len(), capacity);
        let usage = RowUsage {
            packs,
            payload_bytes: bytes,
            frame_bytes: frame_len(&body),
        };
        Ok((body, usage))
    }
}

pub(super) struct Snapshot {
    stream: StreamId,
    row: CheckpointStream,
    deleted: bool,
    records: VecDeque<Record>,
    staged: Option<(Lsn, Lsn, VecDeque<Record>)>,
}

impl Snapshot {
    pub fn of(stream: StreamId, state: &Stream) -> io::Result<Self> {
        let chain = state
            .chain
            .as_ref()
            .ok_or_else(|| invalid("checkpoint row without a genesis"))?;
        Ok(Self {
            stream,
            row: CheckpointStream {
                view: state.view.clone(),
                chain: CheckpointChain {
                    genesis: chain.genesis().clone(),
                    links: chain.links().to_vec(),
                    roster: chain.roster().to_vec(),
                },
                staged: state
                    .staging
                    .as_ref()
                    .map_or_else(Vec::new, |staging| staging.links.clone()),
                departed: state.departed,
            },
            deleted: state.deleted,
            records: state.records.clone(),
            staged: state
                .staging
                .as_ref()
                .map(|s| (s.from, s.floor, s.records.clone())),
        })
    }
}
fn pack_path(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!("{seq:020}.pack"))
}

struct Pack {
    extent: Arc<Extent>,
    output: Option<BufWriter<File>>,
    offset: u64,
    rewrite: bool,
    reader: ExtentReader,
    copy_buffer: Option<Box<[u8; EXTENT_COPY_BYTES]>>,
    moved: Vec<(Record, Location)>,
}

impl Pack {
    fn index(
        &mut self,
        packs: &mut HashSet<u64>,
        records: &VecDeque<Record>,
        body: &mut Vec<u8>,
    ) -> io::Result<u64> {
        let mut bytes = 0;
        for record in records {
            let location = match &*record.payload.read() {
                Payload::Extent {
                    extent,
                    offset,
                    len,
                    crc,
                } if !self.rewrite => Location {
                    seq: extent.sequence,
                    offset: *offset,
                    len: *len,
                    crc: *crc,
                },
                payload => self.append(record, payload)?,
            };
            let stored = Location {
                seq: if record.timed {
                    location.seq | TIMED_EXTENT
                } else {
                    location.seq
                },
                ..location
            };
            wal_bytes::append_bytes(
                body,
                &checkpoint_bytes::encode_extent(record.epoch.0, stored),
            );
            packs.insert(location.seq);
            bytes += u64::from(location.len);
        }
        Ok(bytes)
    }

    fn append(&mut self, record: &Record, payload: &Payload) -> io::Result<Location> {
        let (_, end, len, crc) = match payload {
            Payload::Pending(bytes) => checkpoint_bytes::describe_extent(self.offset, bytes),
            Payload::Extent { len, crc, .. } => self
                .offset
                .checked_add(u64::from(*len))
                .map(|end| (self.offset, end, *len, *crc)),
        }
        .ok_or_else(|| invalid("keeper pack extent is too large"))?;
        if self.output.is_none() {
            self.output = Some(BufWriter::new(
                File::options()
                    .create_new(true)
                    .write(true)
                    .open(&self.extent.path)?,
            ));
        }
        let output = self.output.as_mut().expect("pack open");
        match payload {
            Payload::Pending(bytes) => output.write_all(bytes)?,
            Payload::Extent {
                extent,
                offset,
                len,
                crc,
            } => {
                let buffer = self
                    .copy_buffer
                    .get_or_insert_with(|| Box::new([0; EXTENT_COPY_BYTES]));
                self.reader
                    .copy_checked(extent, *offset, *len, *crc, buffer, output)?;
            }
        }
        let location = Location {
            seq: self.extent.sequence,
            offset: self.offset,
            len,
            crc,
        };
        self.offset = end;
        self.moved.push((record.clone(), location));
        Ok(location)
    }

    fn sync(&mut self, root: &Path) -> io::Result<()> {
        if let Some(file) = self.output.as_mut() {
            file.flush()?;
            sync_file(file.get_ref())?;
            // Publish the pack name before the index can refer to it.
            sync_directory(root)?;
        }
        // Index publication can fail after rename. Recovery resolves the synced pack then.
        self.output = None;
        Ok(())
    }

    fn install(mut self) {
        for (record, location) in self.moved.drain(..) {
            *record.payload.write() = Payload::Extent {
                extent: Arc::clone(&self.extent),
                offset: location.offset,
                len: location.len,
                crc: location.crc,
            };
        }
    }
}

impl Drop for Pack {
    fn drop(&mut self) {
        if let Some(file) = self.output.take() {
            // Discard buffered bytes and close the unpublished pack before unlinking it.
            drop(file.into_parts());
            let _ = fs::remove_file(&self.extent.path);
        }
    }
}

fn frame_len(body: &[u8]) -> u64 {
    FRAME_HEADER_BYTES as u64 + body.len() as u64
}

#[derive(Clone, Copy)]
struct RowLog {
    slot: bool,
    len: u64,
}

impl RowLog {
    fn path(root: &Path, slot: bool) -> PathBuf {
        root.join(if slot { "INDEX.rows.1" } else { "INDEX.rows.0" })
    }

    fn read_manifest(mut file: File) -> io::Result<(u64, Self)> {
        if file.metadata()?.len() != MANIFEST_BYTES as u64 {
            return Err(invalid("invalid keeper index manifest length"));
        }
        let mut manifest = [0; MANIFEST_BYTES];
        file.read_exact(&mut manifest)?;
        if !manifest.starts_with(MANIFEST_MAGIC) {
            return Err(invalid("unsupported keeper index format"));
        }
        let (mut body, rest) =
            wal_bytes::decode_frame(&manifest[MANIFEST_MAGIC.len()..], MANIFEST_BODY_BYTES)
                .ok_or_else(|| invalid("damaged keeper index manifest"))?;
        if !rest.is_empty() || body.len() != MANIFEST_BODY_BYTES {
            return Err(invalid("invalid keeper index manifest"));
        }
        let next = body.get_u64();
        let slot = match body.get_u64() {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid keeper index slot")),
        };
        let len = body.get_u64();
        Ok((next, Self { slot, len }))
    }

    fn write_manifest(self, next: u64, file: &mut impl Write) -> io::Result<()> {
        let mut body = [0; MANIFEST_BODY_BYTES];
        body[..8].copy_from_slice(&next.to_be_bytes());
        body[8..16].copy_from_slice(&u64::from(self.slot).to_be_bytes());
        body[16..].copy_from_slice(&self.len.to_be_bytes());
        file.write_all(MANIFEST_MAGIC)?;
        write_row(file, &body)
    }

    fn write(
        self,
        root: &Path,
        rows: &HashMap<StreamId, Vec<u8>>,
        replace: bool,
    ) -> io::Result<Self> {
        let path = Self::path(root, self.slot);
        let file = if replace {
            File::create(path)?
        } else {
            let file = File::options().append(true).open(path)?;
            let physical_len = file.metadata()?.len();
            if physical_len < self.len {
                return Err(invalid("truncated keeper index row log"));
            }
            if physical_len > self.len {
                // An interrupted publication may have appended a different suffix.
                file.set_len(self.len)?;
            } else if rows.is_empty() {
                return Ok(self);
            }
            file
        };
        let mut file = BufWriter::new(file);
        for body in rows.values() {
            write_row(&mut file, body)?;
        }
        file.flush()?;
        sync_file(file.get_ref())?;
        if replace {
            sync_directory(root)?;
        }
        Ok(Self {
            len: file.get_ref().metadata()?.len(),
            ..self
        })
    }
}

fn write_row(file: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let header =
        wal_bytes::encode_frame(&[], body).ok_or_else(|| invalid("stream index too large"))?;
    file.write_all(&header)?;
    file.write_all(body)
}

fn read_rows(mut file: impl Read, mut remaining: u64) -> io::Result<HashMap<StreamId, Bytes>> {
    let mut rows = HashMap::new();
    while remaining != 0 {
        let body = read_frame(&mut file, remaining, u32::MAX as usize)?
            .ok_or_else(|| invalid("damaged keeper index stream"))?;
        remaining -= frame_len(&body);
        let row = checkpoint_bytes::decode_stream_index(&body)
            .ok_or_else(|| invalid("invalid keeper index stream"))?;
        rows.insert(StreamId(row.stream), body);
    }
    Ok(rows)
}

fn remove_if_exists(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

impl Checkpoint {
    pub fn write(
        &mut self,
        root: &Path,
        next: u64,
        snapshots: Vec<Snapshot>,
        rewrite: bool,
    ) -> io::Result<()> {
        if next >= TIMED_EXTENT {
            return Err(invalid("keeper index pack sequence exhausted"));
        }
        let path = pack_path(root, next);
        if !self.references(next) {
            // Recovery may reuse a boundary whose pack was never published.
            remove_if_exists(&path)?;
            self.orphan_packs.retain(|orphan| orphan != &path);
        }
        let mut pack = Pack {
            extent: Arc::new(Extent::new(next, path)),
            output: None,
            offset: 0,
            rewrite,
            reader: ExtentReader::default(),
            copy_buffer: None,
            moved: Vec::new(),
        };
        let mut prepared = HashMap::with_capacity(snapshots.len());
        let mut unused = Vec::new();
        for snapshot in snapshots {
            let stream = snapshot.stream;
            let (body, usage) = snapshot.encode(&mut pack)?;
            self.usage.add(&usage);
            if let Some(old) = self.streams.insert(stream, Indexed { snapshot, usage }) {
                self.usage.remove(&old.usage, &mut unused);
            }
            prepared.insert(stream, body);
        }

        let appended: u64 = prepared.values().map(|body| frame_len(body)).sum();
        // Bound the discarded metadata read on restart, and charge the rewrite
        // to at least an inventory's worth of superseded rows.
        let limit = self
            .usage
            .index_bytes
            .saturating_mul(2)
            .saturating_add(SEGMENT_BYTES);
        let replace = rewrite
            || self
                .log
                .is_none_or(|log| log.len.saturating_add(appended) > limit);
        if replace && prepared.len() != self.streams.len() {
            for (&stream, row) in &mut self.streams {
                if let Entry::Vacant(entry) = prepared.entry(stream) {
                    let (body, usage) = row.snapshot.encode(&mut pack)?;
                    self.usage.add(&usage);
                    self.usage.remove(&row.usage, &mut unused);
                    row.usage = usage;
                    entry.insert(body);
                }
            }
        }
        if pack.output.is_some() {
            self.usage.set_pack(pack.extent.clone(), pack.offset);
        }
        pack.sync(root)?;

        let log = if replace {
            RowLog {
                slot: self.log.is_some_and(|old| !old.slot),
                len: 0,
            }
        } else {
            self.log.expect("append to an installed row log")
        };
        let log = log.write(root, &prepared, replace)?;
        atomic_file(&root.join("INDEX"), |file| log.write_manifest(next, file))?;
        self.log = Some(log);
        pack.install();
        self.retire_files(root, log, unused)
    }

    pub fn references(&self, seq: u64) -> bool {
        self.usage.packs.contains_key(&seq)
    }

    pub fn find_orphans(&mut self, root: &Path) -> io::Result<bool> {
        // With the keeper lock held, only restart needs to discover files
        // outside the published index and its current worker.
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "pack")
                && !self.references(sequence(&path)?)
            {
                self.orphan_packs.push(path);
            }
        }
        let active = self.log.map(|log| log.slot);
        for slot in [false, true] {
            if Some(slot) != active && RowLog::path(root, slot).try_exists()? {
                return Ok(true);
            }
        }
        Ok(!self.orphan_packs.is_empty())
    }

    pub fn compaction_due(&self) -> bool {
        self.compaction_due
    }

    fn retire_files(&mut self, root: &Path, log: RowLog, unused: Vec<u64>) -> io::Result<()> {
        let mut removed = remove_if_exists(&RowLog::path(root, !log.slot))?;
        for path in self.orphan_packs.drain(..) {
            removed |= remove_if_exists(&path)?;
        }
        for seq in unused {
            // A different row in this rotation may have acquired a reference.
            if let Entry::Occupied(entry) = self.usage.packs.entry(seq)
                && entry.get().rows == 0
            {
                entry
                    .get()
                    .extent
                    .as_ref()
                    .expect("indexed extent")
                    .retire()?;
                self.usage.packed_bytes -= entry.remove().bytes;
                removed = true;
            }
        }
        self.compaction_due = self.usage.packed_bytes
            > SEGMENT_BYTES.saturating_add(self.usage.live_bytes.saturating_mul(2));
        if removed {
            sync_directory(root)?;
        }
        Ok(())
    }

    pub fn load(root: &Path) -> io::Result<Option<(u64, Self, HashMap<StreamId, Stream>)>> {
        let file = match File::open(root.join("INDEX")) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let (next, log) = RowLog::read_manifest(file)?;
        if next >= TIMED_EXTENT {
            return Err(invalid("keeper index pack sequence exhausted"));
        }
        let file = File::open(RowLog::path(root, log.slot))?;
        if file.metadata()?.len() < log.len {
            return Err(invalid("truncated keeper index row log"));
        }
        let rows = read_rows(BufReader::new(file.take(log.len)), log.len)?;
        let mut packs = HashMap::new();
        let mut states = HashMap::with_capacity(rows.len());
        let mut index = Self {
            log: Some(log),
            ..Self::default()
        };
        // A superseded row can point at a retired pack. Only the last row for
        // each stream contributes extent references, including staged records.
        for (stream, body) in rows {
            let row = checkpoint_bytes::decode_stream_index(&body)
                .ok_or_else(|| invalid("invalid keeper index stream"))?;
            let deleted = row.deleted;
            let CheckpointStream {
                view,
                chain,
                staged: staged_links,
                departed,
            } = codec::decode_checkpoint_stream(body.slice_ref(row.view))?;
            let chain = Chain::restore(chain.genesis, chain.links, chain.roster)
                .ok_or_else(|| invalid("invalid chain in keeper index"))?;
            let mut live = HashSet::new();
            let mut records = PackReader {
                root,
                next,
                known: &mut packs,
                live: &mut live,
            };
            let retained = records.read(row.retained)?;
            let staging = row
                .staged
                .map(|staged| -> io::Result<_> {
                    Ok(Staging {
                        from: Lsn(staged.from),
                        floor: Lsn(staged.floor),
                        records: records.read(staged.rows)?,
                        links: staged_links.clone(),
                    })
                })
                .transpose()?;
            if view
                .bookmark
                .is_some_and(|at| at < view.floor || at.0 == u64::MAX)
                || view
                    .replay
                    .is_some_and(|mark| !mark.covers(view.floor, view.tail))
                || view
                    .tail
                    .0
                    .checked_add(1)
                    .and_then(|end| end.checked_sub(view.floor.0))
                    != Some(retained.len() as u64)
                || ((deleted || departed) && (!retained.is_empty() || staging.is_some()))
            {
                return Err(invalid("invalid retained range in keeper index"));
            }
            let bytes = retained
                .iter()
                .map(|record| record.len().max(1) as u64)
                .sum();
            let state = Stream {
                view,
                chain: Some(chain),
                deleted,
                departed,
                records: retained,
                staging,
                bytes,
                ..Stream::default()
            };
            let snapshot = Snapshot::of(stream, &state)?;
            let bytes = state
                .records
                .iter()
                .chain(state.staging.iter().flat_map(|s| &s.records))
                .map(|record| record.len() as u64)
                .sum();
            states.insert(stream, state);
            let usage = RowUsage {
                packs: live,
                payload_bytes: bytes,
                frame_bytes: frame_len(&body),
            };
            index.usage.add(&usage);
            index.streams.insert(stream, Indexed { snapshot, usage });
        }
        for (extent, size) in packs.into_values() {
            index.usage.set_pack(extent, size);
        }
        Ok(Some((next, index, states)))
    }
}

struct PackReader<'a> {
    root: &'a Path,
    next: u64,
    known: &'a mut HashMap<u64, (Arc<Extent>, u64)>,
    live: &'a mut HashSet<u64>,
}

impl PackReader<'_> {
    fn read(&mut self, rows: &[u8]) -> io::Result<VecDeque<Record>> {
        rows.chunks_exact(EXTENT_BYTES)
            .map(|row| {
                let (
                    epoch,
                    Location {
                        seq,
                        offset,
                        len,
                        crc,
                    },
                    _,
                ) = checkpoint_bytes::decode_extent(row)
                    .ok_or_else(|| invalid("short keeper index extent"))?;
                let timed = seq & TIMED_EXTENT != 0;
                let seq = seq & !TIMED_EXTENT;
                let (extent, size) = match self.known.entry(seq) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let path = pack_path(self.root, seq);
                        let size = fs::metadata(&path)?.len();
                        entry.insert((Arc::new(Extent::new(seq, path)), size))
                    }
                };
                if !extent_fits(seq, self.next, offset, len, MAX_FRAME_BYTES, *size) {
                    return Err(invalid("invalid extent reference in keeper index"));
                }
                self.live.insert(seq);
                Ok(Record::new(
                    Epoch(epoch),
                    Payload::Extent {
                        extent: Arc::clone(extent),
                        offset,
                        len,
                        crc,
                    },
                )
                .with_timed(timed))
            })
            .collect()
    }
}

/// The publication sequence for a v6 checkpoint. The engine can run the write
/// and sync steps in the background. Retirement requires directory publication.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CheckpointMachine {
    #[default]
    Idle,
    Writing,
    Syncing,
    Renaming,
    Publishing,
    Retiring,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckpointEvent {
    Start,
    Written,
    Synced,
    Renamed,
    Published,
    Retired,
}

impl CheckpointMachine {
    pub fn advance(&mut self, event: CheckpointEvent) -> io::Result<Self> {
        let next = match checkpoint_bytes::checkpoint_step(*self as u8, event as u8) {
            Some(0) => Self::Idle,
            Some(1) => Self::Writing,
            Some(2) => Self::Syncing,
            Some(3) => Self::Renaming,
            Some(4) => Self::Publishing,
            Some(5) => Self::Retiring,
            _ => return Err(invalid("out-of-order keeper checkpoint effect")),
        };
        *self = next;
        Ok(next)
    }
}

const KERNEL_INDEX_MAGIC: &[u8; 8] = b"LKIDX006";
const KERNEL_INDEX_BYTES: usize = KERNEL_INDEX_MAGIC.len() + FRAME_HEADER_BYTES + 16;

fn checkpoint_rows_path(root: &Path, sequence: u64) -> PathBuf {
    root.join(format!("rows-{sequence:016x}.v6"))
}

/// The exact WAL segment at which a completed v6 checkpoint resumes replay.
/// Missing INDEX means that recovery must start at segment zero.
pub(super) fn open_checkpoint06(root: &Path) -> io::Result<Option<(u64, File)>> {
    let mut index = match File::open(root.join("INDEX")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = [0; KERNEL_INDEX_BYTES];
    index.read_exact(&mut bytes)?;
    if index.read(&mut [0])? != 0 || !bytes.starts_with(KERNEL_INDEX_MAGIC) {
        return Err(invalid("invalid LKKEEP06 checkpoint index"));
    }
    let (body, extra) = super::wal_bytes::decode_frame(&bytes[8..], 16)
        .ok_or_else(|| invalid("invalid LKKEEP06 checkpoint index checksum"))?;
    if body.len() != 16 || !extra.is_empty() {
        return Err(invalid("invalid LKKEEP06 checkpoint index length"));
    }
    let sequence = u64::from_be_bytes(body[..8].try_into().expect("eight-byte sequence"));
    let rows_len = u64::from_be_bytes(body[8..].try_into().expect("eight-byte row file length"));
    let rows = File::open(checkpoint_rows_path(root, sequence))?;
    if rows.metadata()?.len() != rows_len {
        return Err(invalid(
            "LKKEEP06 checkpoint row file length differs from INDEX",
        ));
    }
    Ok(Some((sequence, rows)))
}

/// Publish a checkpoint at the start of `sequence`. The caller supplies the
/// immutable snapshot at that boundary, and may retire old files only through
/// the retirement callback.
pub(super) async fn publish_checkpoint06(
    root: &Path,
    sequence: u64,
    write_rows: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
    retire_wal: impl FnOnce() -> io::Result<()>,
    #[cfg(feature = "testing")] schedule: Option<&super::wal::ScheduledIo>,
) -> io::Result<()> {
    use CheckpointEvent::*;

    let mut machine = CheckpointMachine::default();
    machine.advance(Start)?;
    let rows_path = checkpoint_rows_path(root, sequence);
    let mut rows = BufWriter::new(
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(rows_path)?,
    );
    write_rows(&mut rows)?;
    rows.flush()?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.rows_written").await?;
    machine.advance(Written)?;
    super::durability::sync_full(rows.get_ref())?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.rows_synced").await?;
    // The row file's name must survive before INDEX can refer to it.
    super::durability::sync_full_directory(root)?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.rows_published").await?;
    machine.advance(Synced)?;
    let pending = root.join("INDEX.tmp");
    let mut index = open_index_temporary06(&pending, sequence, rows.get_ref().metadata()?.len())?;
    index.flush()?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.index_written").await?;
    super::durability::sync_full(index.get_ref())?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.index_synced").await?;
    fs::rename(pending, root.join("INDEX"))?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.index_renamed").await?;
    machine.advance(Renamed)?;
    super::durability::sync_full_directory(root)?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.index_published").await?;
    let stage = machine.advance(Published)?;
    if stage != CheckpointMachine::Retiring {
        return Err(invalid("LKKEEP06 checkpoint was not published"));
    }
    retire_wal()?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let older = file_name.to_str().and_then(|name| {
            let sequence = name.strip_prefix("rows-")?.strip_suffix(".v6")?;
            u64::from_str_radix(sequence, 16).ok()
        });
        if older.is_some_and(|older| older < sequence) {
            fs::remove_file(entry.path())?;
        }
    }
    super::durability::sync_full_directory(root)?;
    #[cfg(feature = "testing")]
    checkpoint_effect(schedule, "checkpoint.retired").await?;
    machine.advance(Retired)?;
    Ok(())
}

fn open_index_temporary06(
    path: &Path,
    sequence: u64,
    rows_len: u64,
) -> io::Result<BufWriter<File>> {
    let mut file = BufWriter::new(
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?,
    );
    let mut body = [0; 16];
    body[..8].copy_from_slice(&sequence.to_be_bytes());
    body[8..].copy_from_slice(&rows_len.to_be_bytes());
    let header = super::wal_bytes::encode_frame(&[], &body).expect("fixed checkpoint index");
    file.write_all(KERNEL_INDEX_MAGIC)?;
    file.write_all(&header)?;
    file.write_all(&body)?;
    Ok(file)
}

#[cfg(feature = "testing")]
async fn checkpoint_effect(
    schedule: Option<&super::wal::ScheduledIo>,
    point: &str,
) -> io::Result<()> {
    match schedule {
        Some(schedule) => schedule.wait(point).await,
        None => Ok(()),
    }
}
