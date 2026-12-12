namespace Logkeeper.Feed.ViewRouting

/-! LKVIEW-ROUTING: scoped, interval-only directory lookup.

A projection of `Views::routing` in `keeper/src/store/owner/views.rs`, of
`OwnerJournals::routing` in `keeper/src/store/owner/incoming.rs`, and of
`Log::advance_routes` with `read_error` and `refusal` in
`src/log/advances.rs`.

A pool's current `Routes` holds the active leaves in a `BTreeMap` keyed by
range start (`starts`, ascending, with `leaf`), and the owner ranking of
every stream it knows (`owners`), computed once by `Views::install` as
`stream.owners(&members)` from the applied view's members. Keys, scopes and
keeper ids are numbers; a leaf starting at `s` covers `[s, s')` where `s'` is
the next start, and the last leaf is unbounded. A lookup interval is
`[k, e)`, with `e = none` unbounded. The request and reply codecs in
`proto/src/wire/{encode,decode}.rs` are covered by the round-trip test named
in the commit, not here. -/

structure Stream where
  scope : Nat
  start : Nat
  birth : Nat
  deriving DecidableEq, Repr

/-- `OwnerRoute`. -/
structure Route where
  stream : Stream
  owners : List Nat
  active : Bool
  deriving DecidableEq, Repr

/-- The current `Routes` of one pool. -/
structure Routes where
  epoch : Nat
  starts : List Nat
  leaf : Nat → Stream
  owners : Stream → Option (List Nat)

/-- `routes.owners[stream]`; an absent entry is treated as an empty ranking,
which the lookup refuses like an empty one. -/
def ownersOf (r : Routes) (st : Stream) : List Nat := (r.owners st).getD []

/-- `routes.active.get(&stream.range.start) == Some(stream)`. -/
def isActive (r : Routes) (st : Stream) : Bool :=
  decide (st.start ∈ r.starts ∧ r.leaf st.start = st)

/-! ## The interval scan -/

/-- Whether a leaf starting at `s` starts before the interval's end. -/
def beforeEnd : Option Nat → Nat → Bool
  | none, _ => true
  | some bound, s => decide (s < bound)

theorem beforeEnd_mono {e : Option Nat} {x y : Nat} (lt : x < y) (h : beforeEnd e y = true) :
    beforeEnd e x = true := by
  cases e with
  | none => rfl
  | some bound => exact decide_eq_true (Nat.lt_trans lt (of_decide_eq_true h))

/-- `routes.active.range(..=interval.start).next_back()` followed by
`range(first..)`: the ordered suffix starting at the last leaf whose start is
at most `k`, or `none` when no leaf starts at or below `k`. -/
def seek (k : Nat) : List Nat → Option (List Nat)
  | [] => none
  | s :: rest => if s ≤ k then some ((seek k rest).getD (s :: rest)) else none

/-- The leaves the loop emits before its `break`. -/
def emit (e : Option Nat) : List Nat → List Nat
  | [] => []
  | s :: rest => if beforeEnd e s = true then s :: emit e rest else []

/-- The entries of the ordered index the loop visits, including the one that
triggers the `break`. -/
def visits (e : Option Nat) : List Nat → Nat
  | [] => 0
  | s :: rest => if beforeEnd e s = true then visits e rest + 1 else 1

theorem seek_none {k : Nat} : ∀ {l : List Nat}, List.Pairwise (· < ·) l → seek k l = none →
    ∀ x ∈ l, k < x
  | [], _, _, _, m => by cases m
  | s :: rest, sorted, h, x, m => by
    obtain ⟨head, _⟩ := List.pairwise_cons.mp sorted
    by_cases le : s ≤ k
    · have step : seek k (s :: rest) = some ((seek k rest).getD (s :: rest)) := by
        show (if s ≤ k then some ((seek k rest).getD (s :: rest)) else none) = _
        rw [if_pos le]
      rw [step] at h
      cases h
    · have lt : k < s := Nat.not_le.mp le
      rcases List.mem_cons.mp m with same | inner
      · rw [same]
        exact lt
      · exact Nat.lt_trans lt (head x inner)

