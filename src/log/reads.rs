use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::{
    Admit, BatchSeal, BoxFuture, DbRef, Digest32, EndCause, Feed, FenceCertificate, Fresh, Head,
    HeadReads, KeeperId, Lsn, Member, Page, PlainBatch, Predecessor, QUORUM, Query, ReadResult,
    Record, RecoveryBound, Refusal, SegmentId, SegmentKeyError, SegmentReads, SegmentRef,
    Versioned, chain_base, chain_step, feed_via, open_record_payload,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, SegState, seal_verifies};
use tokio::{sync::Mutex, time::Instant};

use super::{HeadAuthority, Log, SegmentReader, local::writer_epoch, segment_key_error};

const CERTIFICATION_PAGES_PER_KEEPER: usize = 4;
const CERTIFIED_BOUNDARIES: usize = 64;

/// A recovered segment prefix whose end is proved by a quorum fence.
/// Head publication can use it to inspect the proposed cut before the
/// new head is visible to ordinary readers.
///
/// Open one position at a time per prefix. If an opening returns
/// [`Refusal::Busy`], retry the same operation on this prefix to continue
/// its certified walk. Each attempt checks at most four suffix pages per
/// keeper, each requesting at most [`logkeeper_contract::MAX_APPEND_RECORDS`]
/// ciphertext records. A prefix retains up to 64 certified boundaries
/// besides the fenced end and one unfinished walk per keeper.
pub struct FencedPrefix<'a> {
    reader: &'a SegmentReader,
    segment: &'a SegmentRef,
    end: Lsn,
    proof: Mutex<PrefixProof>,
}

impl FencedPrefix<'_> {
    pub async fn read(&self, from: Lsn, max: usize) -> ReadResult<Page> {
        let mut proof = self.proof.try_lock().map_err(|_| Refusal::Busy)?;
        self.reader
            .read_through(self.segment, from, max, self.end, true, Some(&mut proof))
            .await
    }

    pub async fn plain_batch(&self, at: Lsn) -> ReadResult<PlainBatch> {
        let mut proof = self.proof.try_lock().map_err(|_| Refusal::Busy)?;
        self.reader
            .plain_batch_through(self.segment, at, self.end, Some(&mut proof))
            .await
    }
}

struct PrefixProof {
    end: (Lsn, Digest32),
    certified: VecDeque<(Lsn, Digest32)>,
    pending: HashMap<KeeperId, SuffixWalk>,
}

#[derive(Clone, Copy)]
struct SuffixWalk {
    opening: BatchSeal,
    last: Lsn,
    chain: Digest32,
}

impl PrefixProof {
    fn anchor(&self, last: Lsn) -> (Lsn, Digest32) {
        self.certified
            .iter()
            .copied()
            .filter(|&(at, _)| at >= last)
            .min_by_key(|&(at, _)| at)
            .unwrap_or(self.end)
    }

    fn remember(&mut self, last: Lsn, chain: Digest32) {
        if self.certified.len() == CERTIFIED_BOUNDARIES {
            self.certified.pop_front();
        }
        self.certified.push_back((last, chain));
    }

    async fn certify(
        &mut self,
        reader: &SegmentReader,
        segment: &SegmentRef,
        keeper: KeeperId,
        opening: BatchSeal,
    ) -> ReadResult<()> {
        let (anchor, known) = self.anchor(opening.last);
        if anchor == opening.last {
            return if known == opening.chain {
                Ok(())
            } else {
                Err(Refusal::Corrupted)
            };
        }

        let mut walk = self
            .pending
            .get(&keeper)
            .copied()
            .filter(|walk| walk.opening.reseals(&opening))
            .unwrap_or(SuffixWalk {
                opening,
                last: opening.last,
                chain: opening.chain,
            });
        let (anchor, known) = self.anchor(walk.last);
        for _ in 0..CERTIFICATION_PAGES_PER_KEEPER {
            if walk.last < anchor {
                let (seals, _) = reader
                    .read_seal_page(
                        segment,
                        keeper,
                        Lsn(walk.last.0 + 1),
                        anchor,
                        logkeeper_contract::MAX_APPEND_RECORDS as u32,
                        usize::MAX,
                    )
                    .await?;
                if seals.is_empty() {
                    return Err(Refusal::Unreachable);
                }
                for seal in seals {
                    if !law::seal_link(
                        walk.last.0,
                        seal.last.0,
                        seal.previous_last.0,
                        seal.previous == walk.chain,
                    ) {
                        return Err(Refusal::Corrupted);
                    }
                    walk.last = seal.last;
                    walk.chain = seal.chain;
                }
            }
            if walk.last == anchor {
                self.pending.remove(&keeper);
                if walk.chain != known {
                    return Err(Refusal::Corrupted);
                }
                self.remember(opening.last, opening.chain);
                return Ok(());
            }
            // Only the cursor survives this page; it grants no read authority.
            self.pending.insert(keeper, walk);
        }
        Err(Refusal::Busy)
    }

