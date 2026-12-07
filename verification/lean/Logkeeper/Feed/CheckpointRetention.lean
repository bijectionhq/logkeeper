namespace Logkeeper.Feed.CheckpointRetention

/-! POOLFEED-OWNER-RETAIN: expire superseded checkpoint runs by deadline.

A projection of `Checkpoints` and its per-issuer `History` in
`keeper/src/advances/owner/checkpoints.rs`, and of the checkpoint records of
the owner image in `keeper/src/advances/owner/snapshot.rs`.

A `History` holds one issuer's links in ascending sequence order, each with
its predecessor (`none` for a full base) and the owner-local time it was
received here, plus the `retired_before` floor. `History::expiry` is the
retention deadline of the oldest run: the latest receipt time among the
links up to and including the second full base, plus the retention
interval. `expire_first` keeps the links from that second base on. The
owner image writes every surviving link with its receipt time and then the
floor; reading it replicates the links with the recorded times and then
records the floor. Times are microseconds; `i64::MIN` (due at once) is `0`. -/

structure Link where
  seq : Nat
  previous : Option Nat
  received : Nat
  deriving DecidableEq, Repr

structure History where
  links : List Link
  retiredBefore : Option Nat
  deriving DecidableEq, Repr

/-- Link sequences are unique (`links` is a map keyed by sequence). -/
def Unique (links : List Link) : Prop := ∀ a ∈ links, ∀ b ∈ links, a.seq = b.seq → a = b

/-- Every delta names a stored predecessor. -/
def Decodes (links : List Link) : Prop := ∀ l ∈ links, ∀ p, l.previous = some p → ∃ q ∈ links, q.seq = p

/-- A delta's predecessor is the link immediately before it: `replicate`
accepts a delta only on the last link below it and refuses an insertion
right before a delta. -/
def Immediate (links : List Link) : Prop :=
  ∀ l ∈ links, ∀ p, l.previous = some p → ∀ m ∈ links, ¬ (p < m.seq ∧ m.seq < l.seq)

def baseSeqs (links : List Link) : List Nat := (links.filter (fun l => l.previous.isNone)).map Link.seq

/-- The successor full base of the oldest run. -/
def secondBase (links : List Link) : Option Nat :=
  match baseSeqs links with
  | _ :: s :: _ => some s
  | _ => none

/-- The latest receipt time among the links up to `s`. -/
def runAge (links : List Link) (s : Nat) : Nat :=
  (links.filter (fun l => decide (l.seq ≤ s))).foldl (fun m l => max m l.received) 0

/-- `History::expiry`. -/
def expiry (retention : Nat) (links : List Link) : Option Nat :=
  (secondBase links).map (fun s => runAge links s + retention)

/-- `expire_first`: drop the oldest run, keep the links from the successor
base on, and record that base as the retirement floor. -/
def expireFirst (h : History) (s : Nat) : History :=
  ⟨h.links.filter (fun l => decide (s ≤ l.seq)), some s⟩

/-- One due `prune` step for this issuer. -/
def prune (retention now : Nat) (h : History) : History :=
  match secondBase h.links with
  | some s => if runAge h.links s + retention ≤ now then expireFirst h s else h
  | none => h

/-! ## Lemmas -/

theorem foldl_max_bounds : ∀ (xs : List Link) (init : Nat),
    init ≤ xs.foldl (fun m l => max m l.received) init ∧
      ∀ x ∈ xs, x.received ≤ xs.foldl (fun m l => max m l.received) init := by
  intro xs
  induction xs with
  | nil =>
    intro init
    exact ⟨Nat.le_refl _, fun x m => by simp at m⟩
  | cons y ys ih =>
    intro init
    obtain ⟨low, each⟩ := ih (max init y.received)
    refine ⟨Nat.le_trans (Nat.le_max_left _ _) low, ?_⟩
    intro x m
    rcases List.mem_cons.mp m with same | later
    · rw [same]
      exact Nat.le_trans (Nat.le_max_right _ _) low
    · exact each x later

