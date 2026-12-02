import Logkeeper.Kernel.Entry

namespace Logkeeper.Takeover

open Kernel

inductive MemberStatus where
  | healthy
  | silent (forMs : Nat)
  | notFound
  | retired
  | rekeyed
  deriving DecidableEq, Repr

inductive Due where
  | lost (slot : Nat)
  | rotate (slot : Nat)
  deriving DecidableEq, Repr

def Due.slot : Due → Nat
  | .lost slot | .rotate slot => slot

def statusDue (laneTimeout slot : Nat) : MemberStatus → Option Due
  | .healthy => none
  | .silent elapsed => if laneTimeout ≤ elapsed then some (.lost slot) else none
  | .notFound | .retired => some (.lost slot)
  | .rekeyed => some (.rotate slot)

private def dueFrom (laneTimeout slot : Nat) : List MemberStatus → Option Due
  | [] => none
  | status :: rest =>
    match statusDue laneTimeout slot status with
    | some cause => some cause
    | none => dueFrom laneTimeout (slot + 1) rest

def due (status : List MemberStatus) (laneTimeout : Nat) : Option Due :=
  dueFrom laneTimeout 0 status

inductive SealOutcome where
  | ok
  | fenced
  | active
  | unavailable
  | unauthorized
  deriving DecidableEq, Repr

structure ProbeView where
  promisedEpoch : Option Nat
  idleMs : Nat
  deriving DecidableEq, Repr

structure Probe where
  keeper : KeeperId
  view : Option ProbeView
  deriving DecidableEq, Repr

structure Observation where
  governing : Ensemble
  status : List MemberStatus
  probes : List Probe
  enrolled : Ensemble
  unavailable : List KeeperId
  spare : Option KeeperId
  orphans : List KeeperId
  quietMs : Nat
  attempt : Option (Nat × Nat)
  last : Option SealOutcome
  deriving DecidableEq, Repr

inductive Decision where
  | healthy
  | discard (keepers : List KeeperId)
  | active
  | unknown
  | degraded
  | lost
  | failed
  | seal (epoch : Nat)
  | retrySame
  | reconfigure (cause : Due) (keeper : KeeperId)
  deriving DecidableEq, Repr

def Observation.majority (obs : Observation) : Nat := obs.governing.length / 2 + 1

def statusUsable (laneTimeout : Nat) : MemberStatus → Bool
  | .notFound => false
  | .silent elapsed => elapsed < laneTimeout
  | .healthy | .retired | .rekeyed => true

def Observation.usable (obs : Observation) (laneTimeout : Nat) : Nat :=
  (obs.governing.zip obs.status).countP fun (_, status) => statusUsable laneTimeout status

def Observation.activeCopy (obs : Observation) : Bool :=
  obs.probes.any fun probe => probe.view.any fun view => view.idleMs < obs.quietMs

def Observation.quietMembers (obs : Observation) : List KeeperId :=
  let configured := (members obs.governing).map Member.keeper
  if configured.Nodup then
    configured.filter fun keeper =>
      obs.probes.any fun probe =>
        probe.keeper == keeper && probe.view.any fun view => obs.quietMs ≤ view.idleMs
  else []

def Observation.observedEpochs (obs : Observation) : List Nat :=
  obs.probes.filterMap fun probe => do
    let view ← probe.view
    view.promisedEpoch

def epochMax : Nat := 2 ^ 64 - 1

def CandidateFits (obs : Observation) (cause : Due) (candidate incumbent : Member × Zone) : Prop :=
  candidate.1.keeper ∉ obs.unavailable ∧
  Distinct (obs.governing.set cause.slot candidate) ∧
  DomainOK (obs.governing.set cause.slot candidate) (obs.governing.length / 2) ∧
  match cause with
  | .lost _ => candidate.1.keeper ∉ (members obs.governing).map Member.keeper
  | .rotate _ => candidate.1.keeper = incumbent.1.keeper ∧ candidate.1.key ≠ incumbent.1.key

