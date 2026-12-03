use super::{CellId, Genesis, JournalId, NodeId, PoolId, Record, Scope};
use crate::{
    Epoch, Lsn, MAX_APPEND_RECORDS, StreamId,
    spec::{self, Delta, Holder, Segment, Stream},
};
use bytes::{Buf, BufMut, Bytes};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

/// Version 3: claims carry their kind, node key and node id; releases and
/// `End`'s deletion grant are persisted. Limits live in each log's genesis
/// and `extend` persists the new segment.
const MAGIC: &[u8; 8] = b"JKREFN04";
const HEADER_SIZE: usize = 32;
const FRAME_HEADER_SIZE: usize = 48;
const GENERATION_TAG: u8 = 0;
const DELTA_HEADER_SIZE: u64 = 17;
const APPEND_OVERHEAD: u64 = DELTA_HEADER_SIZE + 12 + MAX_APPEND_RECORDS as u64 * 16;
/// Genesis limits are `u32`, so no committed frame is larger than this.
const MAX_FRAME: u64 = u32::MAX as u64 + APPEND_OVERHEAD;

pub(super) struct Storage(File);

impl Storage {
    pub(super) fn open(path: &Path) -> io::Result<(Self, HashMap<StreamId, Stream>, u64)> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.try_lock()?;

        let mut expected = [0; HEADER_SIZE];
        expected[..8].copy_from_slice(MAGIC);
        let end = file.metadata()?.len();
        let size = end.min(HEADER_SIZE as u64) as usize;
        let mut header = [0; HEADER_SIZE];
        file.read_exact(&mut header[..size])?;
        if expected[..size] != header[..size] {
            return Err(invalid("reference file format does not match"));
        }
        if size < HEADER_SIZE {
            file.write_all(&expected[size..])?;
        }

        let mut position = HEADER_SIZE as u64;
        let mut generation = 0u64;
        let mut streams = HashMap::<_, Stream>::new();
        while end.saturating_sub(position) >= FRAME_HEADER_SIZE as u64 {
            let mut header = [0; FRAME_HEADER_SIZE];
            file.read_exact(&mut header)?;
            let len = u64::from_le_bytes(header[..8].try_into().unwrap());
            let complement = u64::from_le_bytes(header[8..16].try_into().unwrap());
            if complement != !len || !(9..=MAX_FRAME).contains(&len) {
                return Err(invalid("invalid reference frame header"));
            }
            if len > end - position - FRAME_HEADER_SIZE as u64 {
                break;
            }
            let size = usize::try_from(len).map_err(|_| invalid("reference frame too large"))?;
            let mut body = Vec::new();
            body.try_reserve_exact(size)
                .map_err(|_| invalid("reference frame too large"))?;
            body.resize(size, 0);
            file.read_exact(&mut body)?;
            if Sha256::digest(&body)[..] != header[16..] {
                return Err(invalid("reference frame checksum mismatch"));
            }

            match body.as_slice() {
                [GENERATION_TAG, bytes @ ..] => {
                    let bytes = bytes
                        .try_into()
                        .map_err(|_| invalid("invalid generation"))?;
                    let next = u64::from_le_bytes(bytes);
                    if generation.checked_add(1) != Some(next) {
                        return Err(invalid("reference open generation is not consecutive"));
                    }
                    generation = next;
                }
                _ => {
                    let (stream, delta) =
                        decode(Bytes::from(body)).ok_or_else(|| invalid("invalid delta"))?;
                    let state = streams.entry(stream).or_default();
                    if !valid_delta(state, &delta, generation) || !spec::apply(state, delta)
                    {
                        return Err(invalid("invalid reference history"));
                    }
                }
            }
            position += FRAME_HEADER_SIZE as u64 + len;
        }
        if position < end {
            file.set_len(position)?;
        }
        file.seek(SeekFrom::Start(position))?;

