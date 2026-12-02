import Std

namespace Logkeeper.Kernel.Durable.Gate

set_option warningAsError true

/-- Positions use a single ordered coordinate. The shell uses the equivalent ordered
    pair of segment sequence and end offset. -/
abbrev Cover := Nat

structure Held (Reply : Type) where
  reply : Reply
  cover : Cover
  deriving Repr, DecidableEq

inductive Phase where
  | idle
  | writing (ending : Cover)
  | syncing (ending : Cover)
  | renaming (ending : Cover)
  | publishing (ending : Cover)
  deriving Repr, DecidableEq

structure State (Reply : Type) where
  written : Cover
  synced : Cover
  pending : Option Cover
  published : Cover
  held : List (Held Reply)
  phase : Phase
  halted : Bool
  deriving Repr, DecidableEq

inductive Event (Reply : Type) where
  | planned (ending : Cover) (held : List (Held Reply))
  | written (ending : Cover)
  | synced (ending : Cover)
  | renamed (ending : Cover)
  | published (ending : Cover)
  | failed
  deriving Repr, DecidableEq

inductive Effect (Reply : Type) where
  | write (ending : Cover)
  | sync (ending : Cover)
  | rename (ending : Cover)
  | syncDirectory (ending : Cover)
  | release (replies : List (Held Reply))
  | stop
  deriving Repr, DecidableEq

def recovered (published : Cover) : State Reply :=
  ⟨published, published, none, published, [], .idle, false⟩

/-- The order on physical positions used by `cover_published` in Rust. -/
def coverPublished (sequence ending publishedSequence publishedEnd : Nat) : Bool :=
  sequence < publishedSequence ∨ (sequence = publishedSequence ∧ ending ≤ publishedEnd)

def gateHalt (halted failed : Bool) : Bool := halted || failed

def mayRelease (cover published : Cover) : Bool := cover ≤ published

/-- The gate's linear coordinate preserves physical lexicographic order. -/
theorem physical_cover_order (sequence ending publishedSequence publishedEnd : Nat)
    (endBound : ending < 2 ^ 64) (publishedBound : publishedEnd < 2 ^ 64) :
    coverPublished sequence ending publishedSequence publishedEnd =
      mayRelease (sequence * 2 ^ 64 + ending) (publishedSequence * 2 ^ 64 + publishedEnd) := by
  have precedes (earlier later low high : Nat) (ordered : earlier < later) (bound : low < 2 ^ 64) :
      earlier * 2 ^ 64 + low < later * 2 ^ 64 + high := calc
    earlier * 2 ^ 64 + low < (earlier + 1) * 2 ^ 64 := by
      rw [Nat.add_mul, Nat.one_mul]
      exact Nat.add_lt_add_left bound _
    _ ≤ later * 2 ^ 64 := Nat.mul_le_mul_right _ (Nat.succ_le_of_lt ordered)
    _ ≤ later * 2 ^ 64 + high := Nat.le_add_right _ _
  apply Bool.eq_iff_iff.mpr
  simp only [coverPublished, mayRelease, decide_eq_true_eq]
  constructor
  · rintro (earlier | ⟨rfl, fits⟩)
    · exact Nat.le_of_lt (precedes _ _ _ _ earlier endBound)
    · exact Nat.add_le_add_left fits _
  · intro order
    rcases Nat.lt_trichotomy sequence publishedSequence with earlier | rfl | later
    · exact Or.inl earlier
    · exact Or.inr ⟨rfl, Nat.le_of_add_le_add_left order⟩
    · exact (Nat.not_le_of_lt (precedes _ _ _ _ later publishedBound) order).elim

private def stop (s : State Reply) : State Reply × List (Effect Reply) :=
  ({ s with halted := gateHalt s.halted true, held := [] }, [.stop])

/-- A publication releases its whole group. An inconsistent group fails closed. -/
def releaseCovered (s : State Reply) : State Reply × List (Effect Reply) :=
  if s.held.all (fun reply => mayRelease reply.cover s.published) then
    ({ s with held := [] }, if s.held.isEmpty then [] else [.release s.held])
  else stop s