theorem seek_some {k : Nat} : ∀ {l t : List Nat}, List.Pairwise (· < ·) l → seek k l = some t →
    ∃ s rest, t = s :: rest ∧ s ≤ k ∧ (∀ x ∈ rest, k < x) ∧ (∀ x ∈ t, x ∈ l) ∧
      (∀ x ∈ l, x ∈ t ∨ x < s) ∧ List.Pairwise (· < ·) t
  | [], _, _, h => by cases h
  | s :: rest, t, sorted, h => by
    obtain ⟨head, tail⟩ := List.pairwise_cons.mp sorted
    by_cases le : s ≤ k
    · have step : seek k (s :: rest) = some ((seek k rest).getD (s :: rest)) := by
        show (if s ≤ k then some ((seek k rest).getD (s :: rest)) else none) = _
        rw [if_pos le]
      rw [step] at h
      have pick : (seek k rest).getD (s :: rest) = t := Option.some.inj h
      cases hr : seek k rest with
      | none =>
        rw [hr] at pick
        have shape : s :: rest = t := pick
        subst shape
        exact ⟨s, rest, rfl, le, seek_none tail hr, fun _ m => m, fun _ m => Or.inl m, sorted⟩
      | some found =>
        rw [hr] at pick
        have same : found = t := pick
        subst same
        obtain ⟨s', rest', shape, le', above, sub, cover, sorted'⟩ := seek_some tail hr
        refine ⟨s', rest', shape, le', above, fun x m => List.mem_cons.mpr (Or.inr (sub x m)), ?_, sorted'⟩
        intro x m
        rcases List.mem_cons.mp m with eq | inner
        · refine Or.inr ?_
          rw [eq]
          exact head s' (sub s' (by rw [shape]; exact List.mem_cons.mpr (Or.inl rfl)))
        · exact cover x inner
    · have step : seek k (s :: rest) = none := by
        show (if s ≤ k then some ((seek k rest).getD (s :: rest)) else none) = none
        rw [if_neg le]
      rw [step] at h
      cases h

theorem emit_sub {e : Option Nat} {s : Nat} : ∀ {l : List Nat}, s ∈ emit e l →
    s ∈ l ∧ beforeEnd e s = true
  | [], m => by
    have m' : s ∈ ([] : List Nat) := m
    cases m'
  | x :: rest, m => by
    by_cases b : beforeEnd e x = true
    · have step : emit e (x :: rest) = x :: emit e rest := by
        show (if beforeEnd e x = true then x :: emit e rest else []) = x :: emit e rest
        rw [if_pos b]
      rw [step] at m
      rcases List.mem_cons.mp m with same | inner
      · rw [same]
        exact ⟨List.mem_cons.mpr (Or.inl rfl), b⟩
      · obtain ⟨inRest, ok⟩ := emit_sub inner
        exact ⟨List.mem_cons.mpr (Or.inr inRest), ok⟩
    · have step : emit e (x :: rest) = [] := by
        show (if beforeEnd e x = true then x :: emit e rest else []) = []
        rw [if_neg b]
      rw [step] at m
      cases m

theorem emit_complete {e : Option Nat} {s : Nat} : ∀ {l : List Nat}, List.Pairwise (· < ·) l →
    s ∈ l → beforeEnd e s = true → s ∈ emit e l
  | [], _, m, _ => by cases m
  | x :: rest, sorted, m, b => by
    obtain ⟨head, tail⟩ := List.pairwise_cons.mp sorted
    by_cases bx : beforeEnd e x = true
    · have step : emit e (x :: rest) = x :: emit e rest := by
        show (if beforeEnd e x = true then x :: emit e rest else []) = x :: emit e rest
        rw [if_pos bx]
      rw [step]
      rcases List.mem_cons.mp m with same | inner
      · rw [same]
        exact List.mem_cons.mpr (Or.inl rfl)
      · exact List.mem_cons.mpr (Or.inr (emit_complete tail inner b))
    · rcases List.mem_cons.mp m with same | inner
      · rw [same] at b
        exact absurd b bx
      · exact absurd (beforeEnd_mono (head s inner) b) bx

