//! Keeper hints (SPEC r4 §5.1, §5.4): each keeper advertises itself at
//! `keeper/<cell>/<zone>/<ring>/<keeper>`, and nothing else lists keepers.
//! There is no central roster.
//!
//! A hint is liveness only (T9): a node chooses a new segment's members
//! from hints by rendezvous hashing ([`KeeperSet::choose`]); a stale hint
//! naming a dead keeper costs a failed genesis and a fall-over to the next
//! candidate of that zone, never safety. Keepers still refuse a genesis
//! without three distinct zones, by their own certificates.
//!
//! A hint also carries the keeper's **epoch report** (SPEC r4 §2.9): its
//! day, the oldest epoch it holds per pool, the first day it (any
//! incarnation) may have held a record of (`born`), the first day this
//! incarnation vouches for (`since`), and the newest day it knows
//! forgotten.
//!
//! **Forgetting an epoch is gated on coverage, not liveness.** Beside its
//! hint a keeper publishes, under the same `keeper/<cell>/` prefix:
//! - a [`DayManifest`] per closed day: for each segment, the highest
//!   position it holds of that day;
//! - its [`TrimFloors`]: each segment's trim floor and each segment
//!   dropped while it held records (facts about the segment's history: a
//!   writer trims only to a durable root whose Announce is committed);
//!
//! and an operator may publish a [`Retirement`] for a keeper whose disk is
//! gone. A day's key is deleted only when [`forget_admitted`] holds. A
//! keeper that restarted empty vouches for nothing before it restarted, so
//! a day it may have held waits for its old manifest or its retirement.

use std::collections::{BTreeMap, HashMap, HashSet};


use journal_contract::BoxFuture;
use journal_contract::next::log::{KeeperId, LOG_FORMAT, Lsn, Member, SegmentId};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use super::KeeperSet;
use super::epoch::EpochScope;
use super::register::RegisterError;
use super::rules;
use super::store::{EpochReport, SegmentStore};

/// Whether a keeper takes new segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintState {
    Serving,
    /// Takes no new segment; its writers self-seal elsewhere, paced.
    Draining,
}

/// One keeper's self-advertised record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperHint {
    pub keeper: KeeperId,
    /// The zone its certificate names.
    pub zone: String,
    /// `host:port` of its segment wire.
    pub address: String,
    /// Its fence key: the Ed25519 public key it signs fence replies with.
    /// A genesis naming the keeper records it as `Member.key`.
    pub fence_key: [u8; 32],
    /// Genesis formats it reads.
    pub formats: Vec<u16>,
    pub state: HintState,
    /// The writer's wall clock, ms since the Unix epoch, past which a
    /// reader ignores the hint.
    pub expires_at_ms: u64,
    /// Live segments it can still take (`Full` at zero).
    pub free: u64,
    /// The keeper's current epoch.
    pub day: u32,
    /// The oldest epoch it holds per pool of this cell; a pool absent holds
    /// nothing.
    pub epochs: BTreeMap<String, u32>,
    /// The first day this keeper, in any incarnation, may have held a
    /// record of.
    pub born: u32,
    /// The first day this incarnation vouches for: before it the keeper is
    /// `unknown`, never `none`.
    pub since: u32,
    /// This incarnation's random id (a WAL started afresh).
    pub incarnation: u64,
    /// The newest day it forgot or learned forgotten (0: none). Every
    /// keeper reading it seals under a later day.
    pub forgotten: u32,
}

