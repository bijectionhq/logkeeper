//! The keeper checkpoint: an INDEX naming a row file and the first WAL
//! segment to replay. The row file holds the keeper-wide row
//! (`create_floor`) and one row per segment copy; payload rows double as
//! the packs that later images read from.

use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use super::{checkpoint_bytes, wal_bytes::FRAME_HEADER_BYTES};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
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

const KERNEL_INDEX_MAGIC: &[u8; 8] = b"LKIDX009";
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

pub(super) use keeper_kernel_rows::{PackedEntry, load_images, snapshot_bytes, snapshot_images};

mod keeper_kernel_rows {
    use std::{
        collections::HashSet,
        fs::File,
        io::{self, BufReader, Read, Seek, SeekFrom, Write},
        sync::Arc,
    };

    use bytes::Bytes;
    use journal_history::{
        Lsn, StreamId,
        attest::{Certificate, CertifiedLink},
        kernel::{Ballot, Entry, Genesis, NodeId, Tenure},
        merkle::Frontier,
    };
    use parking_lot::Mutex;

    use crate::stream::{
        keeper::{
            chain::authenticated::StoreImage,
            checkpoint_bytes::{
                SnapshotMetadata, decode_snapshot_metadata, encode_snapshot_metadata,
                snapshot_frame_header,
            },
            kernel::{KRequest, Life, Record, Sigma},
            life::{Forgotten, Image},
            sigma::{Images, StoredEntry},
            wal_bytes::{decode_frame_body, decode_frame_header},
        },
        kwire::{Certified, Reply, codec},
    };

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    const LIVE: u8 = 0;
    const GONE: u8 = 2;
    /// The keeper-wide row: `floor` holds the `create_floor`.
    const KEEPER: u8 = 3;
    const FORGOTTEN_ROW: u8 = 0xfe;
    /// The copy's `last_masking` scalar (CONTRACT §5a), after the forgotten
    /// prefix: leaves keep no masking bit, so it is never rebuilt from them.
    const MASKING_ROW: u8 = 0xfd;
    const EXTENT: usize = 8;
    /// A record body row follows; the marker is its masking bit.
    const PAYLOAD_ROW: &[u8] = &[0];
    const MASKING_PAYLOAD_ROW: &[u8] = &[1];
    const LINKS_ONLY: u8 = 0xff;
    #[derive(Clone)]
    pub(in crate::stream::keeper) struct PackedEntry {
        file: Arc<Mutex<File>>,
        start: u64,
        end: u64,
    }

    impl PackedEntry {
        pub fn read(&self) -> io::Result<crate::stream::Body> {
            let mut file = self.file.lock();
            file.seek(SeekFrom::Start(self.start))?;
            let mut length = self.end - self.start;
            let masking = match read_frame(&mut *file, &mut length)?.as_ref() {
                PAYLOAD_ROW => false,
                MASKING_PAYLOAD_ROW => true,
                _ => return Err(invalid("LKKEEP06 pack row changed")),
            };
            let bytes = read_frame(&mut *file, &mut length)?;
            if length != 0 {
                return Err(invalid("LKKEEP06 pack row changed"));
            }
            Ok(crate::stream::Body { bytes, masking })
        }
    }

    const FALLBACK_BALLOT: Ballot = Ballot {
        epoch: 0,
        identity: [0; 32],
        node: NodeId(0),
        proposal: 0,
        tenure: Tenure::Writer,
    };

    pub(in crate::stream::keeper) fn snapshot_bytes(images: &Images) -> io::Result<u64> {
        struct Count(u64);

        impl Write for Count {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0 = self
                    .0
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| invalid("LKKEEP06 snapshot length exceeds u64"))?;
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut count = Count(0);
        snapshot_images(images, Lsn(0), &mut count)?;
        Ok(count.0)
    }

