import Logkeeper.Feed.ApplyFence

namespace Logkeeper.Feed.SourceLease

/-! LKVIEW-LEASE: incarnation leases fence source numbering.

A projection of `LeaseDirectory` in `proto/src/directory/view_lease.rs`, of the join
and removal checks of `ViewFollower::verify_membership` in
`proto/src/directory/view_chain.rs`, of `SourceLeases::{install,current}` in
`keeper/src/store/source_lease.rs`, and of `StreamWal::{stage,
advance_floor,prepare_backfill,replay}` in `keeper/src/store/source_wal.rs`.

A directory record is keyed by scope, keeper and incarnation; its lease
carries the store generation. Signatures are reduced to the keeper that
signed: `StoredLease::verifies` checks the source keeper's signature on the
lease and, for a drain fence, on the drain payload. Every write is a
`put_if` conditioned on the tag the writer read, so an operation lands only
when the record it read is still current. No successful write leaves the
record unchanged (a renewal strictly raises `renewed_ms`, a fence sets the
irreversible fence time), so a matching tag is a matching record. Times are
milliseconds; the `saturating_*` arithmetic does not saturate in the model.

The control that omits the drift and flap window (`control_omit_window`) is
killed by the fence-time obligation (`fence_respects_the_window`: every valid
absence fence lies at or after `removal_ms`), not by the safety theorem
`fenced_source_cannot_assign`, which takes the window as a hypothesis. That
split is deliberate (coordinator ruling on LKVIEW-LEASE, 2026-12-07): the
mutant changes the directory write, so the directory obligation catches it. -/

structure Lease where
  keeper : Nat
  incarnation : Nat
  generation : Nat
  renewed : Nat
  ttl : Nat
  drift : Nat
  deriving DecidableEq, Repr

def Lease.deadline (l : Lease) : Nat := l.renewed + l.ttl

/-- `removal_ms`: deadline, drift and three TTLs. -/
def Lease.removal (l : Lease) : Nat := l.deadline + l.drift + 3 * l.ttl

/-- `assigns_at`. -/
def Lease.assignsAt (l : Lease) (now : Nat) : Bool := decide (now + l.drift < l.deadline)

structure Record where
  lease : Lease
  fenced : Option Nat
  /-- The keeper whose signature seals a completed drain. -/
  drain : Option Nat
  deriving DecidableEq, Repr

/-- `StoredLease::verifies`. A record that fails it is never loaded. -/
def Record.valid (r : Record) : Bool :=
  match r.fenced, r.drain with
  | none, _ => true
  | some t, none => decide (r.lease.removal ≤ t)
  | some t, some signer => decide (r.lease.renewed ≤ t) && decide (signer = r.lease.keeper)

def valid : Option Record → Bool
  | none => true
  | some r => r.valid

/-! ## Directory operations -/

/-- The renewal checks of `LeaseDirectory::renew` against a loaded record:
not fenced, the same store generation, TTL and drift, a strictly later
renewal, and still inside the previous lease's removal window. -/
def renewable (r : Record) (l : Lease) : Bool :=
  r.fenced.isNone && decide (r.lease.keeper = l.keeper) && decide (r.lease.incarnation = l.incarnation) &&
    decide (r.lease.generation = l.generation) && decide (r.lease.ttl = l.ttl) &&
    decide (r.lease.drift = l.drift) && decide (r.lease.renewed < l.renewed) &&
    decide (l.renewed < r.lease.removal)

/-- `renew` signed by `signer`. -/
def renew (signer : Nat) (l : Lease) : Option Record → Option Record
  | none => if signer = l.keeper then some ⟨l, none, none⟩ else none
  | some r => if signer = l.keeper ∧ renewable r l = true then some ⟨l, none, none⟩ else some r

/-- `fence_expired` at the fencer's wall time `now`. -/
def fenceExpired (now : Nat) : Option Record → Option Record
  | none => none
  | some r => if r.fenced = none ∧ r.lease.removal ≤ now then some ⟨r.lease, some now, none⟩ else some r

/-- `complete_drain` signed by `signer`. -/
def completeDrain (signer now : Nat) : Option Record → Option Record
  | none => none
  | some r =>
    if signer = r.lease.keeper ∧ r.fenced = none ∧ r.lease.renewed ≤ now then some ⟨r.lease, some now, some signer⟩
    else some r

inductive Op where
  | renew (signer : Nat) (l : Lease)
  | fence (now : Nat)
  | drain (signer now : Nat)

