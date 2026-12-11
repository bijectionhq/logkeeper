mod fence;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use logkeeper_contract::{
    BoxFuture, Checkpoint, CheckpointEvidence, DbRef, DurablePoint, EndCause, FenceCertificate, Head,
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
        self.heads.check_split_open(segment.db()).await?;
        if let Some(writer) = self.segments.local.lock().writer(segment.id) {
            writer.mark(Refusal::Fenced);
        }
        self.segments
            .fence_recover(segment)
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
        self.scoped_own(segment.db())?;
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
                if let Ok(SegReply::State(state)) = reply {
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
            if let Some(writer) = self.segments.local.lock().writer(segment.id) {
                writer.trim_ends(through);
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
        self.scoped_segment(segment)?;
        let roots = self.roots();
        admit_drop(
            self,
            self,
            segment,
            coverage,
            self.verifier(),
            roots.as_ref(),
        )
        .await?;
        // Cryptographic erasure first: delete K_S in the key home. Once the
        // delete is sent, an unreachable key home is an unknown outcome
        // (idempotent: a `K_S` tombstone is permanent; retry).
        self.segments
            .segment_keys
            .delete(segment.db(), segment.id)
            .await
            .map_err(|e| after_send(segment_key_error(e), UnknownCause::Keepers))?;
        self.segments.local.lock().forget_end(segment.id);
        // Hygiene: ask keepers to drop ciphertext bytes. `admit_drop` already
        // proved a quorum is fenced and `K_S` is now permanently deleted, so a
        // lagging minority keeper that missed the earlier fence gets fenced and
        // dropped as best-effort hygiene — never return `NotFenced` after `K_S`
        // is already gone (`IDEAL.md` §0.1).
        futures::future::join_all(segment.genesis.members.iter().map(|member| async {
            let segment = segment.id;
            let keeper = member.keeper;
            let mut outcome = self.call(keeper, SegRequest::Drop { segment }).await;
            if matches!(outcome, Ok(SegReply::Refused(SegRefusal::NotFenced))) {
                match self.call(keeper, SegRequest::Fence { segment }).await {
                    Ok(SegReply::State(state)) if state.is_fenced() => {
                        outcome = self.call(keeper, SegRequest::Drop { segment }).await;
                    }
                    Ok(SegReply::Refused(SegRefusal::NotFound)) => return,
                    failure => {
                        eprintln!(
                            "logkeeper: post-erasure fence of {segment:?} at {keeper:?}: {failure:?}"
                        );
                        return;
                    }
                }
            }
            match outcome {
                Ok(SegReply::State(state)) if state.is_fenced() => {}
                Ok(SegReply::Refused(SegRefusal::NotFound)) => {}
                failure => eprintln!(
                    "logkeeper: post-erasure drop of {segment:?} at {keeper:?}: {failure:?}"
                ),
            }
        }))
        .await;
        Ok(())
    }

    pub(super) fn record_orphan(&self, db: &DbRef, segment: SegmentId, base: Lsn) {
        self.segments.local.lock().orphan(db, segment, base);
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
    pub(super) async fn drop_orphans(
        &self,
        db: &DbRef,
        installed: &SegmentRef,
        expected: HeadVersion,
    ) {
        let Ok(listed) = self.segments.segment_keys.list(db.db).await else {
            return;
        };
        let head = expected.0.saturating_add(1);
        // Nothing listed could pass the version test: no chain walk needed.
        let maybe = |key: &ListedSegmentKey| {
            key.segment != installed.id && key.expected.0 < head
        };
        if !listed.iter().any(maybe) {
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
            .map(|key| (key.segment, key.expected))
            .collect();
        let floor = (!complete).then(|| {
            walked
                .iter()
                .filter_map(|id| expected_of.get(id).map(|v| v.0))
                .chain(std::iter::once(expected.0))
                .min()
                .unwrap_or(expected.0)
        });
        for key in listed {
            if named.contains(&key.segment) {
                self.segments.local.lock().forget_orphan(db, key.segment);
                continue;
            }
            let recorded = self.segments.local.lock().orphan_base(db, key.segment);
            let deletable = law::listed_orphan_deletable(
                false,
                key.expected.0,
                head,
                floor.is_some(),
                floor.unwrap_or(0),
            ) && recorded
                .is_none_or(|base| law::orphan_deletable(false, base.0, installed.genesis.base.0));
            if deletable
                && self
                    .segments
                    .segment_keys
                    .delete(db, key.segment)
                    .await
                    .is_ok()
            {
                self.segments.local.lock().forget_orphan(db, key.segment);
            }
        }
    }

    /// Drop path for an orphaned `K_S` of `db` after a later winning CAS
    /// installed segment `n`: verifies `orphan` is strictly not in the current
    /// head chain and `orphan.genesis.base <= current.genesis.base`, then
    /// deletes `K_S` (failing closed on key-home error). R88: when `db`'s head
    /// ended in a `Moved` edge of the same database, the current head chain is
    /// the one at the edge's target pool, so a moved predecessor's key is never
    /// an orphan.
    pub async fn drop_orphan_key(&self, orphan: &SegmentRef) -> WriteResult<()> {
        let db = orphan.db();
        self.scoped_segment(orphan)?;
        let mut head = self.head(db).await?.ok_or(Refusal::NotFound)?;
        let moved_to = match &head.value {
            Head::End {
                cause: EndCause::Moved { to, .. },
                ..
            } if to.1 == db.db => Some(DbRef {
                cell: db.cell.clone(),
                pool: to.0.clone(),
                db: to.1,
            }),
            _ => None,
        };
        if let Some(target) = moved_to {
            head = self.head(&target).await?.ok_or(Refusal::Needed {
                through: orphan.genesis.predecessor_end(),
            })?;
        }
        let Head::Hot { genesis, .. } = head.value else {
            return Err(Refusal::Needed {
                through: orphan.genesis.predecessor_end(),
            }
            .into());
        };
        let current = SegmentRef::new(genesis);
        if orphan.genesis.base > current.genesis.base {
            return Err(Refusal::Needed {
                through: orphan.genesis.predecessor_end(),
            }
            .into());
        }
        let mut cursor = current;
        loop {
            // KS-ORPHAN-v1: no head, root or checkpoint the chain reaches may
            // name a deleted key; a moved or parked predecessor is named by the
            // checkpoint its successor woke from.
            let mut named = HashSet::new();
            name_checkpoints(&cursor.genesis.predecessor, &mut named);
            if cursor.id == orphan.id || named.contains(&orphan.id) {
                return Err(Refusal::Needed {
                    through: orphan.genesis.predecessor_end(),
                }
                .into());
            }
            match &cursor.genesis.predecessor {
                Predecessor::Segment { id, .. } if *id == orphan.id => {
                    return Err(Refusal::Needed {
                        through: orphan.genesis.predecessor_end(),
                    }
                    .into());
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
        self.segments
            .segment_keys
            .delete(db, orphan.id)
            .await
            .map_err(|e| after_send(segment_key_error(e), UnknownCause::Keepers))?;
        self.segments.local.lock().forget_orphan(db, orphan.id);
        Ok(())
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
        CheckpointEvidence::Committed { genesis, .. }
        | CheckpointEvidence::Sealed { genesis, .. } => {
            named.insert(genesis.id());
        }
    }
}

impl Maintenance for Log {
    fn fence<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, WriteResult<FenceCertificate>> {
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
