//! The writer's authority: the verified journal chain, stream geneses and
//! verified stream chains (`writer-driven-endgame.md`, sections 4.1, 4.2 and 5.5).

use std::sync::Arc;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{Genesis, JournalError, Result, StreamId};
use journal_history::{
    Anchor, Chain, Ensemble, JournalChain, Link, LinkIndex, Roster, StreamGenesis, genesis,
};
use sha2::{Digest as _, Sha256};

use super::{KeeperId, Reply, Request, Writer, decision::QUORUM};
use crate::stream::{
    proposer::refusal,
    wire::{CertifiedLink, Transport as _},
};

/// The newest verified journal chain.
pub(super) struct VerifiedJournal {
    chain: JournalChain,
    /// The verified journal links from link 1, with their certificates.
    links: Vec<CertifiedLink>,
    /// Interim (P2 serves `Chain`): keepers that refuse to serve the journal
    /// chain also never check genesis keys, so the writer checks a genesis
    /// against its roster only once some keeper has served the chain.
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
            let mut candidates: Vec<CertifiedLink> = Vec::new();
            for link in reports
                .iter()
                .flatten()
                .filter(|link| link.link.index == next)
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
            let Some(link) = candidates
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

/// Where a stream lives.
pub(super) enum Located {
    Chain(Known),
    /// Interim (P2 serves `Chain`; P6 and P9 delete `Replace`): an ensemble a
    /// member reports in its view.
    Ensemble([KeeperId; 3]),
}

impl Writer {
    /// A fresh genesis for a new stream: this writer's journal and identity,
    /// a random nonce, and one keeper per zone of the newest verified roster,
    /// chosen by a rendezvous hash of the nonce. Record it before `create`.
    pub async fn genesis(&self) -> Result<Genesis> {
        self.refresh_journal().await;
        let (roster, link) = {
            let journal = self.journal.lock();
            let link = journal.chain.chain().checkpoint().index;
            (journal.chain.roster_tip().clone(), link)
        };
        let nonce = uuid::Uuid::new_v4().as_u128();
        let ensemble = place(&roster, nonce).ok_or(JournalError::Unavailable)?;
        Ok(genesis(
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
            (
                tip.ensemble.map(|member| member.keeper),
                LinkIndex(tip.index.0 + 1),
            )
        };
        let stream = self.anchor.stream();
        let mut calls = FuturesUnordered::from_iter(
            keepers.map(|keeper| self.io.call(keeper, Request::Chain { stream, from })),
        );
        while let Some(reply) = calls.next().await {
            let Ok(Reply::Chain { genesis, links }) = reply else {
                continue;
            };
            if &genesis != self.anchor.genesis() {
                continue;
            }
            let mut journal = self.journal.lock();
            journal.served = true;
            for link in &links {
                let next = journal.chain.chain().checkpoint().index.0 + 1;
                if link.link.index.0 < next {
                    continue;
                }
                if journal.chain.extend(link).is_err() {
                    break;
                }
                journal.links.push(link.clone());
            }
        }
    }

    /// The verified journal links through `through`: the journal part of a
    /// proof's authority.
    pub(super) fn journal_links(&self, through: LinkIndex) -> Vec<CertifiedLink> {
        self.journal
            .lock()
            .links
            .iter()
            .take_while(|link| link.link.index <= through)
            .cloned()
            .collect()
    }

    /// The chain a genesis starts, checked against the stream ID, this
    /// writer's journal and the roster at its roster link.
    pub(super) async fn verify_genesis(
        &self,
        stream: StreamId,
        genesis: &Genesis,
    ) -> Result<Chain> {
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
        if !journal.served {
            return Ok(Chain::new(fields.journal, stream, genesis, fields.ensemble));
        }
        journal
            .chain
            .genesis(stream, genesis)
            .map_err(|_| JournalError::Unavailable)
    }

    /// Find a stream this writer has not seen, or find where it moved: ask
    /// every roster keeper for its chain and keep the longest that verifies.
    /// A keeper cannot redirect the writer, because every link is verified.
    pub(super) async fn locate(&self, stream: StreamId) -> Result<Located> {
        match self.chain_of(stream).await {
            Ok(known) if known.deleted => Err(JournalError::Deleted),
            Ok(known) => Ok(Located::Chain(known)),
            Err(error) => {
                if let Some(ensemble) = self.reported_ensemble(stream).await {
                    return Ok(Located::Ensemble(ensemble));
                }
                Err(error)
            }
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
                Ok(Reply::Chain { genesis, links }) => {
                    if start.is_none() {
                        match self.verify_genesis(stream, &genesis).await {
                            Ok(chain) => start = Some((genesis, chain)),
                            Err(_) => continue,
                        }
                    } else if genesis.stream_id() != stream {
                        continue;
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

    /// Interim (P2 serves `Chain`; P6 and P9 delete `Replace`): the ensemble
    /// a member reports in its view. A member's ensemble contains itself.
    pub(super) async fn reported_ensemble(&self, stream: StreamId) -> Option<[KeeperId; 3]> {
        let keepers = self.candidates();
        let mut calls = FuturesUnordered::from_iter(keepers.iter().map(|&keeper| async move {
            let check = Request::Check {
                stream,
                epoch: journal_contract::Epoch(0),
            };
            (keeper, self.io.call(keeper, check).await)
        }));
        let mut reports: Vec<[KeeperId; 3]> = Vec::new();
        while let Some((keeper, reply)) = calls.next().await {
            let Ok(Reply::Checked(view)) = reply else {
                continue;
            };
            let ensemble = view.ensemble;
            let distinct = ensemble
                .iter()
                .enumerate()
                .all(|(i, id)| id.0 != 0 && !ensemble[..i].contains(id));
            if !ensemble.contains(&keeper) || !distinct {
                continue;
            }
            reports.push(ensemble);
            // Members of the current ensemble agree on it once a quorum holds it.
            if reports.iter().filter(|seen| **seen == ensemble).count() >= QUORUM {
                return Some(ensemble);
            }
        }
        reports.into_iter().next()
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
}

/// One roster keeper per zone, by a rendezvous hash of the nonce: each zone
/// contributes its highest-scoring keeper, and the three highest-scoring zone
/// winners form the ensemble. With fewer than three zones, the next keepers
/// by score fill it. Placement has no role in safety.
pub(super) fn place(roster: &Roster, nonce: u128) -> Option<Ensemble> {
    let score = |keeper: KeeperId| {
        let digest = Sha256::new()
            .chain_update(nonce.to_be_bytes())
            .chain_update(keeper.0.to_be_bytes())
            .finalize();
        u64::from_be_bytes(
            digest[..8]
                .try_into()
                .expect("a SHA-256 digest has 32 bytes"),
        )
    };
    let mut ranked: Vec<_> = roster
        .iter()
        .map(|enrolled| (score(enrolled.member.keeper), enrolled))
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.member.keeper.cmp(&b.1.member.keeper))
    });
    let mut chosen: Vec<&journal_history::Enrolled> = Vec::with_capacity(3);
    for (_, enrolled) in &ranked {
        if chosen.len() < 3 && chosen.iter().all(|seen| seen.zone != enrolled.zone) {
            chosen.push(enrolled);
        }
    }
    for (_, enrolled) in &ranked {
        if chosen.len() < 3
            && chosen
                .iter()
                .all(|seen| seen.member.keeper != enrolled.member.keeper)
        {
            chosen.push(enrolled);
        }
    }
    let ensemble: Ensemble =
        [chosen.first()?, chosen.get(1)?, chosen.get(2)?].map(|enrolled| enrolled.member);
    journal_history::valid_ensemble(&ensemble).then_some(ensemble)
}

/// The keeper IDs of a verified chain's newest ensemble.
pub(super) fn keepers(chain: &Chain) -> [KeeperId; 3] {
    chain.checkpoint().ensemble.map(|member| member.keeper)
}

pub(super) type SharedJournal = Arc<parking_lot::Mutex<VerifiedJournal>>;
