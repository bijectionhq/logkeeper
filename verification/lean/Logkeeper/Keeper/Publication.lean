import Std

/-!
W4d-keeper-publication: `store/{change,commit,wal}.rs`, `store.rs`
(`SegmentStore::witness`), `witness.rs` (`WitnessSigner::witness`) and
`advances.rs` (`AdvanceFeed::record_at`).

* `Change::apply` records an advance only after the checks its replay mode
  requires. A slot image covering the frame changes which checks run, not
  whether the verified advance reaches the feed.
* The commit worker applies a group to `Published` only after `wal.sync()`
  returned for that group. Decisions, the detached group and a failed sync
  never touch `Published`. A query or feed read takes one `RwLock` snapshot of
  `Published`, so the segment view and the feed view come from one synced cut.
* `SegmentStore::witness` holds only the witness mutex. Its state is the
  signer watermark and the durable witness file. It replies only once the
  signed time is in the file, whatever the WAL worker is doing.
* `KeeperIdentity` is immutable and shared: the witness admission is a
  function of the identity and the request, never of segment custody or feed
  retention.
-/

namespace Logkeeper.Keeper.Publication

/-! ## `Change::apply` on one `Change::Advance` -/

inductive Replay where
  | all | slotCovered
  deriving DecidableEq

/-- The checks `Change::apply` can make for one decoded advance frame. -/
structure AdvanceFrame where
  /-- `segments.replay(event, now_ms)` accepts the event (`Replay::All`). -/
  slotApplies : Bool
  /-- `check_covered_frame` accepts every complete batch (`Replay::SlotCovered`). -/
  frameMatches : Bool
  /-- `seal_verifies(genesis, segment, seal)` (`Replay::SlotCovered`). -/
  sealVerifies : Bool
  /-- `AdvanceFeed::record_at` accepts the sequence. -/
  recordFits : Bool

inductive Refusal where
  | slot | plainRoot | forged | malformed
  deriving DecidableEq

/-- The checks that run before the feed is touched. With `Replay::All` the
slot replay checks the event. With `Replay::SlotCovered` the slot image is
newer, so the frame's plaintext roots and its seal are checked instead. -/
def checkFrame (f : AdvanceFrame) : Replay → Except Refusal Unit
  | .all => if f.slotApplies then .ok () else .error .slot
  | .slotCovered =>
    if f.frameMatches then (if f.sealVerifies then .ok () else .error .forged)
    else .error .plainRoot

/-- `ok true` means the advance entered the feed and its dispatch set. An
advance image covering the frame (`advance_covered`) records nothing. -/
def recordAdvance (f : AdvanceFrame) (advanceCovered : Bool) : Except Refusal Bool :=
  if advanceCovered then .ok false
  else if f.recordFits then .ok true else .error .malformed

def applyAdvance (f : AdvanceFrame) (replay : Replay) (advanceCovered : Bool) : Except Refusal Bool :=
  match checkFrame f replay with
  | .error e => .error e
  | .ok () => recordAdvance f advanceCovered

/-- A checkpointed slot image does not suppress a verified advance whose
own shard image does not cover it. -/
theorem slot_coverage_keeps_verified_advance {f : AdvanceFrame}
    (roots : f.frameMatches = true) (seal : f.sealVerifies = true) (fits : f.recordFits = true) :
    applyAdvance f .slotCovered false = .ok true := by
  simp [applyAdvance, checkFrame, recordAdvance, roots, seal, fits]

/-- A slot-covered frame publishes an advance only after its plaintext roots
and its seal verify, and only when no advance image covers it. -/
theorem slot_covered_advance_is_checked {f : AdvanceFrame} {advanceCovered : Bool}
    (recorded : applyAdvance f .slotCovered advanceCovered = .ok true) :
    f.frameMatches = true ∧ f.sealVerifies = true ∧ advanceCovered = false ∧ f.recordFits = true := by
  obtain ⟨slot, roots, seal, fits⟩ := f
  cases roots <;> cases seal <;> cases advanceCovered <;> cases fits <;>
    simp [applyAdvance, checkFrame, recordAdvance] at recorded ⊢

