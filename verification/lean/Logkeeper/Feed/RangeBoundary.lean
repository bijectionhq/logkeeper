namespace Logkeeper.Feed.RangeBoundary

/-! LKVIEW-RANGE: durable boundaries and terminal pages.

A projection of
* `RangeChange::valid` and `partition` (`proto/src/directory/view.rs`);
* `SourceRoutes::apply` and `Plan::decode` (`keeper/src/store/source_routes.rs`);
* `StreamWal::{stage,prepare_backfill,head}` (`keeper/src/store/source_wal.rs`);
* `OwnerStream::{mark,has_markers,has_predecessor_marks,close}`
  (`keeper/src/advances/owner.rs`) and the `opens_after_markers`, `Starts`
  and closing-page branches of `OwnerJournals::{receive,page}`
  (`keeper/src/store/owner/incoming.rs`), driven by `finish_range`
  (`server/src/forwarding.rs`).

Keys, offsets, stream digests and source incarnations are numbers. A source
incarnation's birth epoch is `incarnation >> 64`. The bounded closure check
of `has_predecessor_marks` returns `true` only after it has checked every
member (LKVIEW-BOUNDED-CERTIFICATION, `Feed/OwnerCertification.lean`); it
appears here as the whole check. The owner-journal compaction of boundaries
and terminal starts is exercised by the Rust test named in the commit; the
post-closure retention of a closed predecessor is LKVIEW-PREDECESSOR-RETENTION
(`Feed/PredecessorRetention.lean`). -/

theorem and_true {a b : Bool} (h : (a && b) = true) : a = true ∧ b = true := by
  cases a with
  | false => cases h
  | true => exact ⟨rfl, h⟩

theorem all_mem {α : Type} {p : α → Bool} : ∀ {l : List α}, l.all p = true → ∀ x ∈ l, p x = true
  | [], _, _, m => by cases m
  | a :: rest, h, x, m => by
    have h' : (p a && rest.all p) = true := h
    obtain ⟨ha, hr⟩ := and_true h'
    rcases List.mem_cons.mp m with same | inner
    · rw [same]
      exact ha
    · exact all_mem hr x inner

theorem bind_some {α β : Type} {x : Option α} {f : α → Option β} {b : β} (h : x.bind f = some b) :
    ∃ a, x = some a ∧ f a = some b := by
  cases x with
  | none => cases h
  | some a => exact ⟨a, rfl, h⟩

theorem map_some {α β : Type} {x : Option α} {f : α → β} {b : β} (h : x.map f = some b) :
    ∃ a, x = some a ∧ f a = b := by
  cases x with
  | none => cases h
  | some a => exact ⟨a, rfl, Option.some.inj h⟩

/-! ## A signed split or merge replaces one interval -/

structure Range where
  start : Nat
  stop : Option Nat
  birth : Nat
  deriving DecidableEq, Repr

/-- Every bound in `L` lies above `k`; `none` is unbounded. -/
abbrev ends (L : Option Nat) (k : Nat) : Prop := ∀ s, L = some s → k < s

/-- `FeedKeyRange::contains`. -/
structure Covers (r : Range) (k : Nat) : Prop where
  low : r.start ≤ k
  high : ends r.stop k

/-- `FeedKeyRange::valid`. -/
def validR (r : Range) : Bool :=
  match r.stop with
  | none => true
  | some s => decide (r.start < s)

theorem validR_lt {r : Range} {s : Nat} (v : validR r = true) (h : r.stop = some s) : r.start < s := by
  unfold validR at v
  rw [h] at v
  exact of_decide_eq_true v

/-- The `windows(2)` check of `partition`: each range ends where the next starts. -/
def chained : List Range → Bool
  | a :: b :: rest => decide (a.stop = some b.start) && chained (b :: rest)
  | _ => true

def lastStop : Range → List Range → Option Nat
  | a, [] => a.stop
  | _, b :: rest => lastStop b rest

def fits (epoch : Nat) (r : Range) : Bool :=
  decide (0 < r.birth) && decide (r.birth ≤ epoch) && validR r

/-- `partition`: the covered interval of a chained list of valid ranges. -/
def span : List Range → Nat → Option (Nat × Option Nat)
  | [], _ => none
  | a :: rest, epoch =>
    if ((a :: rest).all (fits epoch) && chained (a :: rest)) = true then some (a.start, lastStop a rest)
    else none

def shape (before after : List Range) : Bool :=
  (before.length == 1 && after.length == 2) || (before.length == 2 && after.length == 1)

/-- `RangeChange::valid`: a one-to-two split or two-to-one merge at `view`
whose successors are born at `view` and whose two sides span the same
interval. -/
def changeValid (view : Nat) (before after : List Range) : Bool :=
  decide (1 < view) && shape before after && after.all (fun r => decide (r.birth = view)) &&
    ((span before (view - 1)).isSome && decide (span before (view - 1) = span after view))

theorem span_some {rs : List Range} {epoch x : Nat} {L : Option Nat} (h : span rs epoch = some (x, L)) :
    ∃ a rest, rs = a :: rest ∧ x = a.start ∧ L = lastStop a rest ∧
      (∀ r ∈ rs, validR r = true) ∧ chained rs = true := by
  cases rs with
  | nil => cases h
  | cons a rest =>
    by_cases ok : ((a :: rest).all (fits epoch) && chained (a :: rest)) = true
    · have step : span (a :: rest) epoch = some (a.start, lastStop a rest) := by
        show (if ((a :: rest).all (fits epoch) && chained (a :: rest)) = true
          then some (a.start, lastStop a rest) else none) = _
        rw [if_pos ok]
      rw [step] at h
      obtain ⟨hx, hL⟩ := Prod.mk.inj (Option.some.inj h)
      obtain ⟨allFit, ch⟩ := and_true ok
      refine ⟨a, rest, rfl, hx.symm, hL.symm, fun r m => ?_, ch⟩
      have fit : fits epoch r = true := all_mem allFit r m
      have parts : ((decide (0 < r.birth) && decide (r.birth ≤ epoch)) && validR r) = true := fit
      exact (and_true parts).2
    · have step : span (a :: rest) epoch = none := by
        show (if ((a :: rest).all (fits epoch) && chained (a :: rest)) = true
          then some (a.start, lastStop a rest) else none) = none
        rw [if_neg ok]
      rw [step] at h
      cases h