@[simp] private theorem release_published (s : State Reply) :
    (releaseCovered s).1.published = s.published := by
  unfold releaseCovered
  split <;> rfl

@[simp] private theorem release_pending (s : State Reply) :
    (releaseCovered s).1.pending = s.pending := by
  unfold releaseCovered
  split <;> rfl

@[simp] private theorem release_written (s : State Reply) :
    (releaseCovered s).1.written = s.written := by
  unfold releaseCovered
  split <;> rfl

@[simp] private theorem release_synced (s : State Reply) :
    (releaseCovered s).1.synced = s.synced := by
  unfold releaseCovered
  split <;> rfl

@[simp] private theorem release_held (s : State Reply) : (releaseCovered s).1.held = [] := by
  unfold releaseCovered
  split <;> rfl

private def advanceRunning (s : State Reply) : Event Reply → State Reply × List (Effect Reply)
  | .planned ending held =>
      if s.phase = .idle ∧ s.written = s.published ∧ s.published ≤ ending ∧
          held.all (fun h => mayRelease h.cover ending) = true then
        let next := { s with held := held }
        if ending = s.published then releaseCovered next
        else ({ next with phase := .writing ending }, [.write ending])
      else stop s
  | .written ending =>
      if s.phase = .writing ending ∧ s.written ≤ ending then
        ({ s with written := ending, phase := .syncing ending }, [.sync ending])
      else stop s
  | .synced ending =>
      if s.phase = .syncing ending ∧ s.synced ≤ ending ∧ ending = s.written then
        ({ s with synced := ending, phase := .renaming ending }, [.rename ending])
      else stop s
  | .renamed ending =>
      if s.phase = .renaming ending ∧ s.published ≤ ending ∧ ending = s.synced then
        ({ s with pending := some ending, phase := .publishing ending }, [.syncDirectory ending])
      else stop s
  | .published ending =>
      if s.phase = .publishing ending ∧ s.pending = some ending then
        releaseCovered { s with published := ending, pending := none, phase := .idle }
      else stop s
  | .failed => stop s

def advance (s : State Reply) (event : Event Reply) : State Reply × List (Effect Reply) :=
  if s.halted then (s, []) else advanceRunning s event

structure Ordered (s : State Reply) : Prop where
  published : s.published ≤ s.pending.getD s.published
  pending : s.pending.getD s.published ≤ s.synced
  synced : s.synced ≤ s.written

inductive Reachable : State Reply → Prop where
  | recovered (published : Cover) : Reachable (recovered published)
  | step {s} : Reachable s → (event : Event Reply) → Reachable (advance s event).1

private theorem releaseCovered_replies {s : State Reply} {replies : List (Held Reply)}
    (released : Effect.release replies ∈ (releaseCovered s).2) {reply : Held Reply}
    (member : reply ∈ replies) : reply ∈ s.held ∧ reply.cover ≤ s.published := by
  unfold releaseCovered at released
  split at released
  · rename_i allCovered
    split at released
    · simp at released
    · simp only [List.mem_singleton, Effect.release.injEq] at released
      subst replies
      exact ⟨member, by simpa [mayRelease] using List.all_eq_true.mp allCovered reply member⟩
  · simp [stop] at released

/-- DU1. Release effects contain only replies covered by the resulting published end. -/
theorem release_requires_published_cover {s : State Reply} {event : Event Reply}
    {replies : List (Held Reply)} (released : Effect.release replies ∈ (advance s event).2)
    {reply : Held Reply} (member : reply ∈ replies) :
    reply.cover ≤ (advance s event).1.published := by
  unfold advance at released ⊢
  split at released
  · simp at released
  · rename_i running
    rw [ite_eq_right running]
    cases event <;> simp only [advanceRunning] at released ⊢
    case planned ending holds =>
      split at released
      · rename_i good
        rw [ite_eq_left good]
        split at released
        · rename_i readOnly
          rw [ite_eq_left readOnly]
          simpa using (releaseCovered_replies released member).2
        · simp at released
      · simp [stop] at released
    case published ending =>
      split at released
      · rename_i good
        rw [ite_eq_left good]
        simpa using (releaseCovered_replies released member).2
      · simp [stop] at released
    all_goals first | (split at released <;> simp [stop] at released) | simp [stop] at released

