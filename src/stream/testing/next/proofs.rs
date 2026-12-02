use journal_history::attest::{Authority, VerifiedChain};

/// Input to a deliberately invalid raw authority proof.
pub trait Tamper {
    fn tampered(self) -> Authority;
}

impl Tamper for &Authority {
    fn tampered(self) -> Authority {
        let mut proof = self.clone();
        if let Some(last) = proof.links.last_mut() {
            last.link.previous[0] ^= 1;
        } else {
            proof.genesis.nonce ^= 1;
        }
        proof
    }
}

impl Tamper for (&VerifiedChain, &Authority) {
    fn tampered(self) -> Authority {
        let (chain, proof) = self;
        assert_eq!(proof.genesis.stream_id().ok(), Some(chain.stream()));
        assert_eq!(proof.links.len() as u64, chain.link().0);
        proof.tampered()
    }
}

pub fn tamper(input: impl Tamper) -> Authority {
    input.tampered()
}
