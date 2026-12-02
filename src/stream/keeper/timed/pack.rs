use std::{
    collections::{BTreeMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

use super::Staging;
use crate::stream::timed::{MAX_TIMED_PAYLOAD, ORIGIN_BYTES, SAMPLE_BYTES, TimedOrigin, TimedSample};
use crate::stream::keeper::{durability::sync_file, wal::atomic_file};
use crate::stream::{codec::invalid, wire::StreamId};
use journal_contract::Epoch;

const MAGIC: &[u8; 8] = b"LKTMBAT2";
const HEADER_BYTES: u64 = 12;
const SAMPLE_RECORD_BYTES: usize = 16 + SAMPLE_BYTES;
const PAYLOAD_HEADER_BYTES: u64 = ORIGIN_BYTES as u64 + 8 + 4;
pub(super) const STAGE_OVERHEAD: usize = PAYLOAD_HEADER_BYTES as usize + SAMPLE_RECORD_BYTES;

pub(super) struct Slot {
    origin: TimedOrigin,
    pub ballot: Epoch,
    offset: u64,
    length: u32,
    pub sample: Option<TimedSample>,
}

impl Slot {
    pub fn origin(&self) -> TimedOrigin {
        self.origin
    }

    fn charge(&self) -> u64 {
        STAGE_OVERHEAD as u64 + u64::from(self.length)
    }
}

pub(super) struct Pack {
    slots: BTreeMap<StreamId, Slot>,
    retained: u64,
    stale: u64,
    pub retired: Vec<StreamId>,
}

impl Pack {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let file_length = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        let mut header = [0; HEADER_BYTES as usize];
        reader.read_exact(&mut header)?;
        let (magic, count) = header.split_at(MAGIC.len());
        let count = u32::from_be_bytes(count.try_into().unwrap());
        if magic != MAGIC || count == 0
            || u64::from(count) > file_length / PAYLOAD_HEADER_BYTES
        {
            return Err(invalid("invalid timed stage pack header"));
        }
        let mut slots = BTreeMap::new();
        let mut end = HEADER_BYTES;
        for _ in 0..count {
            let mut raw = [0; ORIGIN_BYTES];
            reader.read_exact(&mut raw)?;
            let origin =
                TimedOrigin::decode(&raw).ok_or_else(|| invalid("invalid timed stage origin"))?;
            let mut ballot = [0; 8];
            reader.read_exact(&mut ballot)?;
            let ballot = Epoch(u64::from_be_bytes(ballot));
            if ballot < origin.original.epoch {
                return Err(invalid("invalid timed stage ballot"));
            }
            let mut length = [0; 4];
            reader.read_exact(&mut length)?;
            let length = u32::from_be_bytes(length);
            let offset = end + PAYLOAD_HEADER_BYTES;
            end = offset + u64::from(length);
            if length as usize > MAX_TIMED_PAYLOAD || end > file_length {
                return Err(invalid("invalid timed stage payload length"));
            }
            let mut payload = vec![0; length as usize];
            reader.read_exact(&mut payload)?;
            if !origin.original.matches(&payload)
                || slots
                    .insert(
                        origin.original.stream,
                        Slot {
                            origin,
                            ballot,
                            offset,
                            length,
                            sample: None,
                        },
                    )
                    .is_some()
            {
                return Err(invalid("invalid timed stage payload or duplicate stream"));
            }
        }
        // A crash during sample publication can leave a partial final witness.
        // Its payload reservation still survives and cannot be sampled again.
        let sample_count = (file_length - end) / SAMPLE_RECORD_BYTES as u64;
        if sample_count > u64::from(count) {
            return Err(invalid("too many timed stage witnesses"));
        }
        for _ in 0..sample_count {
            let mut raw = [0; SAMPLE_RECORD_BYTES];
            reader.read_exact(&mut raw)?;
            let id = StreamId(u128::from_be_bytes(raw[..16].try_into().unwrap()));
            let Some(slot) = slots.get_mut(&id).filter(|slot| slot.sample.is_none()) else {
                return Err(invalid("unbound timed stage witness"));
            };
            slot.sample = TimedSample::decode(&raw[16..]);
        }
        Ok(Self::new(slots))
    }

    pub fn stage(path: &Path, requests: &[Staging]) -> io::Result<Self> {
        let mut slots = BTreeMap::new();
        let mut offset = HEADER_BYTES;
        atomic_file(path, |file| {
            header(file, requests.len())?;
            for request in requests {
                let origin = request.origin;
                let length = request.payload.len() as u32;
                payload_header(file, origin, request.ballot, length)?;
                file.write_all(&request.payload)?;
                offset += PAYLOAD_HEADER_BYTES;
                if slots
                    .insert(
                        origin.original.stream,
                        Slot {
                            origin,
                            ballot: request.ballot,
                            offset,
                            length,
                            sample: None,
                        },
                    )
                    .is_some()
                {
                    return Err(invalid("duplicate timed stage in pack"));
                }
                offset += u64::from(length);
            }
            Ok(())
        })?;
        Ok(Self::new(slots))
    }

    fn new(slots: BTreeMap<StreamId, Slot>) -> Self {
        Self {
            retained: slots.values().map(Slot::charge).sum(),
            slots,
            stale: 0,
            retired: Vec::new(),
        }
    }

    pub fn publish(&self, path: &Path) -> io::Result<()> {
        if self.slots.values().all(|slot| slot.sample.is_none()) {
            return Ok(());
        }
        let mut file = BufWriter::new(OpenOptions::new().append(true).open(path)?);
        self.write_samples(&mut file)?;
        file.flush()?;
        sync_file(file.get_ref())
    }

    pub fn remove(&mut self, stream: StreamId) {
        let slot = self.slots.remove(&stream).expect("indexed timed stage");
        let bytes = slot.charge();
        self.retained -= bytes;
        self.stale += bytes;
        self.retired.push(stream);
    }

    pub fn should_compact(&self) -> bool {
        self.stale >= self.retained
    }

    pub fn compact(&mut self, path: &Path) -> io::Result<()> {
        let mut source = BufReader::new(File::open(path)?);
        let mut offset = HEADER_BYTES;
        atomic_file(path, |file| {
            header(file, self.slots.len())?;
            for slot in self.slots.values_mut() {
                source.seek(SeekFrom::Start(slot.offset))?;
                payload_header(file, slot.origin, slot.ballot, slot.length)?;
                let length = u64::from(slot.length);
                if io::copy(&mut (&mut source).take(length), file)? != length {
                    return Err(invalid("truncated staged payload"));
                }
                offset += PAYLOAD_HEADER_BYTES;
                slot.offset = offset;
                offset += length;
            }
            self.write_samples(file)
        })?;
        self.stale = 0;
        Ok(())
    }

    fn write_samples(&self, file: &mut impl Write) -> io::Result<()> {
        for (stream, slot) in &self.slots {
            if let Some(sample) = slot.sample {
                file.write_all(&stream.0.to_be_bytes())?;
                file.write_all(&sample.encode())?;
            }
        }
        Ok(())
    }

    pub fn slot(&self, stream: StreamId) -> &Slot {
        &self.slots[&stream]
    }

    pub fn attach(&mut self, stream: StreamId, sample: Option<TimedSample>) {
        self.slots
            .get_mut(&stream)
            .expect("staged transaction")
            .sample = sample;
    }

    pub fn streams(&self) -> HashSet<StreamId> {
        self.slots.keys().copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

fn header(file: &mut impl Write, len: usize) -> io::Result<()> {
    let count = u32::try_from(len).map_err(|_| invalid("too many timed stages"))?;
    file.write_all(MAGIC)?;
    file.write_all(&count.to_be_bytes())
}

fn payload_header(
    file: &mut impl Write, origin: TimedOrigin, ballot: Epoch, length: u32,
) -> io::Result<()> {
    file.write_all(&origin.encode())?;
    file.write_all(&ballot.0.to_be_bytes())?;
    file.write_all(&length.to_be_bytes())
}