    pub(in crate::stream::keeper) fn snapshot_images(
        images: &Images,
        create_floor: Lsn,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        let keeper = encode_snapshot_metadata(SnapshotMetadata {
            tag: KEEPER,
            stream: 0,
            count: 0,
            cut: 0,
            floor: create_floor.0,
        });
        write_frame(writer, &keeper)?;
        let mut streams = images.iter().collect::<Vec<_>>();
        streams.sort_unstable_by_key(|(stream, _)| stream.0);
        for (&stream, image) in streams {
            let (tag, count, cut, floor, promised, synced) = match &image.meta {
                Life::Absent => continue,
                Life::Live(sigma) => (
                    LIVE,
                    image.entries.len() as u64,
                    sigma.cut,
                    sigma.floor.0,
                    sigma.promised,
                    sigma.synced,
                ),
                Life::Gone => (GONE, 0, 0, 0, None, None),
            };
            let row = encode_snapshot_metadata(SnapshotMetadata {
                tag,
                stream: stream.0,
                count,
                cut,
                floor,
            });
            write_frame(writer, &row)?;
            if tag == GONE {
                continue;
            }
            let genesis = image
                .genesis()
                .ok_or_else(|| invalid("LKKEEP06 snapshot misses its genesis"))?;
            write_request(
                writer,
                stream,
                KRequest::Join {
                    genesis: genesis.clone(),
                },
            )?;
            for b in [promised, synced] {
                match b {
                    Some(b) => write_request(writer, stream, KRequest::Promise { b })?,
                    None => write_frame(writer, &[0])?,
                }
            }
            let attachment = encode_store(stream, genesis, &image.store.certified)?;
            write_frame(writer, &attachment)?;
            write_forgotten(writer, stream, &image.forgotten)?;
            let mut masking = vec![MASKING_ROW];
            masking.extend_from_slice(&image.last_masking.0.to_be_bytes());
            write_frame(writer, &masking)?;
            match &image.meta {
                Life::Live(_) => {
                    for entry in &image.entries {
                        if let Entry::Record(Record::Payload(payload)) = entry {
                            // Keep the entire u32-sized frame available for record bytes.
                            let marker = if payload.masking {
                                MASKING_PAYLOAD_ROW
                            } else {
                                PAYLOAD_ROW
                            };
                            write_frame(writer, marker)?;
                            write_frame(writer, &payload.bytes)?;
                        } else {
                            write_frame(
                                writer,
                                &encode_entries(stream, vec![entry.clone()], None)?,
                            )?;
                        }
                    }
                }
                _ => unreachable!("handled above"),
            }
        }
        Ok(())
    }

    /// The forgotten prefix of a live copy: counts, frontier peaks, link
    /// indices, then the links themselves as one entries frame.
    fn write_forgotten(
        writer: &mut impl Write,
        stream: StreamId,
        forgotten: &Forgotten,
    ) -> io::Result<()> {
        let peaks = forgotten.frontier.peaks().collect::<Vec<_>>();
        let mut row = Vec::with_capacity(1 + 8 * 3 + 4 + 32 * peaks.len() + 4 + 8 * forgotten.links.len());
        row.push(FORGOTTEN_ROW);
        row.extend_from_slice(&forgotten.entries.to_be_bytes());
        row.extend_from_slice(&forgotten.records.to_be_bytes());
        row.extend_from_slice(&forgotten.frontier.size().to_be_bytes());
        row.extend_from_slice(&(peaks.len() as u32).to_be_bytes());
        for peak in &peaks {
            row.extend_from_slice(peak);
        }
        row.extend_from_slice(&(forgotten.links.len() as u32).to_be_bytes());
        for (index, _) in &forgotten.links {
            row.extend_from_slice(&index.to_be_bytes());
        }
        write_frame(writer, &row)?;
        let links = forgotten
            .links
            .iter()
            .map(|(_, link)| Entry::Link(link.clone()))
            .collect();
        write_frame(writer, &encode_entries(stream, links, None)?)
    }