/-- The scan stops at the first leaf past the interval: it visits at most one
entry beyond those it returns. -/
theorem visits_le (e : Option Nat) : ∀ l : List Nat, visits e l ≤ (emit e l).length + 1
  | [] => Nat.zero_le _
  | s :: rest => by
    by_cases b : beforeEnd e s = true
    · show (if beforeEnd e s = true then visits e rest + 1 else 1) ≤
        (if beforeEnd e s = true then s :: emit e rest else []).length + 1
      rewrite [if_pos b, if_pos b]
      exact Nat.succ_le_succ (visits_le e rest)
    · show (if beforeEnd e s = true then visits e rest + 1 else 1) ≤
        (if beforeEnd e s = true then s :: emit e rest else []).length + 1
      rewrite [if_neg b, if_neg b]
      exact Nat.le_refl _

/-- A leaf starting at `s` intersects `[k, e)`: it starts before `e`, and
every later start, hence its own end, lies above `k`. -/
structure Relevant (r : Routes) (k : Nat) (e : Option Nat) (s : Nat) : Prop where
  mem : s ∈ r.starts
  open_end : beforeEnd e s = true
  reaches : ∀ s' ∈ r.starts, s < s' → k < s'

/-- The scan returns exactly the leaves intersecting the interval. -/
theorem active_exact {r : Routes} {k : Nat} {e : Option Nat} {t : List Nat}
    (sorted : List.Pairwise (· < ·) r.starts) (hseek : seek k r.starts = some t) (s : Nat) :
    s ∈ emit e t ↔ Relevant r k e s := by
  obtain ⟨s0, rest, ht, le0, above, sub, cover, sortedT⟩ := seek_some sorted hseek
  have least : ∀ x ∈ t, s0 ≤ x := by
    intro x m
    have sortedCons : List.Pairwise (· < ·) (s0 :: rest) := by
      rw [← ht]
      exact sortedT
    rw [ht] at m
    rcases List.mem_cons.mp m with same | inner
    · exact Nat.le_of_eq same.symm
    · exact Nat.le_of_lt ((List.pairwise_cons.mp sortedCons).1 x inner)
  constructor
  · intro m
    obtain ⟨inT, ended⟩ := emit_sub m
    refine ⟨sub s inT, ended, fun s' m' lt => ?_⟩
    rcases cover s' m' with inT' | below0
    · rw [ht] at inT'
      rcases List.mem_cons.mp inT' with same | inner
      · rw [same] at lt
        exact absurd (Nat.lt_of_lt_of_le lt (least s inT)) (Nat.lt_irrefl s)
      · exact above s' inner
    · exact absurd (Nat.lt_of_lt_of_le (Nat.lt_trans lt below0) (least s inT)) (Nat.lt_irrefl s)
  · intro rel
    rcases cover s rel.mem with inT | below0
    · exact emit_complete sortedT inT rel.open_end
    · have s0In : s0 ∈ r.starts := sub s0 (by rw [ht]; exact List.mem_cons.mpr (Or.inl rfl))
      exact absurd (rel.reaches s0 s0In below0) (Nat.not_lt.mpr le0)

/-! ## Routes and held predecessors -/

/-- Push one route per stream, refusing an empty ranking. -/
def toRoutes (r : Routes) (active : Bool) : List Stream → Option (List Route)
  | [] => some []
  | st :: rest =>
    if ownersOf r st = [] then none
    else (toRoutes r active rest).map fun out => ⟨st, ownersOf r st, active⟩ :: out

/-- The `held` loop: skip active leaves and repeats, route every stream the
view still ranks, refuse a stream born after the applied epoch, and skip a
retired stream the view no longer knows. -/
def heldStreams (r : Routes) (seen : List Stream) : List Stream → Option (List Stream)
  | [] => some []
  | st :: rest =>
    if isActive r st = true ∨ st ∈ seen then heldStreams r seen rest
    else if (r.owners st).isSome = true then (heldStreams r (st :: seen) rest).map (st :: ·)
    else if r.epoch < st.birth then none
    else heldStreams r (st :: seen) rest

def assemble (epoch : Nat) : Option (List Route) → Option (List Route) → Option (Nat × List Route)
  | some a, some h => some (epoch, a ++ h)
  | _, _ => none

/-- `Views::routing` over a pool's current routes. -/
def routing (r : Routes) (k : Nat) (e : Option Nat) (held : List Stream) : Option (Nat × List Route) :=
  assemble r.epoch ((seek k r.starts).bind fun t => toRoutes r true ((emit e t).map r.leaf))
    ((heldStreams r [] held).bind (toRoutes r false))

