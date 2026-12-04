mod seal;

use std::time::Duration;

use bytes::Bytes;
use logkeeper_contract::{
    BoxFuture, DbRef, Digest32, DurablePoint, EMPTY_CHAIN, FeedKey, Head, HeadRecord, HeadVersion, Heads, KeyedHeads,
    Lsn, Next, Predecessor, ReadResult, Refusal, RootBasis, Sealed, SegmentRef, UnknownCause,
    Versioned, WriteError, WriteResult, fork_chain,
};

use crate::register::{Condition, RegisterError, head_key};

use super::{Log, after_send, random_nonce, register_error};

impl Log {
    /// Puts `record` under `condition`: `Ok(true)` if it landed, `Ok(false)`
    /// if another write won. A throttled or failed put is definite; an
    /// ambiguous one the nonce re-read cannot settle is `Unknown(Register)`.
    async fn put_head(&self, record: &HeadRecord, condition: Condition) -> WriteResult<bool> {
        let key = head_key(&record.db);
        match self
            .inner
            .registers
            .put(&key, Bytes::from(record.bytes()), condition)
            .await
        {
            Ok(_) => Ok(true),
            Err(RegisterError::Lost) => Ok(false),
            Err(RegisterError::Ambiguous) => {
                for _ in 0..4 {
                    match self.read_head(&record.db).await {
                        Ok(Some((current, _))) => {
                            return if current.nonce == record.nonce {
                                Ok(true)
                            } else if current.version >= record.version {
                                Ok(false)
                            } else {
                                Err(WriteError::unknown(UnknownCause::Register))
                            };
                        }
                        Err(Refusal::Busy) => tokio::time::sleep(Duration::from_millis(20)).await,
                        Ok(None) | Err(_) => return Err(WriteError::unknown(UnknownCause::Register)),
                    }
                }
                Err(WriteError::unknown(UnknownCause::Register))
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
            Ok(Versioned {
                value: record.head,
                version: record.version,
            })
        } else {
            Err(Refusal::Exists.into())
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

    /// The only authority act (`IDEAL.md` §0.2, Rulings 1-5; API-v1 §4.1).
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
        let result = self.seal_steps(db, expected, next, &mut sent).await;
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
