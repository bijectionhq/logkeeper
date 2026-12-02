import Logkeeper.Generated.Verus
import Logkeeper.Legacy.StreamHead
import Logkeeper.Legacy.StreamReconfiguration
import Logkeeper.Legacy.StreamWriter

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated

open Logkeeper.Legacy

namespace stream_writer

open StreamJournal PrefixAgreement JournalRefinement

theorem link_covers {P : Type} (vote : Option (PrefixAgreement.Vote (Record P))) (epoch : Nat) (history : History P)
    (issued : ∀ v ∈ vote, history <+: v.history ∨ v.history <+: history) :
    covers (vote.map (fun v => (v.ballot, v.history.length))) epoch history.length ↔
      ∃ v ∈ vote, Covers v epoch history := by
  cases vote with
  | none => simp [covers]
  | some v =>
    change (v.ballot = epoch ∧ history.length ≤ v.history.length) ↔
      ∃ other ∈ some v, (other.ballot = epoch ∧ history <+: other.history)
    simp only [Option.mem_def, Option.some.injEq]
    constructor
    · rintro ⟨sameEpoch, bound⟩
      refine ⟨v, rfl, sameEpoch, ?_⟩
      rcases issued v (by simp) with forward | reverse
      · exact forward
      · exact (reverse.eq_of_length_le bound) ▸ List.prefix_rfl
    · rintro ⟨other, rfl, sameEpoch, contained⟩
      exact ⟨sameEpoch, contained.length_le⟩

private def slotCovers (ack : Option (Nat × Nat)) (epoch atLsn : Nat) : Prop :=
  ∃ last, ack = some (epoch, last) ∧ atLsn ≤ last

theorem link_acknowledged {P : Type} (keepers : KeeperId → Keeper P)
    (acks : KeeperId → Option (Nat × Nat)) (epoch : Nat) (history : History P)
    (observed : ∀ k, slotCovers (acks k) epoch history.length ↔
      ∃ held, (keepers k).durable.votes ⟨epoch, held⟩ ∧ history <+: held) :
    acknowledged (acks 0) (acks 1) (acks 2) epoch history.length ↔
      QuorumAccepted keepers epoch history := by
  classical
  let votes : KeeperId → Bool := fun k => decide (slotCovers (acks k) epoch history.length)
  have eligible k : votes k = true ↔ slotCovers (acks k) epoch history.length := by simp [votes]
  have count : Majority ensemble votes ↔
      (votes 0 = true ∧ votes 1 = true) ∨ (votes 0 = true ∧ votes 2 = true) ∨
        (votes 1 = true ∧ votes 2 = true) := by
    unfold Majority ensemble
    cases h0 : votes 0 <;> cases h1 : votes 1 <;> cases h2 : votes 2 <;>
      simp [List.countP_cons, h0, h1, h2]
  have slots : acknowledged (acks 0) (acks 1) (acks 2) epoch history.length ↔ Majority ensemble votes := by
    simp only [count, eligible]
    rcases acks 0 with _ | ⟨_, _⟩ <;>
      rcases acks 1 with _ | ⟨_, _⟩ <;>
      rcases acks 2 with _ | ⟨_, _⟩ <;>
      simp [acknowledged, slotCovers, or_assoc, and_assoc]
  rw [slots]
  constructor
  · exact fun majority => ⟨votes, majority, fun k _ ack => (observed k).mp ((eligible k).mp ack)⟩
  · rintro ⟨other, majority, holds⟩
    have includes : ∀ k ∈ ensemble, other k = true → votes k = true :=
      fun k present yes => (eligible k).mpr ((observed k).mpr (holds k present yes))
    have bound : ensemble.countP other ≤ ensemble.countP votes := List.countP_mono_left includes
    unfold Majority at *
    omega

/-- The seal winner key `(synced, tail, chain_tail)` over entry histories. -/
theorem link_outranks {R L : Type} (left right : Option Nat)
    (old new : List (StreamReconfiguration.Entry R L)) :
    outranks left (StreamReconfiguration.tail old) (StreamReconfiguration.chainTail old)
        right (StreamReconfiguration.tail new) (StreamReconfiguration.chainTail new) ↔
      StreamReconfiguration.SealRankBelow left old right new := by
  cases left <;> cases right <;>
    simp [outranks, StreamReconfiguration.SealRankBelow, StreamReconfiguration.RankBelow] <;> omega

theorem link_can_sync_from (floor head start : Nat) (matched : Bool) :
    can_sync_from floor head start matched ↔ StreamWriter.SyncStart floor head start matched := by
  simp [can_sync_from, StreamWriter.SyncStart, and_assoc]

