namespace Logkeeper.Feed.IdleWatermark

/-! LKVIEW-IDLE-WATERMARK: certify a new view without an advance.

A projection of `server/src/forwarding.rs`: `Route::start` spawns one
`source_lane` per ranked owner of the route's signed epoch; `source_lane`
samples a source cut and calls `try_deliver_cut` before it ever waits for WAL
work, and after a failed sample or delivery it sleeps and samples again;
`drain_routes` retries `try_deliver_cut` on one fixed cut per owner.

An attempt is one `try_deliver_cut` call. `samples i` is the result of the
lane's `i`-th `sample_source_cut` (`none` for a failed sample or join) and
`delivered i` whether its `i`-th attempt ended in `WatermarkDelivered`. The
`fuel` bound only makes the infinite retry loops finite for the model. -/

/-- One forwarding attempt: the ranked owner, the epoch of the route's
`AdvanceForwarder`, and the cut. -/
structure Send (C : Type) where
  owner : Nat
  epoch : Nat
  cut : C

/-- The inner loop of `source_lane` from attempt `i`. -/
def sourceAttempts {C : Type} (owner epoch : Nat) (samples : Nat → Option C) (delivered : Nat → Bool) :
    Nat → Nat → List (Send C)
  | _, 0 => []
  | i, fuel + 1 =>
    match samples i with
    | none => sourceAttempts owner epoch samples delivered (i + 1) fuel
    | some cut =>
      ⟨owner, epoch, cut⟩ ::
        (match delivered i with
        | true => []
        | false => sourceAttempts owner epoch samples delivered (i + 1) fuel)

theorem sourceAttempts_none {C : Type} {owner epoch : Nat} {samples : Nat → Option C}
    {delivered : Nat → Bool} {i : Nat} (fuel : Nat) (failed : samples i = none) :
    sourceAttempts owner epoch samples delivered i (fuel + 1) =
      sourceAttempts owner epoch samples delivered (i + 1) fuel := by
  simp only [sourceAttempts, failed]

theorem sourceAttempts_some {C : Type} {owner epoch : Nat} {samples : Nat → Option C}
    {delivered : Nat → Bool} {i : Nat} {cut : C} (fuel : Nat) (sampled : samples i = some cut) :
    sourceAttempts owner epoch samples delivered i (fuel + 1) =
      ⟨owner, epoch, cut⟩ ::
        (match delivered i with
        | true => []
        | false => sourceAttempts owner epoch samples delivered (i + 1) fuel) := by
  simp only [sourceAttempts, sampled]

/-- Every attempt of a lane goes to its own owner under the route's epoch
with a cut sampled no earlier than the lane's current attempt. -/
theorem every_send_uses_the_route_epoch {C : Type} {owner epoch : Nat} {samples : Nat → Option C}
    {delivered : Nat → Bool} : ∀ (fuel i : Nat), ∀ s ∈ sourceAttempts owner epoch samples delivered i fuel,
      s.owner = owner ∧ s.epoch = epoch ∧ ∃ j, i ≤ j ∧ samples j = some s.cut := by
  intro fuel
  induction fuel with
  | zero => intro i s mem; simp [sourceAttempts] at mem
  | succ fuel ih =>
    intro i s mem
    cases sampled : samples i with
    | none =>
      rewrite [sourceAttempts_none fuel sampled] at mem
      obtain ⟨o, e, j, later, at_j⟩ := ih (i + 1) s mem
      exact ⟨o, e, j, by omega, at_j⟩
    | some cut =>
      rewrite [sourceAttempts_some fuel sampled] at mem
      rcases List.mem_cons.mp mem with first | rest
      · rewrite [first]; exact ⟨rfl, rfl, i, Nat.le_refl _, sampled⟩
      · cases ok : delivered i with
        | true => rewrite [ok] at rest; simp at rest
        | false =>
          rewrite [ok] at rest
          obtain ⟨o, e, j, later, at_j⟩ := ih (i + 1) s rest
          exact ⟨o, e, j, by omega, at_j⟩

/-- A newly applied route attempts delivery at once: its first successful
sample is sent before the lane waits for any WAL work. -/
theorem idle_route_delivers_at_once {C : Type} {owner epoch : Nat} {samples : Nat → Option C}
    {delivered : Nat → Bool} {i : Nat} {cut : C} (fuel : Nat) (sampled : samples i = some cut) :
    (sourceAttempts owner epoch samples delivered i (fuel + 1)).head? = some ⟨owner, epoch, cut⟩ := by
  rewrite [sourceAttempts_some fuel sampled]
  rfl

