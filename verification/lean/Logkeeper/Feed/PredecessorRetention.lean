namespace Logkeeper.Feed.PredecessorRetention

/-! LKVIEW-PREDECESSOR-RETENTION: route grace cannot expire a retained cursor.

A projection of `OwnerJournals::page` (`keeper/src/store/owner/incoming.rs`),
the local-cursor path of `OwnerStream::read_page`
(`keeper/src/advances/owner.rs`) and `Views::get`
(`keeper/src/store/owner/views.rs`).

The journal's retained entries are their owner positions, `floor` is the
indexed retention floor of the requested interval (`OwnerStream::floor`) and
`high` the journal's last position. A closed predecessor records its closure
time and its terminal successor starts. Times are `Int` (`i64`). -/

/-- `Views::get(stream, epoch, now_us, old = true)` for a stream this keeper
owns: the current epoch, or a recent epoch still inside its grace. -/
def routeAvailable (current : Nat) (recent : Nat → Option Int) (epoch : Nat) (now : Int) : Bool :=
  if epoch = current then true
  else
    match recent epoch with
    | some «until» => decide (now < «until»)
    | none => false

inductive Reply where
  | unavailable
  | busy
  | expired (floor : Nat)
  | page (entries : List Nat) (next : Nat) (successors : List Nat)
  deriving DecidableEq

/-- The local-cursor path of `read_page`: entries after the cursor in the
interval, at most `limit`; the next cursor is the last entry returned, the
cursor itself for a zero-limit probe, and `high` otherwise. -/
def readLocal (floor high : Nat) (retained : List Nat) (cursor limit : Nat) : Except Nat (List Nat × Nat) :=
  if cursor < floor then .error floor
  else
    let entries := (retained.filter (fun e => decide (cursor < e))).take limit
    .ok (entries, entries.getLast?.getD (if limit = 0 then cursor else high))

/-- The closing branch of `OwnerJournals::page`. `closed` is
`OwnerStream::closed()`: the closure time and the successor starts. -/
def closingPage (closed : Option (Int × List Nat)) (floor high : Nat) (retained : List Nat)
    (cursor limit : Nat) : Reply :=
  match closed with
  | none => .busy
  | some (_, starts) =>
    match readLocal floor high retained cursor limit with
    | .error f => .expired f
    | .ok (entries, next) =>
      .page entries next (if limit ≠ 0 ∧ next = high then starts else [])

def serve (available : Bool) (closed : Option (Int × List Nat)) (floor high : Nat) (retained : List Nat)
    (cursor limit : Nat) : Reply :=
  if available = true then closingPage closed floor high retained cursor limit else .unavailable

theorem readLocal_ok {floor high : Nat} {retained : List Nat} {cursor limit : Nat} (kept : ¬ cursor < floor) :
    readLocal floor high retained cursor limit =
      .ok ((retained.filter (fun e => decide (cursor < e))).take limit,
        ((retained.filter (fun e => decide (cursor < e))).take limit).getLast?.getD
          (if limit = 0 then cursor else high)) := by
  unfold readLocal
  rewrite [if_neg kept]
  rfl

/-- A closed predecessor serves its retained entries; a cursor expires only
below the indexed retention floor and names that floor. -/
theorem closed_predecessor_expiry_is_retention {closed : Option (Int × List Nat)} {floor high : Nat}
    {retained : List Nat} {cursor limit f : Nat}
    (expired : closingPage closed floor high retained cursor limit = .expired f) :
    f = floor ∧ cursor < floor := by
  unfold closingPage at expired
  cases closed with
  | none => simp at expired
  | some c =>
    obtain ⟨at_us, starts⟩ := c
    by_cases below : cursor < floor
    · have e : readLocal floor high retained cursor limit = .error floor := by
        unfold readLocal; rewrite [if_pos below]; rfl
      simp only [e] at expired
      cases expired
      exact ⟨rfl, below⟩
    · simp only [readLocal_ok below] at expired <;> cases expired

/-- The closure time plays no part in a closed predecessor's answer: no cursor
floor is synthesized from closure age. -/
theorem closure_age_is_irrelevant (at₁ at₂ : Int) (starts : List Nat) (floor high : Nat)
    (retained : List Nat) (cursor limit : Nat) :
    closingPage (some (at₁, starts)) floor high retained cursor limit =
      closingPage (some (at₂, starts)) floor high retained cursor limit := rfl

/-- At or above the floor, a closed predecessor answers a page. -/
theorem retained_cursor_is_served {at_us : Int} {starts : List Nat} {floor high : Nat}
    {retained : List Nat} {cursor limit : Nat} (kept : floor ≤ cursor) :
    ∃ entries next successors,
      closingPage (some (at_us, starts)) floor high retained cursor limit = .page entries next successors := by
  have notBelow : ¬ cursor < floor := Nat.not_lt.mpr kept
  unfold closingPage
  rewrite [readLocal_ok notBelow]
  exact ⟨_, _, _, rfl⟩

