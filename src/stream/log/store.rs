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
use super::keeper::{Caller, Event, SegReply, SegRequest, Segments, SignedFloor, scope_of};
use super::wire::{self, SealedAccepted, WalEntry};
use crate::stream::durability;

/// Largest frame body accepted on replay.
const MAX_FRAME: u32 = 256 << 20;

/// The segment WAL's format: epoch-sealed records, floor seals.
pub const MAGIC: &[u8; 8] = b"LKSEGW09";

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
    /// The keeper's CA-bound identity (its TLS key): it signs `Fenced`
    /// replies. `None` leaves them unsigned (they then count toward no
    /// fence certificate).
    pub identity: Option<Arc<dyn super::identity::IdentitySigner>>,
    /// Checks a genesis's predecessor (its fence certificate or root basis)
    /// and the floors of dead writers (`keeper::FloorProof`) against the
    /// cell CA. `None` takes only predecessors needing no signature, and
    /// only writer-signed floors.
    pub verifier: Option<Arc<dyn super::identity::IdentityVerifier>>,
    /// Store no record before the keeper's hint is published
    /// ([`SegmentStore::announce`]): set whenever the keeper advertises,
    /// so the cell-wide forget knows of every keeper that may hold a day
    /// (SPEC r4 §2.9).
    pub announce_first: bool,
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
            announce_first: false,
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
            .field("announce_first", &self.announce_first)
            .finish()
    }
}

struct State {
    segments: Segments,
    file: File,
    /// Epochs this keeper sealed records under and has not forgotten.
    used: BTreeSet<(EpochScope, u32)>,
    /// What this incarnation vouches for, as persisted.
    vouch: Vouch,
    /// The manifest entries this process last published, per open day.
    sent: BTreeMap<u32, Vec<(String, SegmentId, journal_contract::next::log::Lsn)>>,
}

/// What a keeper's incarnation vouches for (SPEC r4 §2.9), persisted in
/// `<dir>/epochs.state` beside the WAL and lost with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vouch {
    /// A random id of this incarnation (a WAL started afresh).
    pub incarnation: u64,
    /// The first day this keeper (any incarnation) may have held a record
    /// of; carried over from its previous hint when it restarts empty.
    pub born: u32,
    /// The first day this incarnation vouches for. A keeper that restarted
    /// empty is `unknown` for every day before: it publishes no manifest
    /// of them and never seals under them.
    pub since: u32,
    /// Its hint (with `born` and `since`) was published.
    pub announced: bool,
    /// Days at or below are closed: never sealed under again.
    pub closed: u32,
    /// The manifests of days in `[since, published]` were published.
    pub published: u32,
}

/// `<dir>/epochs.state`: this magic, then incarnation u64, born, since
/// u32, announced u8, closed, published u32, then crc32 of everything
/// before.
const STATE_MAGIC: &[u8; 8] = b"LKEPST01";
const STATE_FILE: &str = "epochs.state";

