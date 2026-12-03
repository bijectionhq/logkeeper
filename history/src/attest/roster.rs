use std::collections::{BTreeMap, BTreeSet};

use super::framing::{ANCHOR, ROSTER, finished, strip_tag};
use crate::kernel::authority;
use crate::kernel::{Durability, Genesis, Member, Params, Scope, ShareKey, StreamConfig, Zone};
use crate::{Digest, JournalId, KeeperId, Lsn, ProofError, StreamId};

use super::body::body;
use super::encoding::{decode_scope, decode_zone, scope_body, valid_zone};
use super::fields::{
    RosterEntryBody, RosterRecordBody, put_anchor_body, take_anchor_body, take_roster_record,
};
use super::verify::rules;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RosterEntry {
    pub member: Member,
    pub zone: Zone,
    pub attestation: Option<Digest>,
}

impl RosterEntry {
    fn body(&self) -> RosterEntryBody<'_> {
        RosterEntryBody {
            member: self.member,
            zone: self.zone.as_bytes(),
            attestation: self.attestation,
        }
    }

    fn from_body(body: RosterEntryBody<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            member: body.member,
            zone: decode_zone(body.zone)?,
            attestation: body.attestation,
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
    /// Restates the whole active roster at this position, in keeper order.
    /// It changes nothing: the fold checks it equals the roster in force.
    /// Readers may start folding at the newest snapshot (roster class).
    Snapshot(Vec<RosterEntry>),
}

impl RosterRecord {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = ROSTER.to_vec();
        let body = match self {
            Self::Enroll(entry) => RosterRecordBody::Enroll(entry.body()),
            Self::Retire(keeper) => RosterRecordBody::Retire(*keeper),
            Self::Rotate(entry) => RosterRecordBody::Rotate(entry.body()),
            Self::Snapshot(entries) => {
                RosterRecordBody::Snapshot(entries.iter().map(RosterEntry::body).collect())
            }
        };
        if !body.put(&mut out) {
            return Err(ProofError::Encoding);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, ROSTER).ok_or(ProofError::Encoding)?);
        let record = take_roster_record(&mut input).ok_or(ProofError::Encoding)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(match record {
            RosterRecordBody::Enroll(entry) => Self::Enroll(RosterEntry::from_body(entry)?),
            RosterRecordBody::Retire(keeper) => Self::Retire(keeper),
            RosterRecordBody::Rotate(entry) => Self::Rotate(RosterEntry::from_body(entry)?),
            RosterRecordBody::Snapshot(entries) => Self::Snapshot(
                entries
                    .into_iter()
                    .map(RosterEntry::from_body)
                    .collect::<Result<_, _>>()?,
            ),
        })
    }
}

/// The config of a journal's own log. It serves no database: no share key,
/// and one reader (its steward).
pub fn journal_config() -> StreamConfig {
    StreamConfig {
        share: ShareKey(0),
        read_fanout: 1,
    }
}

/// Locally configured trust root and the journal's initial roster. The
/// journal stream is a single segment whose writer and reader scope is the
/// anchor's scope (the journal's steward, whose `roster` class writes it).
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
        scope: Scope,
        initial: Vec<RosterEntry>,
    ) -> Result<Self, ProofError> {
        let genesis = Genesis {
            journal,
            nonce: 0,
            roster_at: Lsn(0),
            params,
            members: initial
                .iter()
                .map(|entry| (entry.member, entry.zone.clone()))
                .collect(),
            base: Lsn(0),
            prev: None,
            writer_scope: scope.clone(),
            reader_scope: scope,
            durability: Durability::Quorum,
            config: journal_config(),
            fork: None,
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
        let initial: Vec<_> = self.initial.iter().map(RosterEntry::body).collect();
        assert!(
            put_anchor_body(
                &mut out,
                self.genesis.journal,
                self.genesis.params,
                scope_body(&self.genesis.writer_scope),
                &initial
            ),
            "anchor validates every member"
        );
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, ANCHOR).ok_or(ProofError::Encoding)?);
        let (journal, params, scope, initial) =
            take_anchor_body(&mut input).ok_or(ProofError::Encoding)?;
        let scope = decode_scope(scope)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        let initial = initial
            .into_iter()
            .map(RosterEntry::from_body)
            .collect::<Result<_, _>>()?;
        Self::new(journal, params, scope, initial)
    }

    pub fn journal(&self) -> JournalId {
        self.genesis.journal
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
    /// The journal stream of the anchor this roster folds from.
    anchor: StreamId,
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
            anchor: anchor.stream(),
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
            // A restatement: exactly the active roster, in keeper order.
            RosterRecord::Snapshot(entries) => self
                .at(self.end)
                .is_some_and(|active| active.eq(entries.iter())),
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
            RosterRecord::Snapshot(_) => {}
        }
        self.end = at;
        Ok(())
    }

    pub(super) fn end(&self) -> Lsn {
        self.end
    }

    /// Whether this roster folds from `anchor`.
    pub(super) fn anchored(&self, anchor: &Anchor) -> bool {
        self.anchor == anchor.stream()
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
