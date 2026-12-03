//! Segmented keeper WAL. The checkpoint chooses a complete segment boundary.
//! Physical segments may roll between fragments, but never exceed their byte cap.
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, IoSlice, Read, Write},
    path::{Path, PathBuf},
};

use bytes::Bytes;
use journal_history::StreamId;

use super::{
    wal_bytes::{self, DURABLE_END_BYTES, FRAGMENT_PREFIX_BYTES, FRAME_HEADER_BYTES},
    wal_layout::{replayable_prefix, round_end},
    wal_replay::{END, START},
};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) const SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
/// A fragment's frame header, stream and flags, then a check over its length,
/// stream and flags. A frame whose body fails its CRC still names its stream and
/// its extent when that check holds (section 15.2).
pub(super) const FRAME_OVERHEAD: usize = FRAME_HEADER_BYTES + FRAGMENT_HEADER_BYTES;
const FRAGMENT_HEADER_BYTES: usize = FRAGMENT_PREFIX_BYTES + HEADER_CHECK_BYTES;
const HEADER_CHECK_BYTES: usize = 4;
const CONTINUED: u8 = 4;

#[cfg(feature = "testing")]
#[derive(Clone)]
pub(super) struct ScheduledIo {
    endpoint: String,
    io: crate::stream::testing::dst::Io,
}

#[cfg(feature = "testing")]
impl ScheduledIo {
    pub(super) fn new(keeper: journal_history::KeeperId, io: crate::stream::testing::dst::Io) -> Self {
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
    let flags = (u8::from(first) * START) | (u8::from(last) * END);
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
        let flags = (u8::from(first) * START) | (u8::from(last) * END);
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
            for (slots, fragment) in buffers.as_chunks_mut::<3>().0.iter_mut().zip(batch) {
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
        FRAME_OVERHEAD, Round, SEGMENT_BYTES, durable_end_path, read_durable_end,
        replayable_prefix, round_end, segment_files, segment_path, wal_bytes,
    };
    use crate::stream::keeper::durability::{
        probe_full_sync, sync_full, sync_full_directory as sync_directory,
    };
    use crate::stream::keeper::{
        gate::{Cover, Effect, Event},
        store_id::{StoreIdentity, StoreMount},
        wal_replay::{Entry06, recover},
    };
    use journal_history::{KeeperId, StreamId};

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    pub(in crate::stream::keeper) const STORAGE_EXIT_CODE: i32 = 74;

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
            probe_full_sync(&segments, &file)?;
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
            apply: impl FnMut(StreamId, Entry06) -> io::Result<()>,
        ) -> io::Result<Vec<StreamId>> {
            let latest = self.cover.sequence;
            let paths = segment_files(&self.segments, "seg")?;
            let ends = segment_files(&self.segments, "end")?;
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
            let mut expected = Some(first);
            let segments = paths.range(first..).map(|(&sequence, path)| {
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
                Ok((BufReader::new(file), end))
            });
            let lost = recover(segments, known_gone, apply)?;
            // Never append to an old boot's torn tail or continue a partial entry.
            if self.file.metadata()?.len() > self.cover.end {
                self.file.set_len(self.cover.end)?;
                sync_full(&self.file)?;
            }
            if self.cover.end != 0 {
                self.roll(false)?;
            }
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
                    .tokens()
                    .map(|token| deliveries.get_mut(token.0)?.take())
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
            if entries.iter().any(|(_, entry)| entry.is_empty()) {
                return Err(invalid("invalid LKKEEP06 WAL operation"));
            }
            Ok(Self { entries, offset: 0 })
        }

        pub fn is_empty(&self) -> bool {
            self.entries.is_empty()
        }
    }
}

pub(super) use keeper06::{Delivery, Groups, Output, WalIo, atomic_file06, directories06};
