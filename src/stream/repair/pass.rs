//! Execute one takeover pass using the verified policy's decisions.

use std::{collections::BTreeSet, time::Duration};

use journal_history::{KeeperId, StreamId};
use tokio::sync::Mutex;

use super::{
    assessment::{Assessment, Silence},
    authority::Basis,
    client::Driver,
    custodian::{Attempt, Custodian},
    decide::Decision,
    discovery::Discovery,
};

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Result {
    Healthy,
    Active,
    Unknown,
    Degraded,
    Lost,
    Failed,
    Discarded { copies: usize },
    Restored { epoch: u64, discarded: usize },
}

#[derive(Default)]
pub(crate) struct Report {
    pub(crate) incomplete_listings: Vec<KeeperId>,
    pub(crate) results: Vec<(StreamId, Result)>,
}

pub(crate) struct Repairer {
    custodian: Custodian,
    keepers: Vec<KeeperId>,
    lane_timeout: Duration,
    retries: u8,
    silent_since: Mutex<Silence>,
}

impl Repairer {
    pub(super) fn new(
        driver: Driver,
        keepers: Vec<KeeperId>,
        lane_timeout: Duration,
        retries: u8,
    ) -> Self {
        Self {
            custodian: Custodian(driver),
            keepers,
            lane_timeout,
            retries,
            silent_since: Mutex::default(),
        }
    }

    pub(crate) async fn pass(&self) -> Report {
        let mut silence = self.silent_since.lock().await;
        let discovery = Discovery::collect(&self.custodian.0, &self.keepers).await;
        let mut results = Vec::with_capacity(discovery.copies.len());
        for (&stream, holders) in &discovery.copies {
            let result = self.repair(stream, holders, &discovery, &mut silence).await;
            results.push((stream, result));
        }
        silence.retain(|(stream, _), _| discovery.copies.contains_key(stream));
        Report {
            incomplete_listings: discovery.incomplete_listings,
            results,
        }
    }

    async fn repair(
        &self,
        stream: StreamId,
        holders: &BTreeSet<KeeperId>,
        discovery: &Discovery,
        silence: &mut Silence,
    ) -> Result {
        let driver = &self.custodian.0;
        let Some(known) = driver.authority(stream).await else {
            return Result::Unknown;
        };
        let copies = Discovery::probe(driver, stream, known.chain().ensemble(), holders).await;
        let Some(assessment) = Assessment::new(
            known.chain(),
            discovery,
            holders,
            &copies,
            silence,
            self.lane_timeout,
        ) else {
            return Result::Failed;
        };
        self.act(&known, &assessment).await
    }

    async fn act(&self, known: &Basis, assessment: &Assessment<'_>) -> Result {
        let mut last = None;
        let mut attempt: Option<Attempt> = None;
        let mut retries = self.retries;
        loop {
            match assessment.decide(last, attempt.as_ref(), retries) {
                Decision::Healthy => return Result::Healthy,
                Decision::Active => return Result::Active,
                Decision::Unknown => return Result::Unknown,
                Decision::Degraded => return Result::Degraded,
                Decision::Lost => return Result::Lost,
                Decision::Failed => return Result::Failed,
                Decision::Discard(keepers) => {
                    let mut copies = 0;
                    for &keeper in keepers {
                        if self.custodian.discard_orphan(known, keeper).await {
                            copies += 1;
                        }
                    }
                    return Result::Discarded { copies };
                }
                Decision::Seal { epoch } => {
                    let fresh = attempt.insert(self.custodian.start(known, epoch));
                    last = Some(self.custodian.seal(fresh).await);
                }
                Decision::RetrySame => {
                    let Some(current) = &mut attempt else {
                        return Result::Failed;
                    };
                    retries -= 1;
                    last = Some(self.custodian.seal(current).await);
                }
                Decision::Reconfigure { cause, destination } => {
                    let Some(current) = &mut attempt else {
                        return Result::Failed;
                    };
                    let discarded = self
                        .custodian
                        .reconfigure(known, current, cause, destination)
                        .await;
                    return match discarded {
                        Some(discarded) => Result::Restored {
                            epoch: current.epoch(),
                            discarded,
                        },
                        None => Result::Unknown,
                    };
                }
            }
        }
    }
}
