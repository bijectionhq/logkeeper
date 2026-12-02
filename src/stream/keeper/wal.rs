//! Segmented keeper WAL. The checkpoint chooses a complete segment boundary.
//! Physical segments may roll between fragments, but never exceed their byte cap.
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque, hash_map::Entry},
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
    wal_bytes::{self, DURABLE_END_BYTES, FRAGMENT_PREFIX_BYTES, FRAME_HEADER_BYTES},
    wal_layout::{replayable_prefix, round_end},
    wal_replay::{
        END, START, Fragment as ReplayFragment, chunk_size, copy_chunk_prefix, data_fragment,
        replay_routes,
    },
};
use crate::stream::{
    codec::{self, MAX_FRAME_BYTES, invalid},
    wire::{Identity, KeeperId, Request, StreamId},
};

pub(super) const SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_WAL_SUFFIX_BYTES: u64 = 4 * SEGMENT_BYTES;
/// A fragment's frame header, stream and flags, then a check over its length,
/// stream and flags. A frame whose body fails its CRC still names its stream and
/// its extent when that check holds (section 15.2).
pub(super) const FRAME_OVERHEAD: usize = FRAME_HEADER_BYTES + FRAGMENT_HEADER_BYTES;
const FRAGMENT_HEADER_BYTES: usize = FRAGMENT_PREFIX_BYTES + HEADER_CHECK_BYTES;
const HEADER_CHECK_BYTES: usize = 4;
pub(super) const MAX_IDENTITY_BYTES: usize = 4096;
const MAX_ENTRY_BYTES: usize = MAX_FRAME_BYTES + 4 + MAX_IDENTITY_BYTES;
const CONTINUED: u8 = 4;
const KEEPER_MAGIC: &[u8; 8] = b"LKKEEP05";
const QUARANTINE_MAGIC: &[u8; 8] = b"LKQUAR01";

#[cfg(feature = "testing")]
#[derive(Clone)]
pub(super) struct ScheduledIo {
    endpoint: String,
    io: crate::stream::testing::dst::Io,
}

#[cfg(feature = "testing")]
impl ScheduledIo {
    pub(super) fn new(keeper: KeeperId, io: crate::stream::testing::dst::Io) -> Self {
        Self {
            endpoint: format!("{:032x}", keeper.0),
            io,
        }
    }

    pub(super) async fn wait(&self, operation: &str) -> io::Result<()> {
        use crate::stream::testing::dst::{Effect, Owner};
        self.io
            .complete(Effect::new(Owner::Logkeeper, &self.endpoint, operation))
            .await
    }

