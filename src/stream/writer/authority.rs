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

/// Authenticated authority discovery over the kernel wire. All discovery
/// stays within the named deployment routes. Proofs decide which results the
/// caller may install as authority.
pub(crate) mod authenticated {
    use std::{
        collections::{BTreeMap, HashMap},
        sync::Arc,
    };

    use futures::future::join_all;
    use journal_contract::{JournalError, Result};
    use journal_history::{
        Digest, KeeperId, LinkIndex, Lsn, StreamId,
        attest::{
            self, Anchor, Archive, Authority, Certificate, CertifiedCut, CertifiedLink, Committed,
            Cut, JournalProof, Link, RosterRecord, Share,
        },
        kernel::{Ensemble, Genesis, authority::Prefix},
    };

    use crate::stream::kwire::{Certified, KRequest, Reply, Request, Transport};

    use super::super::{
        certify::authenticated::Certifying,
        verify::{Reader, Survivor},
    };

    const ROSTER_PAGE: u32 = 128;

    pub(crate) struct Source {
        anchor: Arc<Anchor>,
        transport: Arc<Certifying>,
        routes: Vec<KeeperId>,
        reader: Reader,
    }

    struct Report {
        genesis: Genesis,
        links: Vec<CertifiedLink>,
        heads: Vec<Certificate>,
    }

    struct Collected {
        genesis: Genesis,
        links: Vec<CertifiedLink>,
        heads: Vec<Certificate>,
    }

    impl Source {
        pub(crate) fn new(
            anchor: Arc<Anchor>,
            transport: Arc<dyn Transport>,
            mut routes: Vec<KeeperId>,
        ) -> Self {
            routes.sort_unstable();
            routes.dedup();
            let transport = Arc::new(Certifying::new(transport));
            let reader = Reader::new(anchor.clone(), transport.clone());
            Self {
                anchor,
                transport,
                routes,
                reader,
            }
        }

        pub(crate) fn transport(&self) -> Arc<dyn Transport> {
            self.transport.clone()
        }

        pub(crate) async fn roster(&self) -> Result<JournalProof> {
            self.journal().await.map(|proof| proof.authority.journal)
        }

        pub(crate) async fn locate(&self, stream: StreamId) -> Result<Authority> {
            if stream == self.anchor.stream() {
                return self.journal().await.map(|proof| proof.authority);
            }
            let (authority, heads) = self.collect_stream(stream).await?;
            self.reader.authority(stream, &authority)?;
            if let Some(cut) = self.freshest_cut(stream, &authority, &heads) {
                self.remember(&cut);
            }
            Ok(authority)
        }

        pub(crate) async fn cut(&self, stream: StreamId) -> Result<Cut> {
            if stream == self.anchor.stream() {
                return self.journal().await?.cut.ok_or(JournalError::Unavailable);
            }
            let (authority, heads) = self.collect_stream(stream).await?;
            let cut = self
                .freshest_cut(stream, &authority, &heads)
                .ok_or(JournalError::Unavailable)?;
            self.remember(&cut);
            Ok(cut)
        }

        pub(crate) async fn archive(&self, stream: StreamId) -> Result<Archive> {
            let cut = self.cut(stream).await?;
            self.reader.archive_proof(&self.routes, &cut).await
        }

        pub(crate) async fn survivors(&self, stream: StreamId) -> Result<Vec<Survivor>> {
            let authority = self.locate(stream).await?;
            let reports = join_all(self.routes.iter().map(|&keeper| async move {
                let reply = self
                    .transport
                    .call(
                        keeper,
                        Request::Chain {
                            stream,
                            from: LinkIndex(0),
                        },
                    )
                    .await;
                (keeper, reply)
            }))
            .await;
            let mut verified = Vec::new();
            let mut corrupt = false;
            for (keeper, reply) in reports {
                if let Ok(Reply::Chain {
                    certified: Some(head),
                    ..
                }) = reply
                {
                    match self
                        .reader
                        .survivor(keeper, stream, authority.clone(), head)
                    {
                        Ok(survivor) => verified.push(survivor),
                        Err(_) => corrupt = true,
                    }
                }
            }
            if verified.is_empty() && corrupt {
                return Err(JournalError::Corrupted);
            }
            Ok(verified)
        }