const TAG: &[u8] = b"logkeeper/keeper-hint/v3\0";

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(&s.as_bytes()[..s.len().min(usize::from(u16::MAX))]);
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.take(16)?.try_into().ok()?))
    }
    fn str(&mut self) -> Option<String> {
        let len = usize::from(self.u16()?);
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

impl KeeperHint {
    /// The hint a keeper publishes from its store's epoch report.
    #[allow(clippy::too_many_arguments)]
    pub fn of(
        keeper: KeeperId,
        zone: impl Into<String>,
        address: impl Into<String>,
        fence_key: [u8; 32],
        cell: &str,
        state: HintState,
        expires_at_ms: u64,
        free: u64,
        report: &EpochReport,
    ) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            address: address.into(),
            fence_key,
            formats: vec![LOG_FORMAT],
            state,
            expires_at_ms,
            free,
            day: report.day,
            epochs: report
                .oldest
                .iter()
                .filter(|(scope, _)| scope.cell == cell)
                .map(|(scope, day)| (scope.pool.clone(), *day))
                .collect(),
            born: report.born,
            since: report.since,
            incarnation: report.incarnation,
            forgotten: report.forgotten,
        }
    }

    /// Canonical bytes: the tag, keeper u128, zone, address, fence key 32
    /// bytes, formats
    /// (u16 count, u16 each), state u8, expiry u64, free u64, day u32,
    /// epochs (u16 count, then pool and day u32 each), born u32, since
    /// u32, incarnation u64, forgotten u32. Strings are u16 length and
    /// UTF-8.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        put_str(&mut out, &self.zone);
        put_str(&mut out, &self.address);
        out.extend_from_slice(&self.fence_key);
        out.extend_from_slice(&u16::try_from(self.formats.len()).unwrap_or(0).to_be_bytes());
        for format in &self.formats {
            out.extend_from_slice(&format.to_be_bytes());
        }
        out.push(match self.state {
            HintState::Serving => 0,
            HintState::Draining => 1,
        });
        out.extend_from_slice(&self.expires_at_ms.to_be_bytes());
        out.extend_from_slice(&self.free.to_be_bytes());
        out.extend_from_slice(&self.day.to_be_bytes());
        out.extend_from_slice(&u16::try_from(self.epochs.len()).unwrap_or(0).to_be_bytes());
        for (pool, day) in &self.epochs {
            put_str(&mut out, pool);
            out.extend_from_slice(&day.to_be_bytes());
        }
        out.extend_from_slice(&self.born.to_be_bytes());
        out.extend_from_slice(&self.since.to_be_bytes());
        out.extend_from_slice(&self.incarnation.to_be_bytes());
        out.extend_from_slice(&self.forgotten.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = In(bytes.strip_prefix(TAG)?);
        let keeper = KeeperId(input.u128()?);
        let zone = input.str()?;
        let address = input.str()?;
        let fence_key = input.take(32)?.try_into().ok()?;
        let formats = (0..input.u16()?)
            .map(|_| input.u16())
            .collect::<Option<Vec<_>>>()?;
        let state = match input.take(1)?[0] {
            0 => HintState::Serving,
            1 => HintState::Draining,
            _ => return None,
        };
        let expires_at_ms = input.u64()?;
        let free = input.u64()?;
        let day = input.u32()?;
        let epochs = (0..input.u16()?)
            .map(|_| Some((input.str()?, input.u32()?)))
            .collect::<Option<BTreeMap<_, _>>>()?;
        let born = input.u32()?;
        let since = input.u32()?;
        let incarnation = input.u64()?;
        let forgotten = input.u32()?;
        input.0.is_empty().then_some(Self {
            keeper,
            zone,
            address,
            fence_key,
            formats,
            state,
            expires_at_ms,
            free,
            day,
            epochs,
            born,
            since,
            incarnation,
            forgotten,
        })
    }

    /// Not expired by the reader's clock.
    pub fn live(&self, now_ms: u64) -> bool {
        self.expires_at_ms > now_ms
    }

    /// May take a new segment: live, serving, not full, reads our format.
    pub fn eligible(&self, now_ms: u64) -> bool {
        self.live(now_ms)
            && self.state == HintState::Serving
            && self.free > 0
            && self.formats.contains(&LOG_FORMAT)
    }
}

/// `hex(SHA-256(keeper))[..2]`: spreads a cell's hints over prefixes.
fn ring(keeper: KeeperId) -> String {
    format!("{:02x}", Sha256::digest(keeper.0.to_be_bytes())[0])
}

/// Names under `keeper/<cell>/` that are not zones: the forget's objects.
pub const RESERVED: [&str; 3] = ["manifest", "floors", "retire"];

/// The prefix of every keeper hint of `cell` (and of the forget's objects,
/// under the [`RESERVED`] names).
pub fn hint_prefix(cell: &str) -> String {
    format!("keeper/{cell}/")
}

/// `keeper/<cell>/<zone>/<ring>/<keeper:032x>`.
pub fn hint_key(cell: &str, hint: &KeeperHint) -> String {
    format!(
        "keeper/{cell}/{}/{}/{:032x}",
        hint.zone,
        ring(hint.keeper),
        hint.keeper.0
    )
}

/// Whether `key` (under `keeper/<cell>/`) is a hint's, not under a
/// [`RESERVED`] name.
fn is_hint_key(cell: &str, key: &str) -> bool {
    key.strip_prefix(&hint_prefix(cell))
        .and_then(|rest| rest.split('/').next())
        .is_some_and(|zone| !RESERVED.contains(&zone))
}

/// Objects listed under a prefix: `(key, bytes)` in key order.
pub type Objects = Vec<(String, Vec<u8>)>;

/// Where keepers publish hints and the forget's objects, and nodes list
/// hints: plain puts and listings, no conditional writes.
pub trait HintStore: Send + Sync {
    /// Writes `bytes` at `key`, replacing what was there.
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>>;

    /// Every object under `prefix`, in key order.
    fn get_prefix<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Objects, RegisterError>>;

    /// Every hint of `cell` that decodes, live or not (none of the
    /// [`RESERVED`] objects).
    fn list<'a>(&'a self, cell: &'a str) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>>;

    /// Writes `hint` at its key, replacing the keeper's previous one.
    fn publish<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        self.put(hint_key(cell, hint), hint.bytes())
    }
}

/// In-memory hints, for tests.
#[derive(Default)]
pub struct MemoryHints {
    hints: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryHints {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deletes `key`, as an operator (or a lost bucket object) would.
    pub fn delete(&self, key: &str) {
        self.hints.lock().remove(key);
    }
}

impl HintStore for MemoryHints {
    fn put<'a>(&'a self, key: String, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), RegisterError>> {
        Box::pin(async move {
            self.hints.lock().insert(key, bytes);
            Ok(())
        })
    }

    fn get_prefix<'a>(
        &'a self,
        prefix: String,
    ) -> BoxFuture<'a, Result<Objects, RegisterError>> {
        Box::pin(async move {
            Ok(self
                .hints
                .lock()
                .range(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
                .map(|(key, bytes)| (key.clone(), bytes.clone()))
                .collect())
        })
    }

    fn list<'a>(&'a self, cell: &'a str) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>> {
        Box::pin(async move {
            Ok(self
                .get_prefix(hint_prefix(cell))
                .await?
                .into_iter()
                .filter(|(key, _)| is_hint_key(cell, key))
                .filter_map(|(_, bytes)| KeeperHint::decode(&bytes))
                .collect())
        })
    }
}

