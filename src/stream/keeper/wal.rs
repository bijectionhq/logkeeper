//! Segmented keeper WAL. The checkpoint chooses a complete segment boundary.
//! Physical segments may roll between fragments, but never exceed their byte cap.
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, IoSlice, Read, Write},
    path::{Path, PathBuf},
};

use bytes::{Buf, Bytes};
use fs2::FileExt;

use super::{
    checkpoint::{Checkpoint, Snapshot},
    durability::{sync_directory, sync_file},
    state::{ExtentReader, Stream},
    wal_bytes::{self, FRAME_HEADER_BYTES},
};
use crate::stream::{
    codec::{self, MAX_FRAME_BYTES, invalid},
    wire::{Identity, KeeperId, Request, StreamId},
};

pub(super) const SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_WAL_SUFFIX_BYTES: u64 = 4 * SEGMENT_BYTES;
pub(super) use wal_bytes::FRAME_OVERHEAD;
pub(super) const MAX_IDENTITY_BYTES: usize = 4096;
const MAX_ENTRY_BYTES: usize = MAX_FRAME_BYTES + 4 + MAX_IDENTITY_BYTES;
const START: u8 = 1;
const END: u8 = 2;
const CONTINUED: u8 = 4;
const KEEPER_MAGIC: &[u8; 8] = b"LKKEEP04";
const DURABLE_END_MAGIC: &[u8; 8] = b"LKWEND01";
const DURABLE_END_BYTES: usize = 28;

pub(super) struct Wal {
    _lock: File,
    segments: PathBuf,
    root: PathBuf,
    file: File,
    sequence: u64,
    bytes: u64,
    pub uncheckpointed: u64,
    pub bootstrap: bool,
    index: Option<Checkpoint>,
    pub dirty: HashSet<StreamId>,
    pub reader: ExtentReader,
    rotation: Option<Rotation>,
    /// Holds the checkpoint worker until the test releases it.
    #[cfg(test)]
    pub rotation_gate: Option<std::sync::mpsc::Receiver<()>>,
    #[cfg(test)]
    pub rounds: Vec<usize>,
    #[cfg(test)]
    pub segment_bytes: u64,
    #[cfg(test)]
    pub fail_sync: bool,
    #[cfg(test)]
    pub retain_unsynced: Option<usize>,
}

pub(super) fn entry(request: &Request, identity: Option<&Identity>) -> io::Result<Bytes> {
    let identity = identity.map_or("", Identity::as_str).as_bytes();
    codec::encode_request_after(request, |request_len| {
        if identity.len() > MAX_IDENTITY_BYTES {
            return Err(invalid("oversized WAL identity"));
        }
        let capacity = 4 + identity.len() + request_len;
        wal_bytes::encode_entry_prefix(identity, capacity).ok_or_else(|| invalid("oversized WAL entry"))
    })
}

fn decode_identity(uri: &[u8]) -> io::Result<Option<Identity>> {
    if uri.is_empty() {
        return Ok(None);
    }
    if uri.len() > MAX_IDENTITY_BYTES {
        return Err(invalid("oversized WAL identity"));
    }
    let uri = std::str::from_utf8(uri).map_err(|_| invalid("invalid WAL identity"))?;
    Ok(Some(Identity::from(uri)))
}

#[cfg(test)]
pub(super) fn fragment(
    buffer: &mut Vec<u8>,
    stream: StreamId,
    first: bool,
    last: bool,
    bytes: &[u8],
) {
    let flags = u8::from(first) * START | u8::from(last) * END;
    assert!(wal_bytes::encode_fragment(buffer, stream.0, flags, bytes));
}

struct Fragment {
    frame: [u8; FRAME_HEADER_BYTES],
    prefix: [u8; FRAME_OVERHEAD - FRAME_HEADER_BYTES],
    payload: Bytes,
}