impl Vouch {
    fn fresh(today: u32) -> io::Result<Self> {
        let mut incarnation = [0; 8];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut incarnation)
            .map_err(|_| io::Error::other("no system randomness"))?;
        Ok(Self {
            incarnation: u64::from_be_bytes(incarnation),
            born: today,
            since: today,
            announced: false,
            closed: today.saturating_sub(1),
            published: today.saturating_sub(1),
        })
    }

    /// The least day this incarnation may seal under: not closed, and one
    /// it vouches for.
    fn floor_day(&self) -> u32 {
        self.since.max(self.closed.saturating_add(1))
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = STATE_MAGIC.to_vec();
        out.extend_from_slice(&self.incarnation.to_be_bytes());
        out.extend_from_slice(&self.born.to_be_bytes());
        out.extend_from_slice(&self.since.to_be_bytes());
        out.push(u8::from(self.announced));
        out.extend_from_slice(&self.closed.to_be_bytes());
        out.extend_from_slice(&self.published.to_be_bytes());
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (body, crc) = bytes.split_at_checked(bytes.len().checked_sub(4)?)?;
        if crc32fast::hash(body).to_be_bytes() != crc || body.len() != 8 + 25 {
            return None;
        }
        let body = body.strip_prefix(STATE_MAGIC)?;
        let incarnation = u64::from_be_bytes(body[..8].try_into().expect("8 bytes"));
        let body = &body[8..];
        let u32_at = |at: usize| u32::from_be_bytes(body[at..at + 4].try_into().expect("4 bytes"));
        Some(Self {
            incarnation,
            born: u32_at(0),
            since: u32_at(4),
            announced: match body[8] {
                0 => false,
                1 => true,
                _ => return None,
            },
            closed: u32_at(9),
            published: u32_at(13),
        })
    }

    /// Writes the state durably: a temporary file, synced, renamed over.
    fn persist(&self, dir: &Path) -> io::Result<()> {
        let temporary = dir.join(format!("{STATE_FILE}.tmp"));
        let mut file = File::create(&temporary)?;
        file.write_all(&self.bytes())?;
        durability::sync_file(&file)?;
        std::fs::rename(&temporary, dir.join(STATE_FILE))?;
        durability::sync_directory(dir)
    }
}

/// One closed day's manifest, ready to publish: `(pool, segment, highest
/// position held of the day)` per segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedDay {
    pub day: u32,
    pub entries: Vec<(String, SegmentId, journal_contract::next::log::Lsn)>,
}

/// Most manifests one [`SegmentStore::close_days`] call returns.
const MANIFESTS_PER_ROUND: u32 = 64;

/// Most `Punctured` answers a sealer steps over before it gives up.
const PUNCTURED_STEPS: u32 = 64;

