mod seal;

use std::time::Duration;

use bytes::Bytes;
use logkeeper_contract::{
    BoxFuture, DbRef, Digest32, DurablePoint, EMPTY_CHAIN, FeedKey, Head, HeadRecord, HeadVersion, Heads, KeyedHeads,
    Lsn, MAX_HEAD_ANNEX, Next, Predecessor, ReadResult, Refusal, RootBasis, Sealed, SegmentRef, UnknownCause,
    Versioned, WriteError, WriteResult, fork_chain,
};

use crate::register::{Condition, RegisterError, Tag, head_key};

use super::{Log, after_send, random_nonce, register_error};

impl Log {
    async fn write_head_record(
        &self,
        record: &HeadRecord,
        condition: Condition,
    ) -> Result<Tag, RegisterError> {
        self.inner
            .registers
            .put(&head_key(&record.db), Bytes::from(record.bytes()), condition)
            .await
    }

    async fn read_ambiguous_head(&self, db: &DbRef) -> WriteResult<HeadRecord> {
        for _ in 0..4 {
            match self.read_head(db).await {
                Ok(Some((current, _))) => return Ok(current),
                Err(Refusal::Busy) => tokio::time::sleep(Duration::from_millis(20)).await,
                Ok(None) | Err(_) => break,
            }
        }
        Err(WriteError::unknown(UnknownCause::Register))
    }

    /// Puts `record` under `condition`: `Ok(true)` if it landed, `Ok(false)`
    /// if another write won. A throttled or failed put is definite; an
    /// ambiguous one the nonce re-read cannot settle is `Unknown(Register)`.
    async fn put_head(&self, record: &HeadRecord, condition: Condition) -> WriteResult<bool> {
        match self.write_head_record(record, condition).await {
            Ok(_) => Ok(true),
            Err(RegisterError::Lost) => Ok(false),
            Err(RegisterError::Ambiguous) => {
                let current = self.read_ambiguous_head(&record.db).await?;
                if current.nonce == record.nonce {
                    // Annex writes preserve this nonce. The seal's own
                    // version still identifies the writer it installed.
                    Ok(true)
                } else if current.version >= record.version {
                    Ok(false)
                } else {
                    Err(WriteError::unknown(UnknownCause::Register))
                }
            }
            Err(error) => Err(register_error(error).into()),
        }
    }

    /// Creates `head = Cold{root, through: 0, basis: Empty}` create-only.
    pub async fn create(&self, db: &DbRef, root: Bytes) -> WriteResult<Versioned<Head>> {
        self.adopt(
            db,
            root,
            Lsn(0),
            EMPTY_CHAIN,
            RootBasis::Empty,
            Lsn(0),
            HeadVersion(0),
        )
        .await
    }