/// The exact bytes of a sync group. Fragment payloads lend their encoded entry.
#[derive(Default)]
pub(super) struct Round {
    fragments: Vec<Fragment>,
    bytes: usize,
}

impl Round {
    pub fn len(&self) -> usize {
        self.bytes
    }

    pub fn push(&mut self, stream: StreamId, first: bool, last: bool, payload: Bytes) {
        let flags = u8::from(first) * START | u8::from(last) * END;
        let prefix = wal_bytes::encode_fragment_prefix(stream.0, flags);
        let frame = wal_bytes::encode_frame(&prefix, &payload).expect("admitted WAL fragment");
        self.bytes += FRAME_OVERHEAD + payload.len();
        self.fragments.push(Fragment {
            frame,
            prefix,
            payload,
        });
    }

    pub(super) fn write_to(&self, writer: &mut impl Write) -> io::Result<()> {
        // Bound scatter/gather descriptors independently of the number of queued streams.
        const FRAGMENTS_PER_WRITE: usize = 32;
        for batch in self.fragments.chunks(FRAGMENTS_PER_WRITE) {
            let mut buffers: [IoSlice<'_>; FRAGMENTS_PER_WRITE * 3] =
                std::array::from_fn(|_| IoSlice::new(&[]));
            for (slots, fragment) in buffers.chunks_exact_mut(3).zip(batch) {
                slots[0] = IoSlice::new(&fragment.frame);
                slots[1] = IoSlice::new(&fragment.prefix);
                slots[2] = IoSlice::new(&fragment.payload);
            }
            let mut remaining = &mut buffers[..batch.len() * 3];
            while !remaining.is_empty() {
                match writer.write_vectored(remaining) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(written) => IoSlice::advance_slices(&mut remaining, written),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }
}

pub(super) fn read_frame(
    reader: &mut impl Read,
    remaining: u64,
    max: usize,
) -> io::Result<Option<Bytes>> {
    if remaining < FRAME_HEADER_BYTES as u64 {
        return Ok(None);
    }
    let mut header = [0; FRAME_HEADER_BYTES];
    reader.read_exact(&mut header)?;
    let Some((len, _)) = wal_bytes::decode_frame_header(&header, remaining, max) else {
        return Ok(None);
    };
    let mut frame = vec![0; FRAME_HEADER_BYTES + len as usize];
    frame[..FRAME_HEADER_BYTES].copy_from_slice(&header);
    reader.read_exact(&mut frame[FRAME_HEADER_BYTES..])?;
    if wal_bytes::decode_frame(&frame, max).is_none() {
        return Ok(None);
    }
    let mut bytes = Bytes::from(frame);
    bytes.advance(FRAME_HEADER_BYTES);
    debug_assert_eq!(bytes.len(), len as usize);
    Ok(Some(bytes))
}

pub(super) fn atomic_file(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> io::Result<File> {
    let temporary = path.with_extension("tmp");
    let mut file = BufWriter::new(
        OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&temporary)?,
    );
    write(&mut file)?;
    file.flush()?;
    sync_file(file.get_ref())?;
    let (file, _) = file.into_parts();
    fs::rename(temporary, path)?;
    sync_directory(path.parent().expect("file has parent"))?;
    Ok(file)
}

pub(super) fn directories(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    directories(parent)?;
    fs::create_dir(path)?;
    sync_directory(parent)
}

fn segment_path(dir: &Path, sequence: u64) -> PathBuf {
    dir.join(format!("{sequence:020}.seg"))
}

pub(super) fn sequence(path: &Path) -> io::Result<u64> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.parse().ok())
        .ok_or_else(|| invalid("invalid keeper sequence"))
}

fn segment_files(dir: &Path, extension: &str) -> io::Result<BTreeMap<u64, PathBuf>> {
    let mut paths = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == extension)
            && paths.insert(sequence(&path)?, path).is_some()
        {
            return Err(invalid("duplicate keeper segment sequence"));
        }
    }
    Ok(paths)
}