        async fn collect_stream(&self, stream: StreamId) -> Result<(Authority, Vec<Certificate>)> {
            let journal = self.roster();
            let reports = self.reports(stream);
            let (journal, reports) = futures::join!(journal, reports);
            let collected = collect(stream, None, reports)?;
            let authority = Authority {
                journal: journal?,
                genesis: collected.genesis,
                links: collected.links,
            };
            Ok((authority, collected.heads))
        }

        async fn journal(&self) -> Result<JournalView> {
            let stream = self.anchor.stream();
            let reports = self.reports(stream).await;
            let collected = collect(stream, Some(self.anchor.genesis()), reports)?;
            let mut authority = Authority {
                genesis: collected.genesis,
                links: collected.links.clone(),
                journal: JournalProof {
                    links: collected.links,
                    ..JournalProof::default()
                },
            };
            for certificate in collected.heads {
                let cover = exact_cut(certificate);
                for &keeper in &self.routes {
                    let Ok(records) = self.roster_records(keeper, stream, cover.end).await else {
                        continue;
                    };
                    authority.journal.cut = Some(cover.clone());
                    authority.journal.roster_records = records;
                    let cut = Cut {
                        authority: authority.clone(),
                        proof: cover.clone(),
                    };
                    if self.reader.cut(stream, &cut).is_ok() {
                        self.remember(&cut);
                        return Ok(JournalView {
                            authority,
                            cut: Some(cut),
                        });
                    }
                }
            }
            // Before the first seal there is no certified head. The locally
            // configured anchor is the complete authority at roster position 0.
            if authority.links.is_empty() {
                authority.journal = JournalProof::default();
                self.reader.authority(stream, &authority)?;
                return Ok(JournalView {
                    authority,
                    cut: None,
                });
            }
            Err(JournalError::Unavailable)
        }

        fn freshest_cut(
            &self,
            stream: StreamId,
            authority: &Authority,
            heads: &[Certificate],
        ) -> Option<Cut> {
            heads.iter().find_map(|head| {
                let cut = Cut {
                    authority: authority.clone(),
                    proof: exact_cut(head.clone()),
                };
                self.reader.cut(stream, &cut).is_ok().then_some(cut)
            })
        }

        fn remember(&self, cut: &Cut) {
            self.transport.remember(Certified {
                head: cut.proof.head.clone(),
                links: cut.authority.links.clone(),
            });
        }

        async fn reports(&self, stream: StreamId) -> Vec<Report> {
            let reports = join_all(self.routes.iter().map(|&keeper| async move {
                // Observe lets a restarted keeper rebuild its own shares
                // before Chain asks for them. Chain also serves departed
                // copies and survivors that have only a stored certificate.
                let observe = self
                    .transport
                    .call(
                        keeper,
                        Request::kernel(
                            stream,
                            KRequest::Observe {
                                b: None,
                                after_link: LinkIndex(0),
                            },
                        ),
                    )
                    .await;
                let Ok(Reply::Chain {
                    genesis,
                    links,
                    certified,
                }) = self
                    .transport
                    .call(
                        keeper,
                        Request::Chain {
                            stream,
                            from: LinkIndex(0),
                        },
                    )
                    .await
                else {
                    return None;
                };
                let mut heads: Vec<Certificate> = certified.into_iter().collect();
                if let Ok(Reply::Kernel { shares, .. }) = observe {
                    heads.extend(shares.into_iter().filter(|certificate| {
                        matches!(certificate.shares.as_slice(), [share] if share.keeper == keeper)
                    }));
                }
                Some(Report {
                    genesis,
                    links,
                    heads,
                })
            }))
            .await;
            reports.into_iter().flatten().collect()
        }

        async fn roster_records(
            &self,
            keeper: KeeperId,
            stream: StreamId,
            at: Lsn,
        ) -> Result<Vec<RosterRecord>> {
            let mut records = Vec::new();
            while (records.len() as u64) < at.0 {
                let from = records.len() as u64 + 1;
                let max = (at.0 - from + 1).min(u64::from(ROSTER_PAGE)) as u32;
                let reply = self
                    .transport
                    .call(
                        keeper,
                        Request::Read {
                            stream,
                            from: Lsn(from),
                            max,
                            wait_ms: 0,
                        },
                    )
                    .await
                    .map_err(|_| JournalError::Unavailable)?;
                let Reply::Records { records: page, .. } = reply else {
                    return Err(JournalError::Unavailable);
                };
                if page.is_empty() || page.len() > max as usize {
                    return Err(JournalError::Corrupted);
                }
                for (lsn, bytes) in page {
                    if lsn.0 != records.len() as u64 + 1 {
                        return Err(JournalError::Corrupted);
                    }
                    records
                        .push(RosterRecord::decode(&bytes).map_err(|_| JournalError::Corrupted)?);
                }
            }
            Ok(records)
        }
    }