/// The keepers a node may place new segments on: the eligible hints.
pub fn keeper_set(hints: &[KeeperHint], now_ms: u64) -> KeeperSet {
    KeeperSet::new(
        hints
            .iter()
            .filter(|hint| hint.eligible(now_ms))
            .map(|hint| Member {
                keeper: hint.keeper,
                zone: hint.zone.clone(),
                key: hint.fence_key,
            })
            .collect(),
    )
}

/// One manifest entry: of `segment` (in `pool`), the highest position the
/// keeper holds of the manifest's day.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ManifestEntry {
    pub pool: String,
    pub segment: SegmentId,
    pub held: Lsn,
}

/// What one keeper held of one closed day, for every pool of the cell
/// (SPEC r4 §2.9). Published once the day is closed (no record is sealed
/// under it again); republished only smaller (records trimmed or dropped
/// since). A keeper never publishes one for a day before its `since`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayManifest {
    pub keeper: KeeperId,
    pub day: u32,
    pub entries: Vec<ManifestEntry>,
}

const MANIFEST_TAG: &[u8] = b"logkeeper/day-manifest/v1\0";

impl DayManifest {
    /// The tag, keeper u128, day u32, then a u32 count of entries, each
    /// pool (u16 length, UTF-8), segment u128 and held position u64.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = MANIFEST_TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        out.extend_from_slice(&self.day.to_be_bytes());
        out.extend_from_slice(&u32::try_from(self.entries.len()).unwrap_or(0).to_be_bytes());
        for entry in &self.entries {
            put_str(&mut out, &entry.pool);
            out.extend_from_slice(&entry.segment.0.to_be_bytes());
            out.extend_from_slice(&entry.held.0.to_be_bytes());
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = In(bytes.strip_prefix(MANIFEST_TAG)?);
        let keeper = KeeperId(input.u128()?);
        let day = input.u32()?;
        let entries = (0..input.u32()?)
            .map(|_| {
                Some(ManifestEntry {
                    pool: input.str()?,
                    segment: SegmentId(input.u128()?),
                    held: Lsn(input.u64()?),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        input.0.is_empty().then_some(Self {
            keeper,
            day,
            entries,
        })
    }

    /// `keeper/<cell>/manifest/<day:010>/<keeper:032x>`.
    pub fn key(&self, cell: &str) -> String {
        format!("{}{:032x}", manifest_prefix(cell, self.day), self.keeper.0)
    }
}

/// The prefix of every manifest of `day`.
pub fn manifest_prefix(cell: &str, day: u32) -> String {
    format!("keeper/{cell}/manifest/{day:010}/")
}

/// One keeper's coverage facts (SPEC r4 §2.9): each segment's trim floor
/// and each segment dropped while it held records, from its WAL. A trim
/// floor is a fact about the segment's history (the writer trims only to a
/// durable root whose Announce is committed), so any keeper's floor covers
/// every keeper's copy at or below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrimFloors {
    pub keeper: KeeperId,
    /// `(segment, trimmed through)`.
    pub trimmed: Vec<(SegmentId, Lsn)>,
    pub dropped: Vec<SegmentId>,
}

const FLOORS_TAG: &[u8] = b"logkeeper/trim-floors/v1\0";

impl TrimFloors {
    /// The tag, keeper u128, a u32 count of trimmed segments (segment u128,
    /// through u64 each), a u32 count of dropped segments (segment u128
    /// each).
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = FLOORS_TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        out.extend_from_slice(&u32::try_from(self.trimmed.len()).unwrap_or(0).to_be_bytes());
        for (segment, through) in &self.trimmed {
            out.extend_from_slice(&segment.0.to_be_bytes());
            out.extend_from_slice(&through.0.to_be_bytes());
        }
        out.extend_from_slice(&u32::try_from(self.dropped.len()).unwrap_or(0).to_be_bytes());
        for segment in &self.dropped {
            out.extend_from_slice(&segment.0.to_be_bytes());
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = In(bytes.strip_prefix(FLOORS_TAG)?);
        let keeper = KeeperId(input.u128()?);
        let trimmed = (0..input.u32()?)
            .map(|_| Some((SegmentId(input.u128()?), Lsn(input.u64()?))))
            .collect::<Option<Vec<_>>>()?;
        let dropped = (0..input.u32()?)
            .map(|_| Some(SegmentId(input.u128()?)))
            .collect::<Option<Vec<_>>>()?;
        input.0.is_empty().then_some(Self {
            keeper,
            trimmed,
            dropped,
        })
    }

    /// `keeper/<cell>/floors/<keeper:032x>`.
    pub fn key(&self, cell: &str) -> String {
        format!("keeper/{cell}/floors/{:032x}", self.keeper.0)
    }
}

/// An operator's record that a keeper's disk is gone (SPEC r4 §2.9): its
/// copies of every day at or below `through` no longer exist, so its
/// missing manifests of those days no longer block a forget and its
/// published ones no longer need covering. `through` is the day before
/// the keeper restarted empty, or `u32::MAX` for a keeper gone for good.
/// Void while the keeper's hint is live and vouches for a day at or below
/// `through`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retirement {
    pub keeper: KeeperId,
    pub through: u32,
    /// The operator's wall clock, ms since the Unix epoch.
    pub at_ms: u64,
    /// The disk-loss evidence: a ticket, a provider event, a note.
    pub evidence: String,
}

const RETIRE_TAG: &[u8] = b"logkeeper/keeper-retire/v1\0";

impl Retirement {
    /// The tag, keeper u128, through u32, at_ms u64, evidence (u16
    /// length, UTF-8).
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = RETIRE_TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        out.extend_from_slice(&self.through.to_be_bytes());
        out.extend_from_slice(&self.at_ms.to_be_bytes());
        put_str(&mut out, &self.evidence);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = In(bytes.strip_prefix(RETIRE_TAG)?);
        let keeper = KeeperId(input.u128()?);
        let through = input.u32()?;
        let at_ms = input.u64()?;
        let evidence = input.str()?;
        (input.0.is_empty() && !evidence.is_empty()).then_some(Self {
            keeper,
            through,
            at_ms,
            evidence,
        })
    }

    /// `keeper/<cell>/retire/<keeper:032x>`.
    pub fn key(&self, cell: &str) -> String {
        format!("keeper/{cell}/retire/{:032x}", self.keeper.0)
    }
}

/// Why [`retire`] refused.
#[derive(Debug)]
pub enum RetireError {
    /// No evidence was given.
    NoEvidence,
    /// The keeper's hint is live and vouches for a day at or below
    /// `through`: its disk is not gone.
    Live { since: u32 },
    Store(RegisterError),
}

impl std::fmt::Display for RetireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoEvidence => f.write_str("a retirement needs disk-loss evidence"),
            Self::Live { since } => write!(
                f,
                "the keeper's hint is live and vouches from day {since}: retire only through {}",
                since.saturating_sub(1)
            ),
            Self::Store(error) => write!(f, "{error:?}"),
        }
    }
}