/// The segments of the WAL in `data` the WAL thread no longer writes: every one
/// but the newest.
pub(super) fn closed_segments(data: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = segment_files(&data.join("segments"), "seg")?;
    paths.pop_last();
    Ok(paths.into_values().collect())
}

/// The offset of the first byte of a closed segment that replay would refuse, or
/// `None` when the segment matches its durable end and every frame through it
/// decodes. A missing or invalid durable end is refused at offset 0. `pace` sees
/// each frame's length and stops the scan when it returns false.
pub(super) fn first_damaged_frame(
    path: &Path,
    mut pace: impl FnMut(u64) -> bool,
) -> io::Result<Option<u64>> {
    let sequence = sequence(path)?;
    let end = match read_durable_end(&path.with_extension("end"), sequence) {
        Ok(end) => end,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => return Ok(Some(0)),
        Err(error) => return Err(error),
    };
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    if length != end {
        return Ok(Some(end.min(length)));
    }
    let mut input = BufReader::new(file.take(end));
    let mut position = 0;
    while let Some(body) = read_frame(
        &mut input,
        end - position,
        MAX_ENTRY_BYTES + FRAME_OVERHEAD,
    )? {
        if wal_bytes::decode_fragment(&body).is_none() {
            return Ok(Some(position));
        }
        let frame = FRAME_HEADER_BYTES as u64 + body.len() as u64;
        position += frame;
        if !pace(frame) {
            return Ok(None);
        }
    }
    Ok((position != end).then_some(position))
}

fn durable_end_path(dir: &Path, sequence: u64) -> PathBuf {
    segment_path(dir, sequence).with_extension("end")
}

fn read_durable_end(path: &Path, sequence: u64) -> io::Result<u64> {
    let mut record = [0; DURABLE_END_BYTES];
    let mut file = File::open(path)?;
    if file.metadata()?.len() != record.len() as u64 {
        return Err(invalid("invalid keeper WAL durable end"));
    }
    file.read_exact(&mut record)?;
    let checksum = crc32fast::hash(&record[..24]);
    if &record[..8] != DURABLE_END_MAGIC
        || record[8..16] != sequence.to_be_bytes()
        || record[24..] != checksum.to_be_bytes()
    {
        return Err(invalid("invalid keeper WAL durable end"));
    }
    let end = u64::from_be_bytes(record[16..24].try_into().expect("encoded length"));
    if end > SEGMENT_BYTES {
        return Err(invalid("keeper WAL durable end exceeds segment limit"));
    }
    Ok(end)
}

fn write_durable_end(dir: &Path, sequence: u64, end: u64) -> io::Result<()> {
    let mut record = [0; DURABLE_END_BYTES];
    record[..8].copy_from_slice(DURABLE_END_MAGIC);
    record[8..16].copy_from_slice(&sequence.to_be_bytes());
    record[16..24].copy_from_slice(&end.to_be_bytes());
    let checksum = crc32fast::hash(&record[..24]);
    record[24..].copy_from_slice(&checksum.to_be_bytes());
    atomic_file(&durable_end_path(dir, sequence), |file| file.write_all(&record))?;
    Ok(())
}

pub(super) fn new_segment(dir: &Path, sequence: u64, continuation: bool) -> io::Result<(File, u64)> {
    // Publish a zero frontier before exposing the new segment. A crash between
    // these steps can leave only an unused next frontier.
    write_durable_end(dir, sequence, 0)?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(segment_path(dir, sequence))?;
    let mut marker = Vec::new();
    if continuation {
        assert!(wal_bytes::encode_fragment(&mut marker, 0, CONTINUED, &[0]));
        file.write_all(&marker)?;
    }
    sync_file(&file)?;
    sync_directory(dir)?;
    let end = marker.len() as u64;
    if end != 0 {
        write_durable_end(dir, sequence, end)?;
    }
    Ok((file, end))
}