    async fn certify_batch(
        &mut self,
        reader: &SegmentReader,
        segment: &SegmentRef,
        keeper: KeeperId,
        seal: BatchSeal,
    ) -> ReadResult<()> {
        // Check the whole batch against ciphertext, including its initial
        // commitment prefix. A signed but differently rooted batch cannot
        // substitute for the opening returned by the ciphertext read.
        let (seals, _) = reader
            .read_seal_page(
                segment,
                keeper,
                Lsn(seal.previous_last.0 + 1),
                seal.last,
                logkeeper_contract::MAX_APPEND_RECORDS as u32,
                1,
            )
            .await?;
        let checked = seals.first().ok_or(Refusal::Unreachable)?;
        if !checked.reseals(&seal) {
            return Err(Refusal::Equivocated {
                held: Some(Box::new(*checked)),
                sent: Box::new(seal),
            });
        }
        self.certify(reader, segment, keeper, *checked).await
    }
}

impl SegmentReader {
    /// One fresh-read query (`IDEAL.md` §0.3 item 1, single reader rule):
    /// asks all three members and returns as soon as a quorum answers; if ANY
    /// responder in that quorum is fenced, the result is `fenced: true` at once
    /// without waiting for the third member.
    pub async fn query(&self, segment: &SegmentRef) -> ReadResult<Query> {
        self.query_states(segment).await.map(|(query, _)| query)
    }

    /// One query round: the combined answer and the quorum's states.
    async fn query_states(&self, segment: &SegmentRef) -> ReadResult<(Query, Vec<SegState>)> {
        self.heads.scoped_segment(segment)?;
        let mut pending: FuturesUnordered<_> = segment
            .genesis
            .members
            .iter()
            .map(|m| {
                self.io.call(
                    m.keeper,
                    SegRequest::Query {
                        segment: segment.id,
                    },
                )
            })
            .collect();
        let mut states = Vec::new();
        let (mut not_found, mut out_of_scope) = (0, 0);
        while let Some(reply) = pending.next().await {
            match reply {
                Ok(SegReply::State(state)) => states.push(state),
                Ok(SegReply::Refused(SegRefusal::NotFound)) => not_found += 1,
                Ok(SegReply::Refused(SegRefusal::PlainRootMismatch { seal })) => return Err(plain_fault(segment, seal)),
                Ok(SegReply::Refused(SegRefusal::NotInScope)) => out_of_scope += 1,
                _ => {}
            }
            if states.len() >= QUORUM {
                return Ok((combine(&states), states));
            }
        }
        Err(if out_of_scope >= QUORUM {
            Refusal::NotInScope
        } else if not_found >= QUORUM {
            Refusal::NotFound
        } else {
            Refusal::Unreachable
        })
    }

    pub async fn genesis(&self, segment: SegmentId, members: &[Member]) -> ReadResult<SegmentRef> {
        let replies = futures::future::join_all(
            members
                .iter()
                .map(|m| self.io.call(m.keeper, SegRequest::Describe { segment })),
        )
        .await;
        replies
            .into_iter()
            .find_map(|reply| match reply {
                Ok(SegReply::Described { genesis }) if genesis.id() == segment => {
                    Some(SegmentRef::new(genesis))
                }
                _ => None,
            })
            .ok_or(Refusal::NotFound)
    }

    pub async fn predecessor(&self, segment: &SegmentRef) -> ReadResult<Option<SegmentRef>> {
        self.heads.scoped_segment(segment)?;
        match &segment.genesis.predecessor {
            Predecessor::Segment { id, members, .. } => Ok(Some(self.genesis(*id, members).await?)),
            _ => Ok(None),
        }
    }

    async fn recorded_end(&self, segment: &SegmentRef) -> ReadResult<Option<Lsn>> {
        let cached = self.local.lock().end(segment.id);
        if cached.is_some() {
            return Ok(cached);
        }
        self.find_recorded_end(segment).await
    }