    /// Creates `head = Cold{root, through, chain, basis, last_masking}`
    /// create-only (pool-move successor or fork child).
    #[allow(clippy::too_many_arguments)]
    pub async fn adopt(
        &self,
        db: &DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> WriteResult<Versioned<Head>> {
        self.adopt_with_feed_key(db, FeedKey::for_database(db.db), root, through, chain, basis, last_masking, after).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn adopt_keyed(
        &self,
        db: &DbRef,
        feed_key: FeedKey,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> WriteResult<Versioned<Head>> {
        self.scoped(db)?;
        let record = HeadRecord {
            db: db.clone(),
            feed_key,
            version: HeadVersion(after.0.checked_add(1).ok_or(Refusal::Corrupted)?),
            nonce: random_nonce(),
            annex: Bytes::new(),
            head: Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking: last_masking.min(through),
            },
        };
        let roots = self.roots();
        record
            .head
            .check_basis(db, self.verifier(), Some(roots.as_ref()))?;
        if self.put_head(&record, Condition::Absent).await? {
            Ok(record.into())
        } else {
            Err(Refusal::Exists.into())
        }
    }

    /// Compare-and-set the host-owned annex of an open head.
    pub async fn set_annex(
        &self,
        db: &DbRef,
        expected: HeadVersion,
        annex: Bytes,
    ) -> WriteResult<Versioned<Head>> {
        use logkeeper_law as law;

        self.scoped(db)?;
        let (mut current, tag) = self.read_head(db).await?.ok_or(Refusal::NotFound)?;
        match law::transition(current.head.shape(), law::NextShape::SetAnnex, law::Recovered::NotRun) {
            Ok(law::Transition::KeepHead) => {}
            Err(refusal) => return Err(Refusal::from_law(refusal, &current.into(), EMPTY_CHAIN).into()),
            _ => return Err(Refusal::Corrupted.into()),
        }
        if current.version != expected {
            return Err(annex_conflict(current).into());
        }
        if annex.len() > MAX_HEAD_ANNEX {
            return Err(Refusal::TooLarge { max: MAX_HEAD_ANNEX }.into());
        }

        current.version = HeadVersion(expected.0.checked_add(1).ok_or(Refusal::Exhausted)?);
        current.annex = annex;
        match self.write_head_record(&current, Condition::Matches(tag)).await {
            Ok(_) => Ok(current.into()),
            Err(RegisterError::Lost) => {
                let (now, _) = self.read_head(db).await?.ok_or(Refusal::NotFound)?;
                Err(annex_conflict(now).into())
            }
            Err(RegisterError::Ambiguous) => {
                let now = self.read_ambiguous_head(db).await?;
                if now.version >= current.version && now.annex == current.annex {
                    Ok(now.into())
                } else {
                    Err(WriteError::unknown(UnknownCause::Register))
                }
            }
            Err(error) => Err(register_error(error).into()),
        }
    }

    /// Walks predecessors of a lost segment to determine its birth basis
    /// (`Empty` or `Fork`, Ruling 5) when no flush checkpoint was supplied.
    async fn birth_durable_point(&self, segment: &SegmentRef) -> ReadResult<(DurablePoint, Lsn, Digest32, Lsn)> {
        let mut cursor = segment.genesis.clone();
        for _ in 0..64 {
            match &cursor.predecessor {
                Predecessor::Empty => {
                    return Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)));
                }
                Predecessor::Checkpoint(cp) => {
                    return Ok((
                        DurablePoint::Checkpoint(cp.clone()),
                        cp.through,
                        cp.chain,
                        cp.last_masking,
                    ));
                }
                Predecessor::Root { basis, .. } => {
                    return match basis {
                        RootBasis::Empty => Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0))),
                        RootBasis::Fork { parent, cap } => Ok((
                            DurablePoint::Fork {
                                parent: parent.clone(),
                                cap: *cap,
                            },
                            *cap,
                            fork_chain(parent, *cap),
                            parent.last_masking.min(*cap),
                        )),
                        RootBasis::Checkpoint(cp) => Ok((
                            DurablePoint::Checkpoint(cp.clone()),
                            cp.through,
                            cp.chain,
                            cp.last_masking,
                        )),
                        RootBasis::Reroot { prev, .. } => Ok((
                            DurablePoint::Checkpoint(prev.clone()),
                            prev.through,
                            prev.chain,
                            prev.last_masking,
                        )),
                        RootBasis::Lost { durable, .. } => match durable {
                            DurablePoint::Empty => {
                                Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)))
                            }
                            DurablePoint::Fork { parent, cap } => Ok((
                                DurablePoint::Fork {
                                    parent: parent.clone(),
                                    cap: *cap,
                                },
                                *cap,
                                fork_chain(parent, *cap),
                                parent.last_masking.min(*cap),
                            )),
                            DurablePoint::Checkpoint(cp) => Ok((
                                DurablePoint::Checkpoint(cp.clone()),
                                cp.through,
                                cp.chain,
                                cp.last_masking,
                            )),
                        },
                    };
                }
                Predecessor::Segment {
                    checkpoint: Some(cp),
                    ..
                } => {
                    return Ok((
                        DurablePoint::Checkpoint(cp.clone()),
                        cp.through,
                        cp.chain,
                        cp.last_masking,
                    ));
                }
                Predecessor::Segment { id, members, .. } => {
                    match self.genesis(*id, members).await {
                        Ok(older) => cursor = older.genesis,
                        Err(_) => {
                            // Unreachable older segment with no checkpoint provided:
                            // declared loss is never refused for being unrooted (Ruling 5).
                            return Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)));
                        }
                    }
                }
            }
        }
        Ok((DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0)))
    }

    /// Changes the head's lifecycle state (`IDEAL.md` §0.2; API-v1 §4.1).
    /// `law::transition` decides; this only carries out its effect:
    ///
    /// 1. scope; 2. read the head; 3. version (`Ended` for an observed split,
    ///    `HeadMoved` for other stale versions);
    /// 4. the law over the unfenced head (`Ended`, and every refusal that
    ///    needs no `E`, before any fence), then the ending metadata,
    ///    every given checkpoint (`same_database`, `Checkpoint::verify`), a
    ///    cold head's basis;
    /// 5. fence and recover a hot head (`NoQuorum` when no quorum answers),
    ///    and the law again over what it recovered;
    /// 6. carry out the transition (prepare and admit a segment, or build
    ///    the cold or ended head) and CAS it from `expected`.
    pub async fn seal(
        &self,
        db: &DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> WriteResult<Sealed> {
        // Once a fence or genesis request left this process, an
        // `Unreachable` is no longer definite (API-v1 §5.1, the design
        // partner's condition on `Unreachable`).
        let mut sent = false;
        let result = self.seal_steps(db, expected, None, next, &mut sent).await;
        if sent {
            result.map_err(|error| after_send(error, UnknownCause::Keepers))
        } else {
            result
        }
    }
}

impl Heads for Log {
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(Log::create(self, db, root))
    }

    fn adopt<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(Log::adopt(
            self,
            db,
            root,
            through,
            chain,
            basis,
            last_masking,
            after,
        ))
    }

    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, WriteResult<Sealed>> {
        Box::pin(Log::seal(self, db, expected, next))
    }

    fn set_annex<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        annex: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(Log::set_annex(self, db, expected, annex))
    }
}

fn annex_conflict(record: HeadRecord) -> Refusal {
    let ended = matches!(record.head, Head::End { .. });
    let current = Box::new(record.into());
    if ended {
        Refusal::Ended { current }
    } else {
        Refusal::HeadMoved { current }
    }
}

impl KeyedHeads for Log {
    fn adopt_with_feed_key<'a>(
        &'a self,
        db: &'a DbRef,
        feed_key: FeedKey,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(self.adopt_keyed(db, feed_key, root, through, chain, basis, last_masking, after))
    }
}