impl Wal {
    pub fn open(data: &Path, keeper: KeeperId) -> io::Result<(Self, HashMap<StreamId, Stream>)> {
        directories(data)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(data.join("LOCK"))?;
        lock.try_lock_exclusive()?;
        let segment_dir = data.join("segments");
        directories(&segment_dir)?;
        let identity = data.join("KEEPER");
        let mut identity_bytes = [0; 24];
        identity_bytes[..KEEPER_MAGIC.len()].copy_from_slice(KEEPER_MAGIC);
        identity_bytes[KEEPER_MAGIC.len()..].copy_from_slice(&keeper.0.to_be_bytes());
        let mut paths = segment_files(&segment_dir, "seg")?;
        let mut ends = segment_files(&segment_dir, "end")?;
        match fs::read(&identity) {
            Ok(record) if !record.starts_with(KEEPER_MAGIC) => {
                return Err(invalid("unsupported keeper storage format"));
            }
            Ok(record) if record == identity_bytes && !paths.is_empty() => {}
            Ok(_) => return Err(invalid("keeper identity differs or its WAL is missing")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let empty_initial = paths.is_empty()
                    || (paths.len() == 1
                        && paths.get(&0).is_some_and(|path| {
                            fs::metadata(path).is_ok_and(|meta| meta.len() == 0)
                        }));
                let empty_end = (ends.is_empty() && paths.is_empty())
                    || (ends.len() == 1
                        && ends.get(&0).is_some_and(|path| read_durable_end(path, 0).is_ok_and(|end| end == 0)));
                if data.join("INDEX").exists() || !empty_initial || !empty_end {
                    return Err(invalid("existing keeper data has no installed identity"));
                }
                if paths.is_empty() {
                    new_segment(&segment_dir, 0, false)?;
                    paths.insert(0, segment_path(&segment_dir, 0));
                    ends.insert(0, durable_end_path(&segment_dir, 0));
                }
                atomic_file(&identity, |file| file.write_all(&identity_bytes))?;
            }
            Err(error) => return Err(error),
        }
        let (&latest, path) = paths
            .last_key_value()
            .expect("installed keeper has a segment");
        let (first, mut index, mut states) = match Checkpoint::load(data)? {
            Some((first, index, states)) => {
                // Also finish namespace changes left visible by an interrupted cleanup.
                sync_directory(data)?;
                (first, index, states)
            }
            None => (0, Checkpoint::default(), HashMap::new()),
        };
        if !paths.contains_key(&first) {
            return Err(invalid("keeper checkpoint does not match its WAL"));
        }
        for (&sequence, end) in ends.range(first..) {
            if !paths.contains_key(&sequence)
                && (latest.checked_add(1) != Some(sequence) || read_durable_end(end, sequence)? != 0)
            {
                return Err(invalid("missing keeper WAL segment for durable end"));
            }
        }
        let mut dirty = HashSet::new();
        let mut fragments = HashMap::new();
        let mut uncheckpointed = 0;
        for (expected, (&seq, segment)) in (first..).zip(paths.range(first..)) {
            if seq != expected {
                return Err(invalid("missing keeper WAL segment"));
            }
            let end_path = ends.get(&seq).ok_or_else(|| invalid("missing keeper WAL durable end"))?;
            let end = read_durable_end(end_path, seq)?;
            replay(segment, end, seq == latest, keeper, &mut states, &mut dirty, &mut fragments)?;
            uncheckpointed += end;
        }
        for state in states.values_mut() {
            state.signed = (state.view.head, state.view.chain_head);
        }
        let file = OpenOptions::new().append(true).open(path)?;
        let bytes = file.metadata()?.len();
        let orphaned = index.find_orphans(data)?;
        let bootstrap = !dirty.is_empty()
            || paths.len() > 1
            || bytes != 0
            || data.join("INDEX.tmp").exists()
            || orphaned;
        let mut wal = Self {
            _lock: lock,
            segments: segment_dir,
            root: data.to_path_buf(),
            file,
            sequence: latest,
            bytes,
            uncheckpointed,
            index: Some(index),
            bootstrap,
            dirty,
            reader: ExtentReader::default(),
            rotation: None,
            #[cfg(test)]
            rotation_gate: None,
            #[cfg(test)]
            rounds: Vec::new(),
            #[cfg(test)]
            segment_bytes: SEGMENT_BYTES,
            #[cfg(test)]
            fail_sync: false,
            #[cfg(test)]
            retain_unsynced: None,
        };
        if bytes != 0 || !fragments.is_empty() {
            // Incomplete entries from a previous boot must never join a new entry.
            wal.open_next_segment(false)?;
        }
        Ok((wal, states))
    }

