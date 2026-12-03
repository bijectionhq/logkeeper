import Logkeeper.Ideal.Theorems

/-!
# A non-vacuity witness

The hypotheses of the theorems are satisfiable: a concrete run reaches a state in which a
segment was woken, written, committed on 2 of 3 keepers, acknowledged, fenced on a quorum and
sealed to `End`. The hash here is a toy (`d + r`), which `Reachable` does not constrain.
-/

namespace Logkeeper.Ideal.Example

def H : Nat → Nat → Nat := fun d r => d + r
def g : Genesis Nat Unit := ⟨(), 1, [0, 1, 2]⟩
def two : Nat → Bool := fun k => decide (k < 2)

theorem quorum_two : Quorum g.members two := by unfold Quorum; decide

/-- Wake, write, accept on two keepers, commit, fence them, seal to `End`. -/
theorem run :
    ∃ s : Sys Nat Unit Nat, Reachable H 0 s ∧ Acked s 1 1 ∧
      ∃ sr, s.sealed 1 = some sr ∧ sr.E = 1 := by
  have r0 := Reachable.init (H := H) (d0 := 0) (K := Nat) (W := Unit)
    (fun _ => (0 : Nat)) (fun _ _ => 0)
  have r1 := r0.step (Step.genesis _ 1 g (fun _ => 0) rfl (by decide))
  have r2 := r1.step (Step.wake _ 1 0 (fun _ => 0) g rfl rfl rfl rfl rfl)
  have r3 := r2.step (Step.write _ 1 7 g 1 rfl rfl)
  have r4 := r3.step (Step.accept _ 0 1 () 1 7 g rfl (by decide) rfl rfl rfl rfl (by decide) rfl)
  have r5 := r4.step (Step.accept _ 1 1 () 1 7 g rfl (by decide) rfl rfl rfl rfl (by decide) rfl)
  have r6 := r5.step (Step.commit _ 1 1 two g 1 rfl rfl quorum_two
    (by intro k hk hA; simp [g] at hk; rcases hk with rfl | rfl | rfl <;> simp_all [two] <;> rfl) (by decide) (by decide))
  have r7 := r6.step (Step.fence _ 0 1 g rfl (by decide) rfl)
  have r8 := r7.step (Step.fence _ 1 1 g rfl (by decide) rfl)
  have r9 := r8.step (Step.sealTo _ 1 two 1 .done rfl
    ⟨g, rfl, quorum_two,
      by intro k hk hA; simp [g] at hk; rcases hk with rfl | rfl | rfl <;> simp_all [two] <;> decide,
      0, by decide, by decide, rfl⟩
    ⟨g, two, rfl, quorum_two,
      by intro k hk hA; simp [g] at hk; rcases hk with rfl | rfl | rfl <;> simp_all [two] <;> decide⟩
    trivial)
  exact ⟨_, r9, ⟨5, _, List.mem_cons_self, rfl, rfl, rfl, rfl⟩, _, rfl, rfl⟩

end Logkeeper.Ideal.Example
