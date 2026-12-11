//! R88 live cross-pool takeover: a node of pool `q` takes a database's hot
//! log from pool `p` of the same storage domain without a flush.
//!
//! 1. End `head/p` at `v + 1` by a live move (`Ending::Moved` without a
//!    checkpoint, to `(q, db)`): `seal` fences the hot segment `S` at a quorum
//!    (a non-writer waits out `q` of silence), repairs the minority and CASes
//!    `End { cause: Moved { to, last: S } }` from `v`. From then on the old
//!    writer's appends are refused `Fenced` and its CAS on `head/p` loses.
//! 2. Adopt: re-fence `S` (already fenced: the same `E` and chain), prepare
//!    `S'` in `(q, db)` with `base = E + 1` and `predecessor = Segment { S, ..,
//!    fence }`, its `K_S'` under pool `q`'s KEK expecting `v + 1`
//!    (KS-ORPHAN-v1), and create `head/q` if absent at `v + 2`, `Hot { S' }`.
//!
//! Every step is keyed by `head/p`'s `End`: after a crash between them, any
//! node of `q` completes the adoption from it. Two racing adopters create one
//! `head/q`; the loser's `S'` is fenced unused and its `K_S'` recorded as an
//! orphan. The epoch rises strictly across pools: `v` < `v + 1` < `v + 2`.

use logkeeper_contract::{
    DbRef, EndCause, Ending, Head, HeadRecord, HeadVersion, Lsn, Next, Predecessor, Refusal,
    Sealed, SegmentRef, UnknownCause, Versioned, WriteError, WriteResult,
};
use logkeeper_law as law;

use crate::register::Condition;

use super::super::{Log, after_send, random_nonce};

impl Log {
    /// R88: takes over `source`, a database whose head is in another pool of
    /// this node's cell and storage domain, into this node's own pool, live
    /// (no flush). `expected` is the source head's version when it is still
    /// `Hot`; once the source has ended `Moved` to this pool (a crash after
    /// step 1, or another adopter), it is not consulted and the adoption is
    /// completed.
    ///
    /// Returns the new head (version `expected + 2`) and its writer. Refusals:
    /// `NotInScope` for another cell or storage domain, or a source head
    /// naming no domain; `InvalidBasis` for a source in this node's own pool
    /// or ended `Moved` elsewhere; `Exists` when `head/<own pool>` for the
    /// database is already taken (another adopter won); and every refusal of
    /// [`Log::seal`] for the ending.
    pub async fn take_over(&self, source: &DbRef, expected: HeadVersion) -> WriteResult<Sealed> {
        let mut sent = false;
        let result = self.take_over_steps(source, expected, &mut sent).await;
        if sent {
            result.map_err(|error| after_send(error, UnknownCause::Keepers))
        } else {
            result
        }
    }

    async fn take_over_steps(
        &self,
        source: &DbRef,
        expected: HeadVersion,
        sent: &mut bool,
    ) -> WriteResult<Sealed> {
        if source.pool == self.heads.pool {
            return Err(Refusal::InvalidBasis.into());
        }
        self.heads.scoped_cell(source)?;
        let target = DbRef {
            cell: source.cell.clone(),
            pool: self.heads.pool.clone(),
            db: source.db,
        };
        let (record, _) = self.heads.read_head(source).await?.ok_or(Refusal::NotFound)?;
        // An ended head is adopted only if its final segment is this node's
        // storage domain (`adopt`, `InvalidBasis` otherwise); ending a head is
        // `seal`'s, which checks the domain the head names.
        let ended = if moved_to(&record.head, &target) {
            record
        } else {
            let ending = Next::End(Ending::Moved {
                to: (target.pool.clone(), target.db),
                checkpoint: None,
            });
            let sealed = self.seal_steps(source, expected, None, ending, sent).await;
            // Whatever the seal answered, `head/p` decides: a racing adopter
            // may have ended it to this pool first.
            let now = self.heads.read_head(source).await;
            match now {
                Ok(Some((now, _))) if moved_to(&now.head, &target) => now,
                _ => {
                    sealed?;
                    return Err(WriteError::unknown(UnknownCause::Register));
                }
            }
        };
        self.adopt(&target, ended, sent).await
    }