        // Reserve a fresh proposal namespace even if none of this open's handles seal.
        generation = generation
            .checked_add(1)
            .ok_or_else(|| invalid("reference generation exhausted"))?;
        let mut frame = [GENERATION_TAG; 9];
        frame[1..].copy_from_slice(&generation.to_le_bytes());
        let mut storage = Self(file);
        storage.write_frame(&frame)?;
        let canonical = path.canonicalize()?;
        File::open(
            canonical
                .parent()
                .ok_or_else(|| invalid("reference file has no parent"))?,
        )?
        .sync_all()?;
        Ok((storage, streams, generation))
    }

    pub(super) fn persist(&mut self, stream: StreamId, delta: &Delta) -> io::Result<()> {
        let mut body = Vec::new();
        body.put_u8(match delta {
            Delta::Created(_) => 1,
            Delta::Claimed(..) => 2,
            Delta::Appended(..) => 3,
            Delta::Floor(_) => 4,
            Delta::Ended(..) => 5,
            Delta::Extended(_) => 6,
            Delta::Released(..) => 7,
        });
        body.put_u128_le(stream.0);
        match delta {
            Delta::Created(genesis) => {
                let bytes = genesis.bytes();
                body.put_u32_le(bytes.len() as u32);
                body.put_slice(&bytes);
            }
            Delta::Claimed(epoch, holder, key, node) => {
                body.put_u64_le(epoch.0);
                body.put_u8(match holder {
                    Holder::Session(_) => 0,
                    Holder::Custody(_) => 1,
                });
                body.put_u128_le(holder.proposal());
                body.put_slice(key);
                body.put_u128_le(node.0);
            }
            Delta::Released(epoch, to) => {
                body.put_u64_le(epoch.0);
                match to {
                    None => body.put_u8(0),
                    Some(node) => {
                        body.put_u8(1);
                        body.put_u128_le(node.0);
                    }
                }
            }
            Delta::Ended(size, dispose) => {
                body.put_u64_le(size.0);
                body.put_u8(u8::from(*dispose));
            }
            Delta::Appended(at, records) => {
                body.put_u64_le(at.0);
                body.put_u32_le(records.len() as u32);
                for (epoch, record) in records {
                    body.put_u64_le(epoch.0);
                    body.put_u8(u8::from(record.masking));
                    body.put_u64_le(record.bytes.len() as u64);
                    body.put_slice(&record.bytes);
                }
            }
            Delta::Floor(floor) => body.put_u64_le(floor.0),
            Delta::Extended(segment) => {
                body.put_u64_le(segment.base.0);
                body.put_u128_le(segment.journal.0);
                put_scope(&mut body, &segment.writer_scope);
                put_scope(&mut body, &segment.reader_scope);
                body.put_u64_le(segment.epoch_floor);
                match &segment.prev_writer_scope {
                    None => body.put_u8(0),
                    Some(scope) => {
                        body.put_u8(1);
                        put_scope(&mut body, scope);
                    }
                }
            }
        }
        self.write_frame(&body)
    }

    fn write_frame(&mut self, body: &[u8]) -> io::Result<()> {
        let len = body.len() as u64;
        let mut header = [0; FRAME_HEADER_SIZE];
        header[..8].copy_from_slice(&len.to_le_bytes());
        header[8..16].copy_from_slice(&(!len).to_le_bytes());
        header[16..].copy_from_slice(&Sha256::digest(body));
        self.0.write_all(&header)?;
        self.0.write_all(body)?;
        self.0.sync_all()
    }
}

fn put_name(body: &mut Vec<u8>, name: &str) {
    body.put_u16_le(name.len() as u16);
    body.put_slice(name.as_bytes());
}

fn put_scope(body: &mut Vec<u8>, scope: &Scope) {
    put_name(body, scope.cell.as_str());
    put_name(body, scope.pool.as_str());
}

fn take_name(body: &mut Bytes) -> Option<String> {
    let len = usize::from(body.try_get_u16_le().ok()?);
    if len > body.len() {
        return None;
    }
    String::from_utf8(body.split_to(len).to_vec()).ok()
}

fn take_scope(body: &mut Bytes) -> Option<Scope> {
    Some(Scope {
        cell: CellId::new(take_name(body)?)?,
        pool: PoolId::new(take_name(body)?)?,
    })
}

