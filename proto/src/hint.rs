//! Keeper hints (SPEC r4 §2, SCALE-v1 S1): the record each keeper publishes
//! about itself at `hint/<cell>/<zone>/<bucket>/<keeper>`, the per-bucket
//! summary `hint/<cell>/<zone>/<bucket>/_members` ([`BucketMembers`]), and the
//! keys both are published under. Nothing else lists keepers: there is no
//! central roster, and no reader lists the whole cell.
//!
//! `bucket = h(keeper) mod B` ([`hint_bucket`]), with `B` a cell constant
//! fixed at cell creation ([`HINT_BUCKETS`] by default; changing it is a cell
//! migration). A node reads a fixed number of buckets per zone, so its cost
//! does not grow with the number of keepers.
//!
//! A hint is liveness only. The keeper side publishes it
//! (`logkeeper-server`'s advertiser); the client side reads and decodes it
//! to place new segments (`logkeeper`'s hint store and `keeper_set`). This
//! module is the format both share: pure bytes, no I/O.

use logkeeper_contract::{KeeperId, LOG_FORMAT};
use sha2::{Digest, Sha256};

/// Whether a keeper takes new segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintState {
    Serving,
    /// Takes no new segment; its writers self-seal elsewhere, paced.
    Draining,
}

/// One keeper's self-advertised record (`logkeeper/keeper-hint/v5\0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperHint {
    pub keeper: KeeperId,
    /// The zone its certificate names.
    pub zone: String,
    /// `host:port` of its segment wire.
    pub address: String,
    /// Genesis formats it reads.
    pub formats: Vec<u16>,
    pub state: HintState,
    /// The writer's wall clock, ms since the Unix epoch, past which a reader
    /// ignores the hint.
    pub expires_at_ms: u64,
    /// Live segments it can still take (`Full` at zero).
    pub free: u64,
    /// Open segments it holds (SCALE-v1 S2); 0 when an older hint omits it.
    pub load: u64,
    /// Segments it is sized for (S2): placement compares `load / capacity`.
    /// 1 when an older hint omits it; 0 counts as fully loaded.
    pub capacity: u64,
}

/// Format tag (bumped for IDEAL §0: epoch report fields removed). Older `v4`
/// hints are refused.
const TAG: &[u8] = b"logkeeper/keeper-hint/v5\0";

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(&s.as_bytes()[..s.len().min(usize::from(u16::MAX))]);
}

struct HintReader<'a>(&'a [u8]);

impl<'a> HintReader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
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
    pub fn of(
        keeper: KeeperId,
        zone: impl Into<String>,
        address: impl Into<String>,
        state: HintState,
        expires_at_ms: u64,
        free: u64,
    ) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            address: address.into(),
            formats: vec![LOG_FORMAT],
            state,
            expires_at_ms,
            free,
            load: 0,
            capacity: 1,
        }
    }

    /// The same hint reporting `load` open segments of `capacity` (S2).
    pub fn with_load(mut self, load: u64, capacity: u64) -> Self {
        self.load = load;
        self.capacity = capacity;
        self
    }

    /// Canonical bytes: tag, keeper u128, zone, address, formats (u16 count,
    /// u16 each), state u8, expiry u64, free u64, load u64, capacity u64.
    /// The last two are an optional trailer: a hint that ends after `free`
    /// (written before S2) decodes with `load = 0`, `capacity = 1`.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        put_str(&mut out, &self.zone);
        put_str(&mut out, &self.address);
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
        out.extend_from_slice(&self.load.to_be_bytes());
        out.extend_from_slice(&self.capacity.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = HintReader(bytes.strip_prefix(TAG)?);
        let keeper = KeeperId(input.u128()?);
        let zone = input.str()?;
        let address = input.str()?;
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
        let (load, capacity) = if input.0.is_empty() {
            (0, 1)
        } else {
            (input.u64()?, input.u64()?)
        };
        input.0.is_empty().then_some(Self {
            keeper,
            zone,
            address,
            formats,
            state,
            expires_at_ms,
            free,
            load,
            capacity,
        })
    }

    pub fn live(&self, now_ms: u64) -> bool {
        self.expires_at_ms > now_ms
    }

    pub fn eligible(&self, now_ms: u64) -> bool {
        self.live(now_ms)
            && self.state == HintState::Serving
            && self.free > 0
            && self.formats.contains(&LOG_FORMAT)
    }
}

/// `B`: the number of hint buckets per zone, a cell constant fixed at cell
/// creation (SCALE-v1 S1). Changing it is a cell migration: keepers and nodes
/// of one cell must agree on it.
pub const HINT_BUCKETS: u32 = 64;

