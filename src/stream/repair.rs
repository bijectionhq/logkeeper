//! Automatic repair of writer-driven streams after a keeper is lost.
//!
//! Interim (P9 rewrites the repairer, `writer-driven-endgame.md` section 5.6):
//! the repairer is an ordinary writer with its own identity. For each stream
//! whose ensemble names the lost keeper, it seals at a fresh epoch above every
//! promise it observed and then calls the same `Writer::reconfigure_lost` a
//! live writer uses, which chooses a spare from the verified roster, catches
//! it up and commits the `Reconfigure` link on both ensembles. Safety rests on
//! the keeper rules alone: epochs fence other proposers, including a live
//! writer, and time only decides when to start.

use std::collections::BTreeMap;

use journal_contract::{Journal, JournalError};

use crate::stream::{
    proposer::driver,
    wire::*,
    writer::{Reconfiguration, Writer},
};

#[cfg(feature = "stream")]
mod daemon;
#[cfg(feature = "stream")]
pub use daemon::{Config, KeeperEntry, USAGE, command};

/// Fresh-epoch attempts per stream in one pass when another proposer fences the repairer.
const ATTEMPTS: usize = 3;

/// What happened to one stream.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The stream no longer names the lost keeper. `epoch` is the repairer's seal.
    Reconfigured { epoch: Epoch },
    /// No roster keeper qualifies as a spare.
    Degraded,
    /// A second member of the stream's ensemble is lost too.
    Lost,
    /// The change did not complete. A later pass retries it; the protocol keeps
    /// every partial state safe and resumable.
    Failed(String),
}

#[derive(Debug, Default)]
pub struct Report {
    /// Streams found on reachable keepers whose ensemble names the lost keeper.
    pub listed: usize,
    pub outcomes: Vec<(StreamId, Outcome)>,
}

impl Report {
    /// The streams that still need a pass.
    pub fn pending(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|(_, outcome)| matches!(outcome, Outcome::Degraded | Outcome::Failed(_)))
            .count()
    }
}

/// Move every stream off `lost`. `keepers` are the keepers to list streams
/// on, and `unavailable` lists keepers that must not be asked, such as
/// keepers that are also declared lost.
pub async fn repair_lost(
    transport: &dyn Transport,
    writer: &Writer,
    keepers: &[KeeperId],
    lost: KeeperId,
    unavailable: &[KeeperId],
) -> Report {
    let streams = affected(transport, keepers, lost, unavailable).await;
    let mut report = Report {
        listed: streams.len(),
        outcomes: Vec::with_capacity(streams.len()),
    };
    for stream in streams.into_keys() {
        let outcome = repair_stream(transport, writer, keepers, lost, stream).await;
        report.outcomes.push((stream, outcome));
    }
    report
}

/// The streams whose ensemble names `lost`, as listed by every reachable keeper.
pub async fn affected(
    transport: &dyn Transport,
    keepers: &[KeeperId],
    lost: KeeperId,
    unavailable: &[KeeperId],
) -> BTreeMap<StreamId, [KeeperId; 3]> {
    let mut found = BTreeMap::new();
    for &keeper in keepers {
        if keeper == lost || unavailable.contains(&keeper) {
            continue;
        }
        let mut after = StreamId(0);
        loop {
            let request = Request::List {
                cursor: after,
                member: lost,
                max: LIST_MAX,
            };
            let reply =
                tokio::time::timeout(driver::RPC_TIMEOUT, transport.call(keeper, request)).await;
            let Ok(Ok(Reply::Listed { streams })) = reply else {
                break;
            };
            let complete = streams.len() < LIST_MAX as usize;
            for (stream, ensemble) in &streams {
                if *stream <= after {
                    break;
                }
                found.entry(*stream).or_insert(*ensemble);
            }
            match streams.last() {
                Some((last, _)) if !complete && *last > after => after = *last,
                _ => break,
            }
        }
    }
    found
}

/// The highest epoch any reachable keeper of `keepers` promised for `stream`.
async fn promised(transport: &dyn Transport, keepers: &[KeeperId], stream: StreamId) -> Epoch {
    futures::future::join_all(
        keepers
            .iter()
            .map(|&keeper| check(transport, keeper, stream)),
    )
    .await
    .iter()
    .flatten()
    .filter_map(|view| view.promised.as_ref().map(|(epoch, ..)| *epoch))
    .max()
    .unwrap_or(Epoch(0))
}

/// Seal one stream above every promise a reachable keeper reports, then
/// replace `lost`.
pub async fn repair_stream(
    transport: &dyn Transport,
    writer: &Writer,
    keepers: &[KeeperId],
    lost: KeeperId,
    stream: StreamId,
) -> Outcome {
    let mut floor = promised(transport, keepers, stream).await;
    let mut last = String::new();
    for _ in 0..ATTEMPTS {
        let Some(epoch) = floor.0.checked_add(1).map(Epoch) else {
            return Outcome::Failed("epoch space exhausted".into());
        };
        match writer.seal(stream, epoch).await {
            Ok(_) => {}
            Err(JournalError::Fenced { current }) if current >= epoch => {
                // Another proposer holds a higher promise. Seal above it.
                last = format!("fenced by epoch {}", current.0);
                floor = current;
                continue;
            }
            Err(JournalError::Unavailable) => {
                // A keeper of an ensemble the stream's history names may hold
                // a higher promise; a fence reported by one keeper is no
                // definite refusal. Seal above every promise seen again.
                last = "seal: Unavailable".into();
                floor = floor.max(promised(transport, keepers, stream).await);
                continue;
            }
            Err(error) => return Outcome::Failed(format!("seal: {error}")),
        }
        return match writer.reconfigure_lost(stream, lost).await {
            Ok(Reconfiguration::Reconfigured) => Outcome::Reconfigured { epoch },
            Ok(Reconfiguration::Degraded) => Outcome::Degraded,
            Ok(Reconfiguration::Lost) => Outcome::Lost,
            Err(JournalError::Fenced { current }) => {
                last = format!("fenced by epoch {}", current.0);
                floor = current;
                continue;
            }
            Err(error) => Outcome::Failed(format!("reconfigure: {error}")),
        };
    }
    Outcome::Failed(last)
}

async fn check(
    transport: &dyn Transport,
    keeper: KeeperId,
    stream: StreamId,
) -> Option<StreamView> {
    let request = Request::Check {
        stream,
        epoch: Epoch(0),
    };
    match tokio::time::timeout(driver::RPC_TIMEOUT, transport.call(keeper, request)).await {
        Ok(Ok(Reply::Checked(view))) => Some(view),
        _ => None,
    }
}