theorem link_append_head (head last : Nat) :
    append_head head last = StreamWriter.AppendHead head last := by
  simp only [append_head, StreamWriter.AppendHead]
  split <;> omega

theorem link_accepted_tail (tail issued last : Nat) :
    accepted_tail tail issued last = StreamWriter.AcceptedTail tail issued last := by
  simp only [accepted_tail, StreamWriter.AcceptedTail]
  by_cases belowIssued : issued < last
  · rw [ite_eq_left belowIssued, Nat.max_eq_right (by omega)]
  · rw [ite_eq_right belowIssued]
    by_cases belowTail : tail < last
    · rw [ite_eq_left belowTail, Nat.max_eq_right (by omega)]
    · rw [ite_eq_right belowTail]
      split <;> omega

theorem link_fresh_sample (opened sent : Nat) :
    fresh_sample opened sent ↔ StreamHead.FreshSample opened sent := by
  simp [fresh_sample, StreamHead.FreshSample]

theorem link_sample_index (a b : Nat) :
    sample_index a b = StreamHead.SampleIndex a b := by
  simp only [sample_index, StreamHead.SampleIndex]
  split <;> omega

theorem link_eligible_sample (promised synced highest : Option Nat) (same : Bool) :
    eligible_sample promised synced highest same ↔
      StreamHead.EligibleSample promised synced highest same := by
  simp [eligible_sample, StreamHead.EligibleSample, and_assoc]

theorem link_head_quorum (count : Nat) :
    head_quorum count ↔ StreamHead.HeadQuorum count := by
  simp [head_quorum, StreamHead.HeadQuorum]

theorem head_quorum_is_majority (covered : KeeperId → Bool) :
    head_quorum (ensemble.countP covered) ↔ Majority ensemble covered := by
  rw [link_head_quorum]
  unfold StreamHead.HeadQuorum Majority
  have size : ensemble.length = 3 := rfl
  omega

/-- The generated recovery-start decision supplies the writer's agreement premise. -/
theorem recovery_start_agrees {P : Type} {s : StreamIO.State P}
    (reached : StreamIO.Reachable s) (keeper : KeeperId)
    {epoch floor start : Nat} {matched : Bool}
    (unstaged : (s.keeper keeper).staging = none)
    (allowed : can_sync_from floor (s.keeper keeper).head start matched)
    (observed : matched = true → ∃ a b : Record P, 1 < start ∧
      (s.keeper keeper).history[start - 2]? = some a ∧
      (s.writer.seed epoch)[start - 2]? = some b ∧ StreamWriter.MatchesEpoch (some a.epoch) b.epoch) :
    StreamIO.Agrees (s.keeper keeper) epoch (s.writer.seed epoch) floor start := by
  apply StreamWriter.recovery_agrees reached keeper unstaged ((link_can_sync_from ..).mp allowed)
  intro compared
  obtain ⟨target, seed, positive, targetAt, seedAt, same⟩ := observed compared
  exact ⟨target, seed, positive, targetAt, seedAt, same⟩

theorem recovery_fallback_record {P : Type} {w : Writer P} {left right : History P}
    (leftOrigins : StreamWriter.Origins w left) (rightOrigins : StreamWriter.Origins w right)
    {i : Nat} {a b : Record P} (leftAt : left[i]? = some a)
    (rightAt : right[i]? = some b) (same : StreamWriter.MatchesEpoch (some a.epoch) b.epoch) :
    a = b :=
  StreamWriter.recovery_record leftOrigins rightOrigins leftAt rightAt same

theorem append_head_sendable {P : Type} {w : Writer P} {keeper : Keeper P}
    {identity epoch start head : Nat} {payloads : List P}
    (elected : StreamIO.Elected w epoch identity)
    (within : start - 1 + payloads.length ≤ (w.issued epoch).length)
    (assigned : stamp epoch payloads = ((w.issued epoch).drop (start - 1)).take payloads.length)
    (certified : w.advertised ((w.issued epoch).take (append_head head (start - 1 + payloads.length)))) :
    StreamIO.Sendable w keeper identity (.append epoch start payloads (append_head head (start - 1 + payloads.length))) := by
  rw [link_append_head] at certified ⊢
  exact StreamWriter.sendable_append elected within assigned certified

theorem reused_sample_is_fresh (opened sent received : Nat) (eligible : fresh_sample opened sent)
    (inFlight : sent ≤ received) : opened ≤ received :=
  Nat.le_trans (Nat.le_of_lt ((link_fresh_sample ..).mp eligible)) inFlight

theorem sample_index_covers_both (a b : Nat) : a ≤ sample_index a b ∧ b ≤ sample_index a b := by
  rw [link_sample_index]
  exact StreamHead.sample_bounds a b

end stream_writer

end Logkeeper.Generated
