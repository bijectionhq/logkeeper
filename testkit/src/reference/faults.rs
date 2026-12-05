//! Keeper fault models of the reference world, for consumers' tests
//! (RTDB's): each `MemoryLogWorld` hook below sets a keeper-side condition
//! that the reference operations then observe as the real `logkeeper::Log`
//! over the keeper core would. A test reaches them through the world
//! `Arc<Mutex<MemoryLogWorld>>`. A world no hook touched behaves exactly as
//! it did before they existed. They exist only in this dev-only crate.
//!
//! Where the reference simplifies, the hook's docs say so.

use bytes::Bytes;

use logkeeper_contract::{
    Checkpoint, DbId, Digest32, DurablePoint, EMPTY_CHAIN, EndCause, FenceCertificate, Head,
    KeeperId, KeyDigest, LossEvidence, Lsn, PoolId, Predecessor, ReadResult, Record, Refusal,
    RootBasis, SegmentId, SegmentRef, fork_chain, seal_record_payload,
};

use super::{MemoryLog, MemoryLogWorld};

impl MemoryLogWorld {
    /// Two of `segment`'s three members are destroyed. A fence then reaches
    /// no quorum: `Maintenance::fence` is `Unknown(Keepers)`, and
    /// `Heads::seal` over the hot head recovers `Recovered::NoQuorum`, so
    /// `End(Lost)` with evidence covering a lost quorum declares the loss
    /// (`End { cause: Lost }` at `durable`, else at the birth basis, as
    /// `logkeeper::Log` does) and every other `next` is
    /// `Definite(Unreachable)`. The surviving member fences, so the writer's
    /// later appends are `Definite(Fenced)`; before any fence they reach no
    /// quorum: `Unknown(Append)`, committing nothing. Reads keep answering
    /// from the world's copy (the reference does not model a read quorum).
    pub fn lose_quorum(&mut self, segment: SegmentId) {
        self.hooks.lost_quorum.insert(segment);
    }

    /// One member accepted `record` (plaintext; sealed here under `K_S` at
    /// its position) above `segment`'s committed end. `query.target` counts
    /// it (`commit` does not), `read` never serves it, and a fence adopts it
    /// into the recovered `E` as one batch. Repeated calls stack records at
    /// the following positions. A committed append supersedes them (the
    /// quorum's batch overwrites the minority's). Panics if `segment` is
    /// unknown or its `K_S` is not held.
    pub fn accept_on_minority(&mut self, segment: SegmentId, record: Record) {
        let state = self
            .segments
            .get(&segment)
            .expect("accept_on_minority: no such segment");
        let key = self
            .segment_keys
            .live_key(segment)
            .expect("accept_on_minority: the segment's K_S is not held");
        let pending = self.hooks.minority.entry(segment).or_default();
        let at = Lsn(state.end().0 + 1 + pending.len() as u64);
        let sealed = seal_record_payload(&key, segment, at, record.masking, &record.bytes)
            .expect("accept_on_minority: sealing the record");
        pending.push(Record {
            bytes: Bytes::from(sealed),
            masking: record.masking,
            plain_commit: record.plain_commit,
        });
    }

    /// Every fence certificate of `segment` carries only its first `replies`
    /// signed replies (a quorum is 2). `Maintenance::fence` returns the short
    /// certificate as it is; a seal over the hot head verifies it
    /// (`FenceCertificate::admits`) and answers `Definite(InvalidFence)`,
    /// with the head unchanged (the members did fence).
    pub fn short_fence(&mut self, segment: SegmentId, replies: usize) {
        self.hooks.short_fence.insert(segment, replies);
    }

    /// The keepers treat `writer` as silent for `q`: any in-scope caller may
    /// fence its segments without `NotSilent`. Not needed for the writer
    /// itself: a handle whose key is the segment's `genesis.writer` (its
    /// node key digest) is admitted at once, and may fence its own segment
    /// again (a re-fence answers the same `E`).
    pub fn silence(&mut self, writer: KeyDigest) {
        self.hooks.silent.insert(writer);
    }

