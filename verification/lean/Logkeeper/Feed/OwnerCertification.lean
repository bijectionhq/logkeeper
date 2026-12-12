namespace Logkeeper.Feed.OwnerCertification

/-! LKVIEW-BOUNDED-CERTIFICATION and LKVIEW-MEMBER-IDENTITY.

A projection of `OwnerStream::{has_predecessor_marks,complete_view}` in
`keeper/src/advances/owner.rs` and of `ViewWatermarks` in
`keeper/src/advances/owner/watermarks.rs`.

A `SourceIncarnation` is its keeper and its 128-bit incarnation, whose high
64 bits are the epoch of the view that joined it (`incarnation >> 64`); the
model keeps that epoch as `born` and the low bits as `nonce`. A watermark
time is an `i64`, here an `Int`. -/

structure Source where
  keeper : Nat
  born : Nat
  nonce : Nat
  deriving DecidableEq, Repr

/-! ## Predecessor closure: a resumable, bounded frontier -/

/-- One member passes the closure check: it joined after the transition, or
the origin stream's durable boundary holds its own marker for exactly that
transition. `marks` is that boundary, keyed by the exact incarnation. -/
def verified (transition : Nat) (marks : Source → Option Nat) (m : Source) : Bool :=
  decide (transition < m.born) || decide (marks m = some transition)

/-- The loop over `members[next..].iter().take(limit)`: whether no member
failed, and how many members passed before the loop stopped. -/
def scan (transition : Nat) (marks : Source → Option Nat) : List Source → Nat → Bool × Nat
  | [], _ => (true, 0)
  | _ :: _, 0 => (true, 0)
  | m :: rest, limit + 1 =>
    if verified transition marks m = true then
      ((scan transition marks rest limit).1, (scan transition marks rest limit).2 + 1)
    else (false, 0)

/-- `closure_check.get_or_insert((view, 0))`, reset on another view. -/
def startAt (check : Option (Nat × Nat)) (view : Nat) : Nat :=
  match check with
  | some (v, n) => if v = view then n else 0
  | none => 0

/-- `OwnerStream::has_predecessor_marks`: the answer and the stored frontier. -/
def hasPredecessorMarks (check : Option (Nat × Nat)) (view transition : Nat)
    (marks : Source → Option Nat) (members : List Source) (limit : Nat) : Bool × (Nat × Nat) :=
  ((scan transition marks (members.drop (startAt check view)) limit).1 &&
      decide (startAt check view + (scan transition marks (members.drop (startAt check view)) limit).2 =
        members.length),
    (view, startAt check view + (scan transition marks (members.drop (startAt check view)) limit).2))

theorem scan_spec {transition : Nat} {marks : Source → Option Nat} : ∀ (l : List Source) (limit : Nat),
    (scan transition marks l limit).2 ≤ limit ∧ (scan transition marks l limit).2 ≤ l.length ∧
      ∀ x ∈ l.take (scan transition marks l limit).2, verified transition marks x = true
  | [], limit => by simp [scan]
  | m :: rest, 0 => by simp [scan]
  | m :: rest, limit + 1 => by
    by_cases ok : verified transition marks m = true
    · obtain ⟨bounded, within, passed⟩ := scan_spec rest limit
      have e : scan transition marks (m :: rest) (limit + 1) =
          ((scan transition marks rest limit).1, (scan transition marks rest limit).2 + 1) := by
        simp [scan, ok]
      rewrite [e]
      dsimp only
      refine ⟨Nat.succ_le_succ bounded, by simpa only [List.length_cons] using Nat.succ_le_succ within, ?_⟩
      intro x mem
      have mem' : x ∈ m :: rest.take (scan transition marks rest limit).2 := mem
      rcases List.mem_cons.mp mem' with same | inner
      · rewrite [same]; exact ok
      · exact passed x inner
    · have e : scan transition marks (m :: rest) (limit + 1) = (false, 0) := by
        simp [scan, ok]
      rewrite [e]
      simp

theorem take_split : ∀ (l : List Source) (n k : Nat), l.take (n + k) = l.take n ++ (l.drop n).take k
  | l, 0, k => by simp
  | [], n + 1, k => by simp
  | a :: l, n + 1, k => by
    rewrite [show n + 1 + k = (n + k) + 1 by omega]
    simp [take_split l n k]