/// One keeper's segments, durable in `<dir>/segments.wal`.
pub struct SegmentStore {
    state: Mutex<State>,
    dir: std::path::PathBuf,
    announce_first: bool,
    /// The newest day this keeper forgot or learned forgotten (0: none).
    forgotten: AtomicU32,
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
    /// The keeper's first day ([`Vouch::born`]).
    pub born: u32,
    /// The first day this incarnation vouches for ([`Vouch::since`]).
    pub since: u32,
    /// This incarnation's id ([`Vouch::incarnation`]).
    pub incarnation: u64,
    /// The newest day it forgot or learned forgotten (0: none).
    pub forgotten: u32,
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
        if let Some(identity) = &settings.identity {
            segments = segments.with_identity(Arc::clone(identity));
        }
        if let Some(verifier) = &settings.verifier {
            segments = segments.with_verifier(Arc::clone(verifier));
        }
        let fresh = bytes.is_empty();
        if fresh {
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
        let clock_day = day_of(clock());
        // A WAL started afresh is a new incarnation; a state file lost
        // beside a kept WAL vouches for nothing before today either.
        let stored = if fresh {
            None
        } else {
            std::fs::read(dir.join(STATE_FILE)).ok().and_then(|b| Vouch::decode(&b))
        };
        let vouch = match stored {
            Some(vouch) => vouch,
            None => {
                let mut vouch = Vouch::fresh(clock_day.max(max_day))?;
                if !fresh {
                    vouch.since = vouch.since.saturating_add(1);
                    vouch.closed = vouch.since.saturating_sub(1);
                    vouch.published = vouch.since.saturating_sub(1);
                }
                vouch.persist(dir)?;
                vouch
            }
        };
        let day = max_day.max(clock_day).max(vouch.floor_day());
        segments.set_day(day);
        Ok(Self {
            state: Mutex::new(State {
                segments,
                file,
                used,
                vouch,
                sent: BTreeMap::new(),
            }),
            dir: dir.to_path_buf(),
            announce_first: settings.announce_first,
            forgotten: AtomicU32::new(0),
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
        for _ in 0..PUNCTURED_STEPS {
            let day = self.today();
            match self.keys.key(&scope, day).await {
                Ok(key) => return Ok(Some(key)),
                // Forgotten: a slow clock. Step past it; never re-create it.
                Err(EpochKeyError::Punctured) => self.learn_forgotten(day),
                Err(error) => {
                    let floor = self.state.lock().vouch.floor_day();
                    return day
                        .checked_sub(1)
                        .filter(|yesterday| *yesterday >= floor)
                        .and_then(|yesterday| self.keys.sealing_fallback(&scope, yesterday))
                        .map(Some)
                        .ok_or_else(|| sealer_error(error));
                }
            }
        }
        Err(sealer_error(EpochKeyError::Punctured))
    }

    /// Notes that `day` was forgotten: this keeper's day moves past it, so
    /// it never seals under a day older than the newest forgotten one.
    pub fn learn_forgotten(&self, day: u32) {
        self.forgotten.fetch_max(day, Ordering::AcqRel);
        self.day.fetch_max(day.saturating_add(1), Ordering::AcqRel);
    }

    /// What this incarnation vouches for.
    pub fn vouch(&self) -> Vouch {
        self.state.lock().vouch
    }

    /// Before the keeper's first hint of this incarnation is published:
    /// `previous` is the `(incarnation, born)` of the hint already
    /// published under its id, if any. A previous hint of another
    /// incarnation means this one restarted empty (or lost its state): it
    /// keeps the earlier `born` and vouches only from tomorrow. Persisted
    /// before it returns.
    pub fn prepare_announce(&self, previous: Option<(u64, u32)>) -> io::Result<Vouch> {
        let today = self.today();
        let mut state = self.state.lock();
        let mut vouch = state.vouch;
        if vouch.announced {
            return Ok(vouch);
        }
        if let Some((incarnation, born)) = previous
            && incarnation != vouch.incarnation
        {
            vouch.born = vouch.born.min(born);
            vouch.since = vouch.since.max(today.saturating_add(1));
            vouch.closed = vouch.closed.max(vouch.since.saturating_sub(1));
            vouch.published = vouch.published.max(vouch.since.saturating_sub(1));
        }
        if vouch != state.vouch {
            vouch.persist(&self.dir)?;
            state.vouch = vouch;
            self.day.fetch_max(vouch.floor_day(), Ordering::AcqRel);
        }
        Ok(vouch)
    }

    /// The keeper's hint carrying [`SegmentStore::prepare_announce`]'s
    /// answer was published: records may be stored.
    pub fn announced(&self) -> io::Result<()> {
        let mut state = self.state.lock();
        if !state.vouch.announced {
            let mut vouch = state.vouch;
            vouch.announced = true;
            vouch.persist(&self.dir)?;
            state.vouch = vouch;
        }
        Ok(())
    }

    /// Closes every day at least two old (no record is sealed under it
    /// again: neither today's key nor yesterday's rollover fallback),
    /// persisting that first, and returns the manifests of `cell` to
    /// publish: those of the closed days this incarnation vouches for and
    /// has not yet published, and those of its open days that shrank (a
    /// trim or a drop) since they were published by this process.
    pub fn close_days(&self, cell: &str) -> io::Result<Vec<ClosedDay>> {
        let today = self.today();
        let mut state = self.state.lock();
        let target = today.saturating_sub(2);
        if target > state.vouch.closed {
            let mut vouch = state.vouch;
            vouch.closed = target;
            vouch.persist(&self.dir)?;
            state.vouch = vouch;
        }
        let vouch = state.vouch;
        let first = vouch.published.saturating_add(1).max(vouch.since);
        let last = vouch
            .closed
            .min(first.saturating_add(MANIFESTS_PER_ROUND - 1));
        let open: BTreeSet<u32> = state
            .used
            .iter()
            .filter(|(scope, day)| {
                scope.cell == cell && *day >= vouch.since && *day < first
            })
            .map(|(_, day)| *day)
            .collect();
        let mut due = Vec::new();
        for day in open.into_iter().chain(first..=last) {
            if due.len() as u32 == MANIFESTS_PER_ROUND {
                break;
            }
            let entries = state.segments.manifest(cell, day);
            if day < first && state.sent.get(&day) == Some(&entries) {
                continue;
            }
            due.push(ClosedDay { day, entries });
        }
        Ok(due)
    }

    /// The manifest of `day` was published.
    pub fn manifest_published(&self, published: &ClosedDay) -> io::Result<()> {
        let day = published.day;
        let mut state = self.state.lock();
        state.sent.insert(day, published.entries.clone());
        let forgotten: Vec<u32> = state
            .sent
            .keys()
            .copied()
            .filter(|d| !state.used.iter().any(|(_, used)| used == d))
            .collect();
        for d in forgotten.into_iter().filter(|d| *d != day) {
            state.sent.remove(&d);
        }
        if day > state.vouch.published {
            let mut vouch = state.vouch;
            vouch.published = day;
            vouch.persist(&self.dir)?;
            state.vouch = vouch;
        }
        Ok(())
    }

    /// This keeper's coverage facts to publish: the newest floor seal of
    /// each segment (each in the WAL before it is published), compacted:
    /// a floor is kept until every day it covers is forgotten. The days it
    /// covers are those this keeper stored the segment under, and those of
    /// every manifest the caller read that names it (`named`: the caller
    /// reads the manifests of this keeper's open days, none forgotten).
    /// Forgetting is cell-wide (the key home's), so a day this keeper
    /// sealed under is forgotten exactly when it is no longer open here.
    pub fn floors(&self, named: &std::collections::HashSet<SegmentId>) -> Vec<SignedFloor> {
        let state = self.state.lock();
        state
            .segments
            .floors()
            .into_iter()
            .filter(|floor| {
                let scope = scope_of(&floor.genesis);
                named.contains(&floor.genesis.id())
                    || floor
                        .touched
                        .iter()
                        .any(|day| state.used.contains(&(scope.clone(), *day)))
            })
            .collect()
    }

    /// The days of `cell` this keeper sealed under and has not forgotten:
    /// its open days.
    pub fn open_days(&self, cell: &str) -> BTreeSet<u32> {
        self.state
            .lock()
            .used
            .iter()
            .filter(|(scope, _)| scope.cell == cell)
            .map(|(_, day)| *day)
            .collect()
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
        if stores && scope.is_some() {
            if self.announce_first && !state.vouch.announced {
                return Err(io::Error::other("keeper hint not yet published; retry"));
            }
            if sealer
                .as_ref()
                .is_some_and(|key| key.day() < state.vouch.floor_day())
            {
                // Its day closed (a manifest went out) since the key was
                // looked up: retry under a later day.
                return Err(io::Error::other("epoch closed meanwhile; retry"));
            }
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
        let day = self.today();
        let state = self.state.lock();
        EpochReport {
            day,
            oldest: state.segments.oldest_epochs(),
            born: state.vouch.born,
            since: state.vouch.since,
            incarnation: state.vouch.incarnation,
            forgotten: self.forgotten.load(Ordering::Acquire),
        }
    }

    /// Forgets every epoch this keeper sealed under that it no longer
    /// holds, that is at least two days old (so neither today's key nor
    /// yesterday's rollover fallback), and that `released` admits: the
    /// cell-wide coverage rule (`hints::forget_admitted`). Returns the
    /// epochs forgotten.
    pub async fn release_epochs(
        &self,
        released: impl Fn(&EpochScope, u32) -> bool,
    ) -> Vec<(EpochScope, u32)> {
        let candidates: Vec<(EpochScope, u32)> = self
            .forget_candidates()
            .into_iter()
            .filter(|(scope, day)| released(scope, *day))
            .collect();
        let mut forgotten = Vec::new();
        for (scope, day) in candidates {
            if self.keys.forget(&scope, day).await.is_ok() {
                self.state.lock().used.remove(&(scope.clone(), day));
                self.learn_forgotten(day);
                forgotten.push((scope, day));
            }
        }
        forgotten
    }

    /// The epochs [`SegmentStore::release_epochs`] would ask about: sealed
    /// under here, none of it held here, and at least two days old.
    pub fn forget_candidates(&self) -> Vec<(EpochScope, u32)> {
        let today = self.today();
        let state = self.state.lock();
        let oldest = state.segments.oldest_epochs();
        state
            .used
            .iter()
            .filter(|(scope, day)| {
                day.saturating_add(2) <= today && oldest.get(scope).is_none_or(|held| held > day)
            })
            .cloned()
            .collect()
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
                self.learn_forgotten(day);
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
        genesis_on(nonce, [1, 2, 3])
    }

    fn genesis_on(nonce: u128, keepers: [u128; 3]) -> SegmentGenesis {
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
            members: keepers
                .into_iter()
                .map(|k| Member {
                    keeper: KeeperId(k),
                    zone: format!("z{k}"),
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
        announce_first: bool,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                keys: Arc::new(MemoryEpochKeys::new()),
                now: Arc::new(AtomicI64::new(DAY0 + 1)),
                keeper: 1,
                announce_first: false,
            }
        }

        /// The same keeper restarted on an empty disk.
        fn wiped(&self) -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                keys: self.keys.clone(),
                now: self.now.clone(),
                keeper: self.keeper,
                announce_first: self.announce_first,
            }
        }

        /// Another keeper of the same cell with a clock of its own.
        fn peer_with_clock(&self, keeper: u128, now: i64) -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                keys: self.keys.clone(),
                now: Arc::new(AtomicI64::new(now)),
                keeper,
                announce_first: self.announce_first,
            }
        }