    pub(super) async fn find_recorded_end(&self, segment: &SegmentRef) -> ReadResult<Option<Lsn>> {
        let Some(head) = self.heads.head(segment.db()).await? else {
            return Ok(None);
        };
        let epoch = writer_epoch(&head.value);
        if epoch == Some(segment.id) {
            return Ok(None);
        }
        if let Some(checkpoint) = head.value.checkpoint()
            && let logkeeper_contract::CheckpointEvidence::Sealed { genesis, .. } = &checkpoint.evidence
            && genesis.id() == segment.id
            && checkpoint.verify_evidence(self.heads.verifier.as_ref()).is_ok()
        {
            return Ok(Some(checkpoint.through));
        }
        let mut cursor = match head.value {
            Head::Hot { genesis, .. } => genesis,
            ref split @ Head::End { root: None, cause: EndCause::Split { .. }, .. } => {
                let header = split.split_segment().ok_or(Refusal::Corrupted)?;
                match self.genesis(header.id(), &header.members).await {
                    Ok(last) => last.genesis,
                    Err(Refusal::NotFound) => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
            // TERM-v1 (API-v1 §4.4): the fenced final segment ends at `end`,
            // and its predecessors are walked exactly as from a hot genesis.
            // An R88 live move records its fenced final segment the same way.
            Head::End {
                end,
                cause:
                    EndCause::Terminal {
                        last: Some(last), ..
                    }
                    | EndCause::Moved {
                        last: Some(last), ..
                    },
                ..
            } => {
                let last = *last;
                self.local.lock().remember_retired_end(epoch, last.id(), end);
                if last.id() == segment.id {
                    return Ok(Some(end));
                }
                last
            }
            _ => return Ok(None),
        };
        let mut visited = HashSet::from([cursor.id()]);
        loop {
            let Predecessor::Segment { id, base, end, chain, members, fence, .. } = &cursor.predecessor
            else {
                return Ok(None);
            };
            if !visited.insert(*id) {
                return Err(Refusal::Corrupted);
            }
            let before = base.0.checked_sub(1).map(Lsn).ok_or(Refusal::Corrupted)?;
            fence.admits_for(*id, before, members, *end, chain, logkeeper_contract::Admit::Fenced, self.heads.verifier.as_ref())?;
            self.local.lock().remember_retired_end(epoch, *id, *end);
            if *id == segment.id {
                return Ok(Some(*end));
            }
            let mut next = None;
            for member in members {
                if let Ok(SegReply::Described { genesis }) = self
                    .io.call(member.keeper, SegRequest::Describe { segment: *id })
                    .await
                    && genesis.id() == *id
                {
                    next = Some(genesis);
                    break;
                }
            }
            match next {
                Some(genesis) => cursor = genesis,
                None => return Ok(None),
            }
        }
    }

    /// Reads committed ciphertext records from keepers, verifies writer batch
    /// seals, fetches `K_S` from the key home (cached <= `L_key`), opens
    /// payloads, and returns plaintext records plus the ciphertext chain digest.
    pub async fn read(&self, segment: &SegmentRef, from: Lsn, max: usize) -> ReadResult<Page> {
        self.heads.scoped_segment(segment)?;
        let (committed, sealed) = match self.recorded_end(segment).await? {
            Some(end) => (end, true),
            None => {
                let query = self.query(segment).await?;
                if query.fenced {
                    match self.recorded_end(segment).await? {
                        Some(end) => (end, true),
                        None => {
                            if let Err(SegmentKeyError::Punctured) = self.segment_keys
                                .get(segment.db(), segment.id)
                                .await
                            {
                                return Err(Refusal::Punctured);
                            }
                            return Err(Refusal::Fenced);
                        }
                    }
                } else {
                    (query.commit, false)
                }
            }
        };
        self.read_through(segment, from, max, committed, sealed, None).await
    }

    async fn read_through(
        &self, segment: &SegmentRef, from: Lsn, max: usize, committed: Lsn, sealed: bool,
        mut proof: Option<&mut PrefixProof>,
    ) -> ReadResult<Page> {
        let from = from.max(segment.genesis.base);
        if from > committed || max == 0 {
            return Ok(Page {
                records: Vec::new(),
                committed,
                sealed,
                chain: chain_base(segment.id),
            });
        }
        // Fetch K_S (cached <= L_key): if deleted, refuses Punctured immediately.
        let seg_key = self.segment_keys
            .get(segment.db(), segment.id)
            .await
            .map_err(segment_key_error)?;
        let page_max = max.min(logkeeper_proto::MAX_RECORDS as usize);
        let ask = page_max.max(logkeeper_contract::MAX_APPEND_RECORDS);
        let want = (committed.0 - from.0 + 1).min(ask as u64) as u32;
        let mut best: Vec<(Lsn, Record)> = Vec::new();
        let mut best_base_chain = chain_base(segment.id);
        let mut walk_pending = false;
        let mut failure = Refusal::Unreachable;
        for member in &segment.genesis.members {
            match self
                .io.call(
                    member.keeper,
                    SegRequest::Read {
                        segment: segment.id,
                        from,
                        max: want,
                    },
                )
                .await
            {
                Ok(SegReply::Records {
                    chain,
                    records,
                    seals,
                    plain_prefix,
                    ..
                }) if records.first().map(|(at, _)| *at) == Some(from) => {
                    let mut records: Vec<(Lsn, Record)> = records
                        .into_iter()
                        .take_while(|(at, _)| *at <= committed)
                        .collect();
                    let verified = match checked_seals(segment, chain, &records, seals, &plain_prefix, usize::MAX) {
                        Ok(verified) => verified,
                        Err(error @ Refusal::Equivocated { .. }) => return Err(error),
                        Err(_) => continue,
                    };
                    let Some(seal) = verified.last() else {
                        continue;
                    };
                    if let Some(proof) = proof.as_deref_mut() {
                        match proof.certify(self, segment, member.keeper, *seal).await {
                            Ok(()) => {}
                            Err(Refusal::Busy) => {
                                walk_pending = true;
                                continue;
                            }
                            Err(error @ Refusal::Equivocated { .. }) => return Err(error),
                            Err(error) => {
                                failure = error;
                                continue;
                            }
                        }
                    }
                    let covered = (seal.last.0 - from.0 + 1) as usize;
                    records.truncate(covered);
                    records.truncate(page_max);
                    if records.len() > best.len() {
                        best = records;
                        best_base_chain = chain;
                    }
                    if best.len() == (want as usize).min(page_max) {
                        break;
                    }
                }
                Ok(SegReply::Refused(SegRefusal::Trimmed { base })) => failure = Refusal::Trimmed { base },
                Ok(SegReply::Refused(SegRefusal::PlainRootMismatch { seal })) => return Err(plain_fault(segment, seal)),
                _ => {}
            }
        }
        if best.is_empty() {
            return Err(if walk_pending { Refusal::Busy } else { failure });
        }
        let mut end_chain = best_base_chain;
        let mut opened = Vec::with_capacity(best.len());
        for (pos, ct_record) in best {
            end_chain = chain_step(&end_chain, &ct_record);
            let plaintext = open_record_payload(
                &seg_key.key,
                segment.id,
                pos,
                ct_record.masking,
                &ct_record.bytes,
            )
            .map_err(|_| Refusal::Corrupted)?;
            opened.push((
                pos,
                Record {
                    bytes: plaintext.into(),
                    masking: ct_record.masking,
                    plain_commit: ct_record.plain_commit,
                },
            ));
        }
        Ok(Page {
            records: opened,
            committed,
            sealed,
            chain: end_chain,
        })
    }

    /// HEADS-v1 H3: one query round; the verified writer seal with the
    /// highest `last` at or below the quorum's committed position, from the
    /// responders' tip and signed seals. `None` for an empty segment (or
    /// nothing committed yet); `Unreachable` when the quorum carries no
    /// verifying seal at or below its committed position (retry). Never
    /// fences or seals.
    pub async fn latest_seal(&self, segment: &SegmentRef) -> ReadResult<Option<BatchSeal>> {
        let (query, states) = self.query_states(segment).await?;
        let empty = segment.genesis.predecessor_end();
        if query.commit <= empty || states.iter().all(|s| s.accepted <= empty) {
            return Ok(None);
        }
        states
            .iter()
            .flat_map(|state| [state.tip, state.signed])
            .flatten()
            .filter(|seal| {
                seal.last > empty
                    && seal.last <= query.commit
                    && seal.span_valid(segment.genesis.base)
                    && seal_verifies(&segment.genesis, segment.id, seal)
            })
            .max_by_key(|seal| (seal.last, seal.commit))
            .map(Some)
            .ok_or(Refusal::Unreachable)
    }

    /// HEADS-v1 H4: the seals of batches ending in `(after, committed]`,
    /// ascending, at most `max`, from one keeper `Read` (the next member
    /// only if one fails): each verified, its chain checked against the
    /// records read, consecutive seals linked (`Corrupted` otherwise).
    pub async fn seals_after(
        &self,
        segment: &SegmentRef,
        after: Lsn,
        max: usize,
    ) -> ReadResult<Vec<BatchSeal>> {
        self.heads.scoped_segment(segment)?;
        let committed = self.committed_bound(segment).await?;
        let from = Lsn(after.0.saturating_add(1)).max(segment.genesis.base);
        if max == 0 || from > committed {
            return Ok(Vec::new());
        }
        let mut failure = Refusal::Unreachable;
        let mut dropped = 0;
        for member in &segment.genesis.members {
            match self
                .read_seal_page(
                    segment,
                    member.keeper,
                    from,
                    committed,
                    logkeeper_proto::MAX_RECORDS,
                    max,
                )
                .await
            {
                Ok((seals, _)) => return Ok(seals),
                Err(Refusal::Punctured) => dropped += 1,
                Err(error @ Refusal::Equivocated { .. }) => return Err(error),
                Err(error @ (Refusal::Corrupted | Refusal::Trimmed { .. })) => {
                    failure = error;
                }
                _ => {}
            }
        }
        if dropped >= QUORUM {
            return Err(Refusal::Punctured);
        }
        Err(failure)
    }

    /// HEADS-v1 H9: the writer's seal of the batch holding `at`, read from
    /// the keepers, of a live or fenced segment not yet dropped.
    pub async fn seal_holding(&self, segment: &SegmentRef, at: Lsn) -> ReadResult<BatchSeal> {
        self.heads.scoped_segment(segment)?;
        if at < segment.genesis.base {
            return Err(Refusal::NotFound);
        }
        let committed = self.committed_bound(segment).await?;
        if at > committed {
            return Err(Refusal::NotFound);
        }
        // A batch holds at most `MAX_APPEND_RECORDS`: its seal ends within.
        let mut failure = Refusal::Unreachable;
        let mut dropped = 0;
        for member in &segment.genesis.members {
            match self
                .read_seal_page(
                    segment,
                    member.keeper,
                    at,
                    committed,
                    logkeeper_contract::MAX_APPEND_RECORDS as u32,
                    1,
                )
                .await
            {
                Ok((seals, _)) => match seals.first() {
                    Some(seal) if seal.holds(at) => return Ok(*seal),
                    Some(_) => failure = Refusal::Corrupted,
                    None => {}
                },
                Err(Refusal::Punctured) => dropped += 1,
                Err(error @ Refusal::Equivocated { .. }) => return Err(error),
                Err(error @ (Refusal::Corrupted | Refusal::Trimmed { .. })) => {
                    failure = error;
                }
                _ => {}
            }
        }
        if dropped >= QUORUM {
            return Err(Refusal::Punctured);
        }
        Err(failure)
    }

    /// Reads all commitments of the committed batch holding `at`, without `K_S`.
    pub async fn plain_batch(&self, segment: &SegmentRef, at: Lsn) -> ReadResult<PlainBatch> {
        self.heads.scoped_segment(segment)?;
        let committed = self.committed_bound(segment).await?;
        self.plain_batch_through(segment, at, committed, None).await
    }

    async fn plain_batch_through(
        &self,
        segment: &SegmentRef,
        at: Lsn,
        committed: Lsn,
        mut proof: Option<&mut PrefixProof>,
    ) -> ReadResult<PlainBatch> {
        if at < segment.genesis.base || at > committed {
            return Err(Refusal::NotFound);
        }
        let mut dropped = 0;
        let mut walk_pending = false;
        let mut failure = Refusal::Unreachable;
        for member in segment.members() {
            match self.io.call(member.keeper, SegRequest::PlainBatch { segment: segment.id, at }).await {
                Ok(SegReply::PlainBatch(batch))
                    if batch.seal.holds(at)
                        && batch.seal.last <= committed
                        && batch.seal.span_valid(segment.genesis.base)
                        && seal_verifies(&segment.genesis, segment.id, &batch.seal) =>
                {
                    if !batch.seal.matches_plain_commits(batch.commits.iter().copied()) {
                        return Err(plain_fault(segment, batch.seal));
                    }
                    if let Some(proof) = proof.as_deref_mut() {
                        match proof.certify_batch(self, segment, member.keeper, batch.seal).await {
                            Ok(()) => {}
                            Err(Refusal::Busy) => {
                                walk_pending = true;
                                continue;
                            }
                            Err(error @ Refusal::Equivocated { .. }) => return Err(error),
                            Err(error) => {
                                failure = error;
                                continue;
                            }
                        }
                    }
                    return Ok(batch);
                }
                Ok(SegReply::Refused(SegRefusal::PlainRootMismatch { seal })) => return Err(plain_fault(segment, seal)),
                Ok(SegReply::Refused(SegRefusal::Fenced | SegRefusal::Expired)) => dropped += 1,
                _ => {}
            }
        }
        if walk_pending {
            Err(Refusal::Busy)
        } else if dropped >= QUORUM {
            Err(Refusal::Punctured)
        } else {
            Err(failure)
        }
    }

    /// One member's seal page, clipped at the caller's cut and verified
    /// against its ciphertext records. Recovery corroborates these pages
    /// per member instead of taking the first answer at a numeric commit.
    pub(super) async fn read_seal_page(
        &self,
        segment: &SegmentRef,
        keeper: KeeperId,
        from: Lsn,
        through: Lsn,
        record_limit: u32,
        seal_limit: usize,
    ) -> ReadResult<(Vec<BatchSeal>, Lsn)> {
        let max = (through.0 - from.0 + 1).min(u64::from(record_limit)) as u32;
        match self
            .io.call(
                keeper,
                SegRequest::Read {
                    segment: segment.id,
                    from,
                    max,
                },
            )
            .await
        {
            Ok(SegReply::Records {
                chain,
                mut records,
                seals,
                plain_prefix,
                ..
            }) if records.first().map(|(at, _)| *at) == Some(from) => {
                let len = records.iter().take_while(|(at, _)| *at <= through).count();
                records.truncate(len);
                let reached = Lsn(from.0 + (len - 1) as u64);
                let seals = checked_seals(segment, chain, &records, seals, &plain_prefix, seal_limit)?;
                Ok((seals, reached))
            }
            Ok(SegReply::Refused(SegRefusal::Trimmed { base })) => Err(Refusal::Trimmed { base }),
            Ok(SegReply::Refused(SegRefusal::PlainRootMismatch { seal })) => Err(plain_fault(segment, seal)),
            // A tombstone answers a read `Fenced`: the segment was dropped.
            Ok(SegReply::Refused(SegRefusal::Fenced | SegRefusal::Expired)) => Err(Refusal::Punctured),
            Ok(SegReply::Refused(SegRefusal::NotFound)) => Err(Refusal::NotFound),
            Ok(SegReply::Refused(SegRefusal::NotInScope)) => Err(Refusal::NotInScope),
            _ => Err(Refusal::Unreachable),
        }
    }

    /// The highest committed position of `segment` for HEADS-v1 seal reads:
    /// its recorded end once sealed, else the quorum's `commit` (at most
    /// the end any fence recovers, so committed for a fenced segment too).
    async fn committed_bound(&self, segment: &SegmentRef) -> ReadResult<Lsn> {
        if let Some(end) = self.recorded_end(segment).await? {
            return Ok(end);
        }
        Ok(self.query(segment).await?.commit)
    }
}

/// HEADS-v1 H4: the seals among `seals` ending within `records` (laid
/// after `chain`), ascending, at most `max`. Each must verify, meet the
/// chain the records reach at its `last`, carry `previous` = that chain at
/// its `previous_last` when it lies in the page, and link onto the seal
/// before it; else `Corrupted` (equivocation evidence when both verify).
pub(super) fn checked_seals(
    segment: &SegmentRef,
    chain: Digest32,
    records: &[(Lsn, Record)],
    seals: Vec<BatchSeal>,
    plain_prefix: &[Digest32],
    max: usize,
) -> ReadResult<Vec<BatchSeal>> {
    let (Some(first), Some(end)) = (
        records.first().map(|(at, _)| *at),
        records.last().map(|(at, _)| *at),
    ) else {
        return Ok(Vec::new());
    };
    let mut chains = Vec::with_capacity(records.len());
    let mut current = chain;
    for (i, (at, record)) in records.iter().enumerate() {
        if at.0.checked_sub(first.0) != Some(i as u64) || !record.masking_matches_sealed() {
            return Err(Refusal::Corrupted);
        }
        current = chain_step(&current, record);
        chains.push(current);
    }
    let chain_at = |p: Lsn| -> Option<Digest32> {
        if p.0.checked_add(1) == Some(first.0) {
            Some(chain)
        } else if p >= first && p <= end {
            chains.get((p.0 - first.0) as usize).copied()
        } else {
            None
        }
    };
    let mut seals: Vec<BatchSeal> = seals
        .into_iter()
        .filter(|seal| seal.last >= first && seal.last <= end)
        .collect();
    seals.sort_by_key(|seal| seal.last);
    let mut out: Vec<BatchSeal> = Vec::new();
    for seal in seals {
        if !seal.span_valid(segment.genesis.base)
            || !seal_verifies(&segment.genesis, segment.id, &seal)
        {
            return Err(Refusal::Corrupted);
        }
        if let Some(before) = out.last() {
            if before.equivocates(&seal) {
                return Err(Refusal::Equivocated {
                    held: Some(Box::new(*before)),
                    sent: Box::new(seal),
                });
            }
            if before.last == seal.last {
                continue;
            }
            if !seal.links_onto(before) {
                return Err(Refusal::Corrupted);
            }
        }
        if chain_at(seal.last) != Some(seal.chain)
            || chain_at(seal.previous_last).is_some_and(|previous| previous != seal.previous)
        {
            return Err(Refusal::Corrupted);
        }
        let start = seal.previous_last.0 + 1;
        let before_page = first.0.saturating_sub(start) as usize;
        let prefix: &[_] = if before_page > 0 { plain_prefix } else { &[] };
        let start_index = start.saturating_sub(first.0) as usize;
        let end_index = (seal.last.0 - first.0) as usize;
        if out.is_empty() && (start > first.0 || plain_prefix.len() != before_page) {
            return Err(plain_fault(segment, seal));
        }
        let page_commits = &records[start_index..=end_index];
        let commits = (0..prefix.len() + page_commits.len()).map(|i| {
            if i < prefix.len() { prefix[i] } else { page_commits[i - prefix.len()].1.plain_commit }
        });
        if !seal.matches_plain_commits(commits) {
            return Err(plain_fault(segment, seal));
        }
        out.push(seal);
    }
    out.truncate(max);
    Ok(out)
}

pub(super) fn plain_fault(segment: &SegmentRef, seal: BatchSeal) -> Refusal {
    if seal_verifies(&segment.genesis, segment.id, &seal) {
        Refusal::Equivocated { held: None, sent: Box::new(seal) }
    } else {
        Refusal::Corrupted
    }
}

fn combine(states: &[SegState]) -> Query {
    let answer = |s: &SegState| law::Answer {
        fenced: s.is_fenced(),
        accepted: s.accepted.0,
        commit_seen: s.commit.0,
        last_masking: s.last_masking.0,
    };
    let Some((first, rest)) = states.split_first() else {
        return Query {
            fenced: false,
            target: Lsn(0),
            commit: Lsn(0),
            last_masking: Lsn(0),
        };
    };
    let summary = rest
        .iter()
        .fold(law::summary_of(answer(first)), |summary, s| {
            law::summary_join(summary, answer(s))
        });
    let combined = law::answer(summary);
    Query {
        fenced: combined.fenced,
        target: Lsn(combined.target),
        commit: Lsn(combined.commit),
        last_masking: Lsn(combined.last_masking),
    }
}

impl HeadAuthority {
    /// The head, by a strongly consistent read. Never caches.
    pub async fn head(&self, db: &DbRef) -> ReadResult<Option<Versioned<Head>>> {
        self.scoped_cell(db)?;
        match self.read_head(db).await? {
            Some((record, _)) => {
                self.scoped_head(&record)?;
                Ok(Some(record.into()))
            }
            None => Ok(None),
        }
    }
}

impl Log {
    pub async fn head(&self, db: &DbRef) -> ReadResult<Option<Versioned<Head>>> {
        self.heads.head(db).await
    }

    /// The single reader rule (`IDEAL.md` §0.3 item 1): re-read the head (never
    /// a cached `Cold`), query its segment, re-read on `fenced`, re-query
    /// until one post-invocation response from an all-unfenced quorum shows
    /// `commit >= target`.
    pub async fn fresh(&self, db: &DbRef) -> ReadResult<Fresh> {
        let deadline = Instant::now() + self.config().fresh_deadline;
        let mut pause = Duration::from_millis(1);
        let mut last_head_version = None;
        loop {
            let head = self.head(db).await?.ok_or(Refusal::NotFound)?;
            let same_head = last_head_version == Some(head.version);
            last_head_version = Some(head.version);
            let segment = match &head.value {
                Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
                _ => return Ok(Fresh::Settled(head)),
            };
            if same_head {
                if Instant::now() >= deadline {
                    return Err(Refusal::Unreachable);
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_millis(100));
            }
            loop {
                match self.query(&segment).await {
                    Ok(query) if query.fenced => break,
                    Ok(query) if query.committed() => {
                        return Ok(Fresh::Hot {
                            head,
                            segment,
                            query,
                        });
                    }
                    Ok(_) | Err(Refusal::Unreachable) => {}
                    Err(Refusal::NotFound) => break,
                    Err(error) => return Err(error),
                }
                if Instant::now() >= deadline {
                    return Err(Refusal::Unreachable);
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_millis(100));
            }
            if Instant::now() >= deadline {
                return Err(Refusal::Unreachable);
            }
        }
    }

    pub async fn feed(&self, db: &DbRef, from: Lsn, max: usize) -> ReadResult<Feed> {
        feed_via(self, self, db, from, max).await
    }

    pub async fn query(&self, segment: &SegmentRef) -> ReadResult<Query> {
        self.segments.query(segment).await
    }

    pub async fn read(&self, segment: &SegmentRef, from: Lsn, max: usize) -> ReadResult<Page> {
        self.segments.read(segment, from, max).await
    }

    /// Opens the predecessor evidence named by a prospective head.
    /// A valid certificate must cover this exact segment, end and chain.
    pub fn fenced_prefix<'a>(
        &'a self, segment: &'a SegmentRef, end: Lsn, chain: Digest32, certificate: &FenceCertificate,
    ) -> ReadResult<FencedPrefix<'a>> {
        self.scoped_segment(segment)?;
        certificate.admits(segment, end, &chain, Admit::Fenced, self.verifier())?;
        Ok(FencedPrefix {
            reader: &self.segments,
            segment,
            end,
            proof: Mutex::new(PrefixProof {
                end: (end, chain),
                certified: VecDeque::new(),
                pending: HashMap::new(),
            }),
        })
    }