    fn read_forgotten(
        stream: StreamId,
        reader: &mut impl Read,
        left: &mut u64,
    ) -> io::Result<Forgotten> {
        use bytes::Buf;

        let row = read_frame(reader, left)?;
        let mut body = row.as_ref();
        let short = || invalid("LKKEEP06 invalid forgotten prefix row");
        if body.len() < 1 + 8 * 3 + 4 || body.get_u8() != FORGOTTEN_ROW {
            return Err(short());
        }
        let entries = body.get_u64();
        let records = body.get_u64();
        let size = body.get_u64();
        let peak_count = body.get_u32() as usize;
        if body.len() < peak_count.saturating_mul(32).saturating_add(4) {
            return Err(short());
        }
        let mut peaks = Vec::with_capacity(peak_count);
        for _ in 0..peak_count {
            let mut peak = [0; 32];
            body.copy_to_slice(&mut peak);
            peaks.push(peak);
        }
        let link_count = body.get_u32() as usize;
        if body.len() != link_count.saturating_mul(8) {
            return Err(short());
        }
        let indices = (0..link_count).map(|_| body.get_u64()).collect::<Vec<_>>();
        let frontier = Frontier::from_peaks(size, &peaks).ok_or_else(short)?;
        let (stored, attached) = decode_entries(stream, read_frame(reader, left)?)?;
        if attached.is_some() || stored.len() != indices.len() || size != records {
            return Err(short());
        }
        let mut links = Vec::with_capacity(stored.len());
        let mut previous = None;
        for (index, entry) in indices.into_iter().zip(stored) {
            let Entry::Link(link) = entry else {
                return Err(short());
            };
            if index >= entries || previous.is_some_and(|previous| index <= previous) {
                return Err(short());
            }
            previous = Some(index);
            links.push((index, link));
        }
        if records.saturating_add(links.len() as u64) != entries {
            return Err(short());
        }
        Ok(Forgotten {
            entries,
            records,
            links,
            frontier,
        })
    }

    fn write_request(
        writer: &mut impl Write,
        stream: StreamId,
        request: KRequest<crate::stream::Body>,
    ) -> io::Result<()> {
        write_frame(writer, &codec::encode_wal_request(stream, &request, None)?)
    }

    fn encode_entries(
        stream: StreamId,
        entries: Vec<StoredEntry>,
        certified: Option<&Certified>,
    ) -> io::Result<Bytes> {
        codec::encode_wal_request(
            stream,
            &KRequest::Accept {
                b: FALLBACK_BALLOT,
                start: 0,
                entries,
                cut: 0,
                floor: Lsn(1),
            },
            certified,
        )
    }

    fn decode_entries(
        stream: StreamId,
        bytes: Bytes,
    ) -> io::Result<(Vec<StoredEntry>, Option<Certified>)> {
        match codec::decode_wal_request(stream, bytes)? {
            (
                KRequest::Accept {
                    b: FALLBACK_BALLOT,
                    start: 0,
                    entries,
                    cut: 0,
                    floor: Lsn(1),
                },
                certified,
            ) => Ok((entries, certified)),
            _ => Err(invalid("LKKEEP06 invalid snapshot log frame")),
        }
    }

    fn encode_store(stream: StreamId, genesis: &Genesis, store: &StoreImage) -> io::Result<Bytes> {
        let links = store.links().cloned().collect::<Vec<_>>();
        if let Some(head) = store.head() {
            let attachment = Certified {
                head: head.clone(),
                links,
            };
            return encode_entries(stream, Vec::new(), Some(&attachment));
        }
        if links.is_empty() {
            return encode_entries(stream, Vec::new(), None);
        }
        // The original Accept row requires a head. Use a tagged Chain frame
        // when only link evidence is present, leaving existing rows readable.
        let frame = codec::encode_reply(&Reply::Chain {
            genesis: genesis.clone(),
            links,
            certified: None,
        })?;
        let mut row = Vec::with_capacity(1 + frame.len());
        row.push(LINKS_ONLY);
        row.extend_from_slice(&frame);
        Ok(Bytes::from(row))
    }