private theorem advance_ordered {s : State Reply} (ordered : Ordered s) (event : Event Reply) :
    Ordered (advance s event).1 := by
  unfold advance
  split
  · exact ordered
  cases event <;> simp only [advanceRunning]
  case planned ending holds =>
    split
    · split <;> exact ⟨by simpa using ordered.published, by simpa using ordered.pending, by simpa using ordered.synced⟩
    · exact ⟨ordered.published, ordered.pending, ordered.synced⟩
  case written ending =>
    split
    · rename_i good
      exact ⟨ordered.published, ordered.pending, Nat.le_trans ordered.synced good.2⟩
    · exact ⟨ordered.published, ordered.pending, ordered.synced⟩
  case synced ending =>
    split
    · rename_i good
      exact ⟨ordered.published, Nat.le_trans ordered.pending good.2.1, Nat.le_of_eq good.2.2⟩
    · exact ⟨ordered.published, ordered.pending, ordered.synced⟩
  case renamed ending =>
    split
    · rename_i good
      exact ⟨good.2.1, Nat.le_of_eq good.2.2, ordered.synced⟩
    · exact ⟨ordered.published, ordered.pending, ordered.synced⟩
  case published ending =>
    split
    · rename_i good
      exact ⟨by simp, by simpa [good.2] using ordered.pending, by simpa using ordered.synced⟩
    · exact ⟨ordered.published, ordered.pending, ordered.synced⟩
  case failed => exact ⟨ordered.published, ordered.pending, ordered.synced⟩

/-- DU2. Directory publication is bounded by the renamed marker, file sync and write. -/
theorem positions_ordered {s : State Reply} (reach : Reachable s) : Ordered s := by
  induction reach with
  | recovered => exact ⟨Nat.le_refl _, Nat.le_refl _, Nat.le_refl _⟩
  | step _ event ih => exact advance_ordered ih event

theorem positions_monotone {s : State Reply} (ordered : Ordered s) (event : Event Reply) :
    s.published ≤ (advance s event).1.published ∧ s.synced ≤ (advance s event).1.synced ∧
    s.written ≤ (advance s event).1.written := by
  unfold advance
  split
  · exact ⟨Nat.le_refl _, Nat.le_refl _, Nat.le_refl _⟩
  cases event <;> simp only [advanceRunning]
  case planned => split <;> first | (split <;> simp) | exact ⟨Nat.le_refl _, Nat.le_refl _, Nat.le_refl _⟩
  case written => split <;> rename_i good <;> simp [good, stop]
  case synced => split <;> rename_i good <;> simp [good, ordered.synced, stop]
  case renamed => split <;> exact ⟨Nat.le_refl _, Nat.le_refl _, Nat.le_refl _⟩
  case published =>
    split
    · rename_i good
      exact ⟨by simpa [good.2] using ordered.published, by simp, by simp⟩
    · exact ⟨Nat.le_refl _, Nat.le_refl _, Nat.le_refl _⟩
  case failed => exact ⟨Nat.le_refl _, Nat.le_refl _, Nat.le_refl _⟩

theorem pending_monotone {s : State Reply} (ordered : Ordered s) (event : Event Reply) :
    let next := (advance s event).1
    s.pending.getD s.published ≤ next.pending.getD next.published := by
  unfold advance
  split
  · exact Nat.le_refl _
  cases event <;> simp only [advanceRunning]
  case planned =>
    split
    · split <;> simp
    · exact Nat.le_refl _
  case renamed =>
    split
    · rename_i valid
      simpa [valid.2.2] using ordered.pending
    · exact Nat.le_refl _
  case published =>
    split
    · rename_i valid
      simp [valid.2]
    · exact Nat.le_refl _
  case failed => exact Nat.le_refl _
  all_goals split <;> exact Nat.le_refl _

def Event.newlyHeld : Event Reply → List (Held Reply)
  | .planned _ held => held
  | _ => []

def Event.completedWrite : Event Reply → Nat
  | .written ending => ending
  | _ => 0

