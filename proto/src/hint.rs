//! Keeper hints (SPEC §2.3, Liveness Hints): the record each
//! keeper publishes about itself, the per-bucket summary
//! `hint/<cell>/<zone>/b<p>/_members` ([`BucketSummary`]), and the keys both
//! are published under. Nothing lists keepers: there is no central roster,
//! and no reader lists any prefix.
//!
//! A zone's buckets form a binary trie over `h(keeper)` ([`hint_hash`]),
//! extendible hashing: a bucket is named by its bit prefix `p`
//! ([`HintBucket`], `b<p>`, the root `b`), and its summary is either a
//! leaf with at most [`MAX_BUCKET_MEMBERS`] members or `Split{depth}`. A
//! keeper that would overfill its leaf splits it ([`leaf_write`]); a reader
//! walks from a cached depth to the leaf of its target ([`bucket_step`]).
//! The rules are `logkeeper-law`'s (`bucket_prefix`, `split_side`,
//! `bucket_walk`); this module names the objects.
//!
//! A hint is liveness only. The keeper side publishes it
//! (`logkeeper-server`'s advertiser); the client side reads and decodes it
//! to place new segments (`logkeeper`'s hint store and `keeper_set`). This
//! module is the format both share: pure bytes, no I/O.

use logkeeper_contract::{KeeperId, LOG_FORMAT, Zone};
use logkeeper_law as law;
use sha2::{Digest, Sha256};

/// Whether a keeper takes new segments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HintState {
    #[default]
    Active,
    /// Takes no new segment (it refuses `Genesis` with
    /// `SegRefusal::Draining`) and keeps serving the segments it holds
    /// until they roll away; placement skips it.
    Draining,
}

/// One keeper's self-advertised record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperHint {
    pub keeper: KeeperId,
    /// The zone its certificate names.
    pub zone: Zone,
    /// Every IPv6 endpoint its segment wire is reachable at, each the
    /// canonical text of a literal `[v6]:port` ([`crate::member_endpoint`]:
    /// never IPv4 or IPv4-mapped, R128), in canonical order
    /// ([`canonical_addresses`]): sorted, distinct, at least one and at most
    /// [`MAX_HINT_ADDRESSES`]. A node tries them in order.
    pub addresses: Vec<String>,
    /// Genesis formats it reads.
    pub formats: Vec<u16>,
    /// Whether placement may select the keeper.
    pub state: HintState,
    /// The writer's wall clock, ms since the Unix epoch, past which a reader
    /// ignores the hint.
    pub expires_at_ms: u64,
    /// Live segments it can still take (`Full` at zero).
    pub free: u64,
    /// Open segments it holds.
    pub load: u64,
    /// Segments it is sized for. Placement compares `load / capacity` and
    /// treats zero capacity as fully loaded.
    pub capacity: u64,
}

/// The keeper advertisement format tag. v9 has v8's layout (a set of
/// addresses) but accepts only IPv6 member endpoints (R128); v8 is not read.
const TAG: &[u8] = b"logkeeper/keeper-hint/v9\0";

/// The most addresses one hint carries.
pub const MAX_HINT_ADDRESSES: usize = 16;

/// The canonical form of a keeper's address set: sorted bytewise, each
/// address once. Hints carry it, so the signed keeper presence
/// (`KeeperPresence`) commits to the whole set.
pub fn canonical_addresses<S: Into<String>>(addresses: impl IntoIterator<Item = S>) -> Vec<String> {
    let mut addresses: Vec<String> = addresses.into_iter().map(Into::into).collect();
    addresses.sort_unstable();
    addresses.dedup();
    addresses
}

/// Whether `addresses` is a canonical set a hint can carry: at least one and
/// at most [`MAX_HINT_ADDRESSES`], strictly increasing, each the canonical
/// text of an IPv6 member endpoint ([`crate::member_endpoint`]; an IPv4 or
/// IPv4-mapped address, a host name or non-canonical text is refused).
pub fn addresses_encodable(addresses: &[String]) -> bool {
    (1..=MAX_HINT_ADDRESSES).contains(&addresses.len())
        && addresses.iter().all(|address| {
            crate::member_endpoint(address).is_ok_and(|endpoint| endpoint.to_string() == *address)
        })
        && addresses.windows(2).all(|pair| pair[0] < pair[1])
}

