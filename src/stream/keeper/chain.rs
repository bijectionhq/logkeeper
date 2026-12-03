//! A stream's chain on its keeper: the genesis and the links accepted into
//! the keeper log, with the certificates writers piggybacked. Links take no
//! LSN; each records `at`, the LSN of the record before it. Design:
//! `verification/writer-driven-endgame.md`, sections 3, 4.4 and 4.5.
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// Accept rule (section 4.5, rule 1): a link continues the chain tail, sits
/// at the record tail and follows no `Delete`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    !deleted && index as int == chain_tail as int + 1 && previous_matches && at == tail
)))]
pub(crate) fn link_follows(
    index: u64,
    chain_tail: u64,
    previous_matches: bool,
    at: u64,
    tail: u64,
    deleted: bool,
) -> bool {
    !deleted && chain_tail < u64::MAX && index == chain_tail + 1 && previous_matches && at == tail
}

/// An `Append` link carries the promised epoch, and a `Seal` link names the
/// promise exactly.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    epoch == promised && (!seal || (same_identity && same_proposal))
)))]
pub(crate) fn link_under_promise(
    epoch: u64,
    promised: u64,
    seal: bool,
    same_identity: bool,
    same_proposal: bool,
) -> bool {
    epoch == promised && (!seal || (same_identity && same_proposal))
}

/// Publication rule (section 3.1): the cut `(head, chain_head)` holds the link
/// at `chain_head` (`at_head_link <= head`), and no link above it lies below
/// `head` (`next_at >= head` when that link exists).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    chain_head <= chain_tail && at_head_link <= head && (!has_next || next_at >= head)
)))]
pub(crate) fn publication_cut(
    head: u64,
    chain_head: u64,
    chain_tail: u64,
    at_head_link: u64,
    has_next: bool,
    next_at: u64,
) -> bool {
    chain_head <= chain_tail && at_head_link <= head && (!has_next || next_at >= head)
}

/// Sign only committed facts (section 4.5, rule 2): the signed size is the
/// committed head, never the accepted tail.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == head))]
pub(crate) fn signed_size(head: u64, _tail: u64) -> u64 {
    head
}

/// A head statement enters a round only for a member of the ensemble at the
/// committed chain head, over a valid committed cut whose leaves it holds.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    changed && member && cut && ledger_through_head
)))]
pub(crate) fn may_sign_head(
    changed: bool,
    member: bool,
    cut: bool,
    ledger_through_head: bool,
) -> bool {
    changed && member && cut && ledger_through_head
}

/// A link statement enters a round only for a committed link after the last
/// one this keeper signed (in the round that commits it, or from link 1 on a
/// restart that lost its kept share), while it belongs to the ensemble before
/// the link.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    signed < index && index <= chain_head && member_before
)))]
pub(crate) fn may_sign_link(index: u64, signed: u64, chain_head: u64, member_before: bool) -> bool {
    signed < index && index <= chain_head && member_before
}

/// A learner admits itself only while its ledger is complete and it holds the
/// whole assigned tail (section 5.3).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    learner && ledger_complete && tail == assigned
)))]
pub(crate) fn may_admit(learner: bool, ledger_complete: bool, tail: u64, assigned: u64) -> bool {
    learner && ledger_complete && tail == assigned
}

/// A seal from a proposer whose chain head is older than this keeper's
/// committed one is refused as stale when a committed link after it moves the
/// ensemble (section 5.5). Newer `Seal` links move no member: the seal's own
/// election adopts them, so refusing would only strand a proposer that cannot
/// yet certify them.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (requested < chain_head && moved)))]
pub(crate) fn stale(requested: u64, chain_head: u64, moved: bool) -> bool {
    requested < chain_head && moved
}

/// A committed link is never replaced (section 4.5, rule 3).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (index > chain_head || identical)))]
pub(crate) fn may_replace_link(index: u64, chain_head: u64, identical: bool) -> bool {
    index > chain_head || identical
}

#[cfg(not(verus_keep_ghost))]
pub(super) use implementation::*;

#[cfg(not(verus_keep_ghost))]
pub(crate) mod authenticated {
    use std::collections::{BTreeMap, btree_map::Entry};

