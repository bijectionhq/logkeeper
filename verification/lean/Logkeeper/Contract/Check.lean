import Logkeeper.Contract.History

namespace Logkeeper.Contract

private def pendingWork (work : List Work) : Nat :=
  (work.map (fun entry => entry.atoms.length)).sum

private theorem nextFrom_pending {limits history node before work next}
    (h : next ∈ nextFrom limits history node before work) :
    next.pending + 1 = pendingWork before + pendingWork work := by
  induction work generalizing before with
  | nil => simp [nextFrom] at h
  | cons work after ih =>
    cases ha : work.atoms with
    | nil =>
      simp [nextFrom, ha] at h
      have tail := ih h
      simpa [pendingWork, ha, Nat.add_assoc, Nat.add_comm, Nat.add_left_comm] using tail
    | cons atom rest =>
      by_cases hw : inWindow (max node.time work.call.invocation) work.call = true
      · simp only [nextFrom, ha, hw, ↓reduceIte, List.mem_append, List.mem_map] at h
        rcases h with ⟨state, _, rfl⟩ | h
        · simp [Node.after, Node.pending, pendingWork, ha, List.map_append, List.map_reverse,
            List.sum_append, List.sum_reverse]
          omega
        · have tail := ih h
          simpa [pendingWork, ha, Nat.add_assoc, Nat.add_comm, Nat.add_left_comm] using tail
      · simp [nextFrom, ha, hw] at h
        have tail := ih h
        simpa [pendingWork, ha, Nat.add_assoc, Nat.add_comm, Nat.add_left_comm] using tail

theorem successors_pending {limits history node next}
    (h : next ∈ successors limits history node) : next.pending + 1 = node.pending := by
  simpa [Node.pending, pendingWork] using nextFrom_pending h

private abbrev Memo := Std.HashSet Node

private def Memo.Sound (limits : Limits) (history : History) (memo : Memo) : Prop :=
  ∀ node ∈ memo, ¬ Schedule limits history node