    async fn wait_storage(&self, operation: &str) -> io::Result<()> {
        use crate::stream::testing::dst::{Effect, Owner};
        self.io
            .complete_storage(Effect::new(Owner::Logkeeper, &self.endpoint, operation))
            .await
    }

}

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
    /// Streams this keeper lost to a damaged WAL frame. It answers `NotFound`
    /// for them under this identity for good.
    pub quarantined: HashSet<StreamId>,
    rotation: Option<Rotation>,
    #[cfg(feature = "testing")]
    effects: Option<ScheduledIo>,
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
    codec::encode_wal_request_after(request, |request_len| {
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

fn header_check(len: u32, prefix: &[u8]) -> [u8; HEADER_CHECK_BYTES] {
    wal_bytes::encode_u32(wal_bytes::checksum(&wal_bytes::encode_u32(len), prefix))
}

fn fragment_header(stream: StreamId, flags: u8, payload: usize) -> [u8; FRAGMENT_HEADER_BYTES] {
    let prefix = wal_bytes::encode_fragment_prefix(stream.0, flags);
    let len = u32::try_from(FRAGMENT_HEADER_BYTES + payload).expect("admitted WAL fragment");
    let mut header = [0; FRAGMENT_HEADER_BYTES];
    header[..FRAGMENT_PREFIX_BYTES].copy_from_slice(&prefix);
    header[FRAGMENT_PREFIX_BYTES..].copy_from_slice(&header_check(len, &prefix));
    header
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
    let header = fragment_header(stream, flags, bytes.len());
    let frame = wal_bytes::encode_frame(&header, bytes).expect("test fragment");
    buffer.extend_from_slice(&frame);
    buffer.extend_from_slice(&header);
    buffer.extend_from_slice(bytes);
}

struct Fragment {
    frame: [u8; FRAME_HEADER_BYTES],
    prefix: [u8; FRAGMENT_HEADER_BYTES],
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
        let prefix = fragment_header(stream, flags, payload.len());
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

/// One frame inside a segment's published range.
enum WalFrame {
    Intact(Bytes),
    /// A frame whose body fails its CRC while its header check holds, so its
    /// stream and its length are known.
    Damaged { stream: StreamId, len: u32 },
}

fn read_wal_frame(reader: &mut impl Read, remaining: u64) -> io::Result<Option<WalFrame>> {
    let max = MAX_ENTRY_BYTES + FRAME_OVERHEAD;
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
        return Ok(damaged_stream(len, &frame[FRAME_HEADER_BYTES..])
            .map(|stream| WalFrame::Damaged { stream, len }));
    }
    let mut bytes = Bytes::from(frame);
    bytes.advance(FRAME_HEADER_BYTES);
    Ok(Some(WalFrame::Intact(bytes)))
}

/// The stream a damaged entry fragment names, when its header check covers the
/// frame length, stream and flags. A continuation marker carries no check.
fn damaged_stream(len: u32, body: &[u8]) -> Option<StreamId> {
    let (prefix, rest) = body.split_at_checked(FRAGMENT_PREFIX_BYTES)?;
    let check = rest.get(..HEADER_CHECK_BYTES)?;
    let stream = wal_bytes::decode_u128(prefix[..16].try_into().expect("stream field"));
    (check == header_check(len, prefix) && prefix[16] <= START | END && stream != 0)
        .then_some(StreamId(stream))
}

fn quarantine_path(data: &Path) -> PathBuf {
    data.join("QUARANTINE")
}

/// The streams an earlier boot quarantined. A damaged file refuses the keeper.
fn read_quarantine(data: &Path) -> io::Result<HashSet<StreamId>> {
    let bytes = match fs::read(quarantine_path(data)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error),
    };
    let damaged = || invalid("invalid keeper quarantine");
    let (body, check) = bytes.split_at_checked(bytes.len().checked_sub(4).ok_or_else(damaged)?)
        .ok_or_else(damaged)?;
    let (magic, ids) = body.split_at_checked(QUARANTINE_MAGIC.len()).ok_or_else(damaged)?;
    if magic != QUARANTINE_MAGIC
        || check != wal_bytes::encode_u32(wal_bytes::checksum(&[], body))
        || ids.len() % 16 != 0
    {
        return Err(damaged());
    }
    Ok(ids
        .chunks_exact(16)
        .map(|id| StreamId(wal_bytes::decode_u128(id.try_into().expect("stream ID"))))
        .collect())
}

fn write_quarantine(data: &Path, streams: &HashSet<StreamId>) -> io::Result<()> {
    let mut ids: Vec<_> = streams.iter().map(|id| id.0).collect();
    ids.sort_unstable();
    let mut body = QUARANTINE_MAGIC.to_vec();
    for id in ids {
        body.extend_from_slice(&wal_bytes::encode_u128(id));
    }
    let check = wal_bytes::encode_u32(wal_bytes::checksum(&[], &body));
    atomic_file(&quarantine_path(data), |file| {
        file.write_all(&body)?;
        file.write_all(&check)
    })?;
    Ok(())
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

/// The first damage recovery would meet in a closed segment.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SegmentDamage {
    /// Bytes at this offset that recovery refuses the keeper for: they do not
    /// frame, a frame's header check fails, or the segment disagrees with its
    /// durable end.
    Refused(u64),
    /// A frame at this offset whose body fails its CRC while its header check
    /// holds. Recovery quarantines `stream`.
    Quarantined { offset: u64, stream: StreamId },
}

/// The first damage in a closed segment that recovery would refuse or
/// quarantine, or `None` when the segment matches its durable end and every
/// frame through it replays. A missing or invalid durable end is refused at
/// offset 0. `pace` sees each frame's length and stops the scan when it returns
/// false.
pub(super) fn first_damaged_frame(
    path: &Path,
    mut pace: impl FnMut(u64) -> bool,
) -> io::Result<Option<SegmentDamage>> {
    let sequence = sequence(path)?;
    let end = match read_durable_end(&path.with_extension("end"), sequence) {
        Ok(end) => end,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            return Ok(Some(SegmentDamage::Refused(0)));
        }
        Err(error) => return Err(error),
    };
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    if length != end {
        return Ok(Some(SegmentDamage::Refused(end.min(length))));
    }
    let mut input = BufReader::new(file.take(end));
    let mut position = 0;
    while let Some(frame) = read_wal_frame(&mut input, end - position)? {
        let len = match frame {
            WalFrame::Damaged { stream, .. } => {
                return Ok(Some(SegmentDamage::Quarantined { offset: position, stream }));
            }
            WalFrame::Intact(body) if replays(&body) => body.len(),
            WalFrame::Intact(_) => return Ok(Some(SegmentDamage::Refused(position))),
        };
        let frame = FRAME_HEADER_BYTES as u64 + len as u64;
        position += frame;
        if !pace(frame) {
            return Ok(None);
        }
    }
    Ok((position != end).then_some(SegmentDamage::Refused(position)))
}