    pub fn remaining(&self) -> usize {
        #[cfg(not(test))]
        let limit = SEGMENT_BYTES;
        #[cfg(test)]
        let limit = self.segment_bytes;
        limit.saturating_sub(self.bytes) as usize
    }

    pub fn roll_segment(&mut self) -> io::Result<()> {
        self.open_next_segment(true).map(|_| ())
    }

    pub fn write_round(&mut self, buffer: &Round) -> io::Result<()> {
        if buffer.len() == 0 {
            return Ok(());
        }
        debug_assert!(buffer.len() <= self.remaining());
        buffer.write_to(&mut self.file)?;
        #[cfg(test)]
        if let Some(retain) = self.retain_unsynced.take() {
            let retained = retain.min(buffer.len() - 1);
            self.file.set_len(self.bytes + retained as u64)?;
            return Err(io::Error::other("simulated crash before WAL sync"));
        }
        #[cfg(test)]
        if self.fail_sync {
            return Err(io::Error::other("injected sync failure"));
        }
        sync_file(&self.file)?;
        // A reply cannot be acknowledged until the synced segment length has
        // itself been atomically published and made durable.
        let end = self.bytes + buffer.len() as u64;
        write_durable_end(&self.segments, self.sequence, end)?;
        self.bytes = end;
        self.uncheckpointed += buffer.len() as u64;
        #[cfg(test)]
        self.rounds.push(buffer.len());
        Ok(())
    }

    pub fn rotating(&self) -> bool {
        self.rotation.is_some()
    }

    pub async fn rotation_ready(&mut self) {
        if let Some(rotation) = &mut self.rotation {
            let _ = (&mut rotation.ready).await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    /// Capture a boundary between complete admissions. The worker writes the packs
    /// and index, moves the records it copied, and unlinks the covered files.
    pub fn start_rotation(
        &mut self,
        states: &HashMap<StreamId, Stream>,
        delete: bool,
    ) -> io::Result<()> {
        let snapshots = self
            .dirty
            .iter()
            .map(|&id| Snapshot::of(id, &states[&id]))
            .collect::<io::Result<_>>()?;
        let mut index = self.index.take().expect("one checkpoint at a time");
        let rewrite = delete
            || index.compaction_due()
            || self.dirty.iter().any(|id| states[id].deleted);
        self.dirty.clear();
        // When startup already switched segments, its empty WAL can be the boundary.
        let next = if self.bytes == 0 && !(rewrite && index.references(self.sequence)) {
            self.sequence
        } else {
            self.open_next_segment(false)?
        };
        let root = self.root.clone();
        let segment_dir = self.segments.clone();
        let (done, ready) = tokio::sync::oneshot::channel();
        #[cfg(test)]
        let gate = self.rotation_gate.take();
        let worker = std::thread::Builder::new()
            .name("stream-keeper-checkpoint".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                let result = (|| {
                    index.write(&root, next, snapshots, rewrite)?;
                    retire_segments(&segment_dir, next)?;
                    #[cfg(test)]
                    {
                        index.syncs = super::durability::syncs();
                    }
                    Ok(index)
                })();
                let _ = done.send(());
                result
            })?;
        self.rotation = Some(Rotation {
            worker,
            ready,
            covered: self.uncheckpointed,
        });
        self.bootstrap = false;
        Ok(())
    }

    pub fn rotation_finished(&self) -> bool {
        self.rotation
            .as_ref()
            .is_some_and(|rotation| rotation.worker.is_finished())
    }

    pub fn finish_rotation(&mut self) -> io::Result<()> {
        let rotation = self.rotation.take().expect("checkpoint in progress");
        self.index = Some(
            rotation
                .worker
                .join()
                .map_err(|_| io::Error::other("keeper checkpoint worker panicked"))??,
        );
        self.uncheckpointed -= rotation.covered;
        self.reader = ExtentReader::default();
        Ok(())
    }

    fn open_next_segment(&mut self, continuation: bool) -> io::Result<u64> {
        let next = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| invalid("keeper segment sequence exhausted"))?;
        (self.file, self.bytes) = new_segment(&self.segments, next, continuation)?;
        self.sequence = next;
        self.uncheckpointed += self.bytes;
        Ok(next)
    }

