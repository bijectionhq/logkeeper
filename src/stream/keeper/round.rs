//! Round signing (section 4.4). A keeper signs only committed facts: at the
//! end of each WAL round, after its sync and before its replies, it signs one
//! Merkle root over the round's statements, ordered by stream and then by
//! kind, and every reply carries the shares of its stream. Signing needs no
//! storage.

use std::{collections::BTreeMap, io};

use journal_history::{Certificate, Member, Share, Signer, Statement, TreeHead, sign_round};

use super::{chain, state::Stream};
use crate::stream::wire::*;

/// A keeper's history keys, newest last, and its attestation key if it attests.
pub struct History {
    signers: Vec<Signer>,
    public: Vec<[u8; 32]>,
    attestation: Option<[u8; 32]>,
}

impl History {
    /// `signers` holds every key a chain may still name for this keeper; the
    /// last is the newest, which a joiner's admission uses.
    pub fn new(signers: Vec<Signer>, attestation: Option<[u8; 32]>) -> io::Result<Self> {
        let public: Vec<[u8; 32]> = signers.iter().map(Signer::public_key).collect();
        if public.is_empty()
            || public
                .iter()
                .enumerate()
                .any(|(i, key)| public[..i].contains(key) || Some(*key) == attestation)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a keeper needs distinct history keys, none equal to its attestation key",
            ));
        }
        Ok(Self {
            signers,
            public,
            attestation,
        })
    }

    pub(super) fn public(&self) -> &[[u8; 32]] {
        &self.public
    }

    fn signer(&self, key: &[u8; 32]) -> Option<&Signer> {
        let index = self.public.iter().position(|held| held == key)?;
        Some(&self.signers[index])
    }

    /// The member entry this keeper admits itself with.
    fn member(&self, keeper: KeeperId) -> Member {
        Member {
            keeper,
            key: *self.public.last().expect("a keeper holds a history key"),
            attestation: self.attestation,
        }
    }
}

/// One statement to sign, with the member key it is signed under.
pub(super) struct Item {
    pub stream: StreamId,
    pub statement: Statement,
    pub key: [u8; 32],
}

/// The head and link statements of a stream whose committed cut moved from
/// `signed` in this round. `root` is the root of its leaves through its head,
/// when the ledger holds them.
pub(super) fn statements(
    keeper: KeeperId,
    history: &History,
    stream: StreamId,
    state: &Stream,
    signed: (Lsn, LinkIndex),
    root: Option<Digest>,
) -> Vec<Item> {
    let mut items = Vec::new();
    let view = &state.view;
    if (view.head, view.chain_head) != signed
        && let Some(item) = published_head(keeper, history, stream, state, root)
    {
        items.push(item);
    }
    items.extend(links(keeper, history, stream, state, signed.1));
    items
}

/// The head this keeper can sign from its own published state and complete local root.
pub(super) fn published_head(
    keeper: KeeperId,
    history: &History,
    stream: StreamId,
    state: &Stream,
    root: Option<Digest>,
) -> Option<Item> {
    let chain = state.chain.as_ref()?;
    let view = &state.view;
    let (head, chain_head) = (view.head, view.chain_head);
    let member = chain
        .member(chain_head, keeper)
        .filter(|member| history.signer(&member.key).is_some());
    let cut = chain.at(chain_head).is_some_and(|at| {
        let next = chain.next_at(chain_head);
        chain::publication_cut(
            head.0,
            chain_head.0,
            chain.tail().0,
            at.0,
            next.is_some(),
            next.map_or(0, |at| at.0),
        )
    });
    if !chain::may_sign_head(true, member.is_some(), cut, root.is_some()) {
        return None;
    }
    Some(Item {
        stream,
        statement: Statement::Head(TreeHead {
            stream,
            size: chain::signed_size(head.0, view.tail.0),
            root: root?,
            link: chain_head,
            digest: chain.digest(chain_head)?,
        }),
        key: member?.key,
    })
}

/// The link statements of the committed links after `from` that lack this
/// keeper's own share, as a member of the ensemble before each. A round signs
/// the links it committed; a keeper that restarts signs again the ones whose
/// share it had not yet checkpointed.
pub(super) fn links(
    keeper: KeeperId,
    history: &History,
    stream: StreamId,
    state: &Stream,
    from: LinkIndex,
) -> Vec<Item> {
    let mut items = Vec::new();
    let Some(chain) = state.chain.as_ref() else {
        return items;
    };
    let chain_head = state.view.chain_head;
    for index in from.0 + 1..=chain_head.0 {
        let before = chain
            .member(LinkIndex(index - 1), keeper)
            .filter(|member| history.signer(&member.key).is_some());
        if chain::may_sign_link(index, from.0, chain_head.0, before.is_some())
            && chain.unsigned(LinkIndex(index), keeper)
            && let (Some(before), Some(digest)) = (before, chain.digest(LinkIndex(index)))
        {
            items.push(Item {
                stream,
                statement: Statement::Link(digest),
                key: before.key,
            });
        }
    }
    items
}