    use journal_history::{
        Digest, KeeperId, LinkIndex, Lsn, ProofError, StreamId,
        attest::{self, Certificate, CertifiedLink, Committed, Link},
        kernel::{
            Ensemble, Genesis, Link as KernelLink,
            authority::{self, Prefix},
        },
    };

    use crate::stream::kwire::Certified;

    use super::super::attest::KeyRetirementEvidence;

    /// The history coordinates of one durable keeper log. Its accepted links
    /// also identify keys that must be kept while a move is still in flight.
    pub(crate) struct Chain {
        pub stream: StreamId,
        pub head: Lsn,
        pub committed_link: LinkIndex,
        ats: Vec<Lsn>,
        digests: Vec<Digest>,
        links: Vec<Link>,
        placements: Vec<(LinkIndex, Ensemble)>,
    }

    impl Chain {
        pub(crate) fn new<'a>(
            genesis: &Genesis,
            entries: impl IntoIterator<Item = &'a KernelLink>,
            head: Lsn,
            committed_link: LinkIndex,
        ) -> Result<Self, ProofError> {
            let mut prefix = Prefix::from_genesis(genesis);
            let stream = genesis.stream_id()?;
            let genesis_digest = genesis.digest()?;
            let mut chain = Self {
                stream,
                head,
                committed_link,
                ats: Vec::new(),
                digests: vec![genesis_digest],
                links: Vec::new(),
                placements: vec![(LinkIndex(0), prefix.ensemble.clone())],
            };
            for entry in entries {
                if entry.at < prefix.head || prefix.ended.is_some_and(|end| entry.at != end) {
                    return Err(ProofError::Link);
                }
                prefix.head = entry.at;
                if !prefix.push_link(entry) {
                    return Err(ProofError::Link);
                }
                let index = LinkIndex(chain.links.len() as u64 + 1);
                let previous = *chain.digests.last().expect("genesis digest");
                let link = Link {
                    stream,
                    index,
                    previous,
                    entry: entry.clone(),
                };
                chain.digests.push(link.digest()?);
                chain.ats.push(entry.at);
                chain.links.push(link);
                let (_, placed) = chain.placements.last().expect("genesis ensemble");
                if &prefix.ensemble != placed {
                    chain.placements.push((index, prefix.ensemble.clone()));
                }
            }
            if !authority::cut_ok(&chain.ats, head, committed_link) {
                return Err(ProofError::Head);
            }
            Ok(chain)
        }

        pub(crate) fn cut_ok(&self, size: Lsn, link: LinkIndex) -> bool {
            // The constructor checks that committed_link is within the link vector.
            authority::cut_ok(&self.ats[..self.committed_link.0 as usize], size, link)
        }

        pub(crate) fn digest(&self, link: LinkIndex) -> Option<Digest> {
            self.digests.get(usize::try_from(link.0).ok()?).copied()
        }

        pub(crate) fn link(&self, index: LinkIndex) -> Option<&Link> {
            self.links
                .get(usize::try_from(index.0.checked_sub(1)?).ok()?)
        }

        pub(crate) fn ensemble(&self, index: LinkIndex) -> &Ensemble {
            let end = self.placements.partition_point(|(at, _)| *at <= index);
            &self.placements[end - 1].1
        }

        pub(crate) fn key(&self, keeper: KeeperId, link: LinkIndex) -> Option<Digest> {
            self.ensemble(link)
                .iter()
                .find_map(|(member, _)| (member.keeper == keeper).then_some(member.key))
        }

        fn contains_statement(&self, statement: &Committed) -> bool {
            let size = Lsn(statement.size);
            statement.stream == self.stream
                && size <= self.head
                && self.cut_ok(size, statement.link)
                && self.digest(statement.link) == Some(statement.digest)
        }

