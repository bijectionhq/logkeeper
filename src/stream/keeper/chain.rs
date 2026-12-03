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
        /// A segment's ensemble is fixed by its genesis (no runtime moves).
        ensemble: Ensemble,
    }

    impl Chain {
        pub(crate) fn new<'a>(
            genesis: &Genesis,
            entries: impl IntoIterator<Item = &'a KernelLink>,
            head: Lsn,
            committed_link: LinkIndex,
        ) -> Result<Self, ProofError> {
            let stream = genesis.stream_id()?;
            let mut prefix = Prefix::from_genesis(genesis, stream);
            let genesis_digest = genesis.digest()?;
            let mut chain = Self {
                stream,
                head,
                committed_link,
                ats: Vec::new(),
                digests: vec![genesis_digest],
                links: Vec::new(),
                ensemble: genesis.members.clone(),
            };
            for entry in entries {
                // Positions are virtual: they start at the genesis base. A
                // link that may not follow a record (after a terminal, a
                // release, or under a Custody tenure) sits at the head;
                // `push_link` decides which kinds may follow at all.
                if entry.at < prefix.head || (!prefix.record_open() && entry.at != prefix.head) {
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

        pub(crate) fn ensemble(&self, _index: LinkIndex) -> &Ensemble {
            &self.ensemble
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