    pub async fn predecessor(&self, segment: &SegmentRef) -> ReadResult<Option<SegmentRef>> {
        self.segments.predecessor(segment).await
    }

    pub async fn genesis(&self, segment: SegmentId, members: &[Member]) -> ReadResult<SegmentRef> {
        self.segments.genesis(segment, members).await
    }

    pub async fn latest_seal(&self, segment: &SegmentRef) -> ReadResult<Option<BatchSeal>> {
        self.segments.latest_seal(segment).await
    }

    pub async fn seals_after(&self, segment: &SegmentRef, after: Lsn, max: usize) -> ReadResult<Vec<BatchSeal>> {
        self.segments.seals_after(segment, after, max).await
    }

    pub async fn plain_batch(&self, segment: &SegmentRef, at: Lsn) -> ReadResult<PlainBatch> {
        self.segments.plain_batch(segment, at).await
    }

    pub async fn seal_holding(&self, segment: &SegmentRef, at: Lsn) -> ReadResult<BatchSeal> {
        self.segments.seal_holding(segment, at).await
    }

    pub async fn recovery_bound(&self, segment: &SegmentRef, held: &BatchSeal) -> ReadResult<RecoveryBound> {
        self.segments.recovery_bound(segment, held).await
    }
}

impl HeadReads for Log {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        Box::pin(Log::head(self, db))
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>> {
        Box::pin(Log::fresh(self, db))
    }

    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Feed>> {
        Box::pin(Log::feed(self, db, from, max))
    }
}

impl SegmentReads for Log {
    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>> {
        Box::pin(Log::query(self, segment))
    }

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Page>> {
        Box::pin(Log::read(self, segment, from, max))
    }

    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>> {
        Box::pin(Log::predecessor(self, segment))
    }

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        members: &'a [Member],
    ) -> BoxFuture<'a, ReadResult<SegmentRef>> {
        Box::pin(Log::genesis(self, segment, members))
    }

    fn latest_seal<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<BatchSeal>>> {
        Box::pin(Log::latest_seal(self, segment))
    }

    fn seals_after<'a>(
        &'a self,
        segment: &'a SegmentRef,
        after: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Vec<BatchSeal>>> {
        Box::pin(Log::seals_after(self, segment, after, max))
    }

    fn plain_batch<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<PlainBatch>> {
        Box::pin(Log::plain_batch(self, segment, at))
    }

    fn seal_holding<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<BatchSeal>> {
        Box::pin(Log::seal_holding(self, segment, at))
    }

    fn recovery_bound<'a>(
        &'a self,
        segment: &'a SegmentRef,
        held: &'a BatchSeal,
    ) -> BoxFuture<'a, ReadResult<RecoveryBound>> {
        Box::pin(Log::recovery_bound(self, segment, held))
    }
}