    /// Sets the keepers' wall clock to `micros` (µs since the Unix epoch;
    /// before the first call, the system clock). It drives the append
    /// `TimeWitness` acks, `Clock::witness` answers and fence `at_ms`
    /// (each with its keeper's `skew`), and, from this call on, a segment's
    /// age for `D_seg` (expiry on append, `needs_reseal`): the clock minus
    /// the segment's birth on it. Set it before creating the segments whose
    /// age it should drive: one born on the system clock counts as age 0
    /// while the set time is earlier.
    pub fn set_time(&mut self, micros: i64) {
        self.hooks.time = Some(micros);
    }

    /// `keeper`'s clock runs `micros` µs ahead (negative: behind) of the
    /// keepers' wall clock: its append acks, witness answers and fence
    /// `at_ms`. A segment's age uses the unskewed clock.
    pub fn skew(&mut self, keeper: KeeperId, micros: i64) {
        self.hooks.skew.insert(keeper, micros);
    }

    /// After `appends` more committed appends of `writer` (on any of its
    /// segments), every non-empty append of `writer` is `Unknown(Append)`
    /// and commits nothing, so a reseal then recovers `E < at`. A later call
    /// replaces the budget (`usize::MAX` lifts it).
    pub fn limit_appends(&mut self, writer: KeyDigest, appends: usize) {
        self.hooks.budget.insert(writer, appends);
    }

    /// One of `segment`'s members is lost: the segment is degraded, so its
    /// writer's `needs_reseal()` is true, while appends still commit on the
    /// remaining quorum.
    pub fn lose_member(&mut self, segment: SegmentId) {
        self.hooks.degraded.insert(segment);
    }

    /// HEADS-v1, "Equivocation reaches the writer": a second holder of
    /// `segment`'s writer key got there first. The writer's next append of
    /// at least two records finds every member already holding the same
    /// records under the impostor's seals, split after the first record
    /// (`(at - 1, at]` and `(at, last]`), and is refused
    /// `Definite(Equivocated { held: Some(_), sent })`: `held` the
    /// impostor's seal at `last`, `sent` the writer's own seal of
    /// `(at - 1, last]`, and `held.equivocates(&sent)`. Nothing of that call
    /// is stored, but the impostor's records stay held (a reseal recovers
    /// `E >= last`, as the real keepers do). The writer is compromised: every
    /// later append is `Definite(Fenced)` and `needs_reseal()` is true. A
    /// one-record append leaves the hook armed. Simplification: every
    /// member, never a minority (the `Unknown(Equivocated)` case is the real
    /// log's, `MemoryKeepers::forge_appends`).
    pub fn forge_resign(&mut self, segment: SegmentId) {
        self.hooks.forged.insert(segment);
    }

    /// A keeper expires `segment`, to which nothing was appended: it becomes
    /// a tombstone `{ fenced, accepted: base − 1 }`. The writer's next append
    /// is `Definite(Expired)` (and so is every later one) and its
    /// `needs_reseal()` is true; holding or opening a writer
    /// (`MemoryLog::writer_of`) still succeeds. Panics if a
    /// record was appended (the keepers expire only an empty segment).
    pub fn expire(&mut self, segment: SegmentId) {
        let state = self
            .segments
            .get_mut(&segment)
            .expect("expire: no such segment");
        assert!(
            state.records.is_empty(),
            "expire: only a segment nothing was appended to"
        );
        state.fenced = true;
        self.hooks.expired.insert(segment);
    }
}

/// What a seal's fence recovered.
pub(super) type Fenced = (Lsn, Lsn, Digest32, FenceCertificate);