        /// Another keeper of the same cell: same key home, same clock.
        fn peer(&self, keeper: u128) -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                keys: self.keys.clone(),
                now: self.now.clone(),
                keeper,
                announce_first: self.announce_first,
            }
        }

        async fn open(&self) -> io::Result<SegmentStore> {
            let now = Arc::clone(&self.now);
            let keys: Arc<dyn EpochKeys> = self.keys.clone();
            let keeper = KeeperId(self.keeper);
            let mut settings = StoreSettings::new(keeper, format!("z{}", self.keeper), 1000);
            settings.capacity = 64;
            settings.expiry_ms = DEFAULT_EXPIRY_MS;
            settings.announce_first = self.announce_first;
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
        create_on(store, genesis(nonce)).await
    }

    async fn create_on(store: &SegmentStore, g: SegmentGenesis) -> (SegmentGenesis, TestWriter) {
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
        let report = store.report();
        assert_eq!((report.day, report.oldest), (20_002, [(scope(), 20_000)].into()));
        assert_eq!((report.born, report.since, report.forgotten), (20_000, 20_000, 0));
        store
            .step(&caller(), writer.append(vec![Record::plain(Bytes::from_static(b"b"))], Lsn(1)))
            .await
            .unwrap();
        // The writer flushed and trimmed (Q20).
        store
            .step(
                &caller(),
                SegRequest::Trim {
                    segment: g.id(),
                    through: Lsn(1),
                    seal: None,
                },
            )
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

    /// Every test keeper's identity, trusted by one verifier.
    fn identities() -> Arc<crate::stream::log::identity::TestIdentities> {
        static IDENTITIES: std::sync::OnceLock<Arc<crate::stream::log::identity::TestIdentities>> =
            std::sync::OnceLock::new();
        Arc::clone(IDENTITIES.get_or_init(|| {
            Arc::new(crate::stream::log::identity::TestIdentities::new())
        }))
    }

    fn advertiser(keeper: u128) -> crate::stream::log::hints::Advertiser {
        crate::stream::log::hints::Advertiser {
            identity: Arc::new(identities().issue(KeeperId(keeper))),
            verifier: identities(),
            cell: "c".into(),
            keeper: KeeperId(keeper),
            zone: format!("z{keeper}"),
            address: String::new(),
            state: crate::stream::log::hints::HintState::Serving,
            ttl_ms: 60_000,
            capacity: 64,
        }
    }

    fn record(bytes: &'static [u8]) -> Vec<Record> {
        vec![Record::plain(Bytes::from_static(bytes))]
    }

    /// How a run of the SPEC r4 §2.9 forget scenario ends.
    #[derive(Clone, Copy)]
    enum Ending {
        /// k3 published its day-0 manifest before it died.
        Published,
        /// k3 died before it published its day-0 manifest.
        DiedUnpublished,
    }

    /// Segment S on {k1, k2, k3} commits position 1 on {k2, k3} on day 0;
    /// k4 sealed under day 0 too and holds none of it any more (the
    /// forgetter). Two days on, the writer trims S through 1 on `trim_on`
    /// only. Then k1 restarts empty, k3 dies and k2 is partitioned past
    /// its hint's expiry. Returns whether k4's round forgot day 0, the key
    /// home, the hint store and k4.
    async fn forget_scenario(
        trim_on: Option<u128>,
        ending: Ending,
    ) -> (
        bool,
        Arc<MemoryEpochKeys>,
        crate::stream::log::hints::MemoryHints,
        SegmentStore,
    ) {
        use crate::stream::log::hints::MemoryHints;
        let mut f1 = Fixture::new();
        f1.announce_first = true;
        let fixtures = [f1.wiped(), f1.peer(2), f1.peer(3), f1.peer(4)];
        let [f1, f2, f3, f4] = fixtures;
        let hints = MemoryHints::new();
        let mut stores = Vec::new();
        for (i, fixture) in [&f1, &f2, &f3, &f4].into_iter().enumerate() {
            let store = fixture.open().await.unwrap();
            assert!(
                advertiser(i as u128 + 1).round(&hints, &store, 0).await.unwrap().is_empty(),
                "announce"
            );
            stores.push(store);
        }
        let [one, two, three, four] = <[SegmentStore; 4]>::try_from(stores).ok().unwrap();
        let mut writers = Vec::new();
        for store in [&one, &two, &three] {
            writers.push(create(store, 1).await);
        }
        for (store, (_, writer)) in [&two, &three].into_iter().zip(writers.iter_mut().skip(1)) {
            store.step(&caller(), writer.append(record(b"p"), Lsn(0))).await.unwrap();
        }
        let (_, mut w4) = create_on(&four, genesis_on(2, [4, 2, 3])).await;
        four.step(&caller(), w4.append(record(b"x"), Lsn(0))).await.unwrap();
        four.step(&caller(), w4.trim()).await.unwrap();

        f1.next_day();
        f1.next_day();
        if let Some(keeper) = trim_on {
            let store = [&one, &two, &three][keeper as usize - 1];
            store
                .step(&caller(), writers[keeper as usize - 1].1.trim())
                .await
                .unwrap();
        }
        // Day 2: k1, k2 (and k3 unless it is already dead) close day 0.
        let now = 1_000;
        let closing: &[(u128, &SegmentStore)] = match ending {
            Ending::Published => &[(1, &one), (2, &two), (3, &three)],
            Ending::DiedUnpublished => &[(1, &one), (2, &two)],
        };
        for (keeper, store) in closing {
            advertiser(*keeper).round(&hints, store, now).await.unwrap();
        }
        // k1 restarts empty: it vouches for nothing before tomorrow.
        drop(one);
        let f1 = f1.wiped();
        let one = f1.open().await.unwrap();
        advertiser(1).round(&hints, &one, now).await.unwrap();
        let vouch = one.vouch();
        assert_eq!((vouch.born, vouch.since), (20_000, 20_003));
        assert_eq!(one.today(), 20_003, "it never seals under a day it cannot vouch for");
        // k3 is dead, k2 partitioned: their hints expire.
        let later = now + 600_000;
        let forgotten = advertiser(4).round(&hints, &four, later).await.unwrap();
        assert_eq!(forgotten.is_empty(), !f1.keys.forgotten(&scope(), 20_000));
        (!forgotten.is_empty(), f1.keys.clone(), hints, four)
    }

    #[tokio::test]
    async fn a_committed_record_held_untrimmed_blocks_the_forget_whatever_is_live() {
        let (forgotten, ..) = forget_scenario(None, Ending::Published).await;
        assert!(!forgotten, "k2 holds position 1 of day 0 untrimmed");
    }

    #[tokio::test]
    async fn a_trim_floor_on_any_one_keeper_covers_the_record() {
        for keeper in [2, 3] {
            let (forgotten, ..) = forget_scenario(Some(keeper), Ending::Published).await;
            assert!(forgotten, "trimmed through 1 on k{keeper}");
        }
    }

    #[tokio::test]
    async fn a_keeper_dead_before_its_manifest_blocks_until_retired() {
        use crate::stream::log::hints::{Retirement, retire};
        let (forgotten, keys, hints, four) = forget_scenario(Some(2), Ending::DiedUnpublished).await;
        assert!(!forgotten, "k3 may hold day 0");
        // Retiring k1's lost incarnation alone is not enough.
        let now = 700_000;
        let retirement = |keeper: u128, through: u32| Retirement {
            keeper: KeeperId(keeper),
            through,
            at_ms: now,
            evidence: format!("k{keeper}: volume deleted"),
        };
        retire(&hints, "c", &retirement(1, 20_002), now).await.unwrap();
        assert!(advertiser(4).round(&hints, &four, now).await.unwrap().is_empty());
        // k3 is retired for good: day 0 goes.
        retire(&hints, "c", &retirement(3, u32::MAX), now).await.unwrap();
        assert_eq!(
            advertiser(4).round(&hints, &four, now).await.unwrap(),
            vec![(scope(), 20_000)]
        );
        assert!(keys.forgotten(&scope(), 20_000));
    }

    #[tokio::test]
    async fn signed_floors_survive_restart_and_drop_and_are_compacted_once_forgotten() {
        use crate::stream::log::hints::{MemoryHints, floors};
        use std::collections::HashSet;
        let fixture = Fixture::new();
        let store = fixture.open().await.unwrap();
        let hints = MemoryHints::new();
        advertiser(1).round(&hints, &store, 0).await.unwrap();
        let (g, mut writer) = create(&store, 1).await;
        store.step(&caller(), writer.append(record(b"a"), Lsn(0))).await.unwrap();
        // A seal not by the writer is refused; the writer's is kept.
        let SegRequest::Trim { seal: Some(seal), .. } = writer.trim() else {
            unreachable!()
        };
        let mut forged = seal;
        forged.signature.0[0] ^= 1;
        assert_eq!(
            store
                .step(
                    &caller(),
                    SegRequest::Trim {
                        segment: g.id(),
                        through: Lsn(1),
                        seal: Some(forged),
                    },
                )
                .await
                .unwrap(),
            SegReply::Refused(SegRefusal::Forged)
        );
        store.step(&caller(), writer.trim()).await.unwrap();
        let none = HashSet::new();
        assert_eq!(store.floors(&none).len(), 1, "day 0 is open: the floor stays");
        drop(store);
        let store = fixture.open().await.unwrap();
        let held = store.floors(&none);
        assert_eq!((held.len(), held[0].seal.clone()), (1, seal.into()), "replayed from the WAL");
        // Fenced and dropped: the tombstone keeps the floor.
        store.step(&caller(), SegRequest::Fence { segment: g.id() }).await.unwrap();
        store.step(&caller(), SegRequest::Drop { segment: g.id() }).await.unwrap();
        assert_eq!(store.floors(&none).len(), 1);
        advertiser(1).round(&hints, &store, 0).await.unwrap();
        assert_eq!(floors(&hints, "c").await.unwrap()[0].floors.len(), 1);
        // Day 0 forgotten: compacted, unless an open manifest names it.
        fixture.next_day();
        fixture.next_day();
        assert_eq!(advertiser(1).round(&hints, &store, 0).await.unwrap(), vec![(scope(), 20_000)]);
        assert!(store.floors(&none).is_empty());
        assert_eq!(store.floors(&[g.id()].into()).len(), 1);
        advertiser(1).round(&hints, &store, 0).await.unwrap();
        assert!(floors(&hints, "c").await.unwrap()[0].floors.is_empty());
    }

    #[tokio::test]
    async fn a_slow_clock_never_seals_under_a_forgotten_day() {
        use crate::stream::log::hints::MemoryHints;
        let fast = Fixture::new();
        let one = fast.open().await.unwrap();
        let hints = MemoryHints::new();
        advertiser(1).round(&hints, &one, 0).await.unwrap();
        let (_, mut w1) = create(&one, 1).await;
        one.step(&caller(), w1.append(record(b"a"), Lsn(0))).await.unwrap();
        one.step(&caller(), w1.trim()).await.unwrap();
        fast.next_day();
        fast.next_day();
        assert_eq!(advertiser(1).round(&hints, &one, 0).await.unwrap(), vec![(scope(), 20_000)]);
        assert_eq!(one.report().forgotten, 20_000);
        // Its next round tells the cell.
        advertiser(1).round(&hints, &one, 0).await.unwrap();

        // k2's clock is two days slow. Through the hints, it learns day
        // 20 000 is forgotten before it stores anything.
        let slow = fast.peer_with_clock(2, DAY0 + 1);
        let two = slow.open().await.unwrap();
        assert_eq!(two.today(), 20_000);
        advertiser(2).round(&hints, &two, 0).await.unwrap();
        assert_eq!(two.today(), 20_001);
        let (_, mut w2) = create(&two, 1).await;
        two.step(&caller(), w2.append(record(b"b"), Lsn(0))).await.unwrap();
        assert_eq!(two.oldest_epoch_held(&scope()), Some(20_001));

        // k3, as slow and without a round: the key home answers Punctured
        // for its day, and it steps past without re-creating the key.
        let three = fast.peer_with_clock(3, DAY0 + 1).open().await.unwrap();
        let (_, mut w3) = create(&three, 1).await;
        three.step(&caller(), w3.append(record(b"c"), Lsn(0))).await.unwrap();
        assert_eq!(three.oldest_epoch_held(&scope()), Some(20_001));
        assert!(fast.keys.forgotten(&scope(), 20_000), "never re-created");
    }

    #[tokio::test]
    async fn an_announcing_keeper_stores_nothing_before_its_hint_and_keeps_its_vouch() {
        use crate::stream::log::hints::MemoryHints;
        let mut fixture = Fixture::new();
        fixture.announce_first = true;
        let store = fixture.open().await.unwrap();
        let (_, mut writer) = create(&store, 1).await;
        let append = writer.append(record(b"a"), Lsn(0));
        assert!(store.step(&caller(), append.clone()).await.is_err(), "no hint yet");
        let hints = MemoryHints::new();
        advertiser(1).round(&hints, &store, 0).await.unwrap();
        store.step(&caller(), append).await.unwrap();
        let vouch = store.vouch();
        assert!(vouch.announced);
        assert_eq!((vouch.born, vouch.since), (20_000, 20_000));
        // A plain restart keeps the incarnation and what it vouches for.
        drop(store);
        let again = fixture.open().await.unwrap();
        assert_eq!(again.vouch(), vouch);
        // Days close two days on, and their manifests go out once.
        fixture.next_day();
        fixture.next_day();
        advertiser(1).round(&hints, &again, 0).await.unwrap();
        let published = crate::stream::log::hints::manifests(&hints, "c", 20_000).await.unwrap();
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].entries.len(), 1);
        assert_eq!(published[0].entries[0].held, Lsn(1));
        assert_eq!(again.vouch().closed, 20_000);
        assert_eq!(again.vouch().published, 20_000);
        // The closed day is never sealed under again, even by a clock
        // that went back.
        fixture.now.store(DAY0 + 1, Ordering::SeqCst);
        drop(again);
        assert_eq!(fixture.open().await.unwrap().today(), 20_001);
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
