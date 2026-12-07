namespace Logkeeper.Feed.ViewGrace

/-! LKVIEW-GRACE: separate watermarks for overlapping owner views.

A projection of `OwnerStream::{watermark,begin_backfill,release_views_before}`
in `keeper/src/advances/owner.rs` and of `Views::{install,get,oldest_readable}`
in `keeper/src/store/owner/views.rs`.

`marks v t s` is `view_watermarks[v]` holding the mark `(t, s)`: the source
`s` certified view `v` through time `t`. Per source the owner keeps its
current `view` and `watermark` and the `previous` views it certified
(`previous_views`). A view's certificate is read from its own marks only:
`complete_view` binds them to the view's signed members and returns their
minimum or Busy (`Feed/OwnerCertification.lean`,
`complete_is_min_over_members` and `missing_member_is_busy`). The
`ready`/`through` admission checks of `watermark` only refuse more and are
outside the projection. -/

abbrev Src := Nat

structure SState where
  view : Nat
  watermark : Option Int
  previous : Nat → Option Int

structure Owner where
  src : Src → SState
  marks : Nat → Int → Src → Bool

def upd (f : Src → SState) (k : Src) (x : SState) : Src → SState :=
  fun y => if y = k then x else f y

def setMark (m : Nat → Int → Src → Bool) (v : Nat) (t : Int) (s : Src) (b : Bool) : Nat → Int → Src → Bool :=
  fun v' t' s' => if v' = v ∧ t' = t ∧ s' = s then b else m v' t' s'

def setPrev (p : Nat → Option Int) (v : Nat) (x : Option Int) : Nat → Option Int :=
  fun v' => if v' = v then x else p v'

theorem upd_same (f : Src → SState) (k : Src) (x : SState) : upd f k x k = x := by
  show (if k = k then x else f k) = x
  exact if_pos rfl

theorem upd_other (f : Src → SState) {k y : Src} (x : SState) (h : y ≠ k) : upd f k x y = f y := by
  show (if y = k then x else f y) = f y
  exact if_neg h