theorem start_lt_last : ∀ (a : Range) (rest : List Range), (∀ r ∈ a :: rest, validR r = true) →
    chained (a :: rest) = true → ∀ s, lastStop a rest = some s → a.start < s
  | a, [], valid, _, _, h => validR_lt (valid a (List.mem_cons.mpr (Or.inl rfl))) h
  | a, b :: rest, valid, ch, s, h => by
    have ch2 : (decide (a.stop = some b.start) && chained (b :: rest)) = true := ch
    obtain ⟨link, ch'⟩ := and_true ch2
    have ab : a.start < b.start :=
      validR_lt (valid a (List.mem_cons.mpr (Or.inl rfl))) (of_decide_eq_true link)
    have valid' : ∀ r ∈ b :: rest, validR r = true := fun r m => valid r (List.mem_cons.mpr (Or.inr m))
    exact Nat.lt_trans ab (start_lt_last b rest valid' ch' s h)

theorem head_le : ∀ (a : Range) (rest : List Range), (∀ r ∈ a :: rest, validR r = true) →
    chained (a :: rest) = true → ∀ r ∈ a :: rest, a.start ≤ r.start
  | a, [], _, _, r, m => by
    rcases List.mem_cons.mp m with same | inner
    · exact Nat.le_of_eq (congrArg Range.start same.symm)
    · cases inner
  | a, b :: rest, valid, ch, r, m => by
    have ch2 : (decide (a.stop = some b.start) && chained (b :: rest)) = true := ch
    obtain ⟨link, ch'⟩ := and_true ch2
    have ab : a.start < b.start :=
      validR_lt (valid a (List.mem_cons.mpr (Or.inl rfl))) (of_decide_eq_true link)
    have valid' : ∀ r ∈ b :: rest, validR r = true := fun r m => valid r (List.mem_cons.mpr (Or.inr m))
    rcases List.mem_cons.mp m with same | inner
    · exact Nat.le_of_eq (congrArg Range.start same.symm)
    · exact Nat.le_trans (Nat.le_of_lt ab) (head_le b rest valid' ch' r inner)

/-- A chained list of valid ranges covers exactly its span. -/
theorem cover : ∀ (a : Range) (rest : List Range), (∀ r ∈ a :: rest, validR r = true) →
    chained (a :: rest) = true → ∀ k, (∃ r ∈ a :: rest, Covers r k) ↔ (a.start ≤ k ∧ ends (lastStop a rest) k)
  | a, [], _, _, k => by
    constructor
    · intro ⟨r, m, c⟩
      rcases List.mem_cons.mp m with same | inner
      · rw [same] at c
        exact ⟨c.low, c.high⟩
      · cases inner
    · intro ⟨lo, hi⟩
      exact ⟨a, List.mem_cons.mpr (Or.inl rfl), ⟨lo, hi⟩⟩
  | a, b :: rest, valid, ch, k => by
    have ch2 : (decide (a.stop = some b.start) && chained (b :: rest)) = true := ch
    obtain ⟨link, ch'⟩ := and_true ch2
    have stopB : a.stop = some b.start := of_decide_eq_true link
    have valid' : ∀ r ∈ b :: rest, validR r = true := fun r m => valid r (List.mem_cons.mpr (Or.inr m))
    have ab : a.start < b.start := validR_lt (valid a (List.mem_cons.mpr (Or.inl rfl))) stopB
    have ih := cover b rest valid' ch' k
    constructor
    · intro ⟨r, m, c⟩
      rcases List.mem_cons.mp m with same | inner
      · rw [same] at c
        have kb : k < b.start := c.high b.start stopB
        exact ⟨c.low, fun s hs => Nat.lt_trans kb (start_lt_last b rest valid' ch' s hs)⟩
      · obtain ⟨lo, hi⟩ := ih.mp ⟨r, inner, c⟩
        exact ⟨Nat.le_trans (Nat.le_of_lt ab) lo, hi⟩
    · intro ⟨lo, hi⟩
      by_cases kb : k < b.start
      · refine ⟨a, List.mem_cons.mpr (Or.inl rfl), ⟨lo, fun s hs => ?_⟩⟩
        rw [stopB] at hs
        rw [← Option.some.inj hs]
        exact kb
      · obtain ⟨r, m, c⟩ := ih.mpr ⟨Nat.not_lt.mp kb, hi⟩
        exact ⟨r, List.mem_cons.mpr (Or.inr m), c⟩

/-- No key lies in two ranges of a chained list. -/
theorem unique : ∀ (a : Range) (rest : List Range), (∀ r ∈ a :: rest, validR r = true) →
    chained (a :: rest) = true → ∀ k r₁ r₂, r₁ ∈ a :: rest → r₂ ∈ a :: rest →
      Covers r₁ k → Covers r₂ k → r₁ = r₂
  | a, [], _, _, _, r₁, r₂, m₁, m₂, _, _ => by
    rcases List.mem_cons.mp m₁ with e₁ | i₁
    · rcases List.mem_cons.mp m₂ with e₂ | i₂
      · exact e₁.trans e₂.symm
      · cases i₂
    · cases i₁
  | a, b :: rest, valid, ch, k, r₁, r₂, m₁, m₂, c₁, c₂ => by
    have ch2 : (decide (a.stop = some b.start) && chained (b :: rest)) = true := ch
    obtain ⟨link, ch'⟩ := and_true ch2
    have stopB : a.stop = some b.start := of_decide_eq_true link
    have valid' : ∀ r ∈ b :: rest, validR r = true := fun r m => valid r (List.mem_cons.mpr (Or.inr m))
    have tailAbove : ∀ r ∈ b :: rest, Covers r k → ¬ Covers a k := fun r m c ca =>
      Nat.lt_irrefl k (Nat.lt_of_lt_of_le (ca.high b.start stopB)
        (Nat.le_trans (head_le b rest valid' ch' r m) c.low))
    rcases List.mem_cons.mp m₁ with e₁ | i₁
    · rcases List.mem_cons.mp m₂ with e₂ | i₂
      · exact e₁.trans e₂.symm
      · rw [e₁] at c₁
        exact absurd c₁ (tailAbove r₂ i₂ c₂)
    · rcases List.mem_cons.mp m₂ with e₂ | i₂
      · rw [e₂] at c₂
        exact absurd c₂ (tailAbove r₁ i₁ c₁)
      · exact unique b rest valid' ch' k r₁ r₂ i₁ i₂ c₁ c₂

