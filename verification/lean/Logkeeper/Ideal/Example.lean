import Logkeeper.Ideal.Theorems
import Logkeeper.Ideal.Term

/-!
# A non-vacuity witness

The hypotheses of the theorems are satisfiable: a concrete run reaches a state in which a
segment was woken, written, committed on 2 of 3 keepers, acknowledged, fenced on a quorum and
sealed to `End{Terminal}` at its `expected_end`, then dropped (its `K_S` first, then its bytes). Along the way a second genesis
attempt left an orphan `K_S` that the winning CAS's cleanup deleted. The hash here is a toy
(`d + r`), which `Reachable` does not constrain; data keys are numbers.
-/

namespace Logkeeper.Ideal.Example

def H : Nat → Nat → Nat := fun d r => d + r
def g : Genesis Nat Unit := ⟨(), 1, [0, 1, 2]⟩
def two : Nat → Bool := fun k => decide (k < 2)

/-- The checkpoint that covers segment 1 once it is sealed at `E = 1` (its one record is `7`). -/
def ck : Checkpoint Nat Nat := ⟨1, 7, fun _ => 7, .sealed 1⟩

theorem quorum_two : Quorum g.members two := by unfold Quorum; decide

set_option maxHeartbeats 1500000 in
/-- Create `K_1`, genesis of 1, a second attempt's `K_2` lost (an orphan), wake 1, delete the
orphan `K_2`, write, accept on two keepers, commit, fence them, terminal seal at
`expected_end = 1`, then Drop 1: `K_1`, then the bytes. -/
theorem run :
    ∃ s : Sys Nat Unit Nat Nat, Reachable H 0 s ∧ Acked s 1 1 ∧
      (∃ sr, s.sealed 1 = some sr ∧ sr.E = 1) ∧ EndedBy s .terminal ∧
      s.keys 1 = .deleted ∧ s.dropped 1 = true ∧ s.keys 2 = .deleted ∧ s.orphan 2 = none := by
  have r0 := Reachable.init (H := H) (d0 := 0) (K := Nat) (W := Unit) (X := Nat)
    (fun _ => (0 : Nat)) (fun _ _ => 0)
  have r1 := r0.step (Step.createKey _ 1 0 (some 0) rfl (by decide))
  have r2 := r1.step (Step.genesis _ 1 g (fun _ => 0) rfl (by decide))
  have r3 := r2.step (Step.createKey _ 2 1 (some 0) rfl (by decide))
  have r4 := r3.step (Step.casFail _ 2 1 ⟨1, rfl⟩ (by simp [upd, Sys.init]))
  have r5 := r4.step (Step.wake _ 1 0 (fun _ => 0) g rfl rfl rfl rfl rfl
    ⟨⟨0, rfl⟩, fun _ he => (Option.some.inj he).symm⟩)
  have r6 := r5.step (Step.dropListed _ 2 0 0
    { head := 1, won := rfl, first := 0, floor := none,
      covers := Nat.le_refl _, recordedFloor := by simp, carriedNames := fun _ => False }
    ⟨rfl, by
      intro hn
      rcases hn with ⟨v, _, hv, hhit⟩ | hf
      · have hz : v = 0 := Nat.eq_zero_of_le_zero hv
        subst v
        change some (1 : Nat) = some 2 at hhit
        cases hhit
      · exact hf, by unfold listedExpectedBefore; decide, Nat.le_refl _⟩)
  have r7 := r6.step (Step.write _ 1 7 g 4 rfl rfl)
  have r8 := r7.step (Step.accept _ 0 1 () 1 7 g rfl (by decide) rfl rfl rfl rfl (by decide) rfl)
  have r9 := r8.step (Step.accept _ 1 1 () 1 7 g rfl (by decide) rfl rfl rfl rfl (by decide) rfl)
  have r10 := r9.step (Step.commit _ 1 1 two g 4 rfl rfl quorum_two
    (by intro k hk hA; simp [g] at hk; rcases hk with rfl | rfl | rfl <;> simp_all [two] <;> rfl) (by decide) (by decide))
  have r11 := r10.step (Step.fence _ 0 1 g rfl (by decide) rfl)
  have r12 := r11.step (Step.fence _ 1 1 g rfl (by decide) rfl)
  have r13 := r12.step (Step.sealTo _ 1 two 1 (.done 1) rfl
    ⟨g, rfl, quorum_two,
      by intro k hk hA; simp [g] at hk; rcases hk with rfl | rfl | rfl <;> simp_all [two] <;> decide,
      0, by decide, by decide, rfl⟩
    ⟨g, two, rfl, quorum_two,
      by intro k hk hA; simp [g] at hk; rcases hk with rfl | rfl | rfl <;> simp_all [two] <;> decide⟩
    rfl trivial)
  have r14 := r13.step (Step.dropKey _ 1 ck _ rfl ⟨rfl, _, rfl, rfl, rfl⟩ (by decide))
  have r15 := r14.step (Step.drop _ 1 ck _ rfl ⟨rfl, _, rfl, rfl, rfl⟩ (by decide) rfl)
  exact ⟨_, r15, ⟨_, _, List.mem_cons_self, rfl, rfl, rfl, rfl⟩, ⟨_, rfl, rfl⟩,
    ⟨rfl, fun _ => rfl⟩, rfl, rfl, rfl, rfl⟩

end Logkeeper.Ideal.Example
