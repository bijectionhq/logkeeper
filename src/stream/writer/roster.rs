//! A journal's roster, folded from its own log's `RosterRecord`s.

use std::collections::HashMap;

use journal_history::{
    KeeperId, Lsn,
    attest::{RosterEntry, RosterRecord},
};

/// The enrolled, non-retired keepers of one journal at a log position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Roster {
    /// The journal log position of the last record folded in; a segment
    /// placed from this roster carries it as `roster_at`.
    pub at: Lsn,
    pub entries: Vec<RosterEntry>,
    /// The position of the newest `Snapshot` record folded in (`Lsn(0)`
    /// for none): the roster class restates the roster every
    /// `snapshot_every` records after it.
    pub snapshot_at: Lsn,
}

impl Default for Roster {
    fn default() -> Self {
        Self::initial(&[])
    }
}

impl Roster {
    pub(crate) fn initial(entries: &[RosterEntry]) -> Self {
        Self {
            at: Lsn(0),
            entries: entries.to_vec(),
            snapshot_at: Lsn(0),
        }
    }

    pub(crate) fn apply(&mut self, at: Lsn, record: RosterRecord) {
        match record {
            RosterRecord::Enroll(entry) | RosterRecord::Rotate(entry) => {
                match self
                    .entries
                    .iter_mut()
                    .find(|current| current.member.keeper == entry.member.keeper)
                {
                    Some(current) => *current = entry,
                    None => self.entries.push(entry),
                }
            }
            RosterRecord::Retire(keeper) => {
                self.entries.retain(|entry| entry.member.keeper != keeper);
            }
            // A restatement of the whole roster: folding may start here.
            RosterRecord::Snapshot(entries) => {
                self.entries = entries;
                self.snapshot_at = at;
            }
        }
        self.at = at;
    }

    pub fn get(&self, keeper: KeeperId) -> Option<&RosterEntry> {
        self.entries
            .iter()
            .find(|entry| entry.member.keeper == keeper)
    }

    /// Keeper to its enrolled history key.
    pub(crate) fn keys(&self) -> HashMap<KeeperId, [u8; 32]> {
        self.entries
            .iter()
            .map(|entry| (entry.member.keeper, entry.member.key))
            .collect()
    }
}
