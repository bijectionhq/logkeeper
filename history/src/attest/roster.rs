use std::collections::{BTreeMap, BTreeSet};

use super::framing::{ANCHOR, ROSTER, finished, strip_tag};
use crate::encoding::{Take, put_u8, put_u128};
use crate::kernel::authority;
use crate::kernel::{Genesis, Member, Params, Zone};
use crate::{Digest, JournalId, KeeperId, Lsn, ProofError, StreamId};

use super::encoding::{
    put_member, put_params, put_zone, take_member, take_params, take_zone, valid_zone,
};
use super::verify::rules;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RosterEntry {
    pub member: Member,
    pub zone: Zone,
    pub attestation: Option<Digest>,
}

impl RosterEntry {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), ProofError> {
        put_member(out, &self.member);
        put_zone(out, &self.zone)?;
        match self.attestation {
            None => put_u8(out, 0),
            Some(key) => {
                put_u8(out, 1);
                out.extend_from_slice(&key);
            }
        }
        Ok(())
    }

    fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        let member = take_member(input)?;
        let zone = take_zone(input)?;
        let attestation = match input.u8()? {
            0 => None,
            1 => Some(input.array()?),
            _ => return Err(ProofError::Encoding),
        };
        Ok(Self {
            member,
            zone,
            attestation,
        })
    }
}

/// A journal-stream record applied at its committed record position.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RosterRecord {
    Enroll(RosterEntry),
    Retire(KeeperId),
    /// Updates the keys of an active keeper and preserves older snapshots.
    Rotate(RosterEntry),
}

impl RosterRecord {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = ROSTER.to_vec();
        match self {
            Self::Enroll(entry) => {
                put_u8(&mut out, 1);
                entry.put(&mut out)?;
            }
            Self::Retire(keeper) => {
                put_u8(&mut out, 2);
                put_u128(&mut out, keeper.0);
            }
            Self::Rotate(entry) => {
                put_u8(&mut out, 3);
                entry.put(&mut out)?;
            }
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, ROSTER).ok_or(ProofError::Encoding)?);
        let record = match input.u8()? {
            1 => Self::Enroll(RosterEntry::take(&mut input)?),
            2 => Self::Retire(KeeperId(input.u128()?)),
            3 => Self::Rotate(RosterEntry::take(&mut input)?),
            _ => return Err(ProofError::Encoding),
        };
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(record)
    }
}

/// Locally configured trust root and the journal's initial roster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    genesis: Genesis,
    initial: Vec<RosterEntry>,
    stream: StreamId,
}

impl Anchor {
    pub fn new(
        journal: JournalId,
        params: Params,
        initial: Vec<RosterEntry>,
    ) -> Result<Self, ProofError> {
        let genesis = Genesis {
            journal,
            creator: [0; 32],
            nonce: 0,
            roster_at: Lsn(0),
            params,
            members: initial
                .iter()
                .map(|entry| (entry.member, entry.zone.clone()))
                .collect(),
        };
        let mut attestation_keys = BTreeSet::new();
        if !authority::genesis_ok(&genesis)
            || !initial.iter().all(|entry| {
                entry.member.keeper.0 != 0
                    && valid_zone(&entry.zone)
                    && entry
                        .attestation
                        .is_none_or(|key| attestation_keys.insert(key))
            })
        {
            return Err(ProofError::Anchor);
        }
        let stream = genesis.stream_id()?;
        Ok(Self {
            genesis,
            initial,
            stream,
        })
    }

    pub fn genesis(&self) -> &Genesis {
        &self.genesis
    }

    pub fn stream(&self) -> StreamId {
        self.stream
    }

    pub fn initial(&self) -> &[RosterEntry] {
        &self.initial
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = ANCHOR.to_vec();
        put_u128(&mut out, self.genesis.journal.0);
        put_params(&mut out, self.genesis.params);
        for member in &self.initial {
            member.put(&mut out).expect("anchor validates every member");
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, ANCHOR).ok_or(ProofError::Encoding)?);
        let journal = JournalId(input.u128()?);
        let params = take_params(&mut input)?;
        let initial = (0..params.n)
            .map(|_| RosterEntry::take(&mut input))
            .collect::<Result<_, _>>()?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Self::new(journal, params, initial)
    }

    /// Early independence check. Settlement uses the full verified trust bases.
    pub fn independent_of(&self, other: &Self) -> bool {
        self.genesis.journal != other.genesis.journal
            && self.initial.iter().all(|left| {
                other.initial.iter().all(|right| {
                    left.member.keeper != right.member.keeper && left.member.key != right.member.key
                })
            })
    }
}