/-- The commit worker's `flush` applies with `Replay::All` and no advance
coverage: the advance is published exactly when its slot event applies. -/
theorem flush_records_applied_advance {f : AdvanceFrame}
    (recorded : applyAdvance f .all false = .ok true) :
    f.slotApplies = true ∧ f.recordFits = true := by
  obtain ⟨slot, roots, seal, fits⟩ := f
  cases slot <;> cases fits <;> simp [applyAdvance, checkFrame, recordAdvance] at recorded ⊢

theorem advance_coverage_records_nothing (f : AdvanceFrame) (replay : Replay) :
    applyAdvance f replay true ≠ .ok true := by
  intro recorded
  obtain ⟨slot, roots, seal, fits⟩ := f
  cases replay <;> cases slot <;> cases roots <;> cases seal <;>
    simp [applyAdvance, checkFrame, recordAdvance] at recorded

/-! ## The commit worker -/

variable {E : Type}

/-- `synced` is the WAL content whose `sync_data` returned. `published` is the
prefix applied to `Published`. `applying` is the rest of the synced group the
worker is applying, one write-lock acquisition per change. `staged` is the
group detached by `flush` and being written or synced. `pending` is the
decision queue. `feedFloor` counts the advances retention pruned. -/
structure Committer (E : Type) where
  synced : List E
  published : List E
  applying : List E
  staged : List E
  pending : List E
  failed : Bool
  feedFloor : Nat

def Committer.initial (durable : List E) : Committer E :=
  ⟨durable, durable, [], [], [], false, 0⟩

/-- One atomic step of `Committer::decide`, `flush` and maintenance.
`enqueue` is `Committer::decide` under the queue mutex: it does not touch
`Published`. `detach` is the swap in `flush`, which the single worker runs
only after applying its previous group. `syncOk` is a successful `wal.write`
and `wal.sync`. `latchFailure` latches any write, sync or checkpoint failure.
`applyOne` is one `change.apply(&mut shared.published.write(), ..)`. `retain`
is `advances.prune` under the published write lock. -/
inductive Step : Committer E → Committer E → Prop
  | enqueue (s : Committer E) (e : E) (open_ : s.failed = false) :
      Step s { s with pending := s.pending ++ [e] }
  | detach (s : Committer E) (idle : s.staged = []) (applied : s.applying = []) (open_ : s.failed = false) :
      Step s { s with staged := s.pending, pending := [] }
  | syncOk (s : Committer E) (applied : s.applying = []) (open_ : s.failed = false) :
      Step s { s with synced := s.synced ++ s.staged, applying := s.staged, staged := [] }
  | latchFailure (s : Committer E) : Step s { s with failed := true }
  | applyOne (s : Committer E) (e : E) (rest : List E) (next : s.applying = e :: rest) :
      Step s { s with published := s.published ++ [e], applying := rest }
  | retain (s : Committer E) (floor : Nat) :
      Step s { s with feedFloor := max s.feedFloor floor }

inductive Reach (start : Committer E) : Committer E → Prop
  | refl : Reach start start
  | step {before after : Committer E} (run : Reach start before) (step : Step before after) :
      Reach start after

/-- The published changes and the synced group being applied make up the
synced WAL exactly. -/
def Inv (s : Committer E) : Prop := s.published ++ s.applying = s.synced

theorem initial_inv (durable : List E) : Inv (Committer.initial durable) := by
  simp [Inv, Committer.initial]

theorem step_inv {before after : Committer E} (inv : Inv before) (step : Step before after) : Inv after := by
  cases step with
  | enqueue s e open_ => exact inv
  | detach s idle applied open_ => exact inv
  | syncOk s applied open_ =>
    simp only [Inv] at inv ⊢
    rw [applied, List.append_nil] at inv
    rw [inv]
  | latchFailure s => exact inv
  | applyOne s e rest next =>
    simp only [Inv] at inv ⊢
    rw [next] at inv
    rw [← inv]
    simp
  | retain s floor => exact inv

theorem reach_inv {start s : Committer E} (init : Inv start) (run : Reach start s) : Inv s := by
  induction run with
  | refl => exact init
  | step _ step ih => exact step_inv ih step

