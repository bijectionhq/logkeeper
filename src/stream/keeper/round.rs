//! Round shares (section 4.4): the volatile cache of this keeper's own
//! signatures over committed heads and links, attached to kernel replies.

/// Authenticated history carried by kernel replies and Chain reads.
pub(crate) mod authenticated {
    use std::collections::BTreeMap;

    use journal_history::{
        KeeperId, LinkIndex,
        attest::{Certificate, CertifiedLink},
    };

    use crate::stream::keeper::{
        attest::{HistoryKeyring, RoundShare},
        chain::authenticated::{Chain, StoreImage},
    };
    use crate::stream::kwire::{KReply, Reply};

    /// Volatile output cache. A restarted keeper reconstructs missing shares
    /// from its committed links and retained ledger.
    #[derive(Default)]
    pub(crate) struct Shares {
        head: Option<Certificate>,
        links: BTreeMap<LinkIndex, CertifiedLink>,
    }

    impl Shares {
        pub(crate) fn keep(&mut self, chain: &Chain, shares: impl IntoIterator<Item = RoundShare>) {
            for share in shares {
                let stmt = share.certificate.statement;
                if stmt.stream != chain.stream {
                    continue;
                }
                if share.governs == stmt.link {
                    if share.head_for(chain).is_some()
                        && self.head.as_ref().is_none_or(|old| {
                            (old.statement.size, old.statement.link) <= (stmt.size, stmt.link)
                        })
                    {
                        self.head = Some(share.certificate);
                    }
                } else if let Some(link) = chain.link(stmt.link) {
                    if stmt.link > chain.committed_link
                        || chain.digest(stmt.link) != Some(stmt.digest)
                    {
                        continue;
                    }
                    self.links.insert(
                        stmt.link,
                        CertifiedLink {
                            link: link.clone(),
                            root: stmt.root,
                            shares: share.certificate.shares,
                        },
                    );
                }
            }
        }

        /// A gap in our own share cache is retried even when later shares are
        /// already present. A missing ledger root can never advance this cut.
        pub(crate) fn signed_through(
            &self,
            chain: &Chain,
            keeper: KeeperId,
            keys: &HistoryKeyring,
        ) -> LinkIndex {
            (0..chain.committed_link.0)
                .find(|before| {
                    chain
                        .key(keeper, LinkIndex(*before))
                        .is_some_and(|key| keys.signer(&key).is_some())
                        && !self.links.contains_key(&LinkIndex(*before + 1))
                })
                .map_or(chain.committed_link, LinkIndex)
        }

        /// An Observe gets our own share of the exact committed head. Link
        /// shares use the preceding ensemble and are served by Chain.
        pub(crate) fn observed(&self, chain: &Chain) -> Vec<Certificate> {
            self.head
                .iter()
                .filter(|certificate| chain.is_head(&certificate.statement))
                .cloned()
                .collect()
        }

        pub(crate) fn attach_observed(&self, chain: &Chain, reply: &mut Reply) {
            if let Reply::Kernel {
                kernel: KReply::Observed { .. },
                shares,
            } = reply
            {
                *shares = self.observed(chain);
            }
        }

        pub(crate) fn links(&self, store: &StoreImage, after: LinkIndex) -> Vec<CertifiedLink> {
            // Stored material is opaque. Keep the local share separately so a
            // malformed attachment cannot suppress the keeper's own evidence.
            self.links
                .values()
                .chain(store.links())
                .filter(|link| link.link.index > after)
                .cloned()
                .collect()
        }
    }
}