/// The last path component of a bucket's summary object.
pub const MEMBERS_OBJECT: &str = "_members";

/// `h(keeper) mod buckets`: the first eight bytes of SHA-256 over the
/// keeper id (big-endian), reduced mod `buckets` (at least 1).
pub fn hint_bucket(keeper: KeeperId, buckets: u32) -> u32 {
    let digest = Sha256::digest(keeper.0.to_be_bytes());
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    let bucket = u64::from_be_bytes(head) % u64::from(buckets.max(1));
    u32::try_from(bucket).unwrap_or(0)
}

/// Every hint of `cell`: `hint/<cell>/`. Only a zone listing (one delimiter
/// LIST) reads at this level; no reader lists the whole prefix.
pub fn hint_prefix(cell: &str) -> String {
    format!("hint/{cell}/")
}

/// The hints of one zone: `hint/<cell>/<zone>/`.
pub fn hint_zone_prefix(cell: &str, zone: &str) -> String {
    format!("hint/{cell}/{zone}/")
}

/// The hints of one bucket: `hint/<cell>/<zone>/<bucket>/` (bucket in
/// decimal).
pub fn hint_bucket_prefix(cell: &str, zone: &str, bucket: u32) -> String {
    format!("hint/{cell}/{zone}/{bucket}/")
}

/// The bucket's summary object: `hint/<cell>/<zone>/<bucket>/_members`.
pub fn hint_members_key(cell: &str, zone: &str, bucket: u32) -> String {
    format!("{}{MEMBERS_OBJECT}", hint_bucket_prefix(cell, zone, bucket))
}

/// A hint's key under `buckets` buckets per zone:
/// `hint/<cell>/<zone>/<bucket>/<keeper:032x>`.
pub fn hint_key_in(cell: &str, hint: &KeeperHint, buckets: u32) -> String {
    format!(
        "{}{:032x}",
        hint_bucket_prefix(cell, &hint.zone, hint_bucket(hint.keeper, buckets)),
        hint.keeper.0
    )
}

/// A hint's key under the default [`HINT_BUCKETS`].
pub fn hint_key(cell: &str, hint: &KeeperHint) -> String {
    hint_key_in(cell, hint, HINT_BUCKETS)
}

/// The summary key of the bucket `hint` lives in, under `buckets` buckets.
pub fn hint_members_key_of(cell: &str, hint: &KeeperHint, buckets: u32) -> String {
    hint_members_key(cell, &hint.zone, hint_bucket(hint.keeper, buckets))
}

/// One bucket's summary (`logkeeper/hint-members/v1\0`): the bucket's live
/// members, each with its full hint (and so its load). Keepers rewrite it
/// with compare-and-set on join, renew and leave, best effort; every writer
/// drops the members past their TTL. A reader GETs it once per bucket and
/// falls back to listing the bucket's prefix when it is missing.
///
/// The summary is liveness only, as a hint is: a stale entry naming a
/// drained or withdrawn keeper costs a refused genesis and a fall-over to the
/// next candidate, never an install.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketMembers {
    /// One hint per keeper, ordered by keeper id.
    pub hints: Vec<KeeperHint>,
}

const MEMBERS_TAG: &[u8] = b"logkeeper/hint-members/v1\0";

impl BucketMembers {
    /// Canonical bytes: tag, u32 count, then per hint a u32 length and the
    /// hint's own bytes, in keeper order.
    pub fn bytes(&self) -> Vec<u8> {
        let mut hints: Vec<&KeeperHint> = self.hints.iter().collect();
        hints.sort_by_key(|hint| hint.keeper.0);
        let mut out = MEMBERS_TAG.to_vec();
        out.extend_from_slice(&u32::try_from(hints.len()).unwrap_or(0).to_be_bytes());
        for hint in hints {
            let bytes = hint.bytes();
            out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(0).to_be_bytes());
            out.extend_from_slice(&bytes);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = HintReader(bytes.strip_prefix(MEMBERS_TAG)?);
        let count = u32::from_be_bytes(input.take(4)?.try_into().ok()?);
        let mut hints = Vec::new();
        for _ in 0..count {
            let len = u32::from_be_bytes(input.take(4)?.try_into().ok()?);
            hints.push(KeeperHint::decode(input.take(usize::try_from(len).ok()?)?)?);
        }
        input.0.is_empty().then_some(Self { hints })
    }

    /// `hint` joined or renewed at `now_ms`: it replaces its keeper's earlier
    /// entry, and every member past its TTL is dropped.
    pub fn join(mut self, hint: &KeeperHint, now_ms: u64) -> Self {
        self.hints
            .retain(|member| member.keeper != hint.keeper && member.live(now_ms));
        self.hints.push(hint.clone());
        self.hints.sort_by_key(|member| member.keeper.0);
        self
    }