    struct JournalView {
        authority: Authority,
        cut: Option<Cut>,
    }

    fn exact_cut(head: Certificate) -> CertifiedCut {
        CertifiedCut {
            end: Lsn(head.statement.size),
            root: head.statement.root,
            path: Vec::new(),
            head,
        }
    }

    fn collect(
        stream: StreamId,
        known_genesis: Option<&Genesis>,
        reports: Vec<Report>,
    ) -> Result<Collected> {
        let genesis = known_genesis
            .cloned()
            .or_else(|| {
                reports
                    .iter()
                    .find(|report| report.genesis.stream_id() == Ok(stream))
                    .map(|report| report.genesis.clone())
            })
            .ok_or(JournalError::Unavailable)?;
        let mut candidates: BTreeMap<LinkIndex, HashMap<(Link, Digest), Vec<Share>>> =
            BTreeMap::new();
        let mut heads: HashMap<Committed, Vec<Share>> = HashMap::new();
        for report in reports
            .into_iter()
            .filter(|report| report.genesis == genesis)
        {
            for candidate in report.links {
                if candidate.link.stream == stream {
                    candidates
                        .entry(candidate.link.index)
                        .or_default()
                        .entry((candidate.link, candidate.root))
                        .or_default()
                        .extend(candidate.shares);
                }
            }
            for candidate in report.heads {
                if candidate.statement.stream == stream {
                    heads
                        .entry(candidate.statement)
                        .or_default()
                        .extend(candidate.shares);
                }
            }
        }

        let mut prefix = Prefix::from_genesis(&genesis);
        let mut placements = vec![(LinkIndex(0), prefix.ensemble.clone())];
        let mut previous = genesis.digest().map_err(|_| JournalError::Corrupted)?;
        let mut links = Vec::new();
        while let Some(candidates) = candidates.remove(&LinkIndex(links.len() as u64 + 1)) {
            let selected = candidates.into_iter().find_map(|((link, root), shares)| {
                if link.previous != previous || link.entry.at < prefix.head {
                    return None;
                }
                let mut next = prefix.clone();
                next.head = link.entry.at;
                if !next.push_link(&link.entry) {
                    return None;
                }
                let mut certified = CertifiedLink {
                    link,
                    root,
                    shares: Vec::new(),
                };
                let statement = certified.statement().ok()?;
                let certificate = attest::collect_certificate(statement, &prefix.ensemble, shares)?;
                certified.shares = certificate.shares;
                Some((certified, certificate.statement, next))
            });
            let Some((link, statement, next)) = selected else {
                break;
            };
            previous = statement.digest;
            if prefix.ensemble != next.ensemble {
                placements.push((link.link.index, next.ensemble.clone()));
            }
            prefix = next;
            links.push(link);
        }

        let mut verified_heads: Vec<Certificate> = heads
            .into_iter()
            .filter_map(|(statement, shares)| {
                if statement.link.0 > links.len() as u64 {
                    return None;
                }
                attest::collect_certificate(
                    statement,
                    ensemble_at(&placements, statement.link),
                    shares,
                )
            })
            .collect();
        verified_heads.extend(links.iter().filter_map(|link| {
            Some(Certificate {
                statement: link.statement().ok()?,
                shares: link.shares.clone(),
            })
        }));
        verified_heads
            .sort_by_key(|head| std::cmp::Reverse((head.statement.size, head.statement.link)));
        Ok(Collected {
            genesis,
            links,
            heads: verified_heads,
        })
    }

    fn ensemble_at(placements: &[(LinkIndex, Ensemble)], link: LinkIndex) -> &Ensemble {
        let end = placements.partition_point(|(at, _)| *at <= link);
        &placements[end - 1].1
    }
}
