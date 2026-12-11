use logkeeper_contract::{
    DbRef, Head, HeadRecord, HeadVersion, Next, Refusal, Sealed, Versioned, WriteResult,
};
use logkeeper_law as law;

use crate::{
    register::{Condition, Tag},
    seal_plan::{FenceOutcome, Planned, Recovered, check_planned, check_seal_inputs, successor},
};

use super::super::{Log, local::writer_epoch, random_nonce};

impl Log {
    /// [`Self::seal`]'s steps; sets `sent` before the first keeper request.
    pub(in crate::log) async fn seal_steps(
        &self,
        db: &DbRef,
        expected: HeadVersion,
        previous: Option<&Head>,
        next: Next,
        sent: &mut bool,
    ) -> WriteResult<Sealed> {
        // R88: the own pool seals anything the law admits; another pool of
        // the same storage domain only ends a head (`foreign_ending`).
        let foreign = db.pool != self.heads.pool;
        if foreign {
            self.heads.foreign_ending(db, &next)?;
        } else {
            self.scoped_own(db)?;
        }
        let (mut current, mut tag) = self.heads.read_head(db).await?.ok_or(Refusal::NotFound)?;
        if foreign {
            self.heads.scoped_foreign_head(&current)?;
        }
        self.heads.live_move(db, &current.head, &next)?;
        // A writer's reseal already read its head. Accept an annex-only
        // update between that observation and this one.
        let annex_only = current.version > expected
            && previous.is_some_and(|head| head == &current.head);
        if current.version != expected
            && !annex_only
            && current.head.end_kind() != Some(law::EndKind::Split)
        {
            return Err(seal_conflict(current).into());
        }
        loop {
            if let Some(sealed) = self.seal_attempt(db, &current, tag, next.clone(), sent).await? {
                return Ok(sealed);
            }
            let Ok(Some((now, now_tag))) = self.heads.read_head(db).await else {
                return Err(seal_conflict(current).into());
            };
            if now.version <= current.version || now.nonce != current.nonce || now.head != current.head {
                return Err(seal_conflict(now).into());
            }
            // Retry from the newer annex and tag. Any newly prepared key
            // records the exact version expected by this attempt.
            current = now;
            tag = now_tag;
        }
    }

