use logkeeper_contract::{Lsn, SegmentId};
use logkeeper_law as law;
use logkeeper_proto::{Event, SegRefusal, SegReply};

use super::{MIN_EXPIRY_QUIETS, Segments, Slot, live::Live, refused};

impl Segments {
    pub fn with_expiry(mut self, expiry_ms: u64) -> Result<Self, String> {
        if expiry_ms < self.quiet_ms.saturating_mul(MIN_EXPIRY_QUIETS) || expiry_ms == 0 {
            return Err(format!(
                "segment expiry {expiry_ms} ms must be at least {MIN_EXPIRY_QUIETS} × q ({} ms)",
                self.quiet_ms
            ));
        }
        self.expiry_ms = expiry_ms;
        Ok(self)
    }

    pub fn expire(&mut self, now_ms: u64) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some((created, id)) = self.young.front().copied() {
            if now_ms.saturating_sub(created) < self.expiry_ms {
                break;
            }
            self.young.pop_front();
            if let Some(Slot::Live(live)) = self.slots.get(&id)
                && law::expires(
                    now_ms,
                    created,
                    self.expiry_ms,
                    live.created == created,
                    live.accepted.0,
                    live.genesis.predecessor_end().0,
                )
            {
                let accepted = live.accepted;
                let chain = live
                    .chain_at(accepted)
                    .expect("chain at accepted is held");
                let (commit, last_masking) = (live.commit, live.last_masking);
                self.slots.insert(
                    id,
                    Slot::Tombstone {
                        accepted,
                        chain,
                        commit,
                        last_masking,
                    },
                );
                events.push(Event::Dropped { segment: id });
            }
        }
        events
    }

    pub(super) fn trim(live: &mut Live, writer: bool, through: Lsn) -> (SegReply, Vec<Event>) {
        if !writer {
            return refused(SegRefusal::NotWriter);
        }
        let new_base = match law::trim_base(live.base.0, live.accepted.0, through.0) {
            law::TrimOutcome::Advance(to) => to,
            law::TrimOutcome::Unchanged => {
                return (SegReply::State(live.state()), Vec::new());
            }
            law::TrimOutcome::Overflow => {
                return refused(SegRefusal::Malformed);
            }
        };
        let covered = Lsn(new_base - 1);
        live.trim(covered);
        (
            SegReply::State(live.state()),
            vec![Event::Trimmed {
                segment: live.id,
                through: covered,
            }],
        )
    }

    pub(super) fn drop_segment(
        &mut self,
        id: SegmentId,
        writer: bool,
        scoped: bool,
    ) -> (SegReply, Vec<Event>) {
        if !writer && !scoped {
            return refused(SegRefusal::NotInScope);
        }
        let Some(Slot::Live(live)) = self.slots.get(&id) else {
            unreachable!("live slot selected by decide");
        };
        if !live.fenced {
            return refused(SegRefusal::NotFenced);
        }
        let state = live.state();
        let chain = live.chain_at(state.accepted).expect("chain held");
        self.slots.insert(
            id,
            Slot::Tombstone {
                accepted: state.accepted,
                chain,
                commit: state.commit,
                last_masking: state.last_masking,
            },
        );
        (
            SegReply::Fenced(state),
            vec![Event::Dropped { segment: id }],
        )
    }
}
