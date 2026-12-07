/-!
AUDIT4-B2-lifetime: `net/src/transport/pool.rs` (`Pools::get`, `PoolRef`,
`KeeperPool::{select, install, remove}`, `Lease`),
`net/src/transport/client.rs` (`Client::{channel, renew_identity,
call_segment}`) and `net/src/transport/serve.rs` (`serve_streams`).

A node keeps one `KeeperPool` per keeper. `select` looks only at sessions of
the current certificate generation, takes the first, prefers a less loaded
second one when the first is overloaded, and asks for a second socket only
when the single current session is overloaded. `channel` dials only under the
`opening` gate after re-selecting with the generation snapshot taken under the
gate, and `install` keeps only that generation before adding the new session.
`renew_identity` bumps the generation; each driver then removes its session
from selection and lets its streams drain on the leases that still hold it.
`PoolRef` drops remove the keeper entry when the last reference leaves.
On the keeper, `serve_streams` resets its idle timer only on an accepted
stream or a finished stream, fires only with no active stream, and then
waits at most `HANDSHAKE_TIMEOUT` for the graceful close.

Proved here:
* `at_most_two`: per keeper and generation, at most two sessions; `select`
  picks one of them (`select_mem`).
* `second_dial_under_load`: an overloaded single session asks for a dial.
* `renewed_generation_selects_new`, `install_keeps_generation`,
  `removed_not_selected`: a renewal stops selecting older sessions, and a
  removed session is never selected.
* `entry_released`: a keeper entry is gone once no reference remains.
* `idle_close_bound`: an idle connection closes within the idle and shutdown
  deadlines after its last stream finishes.
-/

namespace Logkeeper.Keeper.NodePools

/-! ## Selection -/

structure Session where
  id : Nat
  gen : Nat
  deriving DecidableEq

/-- The sessions of generation `g`, in pool order. -/
def current (g : Nat) : List Session → List Session
  | [] => []
  | s :: ss => if s.gen = g then s :: current g ss else current g ss

/-- `SECOND_SOCKET_BYTES`. -/
def secondSocketBytes : Nat := 64 * 1024

/-- `KeeperPool::select`: the chosen session and whether to ask for a dial. -/
def select (ss : List Session) (load : Nat → Nat) (g : Nat) : Option (Session × Bool) :=
  match current g ss with
  | [] => none
  | [first] => some (first, decide (secondSocketBytes ≤ load first.id))
  | first :: second :: _ =>
    if secondSocketBytes ≤ load first.id ∧ load second.id < load first.id then some (second, false)
    else some (first, false)

theorem mem_current {g : Nat} {s : Session} (ss : List Session) :
    s ∈ current g ss ↔ s ∈ ss ∧ s.gen = g := by
  induction ss with
  | nil => simp [current]
  | cons t ts ih =>
    by_cases h : t.gen = g
    · have e : current g (t :: ts) = t :: current g ts := if_pos h
      rw [e, List.mem_cons, ih, List.mem_cons]
      constructor
      · rintro (rfl | ⟨hm, hg⟩)
        · exact ⟨Or.inl rfl, h⟩
        · exact ⟨Or.inr hm, hg⟩
      · rintro ⟨rfl | hm, hg⟩
        · exact Or.inl rfl
        · exact Or.inr ⟨hm, hg⟩
    · have e : current g (t :: ts) = current g ts := if_neg h
      rw [e, ih, List.mem_cons]
      constructor
      · rintro ⟨hm, hg⟩
        exact ⟨Or.inr hm, hg⟩
      · rintro ⟨rfl | hm, hg⟩
        · exact absurd hg h
        · exact ⟨hm, hg⟩

theorem current_append (g : Nat) (a b : List Session) :
    current g (a ++ b) = current g a ++ current g b := by
  induction a with
  | nil => rfl
  | cons t ts ih =>
    by_cases h : t.gen = g
    · have e1 : current g (t :: (ts ++ b)) = t :: current g (ts ++ b) := if_pos h
      have e2 : current g (t :: ts) = t :: current g ts := if_pos h
      rw [List.cons_append, e1, e2, ih, List.cons_append]
    · have e1 : current g (t :: (ts ++ b)) = current g (ts ++ b) := if_neg h
      have e2 : current g (t :: ts) = current g ts := if_neg h
      rw [List.cons_append, e1, e2, ih]

