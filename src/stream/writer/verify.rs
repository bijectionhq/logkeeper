//! AR5 for the session's chain walks: verify a hop over a committed
//! `Extend` under the region's anchor set, and bind a successor's members to
//! its journal's roster (`chain_link_ok`, `verify_successor`; annex 2 §2.2,
//! VS6).
//!
//! Every journal's own log is the single segment its [`Anchor`] names. Its
//! proof is the anchor's certified links, its newest certified head and its
//! roster records read from its keepers; the verified roster then binds the
//! members of every segment placed on that journal. Proofs are cached per
//! journal and refreshed when a segment names a roster position beyond the
//! cached one.

use std::{collections::HashMap, sync::Arc};

use futures::{StreamExt, stream::FuturesUnordered};
use journal_history::{
    JournalId, KeeperId, LinkIndex, Lsn, ProofError, StreamId,
    attest::{
        Anchor, AnchorSet, Authority, Certificate, CertifiedCut, CertifiedLink, JournalProof,
        RosterRecord, VerifiedChain, chain_link_ok, stamp, verify_authority, verify_successor,
    },
    kernel::Genesis,
};
use tokio::sync::Mutex as AsyncMutex;

use crate::stream::{
    kwire::{Reply, Request, Transport},
    proposer::driver::RPC_TIMEOUT,
};

/// Records per `Read` of a journal log.
const ROSTER_PAGE: u32 = 256;

/// The verdict on one hop of a walk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Hop {
    /// The predecessor's certified `Extend` names the successor, both
    /// journals are anchored and the successor's members are bound.
    Verified,
    /// No certificate reaches the terminal yet (signing lags the commit),
    /// or no keeper answered: the walker keeps the majority evidence it
    /// already has.
    Uncertified,
    /// A proof was supplied and fails, or a journal is not anchored: the
    /// hop is refused.
    Invalid,
}

/// A journal's own-log proof and the chain it verifies to.
struct Journal {
    proof: JournalProof,
    chain: VerifiedChain,
}

/// AR5 verification against the region's anchor set.
pub(crate) struct Verifier {
    transport: Arc<dyn Transport>,
    anchors: AnchorSet,
    journals: AsyncMutex<HashMap<JournalId, Arc<Journal>>>,
}

impl Verifier {
    /// `None` without anchors (or with two for one journal): a walk then
    /// rests on keeper majorities only.
    pub(crate) fn new(transport: Arc<dyn Transport>, anchors: &[Anchor]) -> Option<Self> {
        let anchors = AnchorSet::new(anchors.iter().cloned()).ok()?;
        (!anchors.is_empty()).then(|| Self {
            transport,
            anchors,
            journals: AsyncMutex::default(),
        })
    }

    pub(crate) fn anchored(&self, genesis: &Genesis) -> bool {
        self.anchors.get(genesis.journal).is_some()
    }

    /// `pred` → `next` across `pred`'s committed `Extend{next}`.
    pub(crate) async fn hop(&self, pred: &Genesis, pred_id: StreamId, next: &Genesis) -> Hop {
        if !self.anchored(pred) || !self.anchored(next) {
            return Hop::Invalid;
        }
        let chain = match self.segment(None, pred, pred_id).await {
            Some(Ok(chain)) => chain,
            Some(Err(_)) => return Hop::Invalid,
            None => return Hop::Uncertified,
        };
        if chain.terminal().is_none() {
            return Hop::Uncertified;
        }
        if chain_link_ok(&chain, next, &self.anchors).is_err() {
            return Hop::Invalid;
        }
        match self.bound(next).await {
            Some(true) => Hop::Verified,
            Some(false) => Hop::Invalid,
            None => Hop::Uncertified,
        }
    }

