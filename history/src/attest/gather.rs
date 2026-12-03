//! Certified links for the proposer's `Certified` piggyback.
//!
//! Keepers sign the cut they commit. When that cut ends exactly at a link
//! (`size == link.at`, `link == index`), the statement is also the link's own
//! statement ([`CertifiedLink::statement`]), so a quorum certificate of it
//! certifies the link. The proposer feeds every share it receives into one
//! [`Gatherer`] per segment, and attaches [`Gatherer::head`] and
//! [`Gatherer::certified_links`] to each `Accept`. Keepers store those links
//! beside their image, serve them in `Chain` proofs, and need them before
//! retiring a history key.

use std::collections::{BTreeMap, BTreeSet, HashMap, btree_map};

use crate::kernel::{Ensemble, Genesis, Link as EntryLink, authority::majority};
use crate::{LinkIndex, ProofError, Share, StreamId};

use super::{Certificate, CertifiedLink, Committed, Link, collect_certificate};

/// Most candidate shares kept for one statement, per ensemble member. A
/// keeper's first share does not shadow a later valid one, and a faulty
/// keeper cannot grow the pending set without bound.
const SHARES_PER_MEMBER: usize = 4;

/// The signed history envelopes of a segment's links, link 1 first: each
/// names the segment, its index, and the digest of the link (or genesis)
/// before it. `links` are the segment's links in chain order, as `Observe`
/// or the holder's prefix knows them.
pub fn envelopes(genesis: &Genesis, links: &[EntryLink]) -> Result<Vec<Link>, ProofError> {
    let stream = genesis.stream_id()?;
    let mut previous = genesis.digest()?;
    let mut out = Vec::with_capacity(links.len());
    for (offset, entry) in links.iter().enumerate() {
        let link = Link {
            stream,
            index: LinkIndex(offset as u64 + 1),
            previous,
            entry: entry.clone(),
        };
        previous = link.digest()?;
        out.push(link);
    }
    Ok(out)
}

impl CertifiedLink {
    /// `link` with `certificate`, if the certificate's statement is exactly
    /// `link`'s own cut (same stream, index, position and link digest).
    pub fn from_certificate(link: Link, certificate: &Certificate) -> Option<CertifiedLink> {
        let candidate = CertifiedLink {
            link,
            root: certificate.statement.root,
            shares: certificate.shares.clone(),
        };
        (candidate.statement().ok()? == certificate.statement).then_some(candidate)
    }
}

/// Quorum certificates of one segment, assembled from single-keeper shares
/// under the segment's one ensemble. Pure: no I/O and no clock.
#[derive(Clone, Debug)]
pub struct Gatherer {
    stream: StreamId,
    ensemble: Ensemble,
    pending: HashMap<Committed, Vec<Share>>,
    head: Option<Certificate>,
    /// Per link index, the certificate of the smallest cut naming it. A
    /// link's own cut is the smallest such cut (`cut_ok`), so this is the
    /// link's certificate whenever one completed.
    links: BTreeMap<LinkIndex, Certificate>,
}

impl Gatherer {
    pub fn new(stream: StreamId, ensemble: Ensemble) -> Self {
        Self {
            stream,
            ensemble,
            pending: HashMap::new(),
            head: None,
            links: BTreeMap::new(),
        }
    }

    pub fn stream(&self) -> StreamId {
        self.stream
    }

    /// Adds shares from one reply. Shares of other segments, and of
    /// statements that can no longer advance the head or certify a link,
    /// are ignored.
    pub fn gather(&mut self, certificates: impl IntoIterator<Item = Certificate>) {
        let cap = SHARES_PER_MEMBER.saturating_mul(self.ensemble.len());
        for certificate in certificates {
            let statement = certificate.statement;
            if statement.stream != self.stream || !self.wanted(&statement) {
                continue;
            }
            let shares = self.pending.entry(statement).or_default();
            for share in certificate.shares {
                if shares.len() < cap && !shares.contains(&share) {
                    shares.push(share);
                }
            }
            let signers = shares
                .iter()
                .map(|share| share.keeper)
                .collect::<BTreeSet<_>>();
            if !majority(self.ensemble.len() as u8, signers.len()) {
                continue;
            }
            if let Some(complete) =
                collect_certificate(statement, &self.ensemble, shares.iter().cloned())
            {
                self.pending.remove(&statement);
                self.complete(complete);
            }
        }
        let head = self.head_cut();
        let links = &self.links;
        self.pending
            .retain(|statement, _| wanted(head, links, statement));
    }

    /// The newest certified cut.
    pub fn head(&self) -> Option<&Certificate> {
        self.head.as_ref()
    }

    /// The links among `envelopes` that carry a certificate of exactly their
    /// own cut, in the order given.
    pub fn certified_links(&self, envelopes: &[Link]) -> Vec<CertifiedLink> {
        envelopes
            .iter()
            .filter(|link| link.stream == self.stream)
            .filter_map(|link| {
                let certificate = self.links.get(&link.index)?;
                CertifiedLink::from_certificate(link.clone(), certificate)
            })
            .collect()
    }

    fn head_cut(&self) -> Option<(u64, LinkIndex)> {
        self.head
            .as_ref()
            .map(|head| (head.statement.size, head.statement.link))
    }

    fn wanted(&self, statement: &Committed) -> bool {
        wanted(self.head_cut(), &self.links, statement)
    }

    fn complete(&mut self, certificate: Certificate) {
        let statement = certificate.statement;
        if self
            .head_cut()
            .is_none_or(|cut| cut < (statement.size, statement.link))
        {
            self.head = Some(certificate.clone());
        }
        if statement.link.0 == 0 {
            return;
        }
        match self.links.entry(statement.link) {
            btree_map::Entry::Vacant(slot) => {
                slot.insert(certificate);
            }
            btree_map::Entry::Occupied(mut slot) => {
                if statement.size < slot.get().statement.size {
                    slot.insert(certificate);
                }
            }
        }
    }
}

/// A pending statement is worth completing if it would advance the head, or
/// it is a smaller cut of a link than any certified one.
fn wanted(
    head: Option<(u64, LinkIndex)>,
    links: &BTreeMap<LinkIndex, Certificate>,
    statement: &Committed,
) -> bool {
    let advances = head.is_none_or(|cut| cut < (statement.size, statement.link));
    let smaller_link_cut = statement.link.0 > 0
        && links
            .get(&statement.link)
            .is_none_or(|known| statement.size < known.statement.size);
    advances || smaller_link_cut
}
