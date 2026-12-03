//! A keeper's durable segments: [`Segments`] behind a write-ahead file.
//! Every [`Event`] a step produces is appended and synced before the reply
//! leaves (SPEC r4 §2.2: an acknowledged append is durable at that keeper).
//! On open the file is replayed; a torn last frame (a crash mid-write) is
//! cut off, any other damage refuses to open.
//!
//! **At rest** (SPEC r4 §2.9) record bytes never reach the file in clear.
//! An `Accepted` event is written as a [`SealedAccepted`]: its records
//! sealed with ChaCha20-Poly1305 under this keeper's key for the
//! segment's `{cell, pool}` and the day the keeper stored them (from its
//! own clock, folded monotonic; never a client's), its masking bits,
//! position and day in clear and bound by the AAD. Keys come from an
//! [`EpochCache`]: one `epoch_key` call per `(scope, day)`, cached at most
//! `L_key`, paced. Replay opens each sealed event under its day's key; an
//! epoch whose key was forgotten replays without bytes, and reads of it
//! refuse `Punctured`. A sealed event that fails to authenticate refuses to
//! open (corruption or tampering).
//!
//! File: the magic [`MAGIC`], then frames `u32 length ‖ u32 crc32(body) ‖
//! body`, body = `wire::encode_wal`. A file with another magic refuses to
//! open: there is no migration.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use journal_contract::next::log::{KeeperId, SegmentId};
use parking_lot::Mutex;

#[cfg(test)]
use super::keeper::DEFAULT_EXPIRY_MS;
use super::epoch::{EpochCache, EpochKeyError, EpochScope, SealKey, day_of};
use super::keeper::{Caller, Event, SegReply, SegRequest, Segments, scope_of};
use super::wire::{self, SealedAccepted, WalEntry};
use crate::stream::durability;

/// Largest frame body accepted on replay.
const MAX_FRAME: u32 = 256 << 20;

/// The segment WAL's format: epoch-sealed records (phase 4).
pub const MAGIC: &[u8; 8] = b"LKSEGW03";

/// A wall clock in µs since the Unix epoch.
pub type WallClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What a keeper's store is configured with.
#[derive(Clone, Debug)]
pub struct StoreSettings {
    pub keeper: KeeperId,
    pub zone: String,
    pub quiet_ms: u64,
    pub capacity: usize,
    pub expiry_ms: u64,
    /// The keeper's fence key: it signs `Fenced` replies. `None` leaves
    /// them unsigned (they then count toward no fence certificate).
    pub fence_key: Option<Arc<journal_contract::next::log::Signer>>,
}

impl StoreSettings {
    pub fn new(keeper: KeeperId, zone: impl Into<String>, quiet_ms: u64) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            quiet_ms,
            capacity: 1 << 20,
            expiry_ms: super::keeper::DEFAULT_EXPIRY_MS,
            fence_key: None,
        }
    }
}

struct State {
    segments: Segments,
    file: File,
    /// Epochs this keeper sealed records under and has not forgotten.
    used: BTreeSet<(EpochScope, u32)>,
}

/// One keeper's segments, durable in `<dir>/segments.wal`.
pub struct SegmentStore {
    state: Mutex<State>,
    epoch: Instant,
    keys: Arc<EpochCache>,
    clock: WallClock,
    /// The keeper's day, folded monotonic.
    day: AtomicU32,
}

/// What this keeper still holds, per epoch (SPEC r4 §2.9): published in
/// its hint so the key home can tell when a day is gone everywhere.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpochReport {
    /// The keeper's current day.
    pub day: u32,
    /// The oldest day any held record belongs to, per scope. A scope that
    /// is absent holds nothing.
    pub oldest: BTreeMap<EpochScope, u32>,
}

fn sealer_error(error: EpochKeyError) -> io::Error {
    io::Error::other(format!("epoch key: {error}"))
}

impl SegmentStore {
    /// Opens (or creates) the store and replays it, with the system clock.
    pub async fn open(
        dir: &Path,
        settings: StoreSettings,
        keys: Arc<EpochCache>,
    ) -> io::Result<Self> {
        Self::open_with_clock(dir, settings, keys, Arc::new(wall_us)).await
    }

