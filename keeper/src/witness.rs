use logkeeper_contract::{Caller, CellId, MAX_WITNESS_STEP, SignedWitness};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply};

use crate::identity::KeeperIdentity;

/// Keeper-witnessed time is independent of the segment WAL and advance index.
pub struct WitnessSigner {
    identity: KeeperIdentity,
    last: Option<i64>,
    last_at_ms: Option<u64>,
}

impl WitnessSigner {
    pub fn new(identity: KeeperIdentity, last: Option<i64>) -> Self {
        Self { identity, last, last_at_ms: None }
    }

    pub fn last(&self) -> Option<i64> {
        self.last
    }

    /// `Witness`: no segment state, no event. Refuses a caller or a named
    /// cell other than this keeper's own. Signs `max(wall_us, last)`
    /// ([`law::witness_time`]); refuses [`SegRefusal::Unavailable`] if `wall_us` is more
    /// than [`MAX_WITNESS_STEP`] plus the monotonic time since the last
    /// signature past `last`. The first signature of an incarnation is
    /// bounded below by `last` only (its downtime is unknown).
    pub fn witness(
        &mut self,
        caller: &Caller,
        cell: &CellId,
        nonce: &[u8; 32],
        now_ms: u64,
        wall_us: i64,
    ) -> SegReply {
        if caller.scope.cell != *cell || self.identity.cell() != Some(cell) {
            return SegReply::Refused(SegRefusal::NotInScope);
        }
        let Some(identity) = self.identity.signer() else {
            return SegReply::Refused(SegRefusal::NotFound);
        };
        let at_us = match self.last {
            None => wall_us,
            Some(last) => {
                let max_step = match self.last_at_ms {
                    Some(at_ms) => {
                        let elapsed_us = i64::try_from(now_ms.saturating_sub(at_ms))
                            .unwrap_or(i64::MAX)
                            .saturating_mul(1000);
                        i64::try_from(MAX_WITNESS_STEP.as_micros())
                            .unwrap_or(i64::MAX)
                            .saturating_add(elapsed_us)
                    }
                    None => i64::MAX,
                };
                match law::witness_time(last, wall_us, max_step) {
                    Ok(at_us) => at_us,
                    Err(law::ClockJump) => return SegReply::Refused(SegRefusal::Unavailable),
                }
            }
        };
        match SignedWitness::sign(identity, cell, self.identity.zone(), at_us, nonce) {
            Ok(signed) => {
                self.last = Some(at_us);
                self.last_at_ms = Some(now_ms);
                SegReply::Witnessed(signed)
            }
            Err(_) => SegReply::Refused(SegRefusal::NotFound),
        }
    }
}
