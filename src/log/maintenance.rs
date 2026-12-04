mod fence;

use std::collections::HashSet;
use std::sync::{Arc, Weak};
use std::time::Duration;

use logkeeper_contract::{
    BoxFuture, Checkpoint, DbRef, FenceCertificate, Head, Lsn, Maintenance, Predecessor, QUORUM,
    Refusal, SegmentId, SegmentRef, UnknownCause, WriteError, WriteResult, admit_drop,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};

use super::{Log, after_send, segment_key_error};

impl Log {
    /// Fences `segment` at a quorum and recovers its end. Idempotent: an
    /// outcome that reached no quorum after the fence was sent is
    /// `Unknown(Keepers)`; retry.
    pub async fn fence(&self, segment: &SegmentRef) -> WriteResult<FenceCertificate> {
        self.scoped(segment.db())?;
        if let Some(writer) = self.inner.writers.lock().get(&segment.id).and_then(Weak::upgrade) {
            writer.mark(Refusal::Fenced);
        }
        self.fence_recover(segment)
            .await
            .map(|recovered| recovered.certificate)
            .map_err(|e| after_send(e, UnknownCause::Keepers))
    }

    /// Writer only: reclaims a prefix of `segment` covered by a verified
    /// [`Checkpoint`], advancing the keepers' lowest retained position `base`
    /// up to `min(coverage.through, accepted) + 1`.
    /// Trims a covered prefix of `segment` (K6). Idempotent: a trim sent and
    /// acknowledged by no member is `Unknown(Keepers)`; retry.
    pub async fn trim(&self, segment: &SegmentRef, coverage: &Checkpoint) -> WriteResult<()> {
        self.scoped(segment.db())?;
        if segment.genesis.writer != self.key() {
            return Err(Refusal::NotWriter.into());
        }
        let db_matches = coverage.db == *segment.db();
        // A checkpoint through `u64::MAX` names no trimmable prefix (K6):
        // refused before it is verified.
        let verified = db_matches && coverage.through.0 < u64::MAX && {
            let roots = self.roots();
            coverage.verify(self.verifier(), roots.as_ref())?;
            true
        };
        let Some(through) = law::trim_through(db_matches, verified, coverage.through.0) else {
            return Err(Refusal::InvalidBasis.into());
        };
        let through = Lsn(through);
        // Never trim a keeper past what every member of the segment has
        // accepted: otherwise a lagging keeper at `m < through` cannot be
        // repaired if one of the two ahead keepers later loses its WAL.
        let mut safe_through = None;
        for attempt in 0..4u32 {
            let states = futures::future::join_all(segment.genesis.members.iter().map(|m| {
                self.call(
                    m.keeper,
                    SegRequest::Query {
                        segment: segment.id,
                    },
                )
            }))
            .await;
            let mut answered = Vec::with_capacity(segment.genesis.members.len());
            for reply in states {
                if let Ok(SegReply::State(state)) | Ok(SegReply::Fenced(state)) = reply {
                    answered.push(state.accepted);
                }
            }
            if answered.len() < QUORUM {
                // Only queries were sent: nothing was trimmed.
                return Err(Refusal::Unreachable.into());
            }
            if answered.len() < segment.genesis.members.len() {
                // One member is unreachable: defer trim rather than reclaiming
                // records it may still need for future tail repair.
                return Ok(());
            }
            let min_accepted = answered.into_iter().min().unwrap_or(Lsn(0));
            let bound = through.min(min_accepted);
            safe_through = Some(bound);
            if bound == through || attempt == 3 {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let through = match safe_through {
            Some(bound) if bound >= segment.genesis.base => bound,
            _ => return Ok(()),
        };
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Trim {
                    segment: segment.id,
                    through,
                },
            )
        }))
        .await;
        if replies.iter().any(|r| matches!(r, Ok(SegReply::State(_)))) {
            if let Some(writer) = self.inner.writers.lock().get(&segment.id).and_then(Weak::upgrade) {
                let mut state = writer.state.lock();
                let ends = Arc::make_mut(&mut state.ends);
                while ends.get(1).is_some_and(|(last, _)| *last <= through) {
                    ends.pop_front();
                }
            }
            Ok(())
        } else {
            Err(WriteError::unknown(UnknownCause::Keepers))
        }
    }

    /// Drops a fenced segment (`IDEAL.md` §0.1, §0.2): verifies `coverage`
    /// (`Checkpoint::verify` + `through >= E(S)` + fenced + not active head),
    /// deletes `K_S` from the key home, then asks keepers to drop bytes.
    pub async fn drop_segment(
        &self,
        segment: &SegmentRef,
        coverage: &Checkpoint,
    ) -> WriteResult<()> {
        self.scoped(segment.db())?;
        let roots = self.roots();
        admit_drop(self, segment, coverage, self.verifier(), roots.as_ref()).await?;
        // Cryptographic erasure first: delete K_S in the key home. Once the
        // delete is sent, an unreachable key home is an unknown outcome
        // (idempotent: a `K_S` tombstone is permanent; retry).
        self.inner
            .segment_keys
            .delete(segment.db(), segment.id)
            .await
            .map_err(|e| after_send(segment_key_error(e), UnknownCause::Keepers))?;
        // Hygiene: ask keepers to drop ciphertext bytes. `admit_drop` already
        // proved a quorum is fenced and `K_S` is now permanently deleted, so a
        // lagging minority keeper that missed the earlier fence gets fenced and
        // dropped as best-effort hygiene — never return `NotFenced` after `K_S`
        // is already gone (`IDEAL.md` §0.1).
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Drop {
                    segment: segment.id,
                },
            )
        }))
        .await;
        for (member, reply) in segment.genesis.members.iter().zip(replies) {
            if let Ok(SegReply::Refused(SegRefusal::NotFenced)) = reply {
                let _ = self
                    .call(
                        member.keeper,
                        SegRequest::Fence {
                            segment: segment.id,
                        },
                    )
                    .await;
                let _ = self
                    .call(
                        member.keeper,
                        SegRequest::Drop {
                            segment: segment.id,
                        },
                    )
                    .await;
            }
        }
        Ok(())
    }

    pub(super) fn record_orphan(&self, db: &DbRef, segment: SegmentId, base: Lsn) {
        self.inner
            .orphans
            .lock()
            .entry(db.clone())
            .or_default()
            .push((segment, base));
    }

    /// After a winning CAS installs `installed` for `db`, deletes orphaned
    /// `K_S` keys of `db` whose `base <= installed.genesis.base` and that are
    /// not in `installed`'s predecessor chain. Fails closed: any key whose
    /// delete fails stays recorded for retry on the next install.
    pub(super) async fn drop_orphans(&self, db: &DbRef, installed: &SegmentRef) {
        let candidates = match self.inner.orphans.lock().remove(db) {
            Some(list) if !list.is_empty() => list,
            _ => return,
        };
        let mut chain_ids = HashSet::new();
        chain_ids.insert(installed.id);
        let mut cursor = installed.clone();
        // If the predecessor walk cannot reach the origin (e.g. an intermediate
        // segment is temporarily unreachable or already dropped), fail closed
        // for any candidate below `walked_floor`: it might lie in the unwalked
        // tail of the head chain after an earlier ambiguous CAS.
        let mut walked_floor: Option<Lsn> = None;
        while let Predecessor::Segment { id, base, .. } = &cursor.genesis.predecessor {
            chain_ids.insert(*id);
            match self.predecessor(&cursor).await {
                Ok(Some(older)) => cursor = older,
                _ => {
                    walked_floor = Some(*base);
                    break;
                }
            }
        }
        let mut remaining = Vec::new();
        for (orphan_id, orphan_base) in candidates {
            let in_chain = chain_ids.contains(&orphan_id);
            if !in_chain && walked_floor.is_some_and(|floor| orphan_base < floor) {
                remaining.push((orphan_id, orphan_base));
                continue;
            }
            if !law::orphan_deletable(in_chain, orphan_base.0, installed.genesis.base.0) {
                // In the head chain (e.g. after an earlier ambiguous CAS):
                // NEVER delete its K_S, nor keep it as a candidate. Above the
                // installed base: keep it for a later install.
                if !in_chain {
                    remaining.push((orphan_id, orphan_base));
                }
                continue;
            }
            if self.inner.segment_keys.delete(db, orphan_id).await.is_err() {
                remaining.push((orphan_id, orphan_base));
            }
        }
        if !remaining.is_empty() {
            self.inner
                .orphans
                .lock()
                .entry(db.clone())
                .or_default()
                .extend(remaining);
        }
    }

    /// Drop path for an orphaned `K_S` of `db` after a later winning CAS
    /// installed segment `n`: verifies `orphan` is strictly not in the current
    /// head chain and `orphan.genesis.base <= current.genesis.base`, then
    /// deletes `K_S` (failing closed on key-home error).
    pub async fn drop_orphan_key(&self, orphan: &SegmentRef) -> WriteResult<()> {
        let db = orphan.db();
        self.scoped(db)?;
        let head = self.head(db).await?.ok_or(Refusal::NotFound)?;
        let Head::Hot { genesis, .. } = head.value else {
            return Err(Refusal::Needed {
                through: orphan.genesis.predecessor_end(),
            }.into());
        };
        let current = SegmentRef::new(genesis);
        if orphan.genesis.base > current.genesis.base {
            return Err(Refusal::Needed {
                through: orphan.genesis.predecessor_end(),
            }.into());
        }
        let mut cursor = current;
        loop {
            if cursor.id == orphan.id {
                return Err(Refusal::Needed {
                    through: orphan.genesis.predecessor_end(),
                }.into());
            }
            match &cursor.genesis.predecessor {
                Predecessor::Segment { id, .. } if *id == orphan.id => {
                    return Err(Refusal::Needed {
                        through: orphan.genesis.predecessor_end(),
                    }.into());
                }
                Predecessor::Segment { .. } => match self.predecessor(&cursor).await {
                    Ok(Some(older)) => cursor = older,
                    Ok(None) | Err(Refusal::NotFound) => break,
                    Err(e) => return Err(e.into()),
                },
                _ => break,
            }
        }
        // The delete was sent: an unreachable key home is an unknown outcome
        // (idempotent: retry).
        self.inner
            .segment_keys
            .delete(db, orphan.id)
            .await
            .map_err(|e| after_send(segment_key_error(e), UnknownCause::Keepers))
    }
}

impl Maintenance for Log {
    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>> {
        Box::pin(Log::fence(self, segment))
    }

    fn trim<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(Log::trim(self, segment, coverage))
    }

    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(Log::drop_segment(self, segment, coverage))
    }
}
