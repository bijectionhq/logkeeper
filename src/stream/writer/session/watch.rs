//! The writer's placement watch: extend the log away from a tail member that
//! is lost, silent, retired or rekeyed (SPEC §5.3, §5.6). Adding a keeper
//! moves nothing.

use std::{collections::HashMap, sync::Arc};

use journal_contract::next::StreamId;
use journal_history::{KeeperId, kernel::Ballot};
use tokio::{
    sync::mpsc,
    time::{Instant, MissedTickBehavior},
};

use crate::stream::{placement, proposer::watch};

use super::{Command, Log, Session};

/// Placement attempts per due member before waiting for the next tick.
const PLACEMENTS: usize = 3;

pub(super) fn start(
    session: &Arc<Session>,
    state: &Arc<Log>,
    log: StreamId,
    ballot: Ballot,
) -> mpsc::Sender<KeeperId> {
    let (incidents, mut receive) = mpsc::channel(16);
    let session = Arc::downgrade(session);
    let state = state.clone();
    let shutdown = match session.upgrade() {
        Some(session) => session.shutdown.clone(),
        None => return incidents,
    };
    tokio::spawn(async move {
        let mut tick =
            tokio::time::interval_at(Instant::now() + watch::LANE_TIMEOUT, watch::LANE_TIMEOUT);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut silent = HashMap::new();
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tick.tick() => {}
                notice = receive.recv() => {
                    let Some(keeper) = notice else { return; };
                    silent.entry(keeper).or_insert_with(Instant::now);
                    continue;
                }
            }
            let Some(session) = session.upgrade() else {
                return;
            };
            let current = state.holder.read().clone();
            let Some(holder) = current.filter(|holder| holder.ballot() == ballot) else {
                return;
            };
            if holder.closed() {
                return;
            }
            let tail = holder.tail();
            let Ok(roster) = session.roster(tail.genesis.journal, false).await else {
                continue;
            };
            let elapsed = silent
                .iter()
                .map(|(keeper, since): (&KeeperId, &Instant)| (*keeper, since.elapsed()))
                .collect();
            let snapshot = watch::sample(
                &session.transport,
                tail.id,
                &tail.genesis.members,
                &roster.keys(),
                &elapsed,
            )
            .await;
            for ((member, _), health) in tail.genesis.members.iter().zip(&snapshot.health) {
                if matches!(health, watch::Health::Silent { .. }) {
                    silent.entry(member.keeper).or_insert_with(Instant::now);
                } else {
                    silent.remove(&member.keeper);
                }
            }
            // One placement rule for writers and the reconciler's custody class: keep every
            // healthy member, replace every due one in a single extend.
            let status = placement::SegmentStatus {
                members: snapshot.health.iter().map(|health| health.status()).collect(),
                silent_after_ms: watch::LANE_TIMEOUT_MS,
            };
            let Some(due) = placement::due(&tail.genesis, &status).map(|due| due.keeper()) else {
                continue;
            };
            let exclude = snapshot.unavailable.clone();
            for attempt in 0..PLACEMENTS {
                let roster = if attempt == 0 {
                    roster.clone()
                } else {
                    match session.roster(tail.genesis.journal, true).await {
                        Ok(roster) => roster,
                        Err(_) => break,
                    }
                };
                let Some(members) = placement::next_ensemble(
                    roster.entries.iter(),
                    log,
                    &tail.genesis,
                    &status,
                    &exclude,
                ) else {
                    break;
                };
                let next = super::placed(
                    &tail.genesis,
                    tail.genesis.journal,
                    members,
                    roster.at,
                    tail.genesis.writer_scope.clone(),
                    tail.genesis.reader_scope.clone(),
                );
                match holder.invoke(Command::Extend { next }).await {
                    Ok(_) => {
                        silent.remove(&due);
                        break;
                    }
                    // Expired: re-read the roster and re-place (I7).
                    Err(refusal) if refusal.failure == crate::stream::proposer::outcome::Failure::Expired => {
                        continue
                    }
                    Err(_) => break,
                }
            }
        }
    });
    incidents
}