    /// `keeper` left at `now_ms`: its entry and every member past its TTL
    /// are dropped.
    pub fn leave(mut self, keeper: KeeperId, now_ms: u64) -> Self {
        self.hints
            .retain(|member| member.keeper != keeper && member.live(now_ms));
        self
    }

    /// The members still live at `now_ms`.
    pub fn live(&self, now_ms: u64) -> impl Iterator<Item = &KeeperHint> {
        self.hints.iter().filter(move |hint| hint.live(now_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_round_trip_and_refuse_old_v4() {
        let hint = KeeperHint::of(KeeperId(7), "a", "127.0.0.1:7000", HintState::Serving, 5_000, 100);
        let bytes = hint.bytes();
        assert_eq!(KeeperHint::decode(&bytes), Some(hint.clone()));
        assert!(hint.eligible(4_999));
        assert!(!hint.eligible(5_000));
        // Old v4 tag is refused.
        let mut old = b"logkeeper/keeper-hint/v4\0".to_vec();
        old.extend_from_slice(&bytes[TAG.len()..]);
        assert_eq!(KeeperHint::decode(&old), None);
    }

    /// S2: load and capacity round-trip; a hint without them (written
    /// before S2) decodes with load 0 and capacity 1; a partial trailer is
    /// refused.
    #[test]
    fn load_and_capacity_default_for_older_hints() {
        let hint = KeeperHint::of(KeeperId(7), "a", "h:1", HintState::Serving, 5_000, 10)
            .with_load(30, 40);
        let bytes = hint.bytes();
        assert_eq!(KeeperHint::decode(&bytes), Some(hint.clone()));
        let older = &bytes[..bytes.len() - 16];
        let decoded = KeeperHint::decode(older).unwrap();
        assert_eq!((decoded.load, decoded.capacity), (0, 1));
        assert_eq!(decoded.free, 10);
        assert_eq!(KeeperHint::decode(&bytes[..bytes.len() - 8]), None);
    }

    #[test]
    fn hint_keys_shard_by_zone_and_bucket() {
        let hint = KeeperHint::of(KeeperId(7), "a", "h:1", HintState::Serving, 5_000, 1);
        let bucket = hint_bucket(KeeperId(7), HINT_BUCKETS);
        assert!(bucket < HINT_BUCKETS);
        assert_eq!(
            hint_key("c", &hint),
            format!("hint/c/a/{bucket}/{:032x}", 7u128)
        );
        assert!(hint_key("c", &hint).starts_with(&hint_bucket_prefix("c", "a", bucket)));
        assert_eq!(hint_members_key("c", "a", bucket), format!("hint/c/a/{bucket}/_members"));
        assert_eq!(hint_members_key_of("c", &hint, HINT_BUCKETS), hint_members_key("c", "a", bucket));
        assert_eq!(hint_bucket(KeeperId(7), 1), 0);
        assert_eq!(hint_bucket(KeeperId(7), 0), 0);
        let used: std::collections::BTreeSet<u32> =
            (0..1_000u128).map(|k| hint_bucket(KeeperId(k), HINT_BUCKETS)).collect();
        assert!(used.len() > 48, "keepers spread over the buckets");
    }

    #[test]
    fn a_bucket_summary_round_trips_and_prunes_past_ttl() {
        let hint = |k: u128, expires: u64| {
            KeeperHint::of(KeeperId(k), "a", "h:1", HintState::Serving, expires, 1)
        };
        let members = BucketMembers::default()
            .join(&hint(2, 2_000), 0)
            .join(&hint(1, 1_000), 0)
            .join(&hint(2, 3_000), 0);
        assert_eq!(members.hints, vec![hint(1, 1_000), hint(2, 3_000)]);
        assert_eq!(BucketMembers::decode(&members.bytes()), Some(members.clone()));
        // The next writer past keeper 1's TTL drops it.
        let pruned = members.clone().join(&hint(3, 5_000), 1_500);
        assert_eq!(pruned.hints, vec![hint(2, 3_000), hint(3, 5_000)]);
        assert_eq!(pruned.clone().leave(KeeperId(2), 1_500).hints, vec![hint(3, 5_000)]);
        assert_eq!(pruned.live(4_000).count(), 1);
        assert_eq!(BucketMembers::decode(b"garbage"), None);
        let mut trailing = members.bytes();
        trailing.push(0);
        assert_eq!(BucketMembers::decode(&trailing), None);
    }
}