instance (obs : Observation) (cause : Due) (candidate incumbent : Member × Zone) :
    Decidable (CandidateFits obs cause candidate incumbent) := by
  unfold CandidateFits
  cases cause <;> infer_instance

def PlacementValid (obs : Observation) (cause : Due) (candidate : Member × Zone) : Prop :=
  candidate ∈ obs.enrolled ∧
    ∃ incumbent, obs.governing[cause.slot]? = some incumbent ∧ CandidateFits obs cause candidate incumbent

def destination (obs : Observation) (cause : Due) : Option (Member × Zone) := do
  let incumbent ← obs.governing[cause.slot]?
  let id ← match cause with
    | .lost _ => obs.spare
    | .rotate _ => some incumbent.1.keeper
  obs.enrolled.find? fun candidate => candidate.1.keeper == id && decide (CandidateFits obs cause candidate incumbent)

def preflight (obs : Observation) (laneTimeout : Nat) :
    Except Decision (Due × (Member × Zone)) :=
  match due obs.status laneTimeout with
  | none => .error (if obs.orphans.isEmpty then .healthy else .discard obs.orphans)
  | some cause =>
    if obs.usable laneTimeout < obs.majority then .error .lost
    else match destination obs cause with
      | none => .error .degraded
      | some target =>
        if obs.activeCopy then .error .active
        else if obs.quietMembers.length < obs.majority then .error .unknown
        else .ok (cause, target)

def choose (obs : Observation) (retries : Nat) (move : Due × (Member × Zone)) : Decision :=
  match obs.last with
  | some .ok => .reconfigure move.1 move.2.1.keeper
  | some .fenced | some .active => .active
  | some .unavailable => if 0 < retries && obs.attempt.isSome then .retrySame else .unknown
  | some .unauthorized => .failed
  | none =>
    if obs.attempt.isSome then .unknown
    else if obs.observedEpochs.foldl max 0 < epochMax then
      .seal (obs.observedEpochs.foldl max 0 + 1)
    else .failed

/-- Probe evidence belongs to the attempt. The shell sets `last` on this same
snapshot after a seal reply; a new probe starts a new decision sequence. -/
def decideRepair (obs : Observation) (laneTimeout retries : Nat) : Decision :=
  match preflight obs laneTimeout with
  | .error decision => decision
  | .ok move => choose obs retries move