/-- A valid signed split or merge replaces exactly the same interval: a key
lies in some predecessor iff it lies in some successor, and on each side in
exactly one range. -/
theorem same_interval {view : Nat} {before after : List Range} (h : changeValid view before after = true)
    (k : Nat) :
    ((∃ r ∈ before, Covers r k) ↔ (∃ r ∈ after, Covers r k)) ∧
    (∀ r₁ ∈ before, ∀ r₂ ∈ before, Covers r₁ k → Covers r₂ k → r₁ = r₂) ∧
    (∀ r₁ ∈ after, ∀ r₂ ∈ after, Covers r₁ k → Covers r₂ k → r₁ = r₂) := by
  have parts : ((decide (1 < view) && shape before after && after.all (fun r => decide (r.birth = view))) &&
      ((span before (view - 1)).isSome && decide (span before (view - 1) = span after view))) = true := h
  obtain ⟨_, spans⟩ := and_true parts
  obtain ⟨present, same⟩ := and_true spans
  have eq : span before (view - 1) = span after view := of_decide_eq_true same
  cases hb : span before (view - 1) with
  | none =>
    rw [hb] at present
    cases present
  | some p =>
    obtain ⟨x, L⟩ := p
    have ha : span after view = some (x, L) := eq.symm.trans hb
    obtain ⟨a, rest, hb', hx, hL, valid, ch⟩ := span_some hb
    obtain ⟨a', rest', ha', hx', hL', valid', ch'⟩ := span_some ha
    subst hb'
    subst ha'
    refine ⟨?_, fun r₁ m₁ r₂ m₂ c₁ c₂ => unique a rest valid ch k r₁ r₂ m₁ m₂ c₁ c₂,
      fun r₁ m₁ r₂ m₂ c₁ c₂ => unique a' rest' valid' ch' k r₁ r₂ m₁ m₂ c₁ c₂⟩
    rw [cover a rest valid ch k, cover a' rest' valid' ch' k, ← hx, ← hL, ← hx', ← hL']

/-! ## One durable cut per source and transition -/

structure Boundary where
  offset : Nat
  atUs : Int
  view : Nat
  deriving DecidableEq, Repr

structure Bounds where
  after : Nat
  through : Option Boundary
  deriving DecidableEq, Repr

def emptyBounds : Bounds := ⟨0, none⟩

/-- A source's durable range plan. `streams` maps a stream digest to its bounds. -/
structure Plan where
  view : Nat
  cut : Nat
  transition : Nat
  streams : Nat → Option Bounds
  failed : Bool

def update (m : Nat → Option Bounds) (x : Nat) (b : Bounds) : Nat → Option Bounds :=
  fun y => if y = x then some b else m y

theorem update_same (m : Nat → Option Bounds) (x : Nat) (b : Bounds) : update m x b x = some b := by
  show (if x = x then some b else m x) = some b
  rw [if_pos rfl]

theorem update_other {m : Nat → Option Bounds} {x y : Nat} {b : Bounds} (ne : y ≠ x) :
    update m x b y = m y := by
  show (if y = x then some b else m y) = m y
  rw [if_neg ne]

/-- `streams.entry(..).or_default()`. -/
def cur (m : Nat → Option Bounds) (x : Nat) : Bounds := (m x).getD emptyBounds

def fenced (cut : Nat) (atUs : Int) (view : Nat) (b : Bounds) : Bounds := ⟨b.after, some ⟨cut, atUs, view⟩⟩

/-- The predecessor loop of `SourceRoutes::apply`. -/
def fencePreds (cut : Nat) (atUs : Int) (view : Nat) : List Nat → (Nat → Option Bounds) →
    Option (Nat → Option Bounds)
  | [], m => some m
  | p :: ps, m =>
    if (cur m p).through.isSome = true ∨ cut < (cur m p).after then none
    else fencePreds cut atUs view ps (update m p (fenced cut atUs view (cur m p)))

/-- The successor loop of `SourceRoutes::apply`. -/
def openSuccs (cut : Nat) : List Nat → (Nat → Option Bounds) → Option (Nat → Option Bounds)
  | [], m => some m
  | s :: ss, m => if (m s).isSome = true then none else openSuccs cut ss (update m s ⟨cut, none⟩)

/-- The fresh-transition branch of `SourceRoutes::apply`, with the sampled
WAL cut `(cut, atUs)`. -/
def stepApply (plan : Plan) (view digest : Nat) (preds succs : List Nat) (cut : Nat) (atUs : Int) :
    Option Plan :=
  if cut < plan.cut then none
  else (fencePreds cut atUs view preds plan.streams).bind fun m =>
    (openSuccs cut succs m).map fun m' => ⟨view, cut, digest, m', false⟩