    /// Verifies `genesis` (whose id is `id`) from its keepers' certified
    /// links: under `verify_successor` with its verified predecessor, else
    /// under its own journal's anchor (`verify_authority`). `None` if no
    /// member or no journal keeper answered.
    pub(crate) async fn segment(
        &self,
        pred: Option<&VerifiedChain>,
        genesis: &Genesis,
        id: StreamId,
    ) -> Option<Result<VerifiedChain, ProofError>> {
        let journal = match self.journal(genesis.journal, genesis.roster_at).await? {
            Ok(journal) => journal,
            Err(error) => return Some(Err(error)),
        };
        let members: Vec<KeeperId> = genesis
            .members
            .iter()
            .map(|(member, _)| member.keeper)
            .collect();
        let (served, links, _) = chain_of(&*self.transport, &members, id).await?;
        if served != *genesis {
            return Some(Err(ProofError::Genesis));
        }
        let authority = Authority {
            journal: journal.proof.clone(),
            genesis: served,
            links,
        };
        Some(match pred {
            Some(pred) => verify_successor(&self.anchors, Some(pred), id, &authority),
            None => {
                let anchor = self.anchors.get(genesis.journal)?;
                verify_authority(anchor, id, &authority)
            }
        })
    }

    /// Anchor binding: `next`'s journal is anchored and every member, with
    /// its zone, is in that journal's verified roster at `next.roster_at`.
    /// `None` while the journal's proof cannot be read.
    pub(crate) async fn bound(&self, next: &Genesis) -> Option<bool> {
        if !self.anchored(next) {
            return Some(false);
        }
        let journal = match self.journal(next.journal, next.roster_at).await? {
            Ok(journal) => journal,
            Err(_) => return Some(false),
        };
        let Some(roster) = journal.chain.roster_at(next.roster_at) else {
            return Some(false);
        };
        let roster: Vec<_> = roster.collect();
        Some(next.members.iter().all(|(member, zone)| {
            roster
                .iter()
                .any(|entry| entry.member == *member && entry.zone == *zone)
        }))
    }

    /// The verified proof of `journal`'s own log covering roster position
    /// `at`, cached until a segment names a later position.
    async fn journal(&self, journal: JournalId, at: Lsn) -> Option<Result<Arc<Journal>, ProofError>> {
        let anchor = self.anchors.get(journal)?;
        let mut cache = self.journals.lock().await;
        if let Some(cached) = cache.get(&journal)
            && cached.chain.roster_end() >= at
        {
            return Some(Ok(cached.clone()));
        }
        let proof = match journal_proof(&*self.transport, anchor).await? {
            Ok(proof) => proof,
            Err(error) => return Some(Err(error)),
        };
        let authority = Authority {
            journal: proof.clone(),
            genesis: anchor.genesis().clone(),
            links: proof.links.clone(),
        };
        let chain = match verify_authority(anchor, anchor.stream(), &authority) {
            Ok(chain) => chain,
            Err(error) => return Some(Err(error)),
        };
        let verified = Arc::new(Journal { proof, chain });
        cache.insert(journal, verified.clone());
        Some(Ok(verified))
    }