theorem bind_some {α β : Type} {x : Option α} {f : α → Option β} {b : β} (h : x.bind f = some b) :
    ∃ a, x = some a ∧ f a = some b := by
  cases x with
  | none => cases h
  | some a => exact ⟨a, rfl, h⟩

theorem assemble_some {epoch v : Nat} {aOpt hOpt : Option (List Route)} {out : List Route}
    (h : assemble epoch aOpt hOpt = some (v, out)) :
    ∃ a hr, aOpt = some a ∧ hOpt = some hr ∧ v = epoch ∧ out = a ++ hr := by
  cases aOpt with
  | none => cases hOpt <;> cases h
  | some a =>
    cases hOpt with
    | none => cases h
    | some hr =>
      obtain ⟨hv, hout⟩ := Prod.mk.inj (Option.some.inj h)
      exact ⟨a, hr, rfl, rfl, hv.symm, hout.symm⟩

theorem toRoutes_some {r : Routes} {active : Bool} : ∀ {sts : List Stream} {out : List Route},
    toRoutes r active sts = some out →
    out.map Route.stream = sts ∧
      ∀ x ∈ out, x.owners = ownersOf r x.stream ∧ x.owners ≠ [] ∧ x.active = active := by
  intro sts
  induction sts with
  | nil =>
    intro out h
    have e : out = [] := (Option.some.inj h).symm
    subst e
    exact ⟨rfl, fun _ m => by cases m⟩
  | cons st rest ih =>
    intro out h
    have step : toRoutes r active (st :: rest) = if ownersOf r st = [] then none
        else (toRoutes r active rest).map fun tl => ⟨st, ownersOf r st, active⟩ :: tl := rfl
    rw [step] at h
    by_cases empty : ownersOf r st = []
    · rw [if_pos empty] at h
      cases h
    · rw [if_neg empty] at h
      cases hrest : toRoutes r active rest with
      | none =>
        rw [hrest] at h
        cases h
      | some tail =>
        rw [hrest] at h
        have e : (⟨st, ownersOf r st, active⟩ :: tail : List Route) = out := Option.some.inj h
        subst e
        obtain ⟨streams, each⟩ := ih hrest
        refine ⟨?_, ?_⟩
        · show st :: tail.map Route.stream = st :: rest
          rw [streams]
        · intro x m
          rcases List.mem_cons.mp m with same | inner
          · subst same
            exact ⟨rfl, empty, rfl⟩
          · exact each x inner

