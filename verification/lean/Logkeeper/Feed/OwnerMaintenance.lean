namespace Logkeeper.Feed.OwnerMaintenance

/-! POOLFEED-OWNER-MAINTENANCE: schedule journal work by deadline.

A projection of `OwnerJournals::{with_journal,maintain,reschedule,retain_until}`
in `keeper/src/store/owner/incoming.rs` and of
`OwnerJournal::{maintain,maintenance_due,writable,persist_with,compact}` in
`keeper/src/store/owner.rs`, driven by `start_owner_maintenance` in
`server/src/serve.rs`.

A journal is reduced to its failure latch, whether in-memory state is ahead
of its synced prefix, whether compaction is due, and the three deadlines
`OwnerStream::next_maintenance` folds: the first retention deadline of a
live key, the first checkpoint expiry and the next local checkpoint. The
journal table is a function from stream digest to slot; the shared
`deadlines` map is a list of `(at, digest)` entries, and `earliest` is
`first_key_value` by time. `i64::MIN` and `i64::MAX` are `MIN` and `MAX`.
Every schedule change (`reschedule`) runs inside `with_journal` or a
`maintain` turn while the stream's slot lock is held, the same lock that
orders that stream's source mutations; the lock sets below record which
locks each path takes. The checkpoint and prune bodies of
`OwnerJournal::maintain` are POOLFEED-OWNER-RETAIN and POOLFEED-OWNER-FLOORS;
here they are one persisted step that either syncs or latches the failure. -/

def MIN : Int := -(2 ^ 63)
def MAX : Int := 2 ^ 63 - 1

structure Journal where
  failed : Bool
  dirty : Bool
  compactionDue : Bool
  retention : Option Int
  expiry : Option Int
  recordAt : Option Int
  deriving DecidableEq, Repr

/-- The least present deadline. -/
def minOpt : List (Option Int) → Option Int
  | [] => none
  | none :: rest => minOpt rest
  | some x :: rest =>
    match minOpt rest with
    | some y => some (min x y)
    | none => some x

/-- `OwnerStream::next_maintenance(keep_until)`. -/
def nextMaintenance (j : Journal) (keep : Int) : Option Int :=
  minOpt [j.retention.map (fun t => max t keep), j.expiry.map (fun t => max t keep), j.recordAt]

/-- `OwnerJournal::maintenance_due`. -/
def maintenanceDue (j : Journal) (keep : Int) : Option Int :=
  if j.failed = true then none else if j.compactionDue = true then some MIN else nextMaintenance j keep

theorem minOpt_le : ∀ (l : List (Option Int)) (x : Int), some x ∈ l → ∃ m, minOpt l = some m ∧ m ≤ x
  | [], x, h => by simp at h
  | none :: rest, x, h => by
    have inner : some x ∈ rest := by
      rcases List.mem_cons.mp h with e | m
      · cases e
      · exact m
    exact minOpt_le rest x inner
  | some y :: rest, x, h => by
    rcases List.mem_cons.mp h with e | m
    · have hx : x = y := Option.some.inj e
      cases hr : minOpt rest with
      | none => exact ⟨y, by simp [minOpt, hr], Int.le_of_eq hx.symm⟩
      | some z => exact ⟨min y z, by simp [minOpt, hr], Int.le_trans (Int.min_le_left y z) (Int.le_of_eq hx.symm)⟩
    · obtain ⟨z, hz, le⟩ := minOpt_le rest x m
      exact ⟨min y z, by simp [minOpt, hz], Int.le_trans (Int.min_le_right y z) le⟩

theorem due_needs_live {j : Journal} {keep t : Int} (h : maintenanceDue j keep = some t) : j.failed = false := by
  cases hf : j.failed with
  | false => rfl
  | true => simp [maintenanceDue, hf] at h