def Op.apply : Op → Option Record → Option Record
  | .renew signer l => Logkeeper.Feed.SourceLease.renew signer l
  | .fence now => fenceExpired now
  | .drain signer now => completeDrain signer now

/-- `put_if(Matches(tag))`: an operation computed from the record it read
lands only if that record is still current. -/
def cas (current seen : Option Record) (op : Op) : Option Record :=
  if seen = current then op.apply seen else current

/-- Renewal and fencing compete on one conditional write: a fence computed
from a record that a renewal has since replaced does not land. -/
theorem stale_fence_loses {current seen : Option Record} {now : Nat} (replaced : seen ≠ current) :
    cas current seen (.fence now) = current := by
  unfold cas
  exact if_neg replaced

theorem stale_renewal_loses {current seen : Option Record} {signer : Nat} {l : Lease} (replaced : seen ≠ current) :
    cas current seen (.renew signer l) = current := by
  unfold cas
  exact if_neg replaced

/-- Every operation keeps the record loadable. -/
theorem apply_valid {r : Option Record} (ok : valid r = true) (op : Op) : valid (op.apply r) = true := by
  cases op with
  | renew signer l =>
    cases r with
    | none =>
      show valid (if signer = l.keeper then some ⟨l, none, none⟩ else none) = true
      by_cases mine : signer = l.keeper
      · rewrite [if_pos mine]; rfl
      · rewrite [if_neg mine]; rfl
    | some r =>
      show valid (if signer = l.keeper ∧ renewable r l = true then some ⟨l, none, none⟩ else some r) = true
      by_cases accepted : signer = l.keeper ∧ renewable r l = true
      · rewrite [if_pos accepted]; rfl
      · rewrite [if_neg accepted]; exact ok
  | fence now =>
    cases r with
    | none => rfl
    | some r =>
      show valid (if r.fenced = none ∧ r.lease.removal ≤ now then some ⟨r.lease, some now, none⟩ else some r) = true
      by_cases due : r.fenced = none ∧ r.lease.removal ≤ now
      · rewrite [if_pos due]
        exact decide_eq_true due.2
      · rewrite [if_neg due]; exact ok
  | drain signer now =>
    cases r with
    | none => rfl
    | some r =>
      show valid (if signer = r.lease.keeper ∧ r.fenced = none ∧ r.lease.renewed ≤ now then
        some ⟨r.lease, some now, some signer⟩ else some r) = true
      by_cases sealed : signer = r.lease.keeper ∧ r.fenced = none ∧ r.lease.renewed ≤ now
      · rewrite [if_pos sealed]
        show (decide (r.lease.renewed ≤ now) && decide (signer = r.lease.keeper)) = true
        simp only [Bool.and_eq_true]
        exact ⟨decide_eq_true sealed.2.2, decide_eq_true sealed.1⟩
      · rewrite [if_neg sealed]; exact ok

theorem cas_valid {current seen : Option Record} (ok : valid current = true) (op : Op) :
    valid (cas current seen op) = true := by
  unfold cas
  by_cases fresh : seen = current
  · rewrite [if_pos fresh, fresh]
    exact apply_valid ok op
  · rewrite [if_neg fresh]
    exact ok

/-- Any history of conditional writes from an absent record. -/
def history (current : Option Record) : List (Option Record × Op) → Option Record
  | [] => current
  | (seen, op) :: rest => history (cas current seen op) rest

theorem history_valid : ∀ (writes : List (Option Record × Op)) (current : Option Record),
    valid current = true → valid (history current writes) = true := by
  intro writes
  induction writes with
  | nil => intro current ok; exact ok
  | cons w rest ih =>
    intro current ok
    obtain ⟨seen, op⟩ := w
    exact ih (cas current seen op) (cas_valid ok op)

/-- An absence fence lands no earlier than deadline plus drift plus three
TTLs; a fence before that is a drain sealed by the source keeper's own
signature, no earlier than its last renewal. -/
theorem fence_respects_the_window {r : Record} {t : Nat} (ok : r.valid = true) (fenced : r.fenced = some t) :
    (r.drain = none ∧ r.lease.removal ≤ t) ∨
      (r.drain = some r.lease.keeper ∧ r.lease.renewed ≤ t) := by
  obtain ⟨lease, fenced', drain⟩ := r
  change fenced' = some t at fenced
  subst fenced
  cases drain with
  | none =>
    have due : decide (lease.removal ≤ t) = true := ok
    exact Or.inl ⟨rfl, of_decide_eq_true due⟩
  | some signer =>
    have sealed : (decide (lease.renewed ≤ t) && decide (signer = lease.keeper)) = true := ok
    simp only [Bool.and_eq_true] at sealed
    exact Or.inr ⟨congrArg some (of_decide_eq_true sealed.2), of_decide_eq_true sealed.1⟩