theorem heldStreams_some {r : Routes} : ∀ {held seen hs : List Stream}, heldStreams r seen held = some hs →
    (∀ st ∈ hs, st ∈ held ∧ isActive r st = false ∧ (r.owners st).isSome = true) ∧
    (∀ st ∈ held, isActive r st = false → st ∉ seen →
      ((r.owners st).isSome = true → st ∈ hs) ∧ ((r.owners st).isSome = false → st.birth ≤ r.epoch)) := by
  intro held
  induction held with
  | nil =>
    intro seen hs h
    have e : hs = [] := (Option.some.inj h).symm
    subst e
    exact ⟨fun _ m => (by cases m), fun _ m => by cases m⟩
  | cons st0 rest ih =>
    intro seen hs h
    have step : heldStreams r seen (st0 :: rest) =
        if isActive r st0 = true ∨ st0 ∈ seen then heldStreams r seen rest
        else if (r.owners st0).isSome = true then (heldStreams r (st0 :: seen) rest).map (st0 :: ·)
        else if r.epoch < st0.birth then none
        else heldStreams r (st0 :: seen) rest := rfl
    rw [step] at h
    by_cases passed : isActive r st0 = true ∨ st0 ∈ seen
    · rw [if_pos passed] at h
      obtain ⟨sound, complete⟩ := ih h
      refine ⟨fun st m => ?_, fun st m inactive fresh => ?_⟩
      · obtain ⟨inRest, props⟩ := sound st m
        exact ⟨List.mem_cons.mpr (Or.inr inRest), props⟩
      · rcases List.mem_cons.mp m with same | inner
        · subst same
          exfalso
          rcases passed with act | seenIt
          · rw [inactive] at act
            cases act
          · exact fresh seenIt
        · exact complete st inner inactive fresh
    · rw [if_neg passed] at h
      have inactive0 : isActive r st0 = false := by
        cases hb : isActive r st0 with
        | false => rfl
        | true => exact (passed (Or.inl hb)).elim
      by_cases known : (r.owners st0).isSome = true
      · rw [if_pos known] at h
        cases hrest : heldStreams r (st0 :: seen) rest with
        | none =>
          rw [hrest] at h
          cases h
        | some tail =>
          rw [hrest] at h
          have e : st0 :: tail = hs := Option.some.inj h
          subst e
          obtain ⟨sound, complete⟩ := ih hrest
          refine ⟨fun st m => ?_, fun st m inactive fresh => ?_⟩
          · rcases List.mem_cons.mp m with same | inner
            · rw [same]
              exact ⟨List.mem_cons.mpr (Or.inl rfl), inactive0, known⟩
            · obtain ⟨inRest, props⟩ := sound st inner
              exact ⟨List.mem_cons.mpr (Or.inr inRest), props⟩
          · by_cases same : st = st0
            · rw [same]
              refine ⟨fun _ => List.mem_cons.mpr (Or.inl rfl), fun unk => ?_⟩
              rw [known] at unk
              cases unk
            · rcases List.mem_cons.mp m with eq | inner
              · exact absurd eq same
              · have fresh' : st ∉ st0 :: seen := fun m' => by
                  rcases List.mem_cons.mp m' with eq | inSeen
                  · exact same eq
                  · exact fresh inSeen
                obtain ⟨routed, born⟩ := complete st inner inactive fresh'
                exact ⟨fun kn => List.mem_cons.mpr (Or.inr (routed kn)), born⟩
      · rw [if_neg known] at h
        by_cases ahead : r.epoch < st0.birth
        · rw [if_pos ahead] at h
          cases h
        · rw [if_neg ahead] at h
          obtain ⟨sound, complete⟩ := ih h
          refine ⟨fun st m => ?_, fun st m inactive fresh => ?_⟩
          · obtain ⟨inRest, props⟩ := sound st m
            exact ⟨List.mem_cons.mpr (Or.inr inRest), props⟩
          · by_cases same : st = st0
            · rw [same]
              exact ⟨fun kn => absurd kn known, fun _ => Nat.not_lt.mp ahead⟩
            · rcases List.mem_cons.mp m with eq | inner
              · exact absurd eq same
              · have fresh' : st ∉ st0 :: seen := fun m' => by
                  rcases List.mem_cons.mp m' with eq | inSeen
                  · exact same eq
                  · exact fresh inSeen
                exact complete st inner inactive fresh'

theorem routing_some {r : Routes} {k : Nat} {e : Option Nat} {held : List Stream} {v : Nat}
    {out : List Route} (h : routing r k e held = some (v, out)) :
    v = r.epoch ∧ ∃ t a hs hr, seek k r.starts = some t ∧ toRoutes r true ((emit e t).map r.leaf) = some a ∧
      heldStreams r [] held = some hs ∧ toRoutes r false hs = some hr ∧ out = a ++ hr := by
  unfold routing at h
  obtain ⟨a, hr, ha, hh, hv, hout⟩ := assemble_some h
  obtain ⟨t, hseek, ht⟩ := bind_some ha
  obtain ⟨hs, hhs, hhr⟩ := bind_some hh
  exact ⟨hv, t, a, hs, hr, hseek, ht, hhs, hhr, hout⟩