    #[cfg(test)]
    pub fn segment(&self) -> PathBuf {
        segment_path(&self.segments, self.sequence)
    }

    #[cfg(test)]
    pub fn rotation_syncs(&self) -> usize {
        self.index.as_ref().unwrap().syncs
    }

    #[cfg(test)]
    pub fn rotate(&mut self, states: &HashMap<StreamId, Stream>) -> io::Result<()> {
        if self.rotating() {
            self.finish_rotation()?;
        }
        self.start_rotation(states, false)?;
        self.finish_rotation()
    }
}

fn retire_segments(dir: &Path, next: u64) -> io::Result<()> {
    let paths = segment_files(dir, "seg")?;
    let ends = segment_files(dir, "end")?;
    let mut covered = paths.range(..next).chain(ends.range(..next)).peekable();
    if covered.peek().is_some() {
        for (_, path) in covered {
            fs::remove_file(path)?;
        }
        sync_directory(dir)?;
    }
    Ok(())
}

impl Drop for Wal {
    fn drop(&mut self) {
        // Hold the directory lock until its checkpoint worker stops using the files.
        if let Some(rotation) = self.rotation.take() {
            let _ = rotation.worker.join();
        }
    }
}

struct Rotation {
    worker: std::thread::JoinHandle<io::Result<Checkpoint>>,
    ready: tokio::sync::oneshot::Receiver<()>,
    covered: u64,
}

/// Authenticated frame owners for one continued request.
struct ContinuedEntry {
    fragments: VecDeque<Bytes>,
    remaining: usize,
}

impl ContinuedEntry {
    fn new(payload: Bytes) -> Self {
        Self {
            remaining: payload.len(),
            fragments: (!payload.is_empty()).then_some(payload).into_iter().collect(),
        }
    }

    fn push(&mut self, payload: Bytes) -> io::Result<()> {
        self.remaining = self.remaining.checked_add(payload.len())
            .filter(|&len| len <= MAX_ENTRY_BYTES)
            .ok_or_else(|| invalid("oversized keeper WAL entry"))?;
        if !payload.is_empty() {
            self.fragments.push_back(payload);
        }
        Ok(())
    }

    fn decode(mut self) -> io::Result<(Option<Identity>, Request)> {
        if self.remaining() < 4 {
            return Err(invalid("short keeper WAL entry"));
        }
        let len = self.get_u32() as usize;
        if len > self.remaining() {
            return Err(invalid("short keeper WAL entry"));
        }
        if len > MAX_IDENTITY_BYTES {
            return Err(invalid("oversized WAL identity"));
        }
        let identity = decode_identity(&self.copy_to_bytes(len))?;
        Ok((identity, codec::decode_request_buf(self)?))
    }
}

