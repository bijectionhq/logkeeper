use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use logkeeper_contract::{BatchSeal, Digest32, Lsn, Record, SegmentGenesis, SegmentId, chain_step};
use logkeeper_law as law;
use logkeeper_proto::{Fencing, SegRefusal, SegState, seal_verifies};

#[derive(Clone)]
pub(crate) struct Live {
    pub(crate) id: SegmentId,
    pub(crate) genesis: Arc<SegmentGenesis>,
    /// Ciphertext records `[base, accepted]`.
    pub(crate) records: VecDeque<Record>,
    /// Opaque commitments of trimmed records, starting at genesis.base.
    pub(crate) trimmed_commits: Vec<Digest32>,
    /// The chain digest at each held position, beside `records`.
    pub(crate) chains: VecDeque<Digest32>,
    /// The chain digest at `base - 1`.
    pub(crate) base_chain: Digest32,
    /// Writer seals through `accepted`, including trimmed batches.
    pub(crate) seals: BTreeMap<Lsn, BatchSeal>,
    pub(crate) tip: Option<BatchSeal>,
    pub(crate) signed: Option<BatchSeal>,
    /// Lowest retained position (initialized to `genesis.base`; advances on `Trim`).
    pub(crate) base: Lsn,
    pub(crate) accepted: Lsn,
    pub(crate) commit: Lsn,
    pub(crate) fenced: bool,
    pub(crate) last_masking: Lsn,
    pub(crate) last_heard: u64,
    pub(crate) created: u64,
}

impl Live {
    pub(crate) fn state(&self) -> SegState {
        SegState {
            fencing: if self.fenced { Fencing::Fenced(None) } else { Fencing::Open },
            accepted: self.accepted,
            commit: self.commit,
            last_masking: self.last_masking,
            base: self.base,
            tip: self.tip,
            signed: self.signed,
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

    pub(crate) fn verifies(&self, seal: &BatchSeal) -> bool {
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

    /// HEADS-v1 H2, H7: `digest` from the supplied seal disagrees with the
    /// keeper's records at `at`. Attach evidence only if a held seal signs a
    /// different digest at that position and the two seals equivocate.
    pub(super) fn evidence(&self, seal: &BatchSeal, at: Lsn, digest: Digest32) -> SegRefusal {
        let held = self
            .seals
            .range(at..)
            .map(|(_, held)| held)
            .find(|held| {
                let disagrees = (held.last == at && held.chain != digest)
                    || (held.previous_last == at && held.previous != digest);
                disagrees && held.equivocates(seal)
            })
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

    pub(super) fn note(&mut self, seal: &BatchSeal) -> bool {
        let before = self.commit;
        if seal.commit > self.commit || self.signed.is_none() {
            self.commit = Lsn(law::commit_after(self.commit.0, seal.commit.0));
            self.signed = Some(*seal);
        }
        self.commit > before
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
            let record = self.records.pop_front().expect("a record per position");
            self.trimmed_commits.push(record.plain_commit);
            self.base_chain = self.chains.pop_front().expect("a chain per record");
            self.base = Lsn(self.base.0 + 1);
        }
    }

    pub(super) fn held(&self, at: Lsn) -> Option<&Record> {
        if at < self.base || at > self.accepted {
            return None;
        }
        self.records.get((at.0 - self.base.0) as usize)
    }

    pub(super) fn plain_commit(&self, at: Lsn) -> Option<Digest32> {
        if at < self.base {
            let index = usize::try_from(at.0.checked_sub(self.genesis.base.0)?).ok()?;
            self.trimmed_commits.get(index).copied()
        } else {
            self.held(at).map(|record| record.plain_commit)
        }
    }

    /// The complete ordered batch, combining held commits with an incoming range.
    pub(crate) fn batch_commits(&self, seal: &BatchSeal, at: Lsn, records: &[Record]) -> Option<Vec<Digest32>> {
        let count = seal.last.0.checked_sub(seal.previous_last.0)?;
        if count > logkeeper_contract::MAX_APPEND_RECORDS as u64 {
            return None;
        }
        (0..count).map(|i| {
            let pos = Lsn(seal.previous_last.0 + 1 + i);
            pos.0.checked_sub(at.0)
                .and_then(|offset| usize::try_from(offset).ok())
                .and_then(|offset| records.get(offset))
                .map(|record| record.plain_commit)
                .or_else(|| self.plain_commit(pos))
        }).collect()
    }

    pub(crate) fn check_plain(&self, seal: &BatchSeal, at: Lsn, records: &[Record]) -> Result<(), SegRefusal> {
        if self.batch_commits(seal, at, records)
            .is_some_and(|commits| seal.matches_plain_commits(commits.into_iter()))
        {
            Ok(())
        } else {
            Err(SegRefusal::PlainRootMismatch { seal: *seal })
        }
    }

    pub(crate) fn check_state_plain(&self) -> Result<(), SegRefusal> {
        for seal in [self.tip, self.signed.filter(|seal| Some(*seal) != self.tip)].into_iter().flatten() {
            if seal.last <= self.accepted {
                self.check_plain(&seal, Lsn(0), &[])?;
            }
        }
        Ok(())
    }

    /// Every new record must be covered by an admitted seal whose commitments
    /// match. A seal may start in an already held (possibly trimmed) prefix.
    pub(super) fn check_plain_extension(&self, from: Lsn, records: &[Record], seals: &[BatchSeal]) -> Result<(), SegRefusal> {
        let through = Lsn(from.0.checked_add(records.len() as u64).ok_or(SegRefusal::Malformed)? - 1);
        let mut covered = Lsn(from.0 - 1);
        let mut previous: Option<&BatchSeal> = None;
        for seal in seals {
            self.check_plain(seal, from, records)?;
            if let Some(held) = previous
                && held.equivocates(seal)
            {
                return Err(SegRefusal::Equivocated { held: Some(*held) });
            }
            if seal.previous_last > covered || seal.last > through {
                return Err(SegRefusal::Forged);
            }
            covered = covered.max(seal.last);
            previous = Some(seal);
        }
        if covered == through { Ok(()) } else { Err(SegRefusal::Forged) }
    }

    pub(super) fn extension(&self, at: Lsn, records: &[Record]) -> Result<usize, SegRefusal> {
        if at.0.checked_add(records.len() as u64).is_none() {
            return Err(SegRefusal::Malformed);
        }
        let Some(held) = law::held_prefix(self.accepted.0, at.0, records.len() as u64) else {
            return Err(SegRefusal::Gap {
                accepted: self.accepted,
            });
        };
        if at < self.genesis.base {
            return Err(SegRefusal::Malformed);
        }
        // For law K4 the seal commits to the bit and the sealed bytes. Require
        // the bit to agree with its canonical wire representation as well.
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
