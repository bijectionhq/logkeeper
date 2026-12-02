//! The signed history of the writer's streams, and salvage
//! (`writer-driven-endgame.md`, sections 4.7, 9 and 10.2).
//!
//! Every proof rests on a certified head: one this writer assembled, or one a
//! keeper stored from a piggyback. Leaves, paths and authorities come from any
//! holder, members, learners and lone survivors alike, and every proof is
//! verified against the anchor before it is returned. Data that fails
//! verification is `Corrupted`. Proof reads use no epoch, so any client of the
//! journal can make them.

use std::{collections::HashMap, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{BoxFuture, Epoch, JournalError, Lsn, Page, Result, StreamId};
use journal_history::{
    Anchor, Archive, Authority, CERTIFICATE_SIGNERS, Certificate, Chain, Consistency, Cut, History,
    Inclusion, KeeperRef, Leaf, LinkIndex, Share, Statement, Survivor, TreeHead, merkle::Tree,
};

use sha2::{Digest, Sha256};

use super::{HistoricalPublishedCut, ObservedHead, Writer, authority::Known, head};
use crate::stream::{
    proposer::driver,
    wire::{KeeperId, Reply, Request, Transport as _},
};

/// Most leaves one `Leaves` request asks for.
const LEAF_PAGE: u32 = 1024;

/// What one keeper's answer to a proof read came to.
enum Served<T> {
    Verified(T),
    /// The keeper answered with data that does not verify.
    Corrupted,
    Unavailable,
}

/// The first verified answer, else `Corrupted` when some keeper served data
/// that failed verification, else `Unavailable`.
async fn first_verified<T, F>(keepers: &[KeeperId], ask: impl Fn(KeeperId) -> F) -> Result<T>
where
    F: Future<Output = Served<T>>,
{
    let mut corrupted = false;
    for &keeper in keepers {
        match ask(keeper).await {
            Served::Verified(value) => return Ok(value),
            Served::Corrupted => corrupted = true,
            Served::Unavailable => {}
        }
    }
    Err(if corrupted {
        JournalError::Corrupted
    } else {
        JournalError::Unavailable
    })
}

fn size_of(head: &Certificate) -> Option<Lsn> {
    head.statement.head().map(|tree| Lsn(tree.size))
}

fn assemble_head(chain: &Chain, shares: Vec<(TreeHead, Share)>, size: Lsn) -> Option<Certificate> {
    let mut heads = HashMap::<TreeHead, Vec<Share>>::new();
    for (head, share) in shares {
        if head.size < size.0 {
            continue;
        }
        if let Some(state) = chain.at(head.link)
            && let Some(member) = state
                .ensemble
                .iter()
                .find(|member| member.keeper == share.keeper)
            && share.verify(&Statement::Head(head), &member.key).is_ok()
        {
            let gathered = heads.entry(head).or_default();
            if !gathered.iter().any(|seen| seen.keeper == share.keeper) {
                gathered.push(share);
            }
        }
    }
    heads
        .into_iter()
        .filter(|(_, shares)| shares.len() >= CERTIFICATE_SIGNERS)
        .map(|(head, shares)| Certificate {
            statement: Statement::Head(head),
            shares,
        })
        .filter_map(|certificate| {
            chain
                .verify_head(&certificate)
                .ok()
                .map(|head| (head, certificate))
        })
        .min_by_key(|(head, _)| (head.size, head.link))
        .map(|(_, certificate)| certificate)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrefixObservation {
    Settled,
    Published,
    CurrentGrant,
}

impl Writer {
    /// Read an exact historical prefix from two governing voters, including
    /// when their current promises differ. This is separate from fresh head.
    pub async fn historical_published_cut(&self, stream: StreamId) -> Result<HistoricalPublishedCut> {
        self.witnessed_prefix(stream, PrefixObservation::Settled).await
    }

    /// Certify the published prefix for read-only replay while voters hold a later accepted tail.
    pub async fn historical_read_cut(&self, stream: StreamId) -> Result<HistoricalPublishedCut> {
        self.witnessed_prefix(stream, PrefixObservation::Published).await
    }

    /// Certify the current authority link while ordinary data may await publication.
    pub async fn grant_admission_cut(&self, stream: StreamId) -> Result<HistoricalPublishedCut> {
        self.witnessed_prefix(stream, PrefixObservation::CurrentGrant).await
    }

    async fn witnessed_prefix(&self, stream: StreamId, observation: PrefixObservation) -> Result<HistoricalPublishedCut> {
        let known = self.chain_of(stream).await?;
        let mut calls = FuturesUnordered::from_iter(known.ensemble.iter().copied().map(|keeper| async move {
            let (view, share) = futures::join!(
                head::check_keeper(&self.io, stream, keeper, Epoch(0)),
                self.io.call(keeper, Request::HeadShare { stream }),
            );
            (keeper, view, share)
        }));
        let mut witnesses = Vec::new();
        let mut highest_observed_promise = None;
        while let Some((keeper, view, share)) = calls.next().await {
            let Ok(view) = view else { continue; };
            highest_observed_promise = highest_observed_promise.max(
                view.promised.as_ref().map(|promise| promise.0),
            );
            let Ok(Reply::HeadShare(certificate)) = share else { continue; };
            let (Some(tree), [share]) = (certificate.statement.head(), certificate.shares.as_slice())
            else { continue; };
            if share.keeper != keeper
                || tree.stream != stream
                || tree.size != view.head.0
                || tree.link != view.chain_head
                || (observation != PrefixObservation::Published && (tree.link != known.head || view.chain_head != view.chain_tail))
                || (observation == PrefixObservation::Settled && view.head != view.tail)
            {
                continue;
            }
            let retained = view.retained();
            let prefix = ObservedHead {
                through: view.head,
                first_retained: retained.floor,
                bookmark: retained.bookmark,
                replay: retained.replay.filter(|mark| mark.covers(retained.floor, view.head)),
                retained_bytes: if observation == PrefixObservation::Settled { view.retained_bytes } else { None },
            };
            witnesses.push((prefix, *tree, share.clone()));
        }
        for (index, (prefix, tree, share)) in witnesses.iter().enumerate() {
            for (_, _, other) in witnesses[index + 1..].iter().filter(|(candidate, head, _)| {
                *candidate == *prefix && *head == *tree
            }) {
                let certificate = Certificate {
                    statement: Statement::Head(*tree),
                    shares: vec![share.clone(), other.clone()],
                };
                if known.chain.verify_head(&certificate).is_err() {
                    continue;
                }
                let proof = self.cut_under(&known, certificate, prefix.through, &known.ensemble).await?;
                return Ok(HistoricalPublishedCut { proof, prefix: *prefix, highest_observed_promise });
            }
        }
        Err(JournalError::Unavailable)
    }

    /// Read and verify a retained record against the exact historical cut.
    pub async fn read_historical_record(&self, cut: &Cut, at: Lsn) -> Result<(Bytes, Leaf)> {
        cut.verify(&self.anchor).map_err(|_| JournalError::Corrupted)?;
        if at.0 == 0 || at > cut.end {
            return Err(JournalError::Conflict { head: cut.end });
        }
        let stream = cut.stream();
        let known = self.chain_of(stream).await?;
        let leaf = self.prove(&known, cut, at).await?.leaf;
        let expected = leaf.payload_sha256;
        let bytes = first_verified(&self.proof_order(&known), |keeper| async move {
            let Ok(Reply::Records { records, .. }) = self.io.call(keeper, Request::Read {
                stream, from: at, max: 1, wait_ms: 0,
            }).await else {
                return Served::Unavailable;
            };
            let [(position, bytes)] = records.as_slice() else {
                return if records.is_empty() { Served::Unavailable } else { Served::Corrupted };
            };
            let digest: [u8; 32] = Sha256::digest(bytes).into();
            if *position == at && expected == digest {
                Served::Verified(bytes.clone())
            } else {
                Served::Corrupted
            }
        }).await?;
        Ok((bytes, leaf))
    }

    /// The authority a head under `link` rests on: the journal links through
    /// the genesis's roster link, the genesis, and the stream links through `link`.
    fn authority_through(&self, known: &Known, link: LinkIndex) -> Result<Authority> {
        Ok(Authority {
            journal: self.roster_prefix(&known.genesis)?,
            genesis: known.genesis.clone(),
            links: known
                .certified
                .iter()
                .take_while(|held| held.link.index <= link)
                .cloned()
                .collect(),
        })
    }

    /// The keepers to ask for proofs: the newest ensemble in read order, then
    /// every other keeper that may hold a copy.
    fn proof_order(&self, known: &Known) -> Vec<KeeperId> {
        let mut keepers = self.io.transport.read_order(known.ensemble).to_vec();
        for keeper in self.candidates() {
            if !keepers.contains(&keeper) {
                keepers.push(keeper);
            }
        }
        keepers
    }

    /// The certified head each of `keepers` stored for `stream`.
    async fn stored_heads(
        &self,
        stream: StreamId,
        keepers: &[KeeperId],
    ) -> Vec<(KeeperId, Certificate)> {
        let mut calls = FuturesUnordered::from_iter(keepers.iter().map(|&keeper| async move {
            let check = Request::Check {
                stream,
                epoch: Epoch(0),
            };
            (keeper, self.io.call(keeper, check).await)
        }));
        let mut heads = Vec::new();
        while let Some((keeper, reply)) = calls.next().await {
            if let Ok(Reply::Checked(view)) = reply
                && let Some(certified) = view.certified
            {
                heads.push((keeper, certified));
            }
        }
        heads.sort_by_key(|(keeper, _)| *keeper);
        heads
    }

    async fn head_shares(&self, stream: StreamId, keepers: &[KeeperId]) -> Vec<(TreeHead, Share)> {
        let mut calls = FuturesUnordered::from_iter(keepers.iter().map(|&keeper| async move {
            let reply = self.io.call(keeper, Request::HeadShare { stream }).await;
            let Ok(Reply::HeadShare(proof)) = reply else {
                return None;
            };
            let head = *proof.statement.head()?;
            let [share]: [Share; 1] = proof.shares.try_into().ok()?;
            (head.stream == stream && share.keeper == keeper).then_some((head, share))
        }));
        let mut shares = Vec::new();
        while let Some(reply) = calls.next().await {
            shares.extend(reply);
        }
        shares
    }

    /// A cut at `end` under the certificate `head`: its root at `end` and the
    /// consistency path from there, from the first of `keepers` whose answer
    /// verifies.
    async fn cut_under(
        &self,
        known: &Known,
        head: Certificate,
        end: Lsn,
        keepers: &[KeeperId],
    ) -> Result<Cut> {
        let tree = *head.statement.head().ok_or(JournalError::Corrupted)?;
        let authority = self.authority_through(known, tree.link)?;
        if end.0 == tree.size {
            let cut = Cut {
                head,
                end,
                root: tree.root,
                path: Vec::new(),
                authority,
            };
            return cut
                .verify(&self.anchor)
                .map(|()| cut)
                .map_err(|_| JournalError::Corrupted);
        }
        let stream = known.chain.stream();
        let (head, authority) = (&head, &authority);
        first_verified(keepers, |keeper| async move {
            let request = Request::Consistency {
                stream,
                earlier: end,
                later: Lsn(tree.size),
            };
            let Ok(Reply::Consistency { root, path }) = self.io.call(keeper, request).await else {
                return Served::Unavailable;
            };
            let cut = Cut {
                head: head.clone(),
                end,
                root,
                path,
                authority: authority.clone(),
            };
            match cut.verify(&self.anchor) {
                Ok(()) => Served::Verified(cut),
                Err(_) => Served::Corrupted,
            }
        })
        .await
    }

    /// The smallest certified head of `stream` covering `size` that verifies
    /// under the stream's chain: this writer's own, one a keeper stored, or a
    /// certificate reconstructed from a quorum's locally published heads.
    async fn covering(&self, stream: StreamId, size: Lsn) -> Result<Option<(Known, Certificate)>> {
        let mut known = self.chain_of(stream).await?;
        let mut heads: Vec<Certificate> = self.io.transport.head(stream).into_iter().collect();
        let keepers = self.proof_order(&known);
        heads.extend(
            self.stored_heads(stream, &keepers)
                .await
                .into_iter()
                .map(|(_, head)| head),
        );
        heads.retain(|head| size_of(head).is_some_and(|covered| covered >= size));
        // A head under a link this writer has not verified needs the chain again.
        if heads
            .iter()
            .filter_map(|head| head.statement.head())
            .any(|tree| tree.link > known.head)
        {
            known = self.chain_of(stream).await?;
        }
        if let Some(head) = heads
            .into_iter()
            .filter(|head| known.chain.verify_head(head).is_ok())
            .min_by_key(|head| head.statement.head().map(|tree| (tree.size, tree.link)))
        {
            return Ok(Some((known, head)));
        }
        let shares = self.head_shares(stream, &keepers).await;
        if shares.iter().any(|(head, _)| head.link > known.head) {
            known = self.chain_of(stream).await?;
        }
        let best = assemble_head(&known.chain, shares, size);
        Ok(best.map(|head| (known, head)))
    }

    /// A cut at `size`, once some certified head covers it. On an active
    /// stream that takes at most one certify interval.
    async fn cut_at(&self, stream: StreamId, size: Lsn) -> Result<Cut> {
        let deadline = tokio::time::Instant::now() + driver::RPC_TIMEOUT;
        let mut checked = false;
        loop {
            if let Some((known, head)) = self.covering(stream, size).await? {
                let keepers = self.proof_order(&known);
                return self.cut_under(&known, head, size, &keepers).await;
            }
            // No certified head covers it yet, so it must at least be committed.
            if !checked {
                let current = head::head(self.io.clone(), self.stream(stream).await?).await?;
                if size > current {
                    return Err(JournalError::Conflict { head: current });
                }
                checked = true;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(JournalError::Unavailable);
            }
            let pause = self.io.transport.interval().max(Duration::from_millis(1));
            tokio::time::sleep(pause).await;
        }
    }

    async fn inclusion_at(&self, stream: StreamId, at: Lsn, size: Lsn) -> Result<Inclusion> {
        if at.0 == 0 || at > size {
            return Err(JournalError::Conflict { head: size });
        }
        let cut = self.cut_at(stream, size).await?;
        let known = self.chain_of(stream).await?;
        self.prove(&known, &cut, at).await
    }

    /// The record at `at` under the smallest certified head that covers it,
    /// once one does: the proof of a timed original.
    pub(super) async fn inclusion_covering(&self, stream: StreamId, at: Lsn) -> Result<Inclusion> {
        if at.0 == 0 {
            return Err(JournalError::Conflict { head: at });
        }
        let deadline = tokio::time::Instant::now() + driver::RPC_TIMEOUT;
        loop {
            if let Some((known, head)) = self.covering(stream, at).await? {
                let size = size_of(&head).ok_or(JournalError::Corrupted)?;
                let cut = self.cut_under(&known, head, size, &[]).await?;
                return self.prove(&known, &cut, at).await;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(JournalError::Unavailable);
            }
            let pause = self.io.transport.interval().max(Duration::from_millis(1));
            tokio::time::sleep(pause).await;
        }
    }

    /// The leaf of the committed record at `at`, verified against the anchor
    /// under the smallest certified head that covers it.
    pub(crate) async fn certified_leaf(&self, stream: StreamId, at: Lsn) -> Result<Leaf> {
        Ok(self.inclusion_covering(stream, at).await?.leaf)
    }

    /// The leaf at `at` and its path under `cut`, from the first keeper whose
    /// answer verifies.
    async fn prove(&self, known: &Known, cut: &Cut, at: Lsn) -> Result<Inclusion> {
        let (stream, size) = (cut.stream(), cut.end);
        first_verified(&self.proof_order(known), |keeper| async move {
            let request = Request::Path { stream, at, size };
            let Ok(Reply::Path { leaf, path }) = self.io.call(keeper, request).await else {
                return Served::Unavailable;
            };
            let proof = Inclusion {
                leaf,
                path,
                cut: cut.clone(),
            };
            match proof.verify(&self.anchor) {
                Ok(leaf) if leaf.at == at => Served::Verified(proof),
                _ => Served::Corrupted,
            }
        })
        .await
    }

    async fn consistency_of(&self, earlier: Cut, later: Cut) -> Result<Consistency> {
        if earlier.verify(&self.anchor).is_err() || later.verify(&self.anchor).is_err() {
            return Err(JournalError::Corrupted);
        }
        let stream = earlier.stream();
        if later.stream() != stream || earlier.end > later.end {
            return Err(JournalError::Conflict { head: later.end });
        }
        if earlier.end == later.end {
            // Equal ends need no path, only equal roots.
            let proof = Consistency {
                earlier,
                later,
                path: Vec::new(),
            };
            return proof
                .verify(&self.anchor)
                .map(|()| proof)
                .map_err(|_| JournalError::Corrupted);
        }
        let known = self.chain_of(stream).await?;
        let (earlier, later) = (&earlier, &later);
        first_verified(&self.proof_order(&known), |keeper| async move {
            let request = Request::Consistency {
                stream,
                earlier: earlier.end,
                later: later.end,
            };
            let Ok(Reply::Consistency { path, .. }) = self.io.call(keeper, request).await else {
                return Served::Unavailable;
            };
            let proof = Consistency {
                earlier: earlier.clone(),
                later: later.clone(),
                path,
            };
            match proof.verify(&self.anchor) {
                Ok(()) => Served::Verified(proof),
                Err(_) => Served::Corrupted,
            }
        })
        .await
    }

    /// Every leaf through `cut` from `keeper` alone, verified with the cut.
    async fn archive_from(&self, keeper: KeeperId, cut: &Cut) -> Served<Archive> {
        let stream = cut.stream();
        let mut tree = Tree::<Leaf>::default();
        while tree.size() < cut.end.0 {
            let remaining = cut.end.0 - tree.size();
            let max = remaining.min(u64::from(LEAF_PAGE)) as u32;
            let request = Request::Leaves {
                stream,
                from: Lsn(tree.size() + 1),
                max,
            };
            let Ok(Reply::Leaves { leaves }) = self.io.call(keeper, request).await else {
                return Served::Unavailable;
            };
            if leaves.is_empty() {
                return Served::Unavailable;
            }
            if leaves.len() > max as usize || tree.extend(leaves).is_err() {
                return Served::Corrupted;
            }
        }
        let archive = Archive {
            cut: cut.clone(),
            tree,
        };
        match archive.verify(&self.anchor) {
            Ok(()) => Served::Verified(archive),
            Err(_) => Served::Corrupted,
        }
    }

    async fn archive_at(&self, stream: StreamId, size: Lsn) -> Result<Archive> {
        let cut = self.cut_at(stream, size).await?;
        let known = self.chain_of(stream).await?;
        let cut = &cut;
        first_verified(&self.proof_order(&known), |keeper| {
            self.archive_from(keeper, cut)
        })
        .await
    }

    fn verified_survivor(
        &self,
        known: &Known,
        keeper: KeeperId,
        head: Certificate,
    ) -> Result<Survivor> {
        let tree = head.statement.head().ok_or(JournalError::Corrupted)?;
        let cut = Cut {
            end: Lsn(tree.size),
            root: tree.root,
            path: Vec::new(),
            authority: self.authority_through(known, tree.link)?,
            head,
        };
        Survivor::verified(KeeperRef::new(keeper), cut, &self.anchor)
            .map_err(|_| JournalError::Corrupted)
    }

    /// Every keeper holding the stream with a stored certified head that
    /// verifies, highest cut first. No quorum is needed.
    async fn survivors_of(&self, stream: StreamId) -> Result<Vec<Survivor>> {
        let mut known = self.chain_of(stream).await?;
        let keepers = self.proof_order(&known);
        let heads = self.stored_heads(stream, &keepers).await;
        if heads.iter().any(|(_, head)| {
            head.statement
                .head()
                .is_some_and(|tree| tree.link > known.head)
        }) && let Ok(refreshed) = self.chain_of(stream).await
        {
            known = refreshed;
        }
        let mut survivors: Vec<_> = heads
            .into_iter()
            .filter_map(|(keeper, head)| self.verified_survivor(&known, keeper, head).ok())
            .collect();
        survivors.sort_by_key(|survivor| std::cmp::Reverse(survivor.cut().end()));
        Ok(survivors)
    }

    async fn salvage_read_from(&self, survivor: &Survivor, from: Lsn, max: usize) -> Result<Page> {
        if !survivor.verified_against(&self.anchor) {
            return Err(JournalError::Corrupted);
        }
        let end = survivor.cut().end();
        let remaining = end
            .0
            .checked_sub(from.0)
            .map_or(0, |offset| offset.saturating_add(1));
        let max = remaining.min(u32::try_from(max).unwrap_or(u32::MAX).into()) as u32;
        let request = Request::Read {
            stream: survivor.cut().stream(),
            from,
            max,
            wait_ms: 0,
        };
        let Reply::Records {
            floor,
            records,
            head,
        } = self.io.call(survivor.keeper().keeper(), request).await?
        else {
            return Err(JournalError::Unavailable);
        };
        if floor.0 == 0
            || floor > from
            || records.len() > max as usize
            || records.iter().enumerate().any(|(offset, (at, _))| {
                from.0.checked_add(offset as u64) != Some(at.0) || *at > end || *at > head
            })
        {
            return Err(JournalError::Corrupted);
        }
        if floor.0 - 1 > end.0 {
            return Err(JournalError::Trimmed { floor });
        }
        if head < end || (max != 0 && records.is_empty()) {
            return Err(JournalError::Unavailable);
        }
        Ok(Page {
            floor,
            records,
            head: end,
        })
    }

    async fn salvage_archive_from(&self, survivor: &Survivor) -> Result<Archive> {
        if !survivor.verified_against(&self.anchor) {
            return Err(JournalError::Corrupted);
        }
        match self
            .archive_from(survivor.keeper().keeper(), survivor.cut())
            .await
        {
            Served::Verified(archive) => Ok(archive),
            Served::Corrupted => Err(JournalError::Corrupted),
            Served::Unavailable => Err(JournalError::Unavailable),
        }
    }
}

impl History for Writer {
    fn anchor(&self) -> &Anchor {
        &self.anchor
    }

    fn cut(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Cut>> {
        Box::pin(self.cut_at(stream, size))
    }

    fn inclusion(&self, stream: StreamId, at: Lsn, size: Lsn) -> BoxFuture<'_, Result<Inclusion>> {
        Box::pin(self.inclusion_at(stream, at, size))
    }

    fn consistency(&self, earlier: Cut, later: Cut) -> BoxFuture<'_, Result<Consistency>> {
        Box::pin(self.consistency_of(earlier, later))
    }

    fn archive(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Archive>> {
        Box::pin(self.archive_at(stream, size))
    }

    fn survivors(&self, stream: StreamId) -> BoxFuture<'_, Result<Vec<Survivor>>> {
        Box::pin(self.survivors_of(stream))
    }

    fn salvage_read<'a>(
        &'a self,
        survivor: &'a Survivor,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, Result<Page>> {
        Box::pin(self.salvage_read_from(survivor, from, max))
    }

    fn salvage_archive<'a>(&'a self, survivor: &'a Survivor) -> BoxFuture<'a, Result<Archive>> {
        Box::pin(self.salvage_archive_from(survivor))
    }
}

