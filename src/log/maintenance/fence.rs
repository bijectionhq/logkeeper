use logkeeper_contract::{
    BatchSeal, Digest32, FenceCertificate, KeeperId, Lsn, QUORUM, ReadResult, Record, Refusal,
    SegmentRef, chain_base,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, SegState, seal_verifies};

use super::super::{Log, reads::{checked_seals, plain_fault}};

/// Most records one repair or read page carries.
const PAGE: u32 = 1024;

/// What a fence recovered: `E`, `last_masking` at `E`, ciphertext chain digest
/// at `E`, writer seal at `E`, and quorum [`FenceCertificate`].
pub(in crate::log) struct Recovered {
    pub(in crate::log) end: Lsn,
    pub(in crate::log) masking: Lsn,
    pub(in crate::log) chain: Digest32,
    pub(in crate::log) seal: Option<BatchSeal>,
    pub(in crate::log) certificate: FenceCertificate,
}

impl Log {
    pub(in crate::log) async fn fence_recover(&self, segment: &SegmentRef) -> ReadResult<Recovered> {
        let members = &segment.genesis.members;
        let replies = futures::future::join_all(members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Fence {
                    segment: segment.id,
                },
            )
        }))
        .await;
        let mut fenced: Vec<(KeeperId, SegState)> = Vec::new();
        let mut silent = None;
        let mut out_of_scope = 0;
        let mut reached = 0;
        for (member, reply) in members.iter().zip(replies) {
            reached += usize::from(reply.is_ok());
            match reply {
                Ok(SegReply::Fenced(state)) => fenced.push((member.keeper, state)),
                Ok(SegReply::Refused(SegRefusal::NotSilent { remaining_ms })) => {
                    silent = Some(silent.unwrap_or(0).max(remaining_ms));
                }
                Ok(SegReply::Refused(SegRefusal::NotInScope)) => out_of_scope += 1,
                Ok(SegReply::Refused(SegRefusal::PlainRootMismatch { seal })) => return Err(plain_fault(segment, seal)),
                _ => {}
            }
        }
        if fenced.len() < QUORUM {
            // `Unreachable` here means no quorum fenced: `seal` reads it as
            // `Recovered::NoQuorum`, `fence` as an unknown outcome.
            return Err(if reached < QUORUM {
                Refusal::Unreachable
            } else if out_of_scope >= QUORUM {
                Refusal::NotInScope
            } else if let Some(remaining_ms) = silent {
                Refusal::NotSilent { remaining_ms }
            } else {
                Refusal::Unreachable
            });
        }
        let end = fenced
            .iter()
            .map(|(_, s)| s.accepted)
            .max()
            .unwrap_or(segment.genesis.predecessor_end());
        let masking = fenced
            .iter()
            .map(|(_, s)| s.last_masking)
            .max()
            .unwrap_or(segment.genesis.masking_base)
            .min(end);
        let (source, tip) = fenced
            .iter()
            .find(|(_, s)| s.accepted == end)
            .map(|(k, s)| (*k, s.tip))
            .expect("the max is held by some responder");
        let (chain, seal) = if end == segment.genesis.predecessor_end() {
            (chain_base(segment.id), None)
        } else {
            match tip {
                Some(seal)
                    if seal.last == end && seal_verifies(&segment.genesis, segment.id, &seal) =>
                {
                    (seal.chain, Some(seal))
                }
                _ => return Err(Refusal::Corrupted),
            }
        };
        let certificate = FenceCertificate {
            replies: fenced
                .iter()
                .filter_map(|(keeper, state)| state.signed_fenced(*keeper))
                .collect(),
        };
        certificate.admits(segment, end, &chain, false, self.verifier())?;
        let mut holding = fenced.iter().filter(|(_, s)| s.accepted == end).count();
        for (keeper, state) in fenced.iter().filter(|(_, s)| s.accepted < end) {
            if holding >= QUORUM {
                break;
            }
            if self
                .repair(segment, source, *keeper, state.accepted, end)
                .await?
            {
                holding += 1;
            }
        }
        if holding < QUORUM
            && let Some(third) = members
                .iter()
                .find(|m| !fenced.iter().any(|(k, _)| *k == m.keeper))
            && let Ok(SegReply::Fenced(state)) = self
                .call(
                    third.keeper,
                    SegRequest::Fence {
                        segment: segment.id,
                    },
                )
                .await
            && (state.accepted >= end
                || self
                    .repair(segment, source, third.keeper, state.accepted, end)
                    .await?)
        {
            holding += 1;
        }
        if holding < QUORUM {
            return Err(Refusal::Unreachable);
        }
        Ok(Recovered {
            end,
            masking,
            chain,
            seal,
            certificate,
        })
    }

    async fn repair(
        &self,
        segment: &SegmentRef,
        source: KeeperId,
        target: KeeperId,
        mut have: Lsn,
        end: Lsn,
    ) -> ReadResult<bool> {
        while have < end {
            let from = Lsn(have.0 + 1);
            let mut records: Vec<(Lsn, Record)> = Vec::new();
            let mut seals: Vec<BatchSeal> = Vec::new();
            let mut next = from;
            let mut base_chain = None;
            let mut prefix = Vec::new();
            while next <= end && seals.is_empty() {
                let want = u32::try_from((end.0 - next.0 + 1).min(u64::from(PAGE))).unwrap_or(PAGE);
                let (page, page_seals) = match self
                    .call(
                        source,
                        SegRequest::Read {
                            segment: segment.id,
                            from: next,
                            max: want,
                        },
                    )
                    .await
                {
                    Ok(SegReply::Records { chain, records, seals, mut plain_prefix, .. }) if !records.is_empty() => {
                        base_chain.get_or_insert(chain);
                        // A seal may arrive on a later page. Keep only the
                        // prefix before the first record of this repair.
                        plain_prefix.truncate(plain_prefix.len().saturating_sub((next.0 - from.0) as usize));
                        prefix = plain_prefix;
                        (records, seals)
                    }
                    Ok(SegReply::Refused(SegRefusal::PlainRootMismatch { seal })) => return Err(plain_fault(segment, seal)),
                    _ => return Ok(false),
                };
                let before = next;
                for (at, record) in page.into_iter().take_while(|(at, _)| *at <= end) {
                    if at != next {
                        return Ok(false);
                    }
                    next = Lsn(at.0 + 1);
                    records.push((at, record));
                }
                seals.extend(page_seals.into_iter().filter(|seal| seal.last <= end));
                if next == before || (seals.is_empty() && records.len() >= logkeeper_contract::MAX_APPEND_RECORDS) {
                    return Ok(false);
                }
            }
            let seals = match checked_seals(segment, base_chain.expect("read a page"), &records, seals, &prefix, usize::MAX) {
                Ok(seals) => seals,
                Err(error @ Refusal::Equivocated { .. }) => return Err(error),
                Err(_) => return Ok(false),
            };
            if seals.is_empty() {
                return Ok(false);
            }
            match self
                .call(
                    target,
                    SegRequest::Repair {
                        segment: segment.id,
                        at: from,
                        records: records.into_iter().map(|(_, record)| record).collect(),
                        seals,
                    },
                )
                .await
            {
                Ok(SegReply::State(state)) if state.accepted > have => {
                    have = state.accepted.min(end)
                }
                Ok(SegReply::Refused(SegRefusal::PlainRootMismatch { seal })) => return Err(plain_fault(segment, seal)),
                _ => return Ok(false),
            }
        }
        Ok(true)
    }
}
