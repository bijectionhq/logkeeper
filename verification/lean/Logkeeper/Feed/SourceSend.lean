namespace Logkeeper.Feed.SourceSend

/-! POOLFEED-OWNER-SEND: bound one source's authenticated forward turn.

A projection of `AdvanceForwarder::{new,forward,send}` in
`server/src/advance_forwarder.rs`, of the numbering step of
`StreamWal::prepare_backfill` in `keeper/src/store/source_wal.rs`, and of the
peer check of `Client::open` in `net/src/transport/client.rs`.

The source numbers one stream position per selected observation, so the
sampled cut is reached when the numbered head covers it; `stage` numbers at
most `MAX_ADVANCES` positions per call and `prepare_backfill` returns a
window only once the head covers the cut. The window's watermark time is the
one `close_time` made durable for that cut. Source entries are a fixed
function from durable source sequence to entry, as the source WAL replays
them (POOLFEED-OWNER-SOURCE). The owner's reply to `Backfill` is its durable
source high water (POOLFEED-OWNER-RECEIVE). Boundary markers are
LKVIEW-RANGE. Each owner's turn is a separate task in `source_lane`; the
Append path never awaits one (LKVIEW-DISPATCH). -/

structure Window where
  floor : Nat
  through : Nat
  at_ : Int
  deriving DecidableEq, Repr

/-! ## Numbering is bounded and closes only a fully numbered cut -/

/-- `stage`: number at most `max` positions toward the cut. -/
def stage (head cut max : Nat) : Nat := if head < cut then min cut (head + max) else head

/-- `prepare_backfill`: a window only when the numbered head covers the cut. -/
def prepare (head cut max floor : Nat) (at_ : Int) : Nat × Option Window :=
  if stage head cut max < cut then (stage head cut max, none) else (stage head cut max, some ⟨floor, cut, at_⟩)

theorem stage_is_bounded (head cut max : Nat) : head ≤ stage head cut max ∧ stage head cut max ≤ head + max := by
  unfold stage
  by_cases c : head < cut
  · rw [if_pos c]
    refine ⟨Nat.le_min.mpr ⟨Nat.le_of_lt c, Nat.le_add_right head max⟩, Nat.min_le_right cut (head + max)⟩
  · rw [if_neg c]
    exact ⟨Nat.le_refl head, Nat.le_add_right head max⟩

theorem window_needs_the_whole_cut {head cut max floor : Nat} {at_ : Int} {w : Window}
    (h : (prepare head cut max floor at_).2 = some w) :
    cut ≤ stage head cut max ∧ w = ⟨floor, cut, at_⟩ := by
  unfold prepare at h
  by_cases c : stage head cut max < cut
  · simp [c] at h
  · rw [if_neg c] at h
    simp only [Option.some.injEq] at h
    exact ⟨Nat.le_of_not_lt c, h.symm⟩

/-! ## One owner's turn -/

inductive Msg where
  | forward (seq : Nat) (entry : Nat)
  | watermark (through : Nat) (at_ : Int)
  deriving DecidableEq, Repr

inductive Delivery where
  | invalid
  | busy
  | backfilling
  | delivered
  deriving DecidableEq, Repr

def forwards (entries : Nat → Nat) (high count : Nat) : List Msg :=
  (List.range count).map (fun i => Msg.forward (high + 1 + i) (entries (high + 1 + i)))

/-- The page bound `(through - position).min(MAX_ADVANCES)`. -/
def pageSize (w : Window) (max high : Nat) : Nat := min (w.through - high) max

/-- `forward` after the owner answered `Backfill` with its durable high
water `high`: the messages sent and the delivery. -/
def turn (w : Window) (entries : Nat → Nat) (max high : Nat) : List Msg × Delivery :=
  if high < w.floor then ([], .invalid)
  else if w.through < high then ([], .busy)
  else if high + pageSize w max high < w.through then (forwards entries high (pageSize w max high), .backfilling)
  else (forwards entries high (pageSize w max high) ++ [.watermark w.through w.at_], .delivered)

theorem turn_cases (w : Window) (entries : Nat → Nat) (max high : Nat) :
    (turn w entries max high).1 = [] ∨
      (¬ w.through < high ∧ (turn w entries max high).1 = forwards entries high (pageSize w max high)) ∨
      (¬ w.through < high ∧ ¬ (high + pageSize w max high < w.through) ∧
        (turn w entries max high).1 = forwards entries high (pageSize w max high) ++ [.watermark w.through w.at_]) := by
  unfold turn
  by_cases c1 : high < w.floor
  · rw [if_pos c1]
    exact Or.inl rfl
  · rw [if_neg c1]
    by_cases c2 : w.through < high
    · rw [if_pos c2]
      exact Or.inl rfl
    · rw [if_neg c2]
      by_cases c3 : high + pageSize w max high < w.through
      · rw [if_pos c3]
        exact Or.inr (Or.inl ⟨c2, rfl⟩)
      · rw [if_neg c3]
        exact Or.inr (Or.inr ⟨c2, c3, rfl⟩)

