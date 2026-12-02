//! Recovery ballots and journal-ordered logical writer grants.

use journal_contract::{Epoch, JournalError, Lsn, Result, StreamId};
use journal_history::{
    Cut, Digest, GrantChange, GrantTransition, Link, LinkIndex, LinkKind, WriterGrant,
    grant_identity,
};

use super::{ObservedHead, SealIntent, Writer, head, reconfigure};
use crate::stream::{proposer::driver::RPC_TIMEOUT, wire::Transport};

/// The settled application cut observed under the coordinator's current ballot.
#[derive(Clone, Debug)]
pub struct GrantCut {
    proof: Cut,
    prefix: ObservedHead,
    ballot: Epoch,
    grant: WriterGrant,
}

impl GrantCut {
    pub fn proof(&self) -> &Cut {
        &self.proof
    }
    pub fn prefix(&self) -> ObservedHead {
        self.prefix
    }
    /// The physical ballot that certified this coordinator's cut.
    pub fn ballot(&self) -> Epoch {
        self.ballot
    }

    pub fn grant(&self) -> WriterGrant {
        self.grant
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantOutcome {
    /// A matching command was chosen, possibly by an earlier call.
    Applied(WriterGrant),
    /// The condition was stale or the transition was inadmissible at the cut.
    Changed,
}

impl Writer {
    /// The authenticated identity and proposer nonce used by this writer's grants.
    pub fn grant_actor(&self) -> Digest {
        grant_identity(self.io.transport.identity(), self.io.proposal)
    }

    pub fn funding_authority(&self) -> Digest {
        journal_history::funding_identity(self.io.transport.identity())
    }

    /// Settle the prior accepted history under a new recovery ballot. Keeping
    /// the incumbent's logical grant lets it resume under its own new ballot.
    pub async fn stabilize(&self, id: StreamId) -> Result<GrantCut> {
        if id == self.anchor.stream() {
            return Err(JournalError::Unavailable);
        }
        for attempt in 0..super::MOVES {
            if attempt != 0 {
                // A restart can invalidate an idle connection, or cut assembly
                // can lag a completed stabilization. Reuse an installed ballot.
                if let Ok(cut) = self.grant_cut(id).await {
                    return Ok(cut);
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let known = self.chain_of(id).await?;
            if journal_history::StreamGenesis::is_namespace(&known.genesis) {
                return Err(JournalError::Unavailable);
            }
            let mut stream = self.stream(id).await?;
            if known.head > stream.chain_head() {
                stream = self.rebind(&stream, known.ensemble, Some(known.chain), known.head);
                *stream.links.lock() = known.links;
            }
            let ballot = match self.promised(&stream).await {
                Ok(epoch) => epoch
                    .0
                    .checked_add(1)
                    .map(Epoch)
                    .ok_or(JournalError::Unavailable)?,
                Err(JournalError::Unavailable) => continue,
                Err(error) => return Err(error),
            };
            if let Some(policy) = &self.seal_policy {
                policy.authorize(id, ballot, self.io.transport.identity())?;
            }
            match self.seal_stream_as(&stream, ballot, SealIntent::Managed).await {
                Ok(_) => match self.grant_cut(id).await {
                    Err(JournalError::Unavailable | JournalError::Fenced { .. }) => (),
                    result => return result,
                },
                Err(JournalError::Unavailable | JournalError::Fenced { .. }) => (),
                Err(error) => return Err(error),
            }
        }
        Err(JournalError::Unavailable)
    }

    /// The logical authority in the newest certified chain, without a new promise.
    pub async fn verified_grant(&self, id: StreamId) -> Result<Option<WriterGrant>> {
        Ok(self.chain_of(id).await?.chain.checkpoint().grant)
    }

    /// Obtain the coordinator's current cut without opening a new ballot.
    pub async fn grant_cut(&self, id: StreamId) -> Result<GrantCut> {
        let stream = self.stream(id).await?;
        let active = stream
            .active
            .lock()
            .clone()
            .ok_or(JournalError::Unavailable)?;
        let _placement = active.reconfiguring.read().await;
        let grant = (*active.grant.lock()).ok_or(JournalError::Unavailable)?;
        let through = head::writer(&self.io, &stream, &active).await?;
        let historical = self.historical_published_cut(id).await?;
        let prefix = historical.prefix;
        let proof = historical.proof;
        let chain = proof
            .verified(&self.anchor)
            .map_err(|_| JournalError::Corrupted)?;
        let tree = proof.head.statement.head().ok_or(JournalError::Corrupted)?;
        let tip = chain.at(tree.link).ok_or(JournalError::Corrupted)?;
        if tree.size != through.0
            || tip.ballot != active.epoch
            || tip.index != active.tip().index
            || tip.grant != Some(grant)
        {
            return Err(JournalError::Unavailable);
        }
        Ok(GrantCut {
            proof,
            prefix,
            ballot: active.epoch,
            grant,
        })
    }

    /// Order a grant transition at the stabilized cut. A timeout is an
    /// unknown outcome. Reuse the operation ID with the same command after
    /// recovering the stream to resolve it.
    pub async fn change_grant(
        &self,
        cut: &GrantCut,
        operation: u128,
        change: GrantChange,
    ) -> Result<GrantOutcome> {
        let id = cut.proof.stream();
        let stream = self.stream(id).await?;
        let _mutation = stream.mutation.lock().await;
        let active = stream
            .active
            .lock()
            .clone()
            .ok_or(JournalError::Unavailable)?;
        let _placement = active.reconfiguring.write().await;
        let command = GrantTransition {
            operation,
            actor: self.grant_actor(),
            expected: cut.grant.generation,
            floor: cut.prefix.first_retained,
            bookmark: cut.prefix.bookmark,
            change,
        };
        // A recovered operation is looked up before considering the new cut.
        let links = active.chain();
        if let Some((index, prior)) = links.iter().enumerate().find(
            |(_, link)| matches!(link.kind, LinkKind::Grant(prior) if prior.operation == operation),
        ) {
            let LinkKind::Grant(prior_command) = prior.kind else {
                unreachable!()
            };
            let same_authority = matches!(change, GrantChange::Recommission { .. } | GrantChange::Pause { .. }
                | GrantChange::Resume { .. } | GrantChange::ReplacePausedRoster { .. })
                && links[..index].iter().rev().find_map(|link| match &link.kind {
                    LinkKind::Stabilize { identity, .. } => Some(identity),
                    _ => None,
                }).is_some_and(|identity| identity == self.io.transport.identity());
            if prior_command.change != change || (prior_command.actor != command.actor && !same_authority) {
                return Ok(GrantOutcome::Changed);
            }
            if prior.index > active.tip().index {
                tokio::time::timeout(RPC_TIMEOUT, reconfigure::settle(&stream, &active, prior))
                    .await
                    .map_err(|_| JournalError::Unavailable)??;
                *active.grant.lock() = WriterGrant::from_links(active.chain().iter());
            }
            let applied = WriterGrant::from_links(links[..=index].iter()).ok_or(JournalError::Corrupted)?;
            return Ok(GrantOutcome::Applied(applied));
        }
        if active.recovery.is_closed() {
            return Err(JournalError::Conflict { head: active.head() });
        }
        let authority = journal_history::funding_identity(self.io.transport.identity());
        let Some(next) = cut.grant.apply(command, cut.prefix.through, authority) else {
            return Ok(GrantOutcome::Changed);
        };
        let tree = cut
            .proof
            .head
            .statement
            .head()
            .ok_or(JournalError::Corrupted)?;
        let tip = active.tip();
        if cut.ballot != active.epoch || tree.link != tip.index || tree.digest != tip.digest() {
            return Ok(GrantOutcome::Changed);
        }
        let link = {
            let mut state = active.state.lock();
            if state.proposer.assigned() != cut.prefix.through || state.proposer.tip() != tip.index
            {
                return Ok(GrantOutcome::Changed);
            }
            let link = Link {
                stream: id,
                index: LinkIndex(
                    tip.index
                        .0
                        .checked_add(1)
                        .ok_or(JournalError::Unavailable)?,
                ),
                previous: tree.digest,
                epoch: active.epoch,
                at: cut.prefix.through,
                kind: LinkKind::Grant(command),
            };
            self.io.transport.propose(id, link.clone());
            state.proposer.append_link(link.clone())?;
            link
        };
        active.wake();
        tokio::time::timeout(RPC_TIMEOUT, reconfigure::settle(&stream, &active, &link))
            .await
            .map_err(|_| JournalError::Unavailable)??;
        *active.grant.lock() = Some(next);
        Ok(GrantOutcome::Applied(next))
    }

    /// The logical writer can rebind after an unrelated coordinator advanced
    /// the physical ballot. A changed grant fences the old writer.
    pub async fn resume_grant(&self, id: StreamId, generation: Epoch) -> Result<Lsn> {
        let cut = match self.grant_cut(id).await {
            Ok(cut) => cut,
            Err(JournalError::Unavailable | JournalError::Fenced { .. }) => {
                self.stabilize(id).await?
            }
            Err(error) => return Err(error),
        };
        if cut.grant.generation != generation || !cut.grant.holds(self.grant_actor()) {
            return if cut.grant.generation > generation {
                Err(JournalError::Fenced {
                    current: cut.grant.generation,
                })
            } else {
                Err(JournalError::Unavailable)
            };
        }
        Ok(cut.prefix.through)
    }
}