theorem held_origin (s : State Reply) (event : Event Reply) {h : Held Reply}
    (held : h ∈ (advance s event).1.held) : h ∈ s.held ++ event.newlyHeld := by
  unfold advance at held
  split at held
  · exact List.mem_append_left _ held
  cases event <;> simp only [advanceRunning, Event.newlyHeld, List.append_nil] at held ⊢
  case planned =>
    split at held
    · split at held
      · simp at held
      · exact List.mem_append_right _ held
    · simp [stop] at held
  case published => split at held <;> simp [stop] at held
  case failed => simp [stop] at held
  all_goals split at held <;> first | exact held | simp [stop] at held

theorem released_origin (s : State Reply) (event : Event Reply) {replies : List (Held Reply)}
    (released : Effect.release replies ∈ (advance s event).2) {h : Held Reply}
    (member : h ∈ replies) : h ∈ s.held ++ event.newlyHeld := by
  unfold advance at released
  split at released
  · simp at released
  cases event <;> simp only [advanceRunning, Event.newlyHeld, List.append_nil] at released ⊢
  case planned =>
    split at released
    · split at released
      · exact List.mem_append_right _ (releaseCovered_replies released member).1
      · simp at released
    · simp [stop] at released
  case published =>
    split at released
    · exact (releaseCovered_replies released member).1
    · simp [stop] at released
  all_goals first | (split at released <;> simp [stop] at released) | simp [stop] at released

theorem planned_keeps_positions (s : State Reply) (ending : Cover) (holds : List (Held Reply)) :
    (advance s (.planned ending holds)).1.published = s.published ∧
      (advance s (.planned ending holds)).1.written = s.written := by
  unfold advance
  split
  · exact ⟨rfl, rfl⟩
  simp only [advanceRunning]
  split
  · split <;> simp
  · exact ⟨rfl, rfl⟩

theorem written_bound (s : State Reply) (event : Event Reply) {bound : Nat}
    (prior : s.written ≤ bound) (eventBound : event.completedWrite ≤ bound) :
    (advance s event).1.written ≤ bound := by
  unfold advance
  split
  · exact prior
  cases event <;> simp only [advanceRunning]
  case planned => split <;> first | (split <;> simpa only [release_written] using prior) | exact prior
  case written => split <;> first | exact eventBound | exact prior
  case failed => exact prior
  all_goals split <;> first | exact prior | simpa only [release_written] using prior

theorem held_keeps_published (s : State Reply) (event : Event Reply) {h : Held Reply}
    (held : h ∈ (advance s event).1.held) : (advance s event).1.published = s.published := by
  cases event with
  | planned ending holds => exact (planned_keeps_positions s ending holds).1
  | published ending =>
    by_cases stopped : s.halted = true
    · simp [advance, stopped]
    · rw [advance, ite_eq_right stopped] at held
      simp only [advanceRunning] at held
      split at held <;> simp [stop] at held
  | written ending => unfold advance; split <;> first | rfl | (simp only [advanceRunning]; split <;> rfl)
  | synced ending => unfold advance; split <;> first | rfl | (simp only [advanceRunning]; split <;> rfl)
  | renamed ending => unfold advance; split <;> first | rfl | (simp only [advanceRunning]; split <;> rfl)
  | failed => unfold advance; split <;> rfl

/-- Observations of the current committed image need no segment write. They
    still use the same release effect and published-cover check. -/
theorem read_only_release (s : State Reply) (reply : Reply) (running : s.halted = false)
    (idle : s.phase = .idle) (frontier : s.written = s.published) :
    (advance s (.planned s.published [⟨reply, s.published⟩])).2 =
      [.release [⟨reply, s.published⟩]] := by
  simp [advance, advanceRunning, running, idle, frontier, releaseCovered, mayRelease]

/-- DU3. Even a delayed success callback does nothing after an error. -/
theorem halt_is_absorbing (s : State Reply) (event : Event Reply) (halted : s.halted = true) :
    advance s event = (s, []) := by
  simp [advance, halted]

end Logkeeper.Kernel.Durable.Gate
