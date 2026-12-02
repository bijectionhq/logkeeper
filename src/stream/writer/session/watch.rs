use std::{collections::HashMap, sync::Arc};

use journal_contract::next::StreamId;
use journal_history::{KeeperId, kernel::Ballot};
use tokio::{
    sync::mpsc,
    time::{Instant, MissedTickBehavior},
};

use crate::stream::{placement::MemberStatus, proposer::watch};

use super::{HolderHandle, Session, Stream, Writer};

pub(super) fn start(
    session: &Session,
    state: &Arc<Stream>,
    stream: StreamId,
    ballot: Ballot,
) -> mpsc::Sender<KeeperId> {
    let (incidents, mut receive) = mpsc::channel(16);
    let proofs = session.proofs.clone();
    let transport = session.transport.clone();
    let state = state.clone();
    session.spawn(async move {
        let mut tick =
            tokio::time::interval_at(Instant::now() + watch::LANE_TIMEOUT, watch::LANE_TIMEOUT);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut silent = HashMap::new();
        loop {
            tokio::select! {
                biased;
                _ = tick.tick() => {}
                notice = receive.recv() => {
                    let Some(keeper) = notice else { return; };
                    silent.entry(keeper).or_insert_with(Instant::now);
                    continue;
                }
            }
            let current = state.holder.read().clone();
            let Some(holder) = current.filter(|holder| holder.ballot() == ballot) else {
                return;
            };
            let Ok(mut basis) = proofs.watch_basis(stream, &state.authority).await else {
                continue;
            };
            if !holder.has_ensemble(basis.chain().ensemble()) {
                // A move may already be visible to the holder. Refresh its
                // certified chain before making decisions about those members.
                let Ok(next) = proofs.locate(stream, &state.authority).await else {
                    continue;
                };
                if !holder.has_ensemble(next.chain().ensemble()) {
                    continue;
                }
                basis = next;
            }
            let chain = basis.chain();
            let elapsed = silent
                .iter()
                .map(|(keeper, since)| (*keeper, since.elapsed()))
                .collect();
            let snapshot = watch::sample(&transport, chain, &elapsed).await;
            for ((member, _), status) in chain.ensemble().iter().zip(&snapshot.status) {
                if matches!(status, MemberStatus::Silent { .. }) {
                    silent.entry(member.keeper).or_insert_with(Instant::now);
                } else {
                    silent.remove(&member.keeper);
                }
            }
            if state.holder.read().as_ref().map(HolderHandle::ballot) != Some(ballot) {
                return;
            }
            let _ = Writer::watch_holder(
                &holder,
                chain,
                &snapshot.status,
                &snapshot.unavailable,
                watch::LANE_TIMEOUT_MS,
            )
            .await;
        }
    });
    incidents
}