    /// Returns `None` if the register CAS lost and the caller must re-read.
    async fn seal_attempt(
        &self,
        db: &DbRef,
        current: &HeadRecord,
        tag: Tag,
        next: Next,
        sent: &mut bool,
    ) -> WriteResult<Option<Sealed>> {
        let roots = self.roots();
        let observed = Versioned {
            value: current.head.clone(),
            version: current.version,
            annex: current.annex.clone(),
        };
        let fetched_root = check_seal_inputs(db, &observed, &next, self.verifier(), roots.as_ref())?;
        let initial = successor(&observed, next.clone(), Recovered::NotRun, fetched_root.clone())?;
        let (plan, hot, fenced_end) = match initial {
            Planned::Fence(segment) => {
                if let Some(writer) = self.segments.local.lock().writer(segment.id) {
                    writer.mark(Refusal::Fenced);
                }
                *sent = true;
                let (outcome, end) = match self.segments.fence_recover(&segment).await {
                    Ok(recovered) => {
                        let end = recovered.cut.through;
                        (FenceOutcome::Fenced(Box::new(recovered)), Some(end))
                    }
                    Err(Refusal::Unreachable) => (FenceOutcome::NoQuorum, None),
                    Err(error) => return Err(error.into()),
                };
                let plan = successor(&observed, next, Recovered::Ran(outcome), fetched_root)?;
                (plan, Some(segment), end)
            }
            plan => (plan, None, None),
        };

        let mut prepared = None;
        let value = match plan {
            Planned::Commit(head) => head,
            Planned::FindBirth { segment, loss } => {
                let durable = self.birth_durable_point(&segment).await;
                loss.finish(db, durable, self.verifier(), roots.as_ref())
            }
            Planned::Install { base, predecessor, masking } => {
                *sent = true;
                let (segment, signer, data_key) = self
                    .prepare(db, &current.feed_key, current.version, base, *predecessor, masking)
                    .await?;
                if let Some(old) = &hot
                    && let Err(error) = self.admit(&segment.genesis, old).await
                {
                    self.record_orphan(db, segment.id, segment.genesis.base);
                    self.fence_unused(&segment).await;
                    return Err(error.into());
                }
                prepared = Some((segment.clone(), signer, data_key));
                Head::hot(segment.genesis.clone())
            }
            Planned::Fence(_) => return Err(Refusal::Corrupted.into()),
        };
        // A head that fails its own basis check is refused, never committed.
        // Only an `Install` prepared a segment, and its `Hot` head always passes.
        check_planned(db, &value, self.verifier())?;

        // 7. CAS from `expected`.
        let record = HeadRecord {
            db: db.clone(),
            feed_key: current.feed_key.clone(),
            version: HeadVersion(current.version.0.checked_add(1).ok_or(Refusal::Exhausted)?),
            nonce: random_nonce(),
            head: value,
            annex: current.annex.clone(),
        };
        let (outcome, cas_error) = match self.heads.put_head(&record, Condition::Matches(tag)).await {
            Ok(true) => (law::CasOutcome::Won, None),
            Ok(false) => (law::CasOutcome::Lost, None),
            Err(error) => (law::CasOutcome::Ambiguous, Some(error)),
        };
        // K_S is NEVER deleted on the genesis path: a lost or ambiguous CAS
        // records it as an orphan candidate, deleted only after a later
        // winning CAS; an ambiguous CAS (the register may have accepted
        // `record`) does not fence the segment either. Only an `Install`
        // prepares a segment, so no other transition sweeps anything
        // (a terminal seal disposes of nothing, API-v1 §4.6).
        let after = law::after_cas(outcome);
        if let Some((segment, _, _)) = &prepared {
            if after.record_orphan {
                self.record_orphan(db, segment.id, segment.genesis.base);
            }
            if after.fence_unused {
                self.fence_unused(segment).await;
            }
        }
        if let Some(error) = cas_error {
            return Err(error);
        }
        let won = after.install;
        if !won {
            return Ok(None);
        }
        // 8. After a won CAS over a hot head, its recovered end is recorded and
        // a writer this process held for it stops.
        let mut old_writer = None;
        if let Some(old) = &hot {
            // The old core stops; its handle, if alive, now refuses
            // `Definite(Fenced)` (it was marked before the fence).
            if let Some(writer) = self.segments.local.lock().settle(writer_epoch(&record.head), old.id, fenced_end) {
                writer.halt();
                old_writer = Some(writer);
            }
        }
        let head = record.into();
        if let Some((segment, signer, data_key)) = prepared
            && law::installs(true, won)
        {
            let installed = segment.clone();
            let predecessors = self
                .sealed_predecessors(&installed, hot.as_ref(), old_writer.as_deref())
                .await;
            let writer = self.install(segment, signer, data_key, predecessors);
            // Winning CAS for `installed`: the orphaned K_S of `db` that
            // KS-ORPHAN-v1 decides (listed from `db`'s prefix, outside the
            // chain, their CAS decided below the new head) are deleted.
            if after.delete_orphans {
                self.drop_orphans(db, &installed, current.version).await;
            }
            return Ok(Some(Sealed::Hot {
                head,
                writer: Box::new(writer),
            }));
        }
        Ok(Some(Sealed::Settled(head)))
    }
}

fn seal_conflict(record: HeadRecord) -> Refusal {
    let split = record.head.end_kind() == Some(law::EndKind::Split);
    let current = Box::new(record.into());
    if split {
        Refusal::Ended { current }
    } else {
        Refusal::HeadMoved { current }
    }
}
