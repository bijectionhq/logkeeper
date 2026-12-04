//! A keeper's durable segments: [`Segments`] behind a write-ahead file
//! (`IDEAL.md` §0.1). Keepers store ciphertext records only and hold no keys.
//! Every [`Event`] a step produces is appended and synced before the reply
//! leaves. On open the file is replayed; a torn last frame (a crash mid-write)
//! is truncated, any other damage refuses to open.
//!
//! File: the magic [`MAGIC`] (`LKSEGW16`), then frames
//! `u32 length ‖ u32 crc32(body) ‖ body`, body = `wire::encode_event`. A file
//! with any older magic (`LKSEGW15` or earlier) refuses to open (hard cutover).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use logkeeper_contract::next::log::{CellId, KeeperId};
use parking_lot::Mutex;

use super::identity::{IdentitySigner, IdentityVerifier};
use super::keeper::{Caller, SegReply, SegRequest, Segments};
use super::wire;
use crate::stream::durability;

/// Largest frame body accepted on replay.
const MAX_FRAME: u32 = 256 << 20;

/// The segment WAL format magic, bumped with every `wire::VERSION` (its
/// events start with that byte; `LKSEGW16` goes with `0xF0`). Older magics
/// are refused.
pub const MAGIC: &[u8; 8] = b"LKSEGW16";

/// A wall clock in µs since the Unix epoch.
pub type WallClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What a keeper's store is configured with.
#[derive(Clone)]
pub struct StoreSettings {
    pub keeper: KeeperId,
    pub zone: String,
    pub quiet_ms: u64,
    pub capacity: usize,
    pub expiry_ms: u64,
    /// The keeper's CA-bound identity: signs `Fenced` replies (`SignKind::Fenced`).
    pub identity: Option<Arc<dyn IdentitySigner>>,
    /// Checks genesis predecessors (fence certificates and checkpoints) against
    /// the cell CA.
    pub verifier: Option<Arc<dyn IdentityVerifier>>,
    /// The cell the keeper's certificate names: the only cell it answers
    /// `Witness` for (none: it answers no `Witness`).
    pub cell: Option<CellId>,
}

impl StoreSettings {
    pub fn new(keeper: KeeperId, zone: impl Into<String>, quiet_ms: u64) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            quiet_ms,
            capacity: 1 << 20,
            expiry_ms: super::keeper::DEFAULT_EXPIRY_MS,
            identity: None,
            verifier: None,
            cell: None,
        }
    }
}

impl std::fmt::Debug for StoreSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreSettings")
            .field("keeper", &self.keeper)
            .field("zone", &self.zone)
            .field("quiet_ms", &self.quiet_ms)
            .field("capacity", &self.capacity)
            .field("expiry_ms", &self.expiry_ms)
            .field("identity", &self.identity.as_ref().map(|i| i.keeper()))
            .field("verifier", &self.verifier.is_some())
            .field("cell", &self.cell)
            .finish()
    }
}

struct State {
    segments: Segments,
    file: File,
}

/// One keeper's segments, durable in `<dir>/segments.wal`.
pub struct SegmentStore {
    state: Mutex<State>,
    started_at: Instant,
    clock: WallClock,
}

impl SegmentStore {
    /// Opens (or creates) the store and replays it, with the system clock.
    pub fn open(dir: &Path, settings: StoreSettings) -> io::Result<Self> {
        Self::open_with_clock(dir, settings, Arc::new(wall_us))
    }

    /// [`SegmentStore::open`] with a caller-supplied wall clock.
    pub fn open_with_clock(
        dir: &Path,
        settings: StoreSettings,
        clock: WallClock,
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
        let mut segments = Segments::new(
            settings.keeper,
            &settings.zone,
            settings.quiet_ms,
            settings.capacity,
        )
        .with_expiry(settings.expiry_ms)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        if let Some(identity) = &settings.identity {
            segments = segments.with_identity(Arc::clone(identity));
        }
        if let Some(verifier) = &settings.verifier {
            segments = segments.with_verifier(Arc::clone(verifier));
        }
        if let Some(cell) = &settings.cell {
            segments = segments.with_cell(cell.clone());
        }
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
                    break; // torn last frame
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
            started_at: Instant::now(),
            clock,
        })
    }

    /// Decides one request, persists its events to `segments.wal` and fsyncs,
    /// then returns the reply.
    pub fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let now_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let wall = (self.clock)();
        let mut state = self.state.lock();
        let (reply, events) = state
            .segments
            .step_witnessed(caller, now_ms, wall, request);
        if !events.is_empty() {
            let mut out = Vec::new();
            for event in events {
                let body = wire::encode_event(&event);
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

pub(crate) fn wall_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

fn corrupt(detail: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("corrupt segment wal: {detail}"))
}

#[cfg(test)]
mod tests {
    use logkeeper_contract::next::log::{
        CellId, DbId, DbRef, LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor,
        SegmentGenesis,
    };

    use super::*;
    use crate::stream::log::keeper::TestWriter;

    fn genesis() -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c1").unwrap(),
                pool: PoolId::new("p1").unwrap(),
                db: DbId(1),
            },
            writer: [1; 32],
            writer_node: NodeId(1),
            segment_key: TestWriter::key(1),
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: ["a", "b", "c"]
                .into_iter()
                .zip(1u128..)
                .map(|(z, k)| Member {
                    keeper: KeeperId(k),
                    zone: z.to_owned(),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce: 1,
        }
    }

    #[test]
    fn wal_round_trips_and_refuses_old_magic() {
        let dir = tempfile::tempdir().unwrap();
        let settings = StoreSettings::new(KeeperId(1), "a", 1_000);
        let store = SegmentStore::open(dir.path(), settings.clone()).unwrap();
        let g = genesis();
        let caller = Caller {
            key: [1; 32],
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new("p1").unwrap(),
        };
        assert_eq!(
            store
                .step(&caller, SegRequest::Genesis { genesis: g.clone() })
                .unwrap(),
            SegReply::Created
        );
        let mut tw = TestWriter::new(1, &g);
        let req = tw.append(vec![crate::stream::log::sealed_fixture(false, b"ciphertext")], Lsn(0));
        assert!(matches!(
            store.step(&caller, req).unwrap(),
            SegReply::Accepted { accepted: Lsn(1), .. }
        ));
        drop(store);

        // Reopen replays the segment and its ciphertext record.
        let reopened = SegmentStore::open(dir.path(), settings.clone()).unwrap();
        assert_eq!(reopened.live(), 1);
        let SegReply::Records { records, .. } = reopened
            .step(
                &caller,
                SegRequest::Read {
                    segment: g.id(),
                    from: Lsn(1),
                    max: 10,
                },
            )
            .unwrap()
        else {
            panic!("expected records");
        };
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].1.bytes.as_ref(), b"\0ciphertext");

        // Old LKSEGW14 magic is refused (hard cutover).
        let old_dir = tempfile::tempdir().unwrap();
        std::fs::write(old_dir.path().join("segments.wal"), b"LKSEGW14").unwrap();
        assert!(SegmentStore::open(old_dir.path(), settings).is_err());
    }
}
