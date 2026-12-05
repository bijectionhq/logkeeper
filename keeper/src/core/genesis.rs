use std::sync::Arc;

use logkeeper_contract::{
    IdentitySignature, IdentityVerifier, KeeperId, LOG_FORMAT, SegmentGenesis, SignKind,
};
use logkeeper_law as law;
use logkeeper_proto::{Event, SegRefusal, SegReply};

use super::{Caller, Segments, Slot, in_scope, predecessor_holds};

/// Trusts no identity: a keeper without a verifier takes no signed predecessor.
struct NoIdentities;

impl IdentityVerifier for NoIdentities {
    fn verify_identity(
        &self,
        _keeper: KeeperId,
        _at_ms: u64,
        _kind: SignKind,
        _message: &[u8],
        _signature: &IdentitySignature,
    ) -> bool {
        false
    }
}

impl Segments {
    pub fn with_verifier(mut self, verifier: Arc<dyn IdentityVerifier>) -> Self {
        self.verifier = Some(verifier);
        self
    }

    pub(super) fn genesis(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        genesis: SegmentGenesis,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        if !in_scope(caller, &genesis) {
            return refused(SegRefusal::NotInScope);
        }
        if genesis.format != LOG_FORMAT {
            return refused(SegRefusal::FormatUnsupported);
        }
        if !genesis.well_formed() {
            return refused(SegRefusal::Malformed);
        }
        let verifier: &dyn IdentityVerifier = match &self.verifier {
            Some(verifier) => verifier.as_ref(),
            None => &NoIdentities,
        };
        if !predecessor_holds(&genesis, verifier) {
            return refused(SegRefusal::Forged);
        }
        if !genesis
            .members
            .iter()
            .any(|m| m.keeper == self.keeper && m.zone == self.zone)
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
