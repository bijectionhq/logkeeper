//! A stream's chain on its keeper: the genesis and the links accepted into
//! the keeper log, with the certificates writers piggybacked. Links take no
//! LSN; each records `at`, the LSN of the record before it. Design:
//! `verification/writer-driven-endgame.md`, sections 3, 4.4 and 4.5.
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
    }
}