/-- Only synced changes are published. -/
theorem published_is_synced_prefix {durable : List E} {s : Committer E}
    (run : Reach (Committer.initial durable) s) : s.published <+: s.synced :=
  ⟨s.applying, reach_inv (initial_inv durable) run⟩

/-- `Published` is a prefix of the decision order whose length is within the
synced WAL: the detached group and the decision queue are invisible. -/
theorem published_is_synced_decision_prefix {durable : List E} {s : Committer E}
    (run : Reach (Committer.initial durable) s) :
    s.published <+: s.synced ++ s.staged ++ s.pending ∧ s.published.length ≤ s.synced.length := by
  have pre := published_is_synced_prefix run
  refine ⟨?_, pre.length_le⟩
  exact pre.trans ((List.prefix_append s.synced s.staged).trans
    (List.prefix_append (s.synced ++ s.staged) s.pending))

/-- What one read-locked snapshot of `Published` shows: the slots of the
applied changes and the retained advances (and dispatch keys) they record. -/
def view (advance : E → Option A) (s : Committer E) : List E × List A :=
  (s.published, (s.published.filterMap advance).drop s.feedFloor)

/-- A query, an advance page, an outbox read and the dispatch queue read one
synced cut: segments and feed agree on the same prefix of the synced WAL. -/
theorem read_is_one_synced_cut (advance : E → Option A) {durable : List E} {s : Committer E}
    (run : Reach (Committer.initial durable) s) :
    ∃ k, k ≤ s.synced.length ∧
      view advance s = (s.synced.take k, ((s.synced.take k).filterMap advance).drop s.feedFloor) := by
  have pre := published_is_synced_prefix run
  refine ⟨s.published.length, pre.length_le, ?_⟩
  have taken : s.published = s.synced.take s.published.length := List.prefix_iff_eq_take.mp pre
  simp only [view]
  rw [← taken]

/-- Every published advance was recorded from a synced change. -/
theorem published_advances_are_synced (advance : E → Option A) {durable : List E} {s : Committer E}
    (run : Reach (Committer.initial durable) s) :
    s.published.filterMap advance <+: s.synced.filterMap advance :=
  (published_is_synced_prefix run).filterMap advance

theorem staging_leaves_publication {before after : Committer E} (step : Step before after)
    (notPublish : ∀ e rest, before.applying = e :: rest → after.published ≠ before.published ++ [e]) :
    after.published = before.published := by
  cases step with
  | enqueue s e open_ => rfl
  | detach s idle applied open_ => rfl
  | syncOk s applied open_ => rfl
  | latchFailure s => rfl
  | applyOne s e rest next => exact (notPublish e rest next rfl).elim
  | retain s floor => rfl

/-! ## The witness signer -/

/-- `law::witness_time(last, wall, max_step)`. -/
def stepTime (last wall bound : Int) : Option Int :=
  if wall > last + bound then none else if wall < last then some last else some wall

/-- `WitnessSigner::witness`: the first signature of an incarnation is bounded
below by nothing but `last` being absent; later ones by `law::witness_time`. -/
def signTime : Option Int → Int → Int → Option Int
  | none, wall, _ => some wall
  | some last, wall, bound => stepTime last wall bound

theorem stepTime_ge {last wall bound t : Int} (signed : stepTime last wall bound = some t) : last ≤ t := by
  unfold stepTime at signed
  by_cases jump : wall > last + bound
  · rw [if_pos jump] at signed
    cases signed
  · rw [if_neg jump] at signed
    by_cases behind : wall < last
    · rw [if_pos behind] at signed
      cases signed
      exact Int.le_refl _
    · rw [if_neg behind] at signed
      cases signed
      omega

theorem signTime_ge {last : Int} {wall bound t : Int}
    (signed : signTime (some last) wall bound = some t) : last ≤ t :=
  stepTime_ge signed

/-- The witness mutex guards the signer watermark `last` and `durable_at`,
which mirrors the witness file. On restart both are the file's value. -/
structure WitnessState where
  last : Option Int
  durable : Option Int

def WitnessState.restart (w : WitnessState) : WitnessState := ⟨w.durable, w.durable⟩

inductive Reply where
  | witnessed (t : Int) | refused | ioError
  deriving DecidableEq