    /// Step 2: continue `ended`'s fenced final segment in `target`'s pool.
    async fn adopt(&self, target: &DbRef, ended: HeadRecord, sent: &mut bool) -> WriteResult<Sealed> {
        let Head::End {
            end,
            chain,
            cause: EndCause::Moved { last: Some(last), .. },
            ..
        } = &ended.head
        else {
            return Err(Refusal::InvalidBasis.into());
        };
        // A segment of another storage domain is never adopted, whatever the
        // head says (keepers refuse it too).
        if last.domain != self.heads.domain {
            return Err(Refusal::InvalidBasis.into());
        }
        let old = SegmentRef::new((**last).clone());
        if self.heads.read_head(target).await?.is_some() {
            return Err(Refusal::Exists.into());
        }
        *sent = true;
        // `S` is fenced: a quorum answers the same `E` and chain again, with
        // the certificate the new genesis carries.
        let recovered = self.segments.fence_recover(&old).await?;
        if recovered.cut.through != *end || recovered.cut.chain != *chain {
            return Err(Refusal::Corrupted.into());
        }
        // `base = E + 1` inside the position space, as `law::transition`
        // installs after a fence.
        let base = match end.0.checked_add(1) {
            Some(base) if base < u64::MAX => Lsn(base),
            _ => return Err(Refusal::Exhausted.into()),
        };
        let predecessor = Predecessor::Segment {
            id: old.id,
            base: old.genesis.base,
            end: *end,
            members: old.genesis.members.clone(),
            chain: *chain,
            seal: recovered.seal,
            fence: recovered.certificate,
            checkpoint: None,
        };
        let (segment, signer, data_key) = self
            .prepare(target, &ended.feed_key, ended.version, base, predecessor, recovered.cut.last_masking)
            .await?;
        if let Err(error) = self.admit(&segment.genesis, &old).await {
            self.record_orphan(target, segment.id, segment.genesis.base);
            self.fence_unused(&segment).await;
            return Err(error.into());
        }
        let record = HeadRecord {
            db: target.clone(),
            feed_key: ended.feed_key.clone(),
            version: HeadVersion(ended.version.0.checked_add(1).ok_or(Refusal::Exhausted)?),
            nonce: random_nonce(),
            head: Head::hot(segment.genesis.clone()),
            annex: ended.annex.clone(),
        };
        let (outcome, cas_error) = match self.heads.put_head(&record, Condition::Absent).await {
            Ok(true) => (law::CasOutcome::Won, None),
            Ok(false) => (law::CasOutcome::Lost, None),
            Err(error) => (law::CasOutcome::Ambiguous, Some(error)),
        };
        // KS-ORPHAN-v1, as for any genesis: a lost or ambiguous create keeps
        // `K_S'` as an orphan candidate; a lost one also fences `S'` unused.
        let after = law::after_cas(outcome);
        if after.record_orphan {
            self.record_orphan(target, segment.id, segment.genesis.base);
        }
        if after.fence_unused {
            self.fence_unused(&segment).await;
        }
        if let Some(error) = cas_error {
            return Err(error);
        }
        if !after.install {
            return Err(Refusal::Exists.into());
        }
        let head: Versioned<Head> = record.into();
        let predecessors = self.sealed_predecessors(&segment, Some(&old), None).await;
        let writer = self.install(segment, signer, data_key, predecessors);
        Ok(Sealed::Hot {
            head,
            writer: Box::new(writer),
        })
    }
}

/// Whether `head` ended by a live move to `target`.
fn moved_to(head: &Head, target: &DbRef) -> bool {
    matches!(
        head,
        Head::End { cause: EndCause::Moved { to, last: Some(_) }, .. }
            if to.0 == target.pool && to.1 == target.db
    )
}
