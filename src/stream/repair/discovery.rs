//! Enumerate live, departed, and quarantined keeper copies.

use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use journal_history::{
    KeeperId, StreamId,
    kernel::{Ballot, Ensemble},
};

use super::{DEFAULT_CONCURRENCY, client::Driver};

pub(super) enum CopyProbe {
    Live {
        promised: Option<Ballot>,
        idle_ms: u64,
    },
    Departed,
    Gone,
    Silent,
}

impl CopyProbe {
    pub(super) fn quiet_before_tip(&self, epoch: u64, quiet_ms: u64) -> bool {
        matches!(self, Self::Live { promised: Some(ballot), idle_ms }
            if ballot.epoch < epoch && *idle_ms >= quiet_ms)
    }
}

pub(super) struct ListPage {
    pub(super) streams: Vec<StreamId>,
    pub(super) next: Option<StreamId>,
}

pub(super) struct Discovery {
    keepers: Vec<KeeperId>,
    pub(super) copies: BTreeMap<StreamId, BTreeSet<KeeperId>>,
    pub(super) incomplete_listings: Vec<KeeperId>,
}

impl Discovery {
    pub(super) fn completed_listing(&self, keeper: KeeperId) -> bool {
        self.keepers.binary_search(&keeper).is_ok()
            && self.incomplete_listings.binary_search(&keeper).is_err()
    }

    pub(super) async fn collect(driver: &Driver, keepers: &[KeeperId]) -> Self {
        let mut keepers = keepers.to_vec();
        keepers.extend(driver.enrolled_keepers().await);
        keepers.sort_unstable();
        keepers.dedup();
        let mut copies = BTreeMap::<StreamId, BTreeSet<KeeperId>>::new();
        let mut incomplete_listings = Vec::new();
        let mut listings = stream::iter(keepers.iter().copied())
            .map(|keeper| Self::listed(driver, keeper))
            .buffer_unordered(DEFAULT_CONCURRENCY.get());
        while let Some((keeper, streams, complete)) = listings.next().await {
            for stream in streams {
                copies.entry(stream).or_default().insert(keeper);
            }
            if !complete {
                incomplete_listings.push(keeper);
            }
        }
        incomplete_listings.sort_unstable();
        drop(listings);
        Self {
            keepers,
            copies,
            incomplete_listings,
        }
    }

    pub(super) async fn probe(
        driver: &Driver,
        stream_id: StreamId,
        ensemble: &Ensemble,
        holders: &BTreeSet<KeeperId>,
    ) -> BTreeMap<KeeperId, CopyProbe> {
        let nodes: BTreeSet<_> = holders
            .iter()
            .copied()
            .chain(ensemble.iter().map(|(member, _)| member.keeper))
            .collect();
        stream::iter(nodes)
            .map(|keeper| async move { (keeper, driver.probe(keeper, stream_id).await) })
            .buffer_unordered(DEFAULT_CONCURRENCY.get())
            .collect()
            .await
    }

    async fn listed(driver: &Driver, keeper: KeeperId) -> (KeeperId, Vec<StreamId>, bool) {
        let mut cursor = None;
        let mut streams = Vec::new();
        while let Some(page) = driver.list(keeper, cursor).await {
            let mut previous = cursor;
            let ordered = page.streams.iter().all(|&stream| {
                let later = previous.is_none_or(|after| stream > after);
                previous = Some(stream);
                later
            });
            if !ordered || (page.next.is_some() && (page.next == cursor || page.next != previous)) {
                break;
            }
            streams.extend(page.streams);
            cursor = page.next;
            if cursor.is_none() {
                return (keeper, streams, true);
            }
        }
        (keeper, streams, false)
    }
}