theorem le_runAge {links : List Link} {s : Nat} {l : Link} (m : l ∈ links) (within : l.seq ≤ s) :
    l.received ≤ runAge links s :=
  (foldl_max_bounds _ 0).2 l (List.mem_filter.mpr ⟨m, decide_eq_true within⟩)

theorem second_is_base {links : List Link} {s : Nat} (h : secondBase links = some s) :
    ∃ b ∈ links, b.previous = none ∧ b.seq = s := by
  cases hb : baseSeqs links with
  | nil => simp [secondBase, hb] at h
  | cons a rest =>
    cases rest with
    | nil => simp [secondBase, hb] at h
    | cons s' rest' =>
      have e : s' = s := by simpa [secondBase, hb] using h
      have m : s ∈ baseSeqs links := by
        rw [hb, ← e]
        exact List.mem_cons.mpr (Or.inr (List.mem_cons.mpr (Or.inl rfl)))
      unfold baseSeqs at m
      obtain ⟨b, hbm, hbs⟩ := List.mem_map.mp m
      obtain ⟨inLinks, isBase⟩ := List.mem_filter.mp hbm
      refine ⟨b, inLinks, ?_, hbs⟩
      cases ep : b.previous with
      | none => rfl
      | some p => simp [ep] at isBase

/-! ## Retirement waits for the successor base's retention interval -/

/-- A link leaves the history only when a successor full base exists, the
link precedes it, and both the link and that base have been here for the
whole retention interval. -/
theorem retires_only_after_retention {retention now : Nat} {h : History} {l : Link}
    (kept : l ∈ h.links) (dropped : l ∉ (prune retention now h).links) :
    ∃ b ∈ h.links, b.previous = none ∧ l.seq < b.seq ∧ b.received + retention ≤ now ∧
      l.received + retention ≤ now := by
  cases hs : secondBase h.links with
  | none =>
    simp only [prune, hs] at dropped
    exact absurd kept dropped
  | some s =>
    simp only [prune, hs] at dropped
    by_cases due : runAge h.links s + retention ≤ now
    · rw [if_pos due] at dropped
      obtain ⟨b, hb, base, bs⟩ := second_is_base hs
      have before : l.seq < s := by
        apply Nat.lt_of_not_le
        intro later
        exact dropped (List.mem_filter.mpr ⟨kept, decide_eq_true later⟩)
      have bAge : b.received ≤ runAge h.links s := le_runAge hb (Nat.le_of_eq bs)
      have lAge : l.received ≤ runAge h.links s := le_runAge kept (Nat.le_of_lt before)
      refine ⟨b, hb, base, ?_, ?_, ?_⟩
      · rw [bs]; exact before
      · omega
      · omega
    · rw [if_neg due] at dropped
      exact absurd kept dropped

/-- The newest run never expires: without a successor full base nothing is
dropped. -/
theorem newest_run_survives {retention now : Nat} {h : History} (last : secondBase h.links = none) :
    prune retention now h = h := by
  simp only [prune, last]

/-- After an expiry the successor base survives, every surviving link is at
or above it, and the floor is that base. -/
theorem expiry_keeps_the_successor_base {retention now : Nat} {h : History} {s : Nat}
    (hs : secondBase h.links = some s) (due : runAge h.links s + retention ≤ now) :
    (∃ b ∈ (prune retention now h).links, b.previous = none ∧ b.seq = s) ∧
      (∀ l ∈ (prune retention now h).links, s ≤ l.seq) ∧ (prune retention now h).retiredBefore = some s := by
  have result : prune retention now h = expireFirst h s := by
    simp only [prune, hs]
    exact if_pos due
  rw [result]
  obtain ⟨b, hb, base, bs⟩ := second_is_base hs
  refine ⟨⟨b, List.mem_filter.mpr ⟨hb, decide_eq_true (Nat.le_of_eq bs.symm)⟩, base, bs⟩, ?_, rfl⟩
  intro l m
  exact of_decide_eq_true (List.mem_filter.mp m).2

