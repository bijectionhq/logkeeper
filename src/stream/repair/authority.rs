//! A verified repair tip and the exact history used to verify it.

use journal_history::{
    ProofError, StreamId,
    attest::{Anchor, Authority, VerifiedChain, verify_authority},
    kernel::{Ballot, LinkKind, Tenure},
};

use crate::stream::proposer::seal::Known;

#[derive(Clone)]
pub(crate) struct Basis {
    chain: VerifiedChain,
    known: Known,
}

impl Basis {
    pub(crate) fn verify(
        anchor: &Anchor,
        stream: StreamId,
        proof: Authority,
    ) -> Result<Self, ProofError> {
        let chain = verify_authority(anchor, stream, &proof)?;
        let known = Known {
            genesis: proof.genesis,
            links: proof
                .links
                .into_iter()
                .map(|certified| certified.link.entry)
                .collect(),
        };
        Ok(Self { chain, known })
    }

    pub(crate) fn chain(&self) -> &VerifiedChain {
        &self.chain
    }

    pub(crate) fn known(&self) -> Known {
        self.known.clone()
    }

    /// The newest certified seal that excludes this ballot.
    pub(super) fn fencing_tenure(&self, ballot: Ballot) -> Option<Tenure> {
        self.known
            .links
            .iter()
            .rev()
            .find_map(|link| match link.kind {
                LinkKind::Seal { proposal, tenure }
                    if link.epoch > ballot.epoch
                        || (link.epoch == ballot.epoch
                            && (proposal != ballot.proposal || tenure != ballot.tenure)) =>
                {
                    Some(tenure)
                }
                _ => None,
            })
    }
}