/-- A live journal with a retained key keeps a deadline: at once when
compaction is due, otherwise no later than that key's retention deadline
held at `keep`. -/
theorem live_key_keeps_a_deadline {j : Journal} {keep t : Int} (live : j.failed = false)
    (key : j.retention = some t) :
    ∃ at_, maintenanceDue j keep = some at_ ∧ (at_ = MIN ∨ at_ ≤ max t keep) := by
  cases hc : j.compactionDue with
  | true => exact ⟨MIN, by simp [maintenanceDue, live, hc], Or.inl rfl⟩
  | false =>
    have mem : some (max t keep) ∈
        [j.retention.map (fun t => max t keep), j.expiry.map (fun t => max t keep), j.recordAt] := by
      simp [key]
    obtain ⟨m, hm, le⟩ := minOpt_le _ _ mem
    refine ⟨m, ?_, Or.inr le⟩
    unfold maintenanceDue
    rw [if_neg (by simp [live]), if_neg (by simp [hc])]
    exact hm

/-- A failed journal holds no deadline. -/
theorem failed_journal_is_unscheduled {j : Journal} (keep : Int) (dead : j.failed = true) :
    maintenanceDue j keep = none := by
  simp [maintenanceDue, dead]

/-! ## Retention of a retiring stream -/

/-- `retain_until`: a retiring stream keeps its entries for the retention
interval after it closed, and forever while it is still open. -/
def retainUntil (retiring : Bool) (closedAt : Option Int) (retention : Int) : Int :=
  if retiring = true then (closedAt.map (fun at_ => at_ + retention)).getD MAX else MIN

/-- The prune flag `now_us >= keep_until` that `maintain` hands the journal. -/
def mayReclaim (keep now : Int) : Bool := decide (keep ≤ now)

theorem reclaim_waits_for_retention {closed retention now : Int}
    (h : mayReclaim (retainUntil true (some closed) retention) now = true) : closed + retention ≤ now := by
  simpa [mayReclaim, retainUntil] using h

theorem open_retiring_stream_is_kept {now : Int} {retention : Int} (bounded : now < MAX) :
    mayReclaim (retainUntil true none retention) now = false := by
  have never : ¬ (MAX ≤ now) := Int.not_le.mpr bounded
  simp [mayReclaim, retainUntil, never]

/-- A retention deadline is never scheduled before `keep`. -/
theorem retention_deadline_respects_keep (t keep : Int) : keep ≤ max t keep := Int.le_max_right t keep

/-! ## One deadline per open journal -/

structure Slot where
  journal : Option Journal
  deadline : Option Int
  deriving DecidableEq, Repr

structure Store where
  slots : Nat → Slot
  deadlines : List (Int × Nat)

def update (f : Nat → Slot) (d : Nat) (s : Slot) : Nat → Slot := fun e => if e = d then s else f e

def due (s : Slot) (keep : Int) : Option Int :=
  match s.journal with
  | some j => maintenanceDue j keep
  | none => none

def dropEntry (l : List (Int × Nat)) (d : Nat) : Option Int → List (Int × Nat)
  | some b => l.filter (fun e => decide (e ≠ (b, d)))
  | none => l

def addEntry (l : List (Int × Nat)) (d : Nat) : Option Int → List (Int × Nat)
  | some a => (a, d) :: l
  | none => l

/-- `reschedule`. -/
def reschedule (st : Store) (d : Nat) (keep : Int) : Store :=
  if (st.slots d).deadline = due (st.slots d) keep then st
  else ⟨update st.slots d { st.slots d with deadline := due (st.slots d) keep },
    addEntry (dropEntry st.deadlines d (st.slots d).deadline) d (due (st.slots d) keep)⟩

/-- The deadline map holds exactly one entry per scheduled slot, at its
recorded deadline. -/
def Sync (st : Store) : Prop := ∀ at_ d, (at_, d) ∈ st.deadlines ↔ (st.slots d).deadline = some at_

/-- A scheduled slot holds an open, unfailed journal. -/
def Live (st : Store) : Prop :=
  ∀ d at_, (st.slots d).deadline = some at_ → ∃ j, (st.slots d).journal = some j ∧ j.failed = false

theorem mem_dropEntry {l : List (Int × Nat)} {d : Nat} {o : Option Int} {e : Int × Nat} :
    e ∈ dropEntry l d o ↔ e ∈ l ∧ ∀ b, o = some b → e ≠ (b, d) := by
  cases o with
  | none => simp [dropEntry]
  | some b => simp [dropEntry]

theorem mem_addEntry {l : List (Int × Nat)} {d : Nat} {o : Option Int} {e : Int × Nat} :
    e ∈ addEntry l d o ↔ (∃ a, o = some a ∧ e = (a, d)) ∨ e ∈ l := by
  cases o with
  | none => simp [addEntry]
  | some a => simp [addEntry]

