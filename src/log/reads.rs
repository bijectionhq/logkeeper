use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use logkeeper_contract::{
    BatchSeal, BoxFuture, DbRef, Digest32, EndCause, Feed, Fresh, Head, Lsn, Member, Page,
    Predecessor, QUORUM, Query, ReadResult, Reads, Record, Refusal, SegmentId, SegmentKeyError,
    SegmentRef, Versioned, chain_base, chain_step, feed_via, open_record_payload,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, SegState, seal_verifies};
use tokio::time::Instant;

use super::{Log, segment_key_error};

impl Log {
    /// The head, by a strongly consistent read. Never caches.
    pub async fn head(&self, db: &DbRef) -> ReadResult<Option<Versioned<Head>>> {
        self.scoped(db)?;
        Ok(self.read_head(db).await?.map(|(record, _)| Versioned {
            value: record.head,
            version: record.version,
        }))
    }

    /// One fresh-read query (`IDEAL.md` §0.3 item 1, single reader rule):
    /// asks all three members and returns as soon as a quorum answers; if ANY
    /// responder in that quorum is fenced, the result is `fenced: true` at once
    /// without waiting for the third member.
    pub async fn query(&self, segment: &SegmentRef) -> ReadResult<Query> {
        self.scoped(segment.db())?;
        let mut pending: FuturesUnordered<_> = segment
            .genesis
            .members
            .iter()
            .map(|m| {
                self.call(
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
                Ok(SegReply::State(state)) | Ok(SegReply::Fenced(state)) => states.push(state),
                Ok(SegReply::Refused(SegRefusal::NotFound)) => not_found += 1,
                Ok(SegReply::Refused(SegRefusal::NotInScope)) => out_of_scope += 1,
                _ => {}
            }
            if states.len() >= QUORUM {
                return Ok(combine(&states));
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

    /// The single reader rule (`IDEAL.md` §0.3 item 1): re-read the head (never
    /// a cached `Cold`), query its segment, re-read on `fenced`, re-query
    /// until one post-invocation response from an all-unfenced quorum shows
    /// `commit >= target`.
    pub async fn fresh(&self, db: &DbRef) -> ReadResult<Fresh> {
        let deadline = Instant::now() + self.inner.config.fresh_deadline;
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
                pause = (pause * 2).min(
                    self.inner
                        .config
                        .beacon_interval
                        .max(Duration::from_millis(1)),
                );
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
                pause = (pause * 2).min(
                    self.inner
                        .config
                        .beacon_interval
                        .max(Duration::from_millis(1)),
                );
            }
            if Instant::now() >= deadline {
                return Err(Refusal::Unreachable);
            }
        }
    }

    pub async fn genesis(&self, segment: SegmentId, members: &[Member]) -> ReadResult<SegmentRef> {
        let replies = futures::future::join_all(
            members
                .iter()
                .map(|m| self.call(m.keeper, SegRequest::Describe { segment })),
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
        self.scoped(segment.db())?;
        match &segment.genesis.predecessor {
            Predecessor::Segment {
                id, members, end, ..
            } => {
                self.inner.ends.lock().insert(*id, *end);
                Ok(Some(self.genesis(*id, members).await?))
            }
            _ => Ok(None),
        }
    }

    async fn recorded_end(&self, segment: &SegmentRef) -> ReadResult<Option<Lsn>> {
        if let Some(end) = self.inner.ends.lock().get(&segment.id) {
            return Ok(Some(*end));
        }
        let Some(head) = self.head(segment.db()).await? else {
            return Ok(None);
        };
        let mut cursor = match head.value {
            Head::Hot { genesis, .. } => genesis,
            // TERM-v1 (API-v1 §4.4): the fenced final segment ends at `end`,
            // and its predecessors are walked exactly as from a hot genesis.
            Head::End {
                end,
                cause:
                    EndCause::Terminal {
                        last: Some(last), ..
                    },
                ..
            } => {
                let last = *last;
                self.inner.ends.lock().insert(last.id(), end);
                if last.id() == segment.id {
                    return Ok(Some(end));
                }
                last
            }
            _ => return Ok(None),
        };
        for _ in 0..64 {
            let (id, end, members) = match &cursor.predecessor {
                Predecessor::Segment {
                    id, end, members, ..
                } => (*id, *end, members.clone()),
                _ => return Ok(None),
            };
            self.inner.ends.lock().insert(id, end);
            if id == segment.id {
                return Ok(Some(end));
            }
            let mut next = None;
            for member in &members {
                if let Ok(SegReply::Described { genesis }) = self
                    .call(member.keeper, SegRequest::Describe { segment: id })
                    .await
                    && genesis.id() == id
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
        Ok(None)
    }

    /// Reads committed ciphertext records from keepers, verifies writer batch
    /// seals, fetches `K_S` from the key home (cached <= `L_key`), opens
    /// payloads, and returns plaintext records plus the ciphertext chain digest.
    pub async fn read(&self, segment: &SegmentRef, from: Lsn, max: usize) -> ReadResult<Page> {
        self.scoped(segment.db())?;
        let (committed, sealed) = match self.recorded_end(segment).await? {
            Some(end) => (end, true),
            None => {
                let query = self.query(segment).await?;
                if query.fenced {
                    match self.recorded_end(segment).await? {
                        Some(end) => (end, true),
                        None => {
                            if let Err(SegmentKeyError::Punctured) = self
                                .inner
                                .segment_keys
                                .get(&segment.genesis.db.pool, segment.id)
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
        let seg_key = self
            .inner
            .segment_keys
            .get(&segment.genesis.db.pool, segment.id)
            .await
            .map_err(segment_key_error)?;
        let page_max = max.min(logkeeper_proto::MAX_RECORDS as usize);
        let ask = page_max.max(logkeeper_contract::MAX_APPEND_RECORDS);
        let want = (committed.0 - from.0 + 1).min(ask as u64) as u32;
        let mut best: Vec<(Lsn, Record)> = Vec::new();
        let mut best_base_chain = chain_base(segment.id);
        let mut trimmed = None;
        for member in &segment.genesis.members {
            match self
                .call(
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
                    ..
                }) if records.first().map(|(at, _)| *at) == Some(from) => {
                    let mut records: Vec<(Lsn, Record)> = records
                        .into_iter()
                        .take_while(|(at, _)| *at <= committed)
                        .collect();
                    records.truncate(verified_prefix(segment, chain, &records, &seals));
                    records.truncate(page_max);
                    if records.len() > best.len() {
                        best = records;
                        best_base_chain = chain;
                    }
                    if best.len() == (want as usize).min(page_max) {
                        break;
                    }
                }
                Ok(SegReply::Refused(SegRefusal::Trimmed { base })) => trimmed = Some(base),
                _ => {}
            }
        }
        if best.is_empty() {
            return Err(match trimmed {
                Some(base) => Refusal::Trimmed { base },
                None => Refusal::Unreachable,
            });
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

    pub async fn feed(&self, db: &DbRef, from: Lsn, max: usize) -> ReadResult<Feed> {
        feed_via(self, db, from, max).await
    }
}

fn combine(states: &[SegState]) -> Query {
    let answer = |s: &SegState| law::Answer {
        fenced: s.fenced,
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

/// The prefix of ciphertext `records` (laid after `chain`) that a verified
/// writer batch seal covers.
fn verified_prefix(
    segment: &SegmentRef,
    chain: Digest32,
    records: &[(Lsn, Record)],
    seals: &[BatchSeal],
) -> usize {
    let Some(first) = records.first().map(|(at, _)| *at) else {
        return 0;
    };
    let mut chains = Vec::with_capacity(records.len());
    let mut current = chain;
    for (_, record) in records {
        current = chain_step(&current, record);
        chains.push(current);
    }
    seals
        .iter()
        .filter(|seal| {
            seal.last >= first
                && chains.get((seal.last.0 - first.0) as usize) == Some(&seal.chain)
                && seal_verifies(&segment.genesis, segment.id, seal)
        })
        .map(|seal| (seal.last.0 - first.0 + 1) as usize)
        .max()
        .unwrap_or(0)
}

impl Reads for Log {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        Box::pin(Log::head(self, db))
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>> {
        Box::pin(Log::fresh(self, db))
    }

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
}
