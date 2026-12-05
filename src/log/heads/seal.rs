use std::sync::Weak;

use logkeeper_contract::{
    Checkpoint, DbRef, DurablePoint, EMPTY_CHAIN, EndCause, Ending, Head, HeadRecord, HeadVersion,
    Lsn, NO_ROOT, Next, Predecessor, Refusal, RootBasis, Sealed, SegmentRef,
    Versioned, WriteResult, chain_fold_leaves, root_digest,
};
use logkeeper_law as law;

use crate::register::{Condition, Tag};

use super::super::{Log, random_nonce};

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
        self.scoped(db)?;
        let (mut current, mut tag) = self.read_head(db).await?.ok_or(Refusal::NotFound)?;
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
            let Ok(Some((now, now_tag))) = self.read_head(db).await else {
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
        // 4. The law over the unfenced head: an `End` head, and every refusal
        // that needs no `E`, before anything else.
        let head_shape = current.head.shape();
        let next_shape = next.shape(&current.head);
        let fold = match (&current.head, &next) {
            (Head::Cold { chain, .. }, Next::Reroot { leaves, .. }) => chain_fold_leaves(*chain, leaves),
            _ => EMPTY_CHAIN,
        };
        let mut transition = law::transition(head_shape, next_shape, law::Recovered::NotRun)
            .map_err(|refusal| Refusal::from_law(refusal, &observed, fold))?;
        // The inputs, before any fence.
        if let Next::End(ending) = &next {
            ending.check_metadata(db)?;
        }
        let given = match &next {
            Next::Hot {
                checkpoint: Some(cp),
            }
            | Next::End(Ending::Moved {
                checkpoint: Some(cp),
                ..
            })
            | Next::End(Ending::Lost {
                durable: Some(cp), ..
            }) => Some(cp),
            _ => None,
        };
        // `verify`'s fetched bytes become the `End.root` of `Moved` from Hot
        // and of `Lost` with `durable`.
        let mut fetched_root = None;
        if let Some(cp) = given {
            if !cp.db.same_database(db) {
                return Err(Refusal::InvalidBasis.into());
            }
            fetched_root = Some(cp.verify(self.verifier(), roots.as_ref())?.bytes);
        }
        if let Head::Cold { .. } = &current.head {
            current
                .head
                .check_basis(db, self.verifier(), Some(roots.as_ref()))?;
        }

        // 5. Fence a hot head, and the law again over what it recovered.
        let mut hot = None;
        let mut fenced = None;
        if let law::Transition::Fence = transition {
            let Head::Hot { genesis, .. } = &current.head else {
                return Err(Refusal::Corrupted.into());
            };
            let segment = SegmentRef::new(genesis.clone());
            if let Some(writer) = self.inner.writers.lock().get(&segment.id).and_then(Weak::upgrade) {
                writer.mark(Refusal::Fenced);
            }
            *sent = true;
            let recovered = match self.fence_recover(&segment).await {
                Ok(recovered) => Some(recovered),
                // No quorum answered the fence.
                Err(Refusal::Unreachable) => None,
                Err(error) => return Err(error.into()),
            };
            let (shape, compared) = match &recovered {
                Some(r) => (
                    law::Recovered::Fenced(law::Cut {
                        through: r.end.0,
                        chain: r.chain,
                    }),
                    r.chain,
                ),
                None => (law::Recovered::NoQuorum, EMPTY_CHAIN),
            };
            transition = law::transition(head_shape, next_shape, shape)
                .map_err(|refusal| Refusal::from_law(refusal, &observed, compared))?;
            hot = Some(segment);
            fenced = recovered;
        }

        // 6. Carry out the transition. Nothing below decides: a `next` that
        // does not fit the transition is a broken law, never a panic.
        let mut prepared = None;
        let value = match (transition, next) {
            (law::Transition::Install { base }, Next::Hot { checkpoint }) => {
                let (masking, predecessor) = match (&current.head, &hot, &fenced) {
                    (
                        Head::Cold {
                            root,
                            through,
                            chain,
                            basis,
                            last_masking,
                        },
                        _,
                        _,
                    ) => {
                        let predecessor = match basis {
                            RootBasis::Empty => Predecessor::Empty,
                            RootBasis::Checkpoint(cp) => Predecessor::Checkpoint(cp.clone()),
                            _ => Predecessor::Root {
                                digest: root_digest(root),
                                through: *through,
                                chain: *chain,
                                basis: basis.clone(),
                            },
                        };
                        (*last_masking, predecessor)
                    }
                    (Head::Hot { .. }, Some(segment), Some(r)) => (
                        r.masking,
                        Predecessor::Segment {
                            id: segment.id,
                            base: segment.genesis.base,
                            end: r.end,
                            members: segment.genesis.members.clone(),
                            chain: r.chain,
                            seal: r.seal.clone(),
                            fence: r.certificate.clone(),
                            checkpoint: checkpoint.map(Box::new),
                        },
                    ),
                    _ => return Err(Refusal::Corrupted.into()),
                };
                *sent = true;
                let (segment, signer, data_key) =
                    self.prepare(db, &current.feed_key, current.version, Lsn(base), predecessor, masking).await?;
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
            (
                law::Transition::Park { through },
                Next::Park {
                    root,
                    chain,
                    last_masking,
                    ..
                },
            ) => {
                let (Some(segment), Some(r)) = (&hot, &fenced) else {
                    return Err(Refusal::Corrupted.into());
                };
                let through = Lsn(through);
                let final_masking = last_masking.max(r.masking).min(through);
                let cp = Checkpoint::sealed(
                    segment,
                    r.end,
                    r.chain,
                    root_digest(&root),
                    final_masking,
                    r.certificate.clone(),
                );
                Head::Cold {
                    root,
                    through,
                    chain,
                    basis: RootBasis::Checkpoint(Box::new(cp)),
                    last_masking: final_masking,
                }
            }
            (
                law::Transition::Reroot { .. },
                Next::Reroot {
                    root,
                    through,
                    chain,
                    leaves,
                    last_masking,
                },
            ) => {
                let Head::Cold {
                    through: prev_through,
                    chain: prev_chain,
                    basis: prev_basis,
                    last_masking: prev_masking,
                    ..
                } = &current.head
                else {
                    return Err(Refusal::Corrupted.into());
                };
                let basis =
                    RootBasis::fold(*prev_through, *prev_chain, prev_basis, through, chain, leaves)?;
                Head::Cold {
                    root,
                    through,
                    chain,
                    basis,
                    last_masking: last_masking.max(*prev_masking).min(through),
                }
            }
            (
                law::Transition::End {
                    kind: law::EndKind::Moved,
                    ..
                },
                Next::End(Ending::Moved { to, checkpoint }),
            ) => match (&current.head, checkpoint) {
                (
                    Head::Cold {
                        root,
                        through,
                        chain,
                        basis,
                        last_masking,
                    },
                    None,
                ) => Head::End {
                    end: *through,
                    root: Some(root.clone()),
                    chain: *chain,
                    basis: basis.clone(),
                    cause: EndCause::Moved { to },
                    last_masking: *last_masking,
                },
                (Head::Hot { .. }, Some(cp)) => {
                    let (Some(segment), Some(r)) = (&hot, &fenced) else {
                        return Err(Refusal::Corrupted.into());
                    };
                    let masking = cp.last_masking.max(r.masking).min(r.end);
                    Head::End {
                        end: r.end,
                        root: fetched_root.take(),
                        chain: r.chain,
                        basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                            segment,
                            r.end,
                            r.chain,
                            cp.root,
                            masking,
                            r.certificate.clone(),
                        ))),
                        cause: EndCause::Moved { to },
                        last_masking: masking,
                    }
                }
                _ => return Err(Refusal::Corrupted.into()),
            },
            (
                law::Transition::End {
                    kind: law::EndKind::Terminal,
                    ..
                },
                Next::End(ending @ Ending::Terminal { .. }),
            ) | (
                law::Transition::End { kind: law::EndKind::Split, .. },
                Next::End(ending @ Ending::Split { .. }),
            ) => {
                let cause = |last: Option<&SegmentRef>| match ending {
                    Ending::Terminal { memo, .. } => Ok(EndCause::Terminal {
                        last: last.map(|segment| Box::new(segment.genesis.clone())),
                        memo,
                    }),
                    Ending::Split { successors, .. } => Ok(EndCause::Split { successors }),
                    _ => Err(Refusal::Corrupted),
                };
                match &current.head {
                    // TERM-v1 from Cold: exact on `through`; root and basis carry over.
                    Head::Cold {
                        root,
                        through,
                        chain,
                        basis,
                        last_masking,
                    } => Head::End {
                        end: *through,
                        root: Some(root.clone()),
                        chain: *chain,
                        basis: basis.clone(),
                        cause: cause(None)?,
                        last_masking: *last_masking,
                    },
                    // Closing a hot head records the quorum-fenced cut and
                    // checkpoint without a root.
                    Head::Hot { .. } => {
                        let (Some(segment), Some(r)) = (&hot, &fenced) else {
                            return Err(Refusal::Corrupted.into());
                        };
                        Head::End {
                            end: r.end,
                            root: None,
                            chain: r.chain,
                            basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                                segment,
                                r.end,
                                r.chain,
                                NO_ROOT,
                                r.masking,
                                r.certificate.clone(),
                            ))),
                            cause: cause(Some(segment))?,
                            last_masking: r.masking,
                        }
                    }
                    Head::End { .. } => return Err(Refusal::Corrupted.into()),
                }
            }
            (
                law::Transition::DeclareLoss,
                Next::End(Ending::Lost {
                    evidence,
                    durable,
                    successor,
                }),
            ) => {
                // Declared loss (Ruling 5): no fence quorum; the durable point
                // is `durable`, else the birth basis.
                let Some(segment) = &hot else {
                    return Err(Refusal::Corrupted.into());
                };
                let (point, end, chain, masking) = match durable {
                    Some(cp) => {
                        let (through, chain, masking) = (cp.through, cp.chain, cp.last_masking);
                        (DurablePoint::Checkpoint(Box::new(cp)), through, chain, masking)
                    }
                    None => self.birth_durable_point(segment).await?,
                };
                Head::End {
                    end,
                    root: fetched_root.take(),
                    chain,
                    basis: RootBasis::Lost {
                        durable: point,
                        evidence,
                    },
                    cause: EndCause::Lost { successor },
                    last_masking: masking,
                }
            }
            _ => return Err(Refusal::Corrupted.into()),
        };

        // 7. CAS from `expected`.
        let record = HeadRecord {
            db: db.clone(),
            feed_key: current.feed_key.clone(),
            version: HeadVersion(current.version.0.checked_add(1).ok_or(Refusal::Exhausted)?),
            nonce: random_nonce(),
            head: value,
            annex: current.annex.clone(),
        };
        let (outcome, cas_error) = match self.put_head(&record, Condition::Matches(tag)).await {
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
            if let Some(r) = &fenced {
                self.inner.ends.lock().insert(old.id, r.end);
            }
            // The old core stops; its handle, if alive, now refuses
            // `Definite(Fenced)` (it was marked before the fence).
            if let Some(writer) = self.inner.writers.lock().remove(&old.id).and_then(|w| w.upgrade()) {
                writer.stop.cancel();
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
