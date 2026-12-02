//! A verified repair tip and the exact history used to verify it.

use journal_history::{
    ProofError, StreamId,
    attest::{Anchor, Authority, VerifiedChain, verify_authority},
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
}