fn put_str(out: &mut Vec<u8>, s: &str) -> Option<()> {
    let len = u16::try_from(s.len()).ok()?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(s.as_bytes());
    Some(())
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
    /// A hint for `keeper` reachable at `addresses` (any order; kept
    /// canonical).
    pub fn of<S: Into<String>>(
        keeper: KeeperId,
        zone: Zone,
        addresses: impl IntoIterator<Item = S>,
        state: HintState,
        expires_at_ms: u64,
        free: u64,
    ) -> Self {
        Self {
            keeper,
            zone,
            addresses: canonical_addresses(addresses),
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

    /// Encodes the advertisement, refusing fields outside their wire widths
    /// and an address set that is empty, too large, not canonical or not
    /// IPv6 member endpoints ([`addresses_encodable`]). The
    /// addresses are a u16 count, then each a u16 length and its bytes.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        if !addresses_encodable(&self.addresses) {
            return None;
        }
        let mut out = TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        put_str(&mut out, self.zone.as_str())?;
        out.extend_from_slice(&u16::try_from(self.addresses.len()).ok()?.to_be_bytes());
        for address in &self.addresses {
            put_str(&mut out, address)?;
        }
        out.extend_from_slice(&u16::try_from(self.formats.len()).ok()?.to_be_bytes());
        for format in &self.formats {
            out.extend_from_slice(&format.to_be_bytes());
        }
        out.extend_from_slice(&self.expires_at_ms.to_be_bytes());
        out.extend_from_slice(&self.free.to_be_bytes());
        out.extend_from_slice(&self.load.to_be_bytes());
        out.extend_from_slice(&self.capacity.to_be_bytes());
        out.push(match self.state {
            HintState::Active => 0,
            HintState::Draining => 1,
        });
        Some(out)
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = HintReader(bytes.strip_prefix(TAG)?);
        let keeper = KeeperId(input.u128()?);
        let zone = Zone::new(input.str()?)?;
        let addresses = (0..input.u16()?)
            .map(|_| input.str())
            .collect::<Option<Vec<_>>>()?;
        if !addresses_encodable(&addresses) {
            return None;
        }
        let formats = (0..input.u16()?)
            .map(|_| input.u16())
            .collect::<Option<Vec<_>>>()?;
        let expires_at_ms = input.u64()?;
        let free = input.u64()?;
        let load = input.u64()?;
        let capacity = input.u64()?;
        let state = match input.take(1)?[0] {
            0 => HintState::Active,
            1 => HintState::Draining,
            _ => return None,
        };
        input.0.is_empty().then_some(Self {
            keeper,
            zone,
            addresses,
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
            && self.state == HintState::Active
            && self.free > 0
            && self.formats.contains(&LOG_FORMAT)
    }
}

pub use law::{HINT_HASH_BITS, MAX_BUCKET_READS};

/// The last path component of a bucket's summary object.
pub const MEMBERS_OBJECT: &str = "_members";

/// S6: the most members a leaf summary holds. A keeper that would write a
/// larger leaf splits it instead ([`crate::join_leaf`]), so a summary, and the
/// read that fetches it, stays bounded whatever the number of keepers.
pub const MAX_BUCKET_MEMBERS: usize = 64;

/// `h(keeper)`: the first eight bytes of SHA-256 over the keeper id
/// (big-endian), the hash whose bits place it in the bucket trie (S6).
pub fn hint_hash(keeper: KeeperId) -> u64 {
    let digest = Sha256::digest(keeper.0.to_be_bytes());
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(head)
}

/// S6: one node of a zone's bucket trie, named by its bit prefix `p` (the
/// top `depth` bits of the hashes it holds, [`law::bucket_prefix`]); the
/// root is the empty prefix. Its children are `p0` and `p1`. Buckets never
/// merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HintBucket {
    prefix: u64,
    depth: u32,
}

impl HintBucket {
    /// The root bucket, `b`.
    pub const ROOT: Self = Self {
        prefix: 0,
        depth: 0,
    };

    /// The bucket of depth `depth` (at most [`law::HINT_HASH_BITS`]) that
    /// `hash` falls in.
    pub fn of(hash: u64, depth: u32) -> Self {
        let depth = depth.min(law::HINT_HASH_BITS);
        Self {
            prefix: law::bucket_prefix(hash, depth),
            depth,
        }
    }

    pub fn depth(&self) -> u32 {
        self.depth
    }

    pub fn prefix(&self) -> u64 {
        self.prefix
    }

    /// Whether `hash` falls in this bucket.
    pub fn holds(&self, hash: u64) -> bool {
        law::bucket_prefix(hash, self.depth) == self.prefix
    }

    /// The child on `side` (`true`: `p1`), none at full depth.
    pub fn child(&self, side: bool) -> Option<Self> {
        (self.depth < law::HINT_HASH_BITS).then(|| Self {
            prefix: law::child_prefix(self.prefix, side),
            depth: self.depth + 1,
        })
    }

    /// `b<p>`: `b` and the prefix's bits, most significant first (`b` at
    /// the root).
    pub fn name(&self) -> String {
        let mut name = String::with_capacity(1 + self.depth as usize);
        name.push('b');
        for i in (0..self.depth).rev() {
            name.push(if (self.prefix >> i) & 1 == 1 {
                '1'
            } else {
                '0'
            });
        }
        name
    }
}

/// Every hint of `cell`: `hint/<cell>/`. No reader lists it (S8).
pub fn hint_prefix(cell: &str) -> String {
    format!("hint/{cell}/")
}

/// The hints of one zone: `hint/<cell>/<zone>/`.
pub fn hint_zone_prefix(cell: &str, zone: &Zone) -> String {
    format!("hint/{cell}/{zone}/")
}

/// One bucket's directory: `hint/<cell>/<zone>/b<p>/`.
pub fn hint_bucket_prefix(cell: &str, zone: &Zone, bucket: HintBucket) -> String {
    format!("hint/{cell}/{zone}/{}/", bucket.name())
}

/// The bucket's summary object: `hint/<cell>/<zone>/b<p>/_members`.
pub fn hint_members_key(cell: &str, zone: &Zone, bucket: HintBucket) -> String {
    format!("{}{MEMBERS_OBJECT}", hint_bucket_prefix(cell, zone, bucket))
}

/// The keeper's advertisement, independent of how its placement leaf splits.
pub fn hint_object_key(cell: &str, keeper: KeeperId) -> String {
    format!("{}_keepers/{:032x}", hint_prefix(cell), keeper.0)
}

/// One leaf's members: each with its full hint (and so its load and
/// state). Keepers rewrite their leaf with compare-and-set on join, renew
/// and leave, best effort; every writer drops the members past their TTL.
///
/// The summary is liveness only, as a hint is: a stale entry naming a
/// drained or withdrawn keeper costs a refused genesis and a fall-over to the
/// next candidate, never an install.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketMembers {
    /// One hint per keeper, ordered by keeper id.
    pub hints: Vec<KeeperHint>,
}