/-- `allowed` is the identity check (`caller.scope.cell`, the identity's cell
and signer) together with a successful signature. A refusal leaves the
signer unchanged. -/
def decideTime : Bool → WitnessState → Int → Int → Option Int
  | true, w, wall, bound => signTime w.last wall bound
  | false, _, _, _ => none

/-- After `WitnessSigner::witness` advanced `last`, `SegmentStore::witness`
writes the file unless it already holds the time, and replies only then. -/
def finishWitness (w : WitnessState) (t : Int) (persistOk : Bool) : WitnessState × Reply :=
  if w.durable = some t then ({ w with last := some t }, .witnessed t)
  else if persistOk then (⟨some t, some t⟩, .witnessed t)
  else ({ w with last := some t }, .ioError)

def storeWitness (w : WitnessState) (time : Option Int) (persistOk : Bool) : WitnessState × Reply :=
  match time with
  | none => (w, .refused)
  | some t => finishWitness w t persistOk

/-- The file never holds a time ahead of the signer watermark. -/
def WitnessInv (w : WitnessState) : Prop :=
  ∀ d, w.durable = some d → ∃ l, w.last = some l ∧ d ≤ l

theorem restart_inv (w : WitnessState) : WitnessInv w.restart := by
  intro d durable
  exact ⟨d, durable, Int.le_refl _⟩

theorem finish_replied {w : WitnessState} {t s : Int} {persistOk : Bool}
    (replied : (finishWitness w t persistOk).2 = .witnessed s) :
    s = t ∧ (finishWitness w t persistOk).1 = ⟨some t, some t⟩ := by
  obtain ⟨last, durable⟩ := w
  by_cases d : durable = some t
  · subst d
    simp_all [finishWitness]
  · cases persistOk <;> simp_all [finishWitness]

/-- A witness reply is sent only once its time is in the witness file, and
the signer watermark is that time. -/
theorem witness_reply_is_durable {w : WitnessState} {time : Option Int} {persistOk : Bool} {s : Int}
    (replied : (storeWitness w time persistOk).2 = .witnessed s) :
    (storeWitness w time persistOk).1 = ⟨some s, some s⟩ := by
  cases time with
  | none => simp [storeWitness] at replied
  | some t =>
    simp only [storeWitness] at replied ⊢
    obtain ⟨same, state⟩ := finish_replied replied
    rw [same]
    exact state

theorem finish_inv {w : WitnessState} {t : Int} {persistOk : Bool} (inv : WitnessInv w)
    (ahead : ∀ l, w.last = some l → l ≤ t) : WitnessInv (finishWitness w t persistOk).1 := by
  obtain ⟨last, durable⟩ := w
  intro d held
  by_cases same : durable = some t
  · subst same
    simp [finishWitness] at held
    exact ⟨t, by simp [finishWitness], by omega⟩
  · cases persistOk
    · simp [finishWitness, same] at held ⊢
      obtain ⟨l, lastIs, below⟩ := inv d held
      have := ahead l lastIs
      omega
    · simp [finishWitness, same] at held ⊢
      omega

theorem decideTime_ahead {allowed : Bool} {w : WitnessState} {wall bound t : Int}
    (decided : decideTime allowed w wall bound = some t) : ∀ l, w.last = some l → l ≤ t := by
  intro l lastIs
  cases allowed with
  | false => simp [decideTime] at decided
  | true =>
    have signed : signTime w.last wall bound = some t := decided
    rw [lastIs] at signed
    exact signTime_ge signed

theorem witness_step_inv {w : WitnessState} (inv : WitnessInv w) (allowed : Bool) (wall bound : Int)
    (persistOk : Bool) :
    WitnessInv (storeWitness w (decideTime allowed w wall bound) persistOk).1 := by
  cases decided : decideTime allowed w wall bound with
  | none => exact inv
  | some t => exact finish_inv inv (decideTime_ahead decided)

