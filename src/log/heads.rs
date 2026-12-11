mod seal;
mod take_over;

use std::time::Duration;

use bytes::Bytes;
use logkeeper_contract::{
    Birth, BoxFuture, DbRef, DurablePoint, EMPTY_CHAIN, Head, HeadRecord,
    HeadSlot, HeadVersion, Heads, MAX_HEAD_ANNEX, Next, Refusal, RetireUnborn, RetireUnbornOutcome,
    Sealed, SegmentRef, UnknownCause, Versioned, WriteError, WriteResult,
};

use crate::{
    register::{Condition, RegisterError, Tag, head_key},
    seal_plan::{BirthLoss, BirthStep},
};

use super::{HeadAuthority, Log, after_send, random_nonce, register_error};

impl HeadAuthority {
    async fn write_head_record(
        &self,
        record: &HeadRecord,
        condition: Condition,
    ) -> Result<Tag, RegisterError> {
        self.registers
            .put_if(
                &head_key(&record.db),
                Bytes::from(record.bytes()),
                condition,
            )
            .await
    }

    async fn read_ambiguous_head(&self, db: &DbRef) -> WriteResult<HeadRecord> {
        for _ in 0..4 {
            match self.read_head(db).await {
                Ok(Some((current, _))) => return Ok(current),
                Err(retired @ Refusal::RetiredUnborn { .. }) => return Err(retired.into()),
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

    /// Publishes the initial cold head by a create-only register write.
    pub async fn birth(&self, db: &DbRef, birth: Birth) -> WriteResult<Versioned<Head>> {
        self.scoped_own(db)?;
        let (
            Versioned {
                value,
                version,
                annex,
            },
            feed_key,
        ) = birth.initial_head()?;
        let record = HeadRecord {
            db: db.clone(),
            feed_key,
            version,
            nonce: random_nonce(),
            annex,
            head: value,
        };
        let roots = self.roots.as_ref();
        record
            .head
            .check_basis(db, self.verifier.as_ref(), Some(roots))?;
        if self.put_head(&record, Condition::Absent).await? {
            Ok(record.into())
        } else {
            let _winner = self.read_head(db).await?;
            Err(Refusal::Exists.into())
        }
    }

    async fn retire_unborn(&self, order: RetireUnborn) -> WriteResult<RetireUnbornOutcome> {
        let db = &order.child;
        self.scoped_own(db)?;
        let receipt = order.receipt();
        match self
            .registers
            .put_if(&head_key(db), receipt.bytes().into(), Condition::Absent)
            .await
        {
            Ok(_) => Ok(RetireUnbornOutcome::RetiredUnborn(receipt)),
            Err(RegisterError::Lost | RegisterError::Ambiguous) => match self.read_slot(db).await {
                Ok(Some((HeadSlot::Head(record), _))) => Ok(RetireUnbornOutcome::Occupied(record)),
                Ok(Some((HeadSlot::RetiredUnborn(prior), _))) if prior == receipt => {
                    Ok(RetireUnbornOutcome::RetiredUnborn(prior))
                }
                Ok(Some((HeadSlot::RetiredUnborn(_), _))) => {
                    Err(Refusal::RetireUnbornConflict.into())
                }
                Ok(None) | Err(_) => Err(WriteError::unknown(UnknownCause::Register)),
            },
            Err(error) => Err(register_error(error).into()),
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

        self.scoped_own(db)?;
        let (mut current, tag) = self.read_head(db).await?.ok_or(Refusal::NotFound)?;
        match law::transition(
            current.head.shape(),
            law::NextShape::SetAnnex,
            law::Recovered::NotRun,
        ) {
            Ok(law::Transition::KeepHead) => {}
            Err(refusal) => {
                return Err(Refusal::from_law(refusal, &current.into(), EMPTY_CHAIN).into());
            }
            _ => return Err(Refusal::Corrupted.into()),
        }
        if current.version != expected {
            return Err(annex_conflict(current).into());
        }
        if annex.len() > MAX_HEAD_ANNEX {
            return Err(Refusal::TooLarge {
                max: MAX_HEAD_ANNEX,
            }
            .into());
        }

        current.version = HeadVersion(expected.0.checked_add(1).ok_or(Refusal::Exhausted)?);
        current.annex = annex;
        match self
            .write_head_record(&current, Condition::Matches(tag))
            .await
        {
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
}

impl Log {
    pub async fn birth(&self, db: &DbRef, birth: Birth) -> WriteResult<Versioned<Head>> {
        self.heads.birth(db, birth).await
    }

    pub async fn retire_unborn(&self, order: RetireUnborn) -> WriteResult<RetireUnbornOutcome> {
        self.heads.retire_unborn(order).await
    }

    pub async fn set_annex(
        &self,
        db: &DbRef,
        expected: HeadVersion,
        annex: Bytes,
    ) -> WriteResult<Versioned<Head>> {
        self.heads.set_annex(db, expected, annex).await
    }

    /// Walks predecessors of a lost segment to its durable point when no
    /// flush checkpoint was supplied: the first checkpoint it discovers
    /// (verified and its root fetched by `BirthLoss::finish`), else the
    /// birth basis (`Empty` or `Fork`, Ruling 5).
    async fn birth_durable_point(&self, segment: &SegmentRef) -> DurablePoint {
        let mut cursor = segment.genesis.clone();
        for _ in 0..BirthLoss::MAX_LOOKUPS {
            match BirthLoss::step(&cursor.predecessor) {
                BirthStep::Found(point) => return point,
                BirthStep::Fetch { id, members } => match self.genesis(id, members).await {
                    Ok(older) => cursor = older.genesis,
                    Err(_) => break,
                },
            }
        }
        DurablePoint::Empty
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
    pub async fn seal(&self, db: &DbRef, expected: HeadVersion, next: Next) -> WriteResult<Sealed> {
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
    fn birth<'a>(
        &'a self,
        db: &'a DbRef,
        birth: Birth,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(Log::birth(self, db, birth))
    }

    fn retire_unborn(
        &self,
        order: RetireUnborn,
    ) -> BoxFuture<'_, WriteResult<RetireUnbornOutcome>> {
        Box::pin(Log::retire_unborn(self, order))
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