/-- The fence is irreversible: no operation changes a fenced record, so a
renewal never succeeds through a fence. -/
theorem fenced_record_is_final {r : Record} {t : Nat} (fenced : r.fenced = some t) (op : Op) :
    op.apply (some r) = some r := by
  have unopened : r.fenced.isNone = false := by simp [fenced]
  cases op with
  | renew signer l =>
    show (if signer = l.keeper ∧ renewable r l = true then some ⟨l, none, none⟩ else some r) = some r
    have refused : ¬ (signer = l.keeper ∧ renewable r l = true) := by
      intro accepted
      have h := accepted.2
      unfold renewable at h
      rw [unopened] at h
      simp at h
    rw [if_neg refused]
  | fence now =>
    show (if r.fenced = none ∧ r.lease.removal ≤ now then some ⟨r.lease, some now, none⟩ else some r) = some r
    have notDue : ¬ (r.fenced = none ∧ r.lease.removal ≤ now) := by
      intro due
      rw [fenced] at due
      cases due.1
    rw [if_neg notDue]
  | drain signer now =>
    show (if signer = r.lease.keeper ∧ r.fenced = none ∧ r.lease.renewed ≤ now then
      some ⟨r.lease, some now, some signer⟩ else some r) = some r
    have notOpen : ¬ (signer = r.lease.keeper ∧ r.fenced = none ∧ r.lease.renewed ≤ now) := by
      intro sealed
      rw [fenced] at sealed
      cases sealed.2.1
    rw [if_neg notOpen]