theorem forwards_length (entries : Nat → Nat) (high count : Nat) : (forwards entries high count).length = count := by
  simp [forwards]

theorem mem_forwards {entries : Nat → Nat} {high count s e : Nat} (h : Msg.forward s e ∈ forwards entries high count) :
    e = entries s ∧ high < s ∧ s ≤ high + count := by
  unfold forwards at h
  obtain ⟨i, hi, eq⟩ := List.mem_map.mp h
  have lt := List.mem_range.mp hi
  injection eq with hs he
  subst hs
  exact ⟨he.symm, by omega, by omega⟩

theorem no_watermark_in_forwards (entries : Nat → Nat) (high count : Nat) (t : Nat) (a : Int) :
    Msg.watermark t a ∉ forwards entries high count := by
  intro h
  unfold forwards at h
  obtain ⟨i, _, eq⟩ := List.mem_map.mp h
  simp at eq

/-- A turn forwards at most one bounded page. -/
theorem page_is_bounded (w : Window) (max high : Nat) : pageSize w max high ≤ max := Nat.min_le_right _ _

/-- Every forwarded entry is the durable entry at its source sequence, above
the owner's durable high water and within the cut. A retry after a lost
reply therefore resends the same sequences with the same entries. -/
theorem forward_is_durable {w : Window} {entries : Nat → Nat} {max high s e : Nat}
    (h : Msg.forward s e ∈ (turn w entries max high).1) : e = entries s ∧ high < s ∧ s ≤ w.through := by
  have bound : pageSize w max high ≤ w.through - high := Nat.min_le_left _ _
  rcases turn_cases w entries max high with empty | ⟨c2, eq⟩ | ⟨c2, _, eq⟩
  · rw [empty] at h
    cases h
  · rw [eq] at h
    obtain ⟨he, lo, hi⟩ := mem_forwards h
    exact ⟨he, lo, by omega⟩
  · rw [eq] at h
    rcases List.mem_append.mp h with inPage | last
    · obtain ⟨he, lo, hi⟩ := mem_forwards inPage
      exact ⟨he, lo, by omega⟩
    · cases List.mem_singleton.mp last

/-- An owner receives the watermark only in a turn that forwards every
position after its durable high water through the cut, and the watermark
carries the cut and its durable time. -/
theorem watermark_after_whole_prefix {w : Window} {entries : Nat → Nat} {max high t : Nat} {a : Int}
    (h : Msg.watermark t a ∈ (turn w entries max high).1) :
    t = w.through ∧ a = w.at_ ∧ ∀ s, high < s → s ≤ w.through → Msg.forward s (entries s) ∈ (turn w entries max high).1 := by
  rcases turn_cases w entries max high with empty | ⟨_, eq⟩ | ⟨_, c3, eq⟩
  · rw [empty] at h
    cases h
  · rw [eq] at h
    exact absurd h (no_watermark_in_forwards _ _ _ _ _)
  · rw [eq] at h ⊢
    rcases List.mem_append.mp h with inPage | last
    · exact absurd inPage (no_watermark_in_forwards _ _ _ _ _)
    · have same := List.mem_singleton.mp last
      injection same with ht ha
      refine ⟨ht, ha, fun s lo hi => List.mem_append_left _ ?_⟩
      unfold forwards
      apply List.mem_map.mpr
      refine ⟨s - high - 1, List.mem_range.mpr (by omega), ?_⟩
      show Msg.forward (high + 1 + (s - high - 1)) (entries (high + 1 + (s - high - 1))) = Msg.forward s (entries s)
      have e : high + 1 + (s - high - 1) = s := by omega
      rw [e]

/-! ## Addressing and independence -/

/-- `forward`'s owner check: only a keeper ranked for the stream. -/
def addressed (owners : List Nat) (owner : Nat) : Bool := decide (owner ∈ owners)

/-- `Client::open`: the answering certificate names the dialed keeper in the
caller's cell. -/
def opens (callerCell dialed answerKeeper answerCell : Nat) : Bool :=
  decide (answerKeeper = dialed) && decide (answerCell = callerCell)