/// Whether replay accepts an intact frame's fragment: it decodes, and an entry
/// fragment carries a payload after a header check that holds.
fn replays(body: &[u8]) -> bool {
    let Some((_, flags, payload)) = wal_bytes::decode_fragment(body) else {
        return false;
    };
    flags == CONTINUED
        || (payload.len() > HEADER_CHECK_BYTES
            && payload[..HEADER_CHECK_BYTES]
                == header_check(body.len() as u32, &body[..FRAGMENT_PREFIX_BYTES]))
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
    let end = wal_bytes::decode_durable_end(&record, sequence)
        .ok_or_else(|| invalid("invalid keeper WAL durable end"))?;
    if end > SEGMENT_BYTES {
        return Err(invalid("keeper WAL durable end exceeds segment limit"));
    }
    Ok(end)
}

#[cfg(all(test, feature = "testing"))]
mod scheduled_publication {
    use super::*;
    use crate::stream::testing::dst::{Outcome, Quiescence, Scheduler, is_loss};

    #[test]
    fn marker_and_tail_crash_cuts_leave_the_expected_disk_frontier() {
        for cut in [
            "wal.write", "wal.torn_tail", "wal.sync", "wal.publish_end",
            "wal.marker_write", "wal.marker_sync", "wal.marker_rename",
            "wal.directory_sync", "wal.durable",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let parked = Quiescence::default();
            let mut runtime = tokio::runtime::Builder::new_current_thread();
            parked.install(&mut runtime);
            runtime.enable_time().start_paused(true).build().unwrap().block_on(async {
                let keeper = KeeperId(1);
                let (mut scheduler, io) = Scheduler::new(0, parked);
                let (mut wal, _) = Wal::open(directory.path(), keeper).unwrap();
                wal.schedule(ScheduledIo::new(keeper, io));
                let mut round = Round::default();
                round.push(StreamId(1), true, true, Bytes::from_static(b"round payload"));
                let error = scheduler.drive(wal.write_round(&round), None, |effect| {
                    if effect.operation == cut { Outcome::Lose } else { Outcome::Complete }
                }).await.unwrap().unwrap_err();
                assert!(is_loss(&error), "{cut}: {error}");

                let expected_end = if cut == "wal.durable" { round.len() as u64 } else { 0 };
                let end = read_durable_end(&durable_end_path(&wal.segments, wal.sequence), wal.sequence)
                    .unwrap();
                assert_eq!(end, expected_end, "{cut}");
                if cut == "wal.torn_tail" {
                    assert_eq!(wal.file.metadata().unwrap().len(), (round.len() / 2) as u64);
                }
            });
        }
    }
}