/-- After a failed delivery the next attempt carries a freshly sampled cut. -/
theorem failed_delivery_resamples {C : Type} {owner epoch : Nat} {samples : Nat → Option C}
    {delivered : Nat → Bool} {i : Nat} {cut next : C} (fuel : Nat) (sampled : samples i = some cut)
    (failed : delivered i = false) (resampled : samples (i + 1) = some next) :
    (sourceAttempts owner epoch samples delivered i (fuel + 1 + 1)).take 2 =
      [⟨owner, epoch, cut⟩, ⟨owner, epoch, next⟩] := by
  rewrite [sourceAttempts_some (fuel + 1) sampled, failed]
  show List.take 2 (⟨owner, epoch, cut⟩ :: sourceAttempts owner epoch samples delivered (i + 1) (fuel + 1)) = _
  rewrite [sourceAttempts_some fuel resampled]
  rfl

/-- A delivered watermark ends the retry loop until new WAL work. -/
theorem delivered_cut_ends_the_turn {C : Type} {owner epoch : Nat} {samples : Nat → Option C}
    {delivered : Nat → Bool} {i : Nat} {cut : C} (fuel : Nat) (sampled : samples i = some cut)
    (ok : delivered i = true) :
    sourceAttempts owner epoch samples delivered i (fuel + 1) = [⟨owner, epoch, cut⟩] := by
  rewrite [sourceAttempts_some fuel sampled, ok]
  rfl

/-! ## Drain: one fixed final cut -/

/-- `drain_routes` for one owner: retry the same final cut until delivered. -/
def drainAttempts {C : Type} (owner epoch : Nat) (cut : C) (delivered : Nat → Bool) : Nat → Nat → List (Send C)
  | _, 0 => []
  | i, fuel + 1 =>
    ⟨owner, epoch, cut⟩ ::
      (match delivered i with
      | true => []
      | false => drainAttempts owner epoch cut delivered (i + 1) fuel)

theorem drain_retries_its_fixed_cut {C : Type} {owner epoch : Nat} {cut : C} {delivered : Nat → Bool} :
    ∀ (fuel i : Nat), ∀ s ∈ drainAttempts owner epoch cut delivered i fuel,
      s.owner = owner ∧ s.epoch = epoch ∧ s.cut = cut := by
  intro fuel
  induction fuel with
  | zero => intro i s mem; simp [drainAttempts] at mem
  | succ fuel ih =>
    intro i s mem
    simp only [drainAttempts] at mem
    rcases List.mem_cons.mp mem with first | rest
    · rewrite [first]; exact ⟨rfl, rfl, rfl⟩
    · cases ok : delivered i with
      | true => rewrite [ok] at rest; simp at rest
      | false => rewrite [ok] at rest; exact ih (i + 1) s rest

/-- An undelivered drain cut is retried on every turn. -/
theorem drain_keeps_retrying {C : Type} {owner epoch : Nat} {cut : C} {delivered : Nat → Bool}
    (never : ∀ k, delivered k = false) : ∀ (fuel i : Nat),
      (drainAttempts owner epoch cut delivered i fuel).length = fuel := by
  intro fuel
  induction fuel with
  | zero => intro i; rfl
  | succ fuel ih =>
    intro i
    simp only [drainAttempts, never i, List.length_cons, ih (i + 1)]

/-! ## Owners deliver independently -/

/-- `Route::start`: one lane per ranked owner, each sampling and delivering on
its own. -/
def routeLanes {C : Type} (owners : List Nat) (epoch : Nat) (samples : Nat → Nat → Option C)
    (delivered : Nat → Nat → Bool) (fuel : Nat) : List (List (Send C)) :=
  owners.map (fun owner => sourceAttempts owner epoch (samples owner) (delivered owner) 0 fuel)

/-- A stalled owner cannot delay another owner's first attempt: each ranked
owner's lane attempts its own first sampled cut under the route's epoch,
whatever any other owner answers. -/
theorem each_owner_attempts_independently {C : Type} {owners : List Nat} {epoch : Nat}
    {samples : Nat → Nat → Option C} {delivered : Nat → Nat → Bool} {fuel : Nat}
    {owner : Nat} (ranked : owner ∈ owners) {cut : C} (sampled : samples owner 0 = some cut) :
    ∃ lane ∈ routeLanes owners epoch samples delivered (fuel + 1),
      lane.head? = some ⟨owner, epoch, cut⟩ := by
  refine ⟨sourceAttempts owner epoch (samples owner) (delivered owner) 0 (fuel + 1), ?_,
    idle_route_delivers_at_once fuel sampled⟩
  exact List.mem_map.mpr ⟨owner, ranked, rfl⟩