impl BucketMembers {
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

    /// S6: the members of a depth-`depth` leaf split between its children
    /// by each keeper's next hash bit ([`law::split_side`]): `(p0, p1)`.
    /// Every member is in exactly one, either may be empty.
    pub fn partition(self, depth: u32) -> (Self, Self) {
        if depth >= law::HINT_HASH_BITS {
            return (self, Self::default());
        }
        let (one, zero): (Vec<KeeperHint>, Vec<KeeperHint>) = self
            .hints
            .into_iter()
            .partition(|hint| law::split_side(hint_hash(hint.keeper), depth));
        (Self { hints: zero }, Self { hints: one })
    }

    fn put(&self, out: &mut Vec<u8>) -> Option<()> {
        let mut hints: Vec<&KeeperHint> = self.hints.iter().collect();
        hints.sort_by_key(|hint| hint.keeper.0);
        out.extend_from_slice(&u32::try_from(hints.len()).ok()?.to_be_bytes());
        for hint in hints {
            let bytes = hint.bytes()?;
            out.extend_from_slice(&u32::try_from(bytes.len()).ok()?.to_be_bytes());
            out.extend_from_slice(&bytes);
        }
        Some(())
    }

    fn take(input: &mut HintReader<'_>) -> Option<Self> {
        let count = u32::from_be_bytes(input.take(4)?.try_into().ok()?);
        let mut hints = Vec::new();
        for _ in 0..count {
            let len = u32::from_be_bytes(input.take(4)?.try_into().ok()?);
            hints.push(KeeperHint::decode(input.take(usize::try_from(len).ok()?)?)?);
        }
        Some(Self { hints })
    }
}

