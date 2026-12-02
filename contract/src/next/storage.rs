use crate::{
    Epoch, Lsn, MAX_APPEND_RECORDS, StreamId,
    spec::{self, Delta, Holder, Limits, Stream},
};
use bytes::{Buf, BufMut, Bytes};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

const MAGIC: &[u8; 8] = b"JKREFN01";
const HEADER_SIZE: usize = 32;
const FRAME_HEADER_SIZE: usize = 48;
const GENERATION_TAG: u8 = 0;
const DELTA_HEADER_SIZE: u64 = 17;
const APPEND_OVERHEAD: u64 = DELTA_HEADER_SIZE + 12 + MAX_APPEND_RECORDS as u64 * 16;

pub(super) struct Storage(File);

impl Storage {
    pub(super) fn open(
        path: &Path,
        limits: Limits,
    ) -> io::Result<(Self, HashMap<StreamId, Stream>, u64)> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.try_lock()?;

        let mut expected = [0; HEADER_SIZE];
        expected[..8].copy_from_slice(MAGIC);
        expected[8..16].copy_from_slice(&(limits.max_record_bytes as u64).to_le_bytes());
        expected[16..24].copy_from_slice(&(limits.max_append_bytes as u64).to_le_bytes());
        expected[24..32].copy_from_slice(&limits.quota_bytes.to_le_bytes());
        let end = file.metadata()?.len();
        let size = end.min(HEADER_SIZE as u64) as usize;
        let mut header = [0; HEADER_SIZE];
        file.read_exact(&mut header[..size])?;
        if expected[..size] != header[..size] {
            return Err(invalid("reference file format or limits do not match"));
        }
        if size < HEADER_SIZE {
            file.write_all(&expected[size..])?;
        }

        let mut position = HEADER_SIZE as u64;
        let mut generation = 0u64;
        let mut streams = HashMap::<_, Stream>::new();
        let max_frame = (limits.max_record_bytes.max(limits.max_append_bytes) as u64)
            .saturating_add(APPEND_OVERHEAD);
        while end.saturating_sub(position) >= FRAME_HEADER_SIZE as u64 {
            let mut header = [0; FRAME_HEADER_SIZE];
            file.read_exact(&mut header)?;
            let len = u64::from_le_bytes(header[..8].try_into().unwrap());
            let complement = u64::from_le_bytes(header[8..16].try_into().unwrap());
            if complement != !len || len < 9 || len > max_frame {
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
                    if !valid_delta(state, &delta, generation, limits) || !spec::apply(state, delta)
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
            Delta::Created => 1,
            Delta::Sealed(..) => 2,
            Delta::Appended(..) => 3,
            Delta::Floor(_) => 4,
            Delta::Ended(_) => 5,
        });
        body.put_u128_le(stream.0);
        match delta {
            Delta::Created => {}
            Delta::Sealed(epoch, Holder::Session(proposal)) => {
                body.put_u64_le(epoch.0);
                body.put_u128_le(*proposal);
            }
            Delta::Sealed(_, Holder::Custody(_)) => {
                return Err(invalid("reference journals have no custody sessions"));
            }
            Delta::Appended(at, records) => {
                body.put_u64_le(at.0);
                body.put_u32_le(records.len() as u32);
                for (epoch, bytes) in records {
                    body.put_u64_le(epoch.0);
                    body.put_u64_le(bytes.len() as u64);
                    body.put_slice(bytes);
                }
            }
            Delta::Floor(floor) | Delta::Ended(floor) => body.put_u64_le(floor.0),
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

fn decode(mut body: Bytes) -> Option<(StreamId, Delta)> {
    let tag = body.try_get_u8().ok()?;
    let stream = StreamId(body.try_get_u128_le().ok()?);
    let delta = match tag {
        1 => Delta::Created,
        2 => Delta::Sealed(
            Epoch(body.try_get_u64_le().ok()?),
            Holder::Session(body.try_get_u128_le().ok()?),
        ),
        3 => {
            let at = Lsn(body.try_get_u64_le().ok()?);
            let count = body.try_get_u32_le().ok()? as usize;
            if !(1..=MAX_APPEND_RECORDS).contains(&count) {
                return None;
            }
            let mut records = Vec::with_capacity(count);
            for _ in 0..count {
                let epoch = Epoch(body.try_get_u64_le().ok()?);
                let len = usize::try_from(body.try_get_u64_le().ok()?).ok()?;
                if len > body.len() {
                    return None;
                }
                records.push((epoch, body.split_to(len)));
            }
            Delta::Appended(at, records)
        }
        4 => Delta::Floor(Lsn(body.try_get_u64_le().ok()?)),
        5 => Delta::Ended(Lsn(body.try_get_u64_le().ok()?)),
        _ => return None,
    };
    body.is_empty().then_some((stream, delta))
}

fn valid_delta(state: &Stream, delta: &Delta, generation: u64, limits: Limits) -> bool {
    if generation == 0 {
        return false;
    }
    let seal = state.live().and_then(|live| live.sealed());
    match delta {
        Delta::Sealed(_, Holder::Session(proposal)) => proposal >> 64 == u128::from(generation),
        Delta::Appended(at, records) => {
            let Some((epoch, Holder::Session(proposal))) = seal else {
                return false;
            };
            if proposal >> 64 != u128::from(generation) || records.iter().any(|(e, _)| *e != epoch)
            {
                return false;
            }
            let mutation = spec::Mut::Append(
                epoch,
                *at,
                records.iter().map(|(_, bytes)| bytes.clone()).collect(),
            );
            let session = spec::Session {
                proposal,
                may_write: true,
            };
            spec::decide(&limits, state, &session, &mutation)
                .success
                .is_some_and(|(_, admitted)| admitted.as_ref() == Some(delta))
        }
        Delta::Floor(_) | Delta::Ended(_) => {
            matches!(seal, Some((_, Holder::Session(p))) if p >> 64 == u128::from(generation))
        }
        Delta::Created => true,
        Delta::Sealed(_, Holder::Custody(_)) => false,
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