/-- A lane depends only on its own owner's samples and replies. -/
theorem lane_ignores_other_owners {C : Type} {owner epoch fuel : Nat}
    {samples samples' : Nat → Nat → Option C} {delivered delivered' : Nat → Nat → Bool}
    (sameSamples : samples owner = samples' owner) (sameReplies : delivered owner = delivered' owner) :
    sourceAttempts owner epoch (samples owner) (delivered owner) 0 fuel =
      sourceAttempts owner epoch (samples' owner) (delivered' owner) 0 fuel := by
  rewrite [sameSamples, sameReplies]
  rfl

/-- `try_deliver_cut` holds a capacity permit for one turn, cut off at `TURN`. -/
def permitHold (turn response : Nat) : Nat := min response turn

theorem permit_hold_is_bounded (turn response : Nat) : permitHold turn response ≤ turn :=
  Nat.min_le_right response turn

/-! ## Mutation controls -/

section Controls

/-- Wait for an Append to certify the route. -/
def waitingLane (walWork : Bool) (owner epoch : Nat) (samples : Nat → Option Nat) (delivered : Nat → Bool)
    (fuel : Nat) : List (Send Nat) :=
  if walWork then sourceAttempts owner epoch samples delivered 0 fuel else []

/-- Retry a failed idle watermark from the original sample. -/
def staleAttempts (owner epoch : Nat) (samples : Nat → Option Nat) (delivered : Nat → Bool) : Nat → Nat → List (Send Nat)
  | _, 0 => []
  | i, fuel + 1 =>
    match samples 0 with
    | none => []
    | some cut =>
      ⟨owner, epoch, cut⟩ ::
        (match delivered i with
        | true => []
        | false => staleAttempts owner epoch samples delivered (i + 1) fuel)

/-- Resample a drain cut. -/
def resampledDrain (owner epoch : Nat) (samples : Nat → Nat) (delivered : Nat → Bool) : Nat → Nat → List (Send Nat)
  | _, 0 => []
  | i, fuel + 1 =>
    ⟨owner, epoch, samples i⟩ ::
      (match delivered i with
      | true => []
      | false => resampledDrain owner epoch samples delivered (i + 1) fuel)

/-- One loop over owners: a later owner is driven only after the earlier
owner's watermark was delivered. -/
def sequentialLanes (epoch : Nat) (samples : Nat → Nat → Option Nat) (delivered : Nat → Nat → Bool)
    (fuel : Nat) : List Nat → List (Send Nat)
  | [] => []
  | owner :: rest =>
    let lane := sourceAttempts owner epoch (samples owner) (delivered owner) 0 fuel
    lane ++ (if lane.length < fuel then sequentialLanes epoch samples delivered fuel rest else [])

theorem control_idle_wal :
    (sourceAttempts 1 3 (fun i => some (i + 10)) (fun _ => true) 0 2).map Send.cut = [10] ∧
      (waitingLane false 1 3 (fun i => some (i + 10)) (fun _ => true) 2).map Send.cut = [] := by
  decide

theorem control_stale_retry :
    (sourceAttempts 1 3 (fun i => some (i + 10)) (fun i => decide (i = 1)) 0 3).map Send.cut = [10, 11] ∧
      (staleAttempts 1 3 (fun i => some (i + 10)) (fun i => decide (i = 1)) 0 3).map Send.cut = [10, 10] := by
  decide

theorem control_previous_epoch :
    let mutant : List (Send Nat) := sourceAttempts 1 2 (fun i => some i) (fun _ => true) 0 1
    mutant.map Send.epoch = [2] ∧ ¬ (∀ s ∈ mutant, s.epoch = 3) := by
  decide

theorem control_resampled_drain :
    (drainAttempts 1 3 7 (fun i => decide (i = 1)) 0 3).map Send.cut = [7, 7] ∧
      (resampledDrain 1 3 (fun i => i + 7) (fun i => decide (i = 1)) 0 3).map Send.cut = [7, 8] := by
  decide

theorem control_stalled_lane :
    let samples : Nat → Nat → Option Nat := fun _ i => some i
    let delivered : Nat → Nat → Bool := fun owner _ => decide (owner = 2)
    ((routeLanes [1, 2] 3 samples delivered 2).map (List.map Send.owner)) = [[1, 1], [2]] ∧
      (sequentialLanes 3 samples delivered 2 [1, 2]).map Send.owner = [1, 1] := by
  decide

end Controls

end Logkeeper.Feed.IdleWatermark
