//! Members, ensembles, stream geneses and the journal anchor (section 4.1–4.3).

use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
};

use crate::{
    Genesis, Identity, JournalId, KeeperId, LinkIndex, ProofError, StreamId,
    encoding::{Take, put_short, put_u8, put_u64, put_u128},
};

const GENESIS: &[u8] = b"logkeeper/genesis\0";
const NAMESPACE: &[u8] = b"logkeeper/opening-namespace/v1\0";
const JOURNAL: &[u8] = b"logkeeper/journal\0";
/// Largest anchor file: three members with the longest zones.
const MAX_ANCHOR_BYTES: u64 = 1024;

/// One member of a stream's ensemble.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Member {
    pub keeper: KeeperId,
    /// The keeper's Ed25519 history key.
    pub key: [u8; 32],
    /// The keeper's Ed25519 timed-sample attestation key, if it attests.
    pub attestation: Option<[u8; 32]>,
}

impl Member {
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        put_u128(out, self.keeper.0);
        out.extend_from_slice(&self.key);
        match self.attestation {
            None => put_u8(out, 0),
            Some(key) => {
                put_u8(out, 1);
                out.extend_from_slice(&key);
            }
        }
    }

    pub(crate) fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        let keeper = KeeperId(input.u128()?);
        let key = input.array()?;
        let attestation = match input.u8()? {
            0 => None,
            1 => Some(input.array()?),
            _ => return Err(ProofError::Encoding),
        };
        if keeper.0 == 0 {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            keeper,
            key,
            attestation,
        })
    }
}

/// The three members governing a stream's entries after a link.
pub type Ensemble = [Member; 3];

/// Distinct nonzero keepers with distinct keys.
pub fn valid_ensemble(ensemble: &Ensemble) -> bool {
    let [a, b, c] = ensemble;
    [a, b, c].iter().all(|member| member.keeper.0 != 0)
        && a.keeper != b.keeper
        && a.keeper != c.keeper
        && b.keeper != c.keeper
        && a.key != b.key
        && a.key != c.key
        && b.key != c.key
}

fn put_ensemble(out: &mut Vec<u8>, ensemble: &Ensemble) {
    for member in ensemble {
        member.put(out);
    }
}

fn take_ensemble(input: &mut Take<'_>) -> Result<Ensemble, ProofError> {
    let ensemble = [
        Member::take(input)?,
        Member::take(input)?,
        Member::take(input)?,
    ];
    if !valid_ensemble(&ensemble) {
        return Err(ProofError::Genesis);
    }
    Ok(ensemble)
}

/// Builds a stream genesis. Its digest is the stream's ID, so a fresh `nonce`
/// gives a fresh stream. The ensemble's keys must be the roster's at
/// `roster_link` for the genesis to verify.
pub fn genesis(
    journal: JournalId,
    creator: &Identity,
    nonce: u128,
    roster_link: LinkIndex,
    ensemble: &Ensemble,
) -> Genesis {
    placed_genesis(GENESIS, journal, creator, nonce, roster_link, ensemble)
}

pub fn namespace_genesis(
    journal: JournalId,
    creator: &Identity,
    nonce: u128,
    roster_link: LinkIndex,
    ensemble: &Ensemble,
) -> Genesis {
    placed_genesis(NAMESPACE, journal, creator, nonce, roster_link, ensemble)
}

fn placed_genesis(prefix: &[u8], journal: JournalId, creator: &Identity, nonce: u128, roster_link: LinkIndex, ensemble: &Ensemble) -> Genesis {
    let mut out = prefix.to_vec();
    put_u128(&mut out, journal.0);
    put_short(&mut out, creator.as_str().as_bytes());
    put_u128(&mut out, nonce);
    put_u64(&mut out, roster_link.0);
    put_ensemble(&mut out, ensemble);
    Genesis::new(out.into())
}

/// The fields of a stream genesis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamGenesis {
    pub journal: JournalId,
    pub creator: Identity,
    pub nonce: u128,
    pub roster_link: LinkIndex,
    pub ensemble: Ensemble,
}

impl StreamGenesis {
    pub fn parse(genesis: &Genesis) -> Result<Self, ProofError> {
        let bytes = genesis.keyed().map_or_else(|| genesis.as_bytes().as_ref(), |parts| parts.placement);
        let rest = bytes.strip_prefix(GENESIS).or_else(|| bytes.strip_prefix(NAMESPACE)).ok_or(ProofError::Genesis)?;
        let mut input = Take::new(rest);
        let journal = JournalId(input.u128()?);
        let creator = std::str::from_utf8(input.short()?).map_err(|_| ProofError::Genesis)?;
        let creator = Identity::from(creator);
        let nonce = input.u128()?;
        let roster_link = LinkIndex(input.u64()?);
        let ensemble = take_ensemble(&mut input)?;
        input.finish()?;
        Ok(Self {
            journal,
            creator,
            nonce,
            roster_link,
            ensemble,
        })
    }

    pub fn is_namespace(genesis: &Genesis) -> bool {
        genesis.as_bytes().starts_with(NAMESPACE)
            || genesis.keyed().is_some_and(|keyed| keyed.namespace && keyed.placement.starts_with(NAMESPACE))
    }
}

/// A roster keeper: its current member key set and its zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enrolled {
    pub member: Member,
    pub zone: String,
}