/-- Replies never move behind the witness file, including the file a restart
reads: the signed time of every reply is at least the durable watermark. -/
theorem witness_reply_not_behind_file {w : WitnessState} (inv : WitnessInv w) {allowed : Bool}
    {wall bound : Int} {persistOk : Bool} {d s : Int} (held : w.durable = some d)
    (replied : (storeWitness w (decideTime allowed w wall bound) persistOk).2 = .witnessed s) :
    d ≤ s := by
  cases decided : decideTime allowed w wall bound with
  | none => rw [decided] at replied; simp [storeWitness] at replied
  | some t =>
    rw [decided] at replied
    simp only [storeWitness] at replied
    obtain ⟨same, _⟩ := finish_replied replied
    obtain ⟨l, lastIs, below⟩ := inv d held
    have := decideTime_ahead decided l lastIs
    omega

/-! ## Independence of the witness from the WAL worker -/

/-- The store: the commit worker's state, the witness mutex's state and the
immutable shared identity. -/
structure Store (Identity E : Type) where
  identity : Identity
  commit : Committer E
  witness : WitnessState

/-- `SegmentStore::witness`: only the identity and the witness state decide. -/
def witnessStep (authorizes : Identity → Bool) (st : Store Identity E) (wall bound : Int) (persistOk : Bool) :
    Store Identity E × Reply :=
  let result := storeWitness st.witness (decideTime (authorizes st.identity) st.witness wall bound) persistOk
  ({ st with witness := result.1 }, result.2)

/-- Segment custody and feed retention steps leave the witness and the identity. -/
def commitStep (st : Store Identity E) (c : Committer E) : Store Identity E := { st with commit := c }

theorem commit_step_keeps_witness (st : Store Identity E) (c : Committer E) :
    (commitStep st c).witness = st.witness ∧ (commitStep st c).identity = st.identity := ⟨rfl, rfl⟩

theorem witness_step_keeps_commit (authorizes : Identity → Bool) (st : Store Identity E)
    (wall bound : Int) (persistOk : Bool) :
    (witnessStep authorizes st wall bound persistOk).1.commit = st.commit ∧
      (witnessStep authorizes st wall bound persistOk).1.identity = st.identity := ⟨rfl, rfl⟩

/-- The witness reply is the same for every commit state, in particular while
a group is detached and its sync is held. -/
theorem witness_ignores_custody (authorizes : Identity → Bool) (st : Store Identity E) (c : Committer E)
    (wall bound : Int) (persistOk : Bool) :
    (witnessStep authorizes (commitStep st c) wall bound persistOk).2 =
      (witnessStep authorizes st wall bound persistOk).2 := rfl

/-! ## Controls -/

/-- The held-sync state of the regression: one decision detached and its sync
not returned. -/
def heldSync : Committer Nat := ⟨[], [], [], [1], [], false, 0⟩

theorem heldSync_reachable : Reach (Committer.initial ([] : List Nat)) heldSync := by
  have decided : Step (Committer.initial ([] : List Nat)) ⟨[], [], [], [], [1], false, 0⟩ :=
    Step.enqueue (Committer.initial []) 1 rfl
  have detached : Step (⟨[], [], [], [], [1], false, 0⟩ : Committer Nat) heldSync :=
    Step.detach _ rfl rfl rfl
  exact Reach.step (Reach.step Reach.refl decided) detached

/-- Mutation: publishing a decision before its sync. -/
def publishOnDecide (s : Committer E) (e : E) : Committer E :=
  { s with pending := s.pending ++ [e], published := s.published ++ [e] }

/-- Mutation: a witness that waits for the WAL mutex blocks while a group syncs. -/
def serializedWitness (s : Committer E) (reply : Reply) : Option Reply :=
  if s.staged = [] then some reply else none

theorem publication_controls :
    ¬ (publishOnDecide (Committer.initial ([] : List Nat)) 1).published <+:
        (publishOnDecide (Committer.initial ([] : List Nat)) 1).synced ∧
    (storeWitness ⟨none, none⟩ (decideTime true ⟨none, none⟩ 5 0) true).2 = .witnessed 5 ∧
    serializedWitness heldSync (storeWitness ⟨none, none⟩ (decideTime true ⟨none, none⟩ 5 0) true).2 = none := by
  refine ⟨?_, ?_, ?_⟩
  · intro pre
    have := pre.length_le
    simp [publishOnDecide, Committer.initial] at this
  · simp [storeWitness, decideTime, signTime, finishWitness]
  · simp [serializedWitness, heldSync]

end Logkeeper.Keeper.Publication
