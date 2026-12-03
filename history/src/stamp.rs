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
use crate::attest::VerifiedChain;
#[cfg(not(verus_keep_ghost))]
use crate::attest::framing::{STAMP, finished, strip_tag};
use crate::{Digest, KeeperId, ProofError};
#[cfg(not(verus_keep_ghost))]
use crate::{Signer, encoding::Take, verify_signature};

#[cfg(verus_keep_ghost)]
const STAMP: &[u8; 19] = b"logkeeper/stamp/v1\0";

#[cfg(verus_keep_ghost)]
verus! {
    spec fn big_endian(value: u128, width: usize) -> Seq<u8> {
        Seq::new(width as nat, |i: int| (value >> ((width - 1 - i) * 8) as u128) as u8)
    }

    pub closed spec fn statement_bytes(challenge: Digest, keeper: KeeperId,
        lower: i64, upper: i64) -> Seq<u8> {
        STAMP@ + challenge@ + big_endian(keeper.0, 16)
            + big_endian(lower as u64 as u128, 8) + big_endian(upper as u64 as u128, 8)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(
    requires width <= 16,
    ensures final(out)@ == old(out)@ + big_endian(value, width),
))]
fn put_stamp_word(out: &mut Vec<u8>, value: u128, width: usize) {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= width <= 16, out@ == old(out)@ + big_endian(value, width).take(i as int),
        decreases width - i,
    ))]
    while i < width {
        let shift = ((width - 1 - i) * 8) as u128;
        out.push((value >> shift) as u8);
        i += 1;
        #[cfg(verus_keep_ghost)]
        proof! { assert(out@ =~= old(out)@ + big_endian(value, width).take(i as int)); }
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(big_endian(value, width).take(i as int) =~= big_endian(value, width)); }
}

/// Canonical statement shared by the stateless keeper and the verifier.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out@ == statement_bytes(*challenge, keeper, lower_micros, upper_micros),
))]
pub fn stamp_statement(
    challenge: &Digest,
    keeper: KeeperId,
    lower_micros: i64,
    upper_micros: i64,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(STAMP);
    out.extend_from_slice(challenge);
    put_stamp_word(&mut out, keeper.0, 16);
    put_stamp_word(&mut out, lower_micros as u64 as u128, 8);
    put_stamp_word(&mut out, upper_micros as u64 as u128, 8);
    out
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct Stamp {
    pub challenge: Digest,
    pub keeper: KeeperId,
    pub lower_micros: i64,
    pub upper_micros: i64,
    pub signature: [u8; 64],
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct MemberBound {
    pub keeper: KeeperId,
    pub lower_micros: i64,
    pub upper_micros: i64,
}

/// All supplied bounds, authenticated against one verified ensemble and challenge.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, PartialEq, Eq))]
pub struct VerifiedStamps {
    challenge: Digest,
    members: Vec<MemberBound>,
    bound: (i64, i64),
}

#[cfg(not(verus_keep_ghost))]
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

#[cfg(not(verus_keep_ghost))]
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
#[cfg(not(verus_keep_ghost))]
pub fn verify_stamps(
    chain: &VerifiedChain,
    challenge: &Digest,
    stamps: &[Stamp],
) -> Result<VerifiedStamps, ProofError> {
    verify_stamps_impl(
        chain.ensemble().len(),
        challenge,
        stamps,
        |keeper, bytes, signature| {
            let key = chain.attestation_key(keeper)?;
            verify_signature(&key, &bytes, &signature).then_some(key)
        },
    )
}

/// TM4: accepts the stamps if they verify as `f + 1` distinct members of
/// **any** verified ensemble of a journal in the region's anchor set (annex 2
/// §2.12). A fresh challenge per use and A-keys(f) forever make retired
/// members and old ensembles harmless, so pool scaling, journal extends and
/// key rotation never invalidate a correct stamp. With no verified ensemble
/// the act refuses (EG20.3).
#[cfg(not(verus_keep_ghost))]
pub fn verify_stamps_any<'a>(
    ensembles: impl IntoIterator<Item = &'a VerifiedChain>,
    anchors: &crate::attest::AnchorSet,
    challenge: &Digest,
    stamps: &[Stamp],
) -> Result<VerifiedStamps, ProofError> {
    let mut refusal = ProofError::Certificate;
    for chain in ensembles {
        let anchored = anchors
            .get(chain.journal())
            .is_some_and(|anchor| chain.verified_against(anchor));
        if !anchored {
            continue;
        }
        match verify_stamps(chain, challenge, stamps) {
            Ok(verified) => return Ok(verified),
            Err(error) => refusal = error,
        }
    }
    Err(refusal)
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(crate) open spec fn bounds_of(stamp: Stamp) -> MemberBound {
        MemberBound { keeper: stamp.keeper, lower_micros: stamp.lower_micros,
            upper_micros: stamp.upper_micros }
    }

    pub(crate) open spec fn bounds_tuple(bound: MemberBound) -> (u128, i64, i64) {
        (bound.keeper.0, bound.lower_micros, bound.upper_micros)
    }

    spec fn authenticated<F: Fn(KeeperId, Vec<u8>, [u8; 64]) -> Option<Digest>>(authenticate: F, challenge: Digest, stamp: Stamp, key: Digest) -> bool {
        exists|bytes: Vec<u8>| bytes@ == statement_bytes(challenge, stamp.keeper,
            stamp.lower_micros, stamp.upper_micros)
            && #[trigger] call_ensures(authenticate, (stamp.keeper, bytes, stamp.signature), Some(key))
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(eq => ensures eq == (left@ == right@)))]
fn same_digest(left: &Digest, right: &Digest) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= 32, forall|j: int| 0 <= j < i ==> left@[j] == right@[j],
        decreases 32 - i,
    ))]
    while i < 32 {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(left@ =~= right@); }
    true
}

