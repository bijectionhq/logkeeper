//! The writer's authority: the verified journal chain, stream geneses and
//! verified stream chains (`writer-driven-endgame.md`, sections 4.1, 4.2 and 5.5).

use std::sync::Arc;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{Genesis, JournalError, Result, StreamId};
use journal_history::{Anchor, Chain, Ensemble, JournalChain, JournalId, Link, LinkIndex, StreamGenesis, genesis, namespace_genesis};

use super::{KeeperId, Reply, Request, Writer};
use crate::stream::{
    placement,
    proposer::refusal,
    wire::{CertifiedLink, Transport as _},
};

/// The newest verified journal chain.
pub(super) struct VerifiedJournal {
    chain: JournalChain,
    /// The verified journal links from link 1, with their certificates.
    links: Vec<CertifiedLink>,
    /// A keeper has served the anchored journal stream.
    served: bool,
}

impl VerifiedJournal {
    pub(super) fn new(anchor: &Anchor) -> Self {
        Self {
            chain: JournalChain::new(anchor),
            links: Vec::new(),
            served: false,
        }
    }

    fn learn(&mut self, reports: &[Vec<CertifiedLink>]) {
        loop {
            let chain = self.chain.chain();
            let next = LinkIndex(chain.checkpoint().index.0 + 1);
            let Some(link) = candidates(reports, next)
                .into_iter()
                .filter_map(|link| certify(chain, link))
                .find(|link| self.chain.clone().extend(link).is_ok())
            else {
                break;
            };
            self.chain.extend(&link).expect("the link verified");
            self.links.push(link);
        }
    }
}

/// A stream's authority as the writer knows it: the longest chain whose
/// links verify. Every keeper keeps its own share of each link it commits and
/// serves it with `Chain`, so the shares two members serve certify any
/// committed link, even one whose writer stopped before piggybacking its
/// certificate. No keeper can redirect a writer.
#[derive(Clone)]
pub(super) struct Known {
    pub(super) genesis: Genesis,
    pub(super) chain: Chain,
    pub(super) head: LinkIndex,
    pub(super) ensemble: [KeeperId; 3],
    pub(super) deleted: bool,
    /// The verified links from link 1.
    pub(super) links: Vec<Link>,
    /// The same links with the shares that certify them.
    pub(super) certified: Vec<CertifiedLink>,
}

impl Known {
    /// Verify the links after `start` that keepers served, merging each
    /// link's shares across every keeper that served it.
    pub(super) fn merged(genesis: Genesis, start: Chain, reports: &[Vec<CertifiedLink>]) -> Self {
        let mut chain = start;
        let mut certified: Vec<CertifiedLink> = Vec::new();
        loop {
            let next = LinkIndex(chain.checkpoint().index.0 + 1);
            let Some(link) = candidates(reports, next)
                .into_iter()
                .filter_map(|link| certify(&chain, link))
                .find(|link| chain.clone().extend(link).is_ok())
            else {
                break;
            };
            chain.extend(&link).expect("the link verified");
            certified.push(link);
        }
        let state = chain.checkpoint();
        Self {
            genesis,
            head: state.index,
            ensemble: keepers(&chain),
            deleted: state.deleted,
            links: certified.iter().map(|link| link.link.clone()).collect(),
            certified,
            chain,
        }
    }
}

/// The links at `index` that keepers served, each with the shares every
/// keeper served for it.
fn candidates(reports: &[Vec<CertifiedLink>], index: LinkIndex) -> Vec<CertifiedLink> {
    let mut candidates: Vec<CertifiedLink> = Vec::new();
    for link in reports
        .iter()
        .flatten()
        .filter(|link| link.link.index == index)
    {
        match candidates.iter_mut().find(|held| held.link == link.link) {
            Some(held) => {
                for share in &link.shares {
                    if !held.shares.iter().any(|seen| seen.keeper == share.keeper) {
                        held.shares.push(share.clone());
                    }
                }
            }
            None => candidates.push(link.clone()),
        }
    }
    candidates
}

/// `link` with only the shares that verify under the ensemble before it,
/// one per member, or `None` when fewer than a certificate's worth remain.
/// A keeper serving a bad share cannot spoil the others'.
fn certify(chain: &Chain, mut link: CertifiedLink) -> Option<CertifiedLink> {
    let ensemble = chain.checkpoint().ensemble;
    let statement = link.link.commit();
    link.shares.retain(|share| {
        ensemble
            .iter()
            .find(|member| member.keeper == share.keeper)
            .is_some_and(|member| share.verify(&statement, &member.key).is_ok())
    });
    (link.shares.len() >= journal_history::CERTIFICATE_SIGNERS).then_some(link)
}