impl std::error::Error for RetireError {}

/// The operator path for a keeper whose disk is gone: publishes `record`
/// under `keeper/<cell>/retire/`, replacing an earlier one. Refused
/// without evidence, or while the keeper's live hint vouches for a day at
/// or below `through`.
pub async fn retire(
    store: &dyn HintStore,
    cell: &str,
    record: &Retirement,
    now_ms: u64,
) -> Result<(), RetireError> {
    if record.evidence.trim().is_empty() {
        return Err(RetireError::NoEvidence);
    }
    let hints = store.list(cell).await.map_err(RetireError::Store)?;
    if let Some(hint) = hints
        .iter()
        .find(|h| h.keeper == record.keeper && h.live(now_ms) && h.since <= record.through)
    {
        return Err(RetireError::Live { since: hint.since });
    }
    store
        .put(record.key(cell), record.bytes())
        .await
        .map_err(RetireError::Store)
}

/// Every manifest of `day` in `cell`.
pub async fn manifests(
    store: &dyn HintStore,
    cell: &str,
    day: u32,
) -> Result<Vec<DayManifest>, RegisterError> {
    Ok(store
        .get_prefix(manifest_prefix(cell, day))
        .await?
        .into_iter()
        .filter_map(|(_, bytes)| DayManifest::decode(&bytes))
        .filter(|manifest| manifest.day == day)
        .collect())
}

/// Every keeper's trim floors in `cell`.
pub async fn floors(store: &dyn HintStore, cell: &str) -> Result<Vec<TrimFloors>, RegisterError> {
    Ok(store
        .get_prefix(format!("keeper/{cell}/floors/"))
        .await?
        .into_iter()
        .filter_map(|(_, bytes)| TrimFloors::decode(&bytes))
        .collect())
}

/// Every retirement in `cell`.
pub async fn retirements(
    store: &dyn HintStore,
    cell: &str,
) -> Result<Vec<Retirement>, RegisterError> {
    Ok(store
        .get_prefix(format!("keeper/{cell}/retire/"))
        .await?
        .into_iter()
        .filter_map(|(_, bytes)| Retirement::decode(&bytes))
        .collect())
}

/// What the forget gate reads of a cell for one day.
#[derive(Clone, Copy, Debug)]
pub struct ForgetView<'a> {
    /// Every hint of the cell, live or not: hints are never deleted, so
    /// they name every keeper that ever advertised.
    pub hints: &'a [KeeperHint],
    /// Every published manifest of the day.
    pub manifests: &'a [DayManifest],
    pub floors: &'a [TrimFloors],
    pub retirements: &'a [Retirement],
    /// The reader's wall clock, ms since the Unix epoch.
    pub now_ms: u64,
}

impl ForgetView<'_> {
    /// Whether `keeper`'s copies of `day` are retired: a retirement
    /// through `day` or later, not voided by a live hint vouching for a
    /// day it names.
    fn retired(&self, keeper: KeeperId, day: u32) -> bool {
        self.retirements
            .iter()
            .any(|r| r.keeper == keeper && r.through >= day)
            && !self.hints.iter().any(|h| {
                h.keeper == keeper
                    && h.live(self.now_ms)
                    && self
                        .retirements
                        .iter()
                        .any(|r| r.keeper == keeper && h.since <= r.through)
            })
    }
}

