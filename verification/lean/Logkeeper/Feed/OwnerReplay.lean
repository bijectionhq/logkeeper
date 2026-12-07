namespace Logkeeper.Feed.OwnerReplay

/-! POOLFEED-OWNER-REPLAY: keeper-floor replay selection.

A projection of `keeper/src/advances/owner/replay.rs` (`ReplayIndex`), the
replay entry points of `keeper/src/advances/owner.rs`
(`OwnerStream::{replay_vector,replay_page}`), the image restore of
`keeper/src/advances/owner/snapshot.rs`, and the client checks of
`src/log/advances.rs` (`Log::{replay_advances,advances_from}`).

Sequence numbers are `Nat`: the `checked_add` refusals at `u64::MAX` only
narrow what is accepted. A `SourceIncarnation` is its keeper and incarnation;
the incarnation is the source generation. An `AdvanceVector` is a function to
`Nat` where an absent source reads as `0` (`ReplayIndex::vector` omits zeros). -/

/-- `SourceIncarnation`. -/
structure Source where
  keeper : Nat
  incarnation : Nat
  deriving DecidableEq, Repr

/-- The `(DbId, SegmentId)` writer key of a replay change. -/
structure Writer where
  db : Nat
  segment : Nat
  deriving DecidableEq, Repr

structure Change where
  writer : Writer
  key : Nat
  committed : Nat
  deriving DecidableEq, Repr

/-- `ReplayRecord`: `point` is `(source, sequence)`. -/
structure Record where
  ownerSeq : Nat
  source : Source
  sequence : Nat
  gapAfter : Option Nat
  change : Option Change
  deriving DecidableEq, Repr

/-- `ReplayIndex` with its records newest first. `retired` is
`SourceHistory::retired`; the per-source maps of the Rust index are indexes
over these records. -/
structure Index where
  floor : Nat
  retired : Source → Nat
  records : List Record

/-! ## The exclusive source vector of an owner prefix -/