impl Writer {
    /// A fresh genesis for a new stream: this writer's journal and identity,
    /// a random nonce, and one keeper per zone of the newest verified roster,
    /// chosen by a rendezvous hash of the nonce. Record it before `create`.
    pub async fn genesis(&self) -> Result<Genesis> {
        self.place_genesis(genesis).await
    }

    /// A commissioned namespace whose stream serializes opening decisions for its exact keys.
    pub async fn namespace_genesis(&self) -> Result<Genesis> {
        self.place_genesis(namespace_genesis).await
    }

    async fn place_genesis(
        &self, build: fn(JournalId, &journal_contract::Identity, u128, LinkIndex, &Ensemble) -> Genesis,
    ) -> Result<Genesis> {
        self.refresh_journal().await;
        let (roster, link) = {
            let journal = self.journal.lock();
            let link = journal.chain.chain().checkpoint().index;
            (journal.chain.roster_tip().clone(), link)
        };
        let nonce = uuid::Uuid::new_v4().as_u128();
        let ensemble = placement::place(roster.iter(), nonce).ok_or(JournalError::Unavailable)?;
        Ok(build(
            self.anchor.journal(),
            self.io.transport.identity(),
            nonce,
            link,
            &ensemble,
        ))
    }

    /// Extend the verified journal chain with the certified links a journal
    /// keeper serves. Nothing a keeper serves is trusted unverified.
    pub(super) async fn refresh_journal(&self) {
        let (keepers, from) = {
            let journal = self.journal.lock();
            let tip = journal.chain.chain().checkpoint();
            // A keeper serves the links after `from`.
            (tip.ensemble.map(|member| member.keeper), tip.index)
        };
        let stream = self.anchor.stream();
        let mut calls = FuturesUnordered::from_iter(
            keepers.map(|keeper| self.io.call(keeper, Request::Chain { stream, from })),
        );
        // Each keeper serves its own share of a link it committed: merge the
        // shares every journal member served before verifying.
        let mut reports: Vec<Vec<CertifiedLink>> = Vec::new();
        while let Some(reply) = calls.next().await {
            let Ok(Reply::Chain { genesis, links, .. }) = reply else {
                continue;
            };
            if &genesis != self.anchor.genesis() {
                continue;
            }
            reports.push(links);
        }
        if reports.is_empty() {
            return;
        }
        let mut journal = self.journal.lock();
        journal.served = true;
        journal.learn(&reports);
    }

    /// The verified journal links through the genesis's roster link.
    pub(super) fn roster_prefix(&self, genesis: &Genesis) -> Result<Vec<CertifiedLink>> {
        let fields = StreamGenesis::parse(genesis).map_err(|_| JournalError::Unavailable)?;
        let through =
            usize::try_from(fields.roster_link.0).map_err(|_| JournalError::Unavailable)?;
        self.journal
            .lock()
            .links
            .get(..through)
            .map(<[_]>::to_vec)
            .ok_or(JournalError::Unavailable)
    }

    /// The chain a genesis starts, checked against the stream ID, this
    /// writer's journal and the roster at its roster link.
    pub(super) async fn verify_genesis(
        &self,
        stream: StreamId,
        genesis: &Genesis,
    ) -> Result<Chain> {
        // The journal stream's genesis is the anchor.
        if stream == self.anchor.stream() {
            return if genesis == self.anchor.genesis() {
                Ok(JournalChain::new(&self.anchor).chain().clone())
            } else {
                Err(JournalError::Unavailable)
            };
        }
        let fields = StreamGenesis::parse(genesis).map_err(|_| JournalError::Unavailable)?;
        if genesis.stream_id() != stream || fields.journal != self.anchor.journal() {
            return Err(JournalError::Unavailable);
        }
        let known = |writer: &Self| {
            let journal = writer.journal.lock();
            journal.chain.roster(fields.roster_link).is_some()
        };
        if !known(self) {
            self.refresh_journal().await;
        }
        let journal = self.journal.lock();
        journal
            .chain
            .genesis(stream, genesis)
            .map_err(|_| JournalError::Unavailable)
    }

    /// Find a stream this writer has not seen, or find where it moved: ask
    /// every roster keeper for its chain and keep the longest that verifies.
    /// A keeper cannot redirect the writer, because every link is verified.
    pub(super) async fn locate(&self, stream: StreamId) -> Result<Known> {
        match self.chain_of(stream).await {
            Ok(known) if known.deleted => Err(JournalError::Deleted),
            result => result,
        }
    }

    /// The stream's longest verified chain, from the genesis and links that
    /// every candidate keeper serves.
    pub(super) async fn chain_of(&self, stream: StreamId) -> Result<Known> {
        self.chain_of_with(stream, Vec::new()).await
    }