fn write_durable_end(dir: &Path, sequence: u64, end: u64) -> io::Result<()> {
    let record = wal_bytes::encode_durable_end(sequence, end);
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
        let known = read_quarantine(data)?;
        let mut quarantined = known.clone();
        let mut dirty = HashSet::new();
        let mut fragments = HashMap::new();
        let mut uncheckpointed = 0;
        for (expected, (&seq, segment)) in (first..).zip(paths.range(first..)) {
            if seq != expected {
                return Err(invalid("missing keeper WAL segment"));
            }
            let end_path = ends.get(&seq).ok_or_else(|| invalid("missing keeper WAL durable end"))?;
            let end = read_durable_end(end_path, seq)?;
            replay(
                segment,
                end,
                seq == latest,
                keeper,
                &mut states,
                &mut dirty,
                &mut fragments,
                &mut quarantined,
            )?;
            uncheckpointed += end;
        }
        for id in &quarantined {
            states.remove(id);
            dirty.remove(id);
        }
        if quarantined != known {
            // Durable before any checkpoint can retire the damaged segment.
            write_quarantine(data, &quarantined)?;
            let mut lost: Vec<_> = quarantined.difference(&known).map(|id| id.0).collect();
            lost.sort_unstable();
            for id in lost {
                eprintln!("keeper WAL: stream {id:032x} quarantined after a damaged frame");
            }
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
            quarantined,
            rotation: None,
            #[cfg(feature = "testing")]
            effects: None,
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

    #[cfg(feature = "testing")]
    pub fn schedule(&mut self, io: ScheduledIo) {
        self.effects = Some(io);
    }

    #[cfg(feature = "testing")]
    pub fn effects(&self) -> Option<&ScheduledIo> {
        self.effects.as_ref()
    }

    #[cfg(feature = "testing")]
    async fn wait(&mut self, operation: &str) -> io::Result<()> {
        match &self.effects {
            Some(io) => io.wait(operation).await,
            None => Ok(()),
        }
    }

    pub async fn write_round(&mut self, buffer: &Round) -> io::Result<()> {
        if buffer.len() == 0 {
            return Ok(());
        }
        #[cfg(not(test))]
        let limit = SEGMENT_BYTES;
        #[cfg(test)]
        let limit = self.segment_bytes;
        let end = round_end(self.bytes, buffer.len(), limit)
            .ok_or_else(|| invalid("keeper WAL round exceeds segment limit"))?;
        #[cfg(feature = "testing")]
        self.wait("wal.write").await?;
        buffer.write_to(&mut self.file)?;
        #[cfg(feature = "testing")]
        if let Err(error) = self.wait("wal.torn_tail").await {
            if crate::stream::testing::dst::is_loss(&error) {
                self.file.set_len(self.bytes + (buffer.len() / 2) as u64)?;
            }
            return Err(error);
        }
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
        #[cfg(feature = "testing")]
        self.wait("wal.sync").await?;
        sync_file(&self.file)?;
        // A reply cannot be acknowledged until the synced segment length has
        // itself been atomically published and made durable.
        #[cfg(feature = "testing")]
        self.wait("wal.publish_end").await?;
        self.publish_end(end).await?;
        #[cfg(feature = "testing")]
        self.wait("wal.durable").await?;
        self.bytes = end;
        self.uncheckpointed += buffer.len() as u64;
        #[cfg(test)]
        self.rounds.push(buffer.len());
        Ok(())
    }

    async fn publish_end(&mut self, end: u64) -> io::Result<()> {
        #[cfg(feature = "testing")]
        if self.effects.is_some() {
            return self.publish_scheduled_end(end).await;
        }
        write_durable_end(&self.segments, self.sequence, end)
    }

    #[cfg(feature = "testing")]
    async fn publish_scheduled_end(&mut self, end: u64) -> io::Result<()> {
        let path = durable_end_path(&self.segments, self.sequence);
        let temporary = path.with_extension("tmp");
        self.wait("wal.marker_write").await?;
        let mut file = File::create(&temporary)?;
        file.write_all(&wal_bytes::encode_durable_end(self.sequence, end))?;
        self.wait("wal.marker_sync").await?;
        sync_file(&file)?;
        self.wait("wal.marker_rename").await?;
        fs::rename(temporary, path)?;
        if let Err(error) = self.wait("wal.directory_sync").await {
            if crate::stream::testing::dst::is_loss(&error) {
                // A simulated power loss drops the unsynced rename. Recreate
                // the previous durable frontier before cold-opening this disk.
                write_durable_end(&self.segments, self.sequence, self.bytes)?;
            }
            return Err(error);
        }
        sync_directory(&self.segments)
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
        let index = self.index.take().expect("one checkpoint at a time");
        let rewrite = delete
            || index.compaction_due()
            || self.dirty.iter().any(|id| states[id].deleted);
        self.dirty.clear();
        // When startup already switched segments, its empty WAL can be the
        // boundary, unless a pack already took its number: a rewrite or a
        // restored record writes a new pack without new WAL bytes.
        let next = if self.bytes == 0 && !index.references(self.sequence) {
            self.sequence
        } else {
            self.open_next_segment(false)?
        };
        let root = self.root.clone();
        let segment_dir = self.segments.clone();
        let (done, ready) = tokio::sync::oneshot::channel();
        #[cfg(test)]
        let gate = self.rotation_gate.take();
        let checkpoint = persist_checkpoint(
            index,
            root,
            segment_dir,
            next,
            snapshots,
            rewrite,
            #[cfg(feature = "testing")]
            self.effects.clone(),
        );
        #[cfg(feature = "testing")]
        if self.effects.is_some() {
            let (send, receive) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                let result = checkpoint.await;
                let _ = send.send(result);
                let _ = done.send(());
            });
            self.rotation = Some(Rotation {
                worker: RotationWorker::Scheduled(task, receive),
                ready,
                covered: self.uncheckpointed,
            });
            self.bootstrap = false;
            return Ok(());
        }
        let worker = std::thread::Builder::new()
            .name("stream-keeper-checkpoint".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                let result = futures::executor::block_on(checkpoint);
                let _ = done.send(());
                result
            })?;
        self.rotation = Some(Rotation {
            worker: RotationWorker::Thread(worker),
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
        self.index = Some(rotation.worker.finish()?);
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

async fn persist_checkpoint(
    mut index: Checkpoint,
    root: PathBuf,
    segment_dir: PathBuf,
    next: u64,
    snapshots: Vec<Snapshot>,
    rewrite: bool,
    #[cfg(feature = "testing")] effects: Option<ScheduledIo>,
) -> io::Result<Checkpoint> {
    #[cfg(feature = "testing")]
    if let Some(io) = &effects {
        io.wait("checkpoint.write").await?;
    }
    index.write(&root, next, snapshots, rewrite)?;
    #[cfg(feature = "testing")]
    if let Some(io) = &effects {
        io.wait("checkpoint.retire").await?;
    }
    retire_segments(&segment_dir, next)?;
    #[cfg(test)]
    {
        index.syncs = super::durability::syncs();
    }
    Ok(index)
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
            rotation.worker.stop();
        }
    }
}

struct Rotation {
    worker: RotationWorker,
    ready: tokio::sync::oneshot::Receiver<()>,
    covered: u64,
}

enum RotationWorker {
    Thread(std::thread::JoinHandle<io::Result<Checkpoint>>),
    #[cfg(feature = "testing")]
    Scheduled(
        tokio::task::JoinHandle<()>,
        tokio::sync::oneshot::Receiver<io::Result<Checkpoint>>,
    ),
}

