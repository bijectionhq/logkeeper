//! Drive the proposer machines with a custody-only ballot.

use journal_history::{
    KeeperId, Lsn,
    kernel::{Ballot, Member, Tenure, Zone},
};

use super::{
    authority::Basis,
    client::{Driver, Election, OpenCustody},
    decide::{Due, SealResult},
};

pub(super) struct Move {
    pub(super) slot: usize,
    pub(super) member: Member,
    pub(super) zone: Zone,
    pub(super) roster_at: Lsn,
}

pub(super) struct Custodian(pub(super) Driver);

pub(super) struct Attempt {
    ballot: Ballot,
    election: Election,
    holder: Option<OpenCustody>,
}

impl Attempt {
    #[cfg(all(test, feature = "testing"))]
    pub(super) fn ballot(&self) -> Ballot {
        self.ballot
    }

    pub(super) fn epoch(&self) -> u64 {
        self.ballot.epoch
    }
}

impl Custodian {
    pub(super) fn start(&self, known: &Basis, epoch: u64) -> Attempt {
        let ballot = self.ballot(epoch);
        Attempt {
            ballot,
            election: self.0.election(known, ballot),
            holder: None,
        }
    }

    fn ballot(&self, epoch: u64) -> Ballot {
        Ballot {
            epoch,
            identity: self.0.identity(),
            proposal: uuid::Uuid::new_v4().as_u128(),
            tenure: Tenure::Custody,
        }
    }

    pub(super) async fn seal(&self, attempt: &mut Attempt) -> SealResult {
        match self.0.seal(&mut attempt.election, attempt.ballot).await {
            Ok(holder) => {
                attempt.holder = Some(holder);
                SealResult::Sealed
            }
            Err(refusal) => refusal,
        }
    }

    pub(super) async fn reconfigure(
        &self,
        known: &Basis,
        attempt: &mut Attempt,
        cause: Due,
        (member, zone): (Member, &Zone),
    ) -> Option<usize> {
        let holder = attempt.holder.as_mut()?;
        let chain = known.chain();
        if holder.ensemble() != chain.ensemble() {
            return None;
        }
        let target = Move {
            slot: cause.slot(),
            member,
            zone: zone.clone(),
            roster_at: chain.roster_end(),
        };
        if !self.0.start_move(holder, target).await {
            return None;
        }

        let discarded = match cause {
            Due::Lost(slot) => {
                let removed = chain.ensemble()[slot].0.keeper;
                usize::from(self.discard(holder, removed).await)
            }
            Due::Rotate(_) => 0,
        };
        Some(discarded)
    }

    async fn discard(&self, holder: &mut OpenCustody, keeper: KeeperId) -> bool {
        if holder
            .ensemble()
            .iter()
            .any(|(member, _)| member.keeper == keeper)
        {
            return false;
        }
        self.0.discard(holder, keeper).await
    }

    pub(super) async fn discard_orphan(&self, known: &Basis, keeper: KeeperId) -> bool {
        let ballot = self.ballot(known.chain().epoch_lower_bound().0);
        self.0.discard_orphan(known, keeper, ballot).await
    }
}
