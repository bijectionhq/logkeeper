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
    let Some(chain) = state.chain.as_ref() else {
        return items;
    };
    let view = &state.view;
    let (head, chain_head) = (view.head, view.chain_head);
    let held =
        |member: Option<Member>| member.filter(|member| history.signer(&member.key).is_some());
    let member = held(chain.member(chain_head, keeper));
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
    if chain::may_sign_head(
        (head, chain_head) != signed,
        member.is_some(),
        cut,
        root.is_some(),
    ) && let (Some(member), Some(root), Some(digest)) = (member, root, chain.digest(chain_head))
    {
        items.push(Item {
            stream,
            statement: Statement::Head(TreeHead {
                stream,
                size: chain::signed_size(head.0, view.tail.0),
                root,
                link: chain_head,
                digest,
            }),
            key: member.key,
        });
    }
    for index in signed.1.0 + 1..=chain_head.0 {
        let before = held(chain.member(LinkIndex(index - 1), keeper));
        if chain::may_sign_link(index, signed.1.0, chain_head.0, before.is_some())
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

/// The admission a learner signs when it holds the whole assigned tail with a
/// complete ledger: it joins after its chain tail.
pub(super) fn admission(
    keeper: KeeperId,
    history: &History,
    stream: StreamId,
    state: &Stream,
    assigned: Lsn,
    ledger_complete: bool,
) -> Option<Item> {
    let chain = state.chain.as_ref()?;
    if !chain::may_admit(
        state.learner(keeper) && !state.deleted && !state.departed,
        ledger_complete,
        state.view.tail.0,
        assigned.0,
    ) {
        return None;
    }
    let member = history.member(keeper);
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