#[cfg(test)]
mod tests {
    use journal_contract::Identity;
    use journal_history::{CertifiedLink, JournalChain, LinkKind, next_link, sign_round};

    use super::*;
    use crate::stream::{
        keeper::test_signer,
        wire::{test_anchor, test_genesis},
    };

    #[test]
    fn head_shares_must_agree_on_the_exact_published_statement() {
        let keepers = [KeeperId(1), KeeperId(2), KeeperId(3)];
        let genesis = test_genesis(1, keepers);
        let stream = genesis.stream_id();
        let mut chain = JournalChain::new(&test_anchor())
            .genesis(stream, &genesis)
            .unwrap();
        let share =
            |keeper, statement| sign_round(&test_signer(keeper), keeper, &[statement]).remove(0);
        let root = [1; 32];
        let mut seal = |epoch: u64, at: u64| {
            let link = next_link(
                &chain.checkpoint(),
                Epoch(epoch),
                Lsn(at),
                LinkKind::Seal {
                    proposal: epoch.into(),
                    identity: Identity::from_static("urn:logkeeper:client:history"),
                },
            );
            let shares = keepers[..2]
                .iter()
                .map(|&keeper| share(keeper, link.commit()))
                .collect();
            chain.extend(&CertifiedLink { link, shares }).unwrap();
            let state = chain.checkpoint();
            TreeHead {
                stream,
                size: 1,
                root,
                link: state.index,
                digest: state.digest,
            }
        };
        let earlier = seal(1, 0);
        let later = seal(2, 1);
        let different_root = TreeHead {
            root: [2; 32],
            ..later
        };
        let sample = |keeper, head| (head, share(keeper, Statement::Head(head)));
        let first = sample(keepers[0], later);

        for incompatible in [
            sample(keepers[1], earlier),
            sample(keepers[1], different_root),
            first.clone(),
        ] {
            assert!(assemble_head(&chain, vec![first.clone(), incompatible], Lsn(1)).is_none());
        }
        let matching = sample(keepers[1], later);
        let certificate = assemble_head(&chain, vec![first, matching], Lsn(1)).unwrap();
        assert_eq!(chain.verify_head(&certificate), Ok(later));
    }
}