    /// [`SegmentStore::open`] with a wall clock of the caller's.
    pub async fn open_with_clock(
        dir: &Path,
        settings: StoreSettings,
        keys: Arc<EpochCache>,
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
        let mut segments = Segments::new(settings.keeper, &settings.zone, settings.quiet_ms, settings.capacity)
            .with_expiry(settings.expiry_ms)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        if let Some(key) = &settings.fence_key {
            segments = segments.with_fence_key(Arc::clone(key));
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
        let mut entries = Vec::new();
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
            entries.push(wire::decode_wal(body).ok_or_else(|| corrupt("event"))?);
            at += 8 + len as usize;
        }
        if at < bytes.len() {
            file.set_len(at as u64)?;
            durability::sync_file(&file)?;
        }
        file.seek(SeekFrom::End(0))?;

        // The epochs replay needs, each asked of the key home once.
        let mut scopes: HashMap<SegmentId, EpochScope> = HashMap::new();
        let mut needed = BTreeSet::new();
        for entry in &entries {
            match entry {
                WalEntry::Event(Event::Created { genesis }) => {
                    scopes.insert(genesis.id(), scope_of(genesis));
                }
                WalEntry::Sealed(sealed) => {
                    if let Some(scope) = scopes.get(&sealed.segment) {
                        needed.insert((scope.clone(), sealed.day));
                    }
                }
                WalEntry::Event(_) => {}
            }
        }
        let mut opened: HashMap<(EpochScope, u32), Option<Arc<SealKey>>> = HashMap::new();
        for (scope, day) in needed {
            let key = match keys.key(&scope, day).await {
                Ok(key) => Some(key),
                Err(EpochKeyError::Punctured) => None,
                // Without the key a replay would drop records it may need.
                Err(error) => return Err(sealer_error(error)),
            };
            opened.insert((scope, day), key);
        }
        let mut max_day = 0;
        for entry in entries {
            match entry {
                WalEntry::Event(event) => segments.replay(event, 0),
                WalEntry::Sealed(sealed) => {
                    max_day = max_day.max(sealed.day);
                    let Some(scope) = scopes.get(&sealed.segment) else {
                        continue;
                    };
                    match opened.get(&(scope.clone(), sealed.day)) {
                        Some(Some(key)) => {
                            let event = open_sealed(key, sealed)?;
                            segments.replay(event, 0);
                        }
                        _ => segments.replay_unreadable(sealed.unreadable(), 0),
                    }
                }
            }
        }
        let used = opened
            .into_iter()
            .filter_map(|(id, key)| key.map(|_| id))
            .collect();
        let day = max_day.max(day_of(clock()));
        segments.set_day(day);
        Ok(Self {
            state: Mutex::new(State {
                segments,
                file,
                used,
            }),
            epoch: Instant::now(),
            keys,
            clock,
            day: AtomicU32::new(day),
        })
    }

    /// The keeper's day: its clock's, never below one it used.
    pub fn today(&self) -> u32 {
        let day = day_of((self.clock)());
        self.day.fetch_max(day, Ordering::AcqRel).max(day)
    }

    /// The sealing key `request` needs, if it may store records: today's
    /// key of the segment's scope, else (a key home outage at the
    /// rollover) yesterday's while it is still cached.
    pub async fn sealer(&self, request: &SegRequest) -> io::Result<Option<Arc<SealKey>>> {
        let segment = match request {
            SegRequest::Append { segment, .. } | SegRequest::Repair { segment, .. } => *segment,
            _ => return Ok(None),
        };
        let Some(scope) = self.state.lock().segments.scope(segment) else {
            return Ok(None);
        };
        let day = self.today();
        match self.keys.key(&scope, day).await {
            Ok(key) => Ok(Some(key)),
            Err(error @ EpochKeyError::Punctured) => Err(sealer_error(error)),
            Err(error) => day
                .checked_sub(1)
                .and_then(|yesterday| self.keys.sealing_fallback(&scope, yesterday))
                .map(Some)
                .ok_or_else(|| sealer_error(error)),
        }
    }