/// S6: one bucket's summary (`logkeeper/hint-bucket/v1\0`): a leaf and its
/// members, or a split bucket (its members are in its children). Always
/// written (S8): an empty leaf is `Leaf` with no member, and a split writes
/// both children before the parent's `Split`, so a reader that sees `Split`
/// finds both children.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BucketSummary {
    Leaf(BucketMembers),
    /// The bucket at `depth` split; its children are at `depth + 1`.
    Split {
        depth: u32,
    },
}

const SUMMARY_TAG: &[u8] = b"logkeeper/hint-bucket/v1\0";

impl BucketSummary {
    /// Canonical bytes: tag, then `0` and the leaf's u32 count and per hint
    /// a u32 length and the hint's own bytes in keeper order, or `1` and
    /// the split's u32 depth.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let mut out = SUMMARY_TAG.to_vec();
        match self {
            Self::Leaf(members) => {
                out.push(0);
                members.put(&mut out)?;
            }
            Self::Split { depth } => {
                out.push(1);
                out.extend_from_slice(&depth.to_be_bytes());
            }
        }
        Some(out)
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = HintReader(bytes.strip_prefix(SUMMARY_TAG)?);
        let summary = match input.take(1)?[0] {
            0 => Self::Leaf(BucketMembers::take(&mut input)?),
            1 => Self::Split {
                depth: u32::from_be_bytes(input.take(4)?.try_into().ok()?),
            },
            _ => return None,
        };
        input.0.is_empty().then_some(summary)
    }
}

/// S6: a walk's next step through a zone's bucket trie toward the leaf
/// of `target` (a keeper's own hash, or a node's hash point).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BucketStep {
    /// The bucket just read is the target's leaf.
    Found,
    /// Read `bucket` next.
    Read {
        bucket: HintBucket,
        descending: bool,
    },
    /// No leaf this round: read as empty.
    Empty,
}

/// S6: where a walk toward `target` goes after reading `bucket` (reached
/// `descending` or not) and finding `summary` ([`law::bucket_walk`]): a
/// leaf is found; `Split` descends along `target`'s next bit; a missing,
/// undecodable or other-depth summary ascends one level while the walk is
/// still ascending, and otherwise ends empty. Starting at a cached depth, a
/// walk reads at most [`law::MAX_BUCKET_READS`] buckets.
pub(crate) fn bucket_step(
    target: u64,
    bucket: HintBucket,
    descending: bool,
    summary: Option<&BucketSummary>,
) -> BucketStep {
    let seen = match summary {
        Some(BucketSummary::Leaf(_)) => law::BucketSeen::Leaf,
        Some(BucketSummary::Split { depth }) if *depth == bucket.depth => law::BucketSeen::Split,
        _ => law::BucketSeen::Missing,
    };
    match law::bucket_walk(bucket.depth, descending, seen) {
        law::BucketWalk::Found => BucketStep::Found,
        law::BucketWalk::Empty => BucketStep::Empty,
        law::BucketWalk::Read { depth, descending } => BucketStep::Read {
            bucket: HintBucket::of(target, depth),
            descending,
        },
    }
}

/// S6: what a keeper writes for its leaf `bucket` holding `members`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LeafWrite {
    /// Rewrite the leaf (compare-and-set on its version).
    Leaf(BucketMembers),
    /// Write both children (each a leaf, possibly empty), then
    /// compare-and-set the parent to `Split{depth}`.
    Split {
        depth: u32,
        children: [(HintBucket, BucketMembers); 2],
    },
}