        pub(crate) fn is_head(&self, statement: &Committed) -> bool {
            statement.stream == self.stream
                && statement.size == self.head.0
                && statement.link == self.committed_link
                && self.digest(statement.link) == Some(statement.digest)
        }
    }

    /// Certificate material is persisted alongside the kernel image. It has
    /// no effect on a kernel transition. Only proof readers and key retirement
    /// consume it.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct StoreImage {
        head: Option<Certificate>,
        links: BTreeMap<LinkIndex, CertifiedLink>,
    }

    impl StoreImage {
        pub(crate) fn head(&self) -> Option<&Certificate> {
            self.head.as_ref()
        }

        #[cfg(feature = "testing")]
        pub(crate) fn forge_head(&mut self, certificate: Certificate) {
            self.head = Some(certificate);
        }

        pub(crate) fn links(&self) -> impl Iterator<Item = &CertifiedLink> {
            self.links.values()
        }

        /// Install only local, committed coordinates. This updates the store
        /// beside the kernel transition and cannot affect the Accept reply.
        pub(crate) fn store_certified(&mut self, chain: &Chain, attachment: Certified) {
            self.store_head(chain, attachment.head);
            self.store_links(chain, attachment.links);
        }

        pub(crate) fn from_durable_parts(
            chain: &Chain,
            head: Option<Certificate>,
            links: Vec<CertifiedLink>,
        ) -> Self {
            let mut store = Self::default();
            if let Some(head) = head {
                store.store_head(chain, head);
            }
            store.store_links(chain, links);
            store
        }

        /// A departed copy retains its stored evidence after dropping its log.
        pub(in crate::stream::keeper) fn from_departed_snapshot(
            head: Option<Certificate>,
            links: Vec<CertifiedLink>,
        ) -> Self {
            Self {
                head,
                links: links
                    .into_iter()
                    .map(|link| (link.link.index, link))
                    .collect(),
            }
        }

        fn store_head(&mut self, chain: &Chain, head: Certificate) {
            let incoming = &head.statement;
            if chain.contains_statement(incoming)
                && self.head.as_ref().is_none_or(|old| {
                    let old = &old.statement;
                    incoming.size >= old.size
                        && incoming.link >= old.link
                        && (incoming.size > old.size || incoming.link > old.link)
                })
            {
                self.head = Some(head);
            }
        }

        fn store_links(&mut self, chain: &Chain, links: Vec<CertifiedLink>) {
            for link in links {
                let index = link.link.index;
                if index > chain.committed_link || chain.link(index) != Some(&link.link) {
                    continue;
                }
                match self.links.entry(index) {
                    Entry::Vacant(slot) => {
                        slot.insert(link);
                    }
                    Entry::Occupied(mut slot) => {
                        // Keep complete evidence across key destruction. A
                        // complete attachment can repair an incomplete slot.
                        if slot.get() != &link
                            && !Self::link_certified(chain, slot.get())
                            && Self::link_certified(chain, &link)
                        {
                            slot.insert(link);
                        }
                    }
                }
            }
        }

        fn link_certified(chain: &Chain, link: &CertifiedLink) -> bool {
            let before = LinkIndex(link.link.index.0 - 1);
            link.statement().ok().is_some_and(|statement| {
                attest::verify_certificate(chain.ensemble(before), &statement, &link.shares).is_ok()
            })
        }

        pub(crate) fn retirement_evidence(
            &self,
            chain: &Chain,
            keeper: KeeperId,
            key: &Digest,
        ) -> KeyRetirementEvidence {
            let tail = LinkIndex(chain.links.len() as u64);
            let tail_references_key = chain.key(keeper, tail).as_ref() == Some(key);
            let required_links_certified = chain.links.iter().all(|link| {
                let before = LinkIndex(link.index.0 - 1);
                if chain.key(keeper, before).as_ref() != Some(key) {
                    return true;
                }
                self.links
                    .get(&link.index)
                    .is_some_and(|stored| Self::link_certified(chain, stored))
            });
            KeyRetirementEvidence {
                tail_references_key,
                required_links_certified,
            }
        }
    }
}

#[cfg(not(verus_keep_ghost))]
mod implementation {
    use std::{io, sync::Arc};

    use sha2::{Digest as _, Sha256};

    use journal_history::{
        Anchor, Ensemble, Epoch, Genesis, LinkKind, Lsn, Member, Statement, StreamGenesis, WriterGrant, grant_identity,
    };

    use crate::stream::{
        codec::invalid,
        wire::{CertifiedLink, Digest, KeeperId, Link, LinkIndex, StreamId},
    };