/-- Carry rejected nodes between siblings, stopping after the first successful schedule. -/
private def tryChoices (run : Memo → Node → Bool × Memo) (memo : Memo) :
    List Node → Bool × Memo
  | [] => (false, memo)
  | next :: later =>
    let (found, memo') := run memo next
    if found then (true, memo') else tryChoices run memo' later

private def search (limits : Limits) (history : History) :
    Nat → Memo → Node → Bool × Memo
  | fuel, memo, node =>
    if node.finished then (true, memo)
    else if memo.contains node then (false, memo)
    else match fuel with
      | 0 => (false, memo.insert node)
      | fuel + 1 =>
        let (found, memo') :=
          tryChoices (search limits history fuel) memo (successors limits history node)
        if found then (true, memo') else (false, memo'.insert node)

private theorem schedule_iff {limits history node} :
    Schedule limits history node ↔
      node.finished = true ∨ ∃ next ∈ successors limits history node, Schedule limits history next := by
  constructor
  · intro h
    cases h with
    | done h => exact Or.inl h
    | step h rest => exact Or.inr ⟨_, h, rest⟩
  · rintro (done | ⟨_, step, rest⟩)
    · exact .done done
    · exact .step step rest

private theorem tryChoices_correct {limits history run choices memo}
    (hm : Memo.Sound limits history memo)
    (hrun : ∀ next ∈ choices, ∀ m, Memo.Sound limits history m →
      (((run m next).1 = true ↔ Schedule limits history next) ∧
        Memo.Sound limits history (run m next).2)) :
    ((tryChoices run memo choices).1 = true ↔
      ∃ next ∈ choices, Schedule limits history next) ∧
    Memo.Sound limits history (tryChoices run memo choices).2 := by
  induction choices generalizing memo with
  | nil => simpa [tryChoices] using hm
  | cons next later ih =>
    have head := hrun next (by simp) memo hm
    have tail := ih head.2 (fun n hn => hrun n (by simp [hn]))
    cases hf : (run memo next).1 with
    | false =>
      have noHead : ¬ Schedule limits history next := by simpa [hf] using head.1.symm
      simpa [tryChoices, hf, noHead] using tail
    | true =>
      have yesHead := head.1.mp hf
      have existsHead : ∃ n ∈ next :: later, Schedule limits history n := ⟨next, by simp, yesHead⟩
      simp only [tryChoices, hf, ↓reduceIte, existsHead, true_and]
      exact head.2

private theorem search_correct {limits history fuel memo node}
    (bound : node.pending ≤ fuel) (hm : Memo.Sound limits history memo) :
    ((search limits history fuel memo node).1 = true ↔ Schedule limits history node) ∧
      Memo.Sound limits history (search limits history fuel memo node).2 := by
  induction fuel generalizing memo node with
  | zero =>
    by_cases finished : node.finished = true
    · simp [search, finished, Schedule.done finished, hm]
    · by_cases cached : node ∈ memo
      · simp [search, finished, Std.HashSet.contains_iff_mem, cached, hm node cached, hm]
      · have dead : ¬ Schedule limits history node := by
          intro h
          rcases schedule_iff.mp h with done | ⟨_, next, _⟩
          · exact finished done
          · have := successors_pending next
            omega
        have hm' : Memo.Sound limits history (memo.insert node) := by
          intro n hn
          have hit : node = n ∨ n ∈ memo := by simpa [Std.HashSet.mem_insert] using hn
          rcases hit with rfl | hn
          · exact dead
          · exact hm n hn
        simp [search, finished, Std.HashSet.contains_iff_mem, cached, dead, hm']
  | succ fuel ih =>
    by_cases finished : node.finished = true
    · simp [search, finished, Schedule.done finished, hm]
    · by_cases cached : node ∈ memo
      · simp [search, finished, Std.HashSet.contains_iff_mem, cached, hm node cached, hm]
      · have h := tryChoices_correct (run := search limits history fuel)
          (choices := successors limits history node) hm (fun n hn m sound =>
            ih (node := n) (by have := successors_pending hn; omega) sound)
        cases hf : (tryChoices (search limits history fuel) memo (successors limits history node)).1 with
        | true =>
          have succeeds := schedule_iff.mpr (.inr (h.1.mp hf))
          simp [search, finished, Std.HashSet.contains_iff_mem, cached, hf, succeeds, h.2]
        | false =>
          have dead : ¬ Schedule limits history node := by
            intro hs
            rcases schedule_iff.mp hs with done | tail
            · exact finished done
            · have := h.1.mpr tail
              simp [hf] at this
          let updated := (tryChoices (search limits history fuel) memo (successors limits history node)).2
          have sound : Memo.Sound limits history (updated.insert node) := by
            intro n hn
            have hit : node = n ∨ n ∈ updated := by simpa [Std.HashSet.mem_insert] using hn
            rcases hit with rfl | hn
            · exact dead
            · exact h.2 n hn
          simp [search, finished, Std.HashSet.contains_iff_mem, cached, hf, dead]
          exact sound

def check (limits : Limits) (history : History) : Bool :=
  let node := initial limits history
  wellFormed history && (search limits history node.pending ∅ node).1

private theorem check_iff (limits : Limits) (history : History) :
    check limits history = true ↔ Linearizable limits history := by
  have emptySound : Memo.Sound limits history ∅ := by simp [Memo.Sound]
  simp [check, Linearizable, (search_correct (Nat.le_refl _) emptySound).1]

/-- CK1. A checker acceptance yields a schedule satisfying the history rules. -/
theorem check_sound {limits history} : check limits history = true → Linearizable limits history :=
  (check_iff limits history).mp

/-- CK2. The fuel is the actual number of atoms, with no bound on a history's size. -/
theorem check_complete {limits history} : Linearizable limits history → check limits history = true :=
  (check_iff limits history).mpr

/-- The failed subproblems retained during exhaustive search from the given node. -/
def cachedRejections (limits : Limits) (history : History) (node : Node) : Std.HashSet Node :=
  (search limits history node.pending ∅ node).2

/-- CK3. Every rejected key is dead for every prefix reaching that same node.
    The key includes time, remaining atoms, and the installed and returned seal evidence. -/
theorem memo_sound {limits history node rejected}
    (cached : rejected ∈ cachedRejections limits history node) :
    ¬ Schedule limits history rejected :=
  (search_correct (Nat.le_refl _) (by simp [Memo.Sound])).2 rejected cached

end Logkeeper.Contract
