//! Keeper fault models of the reference world, for consumers' tests
//! (RTDB's): each `MemoryLogWorld` hook below sets a keeper-side condition
//! that the reference operations then observe as the real `logkeeper::Log`
//! over the keeper core would. A test reaches them through the world
//! `Arc<Mutex<MemoryLogWorld>>`. A world no hook touched behaves exactly as
//! it did before they existed. They exist only in this dev-only crate.
//!
//! Where the reference simplifies, the hook's docs say so.

use bytes::Bytes;

use logkeeper::seal_plan::{FenceOutcome, FenceRecovery};
use logkeeper_contract::{
    Cut, KeeperId, KeyDigest, Lsn, ReadResult, Record, Refusal, SegmentId, SegmentRef,
    seal_record_payload,
};

use super::{MemoryLog, MemoryLogWorld};

impl MemoryLogWorld {
    /// Two of `segment`'s three members are destroyed. A fence then reaches
    /// no quorum: `Maintenance::fence` is `Unknown(Keepers)`, and
    /// `Heads::seal` over the hot head recovers `FenceOutcome::NoQuorum`, so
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

impl MemoryLog {
    /// Fences the segment for a seal. The short-fence hook still goes through
    /// the quorum certificate check, as every fence does in the client.
    pub(super) fn seal_fence(
        &self,
        world: &mut MemoryLogWorld,
        segment: &SegmentRef,
    ) -> ReadResult<FenceOutcome> {
        match self.fence_locked(world, segment.id) {
            Err(Refusal::Unreachable) if world.hooks.lost_quorum(segment.id) => Ok(FenceOutcome::NoQuorum),
            Err(refusal) => Err(refusal),
            Ok((end, masking, chain, certificate)) => {
                if world.hooks.short_fence.contains_key(&segment.id) {
                    certificate.admits(segment, end, &chain, logkeeper_contract::Admit::Fenced, world.identities.as_ref())?;
                }
                let state = world.segments.get(&segment.id).ok_or(Refusal::Corrupted)?;
                let seal = (end >= segment.genesis.base).then(|| state.seal_at(segment.id, end, end));
                Ok(FenceOutcome::Fenced(Box::new(FenceRecovery {
                    cut: Cut { through: end, chain, last_masking: masking },
                    seal, certificate,
                })))
            }
        }
    }
}

#[cfg(test)]
mod tests;
