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
        if records.is_empty() || seal.last.0 != at.0 + records.len() as u64 - 1 {
            return refused(SegRefusal::Malformed);
        }
        let skip = match live.extension(at, &records) {
            Ok(skip) => skip,
            Err(refusal) => return refused(refusal),
        };
        if skip == records.len() {
            if live.chain_at(seal.last) == Some(seal.chain) && live.verifies(&seal) {
                live.note(&seal);
            }
            return (
                SegReply::Accepted {
                    accepted: live.accepted,
                    witnessed_us: wall_us,
                },
                Vec::new(),
            );
        }
        let new: Vec<Record> = records.into_iter().skip(skip).collect();
        let chains = live.chains_after(&new);
        let from = Lsn(at.0 + skip as u64);
        let chain_extends = chains.last() == Some(&seal.chain);
        let seal_valid = chain_extends && live.verifies(&seal);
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
        live.note(&seal);
        (SegReply::State(live.state()), Vec::new())
    }
}