theorem fence_cons {cut : Nat} {atUs : Int} {view p : Nat} {ps : List Nat} {m m' : Nat → Option Bounds}
    (h : fencePreds cut atUs view (p :: ps) m = some m') :
    (cur m p).through.isSome ≠ true ∧ (cur m p).after ≤ cut ∧
      fencePreds cut atUs view ps (update m p (fenced cut atUs view (cur m p))) = some m' := by
  have step : fencePreds cut atUs view (p :: ps) m =
      if (cur m p).through.isSome = true ∨ cut < (cur m p).after then none
      else fencePreds cut atUs view ps (update m p (fenced cut atUs view (cur m p))) := rfl
  rw [step] at h
  by_cases bad : (cur m p).through.isSome = true ∨ cut < (cur m p).after
  · rw [if_pos bad] at h
    cases h
  · rw [if_neg bad] at h
    exact ⟨fun t => bad (Or.inl t), Nat.not_lt.mp (fun lt => bad (Or.inr lt)), h⟩

theorem fence_keeps {cut : Nat} {atUs : Int} {view : Nat} : ∀ {ps : List Nat} {m m' : Nat → Option Bounds},
    fencePreds cut atUs view ps m = some m' → ∀ x, (cur m x).through.isSome = true → m' x = m x := by
  intro ps
  induction ps with
  | nil =>
    intro m m' h x _
    have e : m = m' := Option.some.inj h
    rw [e]
  | cons p ps ih =>
    intro m m' h x closed
    obtain ⟨free, _, rest⟩ := fence_cons h
    have ne : x ≠ p := fun e => free (by rewrite [← e]; exact closed)
    have same : update m p (fenced cut atUs view (cur m p)) x = m x := update_other ne
    have closed1 : (cur (update m p (fenced cut atUs view (cur m p))) x).through.isSome = true := by
      show ((update m p (fenced cut atUs view (cur m p)) x).getD emptyBounds).through.isSome = true
      rewrite [same]
      exact closed
    rw [ih rest x closed1, same]

theorem fence_frame {cut : Nat} {atUs : Int} {view : Nat} : ∀ {ps : List Nat} {m m' : Nat → Option Bounds},
    fencePreds cut atUs view ps m = some m' → ∀ x, x ∉ ps → m' x = m x := by
  intro ps
  induction ps with
  | nil =>
    intro m m' h x _
    have e : m = m' := Option.some.inj h
    rw [e]
  | cons p ps ih =>
    intro m m' h x absent
    obtain ⟨_, _, rest⟩ := fence_cons h
    have ne : x ≠ p := fun e => absent (List.mem_cons.mpr (Or.inl e))
    have notIn : x ∉ ps := fun i => absent (List.mem_cons.mpr (Or.inr i))
    rw [ih rest x notIn, update_other ne]

theorem fence_sets {cut : Nat} {atUs : Int} {view : Nat} : ∀ {ps : List Nat} {m m' : Nat → Option Bounds},
    fencePreds cut atUs view ps m = some m' →
    ∀ x ∈ ps, ∃ a, a ≤ cut ∧ m' x = some ⟨a, some ⟨cut, atUs, view⟩⟩ := by
  intro ps
  induction ps with
  | nil =>
    intro _ _ _ x mem
    cases mem
  | cons p ps ih =>
    intro m m' h x mem
    obtain ⟨_, le, rest⟩ := fence_cons h
    rcases List.mem_cons.mp mem with same | inner
    · rw [same]
      refine ⟨(cur m p).after, le, ?_⟩
      have closedP : (cur (update m p (fenced cut atUs view (cur m p))) p).through.isSome = true := by
        show ((update m p (fenced cut atUs view (cur m p)) p).getD emptyBounds).through.isSome = true
        rewrite [update_same]
        rfl
      rewrite [fence_keeps rest p closedP, update_same]
      rfl
    · exact ih rest x inner

theorem open_cons {cut s : Nat} {ss : List Nat} {m m' : Nat → Option Bounds}
    (h : openSuccs cut (s :: ss) m = some m') :
    (m s).isSome ≠ true ∧ openSuccs cut ss (update m s ⟨cut, none⟩) = some m' := by
  have step : openSuccs cut (s :: ss) m =
      if (m s).isSome = true then none else openSuccs cut ss (update m s ⟨cut, none⟩) := rfl
  rw [step] at h
  by_cases taken : (m s).isSome = true
  · rw [if_pos taken] at h
    cases h
  · rw [if_neg taken] at h
    exact ⟨taken, h⟩

theorem open_keeps {cut : Nat} : ∀ {ss : List Nat} {m m' : Nat → Option Bounds},
    openSuccs cut ss m = some m' → ∀ x, (m x).isSome = true → m' x = m x := by
  intro ss
  induction ss with
  | nil =>
    intro m m' h x _
    have e : m = m' := Option.some.inj h
    rw [e]
  | cons s ss ih =>
    intro m m' h x present
    obtain ⟨free, rest⟩ := open_cons h
    have ne : x ≠ s := fun e => free (by rewrite [← e]; exact present)
    have same : update m s ⟨cut, none⟩ x = m x := update_other ne
    have present1 : (update m s ⟨cut, none⟩ x).isSome = true := by
      rewrite [same]
      exact present
    rw [ih rest x present1, same]

theorem open_frame {cut : Nat} : ∀ {ss : List Nat} {m m' : Nat → Option Bounds},
    openSuccs cut ss m = some m' → ∀ x, x ∉ ss → m' x = m x := by
  intro ss
  induction ss with
  | nil =>
    intro m m' h x _
    have e : m = m' := Option.some.inj h
    rw [e]
  | cons s ss ih =>
    intro m m' h x absent
    obtain ⟨_, rest⟩ := open_cons h
    have ne : x ≠ s := fun e => absent (List.mem_cons.mpr (Or.inl e))
    have notIn : x ∉ ss := fun i => absent (List.mem_cons.mpr (Or.inr i))
    rw [ih rest x notIn, update_other ne]

theorem open_sets {cut : Nat} : ∀ {ss : List Nat} {m m' : Nat → Option Bounds},
    openSuccs cut ss m = some m' → ∀ x ∈ ss, m' x = some ⟨cut, none⟩ := by
  intro ss
  induction ss with
  | nil =>
    intro _ _ _ x mem
    cases mem
  | cons s ss ih =>
    intro m m' h x mem
    obtain ⟨_, rest⟩ := open_cons h
    rcases List.mem_cons.mp mem with same | inner
    · rw [same]
      have present : (update m s ⟨cut, none⟩ s).isSome = true := by
        rewrite [update_same]
        rfl
      rewrite [open_keeps rest s present, update_same]
      rfl
    · exact ih rest x inner

theorem stepApply_some {plan next : Plan} {view digest cut : Nat} {atUs : Int} {preds succs : List Nat}
    (h : stepApply plan view digest preds succs cut atUs = some next) :
    plan.cut ≤ cut ∧ next.view = view ∧ next.cut = cut ∧ next.failed = false ∧
      ∃ m, fencePreds cut atUs view preds plan.streams = some m ∧ openSuccs cut succs m = some next.streams := by
  unfold stepApply at h
  by_cases back : cut < plan.cut
  · rw [if_pos back] at h
    cases h
  · rw [if_neg back] at h
    obtain ⟨m, hm, hn⟩ := bind_some h
    obtain ⟨m', hm', e⟩ := map_some hn
    subst e
    exact ⟨Nat.not_lt.mp back, rfl, rfl, rfl, m, hm, hm'⟩

/-- One published WAL cut bounds every stream of the transition: each
predecessor is fenced through `cut`, each successor numbers after `cut`,
the cut never regresses, and no other stream changes. -/
theorem one_cut {plan next : Plan} {view digest cut : Nat} {atUs : Int} {preds succs : List Nat}
    (h : stepApply plan view digest preds succs cut atUs = some next) :
    plan.cut ≤ cut ∧ next.cut = cut ∧
    (∀ p ∈ preds, ∃ a, a ≤ cut ∧ next.streams p = some ⟨a, some ⟨cut, atUs, view⟩⟩) ∧
    (∀ s ∈ succs, next.streams s = some ⟨cut, none⟩) ∧
    (∀ x, x ∉ preds → x ∉ succs → next.streams x = plan.streams x) := by
  obtain ⟨back, _, hcut, _, m, hm, hopen⟩ := stepApply_some h
  refine ⟨back, hcut, fun p mem => ?_, open_sets hopen, fun x np ns => ?_⟩
  · obtain ⟨a, le, hp⟩ := fence_sets hm p mem
    have present : (m p).isSome = true := by
      rewrite [hp]
      rfl
    exact ⟨a, le, (open_keeps hopen p present).trans hp⟩
  · exact (open_frame hopen x ns).trans (fence_frame hm x np)

/-- What `Plan::decode` accepts of a plan's stream records. -/
abbrev Sound (plan : Plan) : Prop :=
  ∀ x b, plan.streams x = some b → b.after ≤ plan.cut ∧
    ∀ c, b.through = some c → 2 ≤ c.view ∧ c.view ≤ plan.view ∧ b.after ≤ c.offset ∧ c.offset ≤ plan.cut

theorem empty_sound : Sound ⟨0, 0, 0, fun _ => none, false⟩ := fun _ _ h => by cases h

/-- Every published plan is one that reopening decodes: its boundaries keep
their views, offsets and successor starts. -/
theorem step_sound {plan next : Plan} {view digest cut : Nat} {atUs : Int} {preds succs : List Nat}
    (sound : Sound plan) (newer : plan.view < view) (valid : 1 < view)
    (h : stepApply plan view digest preds succs cut atUs = some next) : Sound next ∧ 1 < next.view := by
  obtain ⟨back, hview, hcut, _, _⟩ := stepApply_some h
  obtain ⟨_, _, hp, hs, hframe⟩ := one_cut h
  refine ⟨fun x b hx => ?_, Nat.lt_of_lt_of_le valid (Nat.le_of_eq hview.symm)⟩
  by_cases ns : x ∈ succs
  · have e : b = ⟨cut, none⟩ := Option.some.inj (hx.symm.trans (hs x ns))
    subst e
    exact ⟨Nat.le_of_eq hcut.symm, fun c hc => by cases hc⟩
  · by_cases np : x ∈ preds
    · obtain ⟨a, le, hpx⟩ := hp x np
      have e : b = ⟨a, some ⟨cut, atUs, view⟩⟩ := Option.some.inj (hx.symm.trans hpx)
      subst e
      refine ⟨Nat.le_trans le (Nat.le_of_eq hcut.symm), fun c hc => ?_⟩
      have ec : (⟨cut, atUs, view⟩ : Boundary) = c := Option.some.inj hc
      subst ec
      exact ⟨valid, Nat.le_of_eq hview.symm, le, Nat.le_of_eq hcut.symm⟩
    · obtain ⟨afterLe, thr⟩ := sound x b ((hframe x np ns).symm.trans hx)
      have cutLe : plan.cut ≤ next.cut := Nat.le_trans back (Nat.le_of_eq hcut.symm)
      refine ⟨Nat.le_trans afterLe cutLe, fun c hc => ?_⟩
      obtain ⟨v2, vle, lo, hi⟩ := thr c hc
      exact ⟨v2, Nat.le_trans vle (Nat.le_trans (Nat.le_of_lt newer) (Nat.le_of_eq hview.symm)), lo,
        Nat.le_trans hi cutLe⟩

inductive Outcome where
  | ok
  | err
  deriving DecidableEq, Repr

structure Transition where
  view : Nat
  digest : Nat
  preds : List Nat
  succs : List Nat

def closedAt (plan : Plan) (view p : Nat) : Bool :=
  match (cur plan.streams p).through with
  | some c => decide (c.view = view)
  | none => false

/-- The publication step: the new plan replaces the loaded one only after
`publish` synced it; a failed publication fences every assignment. -/
def settle (plan : Plan) (published : Bool) : Option Plan → Outcome × Plan
  | none => (.err, plan)
  | some next => if published = true then (.ok, next) else (.err, { plan with failed := true })

/-- `SourceRoutes::apply`. -/
def applyPlan (plan : Plan) (t : Transition) (cut : Nat) (atUs : Int) (published : Bool) : Outcome × Plan :=
  if plan.failed = true ∨ t.view ≤ 1 then (.err, plan)
  else if t.view = plan.view then ((if t.digest = plan.transition then .ok else .err), plan)
  else if t.view < plan.view then ((if t.preds.all (closedAt plan t.view) = true then .ok else .err), plan)
  else settle plan published (stepApply plan t.view t.digest t.preds t.succs cut atUs)

/-- A new plan is installed only after its durable publication, as the
fresh result for the sampled cut. -/
theorem apply_fresh {plan next : Plan} {t : Transition} {cut : Nat} {atUs : Int} {published : Bool}
    (newer : plan.view < t.view) (h : applyPlan plan t cut atUs published = (.ok, next)) :
    published = true ∧ stepApply plan t.view t.digest t.preds t.succs cut atUs = some next := by
  unfold applyPlan at h
  by_cases c1 : plan.failed = true ∨ t.view ≤ 1
  · rw [if_pos c1] at h
    cases h
  · have ne : ¬ t.view = plan.view := fun e => by
      rw [e] at newer
      exact Nat.lt_irrefl _ newer
    have nlt : ¬ t.view < plan.view := Nat.not_lt.mpr (Nat.le_of_lt newer)
    rw [if_neg c1, if_neg ne, if_neg nlt] at h
    cases hs : stepApply plan t.view t.digest t.preds t.succs cut atUs with
    | none =>
      rw [hs] at h
      cases h
    | some n =>
      rw [hs] at h
      have q : settle plan published (some n) =
          (if published = true then (Outcome.ok, n) else (Outcome.err, { plan with failed := true })) := rfl
      rw [q] at h
      by_cases pub : published = true
      · rw [if_pos pub] at h
        have e : n = next := (Prod.mk.inj h).2
        subst e
        exact ⟨pub, rfl⟩
      · rw [if_neg pub] at h
        cases h

/-- Publishing the cut before syncing it is excluded: an unsynced
publication leaves the loaded streams, cut and view in place. -/
theorem apply_unsynced (plan : Plan) (t : Transition) (cut : Nat) (atUs : Int) :
    (applyPlan plan t cut atUs false).2.streams = plan.streams ∧ (applyPlan plan t cut atUs false).2.cut = plan.cut ∧
      (applyPlan plan t cut atUs false).2.view = plan.view := by
  unfold applyPlan
  by_cases c1 : plan.failed = true ∨ t.view ≤ 1
  · rw [if_pos c1]
    exact ⟨rfl, rfl, rfl⟩
  · rw [if_neg c1]
    by_cases c2 : t.view = plan.view
    · rw [if_pos c2]
      exact ⟨rfl, rfl, rfl⟩
    · rw [if_neg c2]
      by_cases c3 : t.view < plan.view
      · rw [if_pos c3]
        exact ⟨rfl, rfl, rfl⟩
      · rw [if_neg c3]
        cases stepApply plan t.view t.digest t.preds t.succs cut atUs with
        | none => exact ⟨rfl, rfl, rfl⟩
        | some _ => exact ⟨rfl, rfl, rfl⟩

/-- After a failed publication no transition is applied until reopen. -/
theorem apply_failed {plan : Plan} (t : Transition) (cut : Nat) (atUs : Int) (published : Bool)
    (failed : plan.failed = true) : applyPlan plan t cut atUs published = (.err, plan) := by
  have c1 : plan.failed = true ∨ t.view ≤ 1 := Or.inl failed
  unfold applyPlan
  rw [if_pos c1]

/-- Repeating the applied transition, also after reopen, samples nothing and
keeps the recorded cut. -/
theorem apply_repeat {plan : Plan} {t : Transition} (cut : Nat) (atUs : Int) (published : Bool)
    (ok : ¬ plan.failed = true) (valid : 1 < t.view) (same : t.view = plan.view)
    (digest : t.digest = plan.transition) : applyPlan plan t cut atUs published = (.ok, plan) := by
  have c1 : ¬ (plan.failed = true ∨ t.view ≤ 1) := fun c =>
    c.elim ok (fun le => absurd valid (Nat.not_lt.mpr le))
  unfold applyPlan
  rw [if_neg c1, if_pos same, if_pos digest]

/-! ## The predecessor marker and successor numbering -/

/-- The source WAL head of one stream: the staged segment WAL offset, the
last assigned source sequence and the predecessor marker (`0` if none). -/
structure Head where
  offset : Nat
  high : Nat
  marker : Nat
  deriving DecidableEq, Repr

/-- What `StreamWal::head` accepts for a predecessor closed at offset `c`,
strengthened by the fact that a marker is assigned only at the cut. -/
abbrev HeadOk (c : Nat) (h : Head) : Prop :=
  h.offset ≤ c ∧ (h.marker ≠ 0 → h.marker = h.high + 1 ∧ h.offset = c)

/-- `stage` for a closed stream: nothing once the cut is staged; otherwise
`n` observations at or below the cut are numbered and the offset moves to
`min next c`. -/
def stageClosed (c : Nat) (h : Head) (n next : Nat) : Head :=
  if c ≤ h.offset then h else { h with high := h.high + n, offset := min next c }

/-- The marker branch of `prepare_backfill`, after its staging turn. -/
def prepare (c : Nat) (h : Head) : Option (Head × Nat) :=
  if h.offset < c then none
  else if h.marker = 0 then some ({ h with marker := h.high + 1 }, h.high + 1)
  else some (h, h.marker)

theorem stage_ok {c : Nat} {h : Head} (ok : HeadOk c h) (n next : Nat) : HeadOk c (stageClosed c h n next) := by
  unfold stageClosed
  by_cases staged : c ≤ h.offset
  · rw [if_pos staged]
    exact ok
  · rw [if_neg staged]
    have noMarker : h.marker = 0 := by
      cases hm : h.marker with
      | zero => rfl
      | succ k =>
        exfalso
        have reached := (ok.2 (by rw [hm]; exact Nat.succ_ne_zero k)).2
        exact staged (Nat.le_of_eq reached.symm)
    exact ⟨Nat.min_le_right next c, fun nz => absurd noMarker nz⟩

/-- The predecessor marker consumes the next source sequence after the
numbered prefix, only once the whole prefix through the cut is staged, and
is durable in the head. -/
theorem prepare_marker {c : Nat} {h h' : Head} {m : Nat} (ok : HeadOk c h)
    (prepared : prepare c h = some (h', m)) :
    c ≤ h.offset ∧ m = h.high + 1 ∧ h'.marker = m ∧ h'.high = h.high ∧ h'.offset = h.offset ∧ HeadOk c h' := by
  unfold prepare at prepared
  by_cases early : h.offset < c
  · rw [if_pos early] at prepared
    cases prepared
  · rw [if_neg early] at prepared
    have reached : c ≤ h.offset := Nat.not_lt.mp early
    have atCut : h.offset = c := Nat.le_antisymm ok.1 reached
    by_cases fresh : h.marker = 0
    · rw [if_pos fresh] at prepared
      obtain ⟨eh, em⟩ := Prod.mk.inj (Option.some.inj prepared)
      subst eh
      subst em
      exact ⟨reached, rfl, rfl, rfl, rfl, ok.1, fun _ => ⟨rfl, atCut⟩⟩
    · rw [if_neg fresh] at prepared
      obtain ⟨eh, em⟩ := Prod.mk.inj (Option.some.inj prepared)
      subst eh
      subst em
      exact ⟨reached, (ok.2 fresh).1, rfl, rfl, rfl, ok⟩

/-- Once a marker is assigned, the predecessor numbers nothing more and a
retry returns the same marker. -/
theorem marker_final {c : Nat} {h : Head} (ok : HeadOk c h) (marked : h.marker ≠ 0) (n next : Nat) :
    stageClosed c h n next = h ∧ prepare c h = some (h, h.marker) := by
  have atCut : h.offset = c := (ok.2 marked).2
  constructor
  · unfold stageClosed
    rw [if_pos (Nat.le_of_eq atCut.symm)]
  · unfold prepare
    have notEarly : ¬ h.offset < c := fun lt => Nat.lt_irrefl c (atCut ▸ lt)
    rw [if_neg notEarly, if_neg marked]

/-- `StreamWal::head` for a stream without a head yet: numbering starts at
`bounds.after`. -/
def freshHead (b : Bounds) : Head := ⟨b.after, 0, 0⟩

/-- A successor's source numbering starts at the transition's cut: its
first head stages only segment WAL entries above the cut. -/
theorem successor_starts_at_cut {plan next : Plan} {view digest cut : Nat} {atUs : Int}
    {preds succs : List Nat} (h : stepApply plan view digest preds succs cut atUs = some next)
    {s : Nat} (mem : s ∈ succs) : ∃ b, next.streams s = some b ∧ (freshHead b).offset = cut ∧ b.through = none :=
  ⟨⟨cut, none⟩, (one_cut h).2.2.2.1 s mem, rfl, rfl⟩

/-- `OwnerStream::mark` on the predecessor's own journal accepts a marker
only as the next sequence after every numbered entry of that source. -/
def acceptMarker (ownerHigh sequence : Nat) : Bool := decide (ownerHigh + 1 = sequence)

theorem marker_follows_prefix {c : Nat} {h h' : Head} {m ownerHigh : Nat} (ok : HeadOk c h)
    (prepared : prepare c h = some (h', m)) (accepted : acceptMarker ownerHigh m = true) : ownerHigh = h.high := by
  have em : m = h.high + 1 := (prepare_marker ok prepared).2.1
  have eq : ownerHigh + 1 = m := of_decide_eq_true accepted
  rw [em] at eq
  exact Nat.succ.inj eq

/-! ## Owner admission and terminal pages -/

/-- `opens_after_markers` for a source born at epoch `born`: `opening` is
the transition that opened the stream, with its predecessors. -/
def opensAfter (opening : Option (Nat × List Nat)) (born : Nat) (hasMark : Nat → Bool) : Bool :=
  match opening with
  | none => true
  | some (view, preds) => decide (view < born) || preds.all hasMark

/-- A successor refuses a participating source's mutations until that
source's marker is durable in every predecessor, including both merge
parents. -/
theorem successor_waits {view born : Nat} {preds : List Nat} {hasMark : Nat → Bool}
    (ready : opensAfter (some (view, preds)) born hasMark = true) (old : born ≤ view) :
    ∀ p ∈ preds, hasMark p = true := by
  have r : (decide (view < born) || preds.all hasMark) = true := ready
  cases hd : decide (view < born) with
  | true => exact absurd (of_decide_eq_true hd) (Nat.not_lt.mpr old)
  | false =>
    rw [hd] at r
    have r' : preds.all hasMark = true := r
    exact all_mem r'

structure Member where
  id : Nat
  born : Nat
  deriving DecidableEq, Repr

/-- The predecessor journal: its last owner position, the owner position of
each source's transition marker, and its terminal successor starts. -/
structure Pred where
  high : Nat
  marks : Nat → Option Nat
  closed : Option (List Nat)

def participating (transition : Nat) (m : Member) : Bool := decide (m.born ≤ transition)

/-- `has_predecessor_marks`: every member born by the transition has marked. -/
def allMarked (p : Pred) (transition : Nat) (members : List Member) : Bool :=
  members.all fun m => !participating transition m || (p.marks m.id).isSome

/-- `mark` of a new marker: it becomes the next owner entry. -/
def mark (p : Pred) (source : Nat) : Pred :=
  match p.marks source with
  | some _ => p
  | none => { p with high := p.high + 1, marks := fun s => if s = source then some (p.high + 1) else p.marks s }

/-- The `Starts` mutation: ready when already closed or every current
participating member has marked; `close` keeps the first starts. -/
def starts (p : Pred) (transition : Nat) (members : List Member) (succ : List Nat) : Option Pred :=
  if p.closed.isSome = true then some p
  else if allMarked p transition members = true then some { p with closed := some succ }
  else none

/-- The closing branch of `page`: successor starts only on a page that
reached the journal's end. -/
def terminal (p : Pred) (next limit : Nat) : List Nat :=
  if limit ≠ 0 ∧ next = p.high then p.closed.getD [] else []

abbrev Inv (p : Pred) (transition : Nat) (members : List Member) : Prop :=
  (∀ s n, p.marks s = some n → n ≤ p.high) ∧
  (p.closed.isSome = true → ∀ m ∈ members, participating transition m = true → (p.marks m.id).isSome = true)

theorem inv_mark {p : Pred} {transition : Nat} {members : List Member} (inv : Inv p transition members)
    (source : Nat) : Inv (mark p source) transition members := by
  unfold mark
  cases hm : p.marks source with
  | some _ => exact inv
  | none =>
    refine ⟨fun s n hs => ?_, fun closed m mem part => ?_⟩
    · show n ≤ p.high + 1
      have hs' : (if s = source then some (p.high + 1) else p.marks s) = some n := hs
      by_cases e : s = source
      · rw [if_pos e] at hs'
        exact Nat.le_of_eq (Option.some.inj hs').symm
      · rw [if_neg e] at hs'
        exact Nat.le_trans (inv.1 s n hs') (Nat.le_succ p.high)
    · have was : (p.marks m.id).isSome = true := inv.2 closed m mem part
      show (if m.id = source then some (p.high + 1) else p.marks m.id).isSome = true
      by_cases e : m.id = source
      · rewrite [if_pos e]
        rfl
      · rewrite [if_neg e]
        exact was

theorem inv_starts {p p' : Pred} {transition : Nat} {members : List Member} {succ : List Nat}
    (inv : Inv p transition members) (h : starts p transition members succ = some p') :
    Inv p' transition members := by
  unfold starts at h
  by_cases c : p.closed.isSome = true
  · rw [if_pos c] at h
    have e : p = p' := Option.some.inj h
    subst e
    exact inv
  · rw [if_neg c] at h
    by_cases everyone : allMarked p transition members = true
    · rw [if_pos everyone] at h
      have e : { p with closed := some succ } = p' := Option.some.inj h
      subst e
      refine ⟨inv.1, fun _ m mem part => ?_⟩
      have everyone' : members.all (fun m => !participating transition m || (p.marks m.id).isSome) = true :=
        everyone
      have each := all_mem everyone' m mem
      have parts : (!participating transition m || (p.marks m.id).isSome) = true := each
      rw [part] at parts
      exact parts
    · rw [if_neg everyone] at h
      cases h

/-- An earlier cursor cannot jump to a successor: terminal starts are
returned only at the predecessor's end, after every participating member of
the view that closed it has marked, and every such marker lies at or before
that end. -/
theorem terminal_after_markers {p : Pred} {transition : Nat} {members : List Member} {next limit : Nat}
    (inv : Inv p transition members) (h : terminal p next limit ≠ []) :
    next = p.high ∧ ∀ m ∈ members, participating transition m = true →
      ∃ n, p.marks m.id = some n ∧ n ≤ next := by
  unfold terminal at h
  by_cases reachedEnd : limit ≠ 0 ∧ next = p.high
  · rw [if_pos reachedEnd] at h
    cases hc : p.closed with
    | none =>
      rw [hc] at h
      exact (h rfl).elim
    | some succ =>
      have closed : p.closed.isSome = true := by
        rewrite [hc]
        rfl
      refine ⟨reachedEnd.2, fun m mem part => ?_⟩
      have present := inv.2 closed m mem part
      cases hm : p.marks m.id with
      | none =>
        rw [hm] at present
        cases present
      | some n => exact ⟨n, rfl, Nat.le_trans (inv.1 m.id n hm) (Nat.le_of_eq reachedEnd.2.symm)⟩
  · rw [if_neg reachedEnd] at h
    exact (h rfl).elim

/-! ## Mutation controls -/

section Controls

def plan0 : Plan := ⟨0, 0, 0, fun _ => none, false⟩
def splitT : Transition := ⟨3, 9, [1], [2, 3]⟩

/-- Publish the cut before syncing it: install the new plan even when its
publication failed. -/
def settleEager (plan : Plan) (_ : Bool) : Option Plan → Outcome × Plan
  | none => (.err, plan)
  | some next => (.err, next)

/-- Sample a separate cut for each child: the successors use a second sample. -/
def stepResample (plan : Plan) (view digest : Nat) (preds succs : List Nat) (cut cut2 : Nat) (atUs : Int) :
    Option Plan :=
  (fencePreds cut atUs view preds plan.streams).bind fun m =>
    (openSuccs cut2 succs m).map fun m' => ⟨view, cut, digest, m', false⟩

/-- Admit successor entries before a marker. -/
def opensEager (_ : Option (Nat × List Nat)) (_ : Nat) (_ : Nat → Bool) : Bool := true

/-- Close with a missing current marker. -/
def startsAny (p : Pred) (succ : List Nat) : Pred :=
  if p.closed.isSome = true then p else { p with closed := some succ }

/-- Skip a merge parent: check only the first predecessor. -/
def opensFirst (opening : Option (Nat × List Nat)) (born : Nat) (hasMark : Nat → Bool) : Bool :=
  match opening with
  | none => true
  | some (view, preds) => decide (view < born) || (preds.head?.map hasMark).getD true

/-- Forget boundaries on reopen. -/
def reopenForget (_ : Plan) : Plan := plan0

/-- Return successor starts before the prefix is drained. -/
def terminalEarly (p : Pred) : List Nat := p.closed.getD []

def pred0 : Pred := ⟨4, fun _ => none, none⟩
def members0 : List Member := [⟨1, 2⟩]

theorem control_range :
    -- an unsynced publication would install the cut
    ((settleEager plan0 false (stepApply plan0 3 9 [1] [2, 3] 5 0)).2.cut = 5 ∧
      (applyPlan plan0 splitT 5 0 false).2.cut = 0) ∧
    -- a resampled child starts above the predecessor's fence
    (((stepResample plan0 3 9 [1] [2, 3] 5 7 0).bind fun n => n.streams 2) = some ⟨7, none⟩ ∧
      ((stepResample plan0 3 9 [1] [2, 3] 5 7 0).bind fun n => n.streams 1) = some ⟨0, some ⟨5, 0, 3⟩⟩ ∧
      ((stepApply plan0 3 9 [1] [2, 3] 5 0).bind fun n => n.streams 2) = some ⟨5, none⟩) ∧
    -- a successor admits an unmarked source
    (opensEager (some (3, [1])) 2 (fun _ => false) = true ∧
      opensAfter (some (3, [1])) 2 (fun _ => false) = false) ∧
    -- a predecessor closes with its only member unmarked
    ((startsAny pred0 [7]).closed = some [7] ∧ (starts pred0 3 members0 [7]).isNone = true) ∧
    -- one merge parent is skipped
    (opensFirst (some (3, [1, 2])) 2 (fun p => decide (p = 1)) = true ∧
      opensAfter (some (3, [1, 2])) 2 (fun p => decide (p = 1)) = false) ∧
    -- a forgotten boundary is fenced again at a later cut
    (((stepApply plan0 3 9 [1] [2, 3] 5 0).map fun n =>
        ((applyPlan (reopenForget n) splitT 8 0 true).2.streams 1)) = some (some ⟨0, some ⟨8, 0, 3⟩⟩) ∧
      ((stepApply plan0 3 9 [1] [2, 3] 5 0).map fun n =>
        ((applyPlan n splitT 8 0 true).2.streams 1)) = some (some ⟨0, some ⟨5, 0, 3⟩⟩)) ∧
    -- starts leak before the end of the predecessor
    (terminalEarly ⟨4, fun _ => some 1, some [7]⟩ = [7] ∧
      terminal ⟨4, fun _ => some 1, some [7]⟩ 2 10 = []) := by
  decide

end Controls

end Logkeeper.Feed.RangeBoundary
