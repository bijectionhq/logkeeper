//! Demand-driven keeper placement and address discovery over the hint directory.

use std::{collections::HashMap, io, num::NonZeroUsize, sync::Arc};

use logkeeper_contract::{BoxFuture, CellId, KeeperId, NodeId, Zone};
use logkeeper_net::Family;
use logkeeper_proto::KeeperHint;
use parking_lot::Mutex;

use crate::hints::{BucketDepths, MemberLookup, keeper_set_ranked};
use crate::log::Log;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A live hint wins over the immutable seed. An unknown address falls back
/// to the configured zones' member lookup and shares its expiry cache.
/// `locate` gives every address of a keeper (a dual-stack keeper's IPv4 and
/// IPv6 ones); the transport dials the `prefer` family first.
pub struct HintDiscovery {
    addresses: HashMap<KeeperId, Vec<String>>,
    lookup: MemberLookup,
    prefer: Family,
}

impl HintDiscovery {
    /// `seed`: fixed addresses, a keeper listed once per address. `prefer`:
    /// the node's configured family, by default the family of its own
    /// address if it has one, else IPv4 ([`Family::preferred_by`]).
    pub fn new(
        seed: impl IntoIterator<Item = (KeeperId, String)>,
        lookup: MemberLookup,
        prefer: Family,
    ) -> Self {
        let mut addresses: HashMap<KeeperId, Vec<String>> = HashMap::new();
        for (keeper, address) in seed {
            let known = addresses.entry(keeper).or_default();
            if !known.contains(&address) {
                known.push(address);
            }
        }
        Self {
            addresses,
            lookup,
            prefer,
        }
    }

    /// Learn live address candidates. The hint that expires later wins.
    pub fn learn(&self, hints: impl IntoIterator<Item = KeeperHint>) {
        self.lookup.learn(hints);
    }
}

impl logkeeper_net::Discovery for HintDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<Vec<String>>> {
        let now = now_ms();
        let known = self
            .lookup
            .cached(keeper, now)
            .map(|hint| hint.addresses)
            .or_else(|| self.addresses.get(&keeper).cloned());
        Box::pin(async move {
            if let Some(addresses) = known {
                return Ok(addresses);
            }
            match self.lookup.hint(keeper, now).await {
                Ok(Some(hint)) => Ok(hint.addresses),
                Ok(None) => Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "no hint names this keeper",
                )),
                Err(error) => Err(io::Error::other(format!("keeper hint lookup: {error:?}"))),
            }
        })
    }

    fn prefer(&self) -> Family {
        self.prefer
    }
}

/// One keeper directory can refresh the placement sets of all the pool logs
/// in a cell. Give those logs the same address resolver from `discovery()`.
pub struct KeeperDirectory {
    discovery: Arc<HintDiscovery>,
    buckets: NonZeroUsize,
    depths: Mutex<HashMap<NodeId, BucketDepths>>,
}

impl KeeperDirectory {
    pub fn new(
        hints: Arc<dyn logkeeper_proto::Objects>,
        cell: CellId,
        zones: Vec<Zone>,
        buckets: NonZeroUsize,
        seed: impl IntoIterator<Item = (KeeperId, String)>,
        prefer: Family,
    ) -> io::Result<Self> {
        if zones.is_empty() {
            return Err(invalid(
                "hint discovery requires at least one configured zone",
            ));
        }
        let lookup = MemberLookup::new(hints, cell, zones);
        Ok(Self {
            discovery: Arc::new(HintDiscovery::new(seed, lookup, prefer)),
            buckets,
            depths: Mutex::default(),
        })
    }

    /// The discovery this directory teaches: hand it to each log's
    /// transport.
    pub fn discovery(&self) -> &Arc<HintDiscovery> {
        &self.discovery
    }

