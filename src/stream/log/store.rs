//! A keeper's durable segments: [`Segments`] behind a write-ahead file.
//! Every [`Event`] a step produces is appended and synced before the reply
//! leaves (SPEC r4 §2.2: an acknowledged append is durable at that keeper).
//! On open the file is replayed; a torn last frame (a crash mid-write) is
//! cut off, any other damage refuses to open.
//!
//! File: the magic [`MAGIC`], then frames `u32 length ‖ u32 crc32(body) ‖
//! body`, body = `wire::encode_event`. A file with another magic (phase 1
//! had none) refuses to open: there is no migration.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

use journal_contract::next::log::KeeperId;
use parking_lot::Mutex;

#[cfg(test)]
use super::keeper::DEFAULT_EXPIRY_MS;
use super::keeper::{Caller, SegReply, SegRequest, Segments};
use crate::stream::durability;
use super::wire;

/// Largest frame body accepted on replay.
const MAX_FRAME: u32 = 256 << 20;

/// The segment WAL's format: events with writer batch seals (phase 2
/// step 0).
pub const MAGIC: &[u8; 8] = b"LKSEGW02";

struct State {
    segments: Segments,
    file: File,
}

/// One keeper's segments, durable in `<dir>/segments.wal`.
pub struct SegmentStore {
    state: Mutex<State>,
    epoch: Instant,
}

impl SegmentStore {
    /// Opens (or creates) the store and replays it.
    pub fn open(
        dir: &Path,
        keeper: KeeperId,
        zone: &str,
        quiet_ms: u64,
        capacity: usize,
        expiry_ms: u64,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("segments.wal");
        let created = !path.exists();
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut segments = Segments::new(keeper, zone, quiet_ms, capacity)
            .with_expiry(expiry_ms)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        if bytes.is_empty() {
            file.write_all(MAGIC)?;
            durability::sync_file(&file)?;
            if created {
                durability::sync_directory(dir)?;
            }
            bytes.extend_from_slice(MAGIC);
        }
        if bytes.len() < MAGIC.len() || &bytes[..MAGIC.len()] != MAGIC {
            return Err(corrupt("format magic"));
        }
        let mut at = MAGIC.len();
        while at < bytes.len() {
            let Some(header) = bytes.get(at..at + 8) else {
                break; // torn header
            };
            let len = u32::from_be_bytes(header[..4].try_into().expect("4 bytes"));
            let crc = u32::from_be_bytes(header[4..].try_into().expect("4 bytes"));
            if len > MAX_FRAME {
                return Err(corrupt("frame length"));
            }
            let Some(body) = bytes.get(at + 8..at + 8 + len as usize) else {
                break; // torn body
            };
            if crc32fast::hash(body) != crc {
                if at + 8 + len as usize == bytes.len() {
                    break; // a torn last frame
                }
                return Err(corrupt("frame checksum"));
            }
            let event = wire::decode_event(body).ok_or_else(|| corrupt("event"))?;
            segments.replay(event, 0);
            at += 8 + len as usize;
        }
        if at < bytes.len() {
            file.set_len(at as u64)?;
            durability::sync_file(&file)?;
        }
        file.seek(SeekFrom::End(0))?;
        Ok(Self {
            state: Mutex::new(State { segments, file }),
            epoch: Instant::now(),
        })
    }

    /// Decides one request, persists its events, then answers. A failed
    /// write answers nothing (the caller sees an error and may retry).
    pub fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let now_ms = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut state = self.state.lock();
        let (reply, events) = state
            .segments
            .step_witnessed(caller, now_ms, wall_us(), request);
        if !events.is_empty() {
            let mut out = Vec::new();
            for event in &events {
                let body = wire::encode_event(event);
                let len = u32::try_from(body.len()).map_err(|_| corrupt("event size"))?;
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
                out.extend_from_slice(&body);
            }
            state.file.write_all(&out)?;
            durability::sync_data(&state.file)?;
        }
        Ok(reply)
    }

    /// Live segments held.
    pub fn live(&self) -> usize {
        self.state.lock().segments.live()
    }
}

/// The wall clock in µs since the Unix epoch: the append witness only.
pub(crate) fn wall_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

fn corrupt(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("segments.wal: bad {what}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::log::keeper::TestWriter;
    use bytes::Bytes;
    use journal_contract::next::log::{
        CellId, DbId, DbRef, LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor, Record,
        SegmentGenesis,
    };

    fn genesis() -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(1),
            },
            writer: [7; 32],
            writer_node: NodeId(1),
            segment_key: TestWriter::key(7),
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: (1..=3)
                .map(|k| Member {
                    keeper: KeeperId(k),
                    zone: format!("z{k}"),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce: 1,
        }
    }

    #[test]
    fn acknowledged_appends_survive_a_restart_and_a_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let caller = Caller {
            key: [7; 32],
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
        };
        let g = genesis();
        let segment = g.id();
        {
            let store =
                SegmentStore::open(dir.path(), KeeperId(1), "z1", 1000, 16, DEFAULT_EXPIRY_MS)
                    .unwrap();
            assert_eq!(
                store
                    .step(&caller, SegRequest::Genesis { genesis: g.clone() })
                    .unwrap(),
                SegReply::Created
            );
            let reply = store
                .step(
                    &caller,
                    TestWriter::new(7, &g)
                        .append(vec![Record::plain(Bytes::from_static(b"a"))], Lsn(0)),
                )
                .unwrap();
            assert!(matches!(
                reply,
                SegReply::Accepted { accepted: Lsn(1), witnessed_us } if witnessed_us > 0
            ));
        }
        // A crash mid-frame.
        let path = dir.path().join("segments.wal");
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0, 0, 0, 9, 1, 2]).unwrap();
        drop(file);
        let store =
            SegmentStore::open(dir.path(), KeeperId(1), "z1", 1000, 16, DEFAULT_EXPIRY_MS).unwrap();
        match store.step(&caller, SegRequest::Query { segment }).unwrap() {
            SegReply::State(state) => assert_eq!(state.accepted, Lsn(1)),
            other => panic!("{other:?}"),
        }
        assert_eq!(store.live(), 1);
    }
}