theorem update_same (f : Nat → Slot) (d : Nat) (s : Slot) : update f d s d = s := by simp [update]

theorem update_other (f : Nat → Slot) {d e : Nat} (s : Slot) (ne : e ≠ d) : update f d s e = f e := by
  simp [update, ne]

/-- After `reschedule` the slot's deadline is its journal's next due time. -/
theorem reschedule_deadline (st : Store) (d : Nat) (keep : Int) :
    ((reschedule st d keep).slots d).deadline = due (st.slots d) keep := by
  unfold reschedule
  by_cases same : (st.slots d).deadline = due (st.slots d) keep
  · rw [if_pos same]
    exact same
  · rw [if_neg same]
    simp [update_same]

theorem reschedule_other (st : Store) {d e : Nat} (keep : Int) (ne : e ≠ d) :
    (reschedule st d keep).slots e = st.slots e := by
  unfold reschedule
  by_cases same : (st.slots d).deadline = due (st.slots d) keep
  · rw [if_pos same]
  · rw [if_neg same]
    exact update_other _ _ ne

theorem reschedule_sync {st : Store} (sync : Sync st) (d : Nat) (keep : Int) : Sync (reschedule st d keep) := by
  unfold reschedule
  by_cases same : (st.slots d).deadline = due (st.slots d) keep
  · rw [if_pos same]
    exact sync
  · rw [if_neg same]
    intro at_ e
    show (at_, e) ∈ addEntry (dropEntry st.deadlines d (st.slots d).deadline) d (due (st.slots d) keep) ↔
      (update st.slots d { st.slots d with deadline := due (st.slots d) keep } e).deadline = some at_
    rw [mem_addEntry, mem_dropEntry]
    by_cases here : e = d
    · rw [here, update_same]
      show _ ↔ due (st.slots d) keep = some at_
      constructor
      · intro h
        rcases h with ⟨a, ha, pair⟩ | ⟨old, fresh⟩
        · simp only [Prod.mk.injEq] at pair
          rw [ha, pair.1]
        · exact absurd rfl (fresh at_ ((sync at_ d).mp old))
      · intro h
        exact Or.inl ⟨at_, h, rfl⟩
    · rw [update_other _ _ here]
      constructor
      · intro h
        rcases h with ⟨a, _, pair⟩ | ⟨old, _⟩
        · simp only [Prod.mk.injEq] at pair
          exact absurd pair.2 here
        · exact (sync at_ e).mp old
      · intro h
        refine Or.inr ⟨(sync at_ e).mpr h, fun b _ pair => ?_⟩
        simp only [Prod.mk.injEq] at pair
        exact here pair.2

theorem due_live {s : Slot} {keep at_ : Int} (h : due s keep = some at_) :
    ∃ j, s.journal = some j ∧ j.failed = false := by
  cases hj : s.journal with
  | none => simp [due, hj] at h
  | some j =>
    have h' : maintenanceDue j keep = some at_ := by simpa [due, hj] using h
    exact ⟨j, rfl, due_needs_live h'⟩

theorem reschedule_live {st : Store} (live : Live st) (d : Nat) (keep : Int) : Live (reschedule st d keep) := by
  intro e at_ h
  by_cases here : e = d
  · rw [here] at h ⊢
    rw [reschedule_deadline] at h
    obtain ⟨j, hj, ok⟩ := due_live h
    refine ⟨j, ?_, ok⟩
    unfold reschedule
    by_cases same : (st.slots d).deadline = due (st.slots d) keep
    · rw [if_pos same]
      exact hj
    · rw [if_neg same]
      simp [update_same, hj]
  · rw [reschedule_other st keep here] at h ⊢
    exact live e at_ h

/-- Two entries of one digest carry the same deadline. -/
theorem one_deadline_per_journal {st : Store} (sync : Sync st) {a b : Int} {d : Nat}
    (ha : (a, d) ∈ st.deadlines) (hb : (b, d) ∈ st.deadlines) : a = b := by
  have h1 := (sync a d).mp ha
  rw [(sync b d).mp hb] at h1
  exact (Option.some.inj h1).symm