    fn decode_store(
        stream: StreamId,
        genesis: &Genesis,
        frame: Bytes,
    ) -> io::Result<(Option<Certificate>, Vec<CertifiedLink>)> {
        if frame.first() == Some(&LINKS_ONLY) {
            return match codec::decode_reply(frame.slice(1..))? {
                Reply::Chain {
                    genesis: found,
                    links,
                    certified: None,
                } if &found == genesis => Ok((None, links)),
                _ => Err(invalid("LKKEEP06 invalid links-only snapshot attachment")),
            };
        }
        let (empty, certified) = decode_entries(stream, frame)?;
        if !empty.is_empty() {
            return Err(invalid("LKKEEP06 invalid snapshot attachment"));
        }
        Ok(certified.map_or((None, Vec::new()), |certified| {
            (Some(certified.head), certified.links)
        }))
    }

    fn read_entry(
        stream: StreamId,
        reader: &mut impl Read,
        left: &mut u64,
    ) -> io::Result<StoredEntry> {
        let frame = read_frame(reader, left)?;
        let masking = match frame.as_ref() {
            PAYLOAD_ROW => Some(false),
            MASKING_PAYLOAD_ROW => Some(true),
            _ => None,
        };
        if let Some(masking) = masking {
            let bytes = read_frame(reader, left)?;
            return Ok(Entry::Record(Record::Payload(crate::stream::Body {
                bytes,
                masking,
            })));
        }
        let (mut entries, attached) = decode_entries(stream, frame)?;
        match entries.pop() {
            Some(entry @ (Entry::Record(Record::Leaf(_)) | Entry::Link(_)))
                if entries.is_empty() && attached.is_none() =>
            {
                Ok(entry)
            }
            _ => Err(invalid("LKKEEP06 invalid snapshot entry extent")),
        }
    }

    /// The checkpointed images and the keeper's `create_floor`.
    pub(in crate::stream::keeper) fn load_images(
        rows: Option<File>,
    ) -> io::Result<((Images, Lsn), HashSet<StreamId>)> {
        let Some(rows) = rows else {
            return Ok(((Images::new(), Lsn(0)), HashSet::new()));
        };
        let total = rows.metadata()?.len();
        let mut left = total;
        let pack = Arc::new(Mutex::new(rows.try_clone()?));
        let mut rows = BufReader::new(rows);
        let mut images = Images::new();
        let mut gone = HashSet::new();
        let mut create_floor = None;
        while left > 0 {
            let metadata = read_frame(&mut rows, &mut left)?;
            let SnapshotMetadata {
                tag,
                stream,
                count,
                cut,
                floor,
            } = decode_snapshot_metadata(&metadata)
                .ok_or_else(|| invalid("LKKEEP06 invalid snapshot metadata"))?;
            if tag == KEEPER {
                if stream != 0 || count != 0 || cut != 0 || create_floor.is_some() {
                    return Err(invalid("LKKEEP06 invalid keeper row"));
                }
                create_floor = Some(Lsn(floor));
                continue;
            }
            let stream = StreamId(stream);
            if count > left / EXTENT as u64 || images.contains_key(&stream) {
                return Err(invalid("LKKEEP06 invalid snapshot stream"));
            }
            let mut image = Image::default();
            if tag == GONE {
                if count != 0 || floor != 0 {
                    return Err(invalid("LKKEEP06 invalid Gone row"));
                }
                image.lose();
                gone.insert(stream);
            } else {
                let request = read_request(stream, &mut rows, &mut left)?;
                let KRequest::Join { genesis } = request else {
                    return Err(invalid("LKKEEP06 invalid snapshot genesis"));
                };
                if genesis.stream_id() != Ok(stream) {
                    return Err(invalid("LKKEEP06 invalid snapshot genesis route"));
                }
                let promised = read_ballot(stream, &mut rows, &mut left)?;
                let synced = read_ballot(stream, &mut rows, &mut left)?;
                let (head, links) =
                    decode_store(stream, &genesis, read_frame(&mut rows, &mut left)?)?;
                let forgotten = read_forgotten(stream, &mut rows, &mut left)?;
                let masking = read_frame(&mut rows, &mut left)?;
                let last_masking = match masking.split_first() {
                    Some((&MASKING_ROW, scalar)) => {
                        Lsn(u64::from_be_bytes(scalar.try_into().map_err(|_| {
                            invalid("LKKEEP06 invalid masking row")
                        })?))
                    }
                    _ => return Err(invalid("LKKEEP06 invalid masking row")),
                };
                if cut < forgotten.entries || cut > forgotten.entries.saturating_add(count) {
                    return Err(invalid("LKKEEP06 invalid snapshot stream"));
                }
                let mut entries = Vec::new();
                let mut packed = Vec::new();
                for _ in 0..count {
                    let start = total - left;
                    let entry = read_entry(stream, &mut rows, &mut left)?;
                    let disk =
                        matches!(entry, Entry::Record(Record::Payload(_))).then(|| PackedEntry {
                            file: Arc::clone(&pack),
                            start,
                            end: total - left,
                        });
                    packed.push(disk);
                    entries.push(entry);
                }
                if tag == LIVE && floor != 0 {
                    image.meta = Life::Live(Sigma {
                        genesis,
                        promised,
                        synced,
                        cut,
                        floor: Lsn(floor),
                    });
                    image.entries = entries;
                    image.packed = packed;
                    image.forgotten = forgotten;
                    image.last_masking = last_masking;
                    if head.is_some() || !links.is_empty() {
                        let chain = image.history_chain()?;
                        image.store.certified = StoreImage::from_durable_parts(&chain, head, links);
                    }
                    if !image.material_complete() {
                        return Err(invalid("LKKEEP06 snapshot omitted retained record data"));
                    }
                } else {
                    return Err(invalid("LKKEEP06 invalid snapshot lifecycle"));
                }
            }
            images.insert(stream, image);
        }
        let create_floor =
            create_floor.ok_or_else(|| invalid("LKKEEP06 snapshot misses its keeper row"))?;
        Ok(((images, create_floor), gone))
    }