impl MemoryLog {
    /// The fence a seal runs over `segment`: `Ok(None)` when no quorum
    /// answered (`lose_quorum`), and a short certificate (`short_fence`)
    /// verified as `logkeeper::Log` verifies every one (`InvalidFence`).
    pub(super) fn seal_fence(
        &self,
        world: &mut MemoryLogWorld,
        segment: &SegmentRef,
    ) -> ReadResult<Option<Fenced>> {
        match self.fence_locked(world, segment.id) {
            Err(Refusal::Unreachable) if world.hooks.lost_quorum(segment.id) => Ok(None),
            Err(refusal) => Err(refusal),
            Ok((end, masking, chain, certificate)) => {
                if world.hooks.short_fence.contains_key(&segment.id) {
                    certificate.admits(segment, end, &chain, false, world.identities.as_ref())?;
                }
                Ok(Some((end, masking, chain, certificate)))
            }
        }
    }

    /// The `End { cause: Lost }` head of a declared loss of `segment`
    /// (`logkeeper::Log`'s `DeclareLoss`): at `durable`, else at the birth
    /// basis found down `segment`'s predecessors.
    pub(super) fn declared_loss(
        world: &MemoryLogWorld,
        segment: &SegmentRef,
        evidence: LossEvidence,
        durable: Option<Checkpoint>,
        successor: Option<(PoolId, DbId)>,
        root: Option<Bytes>,
    ) -> Head {
        let (point, end, chain, masking) = match durable {
            Some(cp) => {
                let (through, chain, masking) = (cp.through, cp.chain, cp.last_masking);
                (DurablePoint::Checkpoint(Box::new(cp)), through, chain, masking)
            }
            None => birth_durable_point(world, segment),
        };
        Head::End {
            end,
            root,
            chain,
            basis: RootBasis::Lost {
                durable: point,
                evidence,
            },
            cause: EndCause::Lost { successor },
            last_masking: masking,
        }
    }
}

fn empty_point() -> (DurablePoint, Lsn, Digest32, Lsn) {
    (DurablePoint::Empty, Lsn(0), EMPTY_CHAIN, Lsn(0))
}

fn checkpoint_point(cp: &Checkpoint) -> (DurablePoint, Lsn, Digest32, Lsn) {
    (
        DurablePoint::Checkpoint(Box::new(cp.clone())),
        cp.through,
        cp.chain,
        cp.last_masking,
    )
}

fn fork_point(parent: &Checkpoint, cap: Lsn) -> (DurablePoint, Lsn, Digest32, Lsn) {
    (
        DurablePoint::Fork {
            parent: Box::new(parent.clone()),
            cap,
        },
        cap,
        fork_chain(parent, cap),
        parent.last_masking.min(cap),
    )
}

/// `logkeeper::Log::birth_durable_point` over the world's segments.
fn birth_durable_point(world: &MemoryLogWorld, segment: &SegmentRef) -> (DurablePoint, Lsn, Digest32, Lsn) {
    let mut cursor = segment.genesis.clone();
    for _ in 0..64 {
        match &cursor.predecessor {
            Predecessor::Empty => return empty_point(),
            Predecessor::Checkpoint(cp) => return checkpoint_point(cp),
            Predecessor::Root { basis, .. } => {
                return match basis {
                    RootBasis::Empty => empty_point(),
                    RootBasis::Fork { parent, cap } => fork_point(parent, *cap),
                    RootBasis::Checkpoint(cp) => checkpoint_point(cp),
                    RootBasis::Reroot { prev, .. } => checkpoint_point(prev),
                    RootBasis::Lost { durable, .. } => match durable {
                        DurablePoint::Empty => empty_point(),
                        DurablePoint::Fork { parent, cap } => fork_point(parent, *cap),
                        DurablePoint::Checkpoint(cp) => checkpoint_point(cp),
                    },
                };
            }
            Predecessor::Segment {
                checkpoint: Some(cp),
                ..
            } => return checkpoint_point(cp),
            Predecessor::Segment { id, .. } => match world.segments.get(id) {
                Some(older) => cursor = older.genesis.clone(),
                // Declared loss is never refused for being unrooted (Ruling 5).
                None => return empty_point(),
            },
        }
    }
    empty_point()
}

#[cfg(test)]
mod tests;
