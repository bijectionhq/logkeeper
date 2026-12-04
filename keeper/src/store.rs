//! A keeper's durable segments: [`Segments`] behind a write-ahead file
//! (`IDEAL.md` §0.1). Keepers store ciphertext records only and hold no keys.
//! Every [`Event`] a step produces is appended and synced before the reply
//! leaves. On open the file is replayed; a torn last frame (a crash mid-write)
//! is truncated, any other damage refuses to open.
//!
//! File: the magic [`MAGIC`] (`LKSEGW18`), then frames
//! `u32 length ‖ u32 crc32(body) ‖ body`, body = `wire::encode_event`. A file
//! with any older magic (`LKSEGW17` or earlier) refuses to open (hard cutover).
//!
//! Beside it, `<dir>/witness` holds the last witness time the keeper signed
//! ([`WITNESS_MAGIC`] `‖ i64 at_us ‖ u32 crc32(at_us)`, big-endian), replaced
//! atomically and synced before a `Witnessed` reply leaves, so a restart
//! never signs an earlier time. A damaged file refuses to open.
//!
//! A keeper whose last signed time is more than `MAX_WITNESS_STEP` ahead of
//! its own wall clock (it signed a far-future time once, and monotonicity
//! keeps it there) is stuck: it logs an incident when it becomes stuck and
//! when it recovers, and exports it ([`SegmentStore::witness_ahead_us`],
//! `logkeeper_witness_ahead_seconds`, `logkeeper_witness_stuck`). Witnesses
//! drop its answers while it is a minority (`Witnessed::inliers`).

pub mod durability;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use logkeeper_contract::{CellId, KeeperId};
use parking_lot::Mutex;

use logkeeper_contract::{IdentitySigner, IdentityVerifier};
use crate::core::{Caller, Segments};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, wire};

/// Largest frame body accepted on replay.
const MAX_FRAME: u32 = 256 << 20;

/// The segment WAL format magic, bumped with every `wire::VERSION` (its
/// events start with that byte; `LKSEGW18` goes with `0xEE`, HEADS-v1). Older magics
/// are refused.
pub(crate) const MAGIC: &[u8; 8] = b"LKSEGW18";

/// The magic of the keeper's last-signed-witness-time file.
pub(crate) const WITNESS_MAGIC: &[u8; 8] = b"LKWITN01";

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
            expiry_ms: crate::core::DEFAULT_EXPIRY_MS,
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

/// Reads `<dir>/witness`: none if absent, an error if damaged.
fn read_witness(dir: &Path) -> io::Result<Option<i64>> {
    let bytes = match std::fs::read(dir.join("witness")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if bytes.len() != 20 || &bytes[..8] != WITNESS_MAGIC {
        return Err(corrupt_witness());
    }
    let at = &bytes[8..16];
    let crc = u32::from_be_bytes(bytes[16..].try_into().expect("4 bytes"));
    if crc32fast::hash(at) != crc {
        return Err(corrupt_witness());
    }
    Ok(Some(i64::from_be_bytes(at.try_into().expect("8 bytes"))))
}

/// Replaces `<dir>/witness` atomically with `at_us`, synced.
fn write_witness(dir: &Path, at_us: i64) -> io::Result<()> {
    let at = at_us.to_be_bytes();
    let mut bytes = Vec::with_capacity(20);
    bytes.extend_from_slice(WITNESS_MAGIC);
    bytes.extend_from_slice(&at);
    bytes.extend_from_slice(&crc32fast::hash(&at).to_be_bytes());
    let tmp = dir.join("witness.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&bytes)?;
    durability::sync_file(&file)?;
    drop(file);
    std::fs::rename(&tmp, dir.join("witness"))?;
    durability::sync_directory(dir)
}

fn corrupt_witness() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "corrupt keeper witness file")
}