impl RotationWorker {
    fn is_finished(&self) -> bool {
        match self {
            Self::Thread(task) => task.is_finished(),
            #[cfg(feature = "testing")]
            Self::Scheduled(task, _) => task.is_finished(),
        }
    }

    fn finish(self) -> io::Result<Checkpoint> {
        match self {
            Self::Thread(task) => task
                .join()
                .map_err(|_| io::Error::other("keeper checkpoint worker panicked"))?,
            #[cfg(feature = "testing")]
            Self::Scheduled(_, mut result) => result.try_recv().map_err(io::Error::other)?,
        }
    }

    fn stop(self) {
        match self {
            Self::Thread(task) => {
                let _ = task.join();
            }
            #[cfg(feature = "testing")]
            Self::Scheduled(task, _) => task.abort(),
        }
    }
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
        Ok((identity, codec::decode_wal_request(self)?))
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
            let take = chunk_size(front.len(), len);
            if take == front.len() {
                self.fragments.pop_front();
            } else {
                front.advance(take);
            }
            len -= take;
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
            let left = len - bytes.len();
            let take = copy_chunk_prefix(&mut bytes, self.chunk(), left);
            self.advance(take);
        }
        Bytes::from(bytes)
    }
}

#[allow(clippy::too_many_arguments)]
fn replay(
    path: &Path,
    end: u64,
    tail: bool,
    keeper: KeeperId,
    states: &mut HashMap<StreamId, Stream>,
    dirty: &mut HashSet<StreamId>,
    fragments: &mut HashMap<StreamId, ContinuedEntry>,
    quarantined: &mut HashSet<StreamId>,
) -> io::Result<()> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    if !replayable_prefix(length, end, tail) {
        return Err(invalid("keeper WAL segment length differs from its durable end"));
    }
    let mut input = BufReader::new(file.take(end));
    let mut position = 0;
    if end == 0 {
        fragments.clear();
    }
    while let Some(frame) = read_wal_frame(&mut input, end - position)? {
        let at_start = position == 0;
        let body = match frame {
            WalFrame::Intact(body) => body,
            WalFrame::Damaged { stream, len } => {
                position += FRAME_HEADER_BYTES as u64 + u64::from(len);
                if at_start {
                    fragments.clear();
                }
                fragments.remove(&stream);
                quarantined.insert(stream);
                continue;
            }
        };
        position += FRAME_HEADER_BYTES as u64 + body.len() as u64;
        let (stream, flags, payload) = wal_bytes::decode_fragment(&body)
            .ok_or_else(|| invalid("invalid keeper WAL fragment"))?;
        let id = StreamId(stream);
        if flags == CONTINUED {
            if at_start {
                continue;
            }
            return Err(invalid("invalid keeper WAL fragment"));
        }
        if at_start {
            fragments.clear();
        }
        let (check, payload) = payload
            .split_at_checked(HEADER_CHECK_BYTES)
            .filter(|(_, payload)| !payload.is_empty())
            .ok_or_else(|| invalid("invalid keeper WAL fragment"))?;
        if check != header_check(body.len() as u32, &body[..FRAGMENT_PREFIX_BYTES]) {
            return Err(invalid("invalid keeper WAL fragment"));
        }
        if quarantined.contains(&id) {
            continue;
        }
        let payload = body.slice_ref(payload);
        let kind = data_fragment(flags).ok_or_else(|| invalid("invalid keeper WAL fragment"))?;
        let (identity, request) = match (fragments.entry(id), kind) {
            (Entry::Vacant(_), ReplayFragment::Whole) => {
                let (identity, request) = wal_bytes::decode_field(&payload)
                    .ok_or_else(|| invalid("short keeper WAL entry"))?;
                (decode_identity(identity)?, codec::decode_wal_request(payload.slice_ref(request))?)
            }
            (Entry::Vacant(entry), ReplayFragment::First) => {
                entry.insert(ContinuedEntry::new(payload));
                continue;
            }
            (Entry::Occupied(mut entry), ReplayFragment::Middle) => {
                entry.get_mut().push(payload)?;
                continue;
            }
            (Entry::Occupied(mut entry), ReplayFragment::Last) => {
                entry.get_mut().push(payload)?;
                entry.remove().decode()?
            }
            (Entry::Occupied(_), ReplayFragment::First | ReplayFragment::Whole) => {
                return Err(invalid("overlapping keeper WAL entries"));
            }
            (Entry::Vacant(_), ReplayFragment::Middle | ReplayFragment::Last) => {
                return Err(invalid("keeper WAL fragment without start"));
            }
        };
        if !replay_routes(
            id.0,
            codec::stream(&request).0,
            identity.is_some(),
            matches!(request, Request::Seal { .. } | Request::Prepare { .. }),
        ) {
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
mod keeper06 {
    use std::{
        collections::{HashSet, VecDeque},
        fs::{self, File, OpenOptions},
        io::{self, BufReader, Write},
        path::{Path, PathBuf},
    };

    use bytes::Bytes;
    use tokio::sync::oneshot;

    use super::{
        FRAME_OVERHEAD, MAX_ENTRY_BYTES, Round, SEGMENT_BYTES, durable_end_path, read_durable_end,
        replayable_prefix, round_end, segment_files, segment_path, wal_bytes,
    };
    use crate::stream::keeper::durability::{
        sync_full, sync_full_directory as sync_directory,
    };
    use crate::stream::{
        codec::invalid,
        keeper::{
            gate::{Cover, Effect, Event},
            store_id::{StoreIdentity, StoreMount},
            wal_replay::{Entry06, Replay06},
        },
        wire::{KeeperId, StreamId},
    };

    pub(in crate::stream::keeper) const STORAGE_EXIT_CODE: i32 = 74;
    pub(in crate::stream::keeper) const KERNEL_ENTRY_LIMIT: usize = MAX_ENTRY_BYTES;

    pub(in crate::stream::keeper) struct Delivery<R> {
        pub done: oneshot::Sender<R>,
        pub output: Output<R>,
    }

    pub(in crate::stream::keeper) enum Output<R> {
        Reply(R),
        Plan(Box<dyn FnOnce(oneshot::Sender<R>) + Send>),
    }

    pub(in crate::stream::keeper) struct WalIo {
        _identity: StoreIdentity,
        root: PathBuf,
        segments: PathBuf,
        file: File,
        cover: Cover,
        failure: Option<io::Error>,
        #[cfg(feature = "testing")]
        schedule: Option<super::ScheduledIo>,
        #[cfg(test)]
        segment_bytes: u64,
    }

    impl WalIo {
        pub fn open(
            identity: &Path,
            root: &Path,
            keeper: KeeperId,
            mount: StoreMount,
        ) -> io::Result<Self> {
            let segments = root.join("segments");
            let identity = StoreIdentity::open(identity, root, keeper, mount, || {
                directories06(&segments)?;
                new_segment06(&segments, 0, false)?;
                Ok(())
            })?;
            let paths = segment_files(&segments, "seg")?;
            let (&sequence, path) = paths
                .last_key_value()
                .ok_or_else(|| invalid("keeper WAL is missing"))?;
            let end = read_durable_end(&durable_end_path(&segments, sequence), sequence)?;
            let file = OpenOptions::new().append(true).open(path)?;
            if end > SEGMENT_BYTES || !replayable_prefix(file.metadata()?.len(), end, true) {
                return Err(invalid(
                    "LKKEEP06 WAL segment is shorter than its published end",
                ));
            }
            sync_full(&file)?;
            sync_directory(root)?;
            sync_directory(&segments)?;
            Ok(Self {
                _identity: identity,
                root: root.into(),
                segments,
                file,
                cover: Cover { sequence, end },
                failure: None,
                #[cfg(feature = "testing")]
                schedule: None,
                #[cfg(test)]
                segment_bytes: SEGMENT_BYTES,
            })
        }

        pub fn root(&self) -> &Path {
            &self.root
        }

        pub fn cover(&self) -> Cover {
            self.cover
        }

        pub fn free_bytes(&self) -> io::Result<u64> {
            fs2::available_space(&self.root)
        }

        pub fn recover(
            &mut self,
            first: u64,
            known_gone: HashSet<StreamId>,
            mut apply: impl FnMut(StreamId, Entry06) -> io::Result<()>,
        ) -> io::Result<Vec<StreamId>> {
            let paths = segment_files(&self.segments, "seg")?;
            let ends = segment_files(&self.segments, "end")?;
            let latest = self.cover.sequence;
            if !paths.contains_key(&first) {
                return Err(invalid("LKKEEP06 checkpoint does not match the WAL"));
            }
            for (&sequence, marker) in ends.range(first..) {
                if !paths.contains_key(&sequence)
                    && (latest.checked_add(1) != Some(sequence)
                        || read_durable_end(marker, sequence)? != 0)
                {
                    return Err(invalid("LKKEEP06 WAL durable end has no segment"));
                }
            }
            let mut replay = Replay06::with_gone(known_gone);
            let mut expected = Some(first);
            for (&sequence, path) in paths.range(first..) {
                if expected != Some(sequence) {
                    return Err(invalid("missing LKKEEP06 WAL segment"));
                }
                expected = sequence.checked_add(1);
                let file = File::open(path)?;
                let marker = ends
                    .get(&sequence)
                    .ok_or_else(|| invalid("missing LKKEEP06 WAL durable end"))?;
                let end = read_durable_end(marker, sequence)?;
                if end > SEGMENT_BYTES
                    || !replayable_prefix(file.metadata()?.len(), end, sequence == latest)
                {
                    return Err(invalid(
                        "LKKEEP06 WAL length differs from its published end",
                    ));
                }
                replay.segment(BufReader::new(file), end, KERNEL_ENTRY_LIMIT, &mut apply)?;
            }
            // Never append to an old boot's torn tail or continue a partial entry.
            if self.file.metadata()?.len() > self.cover.end {
                self.file.set_len(self.cover.end)?;
                sync_full(&self.file)?;
            }
            if self.cover.end != 0 {
                self.roll(false)?;
            }
            let mut lost = replay.discovered_loss().collect::<Vec<_>>();
            lost.sort_unstable_by_key(|stream| stream.0);
            Ok(lost)
        }

        #[cfg(feature = "testing")]
        pub fn schedule(&mut self, schedule: super::ScheduledIo) {
            self.schedule = Some(schedule);
        }

        #[cfg(feature = "testing")]
        pub fn effects(&self) -> Option<&super::ScheduledIo> {
            self.schedule.as_ref()
        }

        #[cfg(feature = "testing")]
        async fn wait(&self, effect: &str) -> io::Result<()> {
            match &self.schedule {
                Some(schedule) => schedule.wait(effect).await,
                None => Ok(()),
            }
        }

        #[cfg(test)]
        pub fn limit_segment_for_test(&mut self, bytes: u64) {
            assert!(bytes >= 3 * FRAME_OVERHEAD as u64);
            self.segment_bytes = bytes;
        }

        fn limit(&self) -> u64 {
            #[cfg(test)]
            return self.segment_bytes;
            #[cfg(not(test))]
            return SEGMENT_BYTES;
        }

        pub fn next_group(&mut self, remaining: &mut Groups) -> io::Result<(Cover, Round)> {
            if !remaining.entries.is_empty()
                && self.limit() - self.cover.end <= FRAME_OVERHEAD as u64
            {
                self.roll(remaining.offset != 0)?;
            }
            let mut room = (self.limit() - self.cover.end) as usize;
            let mut round = Round::default();
            while let Some((stream, bytes)) = remaining.entries.front() {
                let Some(end) = crate::stream::keeper::wal_replay::fragment_end(
                    remaining.offset,
                    bytes.len(),
                    room.saturating_sub(FRAME_OVERHEAD),
                ) else {
                    break;
                };
                let fragment = bytes.slice(remaining.offset..end);
                let last = end == bytes.len();
                room -= FRAME_OVERHEAD + fragment.len();
                round.push(*stream, remaining.offset == 0, last, fragment);
                remaining.offset = end;
                if last {
                    remaining.entries.pop_front();
                    remaining.offset = 0;
                }
            }
            let end = round_end(self.cover.end, round.len(), self.limit())
                .ok_or_else(|| invalid("LKKEEP06 WAL group exceeds segment limit"))?;
            Ok((Cover { end, ..self.cover }, round))
        }

        /// The checkpoint freezes a complete image and rotates at a fresh
        /// segment, which becomes the first replay segment of the new index.
        pub fn checkpoint_boundary(&mut self) -> io::Result<u64> {
            self.roll(false)?;
            Ok(self.cover.sequence)
        }

        pub fn retire(&self, first: u64) -> io::Result<()> {
            let paths = segment_files(&self.segments, "seg")?;
            let ends = segment_files(&self.segments, "end")?;
            let mut covered = paths.range(..first).chain(ends.range(..first)).peekable();
            if covered.peek().is_some() {
                for (_, path) in covered {
                    fs::remove_file(path)?;
                }
                sync_directory(&self.segments)?;
            }
            Ok(())
        }

        fn roll(&mut self, continuation: bool) -> io::Result<()> {
            let sequence = self
                .cover
                .sequence
                .checked_add(1)
                .ok_or_else(|| invalid("LKKEEP06 WAL sequence exhausted"))?;
            (self.file, self.cover.end) = new_segment06(&self.segments, sequence, continuation)?;
            self.cover.sequence = sequence;
            Ok(())
        }

        pub fn failed(&mut self, error: io::Error) -> Event {
            self.failure = Some(error);
            Event::Failed
        }

        pub async fn execute<R>(
            &mut self,
            effect: Effect,
            round: &Round,
            deliveries: &mut [Option<Delivery<R>>],
        ) -> Option<Event> {
            if let Effect::Release(tokens) = effect {
                let batch: Option<Vec<_>> = tokens
                    .into_iter()
                    .map(|token| deliveries.get_mut(token.token().0)?.take())
                    .collect();
                let Some(batch) = batch else {
                    return Some(
                        self.failed(invalid("missing or duplicate LKKEEP06 release token")),
                    );
                };
                for Delivery { done, output } in batch {
                    match output {
                        Output::Reply(reply) => {
                            let _ = done.send(reply);
                        }
                        Output::Plan(run) => run(done),
                    }
                }
                return None;
            }
            if matches!(effect, Effect::Stop) {
                for delivery in deliveries {
                    *delivery = None;
                }
                let error = self.failure.take();
                eprintln!("keeper storage halted: {error:?}");
                #[cfg(feature = "testing")]
                if let Some(schedule) = &self.schedule {
                    let _ = schedule.wait("wal.stop").await;
                    return None;
                }
                std::process::exit(STORAGE_EXIT_CODE);
            }
            Some(match self.execute_storage(effect, round).await {
                Ok(next) => next,
                Err(error) => self.failed(error),
            })
        }

        async fn execute_storage(&mut self, effect: Effect, round: &Round) -> io::Result<Event> {
            match effect {
                Effect::Write(cover) => {
                    #[cfg(feature = "testing")]
                    self.wait("wal.write").await?;
                    round.write_to(&mut self.file)?;
                    #[cfg(feature = "testing")]
                    if let Err(error) = self.wait("wal.torn_tail").await {
                        if crate::stream::testing::dst::is_loss(&error) {
                            self.file
                                .set_len(self.cover.end + (round.len() / 2) as u64)?;
                        }
                        return Err(error);
                    }
                    Ok(Event::Written(cover))
                }
                Effect::Sync(cover) => {
                    #[cfg(feature = "testing")]
                    if let Some(schedule) = &self.schedule {
                        schedule.wait_storage("wal.sync").await?;
                    }
                    sync_full(&self.file)?;
                    #[cfg(feature = "testing")]
                    self.wait("wal.segment_synced").await?;
                    Ok(Event::Synced(cover))
                }
                Effect::Rename(cover) => {
                    #[cfg(feature = "testing")]
                    self.wait("wal.publish_end").await?;
                    let path = durable_end_path(&self.segments, cover.sequence);
                    let temporary = path.with_extension("tmp");
                    let mut file = File::options()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&temporary)?;
                    file.write_all(&wal_bytes::encode_durable_end(cover.sequence, cover.end))?;
                    #[cfg(feature = "testing")]
                    self.wait("wal.marker_written").await?;
                    sync_full(&file)?;
                    #[cfg(feature = "testing")]
                    self.wait("wal.marker_synced").await?;
                    #[cfg(feature = "testing")]
                    self.wait("wal.rename_end").await?;
                    fs::rename(temporary, path)?;
                    #[cfg(feature = "testing")]
                    self.wait("wal.marker_renamed").await?;
                    Ok(Event::Renamed(cover))
                }
                Effect::SyncDirectory(cover) => {
                    #[cfg(feature = "testing")]
                    self.wait("wal.sync_directory").await?;
                    sync_directory(&self.segments)?;
                    #[cfg(feature = "testing")]
                    self.wait("wal.durable").await?;
                    self.cover = cover;
                    Ok(Event::Published(cover))
                }
                Effect::Release(_) | Effect::Stop => unreachable!("handled by execute"),
            }
        }
    }

    pub(in crate::stream::keeper) fn directories06(path: &Path) -> io::Result<()> {
        if path.is_dir() {
            return Ok(());
        }
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        directories06(parent)?;
        fs::create_dir(path)?;
        sync_directory(parent)
    }

    pub(in crate::stream::keeper) fn atomic_file06(
        path: &Path,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        let temporary = path.with_extension("tmp");
        let mut file = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        write(&mut file)?;
        sync_full(&file)?;
        fs::rename(temporary, path)?;
        sync_directory(path.parent().expect("file has parent"))
    }

    fn new_segment06(dir: &Path, sequence: u64, continuation: bool) -> io::Result<(File, u64)> {
        let durable = durable_end_path(dir, sequence);
        atomic_file06(&durable, |file| {
            file.write_all(&wal_bytes::encode_durable_end(sequence, 0))
        })?;
        let mut file = File::options()
            .create_new(true)
            .append(true)
            .open(segment_path(dir, sequence))?;
        let mut marker = Vec::new();
        if continuation {
            assert!(wal_bytes::encode_fragment(
                &mut marker,
                0,
                super::CONTINUED,
                &[0]
            ));
            file.write_all(&marker)?;
        }
        sync_full(&file)?;
        sync_directory(dir)?;
        let end = marker.len() as u64;
        if end != 0 {
            atomic_file06(&durable, |file| {
                file.write_all(&wal_bytes::encode_durable_end(sequence, end))
            })?;
        }
        Ok((file, end))
    }

    pub(in crate::stream::keeper) struct Groups {
        entries: VecDeque<(StreamId, Bytes)>,
        offset: usize,
    }

    impl Groups {
        pub fn new(entries: VecDeque<(StreamId, Bytes)>) -> io::Result<Self> {
            if entries
                .iter()
                .any(|(_, entry)| entry.is_empty() || entry.len() > KERNEL_ENTRY_LIMIT)
            {
                return Err(invalid("invalid LKKEEP06 WAL operation"));
            }
            Ok(Self { entries, offset: 0 })
        }

        pub fn is_empty(&self) -> bool {
            self.entries.is_empty()
        }
    }
}

pub(super) use keeper06::{
    Delivery, Groups, KERNEL_ENTRY_LIMIT, Output, WalIo, atomic_file06, directories06,
};