    /// [`Self::chain_of`], also merging links reported otherwise, such as
    /// those a `Stale` refusal sent.
    pub(super) async fn chain_of_with(
        &self,
        stream: StreamId,
        mut reports: Vec<Vec<CertifiedLink>>,
    ) -> Result<Known> {
        self.refresh_journal().await;
        // The journal stream's chain is the verified journal chain, whose
        // links verify against the roster.
        if stream == self.anchor.stream() {
            let journal = self.journal.lock();
            if !journal.served {
                return Err(JournalError::NotFound);
            }
            let chain = journal.chain.chain().clone();
            let state = chain.checkpoint();
            return Ok(Known {
                genesis: self.anchor.genesis().clone(),
                head: state.index,
                ensemble: keepers(&chain),
                deleted: state.deleted,
                links: journal.links.iter().map(|link| link.link.clone()).collect(),
                certified: journal.links.clone(),
                chain,
            });
        }
        let keepers = self.candidates();
        let mut calls = FuturesUnordered::from_iter(keepers.iter().map(|&keeper| {
            self.io.call(
                keeper,
                Request::Chain {
                    stream,
                    from: LinkIndex(0),
                },
            )
        }));
        let mut start: Option<(Genesis, Chain)> = None;
        let mut errors = Vec::new();
        while let Some(reply) = calls.next().await {
            match reply {
                Ok(Reply::Chain {
                    genesis,
                    links,
                    roster,
                }) if genesis.stream_id() == stream => {
                    if start.as_ref().is_some_and(|(selected, _)| selected != &genesis) {
                        continue;
                    }
                    if let Some(last) = roster.last() {
                        let mut journal = self.journal.lock();
                        if last.link.index > journal.chain.chain().checkpoint().index {
                            journal.learn(&[roster]);
                        }
                    }
                    if start.is_none() {
                        match self.verify_genesis(stream, &genesis).await {
                            Ok(chain) => start = Some((genesis, chain)),
                            Err(_) => continue,
                        }
                    }
                    reports.push(links);
                }
                Ok(_) => errors.push(JournalError::Unavailable),
                Err(error) => errors.push(error),
            }
        }
        match start {
            Some((genesis, start)) => Ok(Known::merged(genesis, start, &reports)),
            None => match refusal(&errors) {
                error @ (JournalError::NotFound | JournalError::Deleted) => Err(error),
                _ => Err(JournalError::Unavailable),
            },
        }
    }

    /// Every keeper that may hold a copy: the roster and the configured keepers.
    pub(super) fn candidates(&self) -> Vec<KeeperId> {
        let journal = self.journal.lock();
        let mut keepers: Vec<KeeperId> = journal
            .chain
            .roster_tip()
            .iter()
            .map(|enrolled| enrolled.member.keeper)
            .collect();
        for keeper in self.keepers.iter() {
            if !keepers.contains(keeper) {
                keepers.push(*keeper);
            }
        }
        keepers
    }

    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }

    /// The journal ensemble at the newest verified journal link.
    #[cfg(test)]
    pub(super) fn journal_ensemble(&self) -> [KeeperId; 3] {
        self.journal
            .lock()
            .chain
            .chain()
            .checkpoint()
            .ensemble
            .map(|member| member.keeper)
    }

    /// The roster at the newest verified journal link.
    pub(super) fn roster(&self) -> journal_history::Roster {
        self.journal.lock().chain.roster_tip().clone()
    }

    /// The three independent failure domains of the newest verified stream ensemble.
    pub async fn verified_failure_domains(&self, stream: StreamId) -> Result<[String; 3]> {
        let ensemble = self.locate(stream).await?.chain.checkpoint().ensemble;
        let journal = self.journal.lock();
        let domains = failure_domains(&journal.chain, ensemble)?;
        if !distinct(domains) { return Err(JournalError::Unavailable); }
        Ok(domains.map(str::to_owned))
    }

    pub(super) fn preserves_failure_domains(&self, current: Ensemble, proposed: Ensemble) -> Result<bool> {
        let journal = self.journal.lock();
        Ok(!distinct(failure_domains(&journal.chain, current)?) || distinct(failure_domains(&journal.chain, proposed)?))
    }
}

fn failure_domains(chain: &JournalChain, [a, b, c]: Ensemble) -> Result<[&str; 3]> {
    let zone = |member| chain.member_zone(member).ok_or(JournalError::Unavailable);
    Ok([zone(a)?, zone(b)?, zone(c)?])
}

fn distinct([a, b, c]: [&str; 3]) -> bool { a != b && b != c && a != c }

/// The keeper IDs of a verified chain's newest ensemble.
pub(super) fn keepers(chain: &Chain) -> [KeeperId; 3] {
    chain.checkpoint().ensemble.map(|member| member.keeper)
}

pub(super) type SharedJournal = Arc<parking_lot::Mutex<VerifiedJournal>>;