theorem setMark_apply (m : Nat → Int → Src → Bool) (v : Nat) (t : Int) (s : Src) (b : Bool)
    (v' : Nat) (t' : Int) (s' : Src) :
    setMark m v t s b v' t' s' = if v' = v ∧ t' = t ∧ s' = s then b else m v' t' s' := rfl

theorem setPrev_apply (p : Nat → Option Int) (v : Nat) (x : Option Int) (v' : Nat) :
    setPrev p v x v' = if v' = v then x else p v' := rfl

/-! ## The index agrees with the per-source state -/

/-- Every mark of `s` is its current watermark or one of its previous
views, and previous views are older than the current one. -/
def SrcInv (st : SState) (marks : Nat → Int → Src → Bool) (s : Src) : Prop :=
  (∀ v t, marks v t s = true → (st.view = v ∧ st.watermark = some t) ∨ st.previous v = some t) ∧
    (∀ v, st.previous v ≠ none → v < st.view)

def Inv (o : Owner) : Prop := ∀ s, SrcInv (o.src s) o.marks s

/-- The common tail of `watermark`: record the new current watermark and
insert its mark into its own view. -/
def commit (o : Owner) (s : Src) (time : Int) (view : Nat) (prev : Nat → Option Int)
    (marks : Nat → Int → Src → Bool) : Owner :=
  ⟨upd o.src s ⟨view, some time, prev⟩, setMark marks view time s true⟩

def afterWatermark (o : Owner) (s : Src) (time : Int) (view : Nat) (st : SState) :
    Option Int → Bool × Owner
  | none => (true, commit o s time view st.previous o.marks)
  | some before =>
    if view = st.view ∧ time ≤ before then (true, o)
    else if time < before then (false, o)
    else if view = st.view then
      (true, commit o s time view st.previous (setMark o.marks st.view before s false))
    else if o.marks st.view before s = true then
      (true, commit o s time view (setPrev st.previous st.view (some before)) o.marks)
    else (true, commit o s time view st.previous o.marks)

/-- `OwnerStream::watermark`. -/
def watermark (o : Owner) (s : Src) (time : Int) (view : Nat) : Bool × Owner :=
  if view = 0 ∨ view < (o.src s).view then (false, o)
  else afterWatermark o s time view (o.src s) (o.src s).watermark

theorem watermark_eq (o : Owner) (s : Src) (time : Int) (view : Nat) :
    watermark o s time view =
      if view = 0 ∨ view < (o.src s).view then (false, o)
      else afterWatermark o s time view (o.src s) (o.src s).watermark := rfl

theorem afterWatermark_some (o : Owner) (s : Src) (time : Int) (view : Nat) (st : SState) (before : Int) :
    afterWatermark o s time view st (some before) =
      if view = st.view ∧ time ≤ before then (true, o)
      else if time < before then (false, o)
      else if view = st.view then
        (true, commit o s time view st.previous (setMark o.marks st.view before s false))
      else if o.marks st.view before s = true then
        (true, commit o s time view (setPrev st.previous st.view (some before)) o.marks)
      else (true, commit o s time view st.previous o.marks) := rfl

theorem commit_inv {o : Owner} {s : Src} {time : Int} {view : Nat} {prev : Nat → Option Int}
    {marks : Nat → Int → Src → Bool} (inv : Inv o)
    (order : ∀ v, prev v ≠ none → v < view)
    (held : ∀ v t, marks v t s = true → (v = view ∧ t = time) ∨ prev v = some t)
    (others : ∀ v t s', s' ≠ s → marks v t s' = o.marks v t s') :
    Inv (commit o s time view prev marks) := by
  intro s'
  by_cases same : s' = s
  · rewrite [same]
    show SrcInv (upd o.src s ⟨view, some time, prev⟩ s) (setMark marks view time s true) s
    rewrite [upd_same]
    refine ⟨fun v t h => ?_, order⟩
    rewrite [setMark_apply] at h
    by_cases fresh : v = view ∧ t = time ∧ s = s
    · left
      rewrite [fresh.1, fresh.2.1]
      exact ⟨rfl, rfl⟩
    · rewrite [if_neg fresh] at h
      rcases held v t h with ⟨atView, atTime⟩ | earlier
      · left
        rewrite [atView, atTime]
        exact ⟨rfl, rfl⟩
      · exact Or.inr earlier
  · show SrcInv (upd o.src s ⟨view, some time, prev⟩ s') (setMark marks view time s true) s'
    rewrite [upd_other o.src _ same]
    obtain ⟨marked, ordered⟩ := inv s'
    refine ⟨fun v t h => marked v t ?_, ordered⟩
    have notNew : ¬ (v = view ∧ t = time ∧ s' = s) := fun e => same e.2.2
    rewrite [setMark_apply, if_neg notNew, others v t s' same] at h
    exact h

/-- Watermarks keep the index in agreement with the per-source state. -/
theorem watermark_inv {o : Owner} {s : Src} {time : Int} {view : Nat} (inv : Inv o) :
    Inv (watermark o s time view).2 := by
  rewrite [watermark_eq]
  by_cases refused : view = 0 ∨ view < (o.src s).view
  · rewrite [if_pos refused]; exact inv
  · rewrite [if_neg refused]
    have notOlder : (o.src s).view ≤ view := Nat.le_of_not_lt (fun lt => refused (Or.inr lt))
    obtain ⟨marked, ordered⟩ := inv s
    have unchanged : ∀ v t s', s' ≠ s → o.marks v t s' = o.marks v t s' := fun _ _ _ _ => rfl
    cases hw : (o.src s).watermark with
    | none =>
      show Inv (commit o s time view (o.src s).previous o.marks)
      refine commit_inv inv (fun v p => Nat.lt_of_lt_of_le (ordered v p) notOlder) ?_ unchanged
      intro v t h
      rcases marked v t h with ⟨_, current⟩ | earlier
      · rewrite [hw] at current; cases current
      · exact Or.inr earlier
    | some before =>
      rewrite [afterWatermark_some]
      by_cases idle : view = (o.src s).view ∧ time ≤ before
      · rewrite [if_pos idle]; exact inv
      · rewrite [if_neg idle]
        by_cases behind : time < before
        · rewrite [if_pos behind]; exact inv
        · rewrite [if_neg behind]
          by_cases sameView : view = (o.src s).view
          · rewrite [if_pos sameView]
            refine commit_inv inv (fun v p => ?_) ?_ ?_
            · rewrite [sameView]; exact ordered v p
            · intro v t h
              rewrite [setMark_apply] at h
              by_cases old : v = (o.src s).view ∧ t = before ∧ s = s
              · rewrite [if_pos old] at h; cases h
              · rewrite [if_neg old] at h
                rcases marked v t h with ⟨atView, current⟩ | earlier
                · rewrite [hw] at current
                  have tb : before = t := Option.some.inj current
                  exact absurd (show v = (o.src s).view ∧ t = before ∧ s = s from
                    ⟨atView.symm, tb.symm, rfl⟩) old
                · exact Or.inr earlier
            · intro v t s' other
              have notOld : ¬ (v = (o.src s).view ∧ t = before ∧ s' = s) := fun e => other e.2.2
              rewrite [setMark_apply, if_neg notOld]
              rfl
          · have newer : (o.src s).view < view := by omega
            by_cases contained : o.marks (o.src s).view before s = true
            · rewrite [if_neg sameView, if_pos contained]
              refine commit_inv inv ?_ ?_ unchanged
              · intro v p
                rewrite [setPrev_apply] at p
                by_cases atOld : v = (o.src s).view
                · rewrite [atOld]; exact newer
                · rewrite [if_neg atOld] at p
                  exact Nat.lt_trans (ordered v p) newer
              · intro v t h
                right
                rewrite [setPrev_apply]
                rcases marked v t h with ⟨atView, current⟩ | earlier
                · rewrite [if_pos atView.symm]
                  rewrite [hw] at current
                  exact current
                · have below : v < (o.src s).view := ordered v (by rewrite [earlier]; intro e; cases e)
                  rewrite [if_neg (Nat.ne_of_lt below)]
                  exact earlier
            · rewrite [if_neg sameView, if_neg contained]
              refine commit_inv inv (fun v p => Nat.lt_trans (ordered v p) newer) ?_ unchanged
              intro v t h
              rcases marked v t h with ⟨atView, current⟩ | earlier
              · rewrite [hw] at current
                have tb : before = t := Option.some.inj current
                rewrite [← atView, ← tb] at h
                exact absurd h contained
              · exact Or.inr earlier

/-- Installing a newer view does not erase an older view's certificate: a
watermark changes no view's marks except its own. -/
theorem watermark_keeps_other_views {o : Owner} {s : Src} {time : Int} {view : Nat} {v : Nat}
    (other : v ≠ view) (t : Int) (s' : Src) :
    (watermark o s time view).2.marks v t s' = o.marks v t s' := by
  rewrite [watermark_eq]
  by_cases refused : view = 0 ∨ view < (o.src s).view
  · rewrite [if_pos refused]; rfl
  · rewrite [if_neg refused]
    have fresh : ¬ (v = view ∧ t = time ∧ s' = s) := fun e => other e.1
    cases hw : (o.src s).watermark with
    | none =>
      show setMark o.marks view time s true v t s' = o.marks v t s'
      rewrite [setMark_apply, if_neg fresh]
      rfl
    | some before =>
      rewrite [afterWatermark_some]
      by_cases idle : view = (o.src s).view ∧ time ≤ before
      · rewrite [if_pos idle]; rfl
      · rewrite [if_neg idle]
        by_cases behind : time < before
        · rewrite [if_pos behind]; rfl
        · rewrite [if_neg behind]
          by_cases sameView : view = (o.src s).view
          · rewrite [if_pos sameView]
            show setMark (setMark o.marks (o.src s).view before s false) view time s true v t s' = o.marks v t s'
            have notOld : ¬ (v = (o.src s).view ∧ t = before ∧ s' = s) :=
              fun e => other (e.1.trans sameView.symm)
            rewrite [setMark_apply, if_neg fresh, setMark_apply, if_neg notOld]
            rfl
          · by_cases contained : o.marks (o.src s).view before s = true
            · rewrite [if_neg sameView, if_pos contained]
              show setMark o.marks view time s true v t s' = o.marks v t s'
              rewrite [setMark_apply, if_neg fresh]
              rfl
            · rewrite [if_neg sameView, if_neg contained]
              show setMark o.marks view time s true v t s' = o.marks v t s'
              rewrite [setMark_apply, if_neg fresh]
              rfl

/-- A view gains a mark only from a delivery for that view: the new mark is
the delivering source's own. -/
theorem watermark_adds_only_its_own {o : Owner} {s : Src} {time : Int} {view : Nat} {t : Int} {s' : Src}
    (h : (watermark o s time view).2.marks view t s' = true) :
    o.marks view t s' = true ∨ (t = time ∧ s' = s) := by
  by_cases mine : t = time ∧ s' = s
  · exact Or.inr mine
  · left
    have fresh : ¬ (view = view ∧ t = time ∧ s' = s) := fun e => mine e.2
    revert h
    rewrite [watermark_eq]
    by_cases refused : view = 0 ∨ view < (o.src s).view
    · rewrite [if_pos refused]; exact id
    · rewrite [if_neg refused]
      cases hw : (o.src s).watermark with
      | none =>
        intro h
        change setMark o.marks view time s true view t s' = true at h
        rewrite [setMark_apply, if_neg fresh] at h
        exact h
      | some before =>
        rewrite [afterWatermark_some]
        by_cases idle : view = (o.src s).view ∧ time ≤ before
        · rewrite [if_pos idle]; exact id
        · rewrite [if_neg idle]
          by_cases behind : time < before
          · rewrite [if_pos behind]; exact id
          · rewrite [if_neg behind]
            by_cases sameView : view = (o.src s).view
            · rewrite [if_pos sameView]
              intro h
              change setMark (setMark o.marks (o.src s).view before s false) view time s true view t s' = true at h
              rewrite [setMark_apply, if_neg fresh, setMark_apply] at h
              by_cases old : view = (o.src s).view ∧ t = before ∧ s' = s
              · rewrite [if_pos old] at h; cases h
              · rewrite [if_neg old] at h; exact h
            · by_cases contained : o.marks (o.src s).view before s = true
              · rewrite [if_neg sameView, if_pos contained]
                intro h
                change setMark o.marks view time s true view t s' = true at h
                rewrite [setMark_apply, if_neg fresh] at h
                exact h
              · rewrite [if_neg sameView, if_neg contained]
                intro h
                change setMark o.marks view time s true view t s' = true at h
                rewrite [setMark_apply, if_neg fresh] at h
                exact h

/-! ## A real source gap invalidates every certificate of that source -/

/-- The views `begin_backfill` clears: the previous views, with the current
view's watermark inserted. -/
def gapViews (st : SState) : Nat → Option Int :=
  match st.watermark with
  | some t => setPrev st.previous st.view (some t)
  | none => st.previous

/-- The gap branch of `OwnerStream::begin_backfill`. -/
def gap (o : Owner) (s : Src) : Owner :=
  ⟨upd o.src s ⟨0, none, fun _ => none⟩,
    fun v t s' => if s' = s ∧ gapViews (o.src s) v = some t then false else o.marks v t s'⟩

theorem gap_marks (o : Owner) (s : Src) (v : Nat) (t : Int) (s' : Src) :
    (gap o s).marks v t s' = if s' = s ∧ gapViews (o.src s) v = some t then false else o.marks v t s' := rfl

theorem gap_clears_source {o : Owner} (inv : Inv o) (s : Src) (v : Nat) (t : Int) :
    (gap o s).marks v t s = false := by
  rewrite [gap_marks]
  cases m : o.marks v t s with
  | false =>
    by_cases hit : s = s ∧ gapViews (o.src s) v = some t
    · rewrite [if_pos hit]; rfl
    · rewrite [if_neg hit]; rfl
  | true =>
    obtain ⟨marked, ordered⟩ := inv s
    have cleared : gapViews (o.src s) v = some t := by
      unfold gapViews
      rcases marked v t m with ⟨atView, current⟩ | earlier
      · rewrite [current]
        show setPrev (o.src s).previous (o.src s).view (some t) v = some t
        rewrite [setPrev_apply, if_pos atView.symm]
        rfl
      · cases hw : (o.src s).watermark with
        | none => exact earlier
        | some w =>
          have below : v < (o.src s).view := ordered v (by rewrite [earlier]; intro e; cases e)
          show setPrev (o.src s).previous (o.src s).view (some w) v = some t
          rewrite [setPrev_apply, if_neg (Nat.ne_of_lt below)]
          exact earlier
    have hit : s = s ∧ gapViews (o.src s) v = some t := ⟨rfl, cleared⟩
    rewrite [if_pos hit]
    rfl

theorem gap_inv {o : Owner} (inv : Inv o) (s : Src) : Inv (gap o s) := by
  intro s'
  by_cases same : s' = s
  · rewrite [same]
    show SrcInv (upd o.src s ⟨0, none, fun _ => none⟩ s) (gap o s).marks s
    rewrite [upd_same]
    refine ⟨fun v t h => ?_, fun v p => absurd (rfl : (none : Option Int) = none) p⟩
    rewrite [gap_clears_source inv s v t] at h
    cases h
  · show SrcInv (upd o.src s ⟨0, none, fun _ => none⟩ s') (gap o s).marks s'
    rewrite [upd_other o.src _ same]
    obtain ⟨marked, ordered⟩ := inv s'
    refine ⟨fun v t h => marked v t ?_, ordered⟩
    have notGap : ¬ (s' = s ∧ gapViews (o.src s) v = some t) := fun e => same e.1
    rewrite [gap_marks, if_neg notGap] at h
    exact h

/-- A view certifies its members when each holds a mark in that view. -/
def Certifies (marks : Nat → Int → Src → Bool) (members : List Src) (v : Nat) : Prop :=
  ∀ m ∈ members, ∃ t, marks v t m = true

/-- After a real source gap no view with that source as a member is
certified, so `complete_view` is Busy before any page in it is returned. -/
theorem gap_invalidates_views {o : Owner} (inv : Inv o) {s : Src} {members : List Src}
    (member : s ∈ members) (v : Nat) : ¬ Certifies (gap o s).marks members v := by
  intro certified
  obtain ⟨t, h⟩ := certified s member
  rewrite [gap_clears_source inv s v t] at h
  cases h

/-- A gap leaves every other source's marks in every view. -/
theorem gap_keeps_other_sources (o : Owner) {s s' : Src} (other : s' ≠ s) (v : Nat) (t : Int) :
    (gap o s).marks v t s' = o.marks v t s' := by
  have notGap : ¬ (s' = s ∧ gapViews (o.src s) v = some t) := fun e => other e.1
  rewrite [gap_marks, if_neg notGap]
  rfl

/-! ## Expired grace views are reclaimed in bounded turns -/

/-- One `pop_first` of `release_views_before`: drop the mark and the
source's record of that previous view. -/
def releaseOne (o : Owner) (pick : Nat × Int × Src) : Owner :=
  ⟨upd o.src pick.2.2 ⟨(o.src pick.2.2).view, (o.src pick.2.2).watermark,
      setPrev (o.src pick.2.2).previous pick.1 none⟩,
    setMark o.marks pick.1 pick.2.1 pick.2.2 false⟩

/-- `release_views_before(oldest, batch)`: `order` lists the index's marks
in its order (by view first), and the turn pops at most `batch` of those
below `oldest`. -/
def releaseTurn (o : Owner) (oldest batch : Nat) (order : List (Nat × Int × Src)) : Owner :=
  ((order.takeWhile (fun p => decide (p.1 < oldest))).take batch).foldl releaseOne o

theorem releaseTurn_bounded (oldest batch : Nat) (order : List (Nat × Int × Src)) :
    ((order.takeWhile (fun p => decide (p.1 < oldest))).take batch).length ≤ batch :=
  List.length_take_le batch _

theorem releaseOne_keeps_view {o : Owner} {pick : Nat × Int × Src} {v : Nat} (other : v ≠ pick.1)
    (t : Int) (s : Src) : (releaseOne o pick).marks v t s = o.marks v t s := by
  show setMark o.marks pick.1 pick.2.1 pick.2.2 false v t s = o.marks v t s
  have notPicked : ¬ (v = pick.1 ∧ t = pick.2.1 ∧ s = pick.2.2) := fun e => other e.1
  rewrite [setMark_apply, if_neg notPicked]
  rfl

theorem picks_below {oldest : Nat} : ∀ {order : List (Nat × Int × Src)} {p : Nat × Int × Src},
    p ∈ order.takeWhile (fun p => decide (p.1 < oldest)) → p.1 < oldest := by
  intro order
  induction order with
  | nil => intro p mem; simp at mem
  | cons a rest ih =>
    intro p mem
    by_cases below : a.1 < oldest
    · have step : (a :: rest).takeWhile (fun p => decide (p.1 < oldest)) =
          a :: rest.takeWhile (fun p => decide (p.1 < oldest)) := by
        simp [List.takeWhile, below]
      rewrite [step] at mem
      rcases List.mem_cons.mp mem with same | inner
      · rewrite [same]; exact below
      · exact ih inner
    · have step : (a :: rest).takeWhile (fun p => decide (p.1 < oldest)) = [] := by
        simp [List.takeWhile, below]
      rewrite [step] at mem
      simp at mem

theorem foldl_release_keeps {v : Nat} : ∀ (picks : List (Nat × Int × Src)) (o : Owner),
    (∀ p ∈ picks, p.1 < v ∨ v < p.1) → ∀ t s, (picks.foldl releaseOne o).marks v t s = o.marks v t s := by
  intro picks
  induction picks with
  | nil => intro o _ t s; rfl
  | cons p rest ih =>
    intro o apart t s
    have restApart : ∀ q ∈ rest, q.1 < v ∨ v < q.1 := fun q hq => apart q (List.mem_cons.mpr (Or.inr hq))
    have other : v ≠ p.1 := by
      rcases apart p (List.mem_cons.mpr (Or.inl rfl)) with lt | gt <;> omega
    show (rest.foldl releaseOne (releaseOne o p)).marks v t s = o.marks v t s
    rewrite [ih (releaseOne o p) restApart t s]
    exact releaseOne_keeps_view other t s

/-- A release turn never touches a view at or above `oldest`. -/
theorem release_keeps_readable {o : Owner} {oldest batch : Nat} {order : List (Nat × Int × Src)}
    {v : Nat} (readable : oldest ≤ v) (t : Int) (s : Src) :
    (releaseTurn o oldest batch order).marks v t s = o.marks v t s := by
  apply foldl_release_keeps
  intro p hp
  left
  exact Nat.lt_of_lt_of_le (picks_below (List.mem_of_mem_take hp)) readable

/-- `Views::{get,oldest_readable}`: grace entries `(until, epoch)` in
`grace` order; an old view is readable while `now < until`. -/
def oldestReadable (now : Int) (current : Nat) : List (Int × Nat) → Nat
  | [] => current
  | g :: rest => if now < g.1 then g.2 else oldestReadable now current rest

/-- Grace deadlines and epochs both increase along the grace order
(`until` is at least the last deadline, and epochs are installed in order). -/
def Monotone : List (Int × Nat) → Prop
  | [] => True
  | g :: rest => (∀ h ∈ rest, g.1 ≤ h.1 ∧ g.2 < h.2) ∧ Monotone rest

/-- Every view still readable is at or above `oldest_readable`, so a release
turn bounded by it keeps the marks of every view a prior owner may serve. -/
theorem readable_at_or_above_oldest {now : Int} {current : Nat} : ∀ {grace : List (Int × Nat)},
    Monotone grace → ∀ {g : Int × Nat}, g ∈ grace → now < g.1 → oldestReadable now current grace ≤ g.2 := by
  intro grace
  induction grace with
  | nil => intro _ g mem; simp at mem
  | cons a rest ih =>
    intro mono g mem live
    obtain ⟨later, monoRest⟩ := mono
    show (if now < a.1 then a.2 else oldestReadable now current rest) ≤ g.2
    rcases List.mem_cons.mp mem with same | inner
    · rewrite [← same, if_pos live]
      exact Nat.le_refl _
    · by_cases first : now < a.1
      · rewrite [if_pos first]
        exact Nat.le_of_lt (later g inner).2
      · rewrite [if_neg first]
        exact ih monoRest inner live

theorem grace_release_keeps_live_views {o : Owner} {now : Int} {current batch : Nat}
    {grace : List (Int × Nat)} {order : List (Nat × Int × Src)} (mono : Monotone grace)
    {g : Int × Nat} (held : g ∈ grace) (live : now < g.1) (t : Int) (s : Src) :
    (releaseTurn o (oldestReadable now current grace) batch order).marks g.2 t s = o.marks g.2 t s :=
  release_keeps_readable (readable_at_or_above_oldest mono held live) t s

/-! ## Mutation controls -/

section Controls

/-- Source 0 certified view 1 at time 5 and view 2 at time 7. -/
def o0 : Owner :=
  ⟨fun _ => ⟨2, some 7, fun v => if v = 1 then some 5 else none⟩,
    fun v t s => decide (((v = 1 ∧ t = 5) ∨ (v = 2 ∧ t = 7)) ∧ s = 0)⟩

/-- Replace instead of preserving the older view watermark. -/
def watermarkReplacing (o : Owner) (s : Src) (time : Int) (view : Nat) : Owner :=
  commit o s time view (o.src s).previous
    (match (o.src s).watermark with
     | some before => setMark o.marks (o.src s).view before s false
     | none => o.marks)

/-- Copy a watermark into a new view without a new source delivery. -/
def installCopying (o : Owner) (from_ into : Nat) : Owner :=
  ⟨o.src, fun v t s => if v = into then o.marks from_ t s else o.marks v t s⟩

/-- Compact away a live view's watermark: release at or above `oldest`. -/
def releaseIgnoringOldest (o : Owner) (batch : Nat) (order : List (Nat × Int × Src)) : Owner :=
  (order.take batch).foldl releaseOne o

/-- Let a source gap leave prior readiness intact: clear only the current
view's mark. -/
def gapCurrentOnly (o : Owner) (s : Src) : Owner :=
  ⟨upd o.src s ⟨0, none, fun _ => none⟩,
    fun v t s' => if s' = s ∧ v = (o.src s).view ∧ (o.src s).watermark = some t then false
      else o.marks v t s'⟩

theorem control_grace :
    -- replacing loses view 2's certificate when view 3 is delivered
    ((watermark o0 0 9 3).2.marks 2 7 0 = true ∧ (watermarkReplacing o0 0 9 3).marks 2 7 0 = false) ∧
    -- copying certifies view 3 while source 0 has delivered nothing for it
    ((installCopying o0 2 3).marks 3 7 0 = true ∧ o0.marks 3 7 0 = false ∧
      (o0.src 0).view = 2 ∧ (o0.src 0).previous 3 = none) ∧
    -- compaction past oldest drops the live view 2
    ((releaseIgnoringOldest o0 2 [(1, 5, 0), (2, 7, 0)]).marks 2 7 0 = false ∧
      (releaseTurn o0 2 2 [(1, 5, 0), (2, 7, 0)]).marks 2 7 0 = true ∧
      (releaseTurn o0 2 2 [(1, 5, 0), (2, 7, 0)]).marks 1 5 0 = false) ∧
    -- a gap clearing only the current view leaves view 1 certified
    ((gapCurrentOnly o0 0).marks 1 5 0 = true ∧ (gap o0 0).marks 1 5 0 = false ∧
      (gap o0 0).marks 2 7 0 = false) := by
  decide

end Controls

end Logkeeper.Feed.ViewGrace