/// S6: the write for leaf `bucket` about to hold `members`: the leaf
/// itself, or, past [`MAX_BUCKET_MEMBERS`] ([`law::leaf_splits`]), a split
/// into its two children by each member's next hash bit.
pub(crate) fn leaf_write(bucket: HintBucket, members: BucketMembers) -> LeafWrite {
    let count = u64::try_from(members.hints.len()).unwrap_or(u64::MAX);
    let children = (bucket.child(false), bucket.child(true));
    match children {
        (Some(zero), Some(one))
            if law::leaf_splits(count, MAX_BUCKET_MEMBERS as u64, bucket.depth) =>
        {
            let (low, high) = members.partition(bucket.depth);
            LeafWrite::Split {
                depth: bucket.depth,
                children: [(zero, low), (one, high)],
            }
        }
        _ => LeafWrite::Leaf(members),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_round_trip_and_refuse_old_tags() {
        let hint = KeeperHint::of(
            KeeperId(7),
            Zone::new("a").unwrap(),
            ["[::1]:7000"],
            HintState::Active,
            5_000,
            100,
        );
        let bytes = hint.bytes().unwrap();
        assert_eq!(KeeperHint::decode(&bytes), Some(hint.clone()));
        assert!(hint.eligible(4_999));
        assert!(!hint.eligible(5_000));
        // The old v5, v7 and v8 tags are refused.
        for old_tag in [
            &b"logkeeper/keeper-hint/v5\0"[..],
            b"logkeeper/keeper-hint/v7\0",
            b"logkeeper/keeper-hint/v8\0",
        ] {
            let mut old = old_tag.to_vec();
            old.extend_from_slice(&bytes[TAG.len()..]);
            assert_eq!(KeeperHint::decode(&old), None);
        }
    }

    /// The v9 bytes of a hint whose address list is `addresses`, written
    /// without the encoder's checks, with `tail`'s formats, times, load and
    /// state.
    fn forge(addresses: &[String], tail: &[u8]) -> Vec<u8> {
        let mut forged = TAG.to_vec();
        forged.extend_from_slice(&7u128.to_be_bytes());
        put_str(&mut forged, "a").unwrap();
        forged.extend_from_slice(&(addresses.len() as u16).to_be_bytes());
        for address in addresses {
            put_str(&mut forged, address).unwrap();
        }
        forged.extend_from_slice(&tail[tail.len() - (2 + 2 + 8 * 4 + 1)..]);
        forged
    }

    /// A keeper's hint carries its IPv6 endpoints in canonical order; a
    /// single-address hint is a set of one.
    #[test]
    fn hints_carry_every_ipv6_endpoint_of_a_keeper() {
        let zone = Zone::new("a").unwrap();
        let first = "[fd00:ec2::17]:5448";
        let second = "[fd00:ec2::18]:5448";
        let hint = |addresses: &[&str]| {
            KeeperHint::of(
                KeeperId(7),
                zone.clone(),
                addresses.iter().copied(),
                HintState::Active,
                5_000,
                1,
            )
        };
        let both = hint(&[second, first, second]);
        assert_eq!(both.addresses, vec![first.to_owned(), second.to_owned()]);
        let bytes = both.bytes().unwrap();
        assert_eq!(KeeperHint::decode(&bytes), Some(both.clone()));
        assert_eq!(hint(&[first, second]).bytes().unwrap(), bytes);

        let one = hint(&[first]);
        assert_eq!(one.addresses, vec![first.to_owned()]);
        assert_eq!(KeeperHint::decode(&one.bytes().unwrap()), Some(one));

        // Empty, non-canonical, duplicate, oversized or empty-entry sets
        // neither encode nor decode.
        let refused = |addresses: Vec<String>| {
            let mut bad = both.clone();
            bad.addresses = addresses;
            assert!(bad.bytes().is_none(), "{:?}", bad.addresses);
            assert_eq!(KeeperHint::decode(&forge(&bad.addresses, &bytes)), None);
        };
        refused(Vec::new());
        refused(vec![second.to_owned(), first.to_owned()]);
        refused(vec![first.to_owned(), first.to_owned()]);
        refused(vec![String::new()]);
        let mut too_many: Vec<String> = (1..=MAX_HINT_ADDRESSES + 1)
            .map(|i| format!("[fd00::{i:x}]:5448"))
            .collect();
        too_many.sort_unstable();
        refused(too_many);
        // Non-canonical text of a valid endpoint.
        refused(vec!["[FD00:EC2::17]:5448".to_owned()]);
        refused(vec!["[fd00:ec2:0::17]:5448".to_owned()]);

        // The v7 layout (one address string where v9 has a count) under the
        // v9 tag does not decode.
        let mut v7_layout = TAG.to_vec();
        v7_layout.extend_from_slice(&7u128.to_be_bytes());
        put_str(&mut v7_layout, "a").unwrap();
        put_str(&mut v7_layout, first).unwrap();
        v7_layout.extend_from_slice(&bytes[bytes.len() - (2 + 2 + 8 * 4 + 1)..]);
        assert_eq!(KeeperHint::decode(&v7_layout), None);
    }

    /// R128: a hint naming an IPv4 or IPv4-mapped address, a host name, or
    /// a non-endpoint, alone or beside an IPv6 endpoint, neither encodes
    /// nor decodes.
    #[test]
    fn a_hint_with_an_ipv4_address_neither_encodes_nor_decodes() {
        let v6 = "[fd00::17]:5448";
        let good = KeeperHint::of(
            KeeperId(7),
            Zone::new("a").unwrap(),
            [v6],
            HintState::Active,
            5_000,
            1,
        );
        let bytes = good.bytes().unwrap();
        for bad in [
            "10.0.1.17:5448",
            "127.0.0.1:5448",
            "[::ffff:10.0.1.17]:5448",
            "keeper-a:5448",
            "[::]:5448",
            "[fd00::17]:0",
        ] {
            for addresses in [vec![bad.to_owned()], canonical_addresses([bad, v6])] {
                let mut hint = good.clone();
                hint.addresses = addresses.clone();
                assert!(hint.bytes().is_none(), "{addresses:?} encoded");
                assert_eq!(
                    KeeperHint::decode(&forge(&addresses, &bytes)),
                    None,
                    "{addresses:?} decoded"
                );
            }
        }
    }

    #[test]
    fn load_capacity_and_state_are_required() {
        let mut hint = KeeperHint::of(
            KeeperId(7),
            Zone::new("a").unwrap(),
            ["[::1]:1"],
            HintState::Draining,
            5_000,
            10,
        )
        .with_load(1, 40);
        let bytes = hint.bytes().unwrap();
        assert_eq!(KeeperHint::decode(&bytes), Some(hint.clone()));
        assert!(!hint.eligible(1));
        for omitted in 1..=17 {
            assert_eq!(KeeperHint::decode(&bytes[..bytes.len() - omitted]), None);
        }
        let mut unknown = bytes;
        *unknown.last_mut().unwrap() = 2;
        assert_eq!(KeeperHint::decode(&unknown), None);
        hint.addresses = vec!["x".repeat(usize::from(u16::MAX) + 1)];
        assert!(hint.bytes().is_none());
    }

    /// Bucket summaries follow the hash bits. The keeper advertisement has a stable key.
    #[test]
    fn hint_keys_name_the_bucket_by_its_bit_prefix() {
        assert_eq!(HintBucket::ROOT.name(), "b");
        assert_eq!(
            hint_members_key("c", &Zone::new("a").unwrap(), HintBucket::ROOT),
            "hint/c/a/b/_members"
        );
        let hash = hint_hash(KeeperId(7));
        let bucket = HintBucket::of(hash, 3);
        let bits = format!("{:064b}", hash);
        assert_eq!(bucket.name(), format!("b{}", &bits[..3]));
        assert!(bucket.holds(hash));
        assert_eq!(
            hint_object_key("c", KeeperId(7)),
            format!("hint/c/_keepers/{:032x}", 7u128)
        );
        assert_eq!(
            hint_members_key("c", &Zone::new("a").unwrap(), bucket),
            format!("hint/c/a/b{}/_members", &bits[..3])
        );
        let (zero, one) = (bucket.child(false).unwrap(), bucket.child(true).unwrap());
        assert_eq!(zero.name(), format!("{}0", bucket.name()));
        assert_eq!(one.name(), format!("{}1", bucket.name()));
        assert_eq!(HintBucket::of(hash, 64).child(true), None);
        assert_eq!(HintBucket::of(hash, 99).depth(), 64);
        let high = (0..1_000u128)
            .filter(|k| HintBucket::of(hint_hash(KeeperId(*k)), 1).prefix() == 1)
            .count();
        assert!(
            (400..600).contains(&high),
            "keepers spread over both halves: {high}"
        );
    }

    fn member(k: u128, expires: u64) -> KeeperHint {
        KeeperHint::of(
            KeeperId(k),
            Zone::new("a").unwrap(),
            ["[::1]:1"],
            HintState::Active,
            expires,
            1,
        )
    }

    #[test]
    fn a_bucket_summary_round_trips_and_prunes_past_ttl() {
        let members = BucketMembers::default()
            .join(&member(2, 2_000), 0)
            .join(&member(1, 1_000), 0)
            .join(&member(2, 3_000), 0);
        assert_eq!(members.hints, vec![member(1, 1_000), member(2, 3_000)]);
        let leaf = BucketSummary::Leaf(members.clone());
        assert_eq!(
            BucketSummary::decode(&leaf.bytes().unwrap()),
            Some(leaf.clone())
        );
        let split = BucketSummary::Split { depth: 5 };
        assert_eq!(BucketSummary::decode(&split.bytes().unwrap()), Some(split));
        let empty = BucketSummary::Leaf(BucketMembers::default());
        assert_eq!(BucketSummary::decode(&empty.bytes().unwrap()), Some(empty));
        // The next writer past keeper 1's TTL drops it.
        let pruned = members.clone().join(&member(3, 5_000), 1_500);
        assert_eq!(pruned.hints, vec![member(2, 3_000), member(3, 5_000)]);
        assert_eq!(
            pruned.clone().leave(KeeperId(2), 1_500).hints,
            vec![member(3, 5_000)]
        );
        assert_eq!(pruned.live(4_000).count(), 1);
        assert_eq!(BucketSummary::decode(b"garbage"), None);
        let mut trailing = leaf.bytes().unwrap();
        trailing.push(0);
        assert_eq!(BucketSummary::decode(&trailing), None);
    }

    /// S6: a leaf past `MAX_BUCKET_MEMBERS` splits into its two children,
    /// every member in exactly the child its next hash bit names; a leaf at
    /// the bound is rewritten as it is.
    #[test]
    fn an_overfull_leaf_splits_by_the_next_hash_bit() {
        let full = (1..=MAX_BUCKET_MEMBERS as u128).fold(BucketMembers::default(), |m, k| {
            m.join(&member(k, 9_000), 0)
        });
        assert!(matches!(
            leaf_write(HintBucket::ROOT, full.clone()),
            LeafWrite::Leaf(_)
        ));
        let over = full.join(&member(1_000, 9_000), 0);
        let LeafWrite::Split { depth, children } = leaf_write(HintBucket::ROOT, over.clone())
        else {
            panic!("65 members split");
        };
        assert_eq!(depth, 0);
        let [(zero, low), (one, high)] = children;
        assert_eq!(
            (zero.name(), one.name()),
            ("b0".to_owned(), "b1".to_owned())
        );
        assert_eq!(low.hints.len() + high.hints.len(), over.hints.len());
        assert!(low.hints.iter().all(|h| zero.holds(hint_hash(h.keeper))));
        assert!(high.hints.iter().all(|h| one.holds(hint_hash(h.keeper))));
    }

    /// S6: a walk descends on `Split`, ascends on a missing bucket while
    /// ascending, and stops on a leaf.
    #[test]
    fn a_walk_descends_on_split_and_ascends_on_missing() {
        let target = hint_hash(KeeperId(9));
        let at = |d| HintBucket::of(target, d);
        let split = |d| BucketSummary::Split { depth: d };
        let leaf = BucketSummary::Leaf(BucketMembers::default());
        assert_eq!(
            bucket_step(target, at(0), false, Some(&leaf)),
            BucketStep::Found
        );
        assert_eq!(
            bucket_step(target, at(0), false, Some(&split(0))),
            BucketStep::Read {
                bucket: at(1),
                descending: true
            }
        );
        assert_eq!(
            bucket_step(target, at(4), false, None),
            BucketStep::Read {
                bucket: at(3),
                descending: false
            }
        );
        assert_eq!(bucket_step(target, at(4), true, None), BucketStep::Empty);
        assert_eq!(bucket_step(target, at(0), false, None), BucketStep::Empty);
        // A split naming another depth reads as missing.
        assert_eq!(
            bucket_step(target, at(2), false, Some(&split(1))),
            BucketStep::Read {
                bucket: at(1),
                descending: false
            }
        );
    }
}