    fn write_frame(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
        let header = snapshot_frame_header(body)
            .ok_or_else(|| invalid("LKKEEP06 snapshot row is too large"))?;
        writer.write_all(&header)?;
        writer.write_all(body)
    }

    fn read_frame(reader: &mut impl Read, left: &mut u64) -> io::Result<Bytes> {
        if *left < EXTENT as u64 {
            return Err(invalid("LKKEEP06 snapshot truncated"));
        }
        let mut header = [0; EXTENT];
        reader.read_exact(&mut header)?;
        let (len, crc) = decode_frame_header(&header, *left, u32::MAX as usize)
            .ok_or_else(|| invalid("LKKEEP06 invalid snapshot frame length"))?;
        let mut body = Vec::new();
        body.try_reserve_exact(len as usize)
            .map_err(io::Error::other)?;
        body.resize(len as usize, 0);
        reader.read_exact(&mut body)?;
        if !decode_frame_body(len, crc, &body) {
            return Err(invalid("LKKEEP06 snapshot frame checksum mismatch"));
        }
        *left -= EXTENT as u64 + u64::from(len);
        Ok(Bytes::from(body))
    }

    /// CONTRACT §5a: a checkpoint keeps each body's masking bit and the
    /// copy's `last_masking`, also once trimmed records became leaves.
    #[test]
    fn snapshot_keeps_masking_bits_and_the_scalar() -> io::Result<()> {
        use crate::stream::{Body, keeper::kernel::Delta};
        use journal_history::{
            JournalId, KeeperId,
            attest::{Anchor, RosterEntry},
            kernel::{CellId, Member, Params, PoolId, Scope},
        };

        let initial = (1..=3u8)
            .map(|index| RosterEntry {
                member: Member {
                    keeper: KeeperId(index.into()),
                    key: [index; 32],
                },
                zone: format!("z{index}"),
                attestation: None,
            })
            .collect();
        let params = Params {
            n: 3,
            quiet_ms: journal_history::kernel::Q_CELL_MS,
            quota_bytes: 1 << 20,
            max_record_bytes: 64,
            max_batch_bytes: 256,
        };
        let scope = Scope {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
        };
        let anchor = Anchor::new(JournalId(1), params, scope, initial).unwrap();
        let genesis = anchor.genesis().clone();
        let stream = genesis.stream_id().unwrap();
        let mut image = Image::default();
        image.apply(
            Delta::Join(Sigma {
                genesis,
                promised: None,
                synced: None,
                cut: 0,
                floor: Lsn(1),
            }),
            None,
        )?;
        let entries = vec![
            Entry::Record(Record::Payload(Body::plain(&b"a"[..]))),
            Entry::Record(Record::Payload(Body::masking(&b"b"[..]))),
            Entry::Record(Record::Payload(Body::plain(&b"c"[..]))),
        ];
        image.apply(
            Delta::Accept {
                start: 0,
                entries,
                synced: None,
                cut: 3,
                floor: Lsn(1),
            },
            None,
        )?;
        assert_eq!(image.last_masking, Lsn(2));
        // Trim through the masking record: it becomes a leaf.
        image.apply(Delta::Trim { floor: Lsn(3) }, None)?;
        assert!(matches!(image.entries[1], Entry::Record(Record::Leaf(_))));
        assert_eq!(image.last_masking, Lsn(2));

        let mut images = Images::new();
        images.insert(stream, image);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("rows");
        let mut rows = std::fs::File::create(&path)?;
        snapshot_images(&images, Lsn(0), &mut rows)?;
        drop(rows);
        let ((loaded, _), _) = load_images(Some(std::fs::File::open(&path)?))?;
        let loaded = &loaded[&stream];
        assert_eq!(loaded.last_masking, Lsn(2));
        assert!(matches!(
            &loaded.entries[2],
            Entry::Record(Record::Payload(body)) if !body.masking && body.bytes == b"c"[..]
        ));
        assert_eq!(loaded.payload(2)?, Some(Body::plain(&b"c"[..])));

        // A retained masking body keeps its bit through the pack row.
        let mut image = loaded.clone();
        image.apply(
            Delta::Accept {
                start: 3,
                entries: vec![Entry::Record(Record::Payload(Body::masking(&b"d"[..])))],
                synced: None,
                cut: 4,
                floor: Lsn(3),
            },
            None,
        )?;
        assert_eq!(image.last_masking, Lsn(4));
        let mut images = Images::new();
        images.insert(stream, image);
        let mut rows = std::fs::File::create(&path)?;
        snapshot_images(&images, Lsn(0), &mut rows)?;
        drop(rows);
        let ((loaded, _), _) = load_images(Some(std::fs::File::open(&path)?))?;
        let loaded = &loaded[&stream];
        assert_eq!(loaded.last_masking, Lsn(4));
        assert_eq!(loaded.payload(3)?, Some(Body::masking(&b"d"[..])));
        Ok(())
    }