/// One enrollment remains in the index after retirement, preventing ID reuse.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Enrollment {
    versions: Vec<(Lsn, RosterEntry)>,
    retired: Option<Lsn>,
}

impl Enrollment {
    fn at(&self, at: Lsn) -> Option<&RosterEntry> {
        if self.retired.is_some_and(|retired| retired <= at) {
            return None;
        }
        let versions = self.versions.partition_point(|(from, _)| *from <= at);
        Some(&self.versions.get(versions.checked_sub(1)?)?.1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Roster {
    entries: BTreeMap<KeeperId, Enrollment>,
    history_keys: BTreeSet<Digest>,
    end: Lsn,
}

impl Roster {
    pub(super) fn fold(anchor: &Anchor, records: &[RosterRecord]) -> Result<Self, ProofError> {
        let mut roster = Self {
            entries: anchor
                .initial
                .iter()
                .map(|entry| {
                    (
                        entry.member.keeper,
                        Enrollment {
                            versions: vec![(Lsn(0), entry.clone())],
                            retired: None,
                        },
                    )
                })
                .collect(),
            history_keys: anchor
                .initial
                .iter()
                .map(|entry| entry.member.key)
                .collect(),
            end: Lsn(0),
        };
        for record in records {
            roster.apply(record)?;
        }
        Ok(roster)
    }

    pub(super) fn validate_extension(&self, record: &RosterRecord) -> Result<(), ProofError> {
        let allowed = match record {
            RosterRecord::Enroll(entry) => {
                let keeper = entry.member.keeper;
                rules::roster_step(true, self.entries.contains_key(&keeper), false)
                    && keeper.0 != 0
                    && valid_zone(&entry.zone)
                    && !self.history_keys.contains(&entry.member.key)
            }
            RosterRecord::Retire(keeper) => {
                rules::roster_step(false, true, self.get(self.end, *keeper).is_some())
            }
            RosterRecord::Rotate(entry) => {
                let previous = self.get(self.end, entry.member.keeper);
                rules::roster_step(false, true, previous.is_some())
                    && previous.is_some_and(|previous| {
                        entry != previous
                            && entry.zone == previous.zone
                            && (entry.member.key == previous.member.key
                                || !self.history_keys.contains(&entry.member.key))
                    })
            }
        };
        (allowed && self.end.0 < u64::MAX)
            .then_some(())
            .ok_or(ProofError::Genesis)
    }

    fn apply(&mut self, record: &RosterRecord) -> Result<(), ProofError> {
        self.validate_extension(record)?;
        let at = Lsn(self.end.0 + 1);
        match record {
            RosterRecord::Enroll(entry) => {
                self.history_keys.insert(entry.member.key);
                self.entries.insert(
                    entry.member.keeper,
                    Enrollment {
                        versions: vec![(at, entry.clone())],
                        retired: None,
                    },
                );
            }
            RosterRecord::Retire(keeper) => {
                self.entries
                    .get_mut(keeper)
                    .expect("retirement validates the identity")
                    .retired = Some(at);
            }
            RosterRecord::Rotate(entry) => {
                self.history_keys.insert(entry.member.key);
                self.entries
                    .get_mut(&entry.member.keeper)
                    .expect("rotation validates the identity")
                    .versions
                    .push((at, entry.clone()));
            }
        }
        self.end = at;
        Ok(())
    }

    pub(super) fn end(&self) -> Lsn {
        self.end
    }

    pub(super) fn at(&self, at: Lsn) -> Option<impl Iterator<Item = &RosterEntry>> {
        (at <= self.end).then(|| self.entries.values().filter_map(move |entry| entry.at(at)))
    }

    pub(super) fn get(&self, at: Lsn, keeper: KeeperId) -> Option<&RosterEntry> {
        (at <= self.end)
            .then(|| self.entries.get(&keeper)?.at(at))
            .flatten()
    }
}
