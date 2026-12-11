use logkeeper_contract::{BatchSeal, D_SEG, SegmentId};
use logkeeper_proto::{SegRefusal, SegRequest};

use super::{Caller, Decision, Segments, Slot, in_scope, refused};

const GENESIS_TTL_MS: u64 = D_SEG.as_secs() * 1_000;

impl Segments {
    pub(crate) fn durable_step(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        wall_us: i64,
        request: SegRequest,
    ) -> Decision {
        if let SegRequest::Genesis { genesis } = &request
            && genesis.format == logkeeper_contract::LOG_FORMAT
            && in_scope(logkeeper_law::VerbClass::Own, caller, genesis)
            && !self.slots.contains_key(&genesis.id())
        {
            let issued_ms = (genesis.nonce >> 64) as u64;
            let wall_ms = wall_ms(wall_us);
            if issued_ms <= self.genesis_floor || expired(issued_ms, wall_ms) {
                return refused(SegRefusal::Expired);
            }
            if issued_ms > wall_ms.saturating_add(super::MAX_WITNESS_STEP.as_secs() * 1_000) {
                return refused(SegRefusal::Malformed);
            }
        }
        self.decide(caller, now_ms, wall_us, request)
    }

    pub(super) fn untrack_populated(&mut self, id: SegmentId) {
        if let Some(Slot::Live(live)) = self.slots.get(&id)
            && live.accepted > live.genesis.predecessor_end()
        {
            self.young.remove(&(live.created, id));
        }
    }

    pub(crate) fn tombstones_due(&self, wall_us: i64, limit: usize) -> Vec<(u64, SegmentId)> {
        let wall_ms = wall_ms(wall_us);
        self.dropped.iter().copied().take(limit).take_while(|(issued, _)| {
            *issued <= self.genesis_floor || expired(*issued, wall_ms)
        }).collect()
    }

    pub(crate) fn genesis_floor(&self) -> u64 {
        self.genesis_floor
    }

    pub(crate) fn restore_genesis_floor(&mut self, floor: u64) {
        self.genesis_floor = self.genesis_floor.max(floor);
    }

    pub(crate) fn forget(&mut self, id: SegmentId, issued_ms: u64) {
        self.restore_genesis_floor(issued_ms);
        if let Some(Slot::Tombstone { .. }) = self.slots.get(&id) {
            self.remove_slot(id);
        }
    }

    pub(crate) fn signed(&self, id: SegmentId) -> Option<BatchSeal> {
        match self.slots.get(&id) {
            Some(Slot::Live(live)) => live.signed,
            _ => None,
        }
    }

    pub(crate) fn restore_note(&mut self, id: SegmentId, seal: &BatchSeal) -> Result<(), SegRefusal> {
        if let Some(Slot::Live(live)) = self.slots.get_mut(&id) {
            if !live.verifies(seal) || !seal.span_valid(live.genesis.base) {
                return Err(SegRefusal::Forged);
            }
            if let Some(held) = live.reseal_conflict(seal) {
                return Err(SegRefusal::Equivocated { held: Some(held) });
            }
            if seal.last <= live.accepted {
                live.check_plain(seal, logkeeper_contract::Lsn(0), &[])?;
            }
            live.note(seal);
        }
        Ok(())
    }

    pub(crate) fn slot(&self, id: SegmentId) -> Option<&Slot> {
        self.slots.get(&id)
    }

    pub(crate) fn restore_slot(&mut self, id: SegmentId, slot: Slot) {
        self.remove_slot(id);
        match &slot {
            Slot::Live(live) => {
                self.live_count += 1;
                if live.accepted == live.genesis.predecessor_end() {
                    self.young.insert((live.created, id));
                }
            }
            Slot::Tombstone { issued_ms, .. } => {
                self.dropped.insert((*issued_ms, id));
            }
        }
        self.slots.insert(id, slot);
    }

    fn remove_slot(&mut self, id: SegmentId) {
        match self.slots.remove(&id) {
            Some(Slot::Live(live)) => {
                self.live_count -= 1;
                self.young.remove(&(live.created, id));
            }
            Some(Slot::Tombstone { issued_ms, .. }) => {
                self.dropped.remove(&(issued_ms, id));
            }
            None => {}
        }
    }
}

fn expired(issued_ms: u64, wall_ms: u64) -> bool {
    wall_ms.saturating_sub(issued_ms) >= GENESIS_TTL_MS
}

fn wall_ms(wall_us: i64) -> u64 {
    u64::try_from(wall_us / 1_000).unwrap_or_default()
}