// The caller looks up each keeper in the verified ensemble and authenticates
// the encoded statement. The verifier owns challenge binding, key uniqueness,
// exact member projection, and the quorum envelope.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires forall|keeper: KeeperId, bytes: Vec<u8>, signature: [u8; 64]|
        #[trigger] call_requires(authenticate, (keeper, bytes, signature)),
    ensures out matches Ok(verified) ==> (
        verified.challenge@ == challenge@
        && verified.members@.len() == stamps@.len()
        && ensemble_size / 2 < stamps@.len() <= ensemble_size
        && (forall|i: int| 0 <= i < stamps@.len() ==>
            (#[trigger] verified.members@[i]) == bounds_of(stamps@[i])
            && stamps@[i].challenge@ == challenge@
            && 0 < stamps@[i].lower_micros <= stamps@[i].upper_micros
            && verified.bound.0 <= stamps@[i].lower_micros
            && stamps@[i].upper_micros <= verified.bound.1)
        && (forall|i: int, j: int| 0 <= i < j < stamps@.len() ==>
            (#[trigger] stamps@[i]).keeper.0 != (#[trigger] stamps@[j]).keeper.0)
        && (exists|i: int| 0 <= i < stamps@.len() && (#[trigger] stamps@[i]).lower_micros == verified.bound.0)
        && (exists|i: int| 0 <= i < stamps@.len() && (#[trigger] stamps@[i]).upper_micros == verified.bound.1)
        && (exists|keys: Seq<Digest>| (#[trigger] keys.len()) == stamps@.len()
            && (forall|i: int| 0 <= i < stamps@.len() ==>
                #[trigger] authenticated(authenticate, *challenge, stamps@[i], keys[i]))
            && (forall|i: int, j: int| 0 <= i < j < keys.len() ==>
                (#[trigger] keys[i])@ != (#[trigger] keys[j])@))
    ),
))]
fn verify_stamps_impl(
    ensemble_size: usize,
    challenge: &Digest,
    stamps: &[Stamp],
    authenticate: impl Fn(KeeperId, Vec<u8>, [u8; 64]) -> Option<Digest>,
) -> Result<VerifiedStamps, ProofError> {
    if stamps.len() > ensemble_size {
        return Err(ProofError::Certificate);
    }
    let mut members = Vec::with_capacity(stamps.len());
    let mut intervals: Vec<(u128, i64, i64)> = Vec::with_capacity(stamps.len());
    let mut keys: Vec<Digest> = Vec::with_capacity(stamps.len());
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= stamps.len(), stamps.len() <= ensemble_size,
            keys@.len() == i, members@.len() == i, intervals@.len() == i,
            forall|keeper: KeeperId, bytes: Vec<u8>, signature: [u8; 64]|
                #[trigger] call_requires(authenticate, (keeper, bytes, signature)),
            forall|a: int| 0 <= a < i ==>
                (#[trigger] members@[a]) == bounds_of(stamps@[a])
                && stamps@[a].challenge@ == challenge@,
            forall|a: int| 0 <= a < i ==> (#[trigger] intervals@[a]) == bounds_tuple(bounds_of(stamps@[a])),
            forall|a: int| 0 <= a < i ==> #[trigger] authenticated(authenticate, *challenge, stamps@[a], keys@[a]),
            forall|a: int, b: int| 0 <= a < b < i ==> (#[trigger] keys@[a])@ != (#[trigger] keys@[b])@,
        decreases stamps.len() - i,
    ))]
    while i < stamps.len() {
        let stamp = &stamps[i];
        if !same_digest(&stamp.challenge, challenge) {
            return Err(ProofError::Share);
        }
        let bytes = stamp_statement(
            challenge,
            stamp.keeper,
            stamp.lower_micros,
            stamp.upper_micros,
        );
        #[cfg(verus_keep_ghost)]
        proof_decl! { let ghost encoded = bytes; }
        #[cfg(verus_keep_ghost)]
        proof! { assert(call_requires(authenticate, (stamp.keeper, encoded, stamp.signature))); }
        let Some(key) = authenticate(stamp.keeper, bytes, stamp.signature) else {
            return Err(ProofError::Share);
        };
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(authenticated(authenticate, *challenge, *stamp, key)) by {
                assert(call_ensures(authenticate, (stamp.keeper, encoded, stamp.signature), Some(key)));
            }
        }
        let mut j = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant j <= keys.len(),
                forall|a: int| 0 <= a < j ==> (#[trigger] keys@[a])@ != key@,
            decreases keys.len() - j,
        ))]
        while j < keys.len() {
            if same_digest(&keys[j], &key) {
                return Err(ProofError::Share);
            }
            j += 1;
        }
        keys.push(key);
        members.push(MemberBound {
            keeper: stamp.keeper,
            lower_micros: stamp.lower_micros,
            upper_micros: stamp.upper_micros,
        });
        intervals.push((stamp.keeper.0, stamp.lower_micros, stamp.upper_micros));
        i += 1;
    }
    let Some(bound) = accept_bound(&intervals, ensemble_size / 2) else {
        return Err(ProofError::Certificate);
    };
    #[cfg(verus_keep_ghost)]
    proof! {
        assert forall|i: int| 0 <= i < stamps@.len()
            implies 0 < (#[trigger] stamps@[i]).lower_micros <= stamps@[i].upper_micros
                && bound.0 <= stamps@[i].lower_micros && stamps@[i].upper_micros <= bound.1 by {
            assert(intervals@[i] == bounds_tuple(bounds_of(stamps@[i])));
        }
        assert forall|i: int, j: int| 0 <= i < j < stamps@.len()
            implies (#[trigger] stamps@[i]).keeper.0 != (#[trigger] stamps@[j]).keeper.0 by {
            assert(intervals@[i] == bounds_tuple(bounds_of(stamps@[i])));
            assert(intervals@[j] == bounds_tuple(bounds_of(stamps@[j])));
        }
        let low = choose|i: int| 0 <= i < intervals@.len() && bound.0 == (#[trigger] intervals@[i]).1;
        let high = choose|i: int| 0 <= i < intervals@.len() && bound.1 == (#[trigger] intervals@[i]).2;
        assert(stamps@[low].lower_micros == bound.0);
        assert(stamps@[high].upper_micros == bound.1);
        assert(exists|key_seq: Seq<Digest>| (#[trigger] key_seq.len()) == stamps@.len()
            && (forall|i: int| 0 <= i < stamps@.len() ==>
                #[trigger] authenticated(authenticate, *challenge, stamps@[i], key_seq[i]))
            && (forall|i: int, j: int| 0 <= i < j < key_seq.len() ==>
                (#[trigger] key_seq[i])@ != (#[trigger] key_seq[j])@));
    }
    Ok(VerifiedStamps {
        challenge: *challenge,
        members,
        bound,
    })
}
