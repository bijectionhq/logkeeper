mod fence;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use logkeeper_contract::{
    BoxFuture, Checkpoint, CheckpointEvidence, DbRef, DurablePoint, FenceCertificate, Head,
    HeadVersion, ListedSegmentKey, Lsn, Maintenance, Predecessor, QUORUM, Refusal, RootBasis,
    SegmentId, SegmentRef, UnknownCause, WriteError, WriteResult, admit_drop,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};

use super::{Log, after_send, segment_key_error};

impl Log {
    /// Fences `segment` at a quorum and recovers its end. A settled split
    /// returns `Ended` before sending. Otherwise the fence is idempotent and
    /// a sent fence without a quorum returns `Unknown(Keepers)`.
    pub async fn fence(&self, segment: &SegmentRef) -> WriteResult<FenceCertificate> {
        self.check_split_open(segment.db()).await?;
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
                while ends.get(1).is_some_and(|end| end.last <= through) {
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
        admit_drop(self, self, segment, coverage, self.verifier(), roots.as_ref()).await?;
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

    /// After a winning CAS from head version `expected` installed `installed`
    /// for `db` (so the head is now at `expected + 1`), deletes the orphaned
    /// `K_S` of `db` (KS-ORPHAN-v1, SCALE-v1 S4).
    ///
    /// Candidates come from listing `db`'s own key prefix
    /// (`keys/<domain>/db/<db>/seg/`), so keys left by a crashed or restarted
    /// process are found too; the in-process records only add a base check.
    /// A listing alone never licenses a delete: a key is deleted only if
    /// [`law::listed_orphan_deletable`] holds — no head, root or checkpoint
    /// reached from `installed` names it, its envelope records the version
    /// its CAS expected and that version is below the head, and it is at or
    /// above the version floor of a chain walk that stopped early — and, where
    /// this process recorded its base, [`law::orphan_deletable`] holds too.
    /// Fails closed: a failed listing deletes nothing, and a key whose delete
    /// fails stays for the next winning CAS.
    pub(super) async fn drop_orphans(&self, db: &DbRef, installed: &SegmentRef, expected: HeadVersion) {
        let recorded: HashMap<SegmentId, Lsn> = self
            .inner
            .orphans
            .lock()
            .remove(db)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let listed = match self.inner.segment_keys.list(db).await {
            Ok(listed) => listed,
            Err(_) => {
                self.keep_orphans(db, recorded.into_iter().collect());
                return;
            }
        };
        let head = expected.0.saturating_add(1);
        // Nothing listed could pass the version test: no chain walk needed.
        let maybe = |key: &ListedSegmentKey| {
            key.segment != installed.id && key.expected.is_some_and(|v| v.0 < head)
        };
        if !listed.iter().any(maybe) {
            let live: HashSet<SegmentId> = listed.iter().map(|key| key.segment).collect();
            self.keep_orphans(
                db,
                recorded.into_iter().filter(|(id, _)| live.contains(id)).collect(),
            );
            return;
        }
        // Every segment a head, root or checkpoint reached from `installed`
        // names: the walked chain and the checkpoints it carries.
        let mut named = HashSet::new();
        named.insert(installed.id);
        // The segments the walk itself reached, newest first.
        let mut walked = vec![installed.id];
        let mut cursor = installed.clone();
        let complete = loop {
            name_checkpoints(&cursor.genesis.predecessor, &mut named);
            match &cursor.genesis.predecessor {
                Predecessor::Empty => break true,
                Predecessor::Segment { id, .. } => {
                    named.insert(*id);
                    walked.push(*id);
                    match self.predecessor(&cursor).await {
                        Ok(Some(older)) => cursor = older,
                        // Unreachable or dropped: the rest is not walked.
                        _ => break false,
                    }
                }
                // Woken from a parked or re-rooted head: the chain below the
                // checkpoint or root is not walked.
                Predecessor::Checkpoint(_) | Predecessor::Root { .. } => break false,
            }
        };
        // Where the walk stopped early, every unwalked chain segment was
        // installed before any walked one, so its CAS expected less than any
        // walked segment's: the lowest such version known (the installed
        // segment's at worst) is the floor. Checkpoint-named segments do not
        // set it: a declared loss's durable checkpoint may name a segment
        // older than unwalked chain segments.
        let expected_of: HashMap<SegmentId, HeadVersion> = listed
            .iter()
            .filter_map(|key| key.expected.map(|v| (key.segment, v)))
            .collect();
        let floor = (!complete).then(|| {
            walked
                .iter()
                .filter_map(|id| expected_of.get(id).map(|v| v.0))
                .chain(std::iter::once(expected.0))
                .min()
                .unwrap_or(expected.0)
        });
        let mut remaining = Vec::new();
        for key in listed {
            if key.segment == installed.id {
                continue;
            }
            let deletable = law::listed_orphan_deletable(
                named.contains(&key.segment),
                key.expected.is_some(),
                key.expected.map_or(0, |v| v.0),
                head,
                floor.is_some(),
                floor.unwrap_or(0),
            ) && recorded.get(&key.segment).is_none_or(|base| {
                law::orphan_deletable(false, base.0, installed.genesis.base.0)
            });
            if !deletable {
                // A named key is never a candidate again; any other is kept
                // for a later install.
                if !named.contains(&key.segment)
                    && let Some(base) = recorded.get(&key.segment)
                {
                    remaining.push((key.segment, *base));
                }
                continue;
            }
            if self.inner.segment_keys.delete(db, key.segment).await.is_err()
                && let Some(base) = recorded.get(&key.segment)
            {
                remaining.push((key.segment, *base));
            }
        }
        self.keep_orphans(db, remaining);
    }

    /// Puts `orphans` back among `db`'s in-process orphan records.
    fn keep_orphans(&self, db: &DbRef, orphans: Vec<(SegmentId, Lsn)>) {
        if !orphans.is_empty() {
            self.inner
                .orphans
                .lock()
                .entry(db.clone())
                .or_default()
                .extend(orphans);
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

/// Adds to `named` every segment a checkpoint carried by `predecessor` names:
/// a park's or wake's checkpoint, a handover checkpoint, and the checkpoints
/// of a root's basis (KS-ORPHAN-v1: no root or checkpoint may name a deleted
/// orphan).
fn name_checkpoints(predecessor: &Predecessor, named: &mut HashSet<SegmentId>) {
    match predecessor {
        Predecessor::Empty => {}
        Predecessor::Checkpoint(cp) => name_checkpoint(cp, named),
        Predecessor::Segment { checkpoint, .. } => {
            if let Some(cp) = checkpoint {
                name_checkpoint(cp, named);
            }
        }
        Predecessor::Root { basis, .. } => match basis {
            RootBasis::Empty => {}
            RootBasis::Checkpoint(cp) => name_checkpoint(cp, named),
            RootBasis::Fork { parent, .. } => name_checkpoint(parent, named),
            RootBasis::Reroot { prev, .. } => name_checkpoint(prev, named),
            RootBasis::Lost { durable, .. } => match durable {
                DurablePoint::Empty => {}
                DurablePoint::Fork { parent, .. } => name_checkpoint(parent, named),
                DurablePoint::Checkpoint(cp) => name_checkpoint(cp, named),
            },
        },
    }
}

fn name_checkpoint(cp: &Checkpoint, named: &mut HashSet<SegmentId>) {
    match &cp.evidence {
        CheckpointEvidence::Committed { genesis, .. } | CheckpointEvidence::Sealed { genesis, .. } => {
            named.insert(genesis.id());
        }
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
