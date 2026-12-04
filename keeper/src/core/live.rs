use std::collections::{BTreeMap, VecDeque};

use logkeeper_contract::{BatchSeal, Digest32, Lsn, Record, SegmentGenesis, SegmentId, chain_step};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegState, seal_verifies};

pub(super) struct Live {
    pub(super) id: SegmentId,
    pub(super) genesis: SegmentGenesis,
    /// Ciphertext records `[base, accepted]`.
    pub(super) records: VecDeque<Record>,
    /// The chain digest at each held position, beside `records`.
    pub(super) chains: VecDeque<Digest32>,
    /// The chain digest at `base - 1`.
    pub(super) base_chain: Digest32,
    /// Writer seals of batches ending in `[base, accepted]`.
    pub(super) seals: BTreeMap<Lsn, BatchSeal>,
    pub(super) tip: Option<BatchSeal>,
    pub(super) signed: Option<BatchSeal>,
    /// Lowest retained position (initialized to `genesis.base`; advances on `Trim`).
    pub(super) base: Lsn,
    pub(super) accepted: Lsn,
    pub(super) commit: Lsn,
    pub(super) fenced: bool,
    pub(super) last_masking: Lsn,
    pub(super) last_heard: u64,
    pub(super) created: u64,
}

impl Live {
    pub(super) fn state(&self) -> SegState {
        SegState {
            fenced: self.fenced,
            accepted: self.accepted,
            commit: self.commit,
            last_masking: self.last_masking,
            base: self.base,
            tip: self.tip,
            signed: self.signed,
            fence: None,
        }
    }

    pub(super) fn chain_at(&self, at: Lsn) -> Option<Digest32> {
        if at.0 + 1 == self.base.0 {
            return Some(self.base_chain);
        }
        if at < self.base || at > self.accepted {
            return None;
        }
        self.chains.get((at.0 - self.base.0) as usize).copied()
    }

    pub(super) fn verifies(&self, seal: &BatchSeal) -> bool {
        seal_verifies(&self.genesis, self.id, seal)
    }

    /// HEADS-v1 H2: `seal.previous` against this keeper's chain at
    /// `seal.previous_last`: held in `[base - 1, accepted]`, or in `extra`,
    /// the chains a request's new records reach (`extra[i]` at
    /// `accepted + 1 + i`).
    pub(super) fn admit_previous(&self, seal: &BatchSeal, extra: &[Digest32]) -> law::PreviousAdmission {
        let at = seal.previous_last;
        let held = if at <= self.accepted {
            self.chain_at(at)
        } else {
            usize::try_from(at.0 - self.accepted.0 - 1)
                .ok()
                .and_then(|i| extra.get(i).copied())
        };
        law::previous_admission(held.is_some(), held == Some(seal.previous))
    }

    /// HEADS-v1 H2, H7: the `Equivocated` refusal of `seal`, with a held
    /// seal that equivocates with it (`BatchSeal::equivocates`, so the two
    /// seals alone are evidence): the one ending at `last`, else the one
    /// covering `last` (a held batch spanning it, which overlaps), else the
    /// one ending at `previous_last`, else any; `None` only if no held seal
    /// equivocates with it (e.g. the one that would was trimmed).
    pub(super) fn evidence(&self, seal: &BatchSeal) -> SegRefusal {
        use std::ops::Bound::{Excluded, Unbounded};
        let equivocates = |held: &&BatchSeal| held.equivocates(seal);
        let at_last = self.seals.get(&seal.last).filter(equivocates);
        let covering = self
            .seals
            .range((Excluded(seal.last), Unbounded))
            .next()
            .map(|(_, held)| held)
            .filter(|held| held.previous_last < seal.last)
            .filter(equivocates);
        let at_previous = self.seals.get(&seal.previous_last).filter(equivocates);
        let held = at_last
            .or(covering)
            .or(at_previous)
            .or_else(|| self.seals.values().find(|held| held.equivocates(seal)))
            .copied();
        SegRefusal::Equivocated { held }
    }

    /// HEADS-v1 H1, H7: the held seal at `seal.last` that `seal` does not
    /// re-sign (another `previous_last`, `previous` or `chain`,
    /// `law::reseal_admission`), which equivocates with it: the evidence of
    /// a definite `Equivocated`. `None` when no seal is held at that end or
    /// `seal` re-signs it.
    pub(super) fn reseal_conflict(&self, seal: &BatchSeal) -> Option<BatchSeal> {
        let held = self.seals.get(&seal.last).filter(|held| !seal.reseals(held)).copied();
        debug_assert!(held.is_none_or(|held| held.equivocates(seal)));
        held
    }

    pub(super) fn note(&mut self, seal: &BatchSeal) {
        if seal.commit > self.commit || self.signed.is_none() {
            self.commit = Lsn(law::commit_after(self.commit.0, seal.commit.0));
            self.signed = Some(*seal);
        }
    }

    pub(super) fn chains_after(&self, records: &[Record]) -> Vec<Digest32> {
        let mut chain = self
            .chain_at(self.accepted)
            .expect("chain at accepted is always held");
        records
            .iter()
            .map(|record| {
                chain = chain_step(&chain, record);
                chain
            })
            .collect()
    }

    pub(super) fn trim(&mut self, through: Lsn) {
        let law::TrimOutcome::Advance(new_base) =
            law::trim_base(self.base.0, self.accepted.0, through.0)
        else {
            return;
        };
        let new_base = Lsn(new_base);
        while self.base < new_base {
            self.records.pop_front().expect("a record per position");
            self.base_chain = self.chains.pop_front().expect("a chain per record");
            self.base = Lsn(self.base.0 + 1);
        }
        let base = self.base;
        self.seals.retain(|last, _| *last >= base);
    }

    pub(super) fn held(&self, at: Lsn) -> Option<&Record> {
        if at < self.base || at > self.accepted {
            return None;
        }
        self.records.get((at.0 - self.base.0) as usize)
    }

    pub(super) fn extension(&self, at: Lsn, records: &[Record]) -> Result<usize, SegRefusal> {
        let Some(held) = law::held_prefix(self.accepted.0, at.0, records.len() as u64) else {
            return Err(SegRefusal::Gap {
                accepted: self.accepted,
            });
        };
        if at < self.genesis.base {
            return Err(SegRefusal::Malformed);
        }
        // Law K4 trusts each record's `masking` only as its sealed bytes'
        // leading byte, which the leaf digest (and so every seal) binds.
        if !records.iter().all(Record::masking_matches_sealed) {
            return Err(SegRefusal::Malformed);
        }
        let held = usize::try_from(held).expect("at most records.len()");
        for (i, record) in records.iter().take(held).enumerate() {
            let position = Lsn(at.0 + i as u64);
            if let Some(mine) = self.held(position)
                && mine != record
            {
                return Err(SegRefusal::Conflict { at: position });
            }
        }
        Ok(held)
    }

    pub(super) fn extend(&mut self, records: Vec<Record>, seals: &[BatchSeal]) {
        let chains = self.chains_after(&records);
        for (record, chain) in records.into_iter().zip(chains) {
            self.last_masking = Lsn(law::masking_step(
                self.last_masking.0,
                self.accepted.0,
                record.masking,
            ));
            self.accepted = Lsn(self.accepted.0 + 1);
            self.records.push_back(record);
            self.chains.push_back(chain);
        }
        for seal in seals {
            if seal.last >= self.base && seal.last <= self.accepted {
                self.seals.insert(seal.last, *seal);
            }
            self.note(seal);
        }
        self.tip = self.seals.get(&self.accepted).copied().or(self.tip);
    }
}
