use std::{
    collections::{BTreeMap, HashSet},
    fs::{File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

use super::{MAX_TIMED_PAYLOAD, ORIGIN_BYTES, SAMPLE_BYTES, Staging, TimedOrigin, TimedSample};
use crate::stream::keeper::{durability::sync_file, wal::atomic_file};
use crate::stream::{codec::invalid, wire::StreamId};
use journal_contract::Epoch;

const LEGACY_MAGIC: &[u8; 8] = b"LKTMBAT1";
const MAGIC: &[u8; 8] = b"LKTMBAT2";
const HEADER_BYTES: u64 = 12;
const SAMPLE_RECORD_BYTES: usize = 16 + SAMPLE_BYTES;
const PAYLOAD_HEADER_BYTES: u64 = ORIGIN_BYTES as u64 + 4;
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

    fn charge(&self, packed_ballot: bool) -> u64 {
        payload_header_bytes(packed_ballot) + u64::from(self.length) + SAMPLE_RECORD_BYTES as u64
    }
}

pub(super) struct Pack {
    slots: BTreeMap<StreamId, Slot>,
    packed_ballot: bool,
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
        let packed_ballot = magic == MAGIC;
        if (magic != LEGACY_MAGIC && !packed_ballot) || count == 0
            || u64::from(count) > file_length / payload_header_bytes(packed_ballot)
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
            let ballot = if packed_ballot {
                let mut raw = [0; 8];
                reader.read_exact(&mut raw)?;
                Epoch(u64::from_be_bytes(raw))
            } else {
                origin.original.epoch
            };
            if ballot < origin.original.epoch { return Err(invalid("invalid timed stage ballot")); }
            let mut length = [0; 4];
            reader.read_exact(&mut length)?;
            let length = u32::from_be_bytes(length);
            let offset = end + payload_header_bytes(packed_ballot);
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
        Ok(Self::new(slots, packed_ballot))
    }

    pub fn stage(path: &Path, requests: &[Staging]) -> io::Result<Self> {
        let mut slots = BTreeMap::new();
        let mut offset = HEADER_BYTES;
        let packed_ballot = requests.iter().any(|request| request.ballot != request.origin.original.epoch);
        atomic_file(path, |file| {
            header(file, requests.len(), packed_ballot)?;
            for request in requests {
                let origin = request.origin;
                let length = request.payload.len() as u32;
                payload_header(file, origin, packed_ballot.then_some(request.ballot), length)?;
                file.write_all(&request.payload)?;
                offset += payload_header_bytes(packed_ballot);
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
        Ok(Self::new(slots, packed_ballot))
    }

    fn new(slots: BTreeMap<StreamId, Slot>, packed_ballot: bool) -> Self {
        Self {
            packed_ballot,
            retained: slots.values().map(|slot| slot.charge(packed_ballot)).sum(),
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
        let bytes = slot.charge(self.packed_ballot);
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
            header(file, self.slots.len(), self.packed_ballot)?;
            for slot in self.slots.values_mut() {
                source.seek(SeekFrom::Start(slot.offset))?;
                payload_header(file, slot.origin, self.packed_ballot.then_some(slot.ballot), slot.length)?;
                let length = u64::from(slot.length);
                if io::copy(&mut (&mut source).take(length), file)? != length {
                    return Err(invalid("truncated staged payload"));
                }
                offset += payload_header_bytes(self.packed_ballot);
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

fn payload_header_bytes(packed_ballot: bool) -> u64 {
    PAYLOAD_HEADER_BYTES + u64::from(packed_ballot) * 8
}

fn header(file: &mut impl Write, len: usize, packed_ballot: bool) -> io::Result<()> {
    let count = u32::try_from(len).map_err(|_| invalid("too many timed stages"))?;
    file.write_all(if packed_ballot { MAGIC } else { LEGACY_MAGIC })?;
    file.write_all(&count.to_be_bytes())
}

fn payload_header(file: &mut impl Write, origin: TimedOrigin, ballot: Option<Epoch>, length: u32) -> io::Result<()> {
    file.write_all(&origin.encode())?;
    if let Some(ballot) = ballot { file.write_all(&ballot.0.to_be_bytes())?; }
    file.write_all(&length.to_be_bytes())
}