    /// Reads the leaves of this node's hash points in the configured zones
    /// (SCALE-v1.1 S6, S8: GETs only, in steady state `buckets × zones`,
    /// walking from the depths the last refresh found), learns their live keepers' addresses, and
    /// places new segments on their eligible keepers. Returns how many are
    /// eligible.
    pub async fn refresh(&self, log: &Log) -> io::Result<usize> {
        let now = now_ms();
        let node = log.node();
        let mut depths = self.depths.lock().get(&node).cloned().unwrap_or_default();
        let read = self
            .discovery
            .lookup
            .refresh(node, self.buckets.get(), &mut depths, now)
            .await
            .map_err(|error| io::Error::other(format!("keeper hints: {error:?}")))?;
        self.depths.lock().insert(node, depths);

        self.discovery.learn(
            read.iter()
                .filter(|ranked| ranked.hint.live(now))
                .map(|ranked| ranked.hint.clone()),
        );
        let eligible = read
            .iter()
            .filter(|ranked| ranked.hint.eligible(now))
            .count();
        log.set_keepers(keeper_set_ranked(&read, now));
        Ok(eligible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_net::Discovery as _;

    struct EmptyHints;

    impl logkeeper_proto::Objects for EmptyHints {
        fn get<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Option<(bytes::Bytes, crate::Tag)>, crate::RegisterError>>
        {
            Box::pin(async { Ok(None) })
        }
        fn put_if<'a>(
            &'a self,
            _: &'a str,
            _: bytes::Bytes,
            _: crate::Condition,
        ) -> BoxFuture<'a, Result<crate::Tag, crate::RegisterError>> {
            Box::pin(async {
                Err(crate::RegisterError::Failed(
                    "empty test store is read-only".into(),
                ))
            })
        }
    }

    #[test]
    fn a_directory_requires_at_least_one_zone() {
        assert!(
            KeeperDirectory::new(
                Arc::new(EmptyHints),
                CellId::new("c").unwrap(),
                Vec::new(),
                NonZeroUsize::MIN,
                [],
                Family::Ipv4,
            )
            .is_err()
        );
    }

    /// `HintDiscovery::learn`: the addresses learned from a hint resolve
    /// through `Discovery::locate` while the hint is live, all of them for a
    /// dual-stack keeper, win over the seed's, keep the later-expiring hint,
    /// and stop resolving once its hint has expired.
    #[tokio::test]
    async fn learned_addresses_resolve_through_locate() {
        use logkeeper_proto::HintState;

        let hint = |keeper: u128, addresses: &[&str], expires_at_ms: u64| {
            KeeperHint::of(
                KeeperId(keeper),
                Zone::new("a").unwrap(),
                addresses.iter().copied(),
                HintState::Active,
                expires_at_ms,
                10,
            )
        };
        let owned = |addresses: &[&str]| -> Vec<String> {
            addresses.iter().map(|address| (*address).to_owned()).collect()
        };
        let far = u64::MAX / 2;
        let seeded = |prefer| {
            HintDiscovery::new(
                [
                    (KeeperId(1), "seed:1".to_owned()),
                    (KeeperId(1), "[fd00::1]:1".to_owned()),
                ],
                MemberLookup::new(
                    Arc::new(EmptyHints),
                    CellId::new("c").unwrap(),
                    vec![Zone::new("a").unwrap()],
                ),
                prefer,
            )
        };
        let discovery = seeded(Family::Ipv6);
        assert_eq!(discovery.prefer(), Family::Ipv6);
        assert_eq!(
            discovery.locate(KeeperId(1)).await.unwrap(),
            owned(&["seed:1", "[fd00::1]:1"])
        );
        let unknown = discovery.locate(KeeperId(2)).await.unwrap_err();
        assert_eq!(unknown.kind(), io::ErrorKind::NotFound);

        discovery.learn([
            hint(1, &["learned:1"], far),
            hint(2, &["[fd00::2]:2", "10.0.0.2:2"], far),
        ]);
        assert_eq!(
            discovery.locate(KeeperId(1)).await.unwrap(),
            owned(&["learned:1"])
        );
        assert_eq!(
            discovery.locate(KeeperId(2)).await.unwrap(),
            owned(&["10.0.0.2:2", "[fd00::2]:2"])
        );

        // An older hint (expiring earlier) does not replace a newer one.
        discovery.learn([hint(2, &["old:2"], far - 1)]);
        assert_eq!(
            discovery.locate(KeeperId(2)).await.unwrap(),
            owned(&["10.0.0.2:2", "[fd00::2]:2"])
        );

        // An expired hint resolves nothing: keeper 3 is unknown, keeper 1
        // falls back to its seed.
        let fresh = seeded(Family::Ipv4);
        assert_eq!(fresh.prefer(), Family::Ipv4);
        fresh.learn([hint(1, &["gone:1"], 1), hint(3, &["gone:3"], 1)]);
        assert_eq!(
            fresh.locate(KeeperId(1)).await.unwrap(),
            owned(&["seed:1", "[fd00::1]:1"])
        );
        assert_eq!(
            fresh.locate(KeeperId(3)).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