theorem opened_peer_is_in_cell {callerCell dialed answerKeeper answerCell : Nat}
    (h : opens callerCell dialed answerKeeper answerCell = true) : answerKeeper = dialed ∧ answerCell = callerCell := by
  simp only [opens, Bool.and_eq_true, decide_eq_true_eq] at h
  exact h

/-- The turns of every owner: a stalled owner (`none`) has no turn result
and affects no other owner's turn. -/
def turns (w : Window) (entries : Nat → Nat) (max : Nat) (owners : List Nat) (highs : Nat → Option Nat) :
    List (Nat × Option (List Msg × Delivery)) :=
  owners.map (fun o => (o, (highs o).map (turn w entries max)))

theorem owner_turn_is_independent (w : Window) (entries : Nat → Nat) (max : Nat) (owners : List Nat)
    {highs highs' : Nat → Option Nat} {o : Nat} (same : highs o = highs' o) :
    (o, (highs o).map (turn w entries max)) = (o, (highs' o).map (turn w entries max)) := by
  rw [same]

theorem every_owner_gets_its_turn (w : Window) (entries : Nat → Nat) (max : Nat) (owners : List Nat)
    (highs : Nat → Option Nat) {o : Nat} (ranked : o ∈ owners) :
    (o, (highs o).map (turn w entries max)) ∈ turns w entries max owners highs :=
  List.mem_map.mpr ⟨o, ranked, rfl⟩

/-- `Append` acknowledges on its segment decision alone. -/
def appendAcks (accepted : Bool) (_turns : List (Nat × Option (List Msg × Delivery))) : Bool := accepted

theorem append_ignores_forwarding (accepted : Bool) (t t' : List (Nat × Option (List Msg × Delivery))) :
    appendAcks accepted t = appendAcks accepted t' := rfl

/-! ## Mutation controls -/

section Controls

def w0 : Window := ⟨0, 4, 77⟩
def tenfold : Nat → Nat := fun s => 10 * s

/-- Forward to a nonowner. -/
def addressedAny (_owners : List Nat) (_owner : Nat) : Bool := true

/-- Authenticate a different cell. -/
def opensAnyCell (_callerCell dialed answerKeeper _answerCell : Nat) : Bool := decide (answerKeeper = dialed)

/-- Close a partially numbered cut. -/
def preparePartial (head cut max floor : Nat) (at_ : Int) : Option Window :=
  some ⟨floor, stage head cut max, at_⟩

/-- Wait for a stalled owner before driving the next one. -/
def turnsSequential (w : Window) (entries : Nat → Nat) (max : Nat) : List Nat → (Nat → Option Nat) →
    List (Nat × Option (List Msg × Delivery))
  | [], _ => []
  | o :: rest, highs =>
    match highs o with
    | none => (o, none) :: rest.map (fun r => (r, none))
    | some h => (o, some (turn w entries max h)) :: turnsSequential w entries max rest highs

/-- Invent new source positions after a lost acknowledgement: number the
resent entries from a local counter. -/
def turnRenumber (w : Window) (entries : Nat → Nat) (max high counter : Nat) : List Msg :=
  (List.range (pageSize w max high)).map (fun i => Msg.forward (counter + 1 + i) (entries (high + 1 + i)))

theorem control_nonowner :
    addressed [1, 2, 3] 9 = false ∧ addressedAny [1, 2, 3] 9 = true := by
  decide

theorem control_other_cell :
    opens 5 2 2 6 = false ∧ opensAnyCell 5 2 2 6 = true := by
  decide

theorem control_partial_cut :
    (prepare 0 10 4 0 77).2 = none ∧ preparePartial 0 10 4 0 77 = some ⟨0, 4, 77⟩ := by
  decide

theorem control_stalled_owner :
    turns w0 tenfold 8 [1, 2] (fun o => if o = 1 then none else some 4) =
        [(1, none), (2, some ([.watermark 4 77], .delivered))] ∧
      turnsSequential w0 tenfold 8 [1, 2] (fun o => if o = 1 then none else some 4) = [(1, none), (2, none)] := by
  decide

theorem control_renumber :
    (turn w0 tenfold 8 2).1 = [.forward 3 30, .forward 4 40, .watermark 4 77] ∧
      turnRenumber w0 tenfold 8 2 5 = [.forward 6 30, .forward 7 40] := by
  decide

theorem control_watermark_before_prefix :
    (turn w0 tenfold 1 2).1 = [.forward 3 30] ∧ (turn w0 tenfold 1 2).2 = .backfilling := by
  decide

end Controls

end Logkeeper.Feed.SourceSend