/-- A renewal binds the same scope record, incarnation and store generation,
and never moves the renewal time back. -/
theorem renewal_keeps_the_binding {signer : Nat} {l : Lease} {r r' : Record}
    (step : renew signer l (some r) = some r') :
    r'.lease.keeper = r.lease.keeper ∧ r'.lease.incarnation = r.lease.incarnation ∧
      r'.lease.generation = r.lease.generation ∧ r.lease.renewed ≤ r'.lease.renewed := by
  simp only [renew] at step
  by_cases accepted : signer = l.keeper ∧ renewable r l = true
  · rw [if_pos accepted] at step
    cases step
    have h := accepted.2
    unfold renewable at h
    simp only [Bool.and_eq_true, decide_eq_true_eq] at h
    obtain ⟨⟨⟨⟨⟨⟨⟨_, k⟩, i⟩, g⟩, _⟩, _⟩, later⟩, _⟩ := h
    exact ⟨k.symm, i.symm, g.symm, Nat.le_of_lt later⟩
  · rw [if_neg accepted] at step
    cases step
    exact ⟨rfl, rfl, rfl, Nat.le_refl _⟩

/-! ## A fenced incarnation cannot assign -/

/-- With every wall clock within `drift` of real time, once the fencer's wall
time reaches the removal window, the source's own `assigns_at` is false at
the same real instant. -/
theorem fenced_source_cannot_assign {l : Lease} {real fencer source : Nat}
    (fencerClock : fencer ≤ real + l.drift) (sourceClock : real ≤ source + l.drift)
    (window : l.removal ≤ fencer) : l.assignsAt source = false := by
  unfold Lease.assignsAt
  unfold Lease.removal Lease.deadline at window
  unfold Lease.deadline
  exact decide_eq_false (by omega)

/-! ## Joins and removals -/

/-- The removal check of `verify_membership`: a prior fence no later than
the delta's signing time. -/
def removalAdmitted (stored : Option Record) (signed : Nat) : Bool :=
  match stored with
  | some r =>
    match r.fenced with
    | some t => decide (t ≤ signed)
    | none => false
  | none => false

/-- The join check: a lease that is not fenced by the signing time and
assigns at it. -/
def joinAdmitted (stored : Option Record) (signed : Nat) : Bool :=
  match stored with
  | some r =>
    (match r.fenced with
      | some t => !decide (t ≤ signed)
      | none => true) && r.lease.assignsAt signed
  | none => false

/-- Every removal references a prior fence: an expired absence window or the
source's own drain signature. -/
theorem removal_references_a_fence {stored : Option Record} {signed : Nat}
    (ok : valid stored = true) (admitted : removalAdmitted stored signed = true) :
    ∃ r t, stored = some r ∧ r.fenced = some t ∧ t ≤ signed ∧
      ((r.drain = none ∧ r.lease.removal ≤ t) ∨ (r.drain = some r.lease.keeper ∧ r.lease.renewed ≤ t)) := by
  cases stored with
  | none => simp [removalAdmitted] at admitted
  | some r =>
    cases fenced : r.fenced with
    | none => simp [removalAdmitted, fenced] at admitted
    | some t =>
      have early : t ≤ signed := by simpa [removalAdmitted, fenced] using admitted
      exact ⟨r, t, rfl, fenced, early, fence_respects_the_window ok fenced⟩

/-- A joining incarnation holds an unfenced lease that assigns at the
signing time. -/
theorem join_holds_a_live_lease {stored : Option Record} {signed : Nat}
    (admitted : joinAdmitted stored signed = true) :
    ∃ r, stored = some r ∧ r.lease.assignsAt signed = true ∧ ∀ t, r.fenced = some t → signed < t := by
  cases stored with
  | none => simp [joinAdmitted] at admitted
  | some r =>
    simp only [joinAdmitted, Bool.and_eq_true] at admitted
    refine ⟨r, rfl, admitted.2, ?_⟩
    intro t fenced
    have before := admitted.1
    rw [fenced] at before
    simp at before
    omega

/-- Every join uses its own epoch: an incarnation born at an earlier epoch,
such as a removed one, is never admitted again. -/
theorem removed_incarnation_never_rejoins {proposer epoch : Nat} {remove join : List ReopenFence.Source}
    {s : ReopenFence.Source} (ok : ApplyFence.admits proposer epoch remove join = true)
    (older : s.2 / 2 ^ 64 < epoch) : s ∉ join := by
  intro joined
  have each := List.all_eq_true.mp ok s joined
  simp only [Bool.and_eq_true] at each
  have born : s.2 / 2 ^ 64 = epoch := of_decide_eq_true each.1.2
  rw [born] at older
  exact Nat.lt_irrefl _ older

/-! ## The local numbering window -/

/-- An installed lease's local window: its renewal, its monotonic end and
the sticky `expired` latch. -/
structure Window where
  renewed : Nat
  ends : Nat
  expired : Bool
  deriving DecidableEq, Repr

/-- `SourceLeases::current`: the latch is set once the monotonic end passes
or the wall clock says the lease no longer assigns. -/
def current (w : Window) (mono : Nat) (assigns : Bool) : Window × Bool :=
  (⟨w.renewed, w.ends, w.expired || decide (w.ends ≤ mono) || !assigns⟩,
    !(w.expired || decide (w.ends ≤ mono) || !assigns))

/-- `install` for the installed incarnation: the same renewal is a no-op
that keeps its window, an older one is refused, a newer one opens a new
window. -/
def reinstall (w : Window) (renewed ends : Nat) : Window :=
  if renewed ≤ w.renewed then w else ⟨renewed, ends, false⟩

inductive LocalOp where
  /-- A `current` check at a monotonic instant with the wall clock's verdict. -/
  | check (mono : Nat) (assigns : Bool)
  | install (renewed ends : Nat)

/-- The verdicts of the checks in order. -/
def runLocal (w : Window) : List LocalOp → List Bool
  | [] => []
  | .check mono assigns :: rest => (current w mono assigns).2 :: runLocal (current w mono assigns).1 rest
  | .install renewed ends :: rest => runLocal (reinstall w renewed ends) rest

def stale (bound : Nat) : LocalOp → Prop
  | .install renewed _ => renewed ≤ bound
  | .check _ _ => True

/-- A stale renewal or a wall clock rollback cannot restore an ended
numbering window: after the latch is set, every check fails until a strictly
newer renewal is installed. -/
theorem ended_window_stays_ended : ∀ (ops : List LocalOp) (w : Window),
    w.expired = true → (∀ op ∈ ops, stale w.renewed op) → ∀ b ∈ runLocal w ops, b = false := by
  intro ops
  induction ops with
  | nil => intro w _ _ b m; simp [runLocal] at m
  | cons op rest ih =>
    intro w ended staleAll b m
    cases op with
    | check mono assigns =>
      simp only [runLocal] at m
      rcases List.mem_cons.mp m with hit | later
      · rewrite [hit]
        simp [current, ended]
      · have still : (current w mono assigns).1.expired = true := by simp [current, ended]
        exact ih (current w mono assigns).1 still
          (fun op hop => staleAll op (List.mem_cons.mpr (Or.inr hop))) b later
    | install renewed ends =>
      have old : renewed ≤ w.renewed := staleAll (.install renewed ends) (List.mem_cons.mpr (Or.inl rfl))
      have same : reinstall w renewed ends = w := by
        unfold reinstall
        exact if_pos old
      simp only [runLocal, same] at m
      exact ih w ended (fun op hop => staleAll op (List.mem_cons.mpr (Or.inr hop))) b m

/-! ## Numbering and replay in the source WAL -/

/-- A stream's commit point: retained floor, numbered high and the reserved
split marker (`0` when none). -/
structure Head where
  floor : Nat
  high : Nat
  marker : Nat
  deriving DecidableEq, Repr

inductive WalOp where
  /-- `stage`: number `count` observations. -/
  | stage (count : Nat)
  /-- `advance_floor` past expired observations: reserve a gap position. -/
  | gap
  /-- `prepare_backfill` on a closed predecessor: reserve the marker. -/
  | marker
  /-- `replay` of already numbered positions after `after`. -/
  | replay (after : Nat)

/-- One operation under the current lease check `leased`; `none` refuses. -/
def walStep (leased : Bool) (h : Head) : WalOp → Option Head
  | .stage count => if leased = true then some ⟨h.floor, h.high + count, h.marker⟩ else none
  | .gap => if leased = true then some ⟨h.high + 1, h.high + 1, h.marker⟩ else none
  | .marker =>
    if h.marker = 0 then (if leased = true then some ⟨h.floor, h.high, h.high + 1⟩ else none) else some h
  | .replay after => if h.floor ≤ after ∧ after < h.high then some h else none

/-- A step assigns a new source position. -/
def assignsNew (h h' : Head) : Prop := h.high < h'.high ∨ (h.marker = 0 ∧ h'.marker ≠ 0)

/-- Assigning a sequence, a retention gap position or a split marker
requires the current incarnation's unexpired local lease. -/
theorem numbering_needs_the_lease {leased : Bool} {h h' : Head} {op : WalOp}
    (step : walStep leased h op = some h') (fresh : assignsNew h h') : leased = true := by
  have noChange : ¬ assignsNew h h := by
    intro self
    rcases self with lt | ⟨z, nz⟩
    · exact Nat.lt_irrefl _ lt
    · exact nz z
  cases op with
  | stage count =>
    by_cases l : leased = true
    · exact l
    · simp only [walStep] at step
      rw [if_neg l] at step
      cases step
  | gap =>
    by_cases l : leased = true
    · exact l
    · simp only [walStep] at step
      rw [if_neg l] at step
      cases step
  | marker =>
    by_cases l : leased = true
    · exact l
    · simp only [walStep] at step
      by_cases m : h.marker = 0
      · rw [if_pos m, if_neg l] at step
        cases step
      · rw [if_neg m] at step
        cases step
        exact absurd fresh noChange
  | replay after =>
    simp only [walStep] at step
    by_cases r : h.floor ≤ after ∧ after < h.high
    · rw [if_pos r] at step
      cases step
      exact absurd fresh noChange
    · rw [if_neg r] at step
      cases step

/-- Numbered entries stay replayable after the lease expires while their
evidence is retained above the floor. -/
theorem replay_survives_expiry {h : Head} {after : Nat} (retained : h.floor ≤ after) (numbered : after < h.high) :
    walStep false h (.replay after) = some h := by
  simp only [walStep]
  rw [if_pos ⟨retained, numbered⟩]

/-- Segment admission does not consult the source lease. -/
def appendAdmits (segmentAccepts : Bool) (_lease : Option Window) : Bool := segmentAccepts

theorem append_ignores_the_lease (segmentAccepts : Bool) (w w' : Option Window) :
    appendAdmits segmentAccepts w = appendAdmits segmentAccepts w' := rfl

/-! ## Mutation controls -/

section Controls

def lease0 : Lease := ⟨1, 2 ^ 64 + 7, 9, 100, 10, 5⟩

def fencedRecord : Record := ⟨lease0, some 200, none⟩

/-- Renew through a successful fence. -/
def renewThroughFence (signer : Nat) (l : Lease) : Option Record → Option Record
  | none => if signer = l.keeper then some ⟨l, none, none⟩ else none
  | some r =>
    if signer = l.keeper ∧ decide (r.lease.renewed < l.renewed) = true then some ⟨l, none, none⟩ else some r

/-- Fence at the deadline alone, omitting the drift and flap window. -/
def fenceAtDeadline (now : Nat) : Option Record → Option Record
  | none => none
  | some r => if r.fenced = none ∧ r.lease.deadline ≤ now then some ⟨r.lease, some now, none⟩ else some r

/-- Change the store generation in a renewal. -/
def renewAnyGeneration (signer : Nat) (l : Lease) : Option Record → Option Record
  | none => if signer = l.keeper then some ⟨l, none, none⟩ else none
  | some r =>
    if signer = l.keeper ∧ r.fenced = none ∧ r.lease.renewed < l.renewed then some ⟨l, none, none⟩ else some r

/-- Admit a join of any incarnation of the proposer. -/
def admitsAnyIncarnation (proposer : Nat) (join : List ReopenFence.Source) : Bool :=
  join.all (fun a => decide (a.1 = proposer))

/-- A non-sticky check: the wall verdict alone decides. -/
def currentNoLatch (w : Window) (mono : Nat) (assigns : Bool) : Window × Bool :=
  (w, !decide (w.ends ≤ mono) && assigns)

def runNoLatch (w : Window) : List LocalOp → List Bool
  | [] => []
  | .check mono assigns :: rest => (currentNoLatch w mono assigns).2 :: runNoLatch w rest
  | .install renewed ends :: rest => runNoLatch (reinstall w renewed ends) rest

/-- Reinstalling the same renewal resets its window. -/
def reinstallResets (w : Window) (renewed ends : Nat) : Window :=
  if renewed < w.renewed then w else ⟨renewed, ends, false⟩

/-- Stage without the lease check. -/
def stageUnchecked (h : Head) (count : Nat) : Head := ⟨h.floor, h.high + count, h.marker⟩

/-- Wait for a lease lookup before admitting an Append. -/
def appendWaits (segmentAccepts : Bool) (lease : Option Window) : Bool :=
  segmentAccepts && lease.isSome

theorem control_renew_through_fence :
    renew 1 { lease0 with renewed := 150 } (some fencedRecord) = some fencedRecord ∧
      (renewThroughFence 1 { lease0 with renewed := 150 } (some fencedRecord)).map Record.fenced = some none := by
  decide

theorem control_omit_window :
    fenceExpired 120 (some ⟨lease0, none, none⟩) = some ⟨lease0, none, none⟩ ∧
      valid (fenceAtDeadline 120 (some ⟨lease0, none, none⟩)) = false ∧
      lease0.assignsAt 100 = true ∧ lease0.removal = 145 := by
  decide

theorem control_store_generation :
    renew 1 { lease0 with renewed := 120, generation := 10 } (some ⟨lease0, none, none⟩) =
        some ⟨lease0, none, none⟩ ∧
      (renewAnyGeneration 1 { lease0 with renewed := 120, generation := 10 } (some ⟨lease0, none, none⟩)).map
        (fun r => r.lease.generation) = some 10 := by
  decide

theorem control_reuse_incarnation :
    ApplyFence.admits 1 3 [] [(1, 2 ^ 64 + 7)] = false ∧ admitsAnyIncarnation 1 [(1, 2 ^ 64 + 7)] = true := by
  decide

theorem control_wall_rollback :
    runLocal ⟨100, 1000, false⟩ [.check 10 false, .check 11 true] = [false, false] ∧
      runNoLatch ⟨100, 1000, false⟩ [.check 10 false, .check 11 true] = [false, true] := by
  decide

theorem control_stale_reinstall :
    runLocal ⟨100, 1000, true⟩ [.install 100 2000, .check 11 true] = [false] ∧
      (current (reinstallResets ⟨100, 1000, true⟩ 100 2000) 11 true).2 = true := by
  decide

theorem control_reassign_after_expiry :
    walStep false ⟨0, 4, 0⟩ (.stage 2) = none ∧ (stageUnchecked ⟨0, 4, 0⟩ 2).high = 6 ∧
      walStep false ⟨0, 4, 0⟩ (.replay 2) = some ⟨0, 4, 0⟩ := by
  decide

theorem control_append_waits :
    appendAdmits true none = true ∧ appendWaits true none = false := by
  decide

end Controls

end Logkeeper.Feed.SourceLease
