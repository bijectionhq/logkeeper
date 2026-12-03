/-!
# Quorums over a segment's members

A segment has a fixed member list of any length `n`. A quorum is a subset, given as a
predicate, that holds on more than half of the list: `n < 2 * |Q|`. Duplicated members
count once per occurrence, which only makes quorums harder to form.
-/

namespace Logkeeper.Ideal

/-- `Q` is a quorum of `members`: it covers strictly more than half of the list. -/
def Quorum {K : Type} (members : List K) (Q : K → Bool) : Prop :=
  members.length < 2 * members.countP Q

private theorem countP_add_le {K : Type} (A B : K → Bool) :
    ∀ l : List K, l.countP A + l.countP B ≤ l.length + l.countP (fun k => A k && B k)
  | [] => by simp
  | k :: l => by
    have ih := countP_add_le A B l
    simp only [List.countP_cons, List.length_cons]
    cases A k <;> cases B k <;> simp <;> omega

/-- **Quorum intersection.** Any two quorums of one member list share a member. -/
theorem quorum_intersect {K : Type} {members : List K} {A B : K → Bool}
    (hA : Quorum members A) (hB : Quorum members B) :
    ∃ k, k ∈ members ∧ A k = true ∧ B k = true := by
  unfold Quorum at hA hB
  have h := countP_add_le A B members
  have hpos : 0 < members.countP (fun k => A k && B k) := by omega
  obtain ⟨k, hk, hab⟩ := List.countP_pos_iff.mp hpos
  simp only [Bool.and_eq_true] at hab
  exact ⟨k, hk, hab.1, hab.2⟩

/-- A quorum is never empty. -/
theorem quorum_nonempty {K : Type} {members : List K} {A : K → Bool}
    (hA : Quorum members A) : ∃ k, k ∈ members ∧ A k = true := by
  obtain ⟨k, hk, h, _⟩ := quorum_intersect hA hA
  exact ⟨k, hk, h⟩

end Logkeeper.Ideal
