use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::{
    BatchSeal, KeeperId, Lsn, QUORUM, ReadResult, RecoveryBound, Refusal, SegmentRef, chain_base,
};
use logkeeper_law as law;

use super::SegmentReader;

impl SegmentReader {
    /// The inclusive recovery cut after equivocation, corroborated by a
    /// quorum of keepers on the chain of the supplied held seal.
    pub async fn recovery_bound(
        &self,
        segment: &SegmentRef,
        held: &BatchSeal,
    ) -> ReadResult<RecoveryBound> {
        self.heads.scoped_segment(segment)?;
        let genesis = segment.genesis.header();
        if segment.id != genesis.id()
            || !genesis.well_formed()
            || held.previous_last >= held.last
            || !held.span_valid(genesis.base)
            || !held.verifies_batch(&genesis)
        {
            return Err(Refusal::Corrupted);
        }

        let mut pending: FuturesUnordered<_> = segment
            .members()
            .iter()
            .map(|member| self.read_held_chain(segment, held, member.keeper))
            .collect();
        let mut confirmed = 0;
        let mut refusals = Vec::new();
        let mut trimmed = Vec::new();
        while let Some(answer) = pending.next().await {
            match answer {
                Ok(through) => {
                    confirmed += 1;
                    if confirmed == QUORUM {
                        return Ok(RecoveryBound {
                            through,
                            seal: *held,
                        });
                    }
                }
                Err(Refusal::Trimmed { base }) => trimmed.push(base),
                Err(error @ Refusal::Equivocated { .. }) => return Err(error),
                Err(error) => refusals.push(error),
            }
        }
        if trimmed.len() >= QUORUM {
            trimmed.sort_unstable();
            return Err(Refusal::Trimmed {
                base: trimmed[QUORUM - 1],
            });
        }
        let failure = [
            Refusal::Corrupted,
            Refusal::Punctured,
            Refusal::NotFound,
            Refusal::NotInScope,
        ]
            .into_iter()
            .find(|error| refusals.iter().filter(|refusal| *refusal == error).count() >= QUORUM)
            .unwrap_or(Refusal::Unreachable);
        Err(failure)
    }

    async fn read_held_chain(
        &self,
        segment: &SegmentRef,
        held: &BatchSeal,
        keeper: KeeperId,
    ) -> ReadResult<Lsn> {
        let mut through = segment.genesis.predecessor_end();
        let mut chain = chain_base(segment.id);
        let span = law::SealSpan {
            previous_last: held.previous_last.0,
            last: held.last.0,
        };

        loop {
            if through == held.previous_last && chain != held.previous {
                return Err(Refusal::Corrupted);
            }
            let (seals, reached) = self
                .read_seal_page(
                    segment,
                    keeper,
                    Lsn(through.0 + 1),
                    held.last,
                    logkeeper_proto::MAX_RECORDS,
                    usize::MAX,
                )
                .await?;
            let advanced = !seals.is_empty();
            for seal in seals {
                if seal.last == held.last {
                    return law::recovery_bound(through.0, span, held.previous == chain)
                        .filter(|_| seal.reseals(held))
                        .map(Lsn)
                        .ok_or(Refusal::Corrupted);
                }
                if seal.last > held.previous_last
                    || !law::seal_link(
                        through.0,
                        seal.last.0,
                        seal.previous_last.0,
                        seal.previous == chain,
                    )
                {
                    return Err(Refusal::Corrupted);
                }
                through = seal.last;
                chain = seal.chain;
            }
            if reached == held.last {
                // This member holds the position under another batch history.
                return Err(Refusal::Corrupted);
            }
            if !advanced {
                return Err(Refusal::Unreachable);
            }
        }
    }
}
