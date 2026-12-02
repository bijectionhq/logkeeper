//! Collect certificates and publish them independently of contract replies.

use std::sync::Arc;

use journal_contract::next::StreamId;
use journal_history::kernel::Ballot;
use tokio::sync::mpsc;

use super::{Command, Session, Stream};

pub(super) fn start(
    session: &Session,
    state: &Arc<Stream>,
    stream: StreamId,
    ballot: Ballot,
) -> mpsc::Sender<()> {
    let (refresh, mut receive) = mpsc::channel(1);
    let proofs = session.proofs.clone();
    let state = state.clone();
    session.spawn(async move {
        while receive.recv().await.is_some() {
            let current = state.holder.read().clone();
            let Some(holder) = current.filter(|holder| holder.ballot() == ballot) else {
                return;
            };
            if proofs.locate(stream, &state.authority).await.is_ok() {
                let _ = holder.call(Command::Publish).await;
            }
        }
    });
    refresh
}
