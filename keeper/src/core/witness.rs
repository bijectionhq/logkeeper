use logkeeper_contract::{CellId, SignedWitness};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply};

use super::{Caller, MAX_WITNESS_STEP, Segments};

impl Segments {
    /// The cell this keeper's certificate names (`Witness` answers only it).
    pub fn with_cell(mut self, cell: CellId) -> Self {
        self.cell = Some(cell);
        self
    }

    /// The last witness time this keeper signed, µs: the shell persists it
    /// before a `Witnessed` reply leaves and restores it with
    /// [`Segments::with_witness_last`].
    pub fn witness_last(&self) -> Option<i64> {
        self.witness_last
    }

    /// Restores the persisted last signed witness time, so a restart never
    /// signs an earlier one.
    pub fn with_witness_last(mut self, last: Option<i64>) -> Self {
        self.witness_last = last;
        self
    }

    /// `Witness`: no segment state, no event. Refuses a caller or a named
    /// cell other than this keeper's own. Signs `max(wall_us, last)`
    /// ([`law::witness_time`]); refuses [`SegRefusal::Unavailable`] if `wall_us` is more
    /// than [`MAX_WITNESS_STEP`] plus the monotonic time since the last
    /// signature past `last`. The first signature of an incarnation is
    /// bounded below by `last` only (its downtime is unknown).
    pub(super) fn witness(
        &mut self,
        caller: &Caller,
        cell: &CellId,
        nonce: &[u8; 32],
        now_ms: u64,
        wall_us: i64,
    ) -> SegReply {
        if caller.scope.cell != *cell || self.cell.as_ref() != Some(cell) {
            return SegReply::Refused(SegRefusal::NotInScope);
        }
        let Some(identity) = self.identity.as_deref() else {
            return SegReply::Refused(SegRefusal::NotFound);
        };
        let at_us = match self.witness_last {
            None => wall_us,
            Some(last) => {
                let max_step = match self.witness_at_ms {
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
        match SignedWitness::sign(identity, cell, &self.zone, at_us, nonce) {
            Ok(signed) => {
                self.witness_last = Some(at_us);
                self.witness_at_ms = Some(now_ms);
                SegReply::Witnessed(signed)
            }
            Err(_) => SegReply::Refused(SegRefusal::NotFound),
        }
    }
}