/-- A successful lookup carries the applied epoch and that view's ranking,
returns exactly the active leaves intersecting the interval, and returns
every held stream the view still ranks as an inactive route. A held stream
the view does not know was born no later than the applied epoch: a cursor
from a newer view makes the lookup unavailable instead of being dropped. -/
theorem routing_sound {r : Routes} {k : Nat} {e : Option Nat} {held : List Stream} {v : Nat}
    {out : List Route} (sorted : List.Pairwise (· < ·) r.starts) (h : routing r k e held = some (v, out)) :
    v = r.epoch ∧
    (∀ x ∈ out, x.owners = ownersOf r x.stream ∧ x.owners ≠ []) ∧
    (∀ x ∈ out, x.active = true → ∃ s, x.stream = r.leaf s ∧ Relevant r k e s) ∧
    (∀ s, Relevant r k e s → ∃ x ∈ out, x.stream = r.leaf s ∧ x.active = true) ∧
    (∀ x ∈ out, x.active = false →
      x.stream ∈ held ∧ isActive r x.stream = false ∧ (r.owners x.stream).isSome = true) ∧
    (∀ st ∈ held, isActive r st = false → (r.owners st).isSome = true →
      ∃ x ∈ out, x.stream = st ∧ x.active = false) ∧
    (∀ st ∈ held, isActive r st = false → (r.owners st).isSome = false → st.birth ≤ r.epoch) := by
  obtain ⟨hv, t, a, hs, hr, hseek, ha, hh, hhr, hout⟩ := routing_some h
  obtain ⟨aStreams, aEach⟩ := toRoutes_some ha
  obtain ⟨hStreams, hEach⟩ := toRoutes_some hhr
  obtain ⟨hSound, hComplete⟩ := heldStreams_some hh
  have noneSeen : ∀ st : Stream, st ∉ ([] : List Stream) := fun _ c => by cases c
  subst hout
  refine ⟨hv, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro x m
    rcases List.mem_append.mp m with inA | inH
    · exact ⟨(aEach x inA).1, (aEach x inA).2.1⟩
    · exact ⟨(hEach x inH).1, (hEach x inH).2.1⟩
  · intro x m act
    rcases List.mem_append.mp m with inA | inH
    · have sm : x.stream ∈ (emit e t).map r.leaf := by
        rw [← aStreams]
        exact List.mem_map.mpr ⟨x, inA, rfl⟩
      obtain ⟨s, sm', se⟩ := List.mem_map.mp sm
      exact ⟨s, se.symm, (active_exact sorted hseek s).mp sm'⟩
    · rw [(hEach x inH).2.2] at act
      cases act
  · intro s rel
    have sm : r.leaf s ∈ a.map Route.stream := by
      rw [aStreams]
      exact List.mem_map.mpr ⟨s, (active_exact sorted hseek s).mpr rel, rfl⟩
    obtain ⟨x, xm, xe⟩ := List.mem_map.mp sm
    exact ⟨x, List.mem_append.mpr (Or.inl xm), xe, (aEach x xm).2.2⟩
  · intro x m inact
    rcases List.mem_append.mp m with inA | inH
    · rw [(aEach x inA).2.2] at inact
      cases inact
    · have sm : x.stream ∈ hs := by
        rw [← hStreams]
        exact List.mem_map.mpr ⟨x, inH, rfl⟩
      exact hSound x.stream sm
  · intro st m inactive kn
    have sm : st ∈ hr.map Route.stream := by
      rw [hStreams]
      exact (hComplete st m inactive (noneSeen st)).1 kn
    obtain ⟨x, xm, xe⟩ := List.mem_map.mp sm
    exact ⟨x, List.mem_append.mpr (Or.inr xm), xe, (hEach x xm).2.2⟩
  · intro st m inactive unk
    exact (hComplete st m inactive (noneSeen st)).2 unk

/-- The scan visits at most one leaf beyond those intersecting the interval. -/
theorem routing_bounded_scan {r : Routes} {k : Nat} {t : List Nat} (e : Option Nat)
    (_ : seek k r.starts = some t) : visits e t ≤ (emit e t).length + 1 :=
  visits_le e t

/-! ## Scope and availability -/

inductive Reply where
  | notInScope
  | malformed
  | unavailable
  | routes (view : Nat) (out : List Route)
  deriving DecidableEq, Repr

def finish : Option (Nat × List Route) → Reply
  | some (v, out) => .routes v out
  | none => .unavailable

/-- `OwnerJournals::routing`: the caller's authenticated scope must be the
requested one, held cursors must name that scope, and only that scope's
applied view is consulted. -/
def lookup (views : Nat → Option Routes) (caller scope k : Nat) (e : Option Nat) (held : List Stream) :
    Reply :=
  if caller = scope then
    if ∀ st ∈ held, st.scope = scope then
      finish ((views scope).bind fun r => routing r k e held)
    else .malformed
  else .notInScope

theorem finish_routes {o : Option (Nat × List Route)} {v : Nat} {out : List Route}
    (h : finish o = .routes v out) : o = some (v, out) := by
  cases o with
  | none => cases h
  | some p =>
    obtain ⟨v', out'⟩ := p
    cases h
    rfl

