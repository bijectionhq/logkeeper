namespace Logkeeper.Feed.OwnerPoll

/-! POOLFEED-OWNER-POLL: owner preference and expiry agreement.

A projection of `poll_advance_owners` and `page_verifies` in
`src/owner_feed.rs`.

Streams, keepers, generations and feed keys are numbers; the requested
interval is a predicate on keys. An entry keeps its owner position, source
sequence, feed key and whether its writer evidence verifies for its source
keeper in the stream's scope (`SealAdvance::verifies`, POOLFEED-OWNER-SEND).
A successor cursor keeps its position, birth view and whether its scope and
range are valid. Each owner's answer to the read is one `Answer`; `read` is
called once per candidate, in order, and `poll` passes it the caller's
cursor and the clamped limit. The membership snapshot is the ranked owner
list the caller supplies (POOLFEED-OWNER-RENDEZVOUS ranks it); the input
checks other than the owner list (stream, interval and cursor validity) are
one Boolean, `shaped`.

Scope edges. Which owners are live and ranked is LKVIEW-READY and
POOLFEED-OWNER-RENDEZVOUS; what an owner serves is POOLFEED-OWNER-READ; the
successor cursors' meaning is LKVIEW-RANGE. -/

structure Cursor where
  stream : Nat
  owner : Nat
  generation : Nat
  seq : Nat
  deriving DecidableEq, Repr

structure Entry where
  seq : Nat
  srcSeq : Nat
  key : Nat
  signed : Bool
  deriving DecidableEq, Repr

structure Succ where
  seq : Nat
  birth : Nat
  inScope : Bool
  deriving DecidableEq, Repr

structure Page where
  entries : List Entry
  resume : Cursor
  successors : List Succ
  deriving DecidableEq, Repr

inductive Answer where
  | page (p : Page)
  | expired (floor : Cursor)
  | busy
  | unavailable
  | invalid
  deriving DecidableEq, Repr

inductive Outcome where
  | ok (p : Page)
  | expired (floor : Cursor)
  | busy
  | unavailable
  | invalid
  deriving DecidableEq, Repr

/-! ## Page verification -/

def headerOk (p : Page) (o stream limit : Nat) : Bool :=
  decide (p.resume.owner = o) && decide (p.resume.stream = stream) && decide (p.entries.length ≤ limit)

def successorsOk (p : Page) (birth limit : Nat) : Bool :=
  p.successors.isEmpty ||
    (limit != 0 && decide (p.successors.length ≤ 2) &&
      p.successors.all (fun s => s.seq == 0 && decide (birth < s.birth) && s.inScope))

/-- The cursor's position counts only when it was issued by this owner in
this stream and generation. -/
def beforeOf (cursor : Option Cursor) (o stream : Nat) (p : Page) : Option Nat :=
  match cursor with
  | some c => if c.owner = o ∧ c.stream = stream ∧ c.generation = p.resume.generation then some c.seq else none
  | none => none

/-- Entries strictly increase above `last`, each with a nonzero source
sequence, a key in the interval and verified writer evidence. -/
def entriesAbove (interval : Nat → Bool) : Nat → List Entry → Option Nat
  | last, [] => some last
  | last, e :: es =>
    if last < e.seq ∧ e.srcSeq ≠ 0 ∧ interval e.key = true ∧ e.signed = true then entriesAbove interval e.seq es
    else none

def positionOk (p : Page) (interval : Nat → Bool) (before : Option Nat) (limit : Nat) : Bool :=
  !(limit == 0 && (match before with
    | some b => p.resume.seq != b
    | none => false)) &&
  (match entriesAbove interval (before.getD 0) p.entries with
    | some last => decide (last ≤ p.resume.seq) && (p.entries.isEmpty || p.resume.seq == last)
    | none => false)

/-- `page_verifies`. -/
def verifies (p : Page) (o stream birth : Nat) (interval : Nat → Bool) (cursor : Option Cursor) (limit : Nat) : Bool :=
  headerOk p o stream limit && successorsOk p birth limit && positionOk p interval (beforeOf cursor o stream p) limit