theorem filter_above_high {high : Nat} : ∀ {l : List Nat}, (∀ e ∈ l, e ≤ high) →
    l.filter (fun e => decide (high < e)) = []
  | [], _ => rfl
  | e :: l, bounded => by
    have le := bounded e (List.mem_cons.mpr (Or.inl rfl))
    have rest := filter_above_high (l := l) (fun x hx => bounded x (List.mem_cons.mpr (Or.inr hx)))
    simp [List.filter, Nat.not_lt.mpr le, rest]

/-- Terminal successor starts are returned only on a page that reaches the
predecessor's last position, after which no retained entry remains. -/
theorem successors_only_after_drain {at_us : Int} {starts : List Nat} {floor high : Nat}
    {retained : List Nat} {cursor limit : Nat} {entries : List Nat} {next : Nat} {successors : List Nat}
    (bounded : ∀ e ∈ retained, e ≤ high) (floorBelow : floor ≤ high)
    (served : closingPage (some (at_us, starts)) floor high retained cursor limit = .page entries next successors)
    (announced : successors ≠ []) :
    next = high ∧ closingPage (some (at_us, starts)) floor high retained next 1 = .page [] high starts := by
  have notBelow : ¬ cursor < floor := by
    intro below
    have e : readLocal floor high retained cursor limit = .error floor := by
      unfold readLocal; rewrite [if_pos below]; rfl
    simp [closingPage, e] at served
  simp only [closingPage, readLocal_ok notBelow] at served
  let pageEntries := (retained.filter (fun e => decide (cursor < e))).take limit
  let last := pageEntries.getLast?.getD (if limit = 0 then cursor else high)
  change Reply.page pageEntries last (if limit ≠ 0 ∧ last = high then starts else []) =
    Reply.page entries next successors at served
  have reached : limit ≠ 0 ∧ last = high := by
    by_cases h : limit ≠ 0 ∧ last = high
    · exact h
    · rw [ite_eq_right h] at served
      exact False.elim (announced (Reply.page.inj served).2.2.symm)
  have nextAtHigh : next = high := (Reply.page.inj served).2.1.symm.trans reached.2
  refine ⟨nextAtHigh, ?_⟩
  rw [nextAtHigh]
  have nb : ¬ high < floor := Nat.not_lt.mpr floorBelow
  simp [closingPage, readLocal_ok nb, filter_above_high bounded]

/-- An expired grace route is unavailable: the read is retried after a fresh
route lookup, and the journal's retention decides nothing about it. -/
theorem expired_route_is_unavailable {current epoch : Nat} {recent : Nat → Option Int} {now «until» : Int}
    (old : epoch ≠ current) (grace : recent epoch = some «until») (late : «until» ≤ now)
    (closed : Option (Int × List Nat)) (floor high : Nat) (retained : List Nat) (cursor limit : Nat) :
    serve (routeAvailable current recent epoch now) closed floor high retained cursor limit = .unavailable := by
  have gone : routeAvailable current recent epoch now = false := by
    unfold routeAvailable
    rewrite [if_neg old, grace]
    simp only [decide_eq_false_iff_not]
    omega
  unfold serve
  rewrite [gone]
  rfl

/-- Route availability never produces a cursor expiry. -/
theorem route_expiry_never_expires_a_cursor (closed : Option (Int × List Nat)) (floor high : Nat)
    (retained : List Nat) (cursor limit f : Nat) :
    serve false closed floor high retained cursor limit ≠ .expired f := by
  unfold serve
  simp

/-! ## Mutation controls -/

section Controls

/-- Synthesize a cursor floor from closure age. -/
def agedClosingPage (now retention : Int) (closed : Option (Int × List Nat)) (floor high : Nat)
    (retained : List Nat) (cursor limit : Nat) : Reply :=
  match closed with
  | some (at_us, _) =>
    if retention < now - at_us then .expired high else closingPage closed floor high retained cursor limit
  | none => .busy

/-- Return successor starts before the prefix is drained. -/
def earlyClosingPage (closed : Option (Int × List Nat)) (floor high : Nat) (retained : List Nat)
    (cursor limit : Nat) : Reply :=
  match closed with
  | none => .busy
  | some (_, starts) =>
    match readLocal floor high retained cursor limit with
    | .error f => .expired f
    | .ok (entries, next) => .page entries next starts

/-- Keep serving on an expired view route. -/
def routeAvailableForever (current : Nat) (recent : Nat → Option Int) (epoch : Nat) : Bool :=
  if epoch = current then true
  else
    match recent epoch with
    | some _ => true
    | none => false

theorem control_closure_age :
    closingPage (some (0, [9])) 2 5 [3, 4, 5] 2 10 = .page [3, 4, 5] 5 [9] ∧
      agedClosingPage 100 10 (some (0, [9])) 2 5 [3, 4, 5] 2 10 = .expired 5 := by
  decide

theorem control_early_successors :
    closingPage (some (0, [9])) 2 5 [3, 4, 5] 2 1 = .page [3] 3 [] ∧
      earlyClosingPage (some (0, [9])) 2 5 [3, 4, 5] 2 1 = .page [3] 3 [9] := by
  decide

theorem control_expired_route :
    let recent : Nat → Option Int := fun e => if e = 1 then some 50 else none
    routeAvailable 2 recent 1 60 = false ∧ routeAvailableForever 2 recent 1 = true := by
  decide

end Controls

end Logkeeper.Feed.PredecessorRetention