/// Keep this keeper's own share of every link statement it signed, in its
/// chain, so that `Chain` serves it and any two members certify any committed
/// link (section 4.4). Returns the streams whose chains changed.
pub(super) fn keep(
    keeper: KeeperId,
    streams: &mut std::collections::HashMap<StreamId, Stream>,
    items: &[Item],
    shares: &[Share],
) -> Vec<StreamId> {
    let mut kept = Vec::new();
    for (item, share) in items.iter().zip(shares) {
        let Statement::Link(digest) = &item.statement else {
            continue;
        };
        let Some(chain) = streams
            .get_mut(&item.stream)
            .and_then(|state| state.chain.as_mut())
        else {
            continue;
        };
        let held = (1..=chain.tail().0)
            .map(LinkIndex)
            .find(|index| chain.digest(*index) == Some(*digest))
            .and_then(|index| chain.link(index).cloned());
        if let Some(mut link) = held
            && share.keeper == keeper
        {
            link.shares = vec![share.clone()];
            if chain.certify(&link) && !kept.contains(&item.stream) {
                kept.push(item.stream);
            }
        }
    }
    kept
}

/// The admission a learner signs when it holds the whole assigned tail with a
/// complete ledger: it joins after its chain tail. A member whose chain entry
/// has different keys signs one too, to install its current entry.
pub(super) fn admission(
    keeper: KeeperId,
    history: &History,
    stream: StreamId,
    state: &Stream,
    assigned: Lsn,
    ledger_complete: bool,
) -> Option<Item> {
    let chain = state.chain.as_ref()?;
    let member = history.member(keeper);
    let rotating = chain
        .member(chain.tail(), keeper)
        .is_some_and(|held| held != member);
    if !chain::may_admit(
        (state.learner(keeper) || rotating) && !state.deleted && !state.departed,
        ledger_complete,
        state.view.tail.0,
        assigned.0,
    ) {
        return None;
    }
    Some(Item {
        stream,
        statement: chain.admission(chain.tail(), member)?,
        key: member.key,
    })
}

/// Sign `items` in their order: one round signature per key in use, which is
/// one per round except while a rotation keeps an old key named. Returns one
/// share per item, in order.
pub(super) fn sign(keeper: KeeperId, history: &History, items: &[Item]) -> Vec<Share> {
    let mut by_key: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        by_key.entry(item.key).or_default().push(index);
    }
    let mut shares: Vec<Option<Share>> = vec![None; items.len()];
    for (key, indexes) in by_key {
        let signer = history.signer(&key).expect("statements use held keys");
        let statements: Vec<Statement> = indexes
            .iter()
            .map(|index| items[*index].statement.clone())
            .collect();
        for (index, share) in indexes
            .into_iter()
            .zip(sign_round(signer, keeper, &statements))
        {
            shares[index] = Some(share);
        }
    }
    shares
        .into_iter()
        .map(|share| share.expect("every item is signed"))
        .collect()
}

/// One-share certificates of a stream's head and link statements: each share
/// travels with the statement it signs, since a writer cannot rebuild a root.
pub(super) fn certificates<'a>(
    stream: StreamId,
    items: &'a [Item],
    shares: &'a [Share],
) -> Vec<Certificate> {
    items
        .iter()
        .zip(shares)
        .filter(|(item, _)| {
            item.stream == stream && !matches!(item.statement, Statement::Admission { .. })
        })
        .map(|(item, share)| Certificate {
            statement: item.statement.clone(),
            shares: vec![share.clone()],
        })
        .collect()
}

/// Put a round's shares into a reply: the stream's head and link statements
/// with their shares, and the reply's own admission.
pub(super) fn attach(reply: &mut Reply, stream_shares: &[Certificate], admission: Option<Share>) {
    match reply {
        Reply::Sealed { shares, .. } => *shares = stream_shares.to_vec(),
        Reply::Synced {
            shares,
            admission: slot,
            ..
        }
        | Reply::Appended {
            shares,
            admission: slot,
            ..
        } => {
            *shares = stream_shares.to_vec();
            *slot = admission;
        }
        _ => {}
    }
}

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