/// **The forget gate** (SPEC r4 §2.9, K8: forget only when a coverage
/// manifest exists). The key of `(scope, day)` may be deleted only when:
///
/// 1. every keeper that may have held a record of `day` (every keeper with
///    a hint, live or expired, whose `born` is at or before `day`) has
///    published its manifest of `day`, or is retired through `day`;
/// 2. every entry `(segment, p)` of `scope.pool` in those manifests (of
///    keepers not retired through `day`) is covered: some keeper published
///    the segment trimmed through `p` or later, or dropped;
///
/// and some hint exists. The two-day margin (no keeper seals under a
/// closed day) is the caller's ([`SegmentStore::release_epochs`]), and a
/// manifest exists only once its keeper closed the day. Liveness plays no
/// part: an expired hint blocks like a live one, and a keeper that
/// restarted empty vouches for nothing before its `since`.
pub fn forget_admitted(view: &ForgetView<'_>, scope: &EpochScope, day: u32) -> bool {
    let some_hint = !view.hints.is_empty();
    let published: HashSet<KeeperId> = view.manifests.iter().map(|m| m.keeper).collect();
    let all_accounted = some_hint
        && view.hints.iter().all(|hint| {
            rules::keeper_accounted(
                hint.born,
                day,
                published.contains(&hint.keeper),
                view.retired(hint.keeper, day),
            )
        });
    if !all_accounted {
        return rules::forget_admitted(some_hint, all_accounted, false);
    }
    let mut trimmed: HashMap<SegmentId, Lsn> = HashMap::new();
    let mut dropped: HashSet<SegmentId> = HashSet::new();
    for floors in view.floors {
        for (segment, through) in &floors.trimmed {
            let floor = trimmed.entry(*segment).or_insert(*through);
            *floor = (*floor).max(*through);
        }
        dropped.extend(floors.dropped.iter().copied());
    }
    let all_covered = view
        .manifests
        .iter()
        .filter(|manifest| manifest.day == day && !view.retired(manifest.keeper, day))
        .flat_map(|manifest| &manifest.entries)
        .filter(|entry| entry.pool == scope.pool)
        .all(|entry| {
            rules::entry_covered(
                dropped.contains(&entry.segment),
                trimmed.get(&entry.segment).map(|floor| floor.0),
                entry.held.0,
            )
        });
    rules::forget_admitted(some_hint, all_accounted, all_covered)
}

/// A keeper's advertising round (SPEC r4 §2.9, §5.4).
#[derive(Clone, Debug)]
pub struct Advertiser {
    pub cell: String,
    pub keeper: KeeperId,
    pub zone: String,
    pub address: String,
    /// The keeper's fence public key.
    pub fence_key: [u8; 32],
    pub state: HintState,
    /// How long a hint stays live; republish well within it.
    pub ttl_ms: u64,
    /// The store's capacity, for `free`.
    pub capacity: usize,
}

fn failed(error: std::io::Error) -> RegisterError {
    RegisterError::Failed(error.to_string())
}

impl Advertiser {
    /// One round at `now_ms` (wall clock):
    /// 1. list the cell's hints; step past the newest day any reports
    ///    forgotten; before this incarnation's first hint, carry `born`
    ///    over from a previous incarnation's hint (and vouch only from
    ///    tomorrow if there was one);
    /// 2. close the days at least two old and publish their manifests,
    ///    then this keeper's trim floors, then its hint (after which the
    ///    store may hold records);
    /// 3. for each epoch this keeper sealed under and no longer holds, read
    ///    the day's manifests, every floor and retirement, and forget it
    ///    when [`forget_admitted`] holds.
    ///
    /// Returns the epochs forgotten.
    pub async fn round(
        &self,
        hints: &dyn HintStore,
        store: &SegmentStore,
        now_ms: u64,
    ) -> Result<Vec<(EpochScope, u32)>, RegisterError> {
        let mut listed = hints.list(&self.cell).await?;
        if let Some(day) = listed.iter().map(|h| h.forgotten).max().filter(|d| *d > 0) {
            store.learn_forgotten(day);
        }
        let vouch = store.vouch();
        if !vouch.announced {
            let mine: Vec<&KeeperHint> = listed.iter().filter(|h| h.keeper == self.keeper).collect();
            let previous = mine
                .iter()
                .find(|h| h.incarnation != vouch.incarnation)
                .or(mine.first())
                .map(|h| (h.incarnation, h.born));
            store.prepare_announce(previous).map_err(failed)?;
        }
        for closed in store.close_days(&self.cell).map_err(failed)? {
            let manifest = DayManifest {
                keeper: self.keeper,
                day: closed.day,
                entries: closed
                    .entries
                    .into_iter()
                    .map(|(pool, segment, held)| ManifestEntry {
                        pool,
                        segment,
                        held,
                    })
                    .collect(),
            };
            hints.put(manifest.key(&self.cell), manifest.bytes()).await?;
            store.manifest_published(closed.day).map_err(failed)?;
        }
        let (trimmed, dropped) = store.floors();
        let own = TrimFloors {
            keeper: self.keeper,
            trimmed,
            dropped,
        };
        hints.put(own.key(&self.cell), own.bytes()).await?;
        let hint = KeeperHint::of(
            self.keeper,
            self.zone.clone(),
            self.address.clone(),
            self.fence_key,
            &self.cell,
            self.state,
            now_ms.saturating_add(self.ttl_ms),
            self.capacity.saturating_sub(store.live()) as u64,
            &store.report(),
        );
        hints.publish(&self.cell, &hint).await?;
        store.announced().map_err(failed)?;

        let candidates: Vec<(EpochScope, u32)> = store
            .forget_candidates()
            .into_iter()
            .filter(|(scope, _)| scope.cell == self.cell)
            .collect();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        listed.retain(|h| hint_key(&self.cell, h) != hint_key(&self.cell, &hint));
        listed.push(hint);
        let floors = floors(hints, &self.cell).await?;
        let retirements = retirements(hints, &self.cell).await?;
        let mut by_day: BTreeMap<u32, Vec<DayManifest>> = BTreeMap::new();
        for (_, day) in &candidates {
            if !by_day.contains_key(day) {
                by_day.insert(*day, manifests(hints, &self.cell, *day).await?);
            }
        }
        Ok(store
            .release_epochs(|scope, day| {
                scope.cell == self.cell
                    && by_day.get(&day).is_some_and(|manifests| {
                        forget_admitted(
                            &ForgetView {
                                hints: &listed,
                                manifests,
                                floors: &floors,
                                retirements: &retirements,
                                now_ms,
                            },
                            scope,
                            day,
                        )
                    })
            })
            .await)
    }
}