theorem entriesAbove_facts (interval : Nat → Bool) : ∀ (es : List Entry) (b last : Nat),
    entriesAbove interval b es = some last →
      b ≤ last ∧ ∀ e ∈ es, b < e.seq ∧ e.seq ≤ last ∧ e.srcSeq ≠ 0 ∧ interval e.key = true ∧ e.signed = true
  | [], b, last, h => by
    simp only [entriesAbove, Option.some.injEq] at h
    exact ⟨Nat.le_of_eq h, fun e he => by simp at he⟩
  | e :: es, b, last, h => by
    simp only [entriesAbove] at h
    by_cases c : b < e.seq ∧ e.srcSeq ≠ 0 ∧ interval e.key = true ∧ e.signed = true
    · rw [if_pos c] at h
      have lt0 : b < e.seq := c.1
      obtain ⟨le, rest⟩ := entriesAbove_facts interval es e.seq last h
      refine ⟨by omega, fun x hx => ?_⟩
      rcases List.mem_cons.mp hx with same | later
      · subst same
        exact ⟨c.1, le, c.2.1, c.2.2.1, c.2.2.2⟩
      · obtain ⟨lt, le', src, key, signed⟩ := rest x later
        exact ⟨by omega, le', src, key, signed⟩
    · rw [if_neg c] at h
      cases h