    /// L1-T: `f + 1` signers of an anchored journal's ensemble stamp
    /// `challenge` (TM4, `verify_stamps_any`). Each anchor's own-log members
    /// are asked; the stamps verify against any verified ensemble.
    pub(crate) async fn stamp(&self, challenge: [u8; 32]) -> Option<journal_contract::next::Stamp> {
        let mut chains = Vec::new();
        let mut asks = FuturesUnordered::new();
        for anchor in self.anchors.iter() {
            if let Some(Ok(journal)) = self.journal(anchor.journal(), Lsn(0)).await {
                chains.push(journal);
            }
            for (member, _) in &anchor.genesis().members {
                let keeper = member.keeper;
                let transport = &*self.transport;
                asks.push(async move {
                    let request = Request::Stamp { challenge };
                    tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await
                });
            }
        }
        let mut stamps = Vec::new();
        while let Some(answer) = asks.next().await {
            if let Ok(Ok(Reply::Stamp(stamp))) = answer
                && stamp.challenge == challenge
                && !stamps.iter().any(|known: &stamp::Stamp| known.keeper == stamp.keeper)
            {
                stamps.push(stamp);
            }
        }
        let verified = stamp::verify_stamps_any(
            chains.iter().map(|journal| &journal.chain),
            &self.anchors,
            &challenge,
            &stamps,
        )
        .ok()?;
        let (lower_micros, upper_micros) = verified.bound();
        let shares = verified
            .members()
            .iter()
            .filter_map(|bound| {
                let signed = stamps.iter().find(|stamp| stamp.keeper == bound.keeper)?;
                Some(journal_contract::next::StampShare {
                    keeper: bound.keeper.0,
                    lower_micros: bound.lower_micros,
                    upper_micros: bound.upper_micros,
                    signature: signed.signature,
                })
            })
            .collect();
        Some(journal_contract::next::Stamp {
            challenge,
            lower_micros,
            upper_micros,
            shares,
        })
    }
}

/// The first member's answer to `Chain{stream, from: 0}`.
async fn chain_of(
    transport: &dyn Transport,
    members: &[KeeperId],
    stream: StreamId,
) -> Option<(Genesis, Vec<CertifiedLink>, Option<Certificate>)> {
    let mut asks: FuturesUnordered<_> = members
        .iter()
        .map(|&keeper| async move {
            let request = Request::Chain {
                stream,
                from: LinkIndex(0),
            };
            tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await
        })
        .collect();
    // The longest certified answer: a lagging member may miss the terminal.
    let mut best: Option<(Genesis, Vec<CertifiedLink>, Option<Certificate>)> = None;
    while let Some(answer) = asks.next().await {
        if let Ok(Ok(Reply::Chain {
            genesis,
            links,
            certified,
        })) = answer
        {
            let better = best.as_ref().is_none_or(|(_, known, head)| {
                links.len() > known.len()
                    || (links.len() == known.len()
                        && certified.as_ref().map(|c| c.statement.size)
                            > head.as_ref().map(|c| c.statement.size))
            });
            if better {
                best = Some((genesis, links, certified));
            }
        }
    }
    best
}

/// `anchor`'s own-log proof: its certified links, its newest certified head
/// as the cut, and every roster record through that head.
async fn journal_proof(
    transport: &dyn Transport,
    anchor: &Anchor,
) -> Option<Result<JournalProof, ProofError>> {
    let members: Vec<KeeperId> = anchor
        .genesis()
        .members
        .iter()
        .map(|(member, _)| member.keeper)
        .collect();
    let (_, links, certified) = chain_of(transport, &members, anchor.stream()).await?;
    let Some(head) = certified else {
        return Some(Ok(JournalProof {
            links,
            cut: None,
            roster_records: Vec::new(),
        }));
    };
    let size = head.statement.size;
    let mut roster_records = Vec::new();
    let mut next = 1u64;
    'read: while next <= size {
        for &keeper in &members {
            let request = Request::Read {
                stream: anchor.stream(),
                from: Lsn(next),
                max: ROSTER_PAGE,
                wait_ms: 0,
            };
            let Ok(Ok(Reply::Records { records, .. })) =
                tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await
            else {
                continue;
            };
            let start = next;
            for (at, bytes) in records {
                if at.0 != next || at.0 > size {
                    break;
                }
                match RosterRecord::decode(&bytes) {
                    Ok(record) => roster_records.push(record),
                    Err(error) => return Some(Err(error)),
                }
                next += 1;
            }
            if next > start {
                continue 'read;
            }
        }
        // No member served the next page: the proof cannot be completed.
        return None;
    }
    Some(Ok(JournalProof {
        links,
        cut: Some(CertifiedCut {
            root: head.statement.root,
            end: Lsn(size),
            head,
            path: Vec::new(),
        }),
        roster_records,
    }))
}