theorem current_current (g : Nat) (ss : List Session) : current g (current g ss) = current g ss := by
  induction ss with
  | nil => rfl
  | cons t ts ih =>
    by_cases h : t.gen = g
    · have e : ∀ l, current g (t :: l) = t :: current g l := fun _ => if_pos h
      rw [e, e, ih]
    · have e : current g (t :: ts) = current g ts := if_neg h
      rw [e, ih]

theorem current_other {g g' : Nat} (hg : g' ≠ g) (ss : List Session) :
    current g' (current g ss) = [] := by
  induction ss with
  | nil => rfl
  | cons t ts ih =>
    by_cases h : t.gen = g
    · have e : current g (t :: ts) = t :: current g ts := if_pos h
      have h' : ¬ t.gen = g' := fun e' => hg (e'.symm.trans h)
      have e' : current g' (t :: current g ts) = current g' (current g ts) := if_neg h'
      rw [e, e', ih]
    · have e : current g (t :: ts) = current g ts := if_neg h
      rw [e, ih]

theorem select_spec (ss : List Session) (load : Nat → Nat) (g : Nat) :
    (current g ss = [] ∧ select ss load g = none) ∨
    (∃ first, current g ss = [first] ∧
      select ss load g = some (first, decide (secondSocketBytes ≤ load first.id))) ∨
    (∃ first second rest, current g ss = first :: second :: rest ∧
      select ss load g =
        if secondSocketBytes ≤ load first.id ∧ load second.id < load first.id then
          some (second, false)
        else some (first, false)) := by
  cases hc : current g ss with
  | nil => exact Or.inl ⟨rfl, by simp only [select, hc]⟩
  | cons first rest =>
    cases rest with
    | nil => exact Or.inr (Or.inl ⟨first, rfl, by simp only [select, hc]⟩)
    | cons second rest =>
      exact Or.inr (Or.inr ⟨first, second, rest, rfl, by simp only [select, hc]⟩)

/-- `select` picks a session of the requested generation. -/
theorem select_mem {ss : List Session} {load : Nat → Nat} {g : Nat} {s : Session} {e : Bool}
    (h : select ss load g = some (s, e)) : s ∈ current g ss := by
  rcases select_spec ss load g with ⟨_, hs⟩ | ⟨f, hc, hs⟩ | ⟨f, f2, r, hc, hs⟩
  · rw [hs] at h
    cases h
  · rw [hs] at h
    cases h
    rw [hc]
    exact List.mem_cons.mpr (Or.inl rfl)
  · rw [hs] at h
    rw [hc]
    by_cases c : secondSocketBytes ≤ load f.id ∧ load f2.id < load f.id
    · rw [if_pos c] at h
      cases h
      exact List.mem_cons.mpr (Or.inr (List.mem_cons.mpr (Or.inl rfl)))
    · rw [if_neg c] at h
      cases h
      exact List.mem_cons.mpr (Or.inl rfl)

theorem select_none {ss : List Session} {load : Nat → Nat} {g : Nat}
    (h : select ss load g = none) : current g ss = [] := by
  rcases select_spec ss load g with ⟨hc, _⟩ | ⟨f, _, hs⟩ | ⟨f, f2, r, _, hs⟩
  · exact hc
  · rw [hs] at h
    cases h
  · rw [hs] at h
    by_cases c : secondSocketBytes ≤ load f.id ∧ load f2.id < load f.id
    · rw [if_pos c] at h
      cases h
    · rw [if_neg c] at h
      cases h

/-- A dial request comes only from one overloaded current session. -/
theorem select_expand {ss : List Session} {load : Nat → Nat} {g : Nat} {s : Session}
    (h : select ss load g = some (s, true)) :
    current g ss = [s] ∧ secondSocketBytes ≤ load s.id := by
  rcases select_spec ss load g with ⟨_, hs⟩ | ⟨f, hc, hs⟩ | ⟨f, f2, r, _, hs⟩
  · rw [hs] at h
    cases h
  · rw [hs] at h
    obtain ⟨e1, e2⟩ := Prod.mk.inj (Option.some.inj h)
    rw [← e1]
    exact ⟨hc, of_decide_eq_true e2⟩
  · rw [hs] at h
    by_cases c : secondSocketBytes ≤ load f.id ∧ load f2.id < load f.id
    · rw [if_pos c] at h
      cases h
    · rw [if_neg c] at h
      cases h

/-- A second dial starts under load: one current session at or above
`SECOND_SOCKET_BYTES` makes `select` ask for a dial. -/
theorem second_dial_under_load {ss : List Session} {load : Nat → Nat} {g : Nat} {s : Session}
    (one : current g ss = [s]) (loaded : secondSocketBytes ≤ load s.id) :
    select ss load g = some (s, true) := by
  rcases select_spec ss load g with ⟨hc, _⟩ | ⟨f, hc, hs⟩ | ⟨f, f2, r, hc, _⟩
  · rw [one] at hc
    cases hc
  · rw [one] at hc
    cases hc
    rw [hs, decide_eq_true loaded]
  · rw [one] at hc
    cases hc

/-! ## One keeper's pool -/

def dropId (i : Nat) : List Session → List Session
  | [] => []
  | s :: ss => if s.id = i then dropId i ss else s :: dropId i ss

theorem mem_dropId {i : Nat} {s : Session} (ss : List Session) (h : s ∈ dropId i ss) :
    s ∈ ss ∧ s.id ≠ i := by
  induction ss with
  | nil => cases h
  | cons t ts ih =>
    by_cases hi : t.id = i
    · have e : dropId i (t :: ts) = dropId i ts := if_pos hi
      rw [e] at h
      obtain ⟨hm, hne⟩ := ih h
      exact ⟨List.mem_cons.mpr (Or.inr hm), hne⟩
    · have e : dropId i (t :: ts) = t :: dropId i ts := if_neg hi
      rw [e] at h
      rcases List.mem_cons.mp h with rfl | hm
      · exact ⟨List.mem_cons.mpr (Or.inl rfl), hi⟩
      · obtain ⟨hm, hne⟩ := ih hm
        exact ⟨List.mem_cons.mpr (Or.inr hm), hne⟩

theorem length_current_dropId (g i : Nat) (ss : List Session) :
    (current g (dropId i ss)).length ≤ (current g ss).length := by
  induction ss with
  | nil => exact Nat.le_refl _
  | cons t ts ih =>
    by_cases hi : t.id = i
    · have e : dropId i (t :: ts) = dropId i ts := if_pos hi
      rw [e]
      by_cases hg : t.gen = g
      · have e2 : current g (t :: ts) = t :: current g ts := if_pos hg
        rw [e2, List.length_cons]
        omega
      · have e2 : current g (t :: ts) = current g ts := if_neg hg
        rw [e2]
        exact ih
    · have e : dropId i (t :: ts) = t :: dropId i ts := if_neg hi
      rw [e]
      by_cases hg : t.gen = g
      · have e2 : ∀ l, current g (t :: l) = t :: current g l := fun _ => if_pos hg
        rw [e2, e2, List.length_cons, List.length_cons]
        omega
      · have e2 : ∀ l, current g (t :: l) = current g l := fun _ => if_neg hg
        rw [e2, e2]
        exact ih

/-- The sessions, the per-session `load` counters (leases add and remove
bytes), and the `opening` gate with the generation snapshot of the dial that
holds it after its re-select asked for a dial. -/
structure Pool where
  sessions : List Session
  load : Nat → Nat
  gate : Option Nat

/-- `dial` is `channel` taking the gate, snapshotting the generation and
re-selecting; `abort` is a failed open; `install` is `KeeperPool::install`;
`remove` is a driver exit, a renewal or a lost connection; `lease` changes the
load counters. -/
inductive Step : Pool → Pool → Prop
  | dial (p : Pool) (g : Nat) (free : p.gate = none)
      (asks : select p.sessions p.load g = none ∨ ∃ s, select p.sessions p.load g = some (s, true)) :
      Step p ⟨p.sessions, p.load, some g⟩
  | abort (p : Pool) (g : Nat) (h : p.gate = some g) : Step p ⟨p.sessions, p.load, none⟩
  | install (p : Pool) (g i : Nat) (h : p.gate = some g) :
      Step p ⟨current g p.sessions ++ [⟨i, g⟩], p.load, none⟩
  | remove (p : Pool) (i : Nat) : Step p ⟨dropId i p.sessions, p.load, p.gate⟩
  | lease (p : Pool) (load : Nat → Nat) : Step p ⟨p.sessions, load, p.gate⟩

inductive Reach : Pool → Prop
  | initial : Reach ⟨[], fun _ => 0, none⟩
  | next {p p' : Pool} : Reach p → Step p p' → Reach p'

structure Inv (p : Pool) : Prop where
  two : ∀ g, (current g p.sessions).length ≤ 2
  gated : ∀ g, p.gate = some g → (current g p.sessions).length ≤ 1

theorem Inv.next {p p' : Pool} (h : Inv p) (s : Step p p') : Inv p' := by
  cases s with
  | dial _ g _ asks =>
    refine ⟨h.two, fun g' hg => ?_⟩
    cases hg
    show (current _ p.sessions).length ≤ 1
    rcases asks with hn | ⟨s, hs⟩
    · rw [select_none hn]
      exact Nat.zero_le _
    · rw [(select_expand hs).1]
      exact Nat.le_refl _
  | abort _ g _ => exact ⟨h.two, fun _ hg => by cases hg⟩
  | install _ g i hgate =>
    refine ⟨fun g' => ?_, fun _ hg => by cases hg⟩
    show (current g' (current g p.sessions ++ [⟨i, g⟩])).length ≤ 2
    rw [current_append]
    by_cases e : g' = g
    · rw [e, current_current]
      have one := h.gated g hgate
      have single : current g [(⟨i, g⟩ : Session)] = [⟨i, g⟩] := if_pos rfl
      rw [single, List.length_append, List.length_singleton]
      omega
    · rw [current_other e]
      have single : current g' [(⟨i, g⟩ : Session)] = [] := if_neg (fun x => e x.symm)
      rw [single]
      simp
  | remove _ i =>
    exact ⟨fun g => Nat.le_trans (length_current_dropId g i p.sessions) (h.two g),
      fun g hg => Nat.le_trans (length_current_dropId g i p.sessions) (h.gated g hg)⟩
  | lease _ load => exact ⟨h.two, h.gated⟩

theorem Reach.inv {p : Pool} (r : Reach p) : Inv p := by
  induction r with
  | initial => exact ⟨fun _ => Nat.zero_le _, fun _ hg => by cases hg⟩
  | next _ s ih => exact ih.next s

/-- For each keeper and generation the node keeps at most two sessions. -/
theorem at_most_two {p : Pool} (r : Reach p) (g : Nat) : (current g p.sessions).length ≤ 2 :=
  r.inv.two g

/-- A renewal moves selection to the new generation: no older session is
selected, while leases on older sessions keep draining. -/
theorem renewed_generation_selects_new {p : Pool} {g' : Nat} {s : Session} {e : Bool}
    (h : select p.sessions p.load g' = some (s, e)) : s ∈ p.sessions ∧ s.gen = g' :=
  (mem_current p.sessions).mp (select_mem h)

/-- `install` keeps only the generation of its dial. -/
theorem install_keeps_generation (ss : List Session) (g i : Nat) :
    ∀ s ∈ current g ss ++ [⟨i, g⟩], s.gen = g := by
  intro s hs
  rcases List.mem_append.mp hs with hs | hs
  · exact ((mem_current ss).mp hs).2
  · rw [List.mem_singleton] at hs
    subst hs
    rfl

/-- A removed session is never selected again. -/
theorem removed_not_selected {ss : List Session} {load : Nat → Nat} {g i : Nat} {s : Session}
    {e : Bool} (h : select (dropId i ss) load g = some (s, e)) : s.id ≠ i :=
  (mem_dropId ss ((mem_current _).mp (select_mem h)).1).2

/-! ## Keeper entries -/

/-- `Pools`: the outstanding `PoolRef`s per keeper and whether the map holds
the keeper. A `PoolRef` drop removes the entry when the map and this
reference are the last two (`strong_count == 2`). -/
structure Entries where
  refs : Nat → Nat
  present : Nat → Bool

def Entries.get (e : Entries) (k : Nat) : Entries :=
  ⟨fun j => if j = k then e.refs j + 1 else e.refs j, fun j => if j = k then true else e.present j⟩

def Entries.drop (e : Entries) (k : Nat) : Entries :=
  ⟨fun j => if j = k then e.refs j - 1 else e.refs j,
    fun j => if j = k then (if e.refs k = 1 then false else e.present j) else e.present j⟩

inductive EStep : Entries → Entries → Prop
  | get (e : Entries) (k : Nat) : EStep e (e.get k)
  | drop (e : Entries) (k : Nat) (held : 0 < e.refs k) : EStep e (e.drop k)

inductive EReach : Entries → Prop
  | initial : EReach ⟨fun _ => 0, fun _ => false⟩
  | next {e e' : Entries} : EReach e → EStep e e' → EReach e'

theorem EReach.inv {e : Entries} (r : EReach e) : ∀ k, e.present k = true ↔ 0 < e.refs k := by
  induction r with
  | initial => intro _; simp
  | next _ s ih =>
    intro j
    cases s with
    | get e k =>
      have hpres : (e.get k).present j = if j = k then true else e.present j := rfl
      have hrefs : (e.get k).refs j = if j = k then e.refs j + 1 else e.refs j := rfl
      rw [hpres, hrefs]
      by_cases hj : j = k
      · rw [if_pos hj, if_pos hj]
        exact ⟨fun _ => Nat.succ_pos _, fun _ => rfl⟩
      · rw [if_neg hj, if_neg hj]
        exact ih j
    | drop e k held =>
      have hpres : (e.drop k).present j =
          if j = k then (if e.refs k = 1 then false else e.present j) else e.present j := rfl
      have hrefs : (e.drop k).refs j = if j = k then e.refs j - 1 else e.refs j := rfl
      rw [hpres, hrefs]
      by_cases hj : j = k
      · rw [if_pos hj, if_pos hj, hj]
        by_cases h1 : e.refs k = 1
        · rw [if_pos h1, h1]
          exact ⟨fun x => by cases x, fun _ => by omega⟩
        · rw [if_neg h1]
          have hp := (ih k).mpr held
          exact ⟨fun _ => by omega, fun _ => hp⟩
      · rw [if_neg hj, if_neg hj]
        exact ih j

/-- The keeper entry is released once its drivers and calls have left. -/
theorem entry_released {e : Entries} (r : EReach e) {k : Nat} (h : e.refs k = 0) :
    e.present k = false := by
  cases hp : e.present k with
  | false => rfl
  | true =>
    have := (r.inv k).mp hp
    exfalso
    omega

/-! ## Keeper idle expiry -/

/-- The idle deadline after streams finish at the given times: each finish
resets the timer to `now + idle`. A live client handle sends nothing that
resets it. -/
def idleDeadline (idle deadline : Nat) : List Nat → Nat
  | [] => deadline
  | c :: cs => idleDeadline idle (c + idle) cs

theorem idleDeadline_le (idle bound : Nat) (cs : List Nat) (h : ∀ c ∈ cs, c ≤ bound) :
    ∀ deadline, idleDeadline idle deadline cs ≤ max deadline (bound + idle) := by
  induction cs with
  | nil => intro deadline; exact Nat.le_max_left _ _
  | cons c cs ih =>
    intro deadline
    have hc := h c (List.mem_cons.mpr (Or.inl rfl))
    have ih' := ih (fun d hd => h d (List.mem_cons.mpr (Or.inr hd))) (c + idle)
    have e : max (c + idle) (bound + idle) = bound + idle := Nat.max_eq_right (by omega)
    rw [e] at ih'
    exact Nat.le_trans ih' (Nat.le_max_right _ _)

/-- With no new stream after the last accept, and every active stream
finishing by `bound` (its `STREAM_TIMEOUT`), the idle branch fires by
`max deadline (bound + idle)` and the connection is closed within the further
`HANDSHAKE_TIMEOUT` wait. -/
theorem idle_close_bound (idle shutdown deadline bound : Nat) (finishes : List Nat)
    (h : ∀ c ∈ finishes, c ≤ bound) :
    idleDeadline idle deadline finishes + shutdown ≤ max deadline (bound + idle) + shutdown :=
  Nat.add_le_add_right (idleDeadline_le idle bound finishes h deadline) shutdown

/-! ## Controls -/

/-- Mutation: dialing for each call, without the gate and the retain. Three
calls leave three sessions of one generation. -/
theorem dial_per_call_control :
    (current 0 [⟨0, 0⟩, ⟨1, 0⟩, ⟨2, 0⟩]).length = 3 ∧ ¬ (3 ≤ 2) := by
  decide

/-- Mutation: resets from a live handle's frames (or no expiry). A frame at
1000 moves the deadline past the bound for streams that finished by 0. -/
theorem idle_reset_control : ¬ (idleDeadline 30 30 [1000] ≤ max 30 (0 + 30)) := by
  decide

end Logkeeper.Keeper.NodePools