    /// Fetches the sealing key, then decides `request`.
    pub async fn step(&self, caller: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let sealer = self.sealer(&request).await?;
        self.step_sealed(caller, request, sealer)
    }

    /// Decides one request, persists its events (records sealed under
    /// `sealer`), then answers. A failed write answers nothing (the caller
    /// sees an error and may retry).
    pub fn step_sealed(
        &self,
        caller: &Caller,
        request: SegRequest,
        sealer: Option<Arc<SealKey>>,
    ) -> io::Result<SegReply> {
        let now_ms = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        let wall = (self.clock)();
        let today = self.today();
        let mut state = self.state.lock();
        let stores = matches!(
            request,
            SegRequest::Append { .. } | SegRequest::Repair { .. }
        );
        let scope = state.segments.scope(request.segment());
        if stores && sealer.is_none() && scope.is_some() {
            // The segment appeared after the key was looked up: retry.
            return Err(io::Error::other("segment created concurrently; retry"));
        }
        state
            .segments
            .set_day(sealer.as_ref().map_or(today, |key| key.day()));
        let (reply, events) = state
            .segments
            .step_witnessed(caller, now_ms, wall, request);
        if !events.is_empty() {
            let mut out = Vec::new();
            for event in events {
                let entry = match event {
                    Event::Accepted {
                        segment,
                        at,
                        records,
                        seals,
                        witnessed_us,
                        day,
                    } => {
                        let (Some(key), Some(scope)) = (&sealer, &scope) else {
                            return Err(io::Error::other("records without a sealing key"));
                        };
                        let masking: Vec<bool> = records.iter().map(|r| r.masking).collect();
                        let aad = wire::sealed_aad(segment, at, day, &masking);
                        let (nonce, sealed) = key.seal(&aad, &wire::record_payload(&records))?;
                        state.used.insert((scope.clone(), day));
                        WalEntry::Sealed(SealedAccepted {
                            segment,
                            at,
                            day,
                            masking,
                            seals,
                            witnessed_us,
                            nonce,
                            sealed,
                        })
                    }
                    event => WalEntry::Event(event),
                };
                let body = wire::encode_wal(&entry);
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

    /// The oldest epoch held for `scope` (Q20): an idle awake segment pins
    /// it, so its writer should flush and trim at least once per epoch.
    pub fn oldest_epoch_held(&self, scope: &EpochScope) -> Option<u32> {
        self.state.lock().segments.oldest_epochs().get(scope).copied()
    }

    /// This keeper's epoch report.
    pub fn report(&self) -> EpochReport {
        EpochReport {
            day: self.today(),
            oldest: self.state.lock().segments.oldest_epochs(),
        }
    }

    /// Forgets every epoch this keeper sealed under that it no longer
    /// holds, that is at least two days old (so neither today's key nor
    /// yesterday's rollover fallback), and that `released` admits: the
    /// cell-wide rule that no other keeper holds it either (hints). Returns
    /// the epochs forgotten.
    pub async fn release_epochs(
        &self,
        released: impl Fn(&EpochScope, u32) -> bool,
    ) -> Vec<(EpochScope, u32)> {
        let today = self.today();
        let candidates: Vec<(EpochScope, u32)> = {
            let state = self.state.lock();
            let oldest = state.segments.oldest_epochs();
            state
                .used
                .iter()
                .filter(|(scope, day)| {
                    day.saturating_add(2) <= today
                        && oldest.get(scope).is_none_or(|held| held > day)
                        && released(scope, *day)
                })
                .cloned()
                .collect()
        };
        let mut forgotten = Vec::new();
        for (scope, day) in candidates {
            if self.keys.forget(&scope, day).await.is_ok() {
                self.state.lock().used.remove(&(scope.clone(), day));
                forgotten.push((scope, day));
            }
        }
        forgotten
    }

    /// Re-asks the key home for every epoch whose cached key passed its
    /// lease and whose records this keeper still holds; an epoch forgotten
    /// meanwhile leaves memory too (plaintext is cached no longer than
    /// keys, IDEAL §10). Returns the records dropped.
    pub async fn revalidate(&self) -> usize {
        let held: Vec<(EpochScope, u32)> = {
            let state = self.state.lock();
            self.keys
                .stale()
                .into_iter()
                .filter(|id| state.used.contains(id))
                .collect()
        };
        let mut dropped = 0;
        for (scope, day) in held {
            if matches!(self.keys.key(&scope, day).await, Err(EpochKeyError::Punctured)) {
                let mut state = self.state.lock();
                dropped += state.segments.puncture(&scope, day);
                state.used.remove(&(scope, day));
            }
        }
        dropped
    }
}

/// Opens a sealed event under `key`; a failure is corruption (or
/// tampering: the AAD binds the segment, positions, day and masking bits).
fn open_sealed(key: &SealKey, sealed: SealedAccepted) -> io::Result<Event> {
    let aad = wire::sealed_aad(sealed.segment, sealed.at, sealed.day, &sealed.masking);
    let payload = key
        .open(sealed.nonce, &aad, &sealed.sealed)
        .ok_or_else(|| corrupt("sealed records"))?;
    let records =
        wire::parse_payload(&payload, &sealed.masking).ok_or_else(|| corrupt("sealed payload"))?;
    Ok(Event::Accepted {
        segment: sealed.segment,
        at: sealed.at,
        records,
        seals: sealed.seals,
        witnessed_us: sealed.witnessed_us,
        day: sealed.day,
    })
}

/// The wall clock in µs since the Unix epoch: the append witness and the
/// keeper's day.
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
    use crate::stream::log::epoch::{EpochKeys, MemoryEpochKeys, DAY_US};
    use crate::stream::log::keeper::{SegRefusal, TestWriter};
    use bytes::Bytes;
    use journal_contract::next::log::{
        CellId, DbId, DbRef, LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor, Record,
        SegmentGenesis,
    };
    use std::sync::atomic::AtomicI64;

    const DAY0: i64 = 20_000 * DAY_US;

    fn genesis(nonce: u128) -> SegmentGenesis {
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
                    key: [k as u8; 32],
                })
                .collect(),
            masking_base: Lsn(0),
            nonce,
        }
    }

    fn caller() -> Caller {
        Caller {
            key: [7; 32],
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
        }
    }

    fn scope() -> EpochScope {
        EpochScope {
            cell: "c".into(),
            pool: "p".into(),
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
        keys: Arc<MemoryEpochKeys>,
        now: Arc<AtomicI64>,
        keeper: u128,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                keys: Arc::new(MemoryEpochKeys::new()),
                now: Arc::new(AtomicI64::new(DAY0 + 1)),
                keeper: 1,
            }
        }

        /// Another keeper of the same cell: same key home, same clock.
        fn peer(&self, keeper: u128) -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                keys: self.keys.clone(),
                now: self.now.clone(),
                keeper,
            }
        }

        async fn open(&self) -> io::Result<SegmentStore> {
            let now = Arc::clone(&self.now);
            let keys: Arc<dyn EpochKeys> = self.keys.clone();
            let keeper = KeeperId(self.keeper);
            let mut settings = StoreSettings::new(keeper, format!("z{}", self.keeper), 1000);
            settings.capacity = 64;
            settings.expiry_ms = DEFAULT_EXPIRY_MS;
            SegmentStore::open_with_clock(
                self.dir.path(),
                settings,
                Arc::new(EpochCache::new(keys, keeper)),
                Arc::new(move || now.load(Ordering::SeqCst)),
            )
            .await
        }

        fn wal(&self) -> std::path::PathBuf {
            self.dir.path().join("segments.wal")
        }

        fn next_day(&self) {
            self.now.fetch_add(DAY_US, Ordering::SeqCst);
        }
    }

    async fn create(store: &SegmentStore, nonce: u128) -> (SegmentGenesis, TestWriter) {
        let g = genesis(nonce);
        assert_eq!(
            store
                .step(&caller(), SegRequest::Genesis { genesis: g.clone() })
                .await
                .unwrap(),
            SegReply::Created
        );
        let writer = TestWriter::new(7, &g);
        (g, writer)
    }

    fn read(segment: SegmentId) -> SegRequest {
        SegRequest::Read {
            segment,
            from: Lsn(1),
            max: 16,
        }
    }

    #[tokio::test]
    async fn acknowledged_appends_survive_a_restart_and_a_torn_tail_sealed_at_rest() {
        let fixture = Fixture::new();
        let segment = {
            let store = fixture.open().await.unwrap();
            let (g, mut writer) = create(&store, 1).await;
            let reply = store
                .step(
                    &caller(),
                    writer.append(
                        vec![Record::plain(Bytes::from_static(b"plaintext-secret"))],
                        Lsn(0),
                    ),
                )
                .await
                .unwrap();
            assert!(matches!(
                reply,
                SegReply::Accepted { accepted: Lsn(1), witnessed_us } if witnessed_us > 0
            ));
            g.id()
        };
        let bytes = std::fs::read(fixture.wal()).unwrap();
        assert!(bytes.starts_with(MAGIC));
        assert!(
            !bytes.windows(16).any(|w| w == b"plaintext-secret"),
            "record bytes never reach the WAL in clear"
        );
        // A crash mid-frame.
        let mut file = OpenOptions::new().append(true).open(fixture.wal()).unwrap();
        file.write_all(&[0, 0, 0, 9, 1, 2]).unwrap();
        drop(file);
        let store = fixture.open().await.unwrap();
        match store.step(&caller(), read(segment)).await.unwrap() {
            SegReply::Records { records, .. } => {
                assert_eq!(records[0].1.bytes, Bytes::from_static(b"plaintext-secret"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(store.live(), 1);
        assert_eq!(fixture.keys.calls(), 2, "one unwrap per process and epoch");
    }

    #[tokio::test]
    async fn a_forgotten_epoch_makes_its_records_unreadable_and_refused() {
        let fixture = Fixture::new();
        let store = fixture.open().await.unwrap();
        let (g, mut writer) = create(&store, 1).await;
        store
            .step(
                &caller(),
                writer.append(vec![Record::masking(Bytes::from_static(b"day0"))], Lsn(0)),
            )
            .await
            .unwrap();
        fixture.next_day();
        store
            .step(
                &caller(),
                writer.append(vec![Record::plain(Bytes::from_static(b"day1"))], Lsn(1)),
            )
            .await
            .unwrap();
        assert_eq!(store.oldest_epoch_held(&scope()), Some(20_000));
        drop(store);
        // The key home forgets day 0 (an operator, or a bug: this keeper
        // still holds the records).
        fixture.keys.forget_epoch(&scope(), 20_000).await.unwrap();
        let store = fixture.open().await.unwrap();
        assert_eq!(
            store.step(&caller(), read(g.id())).await.unwrap(),
            SegReply::Refused(SegRefusal::Punctured { day: 20_000 })
        );
        match store
            .step(
                &caller(),
                SegRequest::Read {
                    segment: g.id(),
                    from: Lsn(2),
                    max: 16,
                },
            )
            .await
            .unwrap()
        {
            SegReply::Records { records, .. } => {
                assert_eq!(records, vec![(Lsn(2), Record::plain(Bytes::from_static(b"day1")))]);
            }
            other => panic!("{other:?}"),
        }
        match store.step(&caller(), SegRequest::Query { segment: g.id() }).await.unwrap() {
            SegReply::State(state) => {
                assert_eq!(state.accepted, Lsn(2));
                assert_eq!(state.last_masking, Lsn(1), "masking bits survive in clear");
            }
            other => panic!("{other:?}"),
        }
        // The writer still appends after the punctured batch.
        assert!(matches!(
            store
                .step(&caller(), writer.append(vec![Record::plain(Bytes::from_static(b"x"))], Lsn(2)))
                .await
                .unwrap(),
            SegReply::Accepted { accepted: Lsn(3), .. }
        ));
    }

    #[tokio::test]
    async fn a_tampered_masking_bit_fails_to_authenticate() {
        let fixture = Fixture::new();
        {
            let store = fixture.open().await.unwrap();
            let (_, mut writer) = create(&store, 1).await;
            store
                .step(
                    &caller(),
                    writer.append(vec![Record::masking(Bytes::from_static(b"m"))], Lsn(0)),
                )
                .await
                .unwrap();
        }
        let mut bytes = std::fs::read(fixture.wal()).unwrap();
        // Find the sealed frame and flip its masking bit, keeping its CRC
        // valid: only the AEAD can notice.
        let mut at = MAGIC.len();
        loop {
            let len = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            let body = at + 8;
            if bytes[body + 1] == 6 {
                // version, tag, segment u128, at u64, day u32, count u32, masking
                let bit = body + 2 + 16 + 8 + 4 + 4;
                assert_eq!(bytes[bit], 1);
                bytes[bit] = 0;
                let crc = crc32fast::hash(&bytes[body..body + len]);
                bytes[at + 4..at + 8].copy_from_slice(&crc.to_be_bytes());
                break;
            }
            at = body + len;
        }
        std::fs::write(fixture.wal(), &bytes).unwrap();
        let error = fixture.open().await.err().expect("tampering refuses to open");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("sealed records"), "{error}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_share_one_unwrap_per_scope_and_day() {
        let fixture = Fixture::new();
        let store = Arc::new(fixture.open().await.unwrap());
        let mut writers = Vec::new();
        for nonce in 1..=16 {
            writers.push(create(&store, nonce).await.1);
        }
        let tasks = writers.into_iter().map(|mut writer| {
            let store = Arc::clone(&store);
            tokio::spawn(async move {
                for i in 0..4u64 {
                    let reply = store
                        .step(&caller(), writer.append(vec![Record::plain(Bytes::from(vec![i as u8]))], Lsn(i)))
                        .await
                        .unwrap();
                    assert!(matches!(reply, SegReply::Accepted { .. }), "{reply:?}");
                }
            })
        });
        for task in futures::future::join_all(tasks).await {
            task.unwrap();
        }
        assert_eq!(fixture.keys.calls(), 1, "one epoch_key call for 64 appends");
    }

    #[tokio::test]
    async fn a_keeper_forgets_an_epoch_only_once_it_holds_none_of_it() {
        let fixture = Fixture::new();
        let store = fixture.open().await.unwrap();
        let (g, mut writer) = create(&store, 1).await;
        store
            .step(&caller(), writer.append(vec![Record::plain(Bytes::from_static(b"a"))], Lsn(0)))
            .await
            .unwrap();
        fixture.next_day();
        fixture.next_day();
        assert!(
            store.release_epochs(|_, _| true).await.is_empty(),
            "day 0 is still held"
        );
        assert_eq!(
            store.report(),
            EpochReport {
                day: 20_002,
                oldest: [(scope(), 20_000)].into(),
            }
        );
        store
            .step(&caller(), writer.append(vec![Record::plain(Bytes::from_static(b"b"))], Lsn(1)))
            .await
            .unwrap();
        // The writer flushed and trimmed (Q20).
        store
            .step(&caller(), SegRequest::Trim { segment: g.id(), through: Lsn(1) })
            .await
            .unwrap();
        assert_eq!(store.oldest_epoch_held(&scope()), Some(20_002));
        assert!(
            store.release_epochs(|_, _| false).await.is_empty(),
            "another keeper still holds day 0"
        );
        assert_eq!(store.release_epochs(|_, _| true).await, vec![(scope(), 20_000)]);
        assert!(fixture.keys.forgotten(&scope(), 20_000));
        assert!(!fixture.keys.forgotten(&scope(), 20_002));
        drop(store);
        // The trimmed records' chain survives in the Trimmed event.
        let store = fixture.open().await.unwrap();
        match store.step(&caller(), read(g.id())).await.unwrap() {
            SegReply::Refused(SegRefusal::Trimmed { floor: Lsn(1) }) => {}
            other => panic!("{other:?}"),
        }
        match store
            .step(&caller(), SegRequest::Read { segment: g.id(), from: Lsn(2), max: 4 })
            .await
            .unwrap()
        {
            SegReply::Records { records, chain, .. } => {
                assert_eq!(records.len(), 1);
                assert_ne!(chain, [0; 32]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn an_epoch_is_forgotten_only_once_every_keeper_reports_it_gone() {
        use crate::stream::log::hints::{Advertiser, HintState, MemoryHints};
        let a = Fixture::new();
        let b = a.peer(2);
        let (one, two) = (a.open().await.unwrap(), b.open().await.unwrap());
        let (g, mut w1) = create(&one, 1).await;
        let (_, mut w2) = create(&two, 1).await;
        for (store, writer) in [(&one, &mut w1), (&two, &mut w2)] {
            store
                .step(&caller(), writer.append(vec![Record::plain(Bytes::from_static(b"a"))], Lsn(0)))
                .await
                .unwrap();
        }
        let hints = MemoryHints::new();
        let advertiser = |keeper: u128| Advertiser {
            cell: "c".into(),
            keeper: KeeperId(keeper),
            zone: format!("z{keeper}"),
            address: String::new(),
            fence_key: [0; 32],
            state: HintState::Serving,
            ttl_ms: 60_000,
            capacity: 64,
        };
        let now_ms = 1_000;
        a.next_day();
        a.next_day();
        // Keeper 1 trimmed; keeper 2 missed the trim.
        one.step(&caller(), SegRequest::Trim { segment: g.id(), through: Lsn(1) })
            .await
            .unwrap();
        assert!(advertiser(2).round(&hints, &two, now_ms).await.unwrap().is_empty());
        assert!(
            advertiser(1).round(&hints, &one, now_ms).await.unwrap().is_empty(),
            "keeper 2's hint still reports day 0"
        );
        assert!(!a.keys.forgotten(&scope(), 20_000));
        two.step(&caller(), SegRequest::Trim { segment: g.id(), through: Lsn(1) })
            .await
            .unwrap();
        assert_eq!(
            advertiser(2).round(&hints, &two, now_ms).await.unwrap(),
            vec![(scope(), 20_000)]
        );
        assert!(a.keys.forgotten(&scope(), 20_000));
        // A keeper whose hint expired no longer blocks.
        let c = a.peer(3);
        let three = c.open().await.unwrap();
        let (_, mut w3) = create(&three, 1).await;
        three
            .step(&caller(), w3.append(vec![Record::plain(Bytes::from_static(b"b"))], Lsn(0)))
            .await
            .unwrap();
        one.step(&caller(), w1.append(vec![Record::plain(Bytes::from_static(b"c"))], Lsn(1)))
            .await
            .unwrap();
        a.next_day();
        a.next_day();
        one.step(&caller(), SegRequest::Trim { segment: g.id(), through: Lsn(2) })
            .await
            .unwrap();
        assert!(advertiser(3).round(&hints, &three, now_ms).await.unwrap().is_empty());
        assert!(
            !advertiser(1).round(&hints, &one, now_ms).await.unwrap().contains(&(scope(), 20_002)),
            "keeper 3 holds day 20002"
        );
        let later = now_ms + 120_000;
        assert!(
            advertiser(1).round(&hints, &one, later).await.unwrap().contains(&(scope(), 20_002)),
            "keeper 3's hint expired: it no longer blocks"
        );
    }

    #[tokio::test]
    async fn revalidation_drops_plaintext_of_a_forgotten_epoch_from_memory() {
        let fixture = Fixture::new();
        let keys: Arc<dyn EpochKeys> = fixture.keys.clone();
        let store = SegmentStore::open_with_clock(
            fixture.dir.path(),
            StoreSettings::new(KeeperId(1), "z1", 1000),
            Arc::new(EpochCache::with(
                keys,
                KeeperId(1),
                std::time::Duration::ZERO,
                crate::stream::log::admission::Pacing::concurrent(1),
            )),
            Arc::new(|| DAY0),
        )
        .await
        .unwrap();
        let (g, mut writer) = create(&store, 1).await;
        store
            .step(&caller(), writer.append(vec![Record::plain(Bytes::from_static(b"a"))], Lsn(0)))
            .await
            .unwrap();
        assert_eq!(store.revalidate().await, 0);
        fixture.keys.forget_epoch(&scope(), 20_000).await.unwrap();
        assert_eq!(store.revalidate().await, 1);
        assert_eq!(
            store.step(&caller(), read(g.id())).await.unwrap(),
            SegReply::Refused(SegRefusal::Punctured { day: 20_000 })
        );
    }
}