#[cfg(feature = "s3")]
pub use s3::S3Hints;

#[cfg(feature = "s3")]
mod s3 {
    //! Hints in the cell's bucket under `keeper/<cell>/`: a plain put by
    //! the keeper, a listing by nodes.

    use aws_sdk_s3::Client;
    use aws_sdk_s3::primitives::ByteStream;
    use journal_contract::BoxFuture;

    use super::{HintStore, KeeperHint, Objects, hint_prefix, is_hint_key};
    use crate::stream::log::register::RegisterError;

    #[derive(Clone, Debug)]
    pub struct S3Hints {
        client: Client,
        bucket: String,
    }

    impl S3Hints {
        pub fn new(client: Client, bucket: impl Into<String>) -> Self {
            Self {
                client,
                bucket: bucket.into(),
            }
        }

        pub async fn from_env(bucket: impl Into<String>) -> Self {
            let config = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
            Self::new(Client::new(&config), bucket)
        }
    }

    fn failed(error: impl std::fmt::Display) -> RegisterError {
        let text = error.to_string();
        if text.contains("SlowDown") || text.contains("503") {
            RegisterError::Busy
        } else {
            RegisterError::Failed(text)
        }
    }

    impl S3Hints {
        /// The keys under `prefix`, with `/` as a delimiter when `folders`:
        /// then the common prefixes too.
        async fn keys(
            &self,
            prefix: &str,
            folders: bool,
        ) -> Result<(Vec<String>, Vec<String>), RegisterError> {
            let mut keys = Vec::new();
            let mut common = Vec::new();
            let mut request = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(prefix);
            if folders {
                request = request.delimiter("/");
            }
            let mut pages = request.into_paginator().send();
            while let Some(page) = pages.next().await {
                let page = page.map_err(failed)?;
                keys.extend(page.contents().iter().filter_map(|o| o.key().map(str::to_owned)));
                common.extend(
                    page.common_prefixes()
                        .iter()
                        .filter_map(|p| p.prefix().map(str::to_owned)),
                );
            }
            Ok((keys, common))
        }

        async fn get(&self, key: &str) -> Result<Vec<u8>, RegisterError> {
            let output = self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(key)
                .send()
                .await
                .map_err(failed)?;
            Ok(output.body.collect().await.map_err(failed)?.into_bytes().to_vec())
        }
    }