/-- Splitting at a full base keeps the surviving chain decodable on its own. -/
theorem split_at_base_decodes {links : List Link} {b : Link} (hb : b ∈ links) (base : b.previous = none)
    (uniq : Unique links) (imm : Immediate links) (dec : Decodes links) :
    Decodes (links.filter (fun l => decide (b.seq ≤ l.seq))) := by
  intro l m p hp
  obtain ⟨inLinks, kept⟩ := List.mem_filter.mp m
  have above : b.seq ≤ l.seq := of_decide_eq_true kept
  obtain ⟨q, hq, qs⟩ := dec l inLinks p hp
  by_cases survives : b.seq ≤ p
  · refine ⟨q, List.mem_filter.mpr ⟨hq, decide_eq_true ?_⟩, qs⟩
    rw [qs]
    exact survives
  · have distinct : b.seq ≠ l.seq := by
      intro same
      have e := uniq b hb l inLinks same
      rw [e, hp] at base
      cases base
    exact absurd ⟨Nat.lt_of_not_le survives, Nat.lt_of_le_of_ne above distinct⟩ (imm l inLinks p hp b hb)

theorem prune_decodes {retention now : Nat} {h : History} (uniq : Unique h.links) (imm : Immediate h.links)
    (dec : Decodes h.links) : Decodes (prune retention now h).links := by
  cases hs : secondBase h.links with
  | none =>
    rw [newest_run_survives hs]
    exact dec
  | some s =>
    by_cases due : runAge h.links s + retention ≤ now
    · have result : prune retention now h = expireFirst h s := by
        simp only [prune, hs]
        exact if_pos due
      rw [result]
      obtain ⟨b, hb, base, bs⟩ := second_is_base hs
      have chain := split_at_base_decodes hb base uniq imm dec
      rw [bs] at chain
      exact chain
    · have result : prune retention now h = h := by
        simp only [prune, hs]
        exact if_neg due
      rw [result]
      exact dec

/-! ## Receipt -/

/-- `replicate` with the receipt time `now`. A duplicate is answered from the
stored link and changes nothing; a link below the floor is refused; a new
link records `now`. The predecessor and position checks of `replicate` are
summarized by `Immediate`. -/
def replicate (h : History) (l : Link) : History × Bool :=
  if l.seq ∈ h.links.map Link.seq then (h, decide (l ∈ h.links))
  else if (h.retiredBefore.map (fun floor => decide (l.seq < floor))).getD false = true then (h, false)
  else (⟨h.links ++ [l], h.retiredBefore⟩, true)

/-- A duplicate receipt never extends its run. -/
theorem duplicate_keeps_the_history {h : History} {l : Link} (dup : l.seq ∈ h.links.map Link.seq) :
    (replicate h l).1 = h := by
  unfold replicate
  rewrite [if_pos dup]
  rfl

/-- A retransmission below the surviving base is refused. -/
theorem below_floor_is_refused {h : History} {l : Link} {floor : Nat} (fl : h.retiredBefore = some floor)
    (below : l.seq < floor) : replicate h l = (h, false) ∨ (replicate h l).1 = h := by
  unfold replicate
  by_cases dup : l.seq ∈ h.links.map Link.seq
  · rw [if_pos dup]
    exact Or.inr rfl
  · rw [if_neg dup]
    have refused : (h.retiredBefore.map (fun floor => decide (l.seq < floor))).getD false = true := by
      rw [fl]
      exact decide_eq_true below
    rw [if_pos refused]
    exact Or.inl rfl

/-! ## Snapshot and tail replay -/

/-- Read the image's checkpoint records in order with their recorded
receipt times. -/
def replayAll (h : History) : List Link → History
  | [] => h
  | l :: rest => replayAll (replicate h l).1 rest

/-- `record_floor`: only the first surviving full base can become the floor. -/
def recordFloor (h : History) (floor : Nat) : History :=
  match baseSeqs h.links with
  | first :: _ => if first = floor then ⟨h.links, some floor⟩ else h
  | [] => h

