//! A fresh segment writer key ([`Signer::generate`]). It sits below `sign`
//! because it answers a contract [`Refusal`]: `sign` names no module above it
//! (crate-graph R8b, zero module cycles).

use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroize;

use super::Signer;
use crate::{ReadResult, Refusal};

impl Signer {
    /// A fresh key from the system random source. Its seed is zeroized
    /// once the key holds it; no PKCS#8 copy is made.
    pub fn generate() -> ReadResult<Self> {
        let mut seed = [0u8; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| Refusal::Unreachable)?;
        let signer = Self::from_seed(&seed);
        seed.zeroize();
        Ok(signer)
    }
}