/-- After any schedule change the open journal's only entry is its next due
key or compaction time. -/
theorem rescheduled_entry {st : Store} (sync : Sync st) (d : Nat) (keep at_ : Int) :
    (at_, d) ∈ (reschedule st d keep).deadlines ↔ due (st.slots d) keep = some at_ := by
  rw [reschedule_sync sync d keep at_ d, reschedule_deadline]

/-! ## A maintenance turn -/

/-- `OwnerJournal::maintain` reduced to one persisted step: success syncs
every in-memory change, failure latches the journal. -/
def work (persists : Bool) (j : Journal) : Journal :=
  if persists = true then { j with dirty := false } else { j with failed := true }

def earliest : List (Int × Nat) → Option (Int × Nat)
  | [] => none
  | e :: rest =>
    match earliest rest with
    | some f => if f.1 < e.1 then some f else some e
    | none => some e

theorem earliest_some_of_cons (x : Int × Nat) (rest : List (Int × Nat)) : ∃ e, earliest (x :: rest) = some e := by
  cases hr : earliest rest with
  | none => exact ⟨x, by simp only [earliest, hr]⟩
  | some f =>
    by_cases lt : f.1 < x.1
    · exact ⟨f, by simp only [earliest, hr, if_pos lt]⟩
    · exact ⟨x, by simp only [earliest, hr, if_neg lt]⟩

theorem earliest_mem : ∀ {l : List (Int × Nat)} {e : Int × Nat}, earliest l = some e → e ∈ l
  | [], e, h => by simp [earliest] at h
  | x :: rest, e, h => by
    cases hr : earliest rest with
    | none =>
      simp only [earliest, hr] at h
      cases h
      exact List.mem_cons.mpr (Or.inl rfl)
    | some f =>
      simp only [earliest, hr] at h
      by_cases lt : f.1 < x.1
      · rw [if_pos lt] at h
        cases h
        exact List.mem_cons.mpr (Or.inr (earliest_mem hr))
      · rw [if_neg lt] at h
        cases h
        exact List.mem_cons.mpr (Or.inl rfl)

theorem earliest_le : ∀ {l : List (Int × Nat)} {e : Int × Nat}, earliest l = some e → ∀ x ∈ l, e.1 ≤ x.1
  | [], e, h => by simp [earliest] at h
  | y :: rest, e, h => by
    intro x m
    cases hr : earliest rest with
    | none =>
      simp only [earliest, hr] at h
      cases h
      rcases List.mem_cons.mp m with same | later
      · rw [same]; exact Int.le_refl _
      · cases rest with
        | nil => cases later
        | cons z zs =>
          obtain ⟨f, hf⟩ := earliest_some_of_cons z zs
          rw [hf] at hr
          cases hr
    | some f =>
      have below := earliest_le hr
      simp only [earliest, hr] at h
      by_cases lt : f.1 < y.1
      · rw [if_pos lt] at h
        cases h
        rcases List.mem_cons.mp m with same | later
        · rw [same]; exact Int.le_of_lt lt
        · exact below x later
      · rw [if_neg lt] at h
        cases h
        rcases List.mem_cons.mp m with same | later
        · rw [same]; exact Int.le_refl _
        · exact Int.le_trans (Int.not_lt.mp lt) (below x later)

def pop (l : List (Int × Nat)) (e : Int × Nat) : List (Int × Nat) := l.filter (fun x => decide (x ≠ e))

inductive Outcome where
  | idle
  | skipped (st : Store)
  | ran (st : Store) (d : Nat)

/-- One iteration of the `maintain` loop. -/
def step (st : Store) (now : Int) (keep : Nat → Int) (persists : Nat → Bool) : Outcome :=
  match earliest st.deadlines with
  | none => .idle
  | some e =>
    if e.1 ≤ now then
      if (st.slots e.2).deadline = some e.1 then
        match (st.slots e.2).journal with
        | some j =>
          .ran (reschedule ⟨update st.slots e.2 ⟨some (work (persists e.2) j), none⟩, pop st.deadlines e⟩ e.2
            (keep e.2)) e.2
        | none => .skipped ⟨st.slots, pop st.deadlines e⟩
      else .skipped ⟨st.slots, pop st.deadlines e⟩
    else .idle