    impl HintStore for S3Hints {
        fn put<'a>(
            &'a self,
            key: String,
            bytes: Vec<u8>,
        ) -> BoxFuture<'a, Result<(), RegisterError>> {
            Box::pin(async move {
                self.client
                    .put_object()
                    .bucket(&self.bucket)
                    .key(key)
                    .body(ByteStream::from(bytes))
                    .send()
                    .await
                    .map(|_| ())
                    .map_err(failed)
            })
        }

        fn get_prefix<'a>(
            &'a self,
            prefix: String,
        ) -> BoxFuture<'a, Result<Objects, RegisterError>> {
            Box::pin(async move {
                let (mut keys, _) = self.keys(&prefix, false).await?;
                keys.sort();
                let mut out = Vec::with_capacity(keys.len());
                for key in keys {
                    let bytes = self.get(&key).await?;
                    out.push((key, bytes));
                }
                Ok(out)
            })
        }

        /// Lists the zones under `keeper/<cell>/` (skipping the
        /// [`RESERVED`](super::RESERVED) names), then the hints of each.
        fn list<'a>(
            &'a self,
            cell: &'a str,
        ) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>> {
            Box::pin(async move {
                let (_, zones) = self.keys(&hint_prefix(cell), true).await?;
                let mut hints = Vec::new();
                for zone in zones {
                    if !is_hint_key(cell, &zone) {
                        continue;
                    }
                    let (keys, _) = self.keys(&zone, false).await?;
                    for key in keys {
                        if let Some(hint) = KeeperHint::decode(&self.get(&key).await?) {
                            hints.push(hint);
                        }
                    }
                }
                Ok(hints)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn hint(keeper: u128, zone: &str) -> KeeperHint {
        KeeperHint {
            keeper: KeeperId(keeper),
            zone: zone.into(),
            address: format!("10.0.0.{keeper}:5448"),
            fence_key: [keeper as u8; 32],
            formats: vec![LOG_FORMAT],
            state: HintState::Serving,
            expires_at_ms: 10_000,
            free: 10,
            day: 100,
            epochs: BTreeMap::new(),
            born: 90,
            since: 90,
            incarnation: keeper as u64,
            forgotten: 0,
        }
    }

    #[tokio::test]
    async fn hints_round_trip_and_list_by_cell() {
        let mut h = hint(1, "a");
        h.epochs.insert("p".into(), 98);
        h.state = HintState::Draining;
        assert_eq!(KeeperHint::decode(&h.bytes()), Some(h.clone()));
        assert!(hint_key("c", &h).starts_with("keeper/c/a/"));
        let store = MemoryHints::new();
        store.publish("c", &h).await.unwrap();
        store.publish("c", &hint(2, "b")).await.unwrap();
        store.publish("other", &hint(3, "c")).await.unwrap();
        let mut again = h.clone();
        again.free = 3;
        store.publish("c", &again).await.unwrap();
        let listed = store.list("c").await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.contains(&again));
    }

    #[test]
    fn hash_selection_is_stable_one_per_zone_and_skips_ineligible_hints() {
        let mut hints: Vec<KeeperHint> = (1..=12)
            .map(|k| hint(k, ["a", "b", "c", "d"][(k % 4) as usize]))
            .collect();
        hints[0].state = HintState::Draining;
        hints[1].expires_at_ms = 5;
        hints[2].free = 0;
        let skipped: HashSet<KeeperId> = hints[..3].iter().map(|h| h.keeper).collect();
        let set = keeper_set(&hints, 1_000);
        for nonce in 0..200u128 {
            let members = set.choose(nonce, &HashSet::new()).unwrap();
            assert_eq!(members.len(), 3);
            let zones: HashSet<&str> = members.iter().map(|m| m.zone.as_str()).collect();
            assert_eq!(zones.len(), 3, "three distinct zones");
            assert!(members.iter().all(|m| !skipped.contains(&m.keeper)));
            // Stable: the same nonce over the same hints, in any order.
            let mut shuffled = hints.clone();
            shuffled.reverse();
            assert_eq!(keeper_set(&shuffled, 1_000).choose(nonce, &HashSet::new()), Some(members));
        }
        // Spread: every eligible keeper is chosen for some nonce.
        let chosen: HashSet<KeeperId> = (0..400u128)
            .flat_map(|n| set.choose(n, &HashSet::new()).unwrap())
            .map(|m| m.keeper)
            .collect();
        assert_eq!(chosen.len(), 9);
        // Two zones are not enough.
        let two: Vec<KeeperHint> = hints.iter().filter(|h| h.zone == "a" || h.zone == "b").cloned().collect();
        assert_eq!(keeper_set(&two, 1_000).choose(1, &HashSet::new()), None);
    }

    #[test]
    fn a_failed_pick_falls_over_to_its_zones_next_candidate() {
        let hints: Vec<KeeperHint> = (1..=9).map(|k| hint(k, ["a", "b", "c"][(k % 3) as usize])).collect();
        let set = keeper_set(&hints, 0);
        let first = set.choose(7, &HashSet::new()).unwrap();
        let dead = first[0].clone();
        let next = set.choose(7, &[dead.keeper].into()).unwrap();
        assert!(!next.contains(&dead));
        assert!(next.iter().any(|m| m.zone == dead.zone), "the same zone, its next keeper");
        let kept: Vec<_> = first[1..].to_vec();
        assert!(kept.iter().all(|m| next.contains(m)), "the other picks stay");
    }

    const D: u32 = 95;
    const S: SegmentId = SegmentId(77);

    fn scope() -> EpochScope {
        EpochScope {
            cell: "c".into(),
            pool: "p".into(),
        }
    }

    fn manifest(keeper: u128, held: &[(SegmentId, u64)]) -> DayManifest {
        DayManifest {
            keeper: KeeperId(keeper),
            day: D,
            entries: held
                .iter()
                .map(|(segment, p)| ManifestEntry {
                    pool: "p".into(),
                    segment: *segment,
                    held: Lsn(*p),
                })
                .collect(),
        }
    }

    fn floors(keeper: u128, trimmed: &[(SegmentId, u64)]) -> TrimFloors {
        TrimFloors {
            keeper: KeeperId(keeper),
            trimmed: trimmed.iter().map(|(s, p)| (*s, Lsn(*p))).collect(),
            dropped: Vec::new(),
        }
    }

    fn admitted(
        hints: &[KeeperHint],
        manifests: &[DayManifest],
        floors: &[TrimFloors],
        retirements: &[Retirement],
        now_ms: u64,
    ) -> bool {
        forget_admitted(
            &ForgetView {
                hints,
                manifests,
                floors,
                retirements,
                now_ms,
            },
            &scope(),
            D,
        )
    }

    #[test]
    fn the_objects_round_trip() {
        let m = manifest(2, &[(S, 9), (SegmentId(3), 1)]);
        assert_eq!(DayManifest::decode(&m.bytes()), Some(m.clone()));
        assert_eq!(m.key("c"), format!("keeper/c/manifest/0000000095/{:032x}", 2));
        let mut f = floors(3, &[(S, 9)]);
        f.dropped.push(SegmentId(4));
        assert_eq!(TrimFloors::decode(&f.bytes()), Some(f.clone()));
        let r = Retirement {
            keeper: KeeperId(3),
            through: u32::MAX,
            at_ms: 5,
            evidence: "volume vol-1 deleted".into(),
        };
        assert_eq!(Retirement::decode(&r.bytes()), Some(r.clone()));
        assert!(!is_hint_key("c", &m.key("c")));
        assert!(!is_hint_key("c", &f.key("c")));
        assert!(!is_hint_key("c", &r.key("c")));
        assert!(is_hint_key("c", &hint_key("c", &hint(1, "a"))));
    }

    /// Segment S on {k1, k2, k3} committed p = 9 on {k2, k3}, both of
    /// which published their day-D manifest. Then k1 restarted empty
    /// (since past D, its old manifest of D published and empty), k3 died
    /// and k2 was partitioned past its hint's expiry, holding p untrimmed.
    #[test]
    fn a_restarted_empty_keeper_a_dead_one_and_an_expired_hint_do_not_release_an_uncovered_day() {
        let mut k1 = hint(1, "a");
        k1.since = D + 3;
        k1.incarnation = 11;
        let mut k2 = hint(2, "b");
        k2.expires_at_ms = 0;
        let mut k3 = hint(3, "c");
        k3.expires_at_ms = 0;
        let hints = [k1.clone(), k2, k3];
        let manifests = [manifest(1, &[]), manifest(2, &[(S, 9)]), manifest(3, &[(S, 9)])];
        let now = 1_000;
        assert!(!admitted(&hints, &manifests, &[], &[], now), "p is held untrimmed on k2");
        // A floor below p does not cover it, wherever it comes from.
        assert!(!admitted(&hints, &manifests, &[floors(1, &[(S, 8)])], &[], now));
        // The writer trimmed through p on any one keeper: covered.
        for keeper in 1..=3 {
            assert!(
                admitted(&hints, &manifests, &[floors(keeper, &[(S, 9)])], &[], now),
                "trimmed on k{keeper}"
            );
        }
        // So is a segment dropped (while it held records) anywhere.
        let mut dropped = floors(3, &[]);
        dropped.dropped.push(S);
        assert!(admitted(&hints, &manifests, &[dropped], &[], now));
        // Without k1's old manifest of D, the restarted keeper is unknown
        // for D: the forget waits for its retirement.
        let without_k1 = &manifests[1..];
        let covered = [floors(2, &[(S, 9)])];
        assert!(!admitted(&hints, without_k1, &covered, &[], now));
        let retire_k1 = Retirement {
            keeper: KeeperId(1),
            through: D + 2,
            at_ms: now,
            evidence: "k1 data volume replaced".into(),
        };
        assert!(admitted(&hints, without_k1, &covered, std::slice::from_ref(&retire_k1), now));
        // A retirement reaching into the days k1's live hint vouches for is
        // void.
        let overreach = Retirement {
            through: D + 3,
            ..retire_k1
        };
        assert!(!admitted(&hints, without_k1, &covered, std::slice::from_ref(&overreach), now));
        // Expired, k1's hint no longer voids it (an operator's word).
        assert!(admitted(&hints, without_k1, &covered, &[overreach], 20_000));
    }

    #[test]
    fn a_keeper_dead_before_publishing_its_manifest_blocks_until_retired() {
        let mut k3 = hint(3, "c");
        k3.expires_at_ms = 0;
        let hints = [hint(1, "a"), hint(2, "b"), k3];
        let manifests = [manifest(1, &[]), manifest(2, &[(S, 9)])];
        let covered = [floors(2, &[(S, 9)])];
        assert!(!admitted(&hints, &manifests, &covered, &[], 1_000), "k3 may hold D");
        let mut retire = Retirement {
            keeper: KeeperId(3),
            through: u32::MAX,
            at_ms: 1_000,
            evidence: "instance i-3 terminated with its volume".into(),
        };
        assert!(admitted(&hints, &manifests, &covered, std::slice::from_ref(&retire), 1_000));
        retire.through = D - 1;
        assert!(!admitted(&hints, &manifests, &covered, &[retire], 1_000), "retired before D only");
        // A keeper born after D never held it.
        let mut late = hint(4, "d");
        late.born = D + 1;
        let mut hints = hints.to_vec();
        hints[2].born = D + 1;
        hints.push(late);
        assert!(admitted(&hints, &manifests, &covered, &[], 1_000));
        assert!(!admitted(&[], &[], &[], &[], 1_000), "no hint, no forget");
    }

    #[tokio::test]
    async fn retire_refuses_without_evidence_and_over_a_live_vouching_hint() {
        let store = MemoryHints::new();
        let mut k1 = hint(1, "a");
        k1.since = 50;
        store.publish("c", &k1).await.unwrap();
        let mut record = Retirement {
            keeper: KeeperId(1),
            through: 50,
            at_ms: 0,
            evidence: " ".into(),
        };
        assert!(matches!(retire(&store, "c", &record, 0).await, Err(RetireError::NoEvidence)));
        record.evidence = "disk replaced".into();
        assert!(matches!(
            retire(&store, "c", &record, 0).await,
            Err(RetireError::Live { since: 50 })
        ));
        record.through = 49;
        retire(&store, "c", &record, 0).await.unwrap();
        assert_eq!(retirements(&store, "c").await.unwrap(), vec![record]);
        assert_eq!(store.list("c").await.unwrap(), vec![k1], "a retirement is not a hint");
    }
}