impl Buf for ContinuedEntry {
    fn remaining(&self) -> usize {
        self.remaining
    }

    fn chunk(&self) -> &[u8] {
        self.fragments.front().map_or(&[], Bytes::as_ref)
    }

    fn advance(&mut self, mut len: usize) {
        assert!(len <= self.remaining);
        self.remaining -= len;
        while len != 0 {
            let front = self.fragments.front_mut().expect("remaining fragment");
            if len < front.len() {
                front.advance(len);
                break;
            }
            len -= front.len();
            self.fragments.pop_front();
        }
    }

    fn copy_to_bytes(&mut self, len: usize) -> Bytes {
        assert!(len <= self.remaining);
        if len == 0 {
            return Bytes::new();
        }
        if len <= self.chunk().len() {
            self.remaining -= len;
            let front = self.fragments.front_mut().expect("remaining fragment");
            let span = front.split_to(len);
            if front.is_empty() {
                self.fragments.pop_front();
            }
            return span;
        }
        let mut bytes = Vec::with_capacity(len);
        while bytes.len() < len {
            let take = self.chunk().len().min(len - bytes.len());
            bytes.extend_from_slice(&self.chunk()[..take]);
            self.advance(take);
        }
        Bytes::from(bytes)
    }
}

fn replay(
    path: &Path,
    end: u64,
    tail: bool,
    keeper: KeeperId,
    states: &mut HashMap<StreamId, Stream>,
    dirty: &mut HashSet<StreamId>,
    fragments: &mut HashMap<StreamId, ContinuedEntry>,
) -> io::Result<()> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    if length < end || (!tail && length != end) {
        return Err(invalid("keeper WAL segment length differs from its durable end"));
    }
    let mut input = BufReader::new(file.take(end));
    let mut position = 0;
    if end == 0 {
        fragments.clear();
    }
    while let Some(body) = read_frame(
        &mut input,
        end - position,
        MAX_ENTRY_BYTES + FRAME_OVERHEAD,
    )? {
        let at_start = position == 0;
        position += FRAME_HEADER_BYTES as u64 + body.len() as u64;
        let (stream, flags, payload) = wal_bytes::decode_fragment(&body)
            .ok_or_else(|| invalid("invalid keeper WAL fragment"))?;
        let id = StreamId(stream);
        let payload = body.slice_ref(payload);
        if flags == CONTINUED {
            if at_start {
                continue;
            }
            return Err(invalid("invalid keeper WAL fragment"));
        }
        if at_start {
            fragments.clear();
        }
        let (identity, request) = if flags == START | END {
            if fragments.contains_key(&id) {
                return Err(invalid("overlapping keeper WAL entries"));
            }
            let (identity, request) = wal_bytes::decode_field(&payload)
                .ok_or_else(|| invalid("short keeper WAL entry"))?;
            (decode_identity(identity)?, codec::decode_request(payload.slice_ref(request))?)
        } else if flags == START {
            if fragments.insert(id, ContinuedEntry::new(payload)).is_some() {
                return Err(invalid("overlapping keeper WAL entries"));
            }
            continue;
        } else {
            let fragment = fragments
                .get_mut(&id)
                .ok_or_else(|| invalid("keeper WAL fragment without start"))?;
            fragment.push(payload)?;
            if flags != END {
                continue;
            }
            fragments.remove(&id).expect("finished entry").decode()?
        };
        if codec::stream(&request) != id
            || identity.is_some() != matches!(request, Request::Seal { .. })
        {
            return Err(invalid("invalid keeper WAL entry"));
        }
        states
            .entry(id)
            .or_default()
            .apply(keeper, request, identity)?;
        dirty.insert(id);
    }
    if position != end {
        return Err(invalid("damaged frame in durable keeper WAL"));
    }
    if length > end {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(end)?;
        sync_file(&file)?;
    }
    Ok(())
}