/// The enrolled keepers at one journal-chain link.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roster(BTreeMap<KeeperId, Enrolled>);

impl Roster {
    pub fn get(&self, keeper: KeeperId) -> Option<&Enrolled> {
        self.0.get(&keeper)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Enrolled> {
        self.0.values()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds a keeper or replaces its keys. No other keeper may hold its key.
    pub(crate) fn enroll(&mut self, member: Member, zone: String) -> Result<(), ProofError> {
        let reused = self.0.values().any(|enrolled| {
            enrolled.member.keeper != member.keeper && enrolled.member.key == member.key
        });
        if member.keeper.0 == 0 || zone.is_empty() || zone.len() > u8::MAX as usize || reused {
            return Err(ProofError::Link);
        }
        self.0.insert(member.keeper, Enrolled { member, zone });
        Ok(())
    }

    pub(crate) fn retire(&mut self, keeper: KeeperId) -> Result<(), ProofError> {
        self.0.remove(&keeper).map(drop).ok_or(ProofError::Link)
    }
}

pub(crate) fn put_zone(out: &mut Vec<u8>, zone: &str) {
    put_u8(out, zone.len().try_into().expect("zone fits u8"));
    out.extend_from_slice(zone.as_bytes());
}

pub(crate) fn take_zone(input: &mut Take<'_>) -> Result<String, ProofError> {
    let len = input.u8()?.into();
    let zone = std::str::from_utf8(input.bytes(len)?).map_err(|_| ProofError::Encoding)?;
    if zone.is_empty() {
        return Err(ProofError::Encoding);
    }
    Ok(zone.to_owned())
}

/// The journal genesis: the trust anchor every proof verifies against. It is
/// given to consumers as one opaque file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    bytes: Genesis,
    journal: JournalId,
    members: [Enrolled; 3],
}

impl Anchor {
    /// The journal genesis of the first journal ensemble, each member with its zone.
    pub fn new(journal: JournalId, members: [Enrolled; 3]) -> Result<Self, ProofError> {
        let mut out = JOURNAL.to_vec();
        put_u128(&mut out, journal.0);
        for enrolled in &members {
            if enrolled.zone.is_empty() || enrolled.zone.len() > u8::MAX as usize {
                return Err(ProofError::Anchor);
            }
            enrolled.member.put(&mut out);
            put_zone(&mut out, &enrolled.zone);
        }
        Self::from_bytes(&out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        input.expect(JOURNAL).map_err(|_| ProofError::Anchor)?;
        let journal = JournalId(input.u128()?);
        let mut take = || -> Result<Enrolled, ProofError> {
            let member = Member::take(&mut input)?;
            let zone = take_zone(&mut input)?;
            Ok(Enrolled { member, zone })
        };
        let members = [take()?, take()?, take()?];
        input.finish()?;
        let ensemble = members.clone().map(|enrolled| enrolled.member);
        if journal.0 == 0 || !valid_ensemble(&ensemble) {
            return Err(ProofError::Anchor);
        }
        Ok(Self {
            bytes: Genesis::new(bytes.to_vec().into()),
            journal,
            members,
        })
    }

    /// Reads an anchor file in full.
    pub fn read(file: &mut impl Read) -> io::Result<Self> {
        let mut bytes = Vec::new();
        file.take(MAX_ANCHOR_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_ANCHOR_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "anchor file too large",
            ));
        }
        Self::from_bytes(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    pub fn write_to(&self, file: &mut impl Write) -> io::Result<()> {
        file.write_all(self.bytes.as_bytes())
    }

    pub fn journal(&self) -> JournalId {
        self.journal
    }

    /// The journal genesis bytes: the journal stream's genesis.
    pub fn genesis(&self) -> &Genesis {
        &self.bytes
    }

    /// The journal stream, whose chain is the journal chain.
    pub fn stream(&self) -> StreamId {
        self.bytes.stream_id()
    }

    /// The first journal ensemble.
    pub fn ensemble(&self) -> Ensemble {
        self.members.clone().map(|enrolled| enrolled.member)
    }

    /// The roster at the journal genesis.
    pub fn roster(&self) -> Roster {
        let mut roster = Roster::default();
        for enrolled in &self.members {
            roster.0.insert(enrolled.member.keeper, enrolled.clone());
        }
        roster
    }

    /// Whether the journal IDs, keeper IDs, and signing keys are disjoint at genesis.
    /// Deployment fault domains and later roster changes require separate checks.
    pub fn independent_of(&self, other: &Self) -> bool {
        self.journal != other.journal
            && self.members.iter().all(|left| {
                other.members.iter().all(|right| {
                    let (left, right) = (left.member, right.member);
                    left.keeper != right.keeper
                        && std::iter::once(left.key)
                            .chain(left.attestation)
                            .all(|key| key != right.key && Some(key) != right.attestation)
                })
            })
    }
}

/// The journal a genesis names, for either a stream or a journal genesis.
pub(crate) fn genesis_journal(genesis: &Genesis) -> Option<JournalId> {
    let bytes = genesis.as_bytes();
    [GENESIS, JOURNAL].iter().find_map(|domain| {
        let rest = bytes.strip_prefix(*domain)?;
        Some(JournalId(u128::from_be_bytes(
            rest.get(..16)?.try_into().ok()?,
        )))
    })
}