fn decode(mut body: Bytes) -> Option<(StreamId, Delta)> {
    let tag = body.try_get_u8().ok()?;
    let stream = StreamId(body.try_get_u128_le().ok()?);
    let delta = match tag {
        1 => {
            let len = usize::try_from(body.try_get_u32_le().ok()?).ok()?;
            if len > body.len() {
                return None;
            }
            let genesis = Genesis::decode(&body.split_to(len))?;
            if genesis.stream_id() != stream {
                return None;
            }
            Delta::Created(genesis)
        }
        2 => {
            let epoch = Epoch(body.try_get_u64_le().ok()?);
            let kind = body.try_get_u8().ok()?;
            let proposal = body.try_get_u128_le().ok()?;
            let holder = match kind {
                0 => Holder::Session(proposal),
                1 => Holder::Custody(proposal),
                _ => return None,
            };
            if body.len() < 32 {
                return None;
            }
            let key = body.split_to(32)[..].try_into().ok()?;
            let node = NodeId(body.try_get_u128_le().ok()?);
            Delta::Claimed(epoch, holder, key, node)
        }
        3 => {
            let at = Lsn(body.try_get_u64_le().ok()?);
            let count = body.try_get_u32_le().ok()? as usize;
            if !(1..=MAX_APPEND_RECORDS).contains(&count) {
                return None;
            }
            let mut records = Vec::with_capacity(count);
            for _ in 0..count {
                let epoch = Epoch(body.try_get_u64_le().ok()?);
                let masking = match body.try_get_u8().ok()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let len = usize::try_from(body.try_get_u64_le().ok()?).ok()?;
                if len > body.len() {
                    return None;
                }
                let bytes = body.split_to(len);
                records.push((epoch, Record { bytes, masking }));
            }
            Delta::Appended(at, records)
        }
        4 => Delta::Floor(Lsn(body.try_get_u64_le().ok()?)),
        5 => {
            let size = Lsn(body.try_get_u64_le().ok()?);
            let dispose = match body.try_get_u8().ok()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            Delta::Ended(size, dispose)
        }
        7 => {
            let epoch = Epoch(body.try_get_u64_le().ok()?);
            let to = match body.try_get_u8().ok()? {
                0 => None,
                1 => Some(NodeId(body.try_get_u128_le().ok()?)),
                _ => return None,
            };
            Delta::Released(epoch, to)
        }
        6 => {
            let base = Lsn(body.try_get_u64_le().ok()?);
            let journal = JournalId(body.try_get_u128_le().ok()?);
            let writer_scope = take_scope(&mut body)?;
            let reader_scope = take_scope(&mut body)?;
            let epoch_floor = body.try_get_u64_le().ok()?;
            let prev_writer_scope = match body.try_get_u8().ok()? {
                0 => None,
                1 => Some(take_scope(&mut body)?),
                _ => return None,
            };
            Delta::Extended(Segment {
                base,
                journal,
                writer_scope,
                reader_scope,
                epoch_floor,
                prev_writer_scope,
            })
        }
        _ => return None,
    };
    body.is_empty().then_some((stream, delta))
}

fn valid_delta(state: &Stream, delta: &Delta, generation: u64) -> bool {
    if generation == 0 {
        return false;
    }
    let ours = |holder: Holder| holder.proposal() >> 64 == u128::from(generation);
    let seal = state.live().and_then(|live| live.sealed());
    match delta {
        Delta::Claimed(_, holder, ..) => ours(*holder),
        Delta::Appended(at, records) => {
            let Some((epoch, holder @ Holder::Session(proposal))) = seal else {
                return false;
            };
            if !ours(holder) || records.iter().any(|(e, _)| *e != epoch) {
                return false;
            }
            let mutation = spec::Mut::Append(
                epoch,
                *at,
                records.iter().map(|(_, bytes)| bytes.clone()).collect(),
            );
            let Some(live) = state.live() else {
                return false;
            };
            let session = spec::Session {
                proposal,
                key: live.writer().unwrap_or_default(),
                node: live.holder_node().unwrap_or(NodeId(0)),
                scope: live.tail().writer_scope.clone(),
                steward: false,
            };
            spec::decide(state, &session, &mutation)
                .success
                .is_some_and(|(_, admitted)| admitted.as_ref() == Some(delta))
        }
        Delta::Floor(_) | Delta::Ended(..) => {
            matches!(seal, Some((_, holder @ Holder::Session(_))) if ours(holder))
        }
        Delta::Released(..) | Delta::Extended(_) => {
            matches!(seal, Some((_, holder)) if ours(holder))
        }
        Delta::Created(_) => true,
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