theorem lookup_routes {views : Nat → Option Routes} {caller scope k : Nat} {e : Option Nat}
    {held : List Stream} {v : Nat} {out : List Route}
    (h : lookup views caller scope k e held = .routes v out) :
    caller = scope ∧ (∀ st ∈ held, st.scope = scope) ∧
      ∃ r, views scope = some r ∧ routing r k e held = some (v, out) := by
  unfold lookup at h
  by_cases same : caller = scope
  · rw [if_pos same] at h
    by_cases inScope : ∀ st ∈ held, st.scope = scope
    · rw [if_pos inScope] at h
      obtain ⟨r, hv, hr⟩ := bind_some (finish_routes h)
      exact ⟨same, inScope, r, hv, hr⟩
    · rw [if_neg inScope] at h
      cases h
  · rw [if_neg same] at h
    cases h

/-- A lookup for a missing view is unavailable; it never synthesizes a route. -/
theorem missing_view_unavailable {views : Nat → Option Routes} {caller scope k : Nat}
    {e : Option Nat} {held : List Stream} (missing : views scope = none) (v : Nat) (out : List Route) :
    lookup views caller scope k e held ≠ .routes v out := by
  intro h
  obtain ⟨_, _, r, hv, _⟩ := lookup_routes h
  rw [missing] at hv
  cases hv

/-- Every route of a reply belongs to the caller's own scope and carries the
applied epoch and its ranking. -/
theorem lookup_scoped {views : Nat → Option Routes} {caller scope k : Nat} {e : Option Nat}
    {held : List Stream} {v : Nat} {out : List Route}
    (wf : ∀ r, views scope = some r →
      List.Pairwise (· < ·) r.starts ∧ ∀ s ∈ r.starts, (r.leaf s).scope = scope)
    (h : lookup views caller scope k e held = .routes v out) :
    caller = scope ∧ ∃ r, views scope = some r ∧ v = r.epoch ∧
      ∀ x ∈ out, x.stream.scope = scope ∧ x.owners = ownersOf r x.stream := by
  obtain ⟨same, heldOk, r, hv, hr⟩ := lookup_routes h
  obtain ⟨sorted, leaves⟩ := wf r hv
  obtain ⟨epoch, owners, activeSound, _, heldSound, _, _⟩ := routing_sound sorted hr
  refine ⟨same, r, hv, epoch, fun x m => ⟨?_, (owners x m).1⟩⟩
  cases hx : x.active with
  | true =>
    obtain ⟨s, xs, rel⟩ := activeSound x m hx
    rw [xs]
    exact leaves s rel.mem
  | false => exact heldOk x.stream (heldSound x m hx).1

/-! ## The client -/

/-- One seed keeper's answer to `AdvanceRoutes`. -/
inductive Answer where
  | routes (v : Nat) (out : List Route)
  | unavailable
  | invalid
  | unreachable
  deriving DecidableEq, Repr

inductive Outcome where
  | ok (v : Nat) (out : List Route)
  | busy
  | unreachable
  | corrupted
  deriving DecidableEq, Repr

/-- `Log::advance_routes` after `read_error` and `refusal`: the first routes
answer wins, `Refused(Unavailable)` records a retryable `Busy`, a port error
keeps the current failure, and any other reply is `Corrupted`. -/
def client : Outcome → List Answer → Outcome
  | fallback, [] => fallback
  | _, .routes v out :: _ => .ok v out
  | _, .unavailable :: rest => client .busy rest
  | _, .invalid :: _ => .corrupted
  | fallback, .unreachable :: rest => client fallback rest

/-- The client returns only a routing some seed keeper answered. -/
theorem client_ok {v : Nat} {out : List Route} : ∀ (as : List Answer) (f : Outcome),
    (f = .busy ∨ f = .unreachable) → client f as = .ok v out → Answer.routes v out ∈ as
  | [], f, fails, h => by
    rcases fails with b | u
    · subst b
      cases h
    · subst u
      cases h
  | .routes v' out' :: _, _, _, h => by
    have e : Outcome.ok v' out' = Outcome.ok v out := h
    cases e
    exact List.mem_cons.mpr (Or.inl rfl)
  | .unavailable :: rest, _, _, h =>
    List.mem_cons.mpr (Or.inr (client_ok rest .busy (Or.inl rfl) h))
  | .invalid :: _, _, _, h => by
    have e : Outcome.corrupted = Outcome.ok v out := h
    cases e
  | .unreachable :: rest, f, fails, h =>
    List.mem_cons.mpr (Or.inr (client_ok rest f fails h))