private theorem destination_valid {obs cause candidate}
    (found : destination obs cause = some candidate) :
    PlacementValid obs cause candidate ∧
      (∀ slot, cause = .lost slot → obs.spare = some candidate.1.keeper) := by
  unfold destination at found
  cases atSlot : obs.governing[cause.slot]? with
  | none => simp [atSlot] at found
  | some incumbent =>
    simp only [atSlot] at found
    cases cause with
    | lost slot =>
      cases selected : obs.spare with
      | none => simp [selected] at found
      | some id =>
        simp only [selected] at found
        have valid := List.find?_some found
        simp only [Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at valid
        exact ⟨⟨List.mem_of_find?_eq_some found, incumbent, atSlot, valid.2⟩, fun _ _ => congrArg some valid.1.symm⟩
    | rotate slot =>
      have valid := List.find?_some found
      simp only [Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at valid
      exact ⟨⟨List.mem_of_find?_eq_some found, incumbent, atSlot, valid.2⟩, fun _ impossible => by cases impossible⟩

private theorem preflight_ok {obs laneTimeout cause target}
    (ok : preflight obs laneTimeout = .ok (cause, target)) :
    due obs.status laneTimeout = some cause ∧ destination obs cause = some target ∧
      obs.activeCopy = false ∧ obs.majority ≤ obs.quietMembers.length := by
  unfold preflight at ok
  split at ok
  · split at ok <;> contradiction
  · rename_i selected causeEq
    split at ok
    · contradiction
    · split at ok
      · contradiction
      · rename_i candidate destEq
        split at ok
        · contradiction
        · rename_i inactive
          split at ok
          · contradiction
          · rename_i enough
            cases ok
            exact ⟨causeEq, destEq, Bool.eq_false_iff.mpr inactive, Nat.le_of_not_gt enough⟩

private theorem preflight_error_kind {obs laneTimeout verdict}
    (err : preflight obs laneTimeout = .error verdict) :
    verdict = .healthy ∨ verdict = .discard obs.orphans ∨ verdict = .lost ∨
      verdict = .degraded ∨ verdict = .active ∨ verdict = .unknown := by
  unfold preflight at err
  split at err
  · split at err <;> simp_all
  · split at err
    · simp_all
    · split at err
      · simp_all
      · split at err
        · simp_all
        · split at err <;> simp_all

private theorem decide_move {obs laneTimeout retries cause keeper}
    (result : decideRepair obs laneTimeout retries = .reconfigure cause keeper) :
    ∃ target, preflight obs laneTimeout = .ok (cause, target) ∧ keeper = target.1.keeper := by
  unfold decideRepair at result
  split at result
  · have kind := preflight_error_kind (by assumption)
    rcases kind with h | h | h | h | h | h <;> simp_all
  · rename_i move ok
    rcases move with ⟨selected, target⟩
    unfold choose at result
    split at result
    · cases result
      exact ⟨target, ok, rfl⟩
    · contradiction
    · contradiction
    · split at result <;> contradiction
    · contradiction
    · split at result
      · contradiction
      · split at result <;> contradiction

/-- TR1. Both the writer and custodian move only the first due slot. -/
theorem move_has_cause {obs laneTimeout retries cause keeper}
    (moved : decideRepair obs laneTimeout retries = .reconfigure cause keeper) :
    due obs.status laneTimeout = some cause := by
  obtain ⟨_, ok, _⟩ := decide_move moved
  exact (preflight_ok ok).1

/-- TR2. A lost copy uses the selected, enrolled spare and preserves the domain rule.
Rotation instead keeps the keeper id and replaces its key. -/
theorem spare_valid {obs laneTimeout retries cause keeper}
    (moved : decideRepair obs laneTimeout retries = .reconfigure cause keeper) :
    ∃ candidate, candidate.1.keeper = keeper ∧ PlacementValid obs cause candidate ∧
      (∀ slot, cause = .lost slot → obs.spare = some keeper) := by
  obtain ⟨target, ok, rfl⟩ := decide_move moved
  exact ⟨target, rfl, destination_valid (preflight_ok ok).2.1⟩

/-- TR3. Neither lack of usable copies nor lack of a valid destination can open a seal. -/
theorem no_useless_seal {obs laneTimeout retries cause}
    (needed : due obs.status laneTimeout = some cause) :
    (obs.usable laneTimeout < obs.majority → decideRepair obs laneTimeout retries = .lost) ∧
    (obs.majority ≤ obs.usable laneTimeout → destination obs cause = none →
      decideRepair obs laneTimeout retries = .degraded) := by
  constructor
  · intro tooFew
    simp [decideRepair, preflight, needed, tooFew]
  · intro enough noDestination
    simp [decideRepair, preflight, needed, Nat.not_lt_of_ge enough, noDestination]

private theorem decide_seal {obs laneTimeout retries epoch}
    (result : decideRepair obs laneTimeout retries = .seal epoch) :
    (∃ move, preflight obs laneTimeout = .ok move) ∧
      obs.last = none ∧ obs.attempt = none ∧
      epoch = obs.observedEpochs.foldl max 0 + 1 := by
  unfold decideRepair at result
  split at result
  · have kind := preflight_error_kind (by assumption)
    rcases kind with h | h | h | h | h | h <;> simp_all
  · rename_i move ok
    unfold choose at result
    split at result
    · contradiction
    · contradiction
    · contradiction
    · split at result <;> contradiction
    · contradiction
    · rename_i fresh
      split at result
      · contradiction
      · rename_i noAttempt
        split at result
        · cases result
          exact ⟨⟨move, ok⟩, fresh, by cases h : obs.attempt <;> simp_all, rfl⟩
        · contradiction

/-- TR4. Count distinct governing keepers, each backed by a responding probe.
Any active answering copy, including a learner, vetoes the decision. -/
theorem quiet_evidence {obs laneTimeout retries epoch}
    (sealed : decideRepair obs laneTimeout retries = .seal epoch) :
    obs.majority ≤ obs.quietMembers.length ∧ obs.quietMembers.Nodup ∧
      (∀ keeper ∈ obs.quietMembers,
        keeper ∈ (members obs.governing).map Member.keeper ∧
        ∃ probe ∈ obs.probes, ∃ view, probe.keeper = keeper ∧
          probe.view = some view ∧ obs.quietMs ≤ view.idleMs) ∧
      (∀ probe ∈ obs.probes, ∀ view, probe.view = some view → obs.quietMs ≤ view.idleMs) := by
  obtain ⟨⟨⟨cause, target⟩, ok⟩, _⟩ := decide_seal sealed
  obtain ⟨_, _, inactive, enough⟩ := preflight_ok ok
  have distinct : ((members obs.governing).map Member.keeper).Nodup := by
    by_cases distinct : ((members obs.governing).map Member.keeper).Nodup
    · exact distinct
    · simp [Observation.quietMembers, distinct, Observation.majority] at enough
  refine ⟨enough, by simpa [Observation.quietMembers, distinct] using
    (List.filter_sublist ..).nodup distinct, ?_, ?_⟩
  · intro keeper present
    simp only [Observation.quietMembers, ite_eq_left distinct] at present
    obtain ⟨member, witness⟩ := List.mem_filter.mp present
    obtain ⟨probe, probed, responds⟩ := List.any_eq_true.mp witness
    simp only [Bool.and_eq_true, beq_iff_eq] at responds
    cases reply : probe.view with
    | none => simp [reply] at responds
    | some view =>
      exact ⟨member, probe, probed, view, responds.1, reply,
        by simpa [reply] using responds.2⟩
  · intro probe probed view reply
    have := List.any_eq_false.mp inactive probe probed
    simpa [reply] using this

private theorem le_foldl_max {epoch : Nat} {xs : List Nat} (present : epoch ∈ xs) (start : Nat) :
    epoch ≤ xs.foldl max start := by
  have accumulator (input : List Nat) (base : Nat) : base ≤ input.foldl max base := by
    induction input generalizing base with
    | nil => exact Nat.le_refl base
    | cons x rest ih => exact Nat.le_trans (Nat.le_max_left _ _) (ih (max base x))
  induction xs generalizing start with
  | nil => simp at present
  | cons x rest ih =>
    rcases List.mem_cons.mp present with rfl | inRest
    · exact Nat.le_trans (Nat.le_max_right _ _) (accumulator rest (max start epoch))
    · exact ih inRest (max start x)

/-- TR5. Include every observed promise, even those from non-voters. -/
theorem seal_above_observed {obs laneTimeout retries epoch}
    (sealed : decideRepair obs laneTimeout retries = .seal epoch) :
    ∀ earlier ∈ obs.observedEpochs, earlier < epoch := by
  intro earlier seen
  have eq := (decide_seal sealed).2.2.2
  rw [eq]
  exact Nat.lt_succ_of_le (le_foldl_max seen 0)

/-- TR6. A second fresh ballot requires a new decision sequence. Unavailable
may only send the same stored attempt while its retry budget remains. -/
theorem no_duel {obs laneTimeout retries} :
    (∀ epoch, decideRepair obs laneTimeout retries = .seal epoch →
      obs.last = none ∧ obs.attempt = none) ∧
    (decideRepair obs laneTimeout retries = .retrySame →
      obs.last = some .unavailable ∧ 0 < retries ∧ obs.attempt.isSome = true) ∧
    (∀ cause target, preflight obs laneTimeout = .ok (cause, target) →
      obs.last = some .unavailable →
      decideRepair obs laneTimeout retries = .retrySame ∨
        decideRepair obs laneTimeout retries = .unknown) := by
  refine ⟨fun _ sealed => ⟨(decide_seal sealed).2.1, (decide_seal sealed).2.2.1⟩, ?_, ?_⟩
  · intro retry
    unfold decideRepair at retry
    split at retry
    · have kind := preflight_error_kind (by assumption)
      rcases kind with h | h | h | h | h | h <;> simp_all
    · unfold choose at retry
      split at retry
      · contradiction
      · contradiction
      · contradiction
      · rename_i unavailable
        split at retry
        · rename_i permitted
          exact ⟨unavailable, by simpa using permitted⟩
        · contradiction
      · contradiction
      · split at retry
        · contradiction
        · split at retry <;> contradiction
  · intro cause target ready unavailable
    simp only [decideRepair, ready, choose, unavailable]
    split <;> simp

private theorem dueFrom_none {status laneTimeout first} :
    dueFrom laneTimeout first status = none ↔
      ∀ i value, status[i]? = some value → statusDue laneTimeout (first + i) value = none := by
  induction status generalizing first with
  | nil => simp [dueFrom]
  | cons status rest ih =>
    cases h : statusDue laneTimeout first status with
    | none =>
      simp only [dueFrom, h, ih]
      constructor
      · intro healthy i value present
        cases i with
        | zero =>
          simp at present
          simpa [← present] using h
        | succ i =>
          simpa [Nat.add_assoc, Nat.add_comm 1 i] using
            healthy i value (by simpa using present)
      · intro healthy i value present
        simpa [Nat.add_assoc, Nat.add_comm 1 i] using
          healthy (i + 1) value (by simpa using present)
    | some cause =>
      simp only [dueFrom, h, reduceCtorEq, false_iff]
      intro healthy
      simpa [h] using healthy 0 status rfl

private theorem statusDue_slot {laneTimeout base : Nat} {status : MemberStatus} {cause : Due}
    (found : statusDue laneTimeout base status = some cause) : cause.slot = base := by
  cases status <;> simp [statusDue] at found
  · rw [← found.2]
    rfl
  all_goals rw [← found]; rfl

private theorem dueFrom_selected {status laneTimeout first cause}
    (selected : dueFrom laneTimeout first status = some cause) :
    ∃ i value, status[i]? = some value ∧ cause.slot = first + i ∧
      statusDue laneTimeout (first + i) value = some cause := by
  induction status generalizing first with
  | nil => simp [dueFrom] at selected
  | cons status rest ih =>
    cases h : statusDue laneTimeout first status with
    | none =>
      obtain ⟨i, value, present, slot, needed⟩ := ih (by simpa [dueFrom, h] using selected)
      exact ⟨i + 1, value, by simpa using present, by omega, by
        simpa [Nat.add_assoc, Nat.add_comm 1 i] using needed⟩
    | some current =>
      have : current = cause := by simpa [dueFrom, h] using selected
      subst current
      exact ⟨0, status, rfl, statusDue_slot h, h⟩

/-- TR7. Absence of a cause means that every lane is below the trigger.
A cause identifies a lane whose observed status justifies its kind. -/
theorem loss_complete {status : List MemberStatus} {laneTimeout} :
    (due status laneTimeout = none ↔
      ∀ (i : Nat) (value : MemberStatus), status[i]? = some value →
        value = .healthy ∨ ∃ elapsed < laneTimeout, value = .silent elapsed) ∧
    (∀ cause, due status laneTimeout = some cause →
      ∃ value, status[cause.slot]? = some value ∧
        statusDue laneTimeout cause.slot value = some cause) := by
  constructor
  · rw [due, dueFrom_none]
    constructor <;> intro all i value present
    · have h := all i value present
      cases value <;> simp_all [statusDue, Nat.not_le]
    · have h := all i value present
      rcases h with rfl | ⟨elapsed, early, rfl⟩
      · rfl
      · simp [statusDue, Nat.not_le_of_lt early]
  · intro cause selected
    obtain ⟨i, value, statusAt, slot, triggered⟩ := dueFrom_selected selected
    exact ⟨value, by simpa [slot] using statusAt, by simpa [slot] using triggered⟩

def laneStatus (behind : Bool) (silentMs : Nat) : MemberStatus :=
  if behind then .silent silentMs else .healthy

def writerWatch (status : List MemberStatus) (laneTimeout : Nat) : Option Due :=
  due status laneTimeout

/-- TR8. Writer and custodian use the same trigger; silence on a caught-up lane
is never a reason to move that member. -/
theorem shared_trigger (status : List MemberStatus) (laneTimeout elapsed slot : Nat) :
    writerWatch status laneTimeout = due status laneTimeout ∧
    statusDue laneTimeout slot (laneStatus false elapsed) = none := ⟨rfl, rfl⟩

namespace Decide

abbrev decide := decideRepair
abbrev due := Takeover.due
abbrev preflight := Takeover.preflight
abbrev choose := Takeover.choose

end Decide

/-- Starting an attempt retains the probe evidence and records its full retry key. -/
def startAttempt (obs : Observation) (epoch proposal : Nat) : Observation :=
  {obs with attempt := some (epoch, proposal), last := none}

/-- All subsequent decisions on this attempt have the same ballot.
An unavailable response can retry it but cannot choose a fresh epoch. -/
theorem attempt_never_reseals (obs : Observation) (laneTimeout retries freshEpoch proposal : Nat)
    (last : Option SealOutcome) (anotherEpoch : Nat) :
    decideRepair {startAttempt obs freshEpoch proposal with last} laneTimeout retries ≠ .seal anotherEpoch := by
  intro sealed
  have none := (no_duel.1 anotherEpoch sealed).2
  simp [startAttempt] at none

private theorem dueFrom_first {statuses : List MemberStatus} {laneTimeout base : Nat} {cause : Due}
    (selected : dueFrom laneTimeout base statuses = some cause) :
    ∀ i value, statuses[i]? = some value → base + i < cause.slot →
      statusDue laneTimeout (base + i) value = none := by
  induction statuses generalizing base with
  | nil => simp
  | cons status rest ih =>
    cases picked : statusDue laneTimeout base status with
    | none =>
      have chosen : dueFrom laneTimeout (base + 1) rest = some cause := by
        simpa [dueFrom, picked] using selected
      intro i value present before
      cases i with
      | zero =>
        simp at present
        simpa [← present] using picked
      | succ i =>
        have item : rest[i]? = some value := by simpa using present
        have earlier : base + 1 + i < cause.slot := by omega
        simpa [Nat.add_assoc, Nat.add_comm 1 i] using ih chosen i value item earlier
    | some first =>
      have current : first = cause := by simpa [dueFrom, picked] using selected
      subst first
      have slot := statusDue_slot picked
      intro i value present earlier
      omega

/-- The selected slot is the first trigger in governing ensemble order. -/
theorem earliest_due {status : List MemberStatus} {laneTimeout : Nat} {cause : Due}
    (selected : due status laneTimeout = some cause) :
    ∀ i value, status[i]? = some value → i < cause.slot →
      statusDue laneTimeout i value = none := by
  intro i value present earlier
  simpa using dueFrom_first selected i value present (by simpa using earlier)

end Logkeeper.Takeover