/-- A `maintain` turn of at most `batch` iterations; the second component
lists the journals it maintained. -/
def turn (st : Store) (now : Int) (keep : Nat → Int) (persists : Nat → Bool) : Nat → Store × List Nat
  | 0 => (st, [])
  | n + 1 =>
    match step st now keep persists with
    | .idle => (st, [])
    | .skipped st' => turn st' now keep persists n
    | .ran st' d => ((turn st' now keep persists n).1, d :: (turn st' now keep persists n).2)

/-- A turn maintains at most `batch` journals. -/
theorem turn_is_bounded (st : Store) (now : Int) (keep : Nat → Int) (persists : Nat → Bool) :
    ∀ batch, (turn st now keep persists batch).2.length ≤ batch := by
  intro batch
  induction batch generalizing st with
  | zero => simp [turn]
  | succ n ih =>
    simp only [turn]
    cases hs : step st now keep persists with
    | idle => simp
    | skipped st' => exact Nat.le_trans (ih st') (Nat.le_succ n)
    | ran st' d =>
      simp only [List.length_cons]
      exact Nat.succ_le_succ (ih st')

/-- Every maintained journal was scheduled, open and due. -/
theorem ran_only_due {st st' : Store} {now : Int} {keep : Nat → Int} {persists : Nat → Bool} {d : Nat}
    (h : step st now keep persists = .ran st' d) :
    ∃ at_ j, (st.slots d).deadline = some at_ ∧ at_ ≤ now ∧ (st.slots d).journal = some j ∧
      (at_, d) ∈ st.deadlines := by
  cases he : earliest st.deadlines with
  | none => simp [step, he] at h
  | some e =>
    simp only [step, he] at h
    by_cases dueNow : e.1 ≤ now
    · rw [if_pos dueNow] at h
      by_cases sched : (st.slots e.2).deadline = some e.1
      · rw [if_pos sched] at h
        cases hj : (st.slots e.2).journal with
        | none => simp [hj] at h
        | some j =>
          simp only [hj] at h
          cases h
          exact ⟨e.1, j, sched, dueNow, hj, earliest_mem he⟩
      · rw [if_neg sched] at h
        cases h
    · rw [if_neg dueNow] at h
      cases h

/-- The loop stops only when no scheduled journal is due. -/
theorem idle_means_nothing_due {st : Store} {now : Int} {keep : Nat → Int} {persists : Nat → Bool}
    (h : step st now keep persists = .idle) : ∀ x ∈ st.deadlines, now < x.1 := by
  intro x m
  cases he : earliest st.deadlines with
  | none =>
    cases l : st.deadlines with
    | nil => rw [l] at m; cases m
    | cons y ys =>
      obtain ⟨f, hf⟩ := earliest_some_of_cons y ys
      rw [l, hf] at he
      cases he
  | some e =>
    simp only [step, he] at h
    by_cases dueNow : e.1 ≤ now
    · rw [if_pos dueNow] at h
      by_cases sched : (st.slots e.2).deadline = some e.1
      · rw [if_pos sched] at h
        cases hj : (st.slots e.2).journal with
        | none => simp [hj] at h
        | some j => simp [hj] at h
      · rw [if_neg sched] at h
        cases h
    · exact Int.lt_of_lt_of_le (Int.not_le.mp dueNow) (earliest_le he x m)

/-- Under the schedule invariants the loop never meets a stale entry or an
unopened journal, so `expect("scheduled journal")` cannot fire. -/
theorem never_skips {st st' : Store} {now : Int} {keep : Nat → Int} {persists : Nat → Bool}
    (sync : Sync st) (live : Live st) : step st now keep persists ≠ .skipped st' := by
  intro h
  cases he : earliest st.deadlines with
  | none => simp [step, he] at h
  | some e =>
    simp only [step, he] at h
    have sched : (st.slots e.2).deadline = some e.1 := (sync e.1 e.2).mp (earliest_mem he)
    by_cases dueNow : e.1 ≤ now
    · rw [if_pos dueNow, if_pos sched] at h
      obtain ⟨j, hj, _⟩ := live e.2 e.1 sched
      simp [hj] at h
    · rw [if_neg dueNow] at h
      cases h

/-- Clearing the popped entry and the slot's deadline keeps the invariants. -/
theorem clear_sync {st : Store} (sync : Sync st) {a : Int} {b : Nat} (sched : (st.slots b).deadline = some a)
    (j : Journal) : Sync ⟨update st.slots b ⟨some j, none⟩, pop st.deadlines (a, b)⟩ := by
  intro at_ d
  show (at_, d) ∈ st.deadlines.filter (fun x => decide (x ≠ (a, b))) ↔
    (update st.slots b ⟨some j, none⟩ d).deadline = some at_
  rw [List.mem_filter]
  by_cases here : d = b
  · rw [here, update_same]
    constructor
    · intro h
      obtain ⟨m, other⟩ := h
      have eq : at_ = a := Option.some.inj (((sync at_ b).mp m).symm.trans sched)
      exact False.elim ((of_decide_eq_true other) (by rw [eq]))
    · intro h
      simp at h
  · rw [update_other _ _ here]
    constructor
    · intro h
      exact (sync at_ d).mp h.1
    · intro h
      refine ⟨(sync at_ d).mpr h, decide_eq_true ?_⟩
      intro pair
      exact here (congrArg Prod.snd pair)

theorem clear_live {st : Store} (live : Live st) (d : Nat) (j : Journal) (l : List (Int × Nat)) :
    Live ⟨update st.slots d ⟨some j, none⟩, l⟩ := by
  intro e at_ h
  have h' : (update st.slots d ⟨some j, none⟩ e).deadline = some at_ := h
  by_cases here : e = d
  · subst here
    rw [update_same] at h'
    simp at h'
  · show ∃ k, (update st.slots d ⟨some j, none⟩ e).journal = some k ∧ k.failed = false
    rw [update_other _ _ here] at h' ⊢
    exact live e at_ h'

/-- A maintenance iteration preserves both invariants. -/
theorem step_keeps_invariants {st st' : Store} {now : Int} {keep : Nat → Int} {persists : Nat → Bool} {d : Nat}
    (sync : Sync st) (live : Live st) (h : step st now keep persists = .ran st' d) : Sync st' ∧ Live st' := by
  cases he : earliest st.deadlines with
  | none => simp [step, he] at h
  | some e =>
    simp only [step, he] at h
    by_cases dueNow : e.1 ≤ now
    · rw [if_pos dueNow] at h
      by_cases sched : (st.slots e.2).deadline = some e.1
      · rw [if_pos sched] at h
        cases hj : (st.slots e.2).journal with
        | none => simp [hj] at h
        | some j =>
          simp only [hj] at h
          cases h
          exact ⟨reschedule_sync (clear_sync sync sched _) _ _,
            reschedule_live (clear_live live e.2 (work (persists e.2) j) _) _ _⟩
      · rw [if_neg sched] at h
        cases h
    · rw [if_neg dueNow] at h
      cases h

/-- A maintained journal either synced every change or latched its failure
and dropped out of the schedule. -/
theorem work_is_durable_or_fenced (persists : Bool) (j : Journal) :
    ((work persists j).dirty = false ∧ (work persists j).failed = j.failed) ∨
      ((work persists j).failed = true ∧ ∀ keep, maintenanceDue (work persists j) keep = none) := by
  cases persists with
  | true => exact Or.inl ⟨by simp [work], by simp [work]⟩
  | false => exact Or.inr ⟨by simp [work], fun keep => by simp [work, maintenanceDue]⟩

/-! ## Reopening after a failure -/

/-- `OwnerJournal::open`: replay and sync the valid prefix, unfailed. -/
def reopen (j : Journal) : Journal := { j with failed := false, dirty := false }

/-- `with_journal`'s choice of journal: drop a failed one and reopen. -/
def acquire (s : Slot) (fresh : Journal) : Journal :=
  match s.journal with
  | some j => if j.failed = true then fresh else j
  | none => fresh

/-- A mutation acknowledges only through a writable journal whose record
synced (`writable` then `persist_with`). -/
def mutate (persists : Bool) (j : Journal) : Journal × Bool :=
  if j.failed = true then (j, false)
  else if persists = true then ({ j with dirty := false }, true) else ({ j with failed := true }, false)

theorem ack_needs_writable {persists : Bool} {j : Journal} (h : (mutate persists j).2 = true) :
    j.failed = false ∧ persists = true ∧ (mutate persists j).1.dirty = false := by
  cases hf : j.failed with
  | true => simp [mutate, hf] at h
  | false =>
    cases hp : persists with
    | false => simp [mutate, hf, hp] at h
    | true => exact ⟨rfl, rfl, by simp [mutate, hf]⟩

/-- After a write failure, the next mutation runs on the reopened journal
and can acknowledge once its record syncs. -/
theorem failure_reopens {s : Slot} {j : Journal} (failed : s.journal = some j) (dead : j.failed = true)
    (fresh : Journal) : acquire s (reopen fresh) = reopen fresh ∧
      (mutate true (acquire s (reopen fresh))).2 = true := by
  have chosen : acquire s (reopen fresh) = reopen fresh := by simp [acquire, failed, dead]
  refine ⟨chosen, ?_⟩
  rw [chosen]
  simp [mutate, reopen]

/-- An acknowledgement never comes through a failed descriptor. -/
theorem no_ack_through_failure {persists : Bool} {j : Journal} (dead : j.failed = true) :
    (mutate persists j).2 = false := by
  simp [mutate, dead]

/-! ## Locks -/

inductive Lock where
  | journals
  | slot
  | deadlines
  | dispatch
  | ownerFile
  | segmentWal
  deriving DecidableEq, Repr

/-- `maintain`: the deadline map, the journal table, then the slot, with the
deadline map retaken inside the slot for `reschedule`; the journal's own
file lock is held by the open handle. -/
def maintainLocks : List Lock := [.deadlines, .journals, .slot, .deadlines, .dispatch, .ownerFile]

/-- `with_journal` around a source mutation. -/
def mutationLocks : List Lock := [.journals, .slot, .ownerFile, .dispatch, .deadlines]

/-- Owner maintenance never takes the segment WAL lock, so it runs apart
from the segment WAL worker. -/
theorem maintenance_avoids_segment_wal : Lock.segmentWal ∉ maintainLocks := by decide

theorem mutation_avoids_segment_wal : Lock.segmentWal ∉ mutationLocks := by decide

/-- Both a maintenance turn and a source mutation reschedule under the
stream's slot lock, which serializes them. -/
theorem schedule_changes_hold_the_slot : Lock.slot ∈ maintainLocks ∧ Lock.slot ∈ mutationLocks := by decide

/-! ## Mutation controls -/

section Controls

def liveKey : Journal := ⟨false, false, false, some 50, none, none⟩

/-- Remove the deadline when a live key remains: ignore retention. -/
def dueWithoutRetention (j : Journal) (keep : Int) : Option Int :=
  if j.failed = true then none else if j.compactionDue = true then some MIN else minOpt [j.expiry.map (fun t => max t keep), j.recordAt]

/-- Reclaim before retention: prune regardless of `keep_until`. -/
def mayReclaimAlways (_keep _now : Int) : Bool := true

/-- Run compaction on the segment WAL worker. -/
def maintainOnWalWorker : List Lock := .segmentWal :: maintainLocks

/-- Acknowledge through a failed journal descriptor: keep the failed handle
and skip `writable`. -/
def mutateUnchecked (persists : Bool) (j : Journal) : Journal × Bool := (j, persists)

def acquireKeep (s : Slot) (fresh : Journal) : Journal :=
  match s.journal with
  | some j => j
  | none => fresh

theorem control_live_key :
    maintenanceDue liveKey 0 = some 50 ∧ dueWithoutRetention liveKey 0 = none := by
  decide

theorem control_reclaim_early :
    mayReclaim (retainUntil true (some 0) 100) 50 = false ∧ mayReclaimAlways (retainUntil true (some 0) 100) 50 = true := by
  decide

theorem control_wal_worker :
    Lock.segmentWal ∉ maintainLocks ∧ Lock.segmentWal ∈ maintainOnWalWorker := by
  decide

theorem control_failed_descriptor :
    (mutate true (acquire ⟨some { liveKey with failed := true }, none⟩ (reopen liveKey))).1.failed = false ∧
      (mutateUnchecked true (acquireKeep ⟨some { liveKey with failed := true }, none⟩ liveKey)).2 = true ∧
      (acquireKeep ⟨some { liveKey with failed := true }, none⟩ liveKey).failed = true := by
  decide

end Controls

end Logkeeper.Feed.OwnerMaintenance