/-- Replaying distinct links into a history without a floor appends them all
with their recorded receipt times. -/
theorem replay_appends : ∀ (ls acc : List Link),
    (∀ l ∈ ls, l.seq ∉ acc.map Link.seq) → (ls.map Link.seq).Nodup →
      replayAll ⟨acc, none⟩ ls = ⟨acc ++ ls, none⟩ := by
  intro ls
  induction ls with
  | nil => intro acc _ _; simp [replayAll]
  | cons l rest ih =>
    intro acc fresh nodup
    have new : l.seq ∉ acc.map Link.seq := fresh l (List.mem_cons.mpr (Or.inl rfl))
    have step : (replicate ⟨acc, none⟩ l).1 = ⟨acc ++ [l], none⟩ := by
      unfold replicate
      dsimp only
      rewrite [if_neg new]
      rfl
    have restNodup : (rest.map Link.seq).Nodup := by
      simp only [List.map_cons, List.nodup_cons] at nodup
      exact nodup.2
    have restFresh : ∀ m ∈ rest, m.seq ∉ (acc ++ [l]).map Link.seq := by
      intro m hm hit
      simp only [List.map_append, List.map_cons, List.map_nil, List.mem_append, List.mem_singleton] at hit
      rcases hit with old | same
      · exact fresh m (List.mem_cons.mpr (Or.inr hm)) old
      · simp only [List.map_cons, List.nodup_cons] at nodup
        exact nodup.1 (List.mem_map.mpr ⟨m, hm, same⟩)
    show replayAll (replicate ⟨acc, none⟩ l).1 rest = _
    rw [step, ih (acc ++ [l]) restFresh restNodup]
    simp

/-- Reopening from the image restores every surviving link with its
original receipt time and the same floor, so an expired base cannot be
resurrected and no run's deadline moves. -/
theorem reopen_restores {links : List Link} {floor : Nat} (nodup : (links.map Link.seq).Nodup)
    (first : ∃ rest, baseSeqs links = floor :: rest) :
    recordFloor (replayAll ⟨[], none⟩ links) floor = ⟨links, some floor⟩ := by
  rw [replay_appends links [] (fun _ _ m => by simp at m) nodup]
  obtain ⟨rest, hb⟩ := first
  simp [recordFloor, hb]

/-! ## Reads -/

inductive Answer where
  | busy
  | expired
  | vector
  deriving DecidableEq, Repr

/-- `Checkpoints::at` for a cursor of one issuer. -/
def lookupAt (history : Option History) (cursor : Nat) : Answer :=
  match history with
  | none => .busy
  | some h =>
    if h.links = [] then .busy
    else if (h.links.filter (fun l => decide (l.seq ≤ cursor))) = [] then
      if (h.retiredBefore.map (fun floor => decide (cursor < floor))).getD false = true then .expired else .busy
    else .vector

/-- An owner without the issuer's history answers Busy. -/
theorem unknown_history_is_busy (cursor : Nat) : lookupAt none cursor = .busy := rfl

/-- Expiry is certified only by a known history whose floor lies above the
cursor. -/
theorem expired_needs_a_known_floor {history : Option History} {cursor : Nat}
    (expired : lookupAt history cursor = .expired) :
    ∃ h floor, history = some h ∧ h.retiredBefore = some floor ∧ cursor < floor := by
  cases history with
  | none => simp [lookupAt] at expired
  | some h =>
    simp only [lookupAt] at expired
    by_cases empty : h.links = []
    · rw [if_pos empty] at expired
      cases expired
    · rw [if_neg empty] at expired
      by_cases none_below : (h.links.filter (fun l => decide (l.seq ≤ cursor))) = []
      · rw [if_pos none_below] at expired
        cases fl : h.retiredBefore with
        | none =>
          rw [fl] at expired
          simp at expired
        | some floor =>
          rw [fl] at expired
          by_cases above : cursor < floor
          · exact ⟨h, floor, rfl, fl, above⟩
          · simp [above] at expired
      · rw [if_neg none_below] at expired
        cases expired