    /// A stream's genesis and the links its keeper accepted, with any shares
    /// writers piggybacked for them. `links[i]` is link `i + 1`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct Chain {
        genesis: Genesis,
        genesis_digest: Digest,
        first: Ensemble,
        journal: bool,
        roster: Arc<[CertifiedLink]>,
        links: Vec<CertifiedLink>,
        digests: Vec<Digest>,
        close: Option<LinkIndex>,
        grants: Vec<(LinkIndex, WriterGrant)>,
        // Only Reconfigure links change the placement.
        placements: Vec<(LinkIndex, Ensemble)>,
    }

    impl Chain {
        /// The chain `[genesis]` of a stream or journal genesis.
        pub(crate) fn new(genesis: Genesis, roster: Vec<CertifiedLink>) -> Option<Self> {
            journal_history::verify_opening(&genesis, None).ok()?;
            let (first, journal) = match StreamGenesis::parse(&genesis) {
                Ok(fields) if fields.roster_link.0 == roster.len() as u64 => {
                    (fields.ensemble, false)
                }
                Err(_) if roster.is_empty() => (
                    Anchor::from_bytes(genesis.as_bytes()).ok()?.ensemble(),
                    true,
                ),
                _ => return None,
            };
            Some(Self {
                genesis_digest: Sha256::digest(genesis.binding_bytes()).into(),
                genesis,
                first,
                journal,
                roster: roster.into(),
                links: Vec::new(),
                digests: Vec::new(),
                close: None,
                grants: Vec::new(),
                placements: Vec::new(),
            })
        }

        /// A chain from stored parts. The links are trusted: they were
        /// checked before they were persisted.
        pub(crate) fn restore(
            genesis: Genesis,
            links: Vec<CertifiedLink>,
            roster: Vec<CertifiedLink>,
        ) -> Option<Self> {
            let mut chain = Self::new(genesis, roster)?;
            for link in links {
                chain.push(link).ok()?;
            }
            Some(chain)
        }

        pub(crate) fn stream(&self) -> StreamId {
            self.genesis.stream_id()
        }

        pub(crate) fn genesis(&self) -> &Genesis {
            &self.genesis
        }

        /// Whether this is the journal stream, the only one with roster links.
        pub(crate) fn journal(&self) -> bool {
            self.journal
        }

        pub(crate) fn links(&self) -> &[CertifiedLink] {
            &self.links
        }

        pub(crate) fn roster(&self) -> &[CertifiedLink] {
            &self.roster
        }

        pub(crate) fn tail(&self) -> LinkIndex {
            LinkIndex(self.links.len() as u64)
        }

        pub(crate) fn link(&self, index: LinkIndex) -> Option<&CertifiedLink> {
            self.links
                .get(usize::try_from(index.0.checked_sub(1)?).ok()?)
        }

        /// The digest of link `index`; link 0 is the genesis.
        pub(crate) fn digest(&self, index: LinkIndex) -> Option<Digest> {
            match index.0 {
                0 => Some(self.genesis_digest),
                n => self.digests.get(usize::try_from(n - 1).ok()?).copied(),
            }
        }

        /// The `at` of link `index`; the genesis sits at 0.
        pub(crate) fn at(&self, index: LinkIndex) -> Option<Lsn> {
            match index.0 {
                0 => Some(Lsn(0)),
                _ => self.link(index).map(|link| link.link.at),
            }
        }

        /// The ensemble governing the entries after link `index`.
        pub(crate) fn ensemble(&self, index: LinkIndex) -> Ensemble {
            let Some(&(last, ensemble)) = self.placements.last() else {
                return self.first;
            };
            if last <= index {
                return ensemble;
            }
            let end = self.placements.partition_point(|(at, _)| *at <= index);
            self.placements[..end]
                .last()
                .map_or(self.first, |&(_, ensemble)| ensemble)
        }

        pub(crate) fn ensembles_from(
            &self,
            index: LinkIndex,
        ) -> impl Iterator<Item = Ensemble> + '_ {
            let end = if self.placements.last().is_none_or(|&(at, _)| at <= index) {
                self.placements.len()
            } else {
                self.placements.partition_point(|&(at, _)| at <= index)
            };
            let ensemble = self.placements[..end]
                .last()
                .map_or(self.first, |&(_, ensemble)| ensemble);
            std::iter::once(ensemble)
                .chain(self.placements[end..].iter().map(|&(_, ensemble)| ensemble))
        }

        /// The ensemble governing the record at `at`: the one after the last
        /// link positioned before it.
        pub(crate) fn ensemble_at(&self, at: Lsn) -> Ensemble {
            let governing = self
                .links
                .iter()
                .take_while(|link| link.link.at < at)
                .count();
            self.ensemble(LinkIndex(governing as u64))
        }

        /// This keeper's member entry in the ensemble after link `index`.
        pub(crate) fn member(&self, index: LinkIndex, keeper: KeeperId) -> Option<Member> {
            self.ensemble(index)
                .into_iter()
                .find(|member| member.keeper == keeper)
        }

        /// The index of the first `Delete` link, if any.
        pub(crate) fn delete(&self) -> Option<LinkIndex> {
            self.links
                .iter()
                .position(|link| link.link.kind == LinkKind::Delete)
                .map(|offset| LinkIndex(offset as u64 + 1))
        }

        pub(crate) fn closed_cut(&self) -> Option<(Lsn, Lsn)> {
            let close = &self.link(self.close?)?.link;
            let LinkKind::Close { floor, .. } = close.kind else {
                unreachable!("the close index points to a Close link");
            };
            Some((close.at, floor))
        }

        pub(crate) fn grant(&self) -> Option<WriterGrant> {
            self.grants.last().map(|(_, grant)| *grant)
        }

        /// The application epoch certified for a record, independent of the voting ballot.
        pub(crate) fn epoch_of(&self, at: Lsn, through: LinkIndex) -> Option<Epoch> {
            let end = self.links.partition_point(|link| link.link.at < at).min(through.0 as usize);
            let grants = self.grants.partition_point(|(index, _)| index.0 <= end as u64);
            if grants != 0 {
                return Some(self.grants[grants - 1].1.generation);
            }
            self.links[..end].iter().rev()
                .find(|link| matches!(link.link.kind, LinkKind::Seal { .. } | LinkKind::Close { .. }))
                .map(|link| link.link.epoch)
        }

        /// Validate a managed link using the same grant reducer as public proof verification.
        fn next_grant(&self, link: &Link) -> io::Result<Option<WriterGrant>> {
            let refused = || invalid("invalid writer grant link");
            let current = self.grant();
            let ballot = self.links.last().map_or(Epoch(0), |held| held.link.epoch);
            match &link.kind {
                LinkKind::Stabilize { .. } if !self.journal && self.close.is_none() && link.epoch > ballot => {
                    let legacy = self.links.iter().rev().find_map(|held| match &held.link.kind {
                        LinkKind::Seal { identity, proposal } => Some((held.link.epoch, grant_identity(identity, *proposal))),
                        _ => None,
                    });
                    Ok(Some(current.unwrap_or(WriterGrant {
                        generation: legacy.map_or(Epoch(0), | (epoch, _) | epoch),
                        holder: legacy.map(|(_, holder)| holder),
                        expires: None,
                        release: None,
                    })))
                }
                LinkKind::Grant(transition) if link.epoch == ballot && !self.links.iter().any(|held| {
                    matches!(held.link.kind, LinkKind::Grant(prior) if prior.operation == transition.operation)
                }) => {
                    let actor = self.links.iter().rev().find_map(|held| match &held.link.kind {
                        LinkKind::Stabilize { identity, proposal } => Some(grant_identity(identity, *proposal)),
                        _ => None,
                    });
                    if actor != Some(transition.actor) {
                        return Err(refused());
                    }
                    current.and_then(|grant| grant.apply(*transition, link.at)).map(Some).ok_or_else(refused)
                }
                LinkKind::Stabilize { .. } | LinkKind::Grant(_) => Err(refused()),
                LinkKind::Seal { .. } | LinkKind::Close { .. } if current.is_some() => Err(refused()),
                _ => Ok(None),
            }
        }

        /// The first link above `index` whose position is at or below `at`
        /// would break the publication rule for a cut at `at`.
        pub(crate) fn next_at(&self, index: LinkIndex) -> Option<Lsn> {
            self.at(LinkIndex(index.0 + 1))
                .filter(|_| index < self.tail())
        }

        pub(crate) fn push(&mut self, link: CertifiedLink) -> io::Result<()> {
            let grant = self.next_grant(&link.link)?;
            if let LinkKind::Reconfigure { slot, member, .. } = &link.link.kind {
                let mut ensemble = self.ensemble(self.tail());
                *ensemble
                    .get_mut(usize::from(*slot))
                    .ok_or_else(|| invalid("invalid reconfiguration slot"))? = *member;
                self.placements.push((LinkIndex(self.tail().0 + 1), ensemble));
            }
            if matches!(link.link.kind, LinkKind::Close { .. }) {
                self.close = Some(link.link.index);
            }
            if let Some(grant) = grant {
                self.grants.push((link.link.index, grant));
            }
            self.digests.push(link.link.digest());
            self.links.push(link);
            Ok(())
        }

        /// Keep links `1..=index`.
        pub(crate) fn truncate(&mut self, index: LinkIndex) {
            self.links.truncate(index.0 as usize);
            self.close = self.close.filter(|close| *close <= index);
            self.grants.truncate(self.grants.partition_point(|(held, _)| *held <= index));
            self.digests.truncate(index.0 as usize);
            self.placements
                .truncate(self.placements.partition_point(|(at, _)| *at <= index));
        }

        /// Whether `link` carries a share of a held link from a keeper whose
        /// share this chain does not hold yet.
        pub(crate) fn adds(&self, link: &CertifiedLink) -> bool {
            self.link(link.link.index).is_some_and(|held| {
                held.link == link.link
                    && link
                        .shares
                        .iter()
                        .any(|share| !held.shares.iter().any(|seen| seen.keeper == share.keeper))
            })
        }

        /// Add the shares of a held link from keepers whose share it lacks:
        /// piggybacked certificates and this keeper's own share. One share per
        /// keeper, so any two members serving the link certify it.
        pub(crate) fn certify(&mut self, link: &CertifiedLink) -> bool {
            if !self.adds(link) {
                return false;
            }
            let held = &mut self.links[link.link.index.0 as usize - 1];
            for share in &link.shares {
                if !held.shares.iter().any(|seen| seen.keeper == share.keeper) {
                    held.shares.push(share.clone());
                }
            }
            true
        }

        /// Whether link `index` is held without `keeper`'s share.
        pub(crate) fn unsigned(&self, index: LinkIndex, keeper: KeeperId) -> bool {
            self.link(index)
                .is_some_and(|held| !held.shares.iter().any(|share| share.keeper == keeper))
        }

        /// The links after `index` through `through`, as held.
        pub(crate) fn after(&self, index: LinkIndex, through: LinkIndex) -> Vec<CertifiedLink> {
            self.links
                .iter()
                .skip(index.0 as usize)
                .take(through.0.saturating_sub(index.0) as usize)
                .cloned()
                .collect()
        }

        /// The admission statement this keeper signs to join after link `index`.
        pub(crate) fn admission(&self, index: LinkIndex, member: Member) -> Option<Statement> {
            Some(Statement::Admission {
                previous: self.digest(index)?,
                member,
            })
        }
    }

    /// Whether `link` continues `chain` at the record tail `tail`: index,
    /// previous digest and position, with no `Delete` before it, and roster
    /// kinds only in the journal stream.
    pub(crate) fn follows(chain: &Chain, link: &Link, tail: Lsn) -> bool {
        let previous = chain.digest(chain.tail());
        super::link_follows(
            link.index.0,
            chain.tail().0,
            previous == Some(link.previous),
            link.at.0,
            tail.0,
            chain.delete().is_some(),
        ) && link.stream == chain.stream()
            && (chain.journal()
                || !matches!(link.kind, LinkKind::Enroll { .. } | LinkKind::Retire { .. }))
    }

    /// The `Reconfigure` checks a keeper makes at acceptance: one slot changes,
    /// the result is a valid ensemble, and the admission verifies under the
    /// incoming key over the link before it.
    pub(crate) fn valid_reconfigure(chain: &Chain, link: &Link) -> bool {
        let LinkKind::Reconfigure {
            slot,
            member,
            admission,
        } = &link.kind
        else {
            return true;
        };
        let slot = usize::from(*slot);
        let mut ensemble = chain.ensemble(chain.tail());
        if slot >= ensemble.len() || ensemble[slot] == *member || admission.keeper != member.keeper
        {
            return false;
        }
        ensemble[slot] = *member;
        journal_history::valid_ensemble(&ensemble)
            && chain
                .admission(chain.tail(), *member)
                .is_some_and(|statement| admission.verify(&statement, &member.key).is_ok())
    }
}
