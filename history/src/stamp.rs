//! Challenge-bound clock statements signed with roster attestation keys.
//!
//! The funded acts in Bijection Multi are the safety consumer of G12's
//! attested-clock premise. The signed verifier authenticates each bound with
//! the active ensemble's roster keys and preserves its member identity.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// Encloses the bounds of more than `f` distinct, authenticated members.
/// Callers must verify membership and the challenge-bound signature first.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() <==> (
            members.len() > f
            && (forall|i: int| 0 <= i < members.len() ==>
                0 < (#[trigger] members@[i]).1 && members@[i].1 <= members@[i].2)
            && (forall|i: int, j: int| 0 <= i < j < members.len() ==>
                (#[trigger] members@[i]).0 != (#[trigger] members@[j]).0)
        ),
        out matches Some((lower, upper)) ==> (
            (forall|i: int| 0 <= i < members.len() ==>
                lower <= (#[trigger] members@[i]).1 && members@[i].2 <= upper)
            && (exists|i: int| 0 <= i < members.len() && lower == (#[trigger] members@[i]).1)
            && (exists|i: int| 0 <= i < members.len() && upper == (#[trigger] members@[i]).2)
        ),
))]
pub fn accept_bound(members: &[(u128, i64, i64)], f: usize) -> Option<(i64, i64)> {
    if members.len() <= f {
        return None;
    }
    let mut lower = members[0].1;
    let mut upper = members[0].2;
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= members.len(), members.len() > f,
            forall|a: int| 0 <= a < i ==>
                0 < (#[trigger] members@[a]).1 && members@[a].1 <= members@[a].2,
            forall|a: int, b: int| 0 <= a < b < i ==>
                (#[trigger] members@[a]).0 != (#[trigger] members@[b]).0,
            forall|a: int| 0 <= a < i ==>
                lower <= (#[trigger] members@[a]).1 && members@[a].2 <= upper,
            exists|a: int| 0 <= a < members.len() && lower == (#[trigger] members@[a]).1,
            exists|a: int| 0 <= a < members.len() && upper == (#[trigger] members@[a]).2,
        decreases members.len() - i
    ))]
    while i < members.len() {
        let (keeper, low, high) = members[i];
        if low <= 0 || high < low {
            return None;
        }
        let mut j = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant j <= i < members.len(),
                keeper == members@[i as int].0,
                forall|a: int| 0 <= a < j ==> (#[trigger] members@[a]).0 != keeper,
            decreases i - j
        ))]
        while j < i {
            if members[j].0 == keeper {
                return None;
            }
            j += 1;
        }
        if low < lower {
            lower = low;
        }
        if high > upper {
            upper = high;
        }
        i += 1;
    }
    Some((lower, upper))
}

#[cfg(not(verus_keep_ghost))]
mod signed {
    use crate::encoding::{Take, put_u128};
    use crate::{Digest, KeeperId, ProofError, Signer, verify_signature};

    use crate::attest::VerifiedChain;
    use crate::attest::framing::{STAMP, finished, strip_tag};

    /// Canonical statement shared by the stateless keeper and the verifier.
    pub fn stamp_statement(
        challenge: &Digest,
        keeper: KeeperId,
        lower_micros: i64,
        upper_micros: i64,
    ) -> Vec<u8> {
        let mut out = STAMP.to_vec();
        out.extend_from_slice(challenge);
        put_u128(&mut out, keeper.0);
        out.extend_from_slice(&lower_micros.to_be_bytes());
        out.extend_from_slice(&upper_micros.to_be_bytes());
        out
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Stamp {
        pub challenge: Digest,
        pub keeper: KeeperId,
        pub lower_micros: i64,
        pub upper_micros: i64,
        pub signature: [u8; 64],
    }

    impl Stamp {
        pub fn sign(
            signer: &Signer,
            challenge: Digest,
            keeper: KeeperId,
            lower_micros: i64,
            upper_micros: i64,
        ) -> Self {
            Self {
                challenge,
                keeper,
                lower_micros,
                upper_micros,
                signature: signer.sign(&stamp_statement(
                    &challenge,
                    keeper,
                    lower_micros,
                    upper_micros,
                )),
            }
        }

        pub fn bytes(&self) -> Vec<u8> {
            let mut out = stamp_statement(
                &self.challenge,
                self.keeper,
                self.lower_micros,
                self.upper_micros,
            );
            out.extend_from_slice(&self.signature);
            out
        }

        pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
            let mut input = Take::new(strip_tag(bytes, STAMP).ok_or(ProofError::Encoding)?);
            let stamp = Self {
                challenge: input.array()?,
                keeper: KeeperId(input.u128()?),
                lower_micros: i64::from_be_bytes(input.array()?),
                upper_micros: i64::from_be_bytes(input.array()?),
                signature: input.array()?,
            };
            if !finished(input.remaining()) {
                return Err(ProofError::Encoding);
            }
            Ok(stamp)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct MemberBound {
        pub keeper: KeeperId,
        pub lower_micros: i64,
        pub upper_micros: i64,
    }

    /// All supplied bounds, authenticated against one verified ensemble and challenge.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct VerifiedStamps {
        challenge: Digest,
        members: Vec<MemberBound>,
        bound: (i64, i64),
    }

    impl VerifiedStamps {
        pub fn challenge(&self) -> &Digest {
            &self.challenge
        }

        pub fn members(&self) -> &[MemberBound] {
            &self.members
        }

        pub fn bound(&self) -> (i64, i64) {
            self.bound
        }
    }

    /// Verifies every supplied stamp and derives the enclosing interval.
    pub fn verify_stamps(
        chain: &VerifiedChain,
        challenge: &Digest,
        stamps: &[Stamp],
    ) -> Result<VerifiedStamps, ProofError> {
        if stamps.len() > chain.ensemble().len() {
            return Err(ProofError::Certificate);
        }
        let mut verified = Vec::with_capacity(stamps.len());
        let mut keys = std::collections::BTreeSet::new();
        for stamp in stamps {
            let key = chain
                .attestation_key(stamp.keeper)
                .ok_or(ProofError::Share)?;
            if stamp.challenge != *challenge
                || !keys.insert(key)
                || !verify_signature(
                    &key,
                    &stamp_statement(
                        challenge,
                        stamp.keeper,
                        stamp.lower_micros,
                        stamp.upper_micros,
                    ),
                    &stamp.signature,
                )
            {
                return Err(ProofError::Share);
            }
            verified.push((stamp.keeper.0, stamp.lower_micros, stamp.upper_micros));
        }
        let bound = super::accept_bound(&verified, chain.ensemble().len() / 2)
            .ok_or(ProofError::Certificate)?;
        let members = verified
            .into_iter()
            .map(|(keeper, lower_micros, upper_micros)| MemberBound {
                keeper: KeeperId(keeper),
                lower_micros,
                upper_micros,
            })
            .collect();
        Ok(VerifiedStamps {
            challenge: *challenge,
            members,
            bound,
        })
    }
}

#[cfg(not(verus_keep_ghost))]
pub use signed::{MemberBound, Stamp, VerifiedStamps, stamp_statement, verify_stamps};