/-! ## Local checkpoint schedule -/

/-- `next_record_at`: due at once after `threshold` new entries, otherwise
`interval` after the last local checkpoint; `none` without new entries. -/
def nextRecordAt (threshold interval last high : Nat) (lastAt : Option Nat) : Option Nat :=
  if last < high then
    some (if threshold ≤ high - last then 0 else (lastAt.map (· + interval)).getD 0)
  else none

theorem record_due_after_threshold {threshold interval last high : Nat} {lastAt : Option Nat}
    (many : threshold ≤ high - last) (fresh : last < high) :
    nextRecordAt threshold interval last high lastAt = some 0 := by
  unfold nextRecordAt
  rw [if_pos fresh, if_pos many]

theorem record_due_after_interval {threshold interval last high t : Nat}
    (few : ¬ threshold ≤ high - last) (fresh : last < high) :
    nextRecordAt threshold interval last high (some t) = some (t + interval) := by
  unfold nextRecordAt
  rewrite [if_pos fresh, if_neg few]
  rfl

theorem no_record_without_entries {threshold interval last high : Nat} {lastAt : Option Nat}
    (idle : ¬ last < high) : nextRecordAt threshold interval last high lastAt = none := by
  unfold nextRecordAt
  rw [if_neg idle]

/-! ## Mutation controls -/

section Controls

def base0 : Link := ⟨0, none, 0⟩
def delta1 : Link := ⟨1, some 0, 5⟩
def base2 : Link := ⟨2, none, 10⟩
def delta3 : Link := ⟨3, some 2, 12⟩

def run2 : History := ⟨[base0, delta1, base2, delta3], none⟩

/-- Drop a base before its deltas: split just above the oldest base. -/
def dropBaseOnly (h : History) : History := ⟨h.links.filter (fun l => decide (1 ≤ l.seq)), some 1⟩

/-- Expire the newest run as well. -/
def expireAll (h : History) : History := ⟨[], h.retiredBefore⟩

/-- Extend a run on duplicate receipt: refresh the stored receipt time. -/
def replicateRefresh (h : History) (l : Link) : History :=
  ⟨h.links.map (fun k => if k.seq = l.seq then l else k), h.retiredBefore⟩

/-- Resurrect an expired base after reopen: replay without the floor. -/
def reopenWithoutFloor (h : History) : History := replayAll ⟨[], none⟩ h.links

/-- Treat an unknown issuer history as a certified retirement. -/
def lookupUnknownExpired (history : Option History) (cursor : Nat) : Answer :=
  match history with
  | none => .expired
  | some _ => lookupAt history cursor

theorem control_drop_base :
    (prune 100 110 run2).links = [base2, delta3] ∧
      (dropBaseOnly run2).links = [delta1, base2, delta3] := by
  decide

theorem control_expire_newest :
    prune 100 1000 ⟨[base2, delta3], some 2⟩ = ⟨[base2, delta3], some 2⟩ ∧
      expireAll ⟨[base2, delta3], some 2⟩ = ⟨[], some 2⟩ := by
  decide

theorem control_duplicate_receipt :
    (replicate run2 ⟨2, none, 50⟩).1 = run2 ∧
      runAge (replicateRefresh run2 ⟨2, none, 50⟩).links 2 = 50 ∧ runAge run2.links 2 = 10 := by
  decide

theorem control_resurrect :
    (replicate (expireFirst run2 2) base0).2 = false ∧
      (replicate (reopenWithoutFloor (expireFirst run2 2)) base0).2 = true := by
  decide

theorem control_unknown_history :
    lookupAt none 0 = .busy ∧ lookupUnknownExpired none 0 = .expired := by
  decide

theorem control_retention_wait :
    prune 100 109 run2 = run2 ∧ (prune 100 110 run2).retiredBefore = some 2 := by
  decide

end Controls

end Logkeeper.Feed.CheckpointRetention