/-- An unavailable view is retryable: when every seed answers unavailable or
is unreachable, and one answered unavailable, the lookup is `Busy`. -/
theorem client_busy : ∀ (as : List Answer) (f : Outcome),
    (∀ a ∈ as, a = .unavailable ∨ a = .unreachable) → (Answer.unavailable ∈ as ∨ f = .busy) →
    client f as = .busy
  | [], _, _, seen => by
    rcases seen with m | b
    · cases m
    · exact b
  | a :: rest, f, each, seen => by
    have tail : ∀ a' ∈ rest, a' = .unavailable ∨ a' = .unreachable :=
      fun a' m => each a' (List.mem_cons.mpr (Or.inr m))
    rcases each a (List.mem_cons.mpr (Or.inl rfl)) with ha | ha
    · subst ha
      exact client_busy rest .busy tail (Or.inr rfl)
    · subst ha
      have seen' : Answer.unavailable ∈ rest ∨ f = .busy := by
        rcases seen with m | b
        · rcases List.mem_cons.mp m with eq | m'
          · cases eq
          · exact Or.inl m'
        · exact Or.inr b
      exact client_busy rest f tail seen'

/-! ## Mutation controls -/

section Controls

def leafOf (s : Nat) : Stream := ⟨1, s, 2⟩

/-- A pool at epoch 2 with leaves at 0, 10 and 20, whose closed predecessor
`pred` (born at 1) is still ranked. -/
def sample : Routes :=
  ⟨2, [0, 10, 20], leafOf, fun st => if st.birth ≤ 2 then some [7] else none⟩

def pred : Stream := ⟨1, 0, 1⟩

def sampleViews : Nat → Option Routes := fun n => if n = 1 then some sample else none

/-- Look up another scope: skip the caller-scope check. -/
def lookupAnyScope (views : Nat → Option Routes) (scope k : Nat) (e : Option Nat) (held : List Stream) :
    Reply :=
  finish ((views scope).bind fun r => routing r k e held)

/-- Scan every range for one bounded interval. -/
def visitsAll (_ : Option Nat) (l : List Nat) : Nat := l.length

/-- Drop a held predecessor. -/
def routingDropping (r : Routes) (k : Nat) (e : Option Nat) (_ : List Stream) : Option (Nat × List Route) :=
  routing r k e []

/-- Synthesize an active route for a missing view. -/
def lookupSynth (views : Nat → Option Routes) (caller scope k : Nat) (e : Option Nat) (held : List Stream) :
    Reply :=
  match views scope with
  | none => .routes 0 [⟨⟨scope, k, 1⟩, [], true⟩]
  | some _ => lookup views caller scope k e held

theorem control_routing :
    -- another pool's routes reach a caller from pool 2
    (lookupAnyScope sampleViews 1 0 (some 5) [] = .routes 2 [⟨leafOf 0, [7], true⟩] ∧
      lookup sampleViews 2 1 0 (some 5) [] = .notInScope) ∧
    -- scanning every range visits more than one entry past the intersecting leaf
    (visitsAll (some 5) [0, 10, 20] = 3 ∧ visits (some 5) [0, 10, 20] = 2 ∧
      (emit (some 5) [0, 10, 20]).length + 1 = 2) ∧
    -- the held predecessor disappears from the routing
    (routingDropping sample 0 (some 5) [pred] = some (2, [⟨leafOf 0, [7], true⟩]) ∧
      routing sample 0 (some 5) [pred] = some (2, [⟨leafOf 0, [7], true⟩, ⟨pred, [7], false⟩])) ∧
    -- a missing view yields a synthesized active route
    (lookupSynth sampleViews 3 3 0 none [] = .routes 0 [⟨⟨3, 0, 1⟩, [], true⟩] ∧
      lookup sampleViews 3 3 0 none [] = .unavailable) := by
  decide

end Controls

end Logkeeper.Feed.ViewRouting