theorem take_all : ∀ (l : List Source) (k : Nat), l.length ≤ k → l.take k = l
  | [], _, _ => by simp
  | a :: l, 0, h => by simp at h
  | a :: l, k + 1, h => by
    have h' : l.length ≤ k := by simp at h; omega
    simp [take_all l k h']

/-- The stored frontier is sound for a view when it lies within that view's
members and every member before it passed the check. -/
abbrev Sound (transition : Nat) (marks : Source → Option Nat) (members : List Source) (view : Nat)
    (check : Option (Nat × Nat)) : Prop :=
  startAt check view ≤ members.length ∧
    ∀ x ∈ members.take (startAt check view), verified transition marks x = true

/-- Durable markers are monotone: a recorded marker is never replaced. -/
abbrev Grows (marks marks' : Source → Option Nat) : Prop :=
  ∀ s v, marks s = some v → marks' s = some v

theorem verified_grows {transition : Nat} {marks marks' : Source → Option Nat} (grows : Grows marks marks')
    {x : Source} (ok : verified transition marks x = true) : verified transition marks' x = true := by
  simp only [verified, Bool.or_eq_true, decide_eq_true_eq] at ok ⊢
  rcases ok with newer | marked
  · exact Or.inl newer
  · exact Or.inr (grows x transition marked)

theorem startAt_fresh (transition : Nat) (marks : Source → Option Nat) (members : List Source)
    (view : Nat) : Sound transition marks members view none := by
  refine ⟨Nat.zero_le _, fun x mem => ?_⟩
  simp [startAt] at mem

/-- Another view restarts the check at its first member. -/
theorem startAt_other_view {v n view : Nat} (other : v ≠ view) : startAt (some (v, n)) view = 0 := by
  simp [startAt, other]

theorem startAt_same_view (n view : Nat) : startAt (some (view, n)) view = n := by
  simp [startAt]

/-- One closure turn checks at most `limit` members and stores a frontier at
most `limit` past where it resumed. -/
theorem closure_turn_is_bounded (check : Option (Nat × Nat)) (view transition : Nat)
    (marks : Source → Option Nat) (members : List Source) (limit : Nat) :
    startAt check view ≤ (hasPredecessorMarks check view transition marks members limit).2.2 ∧
      (hasPredecessorMarks check view transition marks members limit).2.2 ≤ startAt check view + limit := by
  have := (scan_spec (transition := transition) (marks := marks) (members.drop (startAt check view)) limit).1
  constructor
  · show startAt check view ≤
      startAt check view + (scan transition marks (members.drop (startAt check view)) limit).2
    exact Nat.le_add_right _ _
  · show startAt check view + (scan transition marks (members.drop (startAt check view)) limit).2 ≤
      startAt check view + limit
    omega

/-- The stored frontier stays sound for the same immutable view as markers
accumulate, so the next turn resumes after the verified prefix. -/
theorem closure_turn_keeps_frontier_sound {check : Option (Nat × Nat)} {view transition : Nat}
    {marks marks' : Source → Option Nat} {members : List Source} {limit : Nat}
    (sound : Sound transition marks members view check) (grows : Grows marks marks') :
    Sound transition marks' members view
      (some (hasPredecessorMarks check view transition marks' members limit).2) := by
  obtain ⟨within, before⟩ := sound
  obtain ⟨_, scanned, passed⟩ :=
    scan_spec (transition := transition) (marks := marks') (members.drop (startAt check view)) limit
  rewrite [List.length_drop] at scanned
  show startAt (some (view, _)) view ≤ _ ∧ ∀ x ∈ members.take (startAt (some (view, _)) view), _
  rewrite [startAt_same_view]
  refine ⟨by omega, fun x mem => ?_⟩
  rewrite [take_split] at mem
  rcases List.mem_append.mp mem with early | late
  · exact verified_grows grows (before x early)
  · exact passed x late

/-- A positive answer covers every member of the view under the current
durable markers. -/
theorem closure_covers_every_member {check : Option (Nat × Nat)} {view transition : Nat}
    {marks marks' : Source → Option Nat} {members : List Source} {limit : Nat}
    (sound : Sound transition marks members view check) (grows : Grows marks marks')
    (closed : (hasPredecessorMarks check view transition marks' members limit).1 = true) :
    ∀ m ∈ members, verified transition marks' m = true := by
  obtain ⟨_, before⟩ := sound
  obtain ⟨_, _, passed⟩ :=
    scan_spec (transition := transition) (marks := marks') (members.drop (startAt check view)) limit
  have answer : (scan transition marks' (members.drop (startAt check view)) limit).1 &&
      decide (startAt check view + (scan transition marks' (members.drop (startAt check view)) limit).2 =
        members.length) = true := closed
  simp only [Bool.and_eq_true, decide_eq_true_eq] at answer
  obtain ⟨_, reached⟩ := answer
  intro m mem
  rewrite [← List.take_append_drop (startAt check view) members] at mem
  rcases List.mem_append.mp mem with early | late
  · exact verified_grows grows (before m early)
  · have whole : (members.drop (startAt check view)).take
        (scan transition marks' (members.drop (startAt check view)) limit).2 =
        members.drop (startAt check view) := by
      apply take_all
      rewrite [List.length_drop]
      omega
    rewrite [← whole] at late
    exact passed m late

/-- LKVIEW-MEMBER-IDENTITY: a predecessor closes only when its durable
boundary holds, for each current incarnation that joined by the transition
epoch, that incarnation's own marker for the transition. -/
theorem closure_requires_exact_markers {check : Option (Nat × Nat)} {view transition : Nat}
    {marks marks' : Source → Option Nat} {members : List Source} {limit : Nat}
    (sound : Sound transition marks members view check) (grows : Grows marks marks')
    (closed : (hasPredecessorMarks check view transition marks' members limit).1 = true) :
    ∀ m ∈ members, m.born ≤ transition → marks' m = some transition := by
  intro m mem early
  have ok := closure_covers_every_member sound grows closed m mem
  simp only [verified, Bool.or_eq_true, decide_eq_true_eq] at ok
  rcases ok with newer | marked
  · exact absurd early (Nat.not_le.mpr newer)
  · exact marked

/-- A marker recorded under another incarnation, such as a departed one of
the same keeper, cannot stand in for a current member's marker. -/
theorem departed_marker_cannot_substitute {check : Option (Nat × Nat)} {view transition : Nat}
    {marks marks' : Source → Option Nat} {members : List Source} {limit : Nat}
    (sound : Sound transition marks members view check) (grows : Grows marks marks')
    {m : Source} (mem : m ∈ members) (early : m.born ≤ transition)
    (unmarked : marks' m ≠ some transition) :
    (hasPredecessorMarks check view transition marks' members limit).1 = false := by
  cases closed : (hasPredecessorMarks check view transition marks' members limit).1 with
  | false => rfl
  | true => exact absurd (closure_requires_exact_markers sound grows closed m mem early) unmarked

/-- Incarnations that joined after the transition do not take part in it. -/
theorem later_incarnation_does_not_participate (transition : Nat) (marks : Source → Option Nat)
    {m : Source} (later : transition < m.born) : verified transition marks m = true := by
  simp [verified, later]

/-! ## View watermarks: classified once, certified by identity -/

abbrev Mark := Int × Source

/-- The `Arc` of one signed view's member list: `identity` stands for the
pointer that `Arc::ptr_eq` compares. -/
structure Bound where
  identity : Nat
  members : List Source

/-- `ViewWatermarks`: each set as a list. -/
structure Watermarks where
  members : Option Bound
  matched : List Mark
  other : List Mark
  pending : List Mark

/-- The bound arm of `ViewWatermarks::insert`: an exact member identity joins
the ranked set, anything else is kept apart. -/
def classify (b : Bound) (w : Watermarks) (mark : Mark) : Watermarks :=
  if mark.2 ∈ b.members then { w with matched := mark :: w.matched }
  else { w with other := mark :: w.other }

def insert (w : Watermarks) (mark : Mark) : Watermarks :=
  match w.members with
  | none => { w with pending := mark :: w.pending }
  | some b => classify b w mark

/-- At most `batch` pending marks are classified. -/
def drain (b : Bound) : Nat → Watermarks → Watermarks
  | 0, w => w
  | n + 1, w =>
    match w.pending with
    | [] => w
    | mark :: rest => drain b n (classify b { w with pending := rest } mark)

/-- `ViewWatermarks::bind` with batch `MAX_ADVANCES`. -/
def bind (w : Watermarks) (b : Bound) (batch : Nat) : Bool × Watermarks :=
  match w.members with
  | some bound => if bound.identity = b.identity then (true, drain bound batch w) else (false, w)
  | none => (true, drain b batch { w with members := some b })

def lowest (a : Int) : Option Int → Int
  | none => a
  | some t => if a ≤ t then a else t

/-- The time of `matched.first()`. -/
def minTime : List Mark → Option Int
  | [] => none
  | m :: rest => some (lowest m.1 (minTime rest))

/-- `ViewWatermarks::complete`. -/
def complete (w : Watermarks) : Option Int :=
  match w.members with
  | none => none
  | some b => if w.matched.length = b.members.length then minTime w.matched else none

/-- Every ranked mark carries an exact member identity of the bound view. -/
abbrev Classified (w : Watermarks) : Prop :=
  ∀ m ∈ w.matched, ∃ b, w.members = some b ∧ m.2 ∈ b.members

theorem classify_members (b : Bound) (w : Watermarks) (mark : Mark) :
    (classify b w mark).members = w.members := by
  unfold classify
  by_cases member : mark.2 ∈ b.members
  · rewrite [if_pos member]; rfl
  · rewrite [if_neg member]; rfl

theorem classify_pending (b : Bound) (w : Watermarks) (mark : Mark) :
    (classify b w mark).pending = w.pending := by
  unfold classify
  by_cases member : mark.2 ∈ b.members
  · rewrite [if_pos member]; rfl
  · rewrite [if_neg member]; rfl

theorem classify_keeps_classified {b : Bound} {w : Watermarks} {mark : Mark}
    (bound : w.members = some b) (cls : Classified w) : Classified (classify b w mark) := by
  intro m mem
  rewrite [classify_members, bound]
  unfold classify at mem
  by_cases member : mark.2 ∈ b.members
  · rewrite [if_pos member] at mem
    rcases List.mem_cons.mp mem with same | inner
    · rewrite [same]; exact ⟨b, rfl, member⟩
    · obtain ⟨b', hb, inside⟩ := cls m inner
      rewrite [bound] at hb
      cases hb
      exact ⟨_, rfl, inside⟩
  · rewrite [if_neg member] at mem
    obtain ⟨b', hb, inside⟩ := cls m mem
    rewrite [bound] at hb
    cases hb
    exact ⟨_, rfl, inside⟩

theorem drain_keeps_classified {b : Bound} : ∀ (n : Nat) {w : Watermarks},
    w.members = some b → Classified w → Classified (drain b n w) ∧ (drain b n w).members = some b := by
  intro n
  induction n with
  | zero => intro w bound cls; exact ⟨cls, bound⟩
  | succ n ih =>
    intro w bound cls
    cases hp : w.pending with
    | nil =>
      have e : drain b (n + 1) w = w := by simp [drain, hp]
      rewrite [e]; exact ⟨cls, bound⟩
    | cons mark rest =>
      have e : drain b (n + 1) w = drain b n (classify b { w with pending := rest } mark) := by
        simp [drain, hp]
      rewrite [e]
      apply ih
      · rewrite [classify_members]; exact bound
      · exact classify_keeps_classified bound cls

/-- `drain` classifies exactly the first `n` pending marks. -/
theorem drain_pending {b : Bound} : ∀ (n : Nat) (w : Watermarks), (drain b n w).pending = w.pending.drop n := by
  intro n
  induction n with
  | zero => intro w; rfl
  | succ n ih =>
    intro w
    cases hp : w.pending with
    | nil =>
      have e : drain b (n + 1) w = w := by simp [drain, hp]
      rewrite [e, hp]; rfl
    | cons mark rest =>
      have e : drain b (n + 1) w = drain b n (classify b { w with pending := rest } mark) := by
        simp [drain, hp]
      rewrite [e, ih, classify_pending]
      rfl

theorem bind_of_none {w : Watermarks} (hm : w.members = none) (b : Bound) (batch : Nat) :
    bind w b batch = (true, drain b batch { w with members := some b }) := by
  simp only [bind, hm]

theorem bind_of_some {w : Watermarks} {bound : Bound} (hm : w.members = some bound) (b : Bound) (batch : Nat) :
    bind w b batch = if bound.identity = b.identity then (true, drain bound batch w) else (false, w) := by
  simp only [bind, hm]

/-- A request classifies at most `batch` replayed watermarks. -/
theorem bind_classifies_a_bounded_batch (w : Watermarks) (b : Bound) (batch : Nat) :
    ∃ k ≤ batch, (bind w b batch).2.pending = w.pending.drop k := by
  cases hm : w.members with
  | none => rewrite [bind_of_none hm]; exact ⟨batch, Nat.le_refl _, drain_pending batch _⟩
  | some bound =>
    rewrite [bind_of_some hm]
    by_cases same : bound.identity = b.identity
    · rewrite [if_pos same]; exact ⟨batch, Nat.le_refl _, drain_pending batch w⟩
    · rewrite [if_neg same]; exact ⟨0, Nat.zero_le _, rfl⟩

/-- Another view's member list cannot rebind a replayed index. -/
theorem bind_refuses_another_view {w : Watermarks} {bound b : Bound} (hm : w.members = some bound)
    (other : bound.identity ≠ b.identity) (batch : Nat) : bind w b batch = (false, w) := by
  rewrite [bind_of_some hm]
  exact if_neg other

theorem bind_keeps_classified {w : Watermarks} (cls : Classified w) (b : Bound) (batch : Nat) :
    Classified (bind w b batch).2 := by
  cases hm : w.members with
  | none =>
    rewrite [bind_of_none hm]
    have cls' : Classified { w with members := some b } := by
      intro m mem
      obtain ⟨b', hb, _⟩ := cls m mem
      rewrite [hm] at hb
      cases hb
    exact (drain_keeps_classified batch (w := { w with members := some b }) rfl cls').1
  | some bound =>
    rewrite [bind_of_some hm]
    by_cases same : bound.identity = b.identity
    · rewrite [if_pos same]; exact (drain_keeps_classified batch hm cls).1
    · rewrite [if_neg same]; exact cls

/-- After binding, a new watermark joins the ranked set exactly when it is an
exact member identity. -/
theorem insert_checks_identity {w : Watermarks} {b : Bound} (bound : w.members = some b) (mark : Mark) :
    ((insert w mark).matched = mark :: w.matched ∧ mark.2 ∈ b.members) ∨
      ((insert w mark).matched = w.matched ∧ mark.2 ∉ b.members) := by
  have e : insert w mark = classify b w mark := by simp only [insert, bound]
  rewrite [e]
  unfold classify
  by_cases member : mark.2 ∈ b.members
  · rewrite [if_pos member]; exact Or.inl ⟨rfl, member⟩
  · rewrite [if_neg member]; exact Or.inr ⟨rfl, member⟩

theorem insert_keeps_classified {w : Watermarks} (cls : Classified w) (mark : Mark) :
    Classified (insert w mark) := by
  cases hm : w.members with
  | none =>
    have e : insert w mark = { w with pending := mark :: w.pending } := by simp only [insert, hm]
    rewrite [e]
    exact cls
  | some b =>
    have e : insert w mark = classify b w mark := by simp only [insert, hm]
    rewrite [e]
    exact classify_keeps_classified hm cls

/-! ### Counting identities -/

def removeOne (a : Source) : List Source → List Source
  | [] => []
  | b :: l => if b = a then l else b :: removeOne a l

theorem removeOne_length {a : Source} : ∀ {l : List Source}, a ∈ l → (removeOne a l).length + 1 = l.length := by
  intro l
  induction l with
  | nil => intro mem; simp at mem
  | cons b l ih =>
    intro mem
    by_cases same : b = a
    · simp [removeOne, same]
    · have inner : a ∈ l := by
        rcases List.mem_cons.mp mem with h | h
        · exact absurd h.symm same
        · exact h
      have := ih inner
      simp [removeOne, same]
      omega

theorem mem_removeOne {a x : Source} : ∀ {l : List Source}, x ≠ a → x ∈ l → x ∈ removeOne a l := by
  intro l
  induction l with
  | nil => intro _ mem; simp at mem
  | cons b l ih =>
    intro ne mem
    by_cases same : b = a
    · have e : removeOne a (b :: l) = l := by simp [removeOne, same]
      rewrite [e]
      rcases List.mem_cons.mp mem with h | h
      · rewrite [h, same] at ne; exact absurd rfl ne
      · exact h
    · have e : removeOne a (b :: l) = b :: removeOne a l := by simp [removeOne, same]
      rewrite [e]
      rcases List.mem_cons.mp mem with h | h
      · exact List.mem_cons.mpr (Or.inl h)
      · exact List.mem_cons.mpr (Or.inr (ih ne h))

/-- Distinct identities inside a list at least as long as it cover the list. -/
theorem covers : ∀ (xs ys : List Source), xs.Nodup → (∀ x ∈ xs, x ∈ ys) → ys.length ≤ xs.length →
    ∀ y ∈ ys, y ∈ xs := by
  intro xs
  induction xs with
  | nil =>
    intro ys _ _ len y mem
    cases ys with
    | nil => simp at mem
    | cons c l => simp at len
  | cons a t ih =>
    intro ys nodup sub len y mem
    obtain ⟨fresh, tailNodup⟩ := List.nodup_cons.mp nodup
    have aIn : a ∈ ys := sub a (List.mem_cons.mpr (Or.inl rfl))
    have shrink := removeOne_length aIn
    have sub' : ∀ x ∈ t, x ∈ removeOne a ys := fun x hx =>
      mem_removeOne (fun h => fresh (h ▸ hx)) (sub x (List.mem_cons.mpr (Or.inr hx)))
    have len' : (removeOne a ys).length ≤ t.length := by
      rewrite [List.length_cons] at len
      omega
    by_cases same : y = a
    · rewrite [same]; exact List.mem_cons.mpr (Or.inl rfl)
    · exact List.mem_cons.mpr (Or.inr (ih (removeOne a ys) tailNodup sub' len' y (mem_removeOne same mem)))

theorem minTime_spec {t : Int} : ∀ {l : List Mark}, minTime l = some t →
    (∀ m ∈ l, t ≤ m.1) ∧ ∃ m ∈ l, m.1 = t := by
  intro l
  induction l generalizing t with
  | nil => intro h; simp [minTime] at h
  | cons m rest ih =>
    intro h
    have value : lowest m.1 (minTime rest) = t := Option.some.inj h
    cases hr : minTime rest with
    | none =>
      rewrite [hr] at value
      have empty : rest = [] := by
        cases rest with
        | nil => rfl
        | cons _ _ => simp [minTime] at hr
      have mt : m.1 = t := value
      refine ⟨fun m' mem => ?_, ⟨m, List.mem_cons.mpr (Or.inl rfl), mt⟩⟩
      rcases List.mem_cons.mp mem with same | inner
      · rewrite [same]; omega
      · rewrite [empty] at inner; simp at inner
    | some t' =>
      rewrite [hr] at value
      obtain ⟨below, reached⟩ := ih hr
      have pick : (if m.1 ≤ t' then m.1 else t') = t := value
      by_cases le : m.1 ≤ t'
      · rewrite [if_pos le] at pick
        refine ⟨fun m' mem => ?_, ⟨m, List.mem_cons.mpr (Or.inl rfl), pick⟩⟩
        rcases List.mem_cons.mp mem with same | inner
        · rewrite [same]; omega
        · have := below m' inner; omega
      · rewrite [if_neg le] at pick
        obtain ⟨r, rMem, rt⟩ := reached
        refine ⟨fun m' mem => ?_, ⟨r, List.mem_cons.mpr (Or.inr rMem), by omega⟩⟩
        rcases List.mem_cons.mp mem with same | inner
        · rewrite [same]; omega
        · have := below m' inner; omega

/-- A certified view time is the minimum over exactly the signed member
identities: each member has a ranked watermark at or after it, and it is one
member's watermark. Marks of one source are unique within a view
(`OwnerStream::watermark` replaces a source's mark in its view). -/
theorem complete_is_min_over_members {w : Watermarks} {t : Int} (cls : Classified w)
    (unique : (w.matched.map Prod.snd).Nodup) (done : complete w = some t) :
    ∃ b, w.members = some b ∧ (∀ s ∈ b.members, ∃ mark ∈ w.matched, mark.2 = s ∧ t ≤ mark.1) ∧
      ∃ mark ∈ w.matched, mark.1 = t ∧ mark.2 ∈ b.members := by
  cases hm : w.members with
  | none => simp [complete, hm] at done
  | some b =>
    simp only [complete, hm] at done
    by_cases len : w.matched.length = b.members.length
    · rewrite [if_pos len] at done
      obtain ⟨below, ⟨r, rMem, rt⟩⟩ := minTime_spec done
      have inside : ∀ m ∈ w.matched, m.2 ∈ b.members := fun m mem => by
        obtain ⟨b', hb, inb⟩ := cls m mem
        rewrite [hm] at hb
        cases hb
        exact inb
      have sub : ∀ x ∈ w.matched.map Prod.snd, x ∈ b.members := fun x hx => by
        obtain ⟨m, mem, hx'⟩ := List.mem_map.mp hx
        rewrite [← hx']; exact inside m mem
      have long : b.members.length ≤ (w.matched.map Prod.snd).length := by
        rewrite [List.length_map]; omega
      refine ⟨b, rfl, fun s member => ?_, ⟨r, rMem, rt, inside r rMem⟩⟩
      obtain ⟨m, mem, ms⟩ := List.mem_map.mp (covers _ _ unique sub long s member)
      exact ⟨m, mem, ms, below m mem⟩
    · rewrite [if_neg len] at done; cases done

/-- A view with a member whose watermark is missing stays Busy. -/
theorem missing_member_is_busy {w : Watermarks} {b : Bound} (cls : Classified w)
    (unique : (w.matched.map Prod.snd).Nodup) (bound : w.members = some b) {s : Source}
    (member : s ∈ b.members) (missing : ∀ mark ∈ w.matched, mark.2 ≠ s) : complete w = none := by
  cases done : complete w with
  | none => rfl
  | some t =>
    obtain ⟨b', hb, every, _⟩ := complete_is_min_over_members cls unique done
    rewrite [bound] at hb
    cases hb
    obtain ⟨mark, mem, same, _⟩ := every s member
    exact absurd same (missing mark mem)

/-- Pending replayed marks never certify: an index whose members are not yet
bound, or whose ranked set lacks a member, answers Busy. -/
theorem unbound_index_is_busy {w : Watermarks} (unbound : w.members = none) : complete w = none := by
  simp [complete, unbound]

/-! ## Mutation controls -/

section Controls

def a1 : Source := ⟨1, 1, 7⟩
def b1 : Source := ⟨2, 1, 8⟩
def a0 : Source := ⟨1, 0, 3⟩

def marksOf (transition : Nat) (boundary : List Source) (s : Source) : Option Nat :=
  if s ∈ boundary then some transition else none

/-- Rescan the checked frontier on every request: two members, one checked
per turn. The shipped frontier closes on the second turn; a rescan never does. -/
def rescanEveryTurn (view transition : Nat) (marks : Source → Option Nat) (members : List Source)
    (limit : Nat) : Bool :=
  (hasPredecessorMarks none view transition marks members limit).1

theorem control_rescan_frontier :
    let marks := marksOf 2 [a1, b1]
    let first := hasPredecessorMarks none 3 2 marks [a1, b1] 1
    first.1 = false ∧ (hasPredecessorMarks (some first.2) 3 2 marks [a1, b1] 1).1 = true ∧
      rescanEveryTurn 3 2 marks [a1, b1] 1 = false := by
  decide

/-- Reuse the frontier for another view: a frontier stored for view 3 skips
the first member of view 4, whose marker is missing. -/
def startAtAnyView (check : Option (Nat × Nat)) : Nat :=
  match check with
  | some (_, n) => n
  | none => 0

def hasMarksReusingFrontier (check : Option (Nat × Nat)) (transition : Nat)
    (marks : Source → Option Nat) (members : List Source) (limit : Nat) : Bool :=
  (scan transition marks (members.drop (startAtAnyView check)) limit).1 &&
    decide (startAtAnyView check + (scan transition marks (members.drop (startAtAnyView check)) limit).2 =
      members.length)

theorem control_reused_frontier :
    let marks := marksOf 2 [b1]
    (hasPredecessorMarks (some (3, 1)) 4 2 marks [a1, b1] 2).1 = false ∧
      hasMarksReusingFrontier (some (3, 1)) 2 marks [a1, b1] 2 = true := by
  decide

/-- Bind every replayed watermark in one request. -/
def drainAll (b : Bound) (w : Watermarks) : Watermarks := drain b w.pending.length w

theorem control_unbounded_bind :
    let b : Bound := ⟨5, [a1, b1]⟩
    let w : Watermarks := ⟨none, [], [], [(4, a1), (6, b1), (9, a0)]⟩
    ((bind w b 1).2.pending.length = 2) ∧ (drainAll b { w with members := some b }).pending.length = 0 := by
  decide

/-- Return a page before every expected watermark is certified. -/
def completeAnyRanked (w : Watermarks) : Option Int :=
  match w.members with
  | none => none
  | some _ => minTime w.matched

theorem control_uncertified_page :
    let w : Watermarks := ⟨some ⟨5, [a1, b1]⟩, [(4, a1)], [], [(6, b1)]⟩
    complete w = none ∧ completeAnyRanked w = some 4 := by
  decide

def c1 : Source := ⟨3, 1, 9⟩

/-- Count markers instead of checking identities. -/
def closesByCount (transition : Nat) (boundary members : List Source) : Bool :=
  decide ((members.filter (fun m => decide (m.born ≤ transition))).length ≤ boundary.length)

/-- Compare only keeper ids. -/
def marksByKeeper (transition : Nat) (boundary : List Source) (s : Source) : Option Nat :=
  if boundary.any (fun d => decide (d.keeper = s.keeper)) then some transition else none

theorem control_closure_identities :
    (hasPredecessorMarks none 3 2 (marksOf 2 [a0, a1]) [a1, b1] 2).1 = false ∧
      closesByCount 2 [a0, a1] [a1, b1] = true ∧
      (hasPredecessorMarks none 3 2 (marksOf 2 [a0]) [a1] 2).1 = false ∧
      (hasPredecessorMarks none 3 2 (marksByKeeper 2 [a0]) [a1] 2).1 = true := by
  decide

/-- Count a non-member watermark. -/
def insertAny (w : Watermarks) (mark : Mark) : Watermarks :=
  match w.members with
  | none => { w with pending := mark :: w.pending }
  | some _ => { w with matched := mark :: w.matched }

/-- Compare only keeper ids when classifying a watermark. -/
def insertByKeeper (w : Watermarks) (mark : Mark) : Watermarks :=
  match w.members with
  | none => { w with pending := mark :: w.pending }
  | some b =>
    if b.members.any (fun m => decide (m.keeper = mark.2.keeper)) then { w with matched := mark :: w.matched }
    else { w with other := mark :: w.other }

def maxTime : List Mark → Option Int
  | [] => none
  | m :: rest =>
    some (match maxTime rest with
      | none => m.1
      | some t => if t ≤ m.1 then m.1 else t)

/-- Return the maximum certified watermark. -/
def completeMax (w : Watermarks) : Option Int :=
  match w.members with
  | none => none
  | some b => if w.matched.length = b.members.length then maxTime w.matched else none

theorem control_watermark_identities :
    let w0 : Watermarks := ⟨some ⟨5, [a1, b1]⟩, [], [], []⟩
    complete (insert (insert w0 (5, a1)) (3, c1)) = none ∧
      complete (insertAny (insertAny w0 (5, a1)) (3, c1)) = some 3 ∧
      complete (insert (insert w0 (4, a0)) (6, b1)) = none ∧
      complete (insertByKeeper (insertByKeeper w0 (4, a0)) (6, b1)) = some 4 ∧
      complete (insert (insert w0 (5, a1)) (3, b1)) = some 3 ∧
      completeMax (insert (insert w0 (5, a1)) (3, b1)) = some 5 := by
  decide

end Controls

end Logkeeper.Feed.OwnerCertification
