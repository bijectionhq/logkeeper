use logkeeper_contract::{BatchSeal, Lsn, Record};
use logkeeper_law as law;
use logkeeper_proto::{Event, SegRefusal, SegReply};

use super::{Segments, live::Live, refused};

impl Segments {
    pub(super) fn append(
        live: &mut Live,
        writer: bool,
        now_ms: u64,
        wall_us: i64,
        at: Lsn,
        records: Vec<Record>,
        seal: BatchSeal,
    ) -> (SegReply, Vec<Event>) {
        if !writer {
            return refused(SegRefusal::NotWriter);
        }
        if !law::may_store(false, live.fenced) {
            return refused(SegRefusal::Fenced);
        }
        live.last_heard = now_ms;
        if records.is_empty()
            || at.0.checked_add(records.len() as u64).map(|next| next - 1) != Some(seal.last.0)
            || records.len() > logkeeper_contract::MAX_APPEND_RECORDS
        {
            return refused(SegRefusal::Malformed);
        }
        // HEADS-v1 H1: the seal's own span is this request's batch.
        if seal.previous_last.0.checked_add(1) != Some(at.0) {
            return refused(SegRefusal::Malformed);
        }
        let extension = live.extension(at, &records);
        let verifies = live.verifies(&seal);
        if verifies
            && !matches!(
                extension,
                Err(SegRefusal::Malformed | SegRefusal::Gap { .. })
            )
        {
            if let Some(held) = live.reseal_conflict(&seal) {
                return refused(SegRefusal::Equivocated { held: Some(held) });
            }
            if !seal.matches_plain_commits(records.iter().map(|record| record.plain_commit)) {
                return refused(SegRefusal::Equivocated { held: None });
            }
        }
        let skip = match extension {
            Ok(skip) => skip,
            Err(refusal) => return refused(refusal),
        };
        if skip == records.len() {
            let mut accepted = (
                SegReply::Accepted {
                    accepted: live.accepted,
                    witnessed_us: wall_us,
                },
                Vec::new(),
            );
            if !verifies {
                return accepted;
            }
            // HEADS-v1 H2: note a duplicate only if both chains match.
            match live.admit_previous(&seal, &[]) {
                law::PreviousAdmission::Equivocation => {
                    return refused(live.evidence(&seal, seal.previous_last, seal.previous));
                }
                law::PreviousAdmission::Admit if live.chain_at(seal.last) == Some(seal.chain) => {
                    accepted.1 = note_commit(live, seal);
                }
                _ => {}
            }
            return accepted;
        }
        let new: Vec<Record> = records.into_iter().skip(skip).collect();
        let chains = live.chains_after(&new);
        let from = Lsn(at.0 + skip as u64);
        let chain_extends = chains.last() == Some(&seal.chain);
        let seal_valid = chain_extends && verifies;
        if !law::admits_append(
            writer,
            live.fenced,
            live.accepted.0,
            from.0,
            chain_extends,
            seal_valid,
        ) {
            return refused(SegRefusal::Forged);
        }
        // HEADS-v1 H2: `previous` is the chain at `at - 1`, which a
        // contiguous append holds (`law::previous_held`); a batch reaching
        // past `accepted` from below the trim base cannot be checked and is
        // answered the retryable `Gap`, never a definite refusal.
        match live.admit_previous(&seal, &chains) {
            law::PreviousAdmission::Admit => {}
            law::PreviousAdmission::Equivocation => {
                return refused(live.evidence(&seal, seal.previous_last, seal.previous));
            }
            law::PreviousAdmission::NotYet => {
                return refused(SegRefusal::Gap {
                    accepted: live.accepted,
                });
            }
        }
        live.extend(new.clone(), &[seal]);
        (
            SegReply::Accepted {
                accepted: live.accepted,
                witnessed_us: wall_us,
            },
            vec![Event::Accepted {
                segment: live.id,
                at: from,
                records: new,
                seals: vec![seal],
                witnessed_us: wall_us,
            }],
        )
    }

    pub(super) fn beacon(
        live: &mut Live,
        writer: bool,
        now_ms: u64,
        seal: BatchSeal,
    ) -> (SegReply, Vec<Event>) {
        if !writer {
            return refused(SegRefusal::NotWriter);
        }
        if live.fenced {
            return refused(SegRefusal::Fenced);
        }
        live.last_heard = now_ms;
        if !live.verifies(&seal) {
            return refused(SegRefusal::Forged);
        }
        if !seal.span_valid(live.genesis.base) {
            return refused(SegRefusal::Malformed);
        }
        // SPEC §2.2: checked against a held seal at the same `last`
        // (a re-signature keeps its `previous_last`, `previous` and `chain`,
        // `law::reseal_admission`; the held seal is the evidence), against
        // the chain at `previous_last` when held, and against the chain at
        // `last` when held. A lagging keeper (`previous_last` above
        // `accepted`) cannot check: it notes the commit index and answers its
        // state, the not-yet answer.
        if let Some(held) = live.reseal_conflict(&seal) {
            return refused(SegRefusal::Equivocated { held: Some(held) });
        }
        if let law::PreviousAdmission::Equivocation = live.admit_previous(&seal, &[]) {
            return refused(live.evidence(&seal, seal.previous_last, seal.previous));
        }
        if seal.last <= live.accepted
            && live
                .chain_at(seal.last)
                .is_some_and(|chain| chain != seal.chain)
        {
            return refused(live.evidence(&seal, seal.last, seal.chain));
        }
        if seal.last <= live.accepted && live.check_plain(&seal, Lsn(0), &[]).is_err() {
            return refused(SegRefusal::Equivocated { held: None });
        }
        let events = note_commit(live, seal);
        (SegReply::State(live.state()), events)
    }
}

fn note_commit(live: &mut Live, seal: BatchSeal) -> Vec<Event> {
    if live.note(&seal) {
        vec![Event::SealNoted {
            segment: live.id,
            seal,
        }]
    } else {
        Vec::new()
    }
}
