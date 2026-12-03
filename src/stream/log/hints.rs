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
//! day and the oldest epoch it holds per pool. An epoch key may be deleted
//! once every live hint of the cell reports that day gone
//! ([`epoch_released`]).

use std::collections::{BTreeMap, HashMap};

use journal_contract::BoxFuture;
use journal_contract::next::log::{KeeperId, LOG_FORMAT, Member};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use super::KeeperSet;
use super::epoch::EpochScope;
use super::register::RegisterError;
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
}

const TAG: &[u8] = b"logkeeper/keeper-hint/v2\0";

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
        }
    }

    /// Canonical bytes: the tag, keeper u128, zone, address, fence key 32
    /// bytes, formats
    /// (u16 count, u16 each), state u8, expiry u64, free u64, day u32,
    /// epochs (u16 count, then pool and day u32 each). Strings are u16
    /// length and UTF-8.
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

/// The prefix of every keeper hint of `cell`.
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

/// Where keepers publish hints and nodes list them.
pub trait HintStore: Send + Sync {
    /// Writes `hint` at its key, replacing the keeper's previous one.
    fn publish<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
    ) -> BoxFuture<'a, Result<(), RegisterError>>;

    /// Every hint of `cell` that decodes, live or not.
    fn list<'a>(&'a self, cell: &'a str) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>>;
}

/// In-memory hints, for tests.
#[derive(Default)]
pub struct MemoryHints {
    hints: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryHints {
    pub fn new() -> Self {
        Self::default()
    }
}

impl HintStore for MemoryHints {
    fn publish<'a>(
        &'a self,
        cell: &'a str,
        hint: &'a KeeperHint,
    ) -> BoxFuture<'a, Result<(), RegisterError>> {
        Box::pin(async move {
            self.hints.lock().insert(hint_key(cell, hint), hint.bytes());
            Ok(())
        })
    }

    fn list<'a>(&'a self, cell: &'a str) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>> {
        Box::pin(async move {
            let prefix = hint_prefix(cell);
            let mut hints: Vec<(String, KeeperHint)> = self
                .hints
                .lock()
                .iter()
                .filter(|(key, _)| key.starts_with(&prefix))
                .filter_map(|(key, bytes)| Some((key.clone(), KeeperHint::decode(bytes)?)))
                .collect();
            hints.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(hints.into_iter().map(|(_, hint)| hint).collect())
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

/// Whether the epoch key of `(scope, day)` may be deleted: some hint of the
/// cell is live, and every live one reports a day at least two past `day`
/// (so no keeper still seals under it, even through a rollover outage) and
/// holds nothing of `scope.pool` at or below `day`.
///
/// Expired hints are ignored. A keeper silent past its hint's expiry may
/// still hold records of `day`; they are covered by roots if their writer
/// flushed within the epoch (Q20), and otherwise lost with that keeper as
/// in any loss of a member. See IMPLEMENTATION §6.
pub fn epoch_released(hints: &[KeeperHint], now_ms: u64, scope: &EpochScope, day: u32) -> bool {
    let mut live = hints.iter().filter(|hint| hint.live(now_ms)).peekable();
    live.peek().is_some()
        && live.all(|hint| {
            hint.day >= day.saturating_add(2)
                && hint.epochs.get(&scope.pool).is_none_or(|oldest| *oldest > day)
        })
}

/// A keeper's advertising round: publish its hint (with its epoch report),
/// list the cell's hints, and forget the epochs every live hint reports
/// gone.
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

impl Advertiser {
    /// One round at `now_ms` (wall clock). Returns the epochs forgotten.
    pub async fn round(
        &self,
        hints: &dyn HintStore,
        store: &SegmentStore,
        now_ms: u64,
    ) -> Result<Vec<(EpochScope, u32)>, RegisterError> {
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
        let listed = hints.list(&self.cell).await?;
        Ok(store
            .release_epochs(|scope, day| {
                scope.cell == self.cell && epoch_released(&listed, now_ms, scope, day)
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

    use super::{HintStore, KeeperHint, hint_key, hint_prefix};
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

    impl HintStore for S3Hints {
        fn publish<'a>(
            &'a self,
            cell: &'a str,
            hint: &'a KeeperHint,
        ) -> BoxFuture<'a, Result<(), RegisterError>> {
            Box::pin(async move {
                self.client
                    .put_object()
                    .bucket(&self.bucket)
                    .key(hint_key(cell, hint))
                    .body(ByteStream::from(hint.bytes()))
                    .send()
                    .await
                    .map(|_| ())
                    .map_err(failed)
            })
        }

        fn list<'a>(
            &'a self,
            cell: &'a str,
        ) -> BoxFuture<'a, Result<Vec<KeeperHint>, RegisterError>> {
            Box::pin(async move {
                let mut hints = Vec::new();
                let mut pages = self
                    .client
                    .list_objects_v2()
                    .bucket(&self.bucket)
                    .prefix(hint_prefix(cell))
                    .into_paginator()
                    .send();
                while let Some(page) = pages.next().await {
                    for object in page.map_err(failed)?.contents() {
                        let Some(key) = object.key() else { continue };
                        let output = self
                            .client
                            .get_object()
                            .bucket(&self.bucket)
                            .key(key)
                            .send()
                            .await
                            .map_err(failed)?;
                        let body = output.body.collect().await.map_err(failed)?;
                        if let Some(hint) = KeeperHint::decode(&body.into_bytes()) {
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

    #[test]
    fn an_epoch_is_released_only_when_every_live_hint_reports_it_gone() {
        let scope = EpochScope {
            cell: "c".into(),
            pool: "p".into(),
        };
        let mut a = hint(1, "a");
        let mut b = hint(2, "b");
        b.epochs.insert("p".into(), 97);
        assert!(!epoch_released(&[a.clone(), b.clone()], 0, &scope, 97), "b holds day 97");
        assert!(epoch_released(&[a.clone(), b.clone()], 0, &scope, 96));
        b.expires_at_ms = 0;
        assert!(epoch_released(&[a.clone(), b.clone()], 1, &scope, 97), "b's hint expired");
        a.day = 98;
        assert!(!epoch_released(&[a.clone(), b], 1, &scope, 97), "a may still seal under 97");
        assert!(!epoch_released(&[], 1, &scope, 1), "no live hint, no release");
    }
}