/-- A verified page comes from the owner that was asked, in the queried
stream, within the limit; every entry is in the interval with verified
writer evidence, strictly increasing above the cursor when that owner issued
the cursor, and at or below the returned position. -/
theorem verified_page {p : Page} {o stream birth limit : Nat} {interval : Nat → Bool} {cursor : Option Cursor}
    (h : verifies p o stream birth interval cursor limit = true) :
    p.resume.owner = o ∧ p.resume.stream = stream ∧ p.entries.length ≤ limit ∧
      ∀ e ∈ p.entries, (beforeOf cursor o stream p).getD 0 < e.seq ∧ e.seq ≤ p.resume.seq ∧ e.srcSeq ≠ 0 ∧
        interval e.key = true ∧ e.signed = true := by
  simp only [verifies, headerOk, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨⟨⟨hown, hstream⟩, hlen⟩, _⟩, hpos⟩ := h
  refine ⟨hown, hstream, hlen, ?_⟩
  simp only [positionOk, Bool.and_eq_true] at hpos
  obtain ⟨_, hent⟩ := hpos
  cases ha : entriesAbove interval ((beforeOf cursor o stream p).getD 0) p.entries with
  | none => simp [ha] at hent
  | some last =>
    simp only [ha, Bool.and_eq_true, decide_eq_true_eq] at hent
    obtain ⟨_, facts⟩ := entriesAbove_facts interval p.entries _ last ha
    intro e he
    obtain ⟨lt, le, src, key, signed⟩ := facts e he
    exact ⟨lt, Nat.le_trans le hent.1, src, key, signed⟩

/-! ## Candidates -/

/-- The issuing owner first when it is ranked, then the other ranked owners. -/
def candidates (owners : List Nat) (cursor : Option Cursor) : List Nat :=
  match cursor with
  | some c => if c.owner ∈ owners then c.owner :: owners.filter (fun o => decide (o ≠ c.owner)) else owners
  | none => owners

theorem candidates_ranked {owners : List Nat} {cursor : Option Cursor} {o : Nat} (h : o ∈ candidates owners cursor) :
    o ∈ owners := by
  cases cursor with
  | none => exact h
  | some c =>
    simp only [candidates] at h
    by_cases m : c.owner ∈ owners
    · rw [if_pos m] at h
      rcases List.mem_cons.mp h with same | rest
      · rw [same]
        exact m
      · exact (List.mem_filter.mp rest).1
    · rw [if_neg m] at h
      exact h

theorem candidates_cover {owners : List Nat} {cursor : Option Cursor} {o : Nat} (h : o ∈ owners) :
    o ∈ candidates owners cursor := by
  cases cursor with
  | none => exact h
  | some c =>
    simp only [candidates]
    by_cases m : c.owner ∈ owners
    · rw [if_pos m]
      by_cases same : o = c.owner
      · rw [same]
        exact List.mem_cons_self ..
      · exact List.mem_cons_of_mem _ (List.mem_filter.mpr ⟨h, decide_eq_true same⟩)
    · rw [if_neg m]
      exact h

/-- The issuing owner is asked first when it is ranked. -/
theorem issuing_owner_first {owners : List Nat} {c : Cursor} (ranked : c.owner ∈ owners) :
    (candidates owners (some c)).head? = some c.owner := by
  simp [candidates, ranked]

/-! ## The poll -/

/-- An expiry floor must name the answering owner and stream, and must lie
above the cursor when that owner issued the cursor in that generation. -/
def floorOk (stream o : Nat) (cursor : Option Cursor) (f : Cursor) : Bool :=
  decide (f.owner = o) && decide (f.stream = stream) &&
    !(match cursor with
      | some b => decide (b.owner = o) && decide (b.stream = stream) && decide (b.generation = f.generation) &&
          decide (f.seq ≤ b.seq)
      | none => false)

/-- The candidate scan: a verified page returns; an invalid page or answer
fails; an expiry is remembered (the first floor kept); `Busy` replaces and
`Unavailable` fills the incomplete reason. -/
def scan (stream birth : Nat) (interval : Nat → Bool) (cursor : Option Cursor) (limit : Nat) (ans : Nat → Answer) :
    List Nat → Option Cursor → Option Outcome → Outcome
  | [], floor, inc =>
    match inc with
    | some e => e
    | none =>
      match floor with
      | some f => .expired f
      | none => .unavailable
  | o :: rest, floor, inc =>
    match ans o with
    | .page p => if verifies p o stream birth interval cursor limit then .ok p else .invalid
    | .invalid => .invalid
    | .expired f =>
      if floorOk stream o cursor f then scan stream birth interval cursor limit ans rest (some (floor.getD f)) inc
      else .invalid
    | .busy => scan stream birth interval cursor limit ans rest floor (some .busy)
    | .unavailable => scan stream birth interval cursor limit ans rest floor (some (inc.getD .unavailable))

def distinctB : List Nat → Bool
  | [] => true
  | x :: xs => !(xs.contains x) && distinctB xs

/-- `poll_advance_owners`: every candidate is asked with the caller's
cursor and the clamped limit. -/
def poll (stream birth : Nat) (interval : Nat → Bool) (shaped : Bool) (owners : List Nat) (cursor : Option Cursor)
    (limit maxAdvances : Nat) (read : Nat → Option Cursor → Nat → Answer) : Outcome :=
  if decide (owners.length ≤ 3) && distinctB owners && shaped then
    scan stream birth interval cursor (min limit maxAdvances) (fun o => read o cursor (min limit maxAdvances))
      (candidates owners cursor) none none
  else .invalid

def IncOk (inc : Option Outcome) : Prop := inc = none ∨ inc = some .busy ∨ inc = some .unavailable

theorem incOk_fill {inc : Option Outcome} (h : IncOk inc) : IncOk (some (inc.getD .unavailable)) := by
  rcases h with e | e | e <;> subst e
  · exact Or.inr (Or.inr rfl)
  · exact Or.inr (Or.inl rfl)
  · exact Or.inr (Or.inr rfl)

theorem scan_congr (stream birth : Nat) (interval : Nat → Bool) (cursor : Option Cursor) (limit : Nat)
    (ans ans' : Nat → Answer) : ∀ (l : List Nat) (floor : Option Cursor) (inc : Option Outcome),
      (∀ o ∈ l, ans o = ans' o) →
        scan stream birth interval cursor limit ans l floor inc = scan stream birth interval cursor limit ans' l floor inc
  | [], floor, inc, _ => rfl
  | o :: rest, floor, inc, same => by
    have here : ans o = ans' o := same o (List.mem_cons_self ..)
    have later : ∀ x ∈ rest, ans x = ans' x := fun x hx => same x (List.mem_cons_of_mem o hx)
    cases h' : ans' o with
    | page p => simp only [scan, here, h']
    | invalid => simp only [scan, here, h']
    | expired f =>
      simp only [scan, here, h']
      rw [scan_congr stream birth interval cursor limit ans ans' rest _ inc later]
    | busy =>
      simp only [scan, here, h']
      rw [scan_congr stream birth interval cursor limit ans ans' rest floor _ later]
    | unavailable =>
      simp only [scan, here, h']
      rw [scan_congr stream birth interval cursor limit ans ans' rest floor _ later]

/-- Only the ranked owners are asked, each with the original cursor: two
readers that answer the same for every ranked owner on the caller's cursor
give the same outcome, whatever they answer to any other owner or cursor. -/
theorem poll_reads_ranked_owners_at_the_cursor (stream birth : Nat) (interval : Nat → Bool) (shaped : Bool)
    (owners : List Nat) (cursor : Option Cursor) (limit maxAdvances : Nat) (read read' : Nat → Option Cursor → Nat → Answer)
    (same : ∀ o ∈ owners, read o cursor (min limit maxAdvances) = read' o cursor (min limit maxAdvances)) :
    poll stream birth interval shaped owners cursor limit maxAdvances read =
      poll stream birth interval shaped owners cursor limit maxAdvances read' := by
  unfold poll
  rw [scan_congr stream birth interval cursor (min limit maxAdvances) (fun o => read o cursor (min limit maxAdvances))
    (fun o => read' o cursor (min limit maxAdvances)) (candidates owners cursor) none none
    (fun o ho => same o (candidates_ranked ho))]

theorem scan_expired (stream birth : Nat) (interval : Nat → Bool) (cursor : Option Cursor) (limit : Nat)
    (ans : Nat → Answer) : ∀ (l : List Nat) (floor : Option Cursor) (inc : Option Outcome) (f : Cursor),
      IncOk inc → scan stream birth interval cursor limit ans l floor inc = .expired f →
        inc = none ∧ ∀ o ∈ l, ∃ g, ans o = .expired g ∧ floorOk stream o cursor g = true
  | [], floor, inc, f, ok, h => by
    rcases ok with e | e | e <;> subst e
    · exact ⟨rfl, fun _ hx => by simp at hx⟩
    · simp [scan] at h
    · simp [scan] at h
  | o :: rest, floor, inc, f, ok, h => by
    cases ha : ans o with
    | page p =>
      simp only [scan, ha] at h
      by_cases v : verifies p o stream birth interval cursor limit = true
      · rw [if_pos v] at h
        cases h
      · rw [if_neg v] at h
        cases h
    | invalid =>
      simp [scan, ha] at h
    | expired g =>
      simp only [scan, ha] at h
      by_cases v : floorOk stream o cursor g = true
      · rw [if_pos v] at h
        obtain ⟨none_, rest_⟩ := scan_expired stream birth interval cursor limit ans rest _ inc f ok h
        refine ⟨none_, fun x hx => ?_⟩
        rcases List.mem_cons.mp hx with e | later
        · rw [e]
          exact ⟨g, ha, v⟩
        · exact rest_ x later
      · rw [if_neg v] at h
        cases h
    | busy =>
      simp only [scan, ha] at h
      have := (scan_expired stream birth interval cursor limit ans rest floor _ f (Or.inr (Or.inl rfl)) h).1
      cases this
    | unavailable =>
      simp only [scan, ha] at h
      have := (scan_expired stream birth interval cursor limit ans rest floor _ f (incOk_fill ok) h).1
      cases this

/-- An expiry is returned only when every ranked owner confirmed an expiry
of the queried stream (with a floor naming that owner, above the cursor
when it issued the cursor): `Busy`, `Unavailable`, a page or an invalid
answer from any owner prevents it. -/
theorem expiry_needs_every_owner {stream birth : Nat} {interval : Nat → Bool} {shaped : Bool} {owners : List Nat}
    {cursor : Option Cursor} {limit maxAdvances : Nat} {read : Nat → Option Cursor → Nat → Answer} {f : Cursor}
    (h : poll stream birth interval shaped owners cursor limit maxAdvances read = .expired f) :
    ∀ o ∈ owners, ∃ g, read o cursor (min limit maxAdvances) = .expired g ∧ g.owner = o ∧ g.stream = stream := by
  unfold poll at h
  by_cases c : (decide (owners.length ≤ 3) && distinctB owners && shaped) = true
  · rw [if_pos c] at h
    have everyone := (scan_expired stream birth interval cursor (min limit maxAdvances) _ _ none none f (Or.inl rfl) h).2
    intro o ho
    obtain ⟨g, hg, v⟩ := everyone o (candidates_cover ho)
    simp only [floorOk, Bool.and_eq_true, decide_eq_true_eq] at v
    exact ⟨g, hg, v.1.1, v.1.2⟩
  · rw [if_neg c] at h
    cases h

theorem scan_ok (stream birth : Nat) (interval : Nat → Bool) (cursor : Option Cursor) (limit : Nat)
    (ans : Nat → Answer) : ∀ (l : List Nat) (floor : Option Cursor) (inc : Option Outcome) (p : Page),
      IncOk inc → scan stream birth interval cursor limit ans l floor inc = .ok p →
        ∃ o ∈ l, ans o = .page p ∧ verifies p o stream birth interval cursor limit = true
  | [], floor, inc, p, ok, h => by
    rcases ok with e | e | e <;> subst e
    · cases floor <;> simp [scan] at h
    · simp [scan] at h
    · simp [scan] at h
  | o :: rest, floor, inc, p, ok, h => by
    cases ha : ans o with
    | page q =>
      simp only [scan, ha] at h
      by_cases v : verifies q o stream birth interval cursor limit = true
      · rw [if_pos v] at h
        have e : q = p := Outcome.ok.inj h
        subst e
        exact ⟨o, List.mem_cons_self .., ha, v⟩
      · rw [if_neg v] at h
        cases h
    | invalid =>
      simp [scan, ha] at h
    | expired g =>
      simp only [scan, ha] at h
      by_cases v : floorOk stream o cursor g = true
      · rw [if_pos v] at h
        obtain ⟨x, hx, hans, hv⟩ := scan_ok stream birth interval cursor limit ans rest _ inc p ok h
        exact ⟨x, List.mem_cons_of_mem o hx, hans, hv⟩
      · rw [if_neg v] at h
        cases h
    | busy =>
      simp only [scan, ha] at h
      obtain ⟨x, hx, hans, hv⟩ := scan_ok stream birth interval cursor limit ans rest floor _ p (Or.inr (Or.inl rfl)) h
      exact ⟨x, List.mem_cons_of_mem o hx, hans, hv⟩
    | unavailable =>
      simp only [scan, ha] at h
      obtain ⟨x, hx, hans, hv⟩ := scan_ok stream birth interval cursor limit ans rest floor _ p (incOk_fill ok) h
      exact ⟨x, List.mem_cons_of_mem o hx, hans, hv⟩

/-- A page is exposed only when a ranked owner returned it for the caller's
cursor and it verified for that owner. -/
theorem page_is_verified {stream birth : Nat} {interval : Nat → Bool} {shaped : Bool} {owners : List Nat}
    {cursor : Option Cursor} {limit maxAdvances : Nat} {read : Nat → Option Cursor → Nat → Answer} {p : Page}
    (h : poll stream birth interval shaped owners cursor limit maxAdvances read = .ok p) :
    ∃ o ∈ owners, read o cursor (min limit maxAdvances) = .page p ∧
      verifies p o stream birth interval cursor (min limit maxAdvances) = true := by
  unfold poll at h
  by_cases c : (decide (owners.length ≤ 3) && distinctB owners && shaped) = true
  · rw [if_pos c] at h
    obtain ⟨o, ho, hans, hv⟩ := scan_ok stream birth interval cursor (min limit maxAdvances) _ _ none none p (Or.inl rfl) h
    exact ⟨o, candidates_ranked ho, hans, hv⟩
  · rw [if_neg c] at h
    cases h

/-! ## Mutation controls -/

section Controls

def anyKey : Nat → Bool := fun _ => true
def saved : Cursor := ⟨1, 2, 2, 20⟩
def floorB : Cursor := ⟨1, 2, 2, 25⟩
def floorA : Cursor := ⟨1, 1, 1, 25⟩
def floorC : Cursor := ⟨1, 3, 3, 25⟩
def pageA : Page := ⟨[⟨3, 1, 0, true⟩], ⟨1, 1, 1, 3⟩, []⟩

/-- B expired the cursor; A serves it. -/
def failover : Nat → Option Cursor → Nat → Answer := fun o c _ =>
  if c = some saved then
    if o = 2 then .expired floorB else if o = 1 then .page pageA else .expired floorC
  else .busy

/-- B and C expired the cursor; A is busy. -/
def oneBusy : Nat → Option Cursor → Nat → Answer := fun o _ _ =>
  if o = 1 then .busy else if o = 2 then .expired floorB else .expired floorC

theorem control_faithful :
    poll 1 1 anyKey true [1, 2, 3] (some saved) 1 8 failover = .ok pageA ∧
      poll 1 1 anyKey true [1, 2, 3] (some saved) 1 8 oneBusy = .busy := by
  decide

/-- Reconcile on the first `CursorExpired`. -/
def loopFirst (stream birth : Nat) (interval : Nat → Bool) (cursor : Option Cursor) (limit : Nat) (ans : Nat → Answer) :
    List Nat → Outcome
  | [] => .unavailable
  | o :: rest =>
    match ans o with
    | .page p => if verifies p o stream birth interval cursor limit then .ok p else .invalid
    | .expired f => .expired f
    | _ => loopFirst stream birth interval cursor limit ans rest

theorem control_first_expiry :
    loopFirst 1 1 anyKey (some saved) 1 (fun o => failover o (some saved) 1) (candidates [1, 2, 3] (some saved)) =
      .expired floorB := by
  decide

/-- Count `Busy` or an unavailable owner as an expiry. -/
def loopBusyExpires (stream birth : Nat) (interval : Nat → Bool) (cursor : Option Cursor) (limit : Nat)
    (ans : Nat → Answer) : List Nat → Option Cursor → Outcome
  | [], floor => match floor with
    | some f => .expired f
    | none => .unavailable
  | o :: rest, floor =>
    match ans o with
    | .page p => if verifies p o stream birth interval cursor limit then .ok p else .invalid
    | .invalid => .invalid
    | .expired f => loopBusyExpires stream birth interval cursor limit ans rest (some (floor.getD f))
    | _ => loopBusyExpires stream birth interval cursor limit ans rest floor

theorem control_busy_counts_as_expiry :
    loopBusyExpires 1 1 anyKey (some saved) 1 (fun o => oneBusy o (some saved) 1) (candidates [1, 2, 3] (some saved)) none =
      .expired floorB ∧ oneBusy 1 (some saved) 1 = .busy := by
  decide

/-- Compare the new owner's sequence to the old owner's sequence. -/
def beforeAny (cursor : Option Cursor) : Option Nat := cursor.map Cursor.seq

theorem control_cross_owner_sequence :
    verifies pageA 1 1 1 anyKey (some saved) 1 = true ∧
      (headerOk pageA 1 1 1 && successorsOk pageA 1 1 && positionOk pageA anyKey (beforeAny (some saved)) 1) = false := by
  decide

/-- Hand the first owner's expiry floor to the next owner as its cursor. -/
def loopHandFloor (stream birth : Nat) (interval : Nat → Bool) (limit : Nat) (read : Nat → Option Cursor → Nat → Answer) :
    List Nat → Option Cursor → Outcome
  | [], _ => .unavailable
  | o :: rest, cursor =>
    match read o cursor limit with
    | .page p => if verifies p o stream birth interval cursor limit then .ok p else .invalid
    | .expired f => loopHandFloor stream birth interval limit read rest (some f)
    | .busy => .busy
    | _ => .invalid

theorem control_floor_as_cursor :
    loopHandFloor 1 1 anyKey 1 failover (candidates [1, 2, 3] (some saved)) (some saved) = .busy := by
  decide

end Controls

end Logkeeper.Feed.OwnerPoll