/-- The newest owner position, or the floor (`restore_record`'s `last`). -/
def lastOwner (floor : Nat) : List Record → Nat
  | [] => floor
  | r :: _ => r.ownerSeq

/-- `positions.last_key_value().map_or(retired, ..)` for one source. -/
def lastSource (retired : Source → Nat) (src : Source) : List Record → Nat
  | [] => retired src
  | r :: rs => if r.source = src then r.sequence else lastSource retired src rs

/-- `ReplayIndex::vector`: the newest position of `src` at or below `seq`. -/
def vector (retired : Source → Nat) (seq : Nat) (src : Source) : List Record → Nat
  | [] => retired src
  | r :: rs => if r.source = src ∧ r.ownerSeq ≤ seq then r.sequence else vector retired seq src rs

theorem lastOwner_cons (floor : Nat) (r : Record) (rs : List Record) :
    lastOwner floor (r :: rs) = r.ownerSeq := rfl

theorem lastSource_nil (retired : Source → Nat) (src : Source) :
    lastSource retired src [] = retired src := rfl

theorem lastSource_cons (retired : Source → Nat) (src : Source) (r : Record) (rs : List Record) :
    lastSource retired src (r :: rs) =
      if r.source = src then r.sequence else lastSource retired src rs := rfl

theorem vector_nil (retired : Source → Nat) (seq : Nat) (src : Source) :
    vector retired seq src [] = retired src := rfl

theorem vector_cons (retired : Source → Nat) (seq : Nat) (src : Source) (r : Record) (rs : List Record) :
    vector retired seq src (r :: rs) =
      if r.source = src ∧ r.ownerSeq ≤ seq then r.sequence else vector retired seq src rs := rfl

/-- The gap shape `restore_record` admits. -/
def gapOk (r : Record) : Bool :=
  match r.gapAfter with
  | none => true
  | some after => decide (after < r.sequence) && r.change.isNone

abbrev GapOk (r : Record) : Prop :=
  ∀ after, r.gapAfter = some after → after < r.sequence ∧ r.change = none

theorem gapOk_spec {r : Record} (ok : gapOk r = true) : GapOk r := by
  intro after gap
  simp only [gapOk, gap, Bool.and_eq_true, decide_eq_true_eq] at ok
  obtain ⟨below, isNone⟩ := ok
  refine ⟨below, ?_⟩
  cases c : r.change with
  | none => rfl
  | some _ => simp [c] at isNone

/-- The chain check of `restore_record` (27641e95): a gap starts at or
above its source's last restored position, `positions.last` or `retired`. -/
def chainOk (last : Nat) (r : Record) : Bool :=
  match r.gapAfter with
  | none => true
  | some after => decide (last ≤ after)

theorem chainOk_spec {last : Nat} {r : Record} (ok : chainOk last r = true) :
    ∀ after, r.gapAfter = some after → last ≤ after := by
  intro after gap
  unfold chainOk at ok
  rewrite [gap] at ok
  exact of_decide_eq_true ok

theorem chainOk_of {last : Nat} {r : Record} (reach : ∀ after, r.gapAfter = some after → last ≤ after) :
    chainOk last r = true := by
  unfold chainOk
  cases gap : r.gapAfter with
  | none => rfl
  | some after => exact decide_eq_true (reach after gap)

/-- `ReplayIndex::restore_record`, which `record` asserts. -/
def restoreRecord (idx : Index) (r : Record) : Option Index :=
  if lastOwner idx.floor idx.records + 1 = r.ownerSeq ∧ r.sequence ≠ 0 ∧ gapOk r = true ∧
      lastSource idx.retired r.source idx.records < r.sequence ∧
      chainOk (lastSource idx.retired r.source idx.records) r = true then
    some { idx with records := r :: idx.records }
  else none

/-- `a` was restored after `b`. -/
abbrev Later (a b : Record) : Prop :=
  b.ownerSeq < a.ownerSeq ∧ (a.source = b.source → b.sequence < a.sequence)

def Consecutive (floor : Nat) : List Record → Prop
  | [] => True
  | r :: rs => r.ownerSeq = lastOwner floor rs + 1 ∧ Consecutive floor rs

/-- A gap names a jump that starts at or above every earlier position of its
source: `begin_backfill` records `gap_after: Some(previous_high)`, and
`restore_record` refuses any other gap (27641e95). -/
abbrev Chained (a b : Record) : Prop :=
  a.source = b.source → ∀ after, a.gapAfter = some after → b.sequence ≤ after

theorem consecutive_cons {floor : Nat} {r : Record} {rs : List Record} :
    Consecutive floor (r :: rs) ↔ r.ownerSeq = lastOwner floor rs + 1 ∧ Consecutive floor rs :=
  Iff.rfl

/-- The invariant every index built by `restore_record` and eviction keeps. -/
structure Wf (idx : Index) : Prop where
  later : idx.records.Pairwise Later
  above : ∀ r ∈ idx.records, idx.retired r.source < r.sequence
  gaps : ∀ r ∈ idx.records, gapOk r = true
  consecutive : Consecutive idx.floor idx.records
  chained : idx.records.Pairwise Chained
  floored : ∀ r ∈ idx.records, ∀ after, r.gapAfter = some after → idx.retired r.source ≤ after

theorem lastOwner_ge {floor : Nat} {rs : List Record} (pw : rs.Pairwise Later) {b : Record}
    (mem : b ∈ rs) : b.ownerSeq ≤ lastOwner floor rs := by
  cases rs with
  | nil => simp at mem
  | cons a l =>
    rewrite [lastOwner_cons]
    rcases List.mem_cons.mp mem with same | inner
    · exact Nat.le_of_eq (congrArg Record.ownerSeq same)
    · exact Nat.le_of_lt ((List.pairwise_cons.mp pw).1 b inner).1

theorem lastSource_ge {retired : Source → Nat} : ∀ {rs : List Record}, rs.Pairwise Later →
    ∀ {b : Record}, b ∈ rs → b.sequence ≤ lastSource retired b.source rs := by
  intro rs
  induction rs with
  | nil => intro _ b mem; simp at mem
  | cons a l ih =>
    intro pw b mem
    obtain ⟨newer, older⟩ := List.pairwise_cons.mp pw
    rewrite [lastSource_cons]
    rcases List.mem_cons.mp mem with same | inner
    · have cond : a.source = b.source := by rw [same]
      rewrite [if_pos cond]
      exact Nat.le_of_eq (congrArg Record.sequence same)
    · by_cases src : a.source = b.source
      · rewrite [if_pos src]; exact Nat.le_of_lt ((newer b inner).2 src)
      · rewrite [if_neg src]; exact ih older inner

theorem lastSource_lt {retired : Source → Nat} {src : Source} {x : Nat} : ∀ {rs : List Record},
    retired src < x → (∀ b ∈ rs, b.source = src → b.sequence < x) → lastSource retired src rs < x := by
  intro rs
  induction rs with
  | nil => intro low _; exact low
  | cons a l ih =>
    intro low bound
    rewrite [lastSource_cons]
    by_cases same : a.source = src
    · rewrite [if_pos same]; exact bound a (List.mem_cons.mpr (Or.inl rfl)) same
    · rewrite [if_neg same]; exact ih low (fun b hb => bound b (List.mem_cons.mpr (Or.inr hb)))

theorem lastSource_le {retired : Source → Nat} {src : Source} {x : Nat} : ∀ {rs : List Record},
    retired src ≤ x → (∀ b ∈ rs, b.source = src → b.sequence ≤ x) → lastSource retired src rs ≤ x := by
  intro rs
  induction rs with
  | nil => intro low _; exact low
  | cons a l ih =>
    intro low bound
    rewrite [lastSource_cons]
    by_cases same : a.source = src
    · rewrite [if_pos same]; exact bound a (List.mem_cons.mpr (Or.inl rfl)) same
    · rewrite [if_neg same]; exact ih low (fun b hb => bound b (List.mem_cons.mpr (Or.inr hb)))

theorem retired_le_lastSource {retired : Source → Nat} {src : Source} : ∀ {rs : List Record},
    (∀ r ∈ rs, retired r.source < r.sequence) → retired src ≤ lastSource retired src rs := by
  intro rs
  induction rs with
  | nil => intro _; exact Nat.le_of_eq (lastSource_nil retired src).symm
  | cons a l ih =>
    intro above
    rewrite [lastSource_cons]
    by_cases same : a.source = src
    · rewrite [if_pos same]
      have := above a (List.mem_cons.mpr (Or.inl rfl))
      rewrite [same] at this
      exact Nat.le_of_lt this
    · rewrite [if_neg same]; exact ih (fun r hr => above r (List.mem_cons.mpr (Or.inr hr)))

theorem vector_lt {retired : Source → Nat} {seq : Nat} {src : Source} {x : Nat} : ∀ {rs : List Record},
    retired src < x → (∀ b ∈ rs, b.source = src → b.sequence < x) → vector retired seq src rs < x := by
  intro rs
  induction rs with
  | nil => intro low _; exact low
  | cons a l ih =>
    intro low bound
    rewrite [vector_cons]
    by_cases pick : a.source = src ∧ a.ownerSeq ≤ seq
    · rewrite [if_pos pick]; exact bound a (List.mem_cons.mpr (Or.inl rfl)) pick.1
    · rewrite [if_neg pick]; exact ih low (fun b hb => bound b (List.mem_cons.mpr (Or.inr hb)))

/-- Each persisted owner prefix resolves to its exact exclusive source vector:
a recorded position lies in the owner prefix through `seq` exactly when its
source sequence is at most the vector's entry for its source incarnation. -/
theorem prefix_vector_is_exact {retired : Source → Nat} {seq : Nat} : ∀ {rs : List Record},
    rs.Pairwise Later → (∀ r ∈ rs, retired r.source < r.sequence) →
    ∀ {r : Record}, r ∈ rs → (r.ownerSeq ≤ seq ↔ r.sequence ≤ vector retired seq r.source rs) := by
  intro rs
  induction rs with
  | nil => intro _ _ r mem; simp at mem
  | cons a l ih =>
    intro pw above r mem
    obtain ⟨newer, older⟩ := List.pairwise_cons.mp pw
    have aboveL : ∀ b ∈ l, retired b.source < b.sequence :=
      fun b hb => above b (List.mem_cons.mpr (Or.inr hb))
    rcases List.mem_cons.mp mem with same | inner
    · rewrite [same, vector_cons]
      by_cases due : a.ownerSeq ≤ seq
      · have pick : a.source = a.source ∧ a.ownerSeq ≤ seq := ⟨rfl, due⟩
        rewrite [if_pos pick]
        exact ⟨fun _ => Nat.le_refl _, fun _ => due⟩
      · have skip : ¬ (a.source = a.source ∧ a.ownerSeq ≤ seq) := fun pick => due pick.2
        rewrite [if_neg skip]
        have below : vector retired seq a.source l < a.sequence :=
          vector_lt (above a (List.mem_cons.mpr (Or.inl rfl)))
            (fun b hb hs => (newer b hb).2 hs.symm)
        exact ⟨fun h => absurd h due, fun h => absurd h (Nat.not_le.mpr below)⟩
    · rewrite [vector_cons]
      by_cases pick : a.source = r.source ∧ a.ownerSeq ≤ seq
      · rewrite [if_pos pick]
        have rel := newer r inner
        exact ⟨fun _ => Nat.le_of_lt (rel.2 pick.1),
          fun _ => Nat.le_of_lt (Nat.lt_of_lt_of_le rel.1 pick.2)⟩
      · rewrite [if_neg pick]
        exact ih older aboveL inner

theorem wf_prefix_vector_is_exact {idx : Index} (wf : Wf idx) (seq : Nat) {r : Record}
    (mem : r ∈ idx.records) :
    r.ownerSeq ≤ seq ↔ r.sequence ≤ vector idx.retired seq r.source idx.records :=
  prefix_vector_is_exact wf.later wf.above mem

theorem restore_preserves_wf {idx : Index} {r : Record} {next : Index} (wf : Wf idx)
    (restored : restoreRecord idx r = some next) : Wf next := by
  unfold restoreRecord at restored
  by_cases ok : lastOwner idx.floor idx.records + 1 = r.ownerSeq ∧ r.sequence ≠ 0 ∧ gapOk r = true ∧
      lastSource idx.retired r.source idx.records < r.sequence ∧
      chainOk (lastSource idx.retired r.source idx.records) r = true
  · rewrite [if_pos ok] at restored
    cases restored
    obtain ⟨owner, _, gap, fresh, chain⟩ := ok
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_⟩
    · refine List.pairwise_cons.mpr ⟨fun b hb => ⟨?_, fun hs => ?_⟩, wf.later⟩
      · have := lastOwner_ge (floor := idx.floor) wf.later hb
        omega
      · have := lastSource_ge (retired := idx.retired) wf.later hb
        rewrite [hs] at fresh
        omega
    · intro b hb
      rcases List.mem_cons.mp hb with same | inner
      · rewrite [same]
        show idx.retired r.source < r.sequence
        have := retired_le_lastSource (src := r.source) wf.above
        omega
      · exact wf.above b inner
    · intro b hb
      rcases List.mem_cons.mp hb with same | inner
      · rewrite [same]; exact gap
      · exact wf.gaps b inner
    · exact consecutive_cons.mpr ⟨owner.symm, wf.consecutive⟩
    · refine List.pairwise_cons.mpr ⟨fun b hb hs after hgap => ?_, wf.chained⟩
      have below := lastSource_ge (retired := idx.retired) wf.later hb
      rewrite [← hs] at below
      exact Nat.le_trans below (chainOk_spec chain after hgap)
    · intro b hb after hgap
      show idx.retired b.source ≤ after
      rcases List.mem_cons.mp hb with same | inner
      · rewrite [same] at hgap ⊢
        exact Nat.le_trans (retired_le_lastSource (src := r.source) wf.above) (chainOk_spec chain after hgap)
      · exact wf.floored b inner after hgap
  · rewrite [if_neg ok] at restored
    cases restored

/-! ## Eviction of the oldest record -/

def setRetired (retired : Source → Nat) (src : Source) (seq : Nat) (s : Source) : Nat :=
  if s = src then seq else retired s

theorem setRetired_apply (retired : Source → Nat) (src : Source) (seq : Nat) (s : Source) :
    setRetired retired src seq s = if s = src then seq else retired s := rfl

/-- The capacity branch of `ReplayIndex::record`: the oldest record leaves,
the floor becomes its owner position and its source retires through it. -/
def evict (idx : Index) (rest : List Record) (removed : Record) : Index :=
  { floor := removed.ownerSeq
    retired := setRetired idx.retired removed.source removed.sequence
    records := rest }

theorem lastOwner_snoc (floor : Nat) (x : Record) (l : List Record) :
    lastOwner floor (l ++ [x]) = lastOwner x.ownerSeq l := by
  cases l with
  | nil => rfl
  | cons a l => rfl

theorem consecutive_drop_oldest {floor : Nat} {x : Record} : ∀ {l : List Record},
    Consecutive floor (l ++ [x]) → Consecutive x.ownerSeq l := by
  intro l
  induction l with
  | nil => intro _; exact True.intro
  | cons a l ih =>
    intro c
    have c' : Consecutive floor (a :: (l ++ [x])) := c
    obtain ⟨owner, tail⟩ := consecutive_cons.mp c'
    rewrite [lastOwner_snoc] at owner
    exact consecutive_cons.mpr ⟨owner, ih tail⟩

theorem evict_preserves_wf {idx : Index} {rest : List Record} {removed : Record}
    (shape : idx.records = rest ++ [removed]) (wf : Wf idx) : Wf (evict idx rest removed) := by
  have pw := wf.later
  rewrite [shape] at pw
  obtain ⟨restPw, _, cross⟩ := List.pairwise_append.mp pw
  have inRecords : ∀ r ∈ rest, r ∈ idx.records := fun r hr => by
    rewrite [shape]; exact List.mem_append.mpr (Or.inl hr)
  have pc := wf.chained
  rewrite [shape] at pc
  obtain ⟨restChained, _, crossChained⟩ := List.pairwise_append.mp pc
  refine ⟨restPw, ?_, fun r hr => wf.gaps r (inRecords r hr), ?_, restChained, ?_⟩
  · intro r hr
    show setRetired idx.retired removed.source removed.sequence r.source < r.sequence
    rewrite [setRetired_apply]
    by_cases same : r.source = removed.source
    · rewrite [if_pos same]
      exact (cross r hr removed (List.mem_singleton.mpr rfl)).2 same
    · rewrite [if_neg same]; exact wf.above r (inRecords r hr)
  · have c := wf.consecutive
    rewrite [shape] at c
    exact consecutive_drop_oldest c
  · intro r hr after hgap
    show setRetired idx.retired removed.source removed.sequence r.source ≤ after
    rewrite [setRetired_apply]
    by_cases same : r.source = removed.source
    · rewrite [if_pos same]
      exact crossChained r hr removed (List.mem_singleton.mpr rfl) same after hgap
    · rewrite [if_neg same]; exact wf.floored r (inRecords r hr) after hgap

/-- Eviction only raises a source's retirement floor. -/
theorem evict_raises_retired {idx : Index} {rest : List Record} {removed : Record}
    (shape : idx.records = rest ++ [removed]) (wf : Wf idx) (src : Source) :
    idx.retired src ≤ (evict idx rest removed).retired src := by
  show idx.retired src ≤ setRetired idx.retired removed.source removed.sequence src
  rewrite [setRetired_apply]
  by_cases same : src = removed.source
  · rewrite [if_pos same, same]
    have mem : removed ∈ idx.records := by
      rewrite [shape]; exact List.mem_append.mpr (Or.inr (List.mem_singleton.mpr rfl))
    exact Nat.le_of_lt (wf.above removed mem)
  · rewrite [if_neg same]; exact Nat.le_refl _

/-! ## Persisted prefixes restore exactly -/

/-- `OwnerImage::ReplayRecord` restored oldest first after the head and floors. -/
def restoreAll (idx : Index) : List Record → Option Index
  | [] => some idx
  | r :: rs => (restoreRecord idx r).bind (fun next => restoreAll next rs)

theorem restoreAll_cons (idx : Index) (r : Record) (rs : List Record) :
    restoreAll idx (r :: rs) = (restoreRecord idx r).bind (fun next => restoreAll next rs) := rfl

theorem restoreAll_append : ∀ (xs : List Record) (idx : Index) (ys : List Record),
    restoreAll idx (xs ++ ys) = (restoreAll idx xs).bind (fun next => restoreAll next ys) := by
  intro xs
  induction xs with
  | nil => intro idx ys; rfl
  | cons x xs ih =>
    intro idx ys
    rewrite [List.cons_append, restoreAll_cons, restoreAll_cons]
    cases restoreRecord idx x with
    | none => rfl
    | some next => exact ih next ys

theorem wf_tail {floor : Nat} {retired : Source → Nat} {a : Record} {l : List Record}
    (wf : Wf ⟨floor, retired, a :: l⟩) : Wf ⟨floor, retired, l⟩ :=
  ⟨(List.pairwise_cons.mp wf.later).2,
    fun r hr => wf.above r (List.mem_cons.mpr (Or.inr hr)),
    fun r hr => wf.gaps r (List.mem_cons.mpr (Or.inr hr)),
    (consecutive_cons.mp wf.consecutive).2,
    (List.pairwise_cons.mp wf.chained).2,
    fun r hr => wf.floored r (List.mem_cons.mpr (Or.inr hr))⟩

/-- `snapshot` writes the retained records oldest first; reading them back on
top of the same head floor and retired floors rebuilds the same index. -/
theorem snapshot_restores_index : ∀ {floor : Nat} {retired : Source → Nat} {rs : List Record},
    Wf ⟨floor, retired, rs⟩ → restoreAll ⟨floor, retired, []⟩ rs.reverse = some ⟨floor, retired, rs⟩ := by
  intro floor retired rs
  induction rs with
  | nil => intro _; rfl
  | cons a l ih =>
    intro wf
    rewrite [List.reverse_cons, restoreAll_append, ih (wf_tail wf)]
    show restoreAll ⟨floor, retired, l⟩ [a] = some ⟨floor, retired, a :: l⟩
    have owner := (consecutive_cons.mp wf.consecutive).1
    have positive := wf.above a (List.mem_cons.mpr (Or.inl rfl))
    have fresh : lastSource retired a.source l < a.sequence :=
      lastSource_lt positive (fun b hb hs => (List.pairwise_cons.mp wf.later).1 b hb |>.2 hs.symm)
    have chain : chainOk (lastSource retired a.source l) a = true :=
      chainOk_of (fun after gap => lastSource_le (wf.floored a (List.mem_cons.mpr (Or.inl rfl)) after gap)
        (fun b hb hs => (List.pairwise_cons.mp wf.chained).1 b hb hs.symm after gap))
    have ok : lastOwner floor l + 1 = a.ownerSeq ∧ a.sequence ≠ 0 ∧ gapOk a = true ∧
        lastSource retired a.source l < a.sequence ∧ chainOk (lastSource retired a.source l) a = true :=
      ⟨owner.symm, by omega, wf.gaps a (List.mem_cons.mpr (Or.inl rfl)), fresh, chain⟩
    have step : restoreRecord ⟨floor, retired, l⟩ a = some ⟨floor, retired, a :: l⟩ := by
      unfold restoreRecord
      exact if_pos ok
    rewrite [restoreAll_cons, step]
    rfl

/-- An empty index with any head floor and retired floors (`restore_floor`)
is well formed. -/
theorem empty_wf (floor : Nat) (retired : Source → Nat) : Wf ⟨floor, retired, []⟩ :=
  ⟨List.Pairwise.nil, fun _ h => by simp at h, fun _ h => by simp at h, True.intro, List.Pairwise.nil,
    fun _ h => by simp at h⟩

/-- Every accepted sequence of `restore_record` calls keeps the index well
formed. -/
theorem restoreAll_preserves_wf : ∀ (rs : List Record) {idx next : Index},
    Wf idx → restoreAll idx rs = some next → Wf next := by
  intro rs
  induction rs with
  | nil =>
    intro idx next wf restored
    have same : some idx = some next := restored
    cases same
    exact wf
  | cons r rs ih =>
    intro idx next wf restored
    rewrite [restoreAll_cons] at restored
    cases step : restoreRecord idx r with
    | none =>
      rewrite [step] at restored
      simp at restored
    | some mid =>
      rewrite [step] at restored
      exact ih (restore_preserves_wf wf step) restored

/-- Chained is discharged by the restore check (27641e95): any image that
`restore_record` accepts, record by record, has chained gaps and gaps at or
above their source's retired floor. The live `record` path goes through
`restore_record` and eviction, which `restore_preserves_wf` and
`evict_preserves_wf` cover. -/
theorem restored_image_is_chained {floor : Nat} {retired : Source → Nat} {image : List Record}
    {next : Index} (restored : restoreAll ⟨floor, retired, []⟩ image = some next) :
    next.records.Pairwise Chained :=
  (restoreAll_preserves_wf image (empty_wf floor retired) restored).chained

/-! ## Gaps and evictions intersecting the pinned span -/

def isGapAfter (src : Source) (lower : Nat) (r : Record) : Bool :=
  decide (r.source = src) && decide (lower < r.sequence) && r.gapAfter.isSome

def preferOlder (older fallback : Option Record) : Option Record :=
  match older with
  | some g => some g
  | none => fallback

theorem preferOlder_some (g : Record) (fallback : Option Record) :
    preferOlder (some g) fallback = some g := rfl

theorem preferOlder_none (fallback : Option Record) : preferOlder none fallback = fallback := rfl

/-- `history.gaps.range((Excluded(lower), Unbounded)).next()`: the oldest
qualifying gap record, which has the least source sequence. -/
def firstGap (src : Source) (lower : Nat) : List Record → Option Record
  | [] => none
  | r :: rs => preferOlder (firstGap src lower rs) (if isGapAfter src lower r = true then some r else none)

theorem firstGap_cons (src : Source) (lower : Nat) (r : Record) (rs : List Record) :
    firstGap src lower (r :: rs) =
      preferOlder (firstGap src lower rs) (if isGapAfter src lower r = true then some r else none) := rfl

def gapCrosses (upper : Nat) : Option Record → Bool
  | some g =>
    match g.gapAfter with
    | some after => decide (after < upper)
    | none => false
  | none => false

/-- The per-source refusal in `ReplayIndex::page`. -/
def spanExpired (idx : Index) (src : Source) (lower upper : Nat) : Bool :=
  decide (lower < upper) &&
    (decide (lower < idx.retired src) || gapCrosses upper (firstGap src lower idx.records))

theorem firstGap_sound {src : Source} {lower : Nat} {g : Record} : ∀ {rs : List Record},
    firstGap src lower rs = some g → g ∈ rs ∧ isGapAfter src lower g = true := by
  intro rs
  induction rs with
  | nil => intro h; simp [firstGap] at h
  | cons a l ih =>
    intro h
    rewrite [firstGap_cons] at h
    cases older : firstGap src lower l with
    | some g' =>
      rewrite [older, preferOlder_some] at h
      cases h
      obtain ⟨m, q⟩ := ih older
      exact ⟨List.mem_cons.mpr (Or.inr m), q⟩
    | none =>
      rewrite [older, preferOlder_none] at h
      by_cases q : isGapAfter src lower a = true
      · rewrite [if_pos q] at h
        cases h
        exact ⟨List.mem_cons.mpr (Or.inl rfl), q⟩
      · rewrite [if_neg q] at h
        cases h

theorem isGapAfter_spec {src : Source} {lower : Nat} {g : Record} (q : isGapAfter src lower g = true) :
    g.source = src ∧ lower < g.sequence ∧ ∃ after, g.gapAfter = some after := by
  simp only [isGapAfter, Bool.and_eq_true, decide_eq_true_eq] at q
  obtain ⟨⟨same, low⟩, present⟩ := q
  refine ⟨same, low, ?_⟩
  cases gap : g.gapAfter with
  | none => simp [gap] at present
  | some after => exact ⟨after, rfl⟩

/-- A source gap whose missing interval `(after, sequence]` intersects the
span `(lower, upper]` is found by the single gap the page checks. -/
theorem gap_in_span_is_found {src : Source} {lower upper : Nat} : ∀ {rs : List Record},
    rs.Pairwise Chained → (∀ r ∈ rs, gapOk r = true) →
    ∀ {g : Record} {after : Nat}, g ∈ rs → g.source = src → lower < g.sequence →
      g.gapAfter = some after → after < upper →
      gapCrosses upper (firstGap src lower rs) = true := by
  intro rs
  induction rs with
  | nil => intro _ _ g after mem; simp at mem
  | cons a l ih =>
    intro chained gaps g after mem same low gap cross
    obtain ⟨newerChained, olderChained⟩ := List.pairwise_cons.mp chained
    have gapsL : ∀ r ∈ l, gapOk r = true := fun r hr => gaps r (List.mem_cons.mpr (Or.inr hr))
    rewrite [firstGap_cons]
    cases older : firstGap src lower l with
    | some b =>
      rewrite [preferOlder_some]
      obtain ⟨bMem, bq⟩ := firstGap_sound older
      obtain ⟨bSame, _, bAfter, bGap⟩ := isGapAfter_spec bq
      have bBelow := (gapOk_spec (gapsL b bMem) bAfter bGap).1
      rcases List.mem_cons.mp mem with isHead | inner
      · rewrite [isHead] at same gap
        have sources : a.source = b.source := by rw [same, bSame]
        have reach : b.sequence ≤ after := newerChained b bMem sources after gap
        simp only [gapCrosses, bGap, decide_eq_true_eq]
        omega
      · have found := ih olderChained gapsL inner same low gap cross
        rewrite [older] at found
        exact found
    | none =>
      rewrite [preferOlder_none]
      rcases List.mem_cons.mp mem with isHead | inner
      · rewrite [isHead] at same low gap
        have q : isGapAfter src lower a = true := by
          simp only [isGapAfter, Bool.and_eq_true, decide_eq_true_eq]
          exact ⟨⟨same, low⟩, by simp [gap]⟩
        rewrite [if_pos q]
        simp only [gapCrosses, gap, decide_eq_true_eq]
        exact cross
      · have found := ih olderChained gapsL inner same low gap cross
        rewrite [older] at found
        simp [gapCrosses] at found

theorem gap_in_span_expires {idx : Index} (wf : Wf idx)
    {src : Source} {lower upper : Nat} {g : Record} {after : Nat} (mem : g ∈ idx.records)
    (same : g.source = src) (low : lower < g.sequence) (gap : g.gapAfter = some after)
    (cross : after < upper) (span : lower < upper) :
    spanExpired idx src lower upper = true := by
  have found := gap_in_span_is_found wf.chained wf.gaps mem same low gap cross
  simp only [spanExpired, found, Bool.or_true, Bool.and_true, decide_eq_true_eq]
  exact span

/-- After an eviction, a span reaching below the removed source position
returns the floor. -/
theorem evicted_prefix_expires {idx : Index} {rest : List Record} {removed : Record}
    {lower upper : Nat} (low : lower < removed.sequence) (span : lower < upper) :
    spanExpired (evict idx rest removed) removed.source lower upper = true := by
  have retired : (evict idx rest removed).retired removed.source = removed.sequence := by
    show setRetired idx.retired removed.source removed.sequence removed.source = removed.sequence
    simp [setRetired]
  simp only [spanExpired, retired, Bool.and_eq_true, Bool.or_eq_true, decide_eq_true_eq]
  exact ⟨span, Or.inl low⟩

/-! ## The owner page and its continuation -/

def pageValid (idx : Index) (after : Source → Nat) (through : List (Source × Nat)) : Bool :=
  through.all (fun entry => !spanExpired idx entry.1 (after entry.1) entry.2)

def unheld (high : Source → Option Nat) (after : Source → Nat) (entry : Source × Nat) : Bool :=
  decide (after entry.1 < entry.2) &&
    (match high entry.1 with
    | none => true
    | some h => decide (h < entry.2))

inductive PageReply (α : Type) where
  | busy
  | expired (floor : Nat)
  | page (selection : α)

/-- `OwnerStream::replay_page` after its argument checks, then
`ReplayIndex::page`. `select` stands for the selection from `point`; the
validity checks never read `point`. -/
def ownerReplay {α : Type} (idx : Index) (high : Source → Option Nat) (after : Source → Nat)
    (through : List (Source × Nat)) (select : α) : PageReply α :=
  if through.any (unheld high after) = true then .busy
  else if pageValid idx after through = true then .page select
  else .expired idx.floor

/-- A continuation revalidates the whole pinned span: whether a page is
served does not depend on the continuation point. -/
theorem continuation_revalidates_span {α : Type} (idx : Index) (high : Source → Option Nat)
    (after : Source → Nat) (through : List (Source × Nat)) (first next : α) :
    (∃ p, ownerReplay idx high after through first = .page p) ↔
      (∃ p, ownerReplay idx high after through next = .page p) := by
  unfold ownerReplay
  by_cases busy : through.any (unheld high after) = true
  · rewrite [if_pos busy, if_pos busy]
    exact Iff.rfl
  · rewrite [if_neg busy, if_neg busy]
    by_cases valid : pageValid idx after through = true
    · rewrite [if_pos valid, if_pos valid]
      exact ⟨fun _ => ⟨next, rfl⟩, fun _ => ⟨first, rfl⟩⟩
    · rewrite [if_neg valid, if_neg valid]
      exact Iff.rfl

/-- An owner reports loss only for a span it holds in full, and the loss names
its replay floor. -/
theorem owner_expiry_requires_held_span {α : Type} {idx : Index} {high : Source → Option Nat}
    {after : Source → Nat} {through : List (Source × Nat)} {select : α} {floor : Nat}
    (expired : ownerReplay idx high after through select = .expired floor) :
    floor = idx.floor ∧ ∀ entry ∈ through, after entry.1 < entry.2 →
      ∃ h, high entry.1 = some h ∧ entry.2 ≤ h := by
  unfold ownerReplay at expired
  by_cases busy : through.any (unheld high after) = true
  · rewrite [if_pos busy] at expired; cases expired
  · rewrite [if_neg busy] at expired
    by_cases valid : pageValid idx after through = true
    · rewrite [if_pos valid] at expired; cases expired
    · rewrite [if_neg valid] at expired
      cases expired
      refine ⟨rfl, fun entry mem live => ?_⟩
      cases hh : high entry.1 with
      | none =>
        exact absurd (List.any_eq_true.mpr ⟨entry, mem, by simp [unheld, hh, live]⟩) busy
      | some h =>
        refine ⟨h, rfl, Nat.le_of_not_lt (fun lt => busy ?_)⟩
        exact List.any_eq_true.mpr ⟨entry, mem, by simp [unheld, hh, live, lt]⟩

theorem gap_in_pinned_span_returns_floor {α : Type} {idx : Index} (wf : Wf idx)
    {high : Source → Option Nat} {after : Source → Nat}
    {through : List (Source × Nat)} {select : α} {src : Source} {upper : Nat}
    (pinned : (src, upper) ∈ through) (held : through.any (unheld high after) = false)
    {g : Record} {gapFrom : Nat} (mem : g ∈ idx.records) (same : g.source = src)
    (low : after src < g.sequence) (gap : g.gapAfter = some gapFrom) (cross : gapFrom < upper)
    (span : after src < upper) :
    ownerReplay idx high after through select = .expired idx.floor := by
  have expires := gap_in_span_expires wf mem same low gap cross span
  have invalid : pageValid idx after through = false := by
    cases valid : pageValid idx after through with
    | false => rfl
    | true =>
      have := List.all_eq_true.mp valid (src, upper) pinned
      simp [expires] at this
  unfold ownerReplay
  rewrite [held, invalid]
  rfl

/-! ## Each selected writer once, at its first retained occurrence -/

/-- One writer's retained occurrences in one source, oldest first, strictly
above the `previous` its oldest occurrence recorded. -/
def Increasing : Nat → List Nat → Prop
  | _, [] => True
  | base, s :: rest => base < s ∧ Increasing s rest

theorem increasing_cons {base s : Nat} {rest : List Nat} :
    Increasing base (s :: rest) ↔ base < s ∧ Increasing s rest := Iff.rfl

theorem increasing_mem {t : Nat} {occ : List Nat} : ∀ {base : Nat}, Increasing base occ → t ∈ occ → base < t := by
  induction occ with
  | nil => intro _ _ mem; simp at mem
  | cons s rest ih =>
    intro base inc mem
    obtain ⟨lt, inc2⟩ := increasing_cons.mp inc
    rcases List.mem_cons.mp mem with same | inner
    · rewrite [same]; exact lt
    · exact Nat.lt_trans lt (ih inc2 inner)

/-- The occurrences whose `[previous, sequence)` contains the cut. This is
what `FirstOccurrences::select` returns for one writer: `insert` covers each
interval by aligned blocks and `select` probes the one block per width that
contains `lower`. -/
def stabbed (cut : Nat) : Nat → List Nat → List Nat
  | _, [] => []
  | previous, s :: rest => (if previous ≤ cut ∧ cut < s then [s] else []) ++ stabbed cut s rest

theorem stabbed_cons (cut previous s : Nat) (rest : List Nat) :
    stabbed cut previous (s :: rest) =
      (if previous ≤ cut ∧ cut < s then [s] else []) ++ stabbed cut s rest := rfl

def firstAbove (cut : Nat) : List Nat → Option Nat
  | [] => none
  | s :: rest => if cut < s then some s else firstAbove cut rest

theorem firstAbove_cons (cut s : Nat) (rest : List Nat) :
    firstAbove cut (s :: rest) = if cut < s then some s else firstAbove cut rest := rfl

def optList : Option Nat → List Nat
  | some s => [s]
  | none => []

theorem stabbed_above {cut : Nat} {occ : List Nat} : ∀ {previous : Nat},
    cut < previous → Increasing previous occ → stabbed cut previous occ = [] := by
  induction occ with
  | nil => intro _ _ _; rfl
  | cons s rest ih =>
    intro previous low inc
    obtain ⟨lt, inc2⟩ := increasing_cons.mp inc
    have skip : ¬ (previous ≤ cut ∧ cut < s) :=
      fun h => Nat.lt_irrefl cut (Nat.lt_of_lt_of_le low h.1)
    rewrite [stabbed_cons, if_neg skip, List.nil_append]
    exact ih (Nat.lt_trans low lt) inc2

/-- From a base at or below the cut, the index answers exactly the writer's
first occurrence above the cut, or nothing. -/
theorem stabbed_is_first {cut : Nat} {occ : List Nat} : ∀ {base : Nat},
    base ≤ cut → Increasing base occ → stabbed cut base occ = optList (firstAbove cut occ) := by
  induction occ with
  | nil => intro _ _ _; rfl
  | cons s rest ih =>
    intro base low inc
    obtain ⟨_, inc2⟩ := increasing_cons.mp inc
    rewrite [stabbed_cons, firstAbove_cons]
    by_cases above : cut < s
    · have hit : base ≤ cut ∧ cut < s := ⟨low, above⟩
      rewrite [if_pos hit, if_pos above, stabbed_above above inc2]
      rfl
    · have miss : ¬ (base ≤ cut ∧ cut < s) := fun h => above h.2
      rewrite [if_neg miss, if_neg above, List.nil_append]
      exact ih (Nat.le_of_not_lt above) inc2

theorem firstAbove_spec {cut s : Nat} {occ : List Nat} : ∀ {base : Nat}, Increasing base occ →
    firstAbove cut occ = some s → s ∈ occ ∧ cut < s ∧ ∀ t ∈ occ, cut < t → s ≤ t := by
  induction occ with
  | nil => intro _ _ h; simp [firstAbove] at h
  | cons x rest ih =>
    intro base inc h
    obtain ⟨_, inc2⟩ := increasing_cons.mp inc
    rewrite [firstAbove_cons] at h
    by_cases above : cut < x
    · rewrite [if_pos above] at h
      have same : x = s := Option.some.inj h
      rewrite [← same]
      refine ⟨List.mem_cons.mpr (Or.inl rfl), above, fun t mem _ => ?_⟩
      rcases List.mem_cons.mp mem with ht | inner
      · exact Nat.le_of_eq ht.symm
      · exact Nat.le_of_lt (increasing_mem inc2 inner)
    · rewrite [if_neg above] at h
      obtain ⟨m, gt, least⟩ := ih inc2 h
      refine ⟨List.mem_cons.mpr (Or.inr m), gt, fun t mem tgt => ?_⟩
      rcases List.mem_cons.mp mem with ht | inner
      · rewrite [ht] at tgt; exact absurd tgt above
      · exact least t inner tgt

/-- `writers[..].range(..=upper).next_back()`: the writer's newest occurrence
at or below the span's upper bound. -/
def latestUpTo (upper : Nat) : List Nat → Option Nat
  | [] => none
  | s :: rest => if s ≤ upper then some ((latestUpTo upper rest).getD s) else latestUpTo upper rest

theorem latestUpTo_cons (upper s : Nat) (rest : List Nat) :
    latestUpTo upper (s :: rest) =
      if s ≤ upper then some ((latestUpTo upper rest).getD s) else latestUpTo upper rest := rfl

theorem latestUpTo_none {upper : Nat} : ∀ {occ : List Nat},
    latestUpTo upper occ = none → ∀ u ∈ occ, ¬ u ≤ upper := by
  intro occ
  induction occ with
  | nil => intro _ u mem; simp at mem
  | cons s rest ih =>
    intro h u mem
    rewrite [latestUpTo_cons] at h
    by_cases below : s ≤ upper
    · rewrite [if_pos below] at h; cases h
    · rewrite [if_neg below] at h
      rcases List.mem_cons.mp mem with same | inner
      · rewrite [same]; exact below
      · exact ih h u inner

theorem latestUpTo_spec {upper : Nat} {occ : List Nat} : ∀ {base t : Nat}, Increasing base occ →
    latestUpTo upper occ = some t → t ∈ occ ∧ t ≤ upper ∧ ∀ u ∈ occ, u ≤ upper → u ≤ t := by
  induction occ with
  | nil => intro _ _ _ h; simp [latestUpTo] at h
  | cons s rest ih =>
    intro base t inc h
    obtain ⟨_, inc2⟩ := increasing_cons.mp inc
    rewrite [latestUpTo_cons] at h
    by_cases below : s ≤ upper
    · rewrite [if_pos below] at h
      cases newer : latestUpTo upper rest with
      | none =>
        rewrite [newer] at h
        have same : s = t := Option.some.inj h
        rewrite [← same]
        refine ⟨List.mem_cons.mpr (Or.inl rfl), below, fun u mem ule => ?_⟩
        rcases List.mem_cons.mp mem with hu | inner
        · exact Nat.le_of_eq hu
        · exact absurd ule (latestUpTo_none newer u inner)
      | some t' =>
        rewrite [newer] at h
        have same : t' = t := Option.some.inj h
        rewrite [← same]
        obtain ⟨m, le, most⟩ := ih inc2 newer
        refine ⟨List.mem_cons.mpr (Or.inr m), le, fun u mem ule => ?_⟩
        rcases List.mem_cons.mp mem with hu | inner
        · rewrite [hu]; exact Nat.le_of_lt (increasing_mem inc2 m)
        · exact most u inner ule
    · rewrite [if_neg below] at h
      obtain ⟨m, le, most⟩ := ih inc2 h
      refine ⟨List.mem_cons.mpr (Or.inr m), le, fun u mem ule => ?_⟩
      rcases List.mem_cons.mp mem with hu | inner
      · rewrite [hu] at ule; exact absurd ule below
      · exact most u inner ule

theorem unexpired_span_floor {idx : Index} {src : Source} {lower upper : Nat}
    (span : lower < upper) (valid : spanExpired idx src lower upper = false) :
    idx.retired src ≤ lower := by
  apply Nat.le_of_not_lt
  intro low
  have expired : spanExpired idx src lower upper = true := by
    simp only [spanExpired, Bool.and_eq_true, Bool.or_eq_true, decide_eq_true_eq]
    exact ⟨span, Or.inl low⟩
  rewrite [valid] at expired
  cases expired

/-- For an unexpired span, the writer is selected once, at its first retained
occurrence above the cut, and the emitted change carries the writer's newest
cut within the span. A writer's chain base is at most its source's retirement
floor: `previous` is the writer's last occurrence or `retired`, and eviction
only raises `retired`. -/
theorem span_selects_first_and_final {idx : Index} {src : Source} {lower upper base : Nat}
    {occ : List Nat} (span : lower < upper) (valid : spanExpired idx src lower upper = false)
    (based : base ≤ idx.retired src) (inc : Increasing base occ) {s : Nat}
    (selected : s ∈ stabbed lower base occ) (inSpan : s ≤ upper) :
    s ∈ occ ∧ lower < s ∧ (∀ t ∈ occ, lower < t → s ≤ t) ∧
      ∃ final, latestUpTo upper occ = some final ∧ s ≤ final ∧ final ≤ upper ∧
        ∀ u ∈ occ, u ≤ upper → u ≤ final := by
  have floor := unexpired_span_floor span valid
  rewrite [stabbed_is_first (Nat.le_trans based floor) inc] at selected
  cases first : firstAbove lower occ with
  | none => rewrite [first] at selected; simp [optList] at selected
  | some f =>
    rewrite [first] at selected
    have sf : s = f := by simpa [optList] using selected
    rewrite [sf] at inSpan ⊢
    obtain ⟨fm, fgt, fleast⟩ := firstAbove_spec inc first
    refine ⟨fm, fgt, fleast, ?_⟩
    cases latest : latestUpTo upper occ with
    | none => exact absurd inSpan (latestUpTo_none latest f fm)
    | some final =>
      obtain ⟨_, fle, most⟩ := latestUpTo_spec inc latest
      exact ⟨final, rfl, most f fm inSpan, fle, most⟩

/-! ## Client checks -/

/-- `OwnerStream::replay_vector`'s cursor binding. -/
structure Cursor where
  owner : Nat
  generation : Nat
  seq : Nat

inductive VectorReply where
  | invalid
  | expired (floor : Nat)
  | vector (v : Source → Nat)

def VectorReply.isVector : VectorReply → Bool
  | .vector _ => true
  | _ => false

def replayVector (origin : Cursor) (high : Nat) (idx : Index) (cursor : Cursor) : VectorReply :=
  if cursor.owner ≠ origin.owner ∨ cursor.generation ≠ origin.generation ∨ high < cursor.seq then .invalid
  else if cursor.seq = 0 then .vector (fun _ => 0)
  else if cursor.seq < idx.floor then .expired idx.floor
  else .vector (fun src => vector idx.retired cursor.seq src idx.records)

/-- Owner ordinals are compared only within the issuing owner generation. -/
theorem replay_vector_binds_owner_generation {origin cursor : Cursor} {high : Nat} {idx : Index}
    (served : (replayVector origin high idx cursor).isVector = true) :
    cursor.owner = origin.owner ∧ cursor.generation = origin.generation := by
  unfold replayVector at served
  by_cases bad : cursor.owner ≠ origin.owner ∨ cursor.generation ≠ origin.generation ∨ high < cursor.seq
  · rewrite [if_pos bad] at served; simp [VectorReply.isVector] at served
  · exact ⟨Decidable.byContradiction (fun ne => bad (Or.inl ne)),
      Decidable.byContradiction (fun ne => bad (Or.inr (Or.inl ne)))⟩

structure Emitted where
  source : Source
  sequence : Nat
  key : Nat
  committed : Nat

def pointLt (a b : Source × Nat) : Bool :=
  decide (a.1.keeper < b.1.keeper) ||
    (decide (a.1.keeper = b.1.keeper) && (decide (a.1.incarnation < b.1.incarnation) ||
      (decide (a.1.incarnation = b.1.incarnation) && decide (a.2 < b.2))))

def ordered (prior : Option (Source × Nat)) (c : Emitted) : Bool :=
  match prior with
  | none => true
  | some p => pointLt p (c.source, c.sequence)

def withinUpper (through : Source → Option Nat) (c : Emitted) : Bool :=
  match through c.source with
  | none => false
  | some upper => decide (c.sequence ≤ upper)

/-- The per-change loop of `Log::replay_advances`. -/
def acceptChanges (interval : Nat → Bool) (after : Source → Nat) (through : Source → Option Nat) :
    Option (Source × Nat) → List Emitted → Bool
  | _, [] => true
  | prior, c :: rest =>
    interval c.key && (decide (c.committed ≠ 0) && (ordered prior c &&
      (decide (after c.source < c.sequence) && (withinUpper through c &&
        acceptChanges interval after through (some (c.source, c.sequence)) rest))))

theorem acceptChanges_cons (interval : Nat → Bool) (after : Source → Nat)
    (through : Source → Option Nat) (prior : Option (Source × Nat)) (c : Emitted) (rest : List Emitted) :
    acceptChanges interval after through prior (c :: rest) =
      (interval c.key && (decide (c.committed ≠ 0) && (ordered prior c &&
        (decide (after c.source < c.sequence) && (withinUpper through c &&
          acceptChanges interval after through (some (c.source, c.sequence)) rest))))) := rfl

theorem withinUpper_spec {through : Source → Option Nat} {c : Emitted} (h : withinUpper through c = true) :
    ∃ upper, through c.source = some upper ∧ c.sequence ≤ upper := by
  unfold withinUpper at h
  cases ht : through c.source with
  | none => rewrite [ht] at h; simp at h
  | some upper => rewrite [ht] at h; exact ⟨upper, rfl, of_decide_eq_true h⟩

/-- Every accepted change lies in the requested interval and in its source's
pinned span `(after, through]`. -/
theorem accepted_change_in_span {interval : Nat → Bool} {after : Source → Nat}
    {through : Source → Option Nat} : ∀ {changes : List Emitted} {prior : Option (Source × Nat)},
    acceptChanges interval after through prior changes = true → ∀ c ∈ changes,
      interval c.key = true ∧ c.committed ≠ 0 ∧ after c.source < c.sequence ∧
        ∃ upper, through c.source = some upper ∧ c.sequence ≤ upper := by
  intro changes
  induction changes with
  | nil => intro _ _ c mem; simp at mem
  | cons a rest ih =>
    intro prior h c mem
    rewrite [acceptChanges_cons] at h
    simp only [Bool.and_eq_true, decide_eq_true_eq] at h
    obtain ⟨key, committed, _, low, up, tail⟩ := h
    rcases List.mem_cons.mp mem with same | inner
    · rewrite [same]; exact ⟨key, committed, low, withinUpper_spec up⟩
    · exact ih tail c inner

/-- `Log::advances_from` with a repaired `delivered` vector. -/
def resumeAccepts (delivered : Source → Nat) (entries : List Emitted) : Bool :=
  entries.all (fun e => decide (delivered e.source < e.sequence))

/-- A live resume from the vector of an owner prefix skips every position that
prefix delivered, whatever order the serving owner gave them. -/
theorem resume_skips_delivered_positions {retired : Source → Nat} {seq : Nat} {rs : List Record}
    (pw : rs.Pairwise Later) (above : ∀ r ∈ rs, retired r.source < r.sequence)
    {entries : List Emitted}
    (accepted : resumeAccepts (fun src => vector retired seq src rs) entries = true)
    {e : Emitted} (served : e ∈ entries) {r : Record} (delivered : r ∈ rs)
    (same : r.source = e.source) (inPrefix : r.ownerSeq ≤ seq) :
    r.sequence < e.sequence := by
  have bound := (prefix_vector_is_exact pw above delivered).mp inPrefix
  have skip := List.all_eq_true.mp accepted e served
  simp only [decide_eq_true_eq] at skip
  rewrite [same] at bound
  omega

/-! ## A partial replica response cannot establish loss -/

/-- One owner's reply as `Log::replay_advances` classifies it. A
`CursorExpired` naming another owner or stream is `other`. -/
inductive Reply where
  | page
  | expired (floor : Nat)
  | busy
  | unavailable
  | other

inductive Unready where
  | busy
  | unreachable

inductive Outcome where
  | page
  | corrupted
  | busy
  | unreachable
  | expired (floor : Nat)
  deriving DecidableEq

def Unready.outcome : Unready → Outcome
  | .busy => .busy
  | .unreachable => .unreachable

/-- The owner loop of `Log::replay_advances` and its final
`unavailable.or_else(expired).unwrap_or(Unreachable)`. -/
def settle : Option Unready → Option Nat → List Reply → Outcome
  | _, _, .page :: _ => .page
  | _, _, .other :: _ => .corrupted
  | unready, seen, .expired floor :: rest => settle unready (some (seen.getD floor)) rest
  | _, seen, .busy :: rest => settle (some .busy) seen rest
  | unready, seen, .unavailable :: rest => settle (some (unready.getD .unreachable)) seen rest
  | some unready, _, [] => unready.outcome
  | none, some floor, [] => .expired floor
  | none, none, [] => .unreachable

theorem settle_unready_not_expired {floor : Nat} : ∀ (replies : List Reply) (unready : Unready)
    (seen : Option Nat), settle (some unready) seen replies ≠ .expired floor := by
  intro replies
  induction replies with
  | nil => intro unready seen; cases unready <;> simp [settle, Unready.outcome]
  | cons r rest ih =>
    intro unready seen
    cases r with
    | page => simp [settle]
    | other => simp [settle]
    | expired g => simp only [settle]; exact ih _ _
    | busy => simp only [settle]; exact ih _ _
    | unavailable => simp only [settle]; exact ih _ _

/-- Loss is reported only when every owner asked reported expiry: one busy,
unreachable or partial owner keeps the read retryable. -/
theorem loss_needs_every_owner {floor : Nat} : ∀ (replies : List Reply) (seen : Option Nat),
    settle none seen replies = .expired floor → ∀ r ∈ replies, ∃ g, r = .expired g := by
  intro replies
  induction replies with
  | nil => intro _ _ r mem; simp at mem
  | cons a rest ih =>
    intro seen h r mem
    cases a with
    | page => simp [settle] at h
    | other => simp [settle] at h
    | expired g =>
      simp only [settle] at h
      rcases List.mem_cons.mp mem with same | inner
      · exact ⟨g, same⟩
      · exact ih _ h r inner
    | busy =>
      simp only [settle] at h
      exact absurd h (settle_unready_not_expired rest .busy seen)
    | unavailable =>
      simp only [settle] at h
      exact absurd h (settle_unready_not_expired rest _ seen)

/-! ## Mutation controls

Each control evaluates a mutated rule on a concrete state and shows that it
breaks the obligation the corresponding theorem above states. -/

section Controls

def oldSource : Source := ⟨1, 0⟩
def newSource : Source := ⟨1, 1⟩

/-- Compare owner ordinals across generations: the shipped check refuses a
cursor of another generation, the mutant serves its vector. -/
def replayVectorAnyGeneration (origin : Cursor) (high : Nat) (idx : Index) (cursor : Cursor) : VectorReply :=
  if cursor.owner ≠ origin.owner ∨ high < cursor.seq then .invalid
  else if cursor.seq = 0 then .vector (fun _ => 0)
  else if cursor.seq < idx.floor then .expired idx.floor
  else .vector (fun src => vector idx.retired cursor.seq src idx.records)

theorem control_cross_generation_cursor :
    let idx : Index := ⟨0, fun _ => 0, [⟨1, oldSource, 4, none, none⟩]⟩
    (replayVector ⟨7, 2, 0⟩ 1 idx ⟨7, 1, 1⟩).isVector = false ∧
      (replayVectorAnyGeneration ⟨7, 2, 0⟩ 1 idx ⟨7, 1, 1⟩).isVector = true := by
  decide

/-- Collapse source incarnations: keying the vector by keeper lets a newer
incarnation's position stand for an older one. -/
def vectorByKeeper (retired : Source → Nat) (seq : Nat) (src : Source) : List Record → Nat
  | [] => retired src
  | r :: rs => if r.source.keeper = src.keeper ∧ r.ownerSeq ≤ seq then r.sequence
    else vectorByKeeper retired seq src rs

theorem control_collapsed_incarnations :
    let rs : List Record := [⟨2, newSource, 3, none, none⟩, ⟨1, oldSource, 9, none, none⟩]
    (decide (1 ≤ 2) = decide (9 ≤ vector (fun _ => 0) 2 oldSource rs)) ∧
      ¬ (decide (1 ≤ 2) = decide (9 ≤ vectorByKeeper (fun _ => 0) 2 oldSource rs)) := by
  decide

/-- Count an out-of-range entry: dropping the `through` bound admits a change
above the pinned span. -/
def acceptUnbounded (interval : Nat → Bool) (after : Source → Nat) :
    Option (Source × Nat) → List Emitted → Bool
  | _, [] => true
  | prior, c :: rest =>
    interval c.key && (decide (c.committed ≠ 0) && (ordered prior c &&
      (decide (after c.source < c.sequence) &&
        acceptUnbounded interval after (some (c.source, c.sequence)) rest)))

theorem control_out_of_range_entry :
    let change : Emitted := ⟨oldSource, 8, 5, 1⟩
    acceptChanges (fun _ => true) (fun _ => 0) (fun _ => some 6) none [change] = false ∧
      acceptUnbounded (fun _ => true) (fun _ => 0) none [change] = true := by
  decide

/-- Ignore a backfill jump: without the gap clause a span crossing a source
gap is served. -/
def spanExpiredIgnoringGaps (idx : Index) (src : Source) (lower upper : Nat) : Bool :=
  decide (lower < upper) && decide (lower < idx.retired src)

theorem control_backfill_jump :
    let idx : Index := ⟨0, fun _ => 0, [⟨1, oldSource, 10, some 3, none⟩]⟩
    spanExpired idx oldSource 5 8 = true ∧ spanExpiredIgnoringGaps idx oldSource 5 8 = false := by
  decide

/-- Advance through a retired prefix: without the retirement clause a span
starting below an evicted position is served, and the index then misses the
writer whose first retained occurrence recorded the evicted position. -/
def spanExpiredIgnoringRetirement (idx : Index) (src : Source) (lower upper : Nat) : Bool :=
  decide (lower < upper) && gapCrosses upper (firstGap src lower idx.records)

theorem control_retired_prefix :
    let idx : Index := ⟨1, fun _ => 5, [⟨2, oldSource, 7, none, none⟩]⟩
    spanExpired idx oldSource 3 9 = true ∧ spanExpiredIgnoringRetirement idx oldSource 3 9 = false ∧
      stabbed 3 5 [7] = [] ∧ firstAbove 3 [7] = some 7 := by
  decide

/-- Restore without the chain check (before 27641e95): a gap behind its
source's earlier position restores, and behind a non-crossing gap the page
serves a span that the later gap crosses. -/
def restoreUnchained (idx : Index) (r : Record) : Option Index :=
  if lastOwner idx.floor idx.records + 1 = r.ownerSeq ∧ r.sequence ≠ 0 ∧ gapOk r = true ∧
      lastSource idx.retired r.source idx.records < r.sequence then
    some { idx with records := r :: idx.records }
  else none

def restoreAllUnchained (idx : Index) : List Record → Option Index
  | [] => some idx
  | r :: rs => (restoreUnchained idx r).bind (fun next => restoreAllUnchained next rs)

theorem control_unchained_restore :
    let image : List Record := [⟨1, oldSource, 8, some 7, none⟩, ⟨2, oldSource, 12, some 2, none⟩]
    (restoreAll ⟨0, fun _ => 0, []⟩ image).isSome = false ∧
      (restoreAllUnchained ⟨0, fun _ => 0, []⟩ image).isSome = true ∧
      spanExpired ⟨0, fun _ => 0, image.reverse⟩ oldSource 5 6 = false ∧ decide (2 < 6) = true := by
  decide

/-- Partial replica loss: a mutant that lets the first expiry win over a busy
owner reports loss that the shipped order keeps retryable. -/
def settleFirstExpiry : Option Unready → List Reply → Outcome
  | _, .expired floor :: _ => .expired floor
  | _, .page :: _ => .page
  | _, .other :: _ => .corrupted
  | _, .busy :: rest => settleFirstExpiry (some .busy) rest
  | unready, .unavailable :: rest => settleFirstExpiry (some (unready.getD .unreachable)) rest
  | some unready, [] => unready.outcome
  | none, [] => .unreachable

theorem control_partial_loss :
    settle none none [.busy, .expired 4] = .busy ∧
      settleFirstExpiry none [.busy, .expired 4] = .expired 4 := by
  decide

end Controls

end Logkeeper.Feed.OwnerReplay
