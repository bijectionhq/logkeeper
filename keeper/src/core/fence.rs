use logkeeper_contract::{BatchSeal, Digest32, IdentitySigner, Lsn, Record, SegmentId, SignedFenced};
use logkeeper_law as law;
use logkeeper_proto::{Event, Fencing, SegRefusal, SegReply, SegState};

use super::{Segments, live::Live, refused};

impl Segments {
    pub(super) fn fenced(
        identity: Option<&dyn IdentitySigner>,
        id: SegmentId,
        mut state: SegState,
        chain: Digest32,
        wall_us: i64,
    ) -> SegReply {
        let at_ms = u64::try_from(wall_us / 1000).unwrap_or(0);
        let signed = identity.and_then(|signer| SignedFenced::sign(signer, id, state.accepted, chain, at_ms).ok());
        state.fencing = Fencing::Fenced(signed);
        SegReply::State(state)
    }

    pub(super) fn fence(
        live: &mut Live,
        writer: bool,
        scoped: bool,
        now_ms: u64,
        wall_us: i64,
        quiet_ms: u64,
        identity: Option<&dyn IdentitySigner>,
    ) -> (SegReply, Vec<Event>) {
        if !writer && !scoped {
            return refused(SegRefusal::NotInScope);
        }
        let silent = now_ms.saturating_sub(live.last_heard);
        let wait = law::fence_wait(writer, live.fenced, silent, quiet_ms);
        if wait > 0 {
            return refused(SegRefusal::NotSilent { remaining_ms: wait });
        }
        if let Err(refusal) = live.check_state_plain() {
            return refused(refusal);
        }
        let was = live.fenced;
        live.fenced = law::fenced_after(was, true);
        let events = if was {
            Vec::new()
        } else {
            vec![Event::Fenced { segment: live.id }]
        };
        let state = live.state();
        let chain = live.chain_at(state.accepted).expect("chain held");
        (
            Self::fenced(identity, live.id, state, chain, wall_us),
            events,
        )
    }

    pub(super) fn repair(
        live: &mut Live,
        writer: bool,
        scoped: bool,
        wall_us: i64,
        at: Lsn,
        records: Vec<Record>,
        seals: Vec<BatchSeal>,
    ) -> (SegReply, Vec<Event>) {
        if !writer && !scoped {
            return refused(SegRefusal::NotInScope);
        }
        if !law::may_store(true, live.fenced) {
            return refused(SegRefusal::NotFenced);
        }
        let skip = match live.extension(at, &records) {
            Ok(skip) => skip,
            Err(refusal) => return refused(refusal),
        };
        if skip == records.len() {
            return (SegReply::State(live.state()), Vec::new());
        }
        let mut new: Vec<Record> = records.into_iter().skip(skip).collect();
        let chains = live.chains_after(&new);
        let from = Lsn(at.0 + skip as u64);
        let len = new.len() as u64;
        let covered: Vec<BatchSeal> = seals
            .into_iter()
            .filter(|seal| {
                let chain_matches = seal.last >= from
                    && chains.get((seal.last.0 - from.0) as usize) == Some(&seal.chain);
                let seal_valid = chain_matches && live.verifies(seal);
                law::seal_covers(from.0, len, seal.last.0, chain_matches, seal_valid)
            })
            .collect();
        // HEADS-v1 H2: each covering seal's `previous` is the chain at its
        // `previous_last`, held here or reached by the repair's records; one
        // whose `previous_last` is not held does not cover (not definite).
        let mut admitted = Vec::with_capacity(covered.len());
        for seal in covered {
            match live.admit_previous(&seal, &chains) {
                law::PreviousAdmission::Admit => {
                    if let Some(held) = live.reseal_conflict(&seal) {
                        return refused(SegRefusal::Equivocated { held: Some(held) });
                    }
                    admitted.push(seal);
                }
                law::PreviousAdmission::Equivocation => {
                    return refused(live.evidence(&seal, seal.previous_last, seal.previous));
                }
                law::PreviousAdmission::NotYet => {}
            }
        }
        let mut covered = admitted;
        covered.sort_by_key(|seal| seal.last);
        let top = covered.iter().map(|seal| seal.last.0).max();
        let Some(kept) = law::repair_keeps(live.fenced, live.accepted.0, from.0, len, top)
        else {
            return refused(SegRefusal::Forged);
        };
        new.truncate(kept as usize);
        if let Err(refusal) = live.check_plain_extension(from, &new, &covered) {
            return refused(refusal);
        }
        live.extend(new.clone(), &covered);
        (
            SegReply::State(live.state()),
            vec![Event::Accepted {
                segment: live.id,
                at: from,
                records: new,
                seals: covered,
                witnessed_us: wall_us,
            }],
        )
    }
}