/// One keeper's segments, durable in `<dir>/segments.wal`.
pub struct SegmentStore {
    dir: std::path::PathBuf,
    state: Mutex<State>,
    started_at: Instant,
    clock: WallClock,
    /// Whether the last signed witness time was last seen more than
    /// `MAX_WITNESS_STEP` ahead of the wall clock (an incident is open).
    witness_stuck: AtomicBool,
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
        segments = segments.with_witness_last(read_witness(dir)?);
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
        let store = Self {
            dir: dir.to_path_buf(),
            state: Mutex::new(State { segments, file }),
            started_at: Instant::now(),
            clock,
            witness_stuck: AtomicBool::new(false),
        };
        store.witness_ahead_us();
        Ok(store)
    }

    /// Decides one request, persists its events to `segments.wal` and fsyncs
    /// (and, for a `Witnessed` reply, the signed time to `witness`), then
    /// returns the reply.
    pub fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let now_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let wall = (self.clock)();
        let mut state = self.state.lock();
        let witness_before = state.segments.witness_last();
        let (reply, events) = state
            .segments
            .step_witnessed(caller, now_ms, wall, request);
        match &reply {
            SegReply::Witnessed(signed) => {
                if state.segments.witness_last() != witness_before {
                    write_witness(&self.dir, signed.at_us)?;
                }
                self.note_witness_ahead(signed.at_us, wall);
            }
            SegReply::Refused(SegRefusal::Unavailable) => eprintln!(
                "logkeeper keeper: refusing to sign a witness: wall clock {wall} µs jumped more \
                 than {:?} past the last signed time {:?} µs",
                crate::core::MAX_WITNESS_STEP,
                witness_before,
            ),
            _ => {}
        }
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

    /// SCALE-v1.1 S7: enters (or leaves) draining. While draining the
    /// keeper refuses a new segment's genesis `SegRefusal::Draining` and
    /// serves the segments it holds; its hint advertises `Draining`. Not
    /// persisted: configuration or a signal sets it after a restart.
    pub fn set_draining(&self, draining: bool) {
        self.state.lock().segments.set_draining(draining);
    }

    pub fn draining(&self) -> bool {
        self.state.lock().segments.draining()
    }

    /// How far the last signed witness time is ahead of the wall clock now,
    /// in µs (0 if it is not ahead or none was signed). Logs an incident when
    /// it becomes more than `MAX_WITNESS_STEP` ahead, and when it recovers.
    pub fn witness_ahead_us(&self) -> i64 {
        let last = self.state.lock().segments.witness_last();
        match last {
            Some(last) => self.note_witness_ahead(last, (self.clock)()),
            None => 0,
        }
    }

    /// Whether the last signed witness time was last seen more than
    /// `MAX_WITNESS_STEP` ahead of the wall clock.
    pub fn witness_stuck(&self) -> bool {
        self.witness_stuck.load(Ordering::SeqCst)
    }

    fn note_witness_ahead(&self, last: i64, wall: i64) -> i64 {
        let ahead = last.saturating_sub(wall).max(0);
        let step = i64::try_from(crate::core::MAX_WITNESS_STEP.as_micros()).unwrap_or(i64::MAX);
        let stuck = ahead > step;
        if self.witness_stuck.swap(stuck, Ordering::SeqCst) != stuck {
            if stuck {
                eprintln!(
                    "logkeeper keeper: INCIDENT: the last signed witness time {last} µs is \
                     {ahead} µs ahead of the wall clock {wall} µs (more than {:?}); this keeper \
                     signs that time until its clock catches up, and witnesses drop its answers \
                     while it is a minority. Check the host clock",
                    crate::core::MAX_WITNESS_STEP,
                );
            } else {
                eprintln!(
                    "logkeeper keeper: resolved: the last signed witness time {last} µs is no \
                     longer more than {:?} ahead of the wall clock {wall} µs",
                    crate::core::MAX_WITNESS_STEP,
                );
            }
        }
        ahead
    }
}

pub fn wall_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

fn corrupt(detail: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("corrupt segment wal: {detail}"))
}

#[cfg(test)]
mod tests {
    use logkeeper_contract::{
        CellId, DbId, DbRef, LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor,
        SegmentGenesis,
    };

    use super::*;
    use crate::core::TestWriter;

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
            node: logkeeper_contract::NodeId(1),
            scope: logkeeper_contract::Scope {
                cell: CellId::new("c1").unwrap(),
                pool: PoolId::new("p1").unwrap(),
            },
        };
        assert_eq!(
            store
                .step(&caller, SegRequest::Genesis { genesis: g.clone() })
                .unwrap(),
            SegReply::Created
        );
        let mut tw = TestWriter::new(1, &g);
        let req = tw.append(vec![logkeeper_testkit::sealed_fixture(false, b"ciphertext")], Lsn(0));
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

        // Old LKSEGW17 magic is refused (hard cutover).
        let old_dir = tempfile::tempdir().unwrap();
        std::fs::write(old_dir.path().join("segments.wal"), b"LKSEGW17").unwrap();
        assert!(SegmentStore::open(old_dir.path(), settings).is_err());
    }

    /// The last signed witness time survives a restart: a keeper whose clock
    /// is now behind it signs that time again, never an earlier one; a
    /// damaged witness file refuses to open.
    #[test]
    fn the_last_witness_time_survives_a_restart() {
        use std::sync::atomic::{AtomicI64, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let ids = Arc::new(logkeeper_testkit::TestIdentities::new());
        let cell = CellId::new("c1").unwrap();
        let mut settings = StoreSettings::new(KeeperId(1), "a", 1_000);
        settings.identity = Some(Arc::new(ids.issue(KeeperId(1))));
        settings.cell = Some(cell.clone());
        let wall = Arc::new(AtomicI64::new(1_800_000_000_000_000));
        let clock: WallClock = {
            let wall = Arc::clone(&wall);
            Arc::new(move || wall.load(Ordering::SeqCst))
        };
        let caller = Caller {
            key: [1; 32],
            node: logkeeper_contract::NodeId(1),
            scope: logkeeper_contract::Scope {
                cell: cell.clone(),
                pool: PoolId::new("control").unwrap(),
            },
        };
        let witness = |store: &SegmentStore| {
            let request = SegRequest::Witness {
                cell: cell.clone(),
                nonce: [3; 32],
            };
            match store.step(&caller, request).unwrap() {
                SegReply::Witnessed(answer) => answer.at_us,
                other => panic!("expected a witness, got {other:?}"),
            }
        };

        let store = SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock))
            .unwrap();
        let signed = witness(&store);
        assert_eq!(signed, 1_800_000_000_000_000);
        drop(store);

        // The clock went back an hour across the restart.
        wall.store(signed - 3_600_000_000, Ordering::SeqCst);
        let store = SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock))
            .unwrap();
        assert_eq!(witness(&store), signed);
        // Nothing went to the segment WAL.
        drop(store);
        assert_eq!(
            std::fs::read(dir.path().join("segments.wal")).unwrap(),
            MAGIC.to_vec()
        );

        let mut damaged = std::fs::read(dir.path().join("witness")).unwrap();
        damaged[10] ^= 1;
        std::fs::write(dir.path().join("witness"), damaged).unwrap();
        assert!(SegmentStore::open_with_clock(dir.path(), settings, clock).is_err());
    }
}