    #[test]
    fn snapshot_frame_rejects_a_corrupted_checksum() -> io::Result<()> {
        let body = b"\0checkpoint body\0";
        let mut frame = Vec::new();
        write_frame(&mut frame, body)?;
        let mut left = frame.len() as u64;
        assert_eq!(read_frame(&mut frame.as_slice(), &mut left)?.as_ref(), body);
        assert_eq!(left, 0);

        frame[EXTENT - 1] ^= 1;
        let mut left = frame.len() as u64;
        let error = read_frame(&mut frame.as_slice(), &mut left).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        Ok(())
    }

    fn read_request(
        stream: StreamId,
        reader: &mut impl Read,
        left: &mut u64,
    ) -> io::Result<KRequest<crate::stream::Body>> {
        parse_request(stream, read_frame(reader, left)?)
    }

    fn parse_request(stream: StreamId, frame: Bytes) -> io::Result<KRequest<crate::stream::Body>> {
        match codec::decode_wal_request(stream, frame)? {
            (kernel, None) => Ok(kernel),
            _ => Err(invalid("LKKEEP06 invalid snapshot metadata request")),
        }
    }

    fn read_ballot(
        stream: StreamId,
        reader: &mut impl Read,
        left: &mut u64,
    ) -> io::Result<Option<Ballot>> {
        let frame = read_frame(reader, left)?;
        if frame.as_ref() == [0] {
            return Ok(None);
        }
        match parse_request(stream, frame)? {
            KRequest::Promise { b } => Ok(Some(b)),
            _ => Err(invalid("LKKEEP06 invalid snapshot ballot")),
        }
    }
}
