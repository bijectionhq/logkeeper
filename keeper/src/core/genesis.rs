use logkeeper_contract::{
    LOG_FORMAT, SegmentGenesis,
};
use logkeeper_law as law;
use logkeeper_proto::{Event, SegRefusal, SegReply};

use super::{Caller, Segments, Slot, in_scope, predecessor_holds};

impl Segments {
    pub(super) fn genesis(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        genesis: SegmentGenesis,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        // R88: own scope includes the creator's certificate domain, so a
        // genesis's domain is CA-attested by its creator.
        if !in_scope(law::VerbClass::Own, caller, &genesis) {
            return refused(SegRefusal::NotInScope);
        }
        if genesis.format != LOG_FORMAT {
            return refused(SegRefusal::FormatUnsupported);
        }
        if !genesis.well_formed() {
            return refused(SegRefusal::Malformed);
        }
        if !predecessor_holds(&genesis, self.identity.verifier()) {
            return refused(SegRefusal::Forged);
        }
        if !genesis
            .members
            .iter()
            .any(|m| m.keeper == self.identity.keeper() && &m.zone == self.identity.zone())
        {
            return refused(SegRefusal::NotMember);
        }
        let id = genesis.id();
        match self.slots.get(&id) {
            Some(Slot::Live(live)) if !live.fenced => return (SegReply::Created, Vec::new()),
            Some(_) => return refused(SegRefusal::Fenced),
            None => {}
        }
        // S7: a draining keeper takes no new segment. Definite: no event,
        // nothing recorded; a segment it already holds was answered above.
        if law::draining_refuses(self.draining, false) {
            return refused(SegRefusal::Draining);
        }
        if self.live() >= self.capacity {
            return refused(SegRefusal::Full);
        }
        let event = Event::Created { genesis };
        self.replay(event.clone(), now_ms).expect("valid replay event");
        (SegReply::Created, vec![event])
    }
}
