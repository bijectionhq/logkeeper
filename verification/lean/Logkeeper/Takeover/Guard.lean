import Logkeeper.Kernel.Quorum
import Logkeeper.Takeover.Clock

namespace Logkeeper.Takeover

open Kernel

/-- Local events relevant to fencing. Discard advances the ghost promise even
though the departing copy loses its vote. Loss never revives a retired key. -/
inductive LocalEvent where
  | grant (ballot : Ballot) (requiredQuiet : Nat)
  | accept (ballot : Ballot)
  | confirm (ballot : Ballot)
  | discard (ballot : Ballot)
  | touch
  | idle
  deriving DecidableEq

structure LocalFrame where
  now : Nat
  touched : Nat
  promise : Option Ballot

structure GrantEffect (quiet : Nat) (before after : LocalFrame) (b : Ballot) (required : Nat) : Prop where
  fence : FenceAdmits before.promise b
  admits : before.promise = none ∨ before.promise = some b ∨ required ≤ idleMs after.now before.touched
  custodyThreshold : b.tenure = .custody → required = quiet
  promised : after.promise = some b
  touched : after.touched = after.now

def LocalStep (quiet : Nat) (before after : LocalFrame) (event : LocalEvent) : Prop :=
  before.touched ≤ before.now ∧ before.now ≤ after.now ∧
  match event with
  | .grant b required => GrantEffect quiet before after b required
  | .accept b | .confirm b => before.promise = some b ∧
      after.promise = some b ∧ after.touched = after.now
  | .discard b => FenceAdmits before.promise b ∧
      after.promise = some b ∧ after.touched = before.touched
  | .touch => after.promise = before.promise ∧ after.touched = after.now
  | .idle => after.promise = before.promise ∧ after.touched = before.touched

structure LocalRun (quiet : Nat) where
  frame : Nat → LocalFrame
  event : Nat → LocalEvent
  step : ∀ i, LocalStep quiet (frame i) (frame (i + 1)) (event i)

private theorem local_le_all {value : Nat → Nat}
    (next : ∀ i, value i ≤ value (i + 1)) {i j : Nat} (h : i ≤ j) :
    value i ≤ value j := by
  induction j with
  | zero =>
    have : i = 0 := by omega
    simp [this]
  | succ j ih =>
    by_cases earlier : i ≤ j
    · exact Nat.le_trans (ih earlier) (next j)
    · have : i = j + 1 := by omega
      simp [this]

theorem LocalRun.touched_monotone {quiet : Nat} (run : LocalRun quiet) {i j : Nat}
    (h : i ≤ j) : (run.frame i).touched ≤ (run.frame j).touched := by
  apply local_le_all (fun index => ?_) h
  have ⟨clockValid, clockRuns, effect⟩ := run.step index
  cases event : run.event index <;> simp only [event] at effect
  · rw [effect.touched]
    omega
  · rw [effect.2.2]
    omega
  · rw [effect.2.2]
    omega
  · simp [effect.2.2]
  · rw [effect.2]
    omega
  · simp [effect.2]

private def promiseRank (frame : LocalFrame) : Nat :=
  (frame.promise.map (fun b => b.epoch + 1)).getD 0

private theorem fence_rank {before after : LocalFrame} {b : Ballot}
    (allowed : FenceAdmits before.promise b) (promised : after.promise = some b) :
    promiseRank before ≤ promiseRank after := by
  cases present : before.promise with
  | none => simp [promiseRank, present]
  | some older =>
    simp [FenceAdmits, present] at allowed
    rcases allowed with lower | rfl
    · simp [promiseRank, present, promised]
      omega
    · simp [promiseRank, present, promised]

private theorem promiseRank_monotone {quiet : Nat} (run : LocalRun quiet) {i j : Nat}
    (h : i ≤ j) : promiseRank (run.frame i) ≤ promiseRank (run.frame j) := by
  apply local_le_all (fun index => ?_) h
  have effect := (run.step index).2.2
  cases event : run.event index <;> simp only [event] at effect
  · exact fence_rank effect.fence effect.promised
  · simp [promiseRank, effect.1, effect.2.1]
  · simp [promiseRank, effect.1, effect.2.1]
  · exact fence_rank effect.1 effect.2.1
  · simp [promiseRank, effect.1]
  · simp [promiseRank, effect.1]

def Granted {quiet : Nat} (run : LocalRun quiet) (index : Nat) (b : Ballot) : Prop :=
  ∃ required, run.event index = .grant b required

def BallotActivity {quiet : Nat} (run : LocalRun quiet) (index : Nat) (b : Ballot) : Prop :=
  run.event index = .accept b ∨ run.event index = .confirm b ∨ Granted run index b

/-- A quorum records the first local admission of its ballot. An identical
retry uses that admission and does not have to pass the guard a second time. -/
def FreshGrantWith {quiet : Nat} (run : LocalRun quiet) (index : Nat) (b : Ballot)
    (required : Nat) : Prop :=
  run.event index = .grant b required ∧ (run.frame index).promise ≠ some b

def FreshGrant {quiet : Nat} (run : LocalRun quiet) (index : Nat) (b : Ballot) : Prop :=
  ∃ required, FreshGrantWith run index b required

private theorem activity_state {quiet : Nat} {run : LocalRun quiet} {i : Nat} {b : Ballot}
    (recent : BallotActivity run i b) :
    (run.frame (i + 1)).promise = some b ∧
    (run.frame (i + 1)).touched = (run.frame (i + 1)).now := by
  have effect := (run.step i).2.2
  rcases recent with event | event | ⟨required, event⟩ <;> rw [event] at effect
  · exact effect.2
  · exact effect.2
  · exact ⟨effect.promised, effect.touched⟩

/-- Fresh higher ballots respect the quiet threshold used by their own
Promise request, measured from earlier activity on this keeper. -/
theorem local_guard_gap {quiet required : Nat} {run : LocalRun quiet}
    {a g : Nat} {old newer : Ballot}
    (activity : BallotActivity run a old) (grant : FreshGrantWith run g newer required)
    (laterEpoch : old.epoch < newer.epoch) :
    a < g ∧ required ≤ (run.frame (g + 1)).now - (run.frame (a + 1)).now := by
  obtain ⟨oldPromise, reset⟩ := activity_state activity
  have guards := (run.step g).2.2
  rw [grant.1] at guards
  have earlier : a < g := by
    by_cases before : g < a
    · have rank := promiseRank_monotone run (show g + 1 ≤ a + 1 by omega)
      simp [promiseRank, guards.promised, oldPromise] at rank
      omega
    · have noTie : g ≠ a := by
        intro same
        have newPromise := guards.promised
        rw [same, oldPromise] at newPromise
        have ballots := Option.some.inj newPromise
        simp [ballots] at laterEpoch
      omega
  have beforePromise : (run.frame g).promise ≠ none := by
    intro vacant
    have rank := promiseRank_monotone run (show a + 1 ≤ g by omega)
    simp [promiseRank, oldPromise, vacant] at rank
  have quietNow := guards.admits
  simp [grant.2, beforePromise, idleMs] at quietNow
  have touched := run.touched_monotone (show a + 1 ≤ g by omega)
  rw [reset] at touched
  exact ⟨earlier, Nat.le_trans quietNow (Nat.sub_le_sub_left touched _)⟩

/-- Custody uses the immutable stream threshold independently of the caller. -/
theorem local_custody_gap {quiet : Nat} {run : LocalRun quiet} {a g : Nat} {old newer : Ballot}
    (activity : BallotActivity run a old) (grant : FreshGrant run g newer)
    (laterEpoch : old.epoch < newer.epoch) (custody : newer.tenure = .custody) :
    a < g ∧ quiet ≤ (run.frame (g + 1)).now - (run.frame (a + 1)).now := by
  obtain ⟨required, admitted⟩ := grant
  have guards := (run.step g).2.2
  rw [admitted.1] at guards
  have bound := local_guard_gap activity admitted laterEpoch
  simpa [guards.custodyThreshold custody] using bound

/-- The selected support belongs to a single named ensemble. Evidence about an
older commit uses its governing quorum, not an arbitrary previous roster. -/
structure QuorumEvents {quiet : Nat} (runs : KeeperId → LocalRun quiet)
    (ensemble : List KeeperId) (event : (run : LocalRun quiet) → Nat → Prop) where
  votes : KeeperId → Bool
  atIndex : KeeperId → Nat
  majority : Majority ensemble votes
  occurs : ∀ keeper ∈ ensemble, votes keeper = true → event (runs keeper) (atIndex keeper)

section Quorum
variable {quiet : Nat} {runs : KeeperId → LocalRun quiet} {ensemble : List KeeperId}
variable {old newer : Ballot}

/-- The guarded Writer uses the same local fence and activity order.
This theorem states the window enforced by the actual admitted request. -/
theorem guarded_writer_quiet_window {required : Nat}
    (prior : QuorumEvents runs ensemble (fun run index => BallotActivity run index old))
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrantWith run index newer required))
    (rises : old.epoch < newer.epoch) :
    ∃ k ∈ ensemble, prior.votes k = true ∧ grant.votes k = true ∧
      prior.atIndex k < grant.atIndex k ∧ required ≤
        ((runs k).frame (grant.atIndex k + 1)).now - ((runs k).frame (prior.atIndex k + 1)).now := by
  obtain ⟨k, member, votesOld, votesNew⟩ :=
    majorities_overlap ensemble prior.votes grant.votes prior.majority grant.majority
  exact ⟨k, member, votesOld, votesNew, local_guard_gap
    (prior.occurs k member votesOld) (grant.occurs k member votesNew) rises⟩

private theorem quorum_gap
    {oldEvent : (run : LocalRun quiet) → Nat → Prop}
    (prior : QuorumEvents runs ensemble oldEvent)
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index newer))
    (active : ∀ run index, oldEvent run index → BallotActivity run index old)
    (rises : old.epoch < newer.epoch) (custody : newer.tenure = .custody) :
    ∃ k ∈ ensemble, prior.votes k = true ∧ grant.votes k = true ∧
      prior.atIndex k < grant.atIndex k ∧ quiet ≤
        ((runs k).frame (grant.atIndex k + 1)).now - ((runs k).frame (prior.atIndex k + 1)).now := by
  obtain ⟨k, member, votesOld, votesNew⟩ :=
    majorities_overlap ensemble prior.votes grant.votes prior.majority grant.majority
  exact ⟨k, member, votesOld, votesNew, local_custody_gap
    (active _ _ (prior.occurs k member votesOld)) (grant.occurs k member votesNew) rises custody⟩

/-- TQ1. Same-quorum intersection gives the local accept that preceded a fence. -/
theorem custody_fences_only_quiet
    (commit : QuorumEvents runs ensemble (fun run index => run.event index = .accept old))
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index newer))
    (rises : old.epoch < newer.epoch) (custody : newer.tenure = .custody) :
    ∃ k ∈ ensemble, commit.votes k = true ∧ grant.votes k = true ∧
      commit.atIndex k < grant.atIndex k ∧ quiet ≤
        ((runs k).frame (grant.atIndex k + 1)).now - ((runs k).frame (commit.atIndex k + 1)).now :=
  quorum_gap commit grant (fun _ _ h => Or.inl h) rises custody

/-- TQ2. A grant resets touched, so it has the same separation property as an accept. -/
theorem custody_grants_separated
    (prior : QuorumEvents runs ensemble (fun run index => Granted run index old))
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index newer))
    (rises : old.epoch < newer.epoch) (custody : newer.tenure = .custody) :
    ∃ k ∈ ensemble, prior.votes k = true ∧ grant.votes k = true ∧
      prior.atIndex k < grant.atIndex k ∧ quiet ≤
        ((runs k).frame (grant.atIndex k + 1)).now - ((runs k).frame (prior.atIndex k + 1)).now :=
  quorum_gap prior grant (fun _ _ h => Or.inr (Or.inr h)) rises custody

/-- TQ3. A holder confirmation has the same fencing protection as an accept.
Identity binding is enforced when projecting an Observe to this event. -/
theorem holder_confirmation_counts
    (holder : QuorumEvents runs ensemble
      (fun run index => run.event index = .accept old ∨ run.event index = .confirm old))
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index newer))
    (rises : old.epoch < newer.epoch) (custody : newer.tenure = .custody) :
    ∃ k ∈ ensemble, holder.votes k = true ∧ grant.votes k = true ∧
      holder.atIndex k < grant.atIndex k ∧ quiet ≤
        ((runs k).frame (grant.atIndex k + 1)).now - ((runs k).frame (holder.atIndex k + 1)).now :=
  quorum_gap holder grant (fun _ _ h => h.imp_right Or.inl) rises custody

end Quorum
end Logkeeper.Takeover

namespace Logkeeper.Takeover

open Kernel

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def frameOf (state : Sigma Payload) (touched now : Nat) : LocalFrame :=
  ⟨now, touched, state.promised⟩

private def timedCtx (ctx : Ctx) (touched now : Nat) : Ctx :=
  {ctx with idleMs := idleMs now touched}

/-- A guarded Writer may clear either the requested or the stream interval.
An unguarded Writer has no idle requirement. Custody uses the stream interval. -/
def requiredQuiet (b : Ballot) (policy : Guard) (streamQuiet : Nat) : Nat :=
  match b.tenure, policy with
  | .writer, .none => 0
  | .writer, .quiet ms => min ms streamQuiet
  | .custody, _ => streamQuiet

theorem guard_admits_iff_required (promised : Option Ballot) (b : Ballot) (policy : Guard)
    (idle streamQuiet : Nat) :
    GuardAdmits promised b policy idle streamQuiet ↔
      promised = none ∨ promised = some b ∨ requiredQuiet b policy streamQuiet ≤ idle := by
  cases tenure : b.tenure with
  | writer =>
    cases policy with
    | none => simp [GuardAdmits, requiredQuiet, tenure]
    | quiet ms =>
      have threshold : min ms streamQuiet ≤ idle ↔ ms ≤ idle ∨ streamQuiet ≤ idle := by omega
      simp only [GuardAdmits, requiredQuiet, tenure, threshold]
  | custody => cases policy <;> simp [GuardAdmits, requiredQuiet, tenure]

/-- Project an actual admitted Promise (including its kernel activity flag)
into the local run used by the quiet-quorum proofs. -/
theorem promise_projects {before after : Sigma Payload} {ctx : Ctx} {b : Ballot} {policy : Guard}
    {touched previous now : Nat} {reply : KReply Payload}
    (validTime : touched ≤ previous) (monotonic : previous ≤ now)
    (admitted : Keeper.step (.live before) (.promise b policy) (timedCtx ctx touched now) =
      (.live after, reply, true)) :
    LocalStep before.params.quietMs (frameOf before touched previous) (frameOf after now now)
      (.grant b (requiredQuiet b policy before.params.quietMs)) := by
  simp only [Keeper.step, Keeper.stepWithGuard, Keeper.promise] at admitted
  split at admitted
  · simp [Keeper.reply] at admitted
  · rename_i authorized
    split at admitted
    · simp [Keeper.reply] at admitted
    · rename_i fences
      split at admitted
      · simp [Keeper.reply] at admitted
      · rename_i quiet
        have fence : FenceAdmits before.promised b := by simpa using fences
        have guard : GuardAdmits before.promised b policy (idleMs now touched) before.params.quietMs := by
          simp [timedCtx] at quiet
          exact of_decide_eq_true quiet
        have threshold := (guard_admits_iff_required ..).mp guard
        cases admitted
        exact ⟨validTime, monotonic, fence, threshold, fun custody => by simp [requiredQuiet, custody],
          rfl, rfl⟩

/-- Only admission of new entries projects to activity. An empty publication
and an identical Accept retry use the already-admitted entry's timestamp. -/
theorem accept_projects {before after : Sigma Payload} {ctx : Ctx} {b : Ballot}
    {touched previous now start cut floor : Nat} {entries : List (Entry Payload)} {reply : KReply Payload}
    (validTime : touched ≤ previous) (monotonic : previous ≤ now)
    (admitted : Keeper.step (.live before) (.accept b start entries cut floor) (timedCtx ctx touched now) =
      (.live after, reply, true)) :
    LocalStep before.params.quietMs (frameOf before touched previous) (frameOf after now now) (.accept b) := by
  simp only [Keeper.step, Keeper.stepWithGuard, Keeper.accept] at admitted
  split at admitted
  · simp [Keeper.reply] at admitted
  · split at admitted
    · simp [Keeper.reply] at admitted
    · rename_i same
      have promised : before.promised = some b := by simpa using same
      split at admitted
      · simp [Keeper.reply] at admitted
      · split at admitted
        · simp [Keeper.reply] at admitted
        · split at admitted
          · simp [Keeper.reply] at admitted
          · split at admitted
            · simp [Keeper.reply] at admitted
            · split at admitted
              · simp [Keeper.reply] at admitted
              · have equalState := congrArg Prod.fst admitted
                change Life.live _ = Life.live after at equalState
                cases equalState
                exact ⟨validTime, monotonic, promised, promised, rfl⟩

/-- A confirmation event is generated only when the authenticated identity
and full ballot match the keeper's current promise. -/
theorem confirm_projects {before : Sigma Payload} {ctx : Ctx} {b : Ballot}
    {touched previous now afterLink : Nat}
    (validTime : touched ≤ previous) (monotonic : previous ≤ now)
    (confirmed : (Keeper.step (.live before) (.observe (some b) afterLink)
      (timedCtx ctx touched now)).2.2 = true) :
    b.identity = ctx.identity ∧
    LocalStep before.params.quietMs (frameOf before touched previous) (frameOf before now now) (.confirm b) := by
  simp [Keeper.step, Keeper.stepWithGuard, Keeper.observe, Keeper.confirms, timedCtx] at confirmed
  obtain ⟨_, current, identity⟩ := of_decide_eq_true confirmed
  exact ⟨identity, validTime, monotonic, current.symm, current.symm, rfl⟩

/-- A departing copy stops voting. The ghost promise records the last
fence it enforced without resetting the local clock or reviving the copy. -/
theorem discard_projects {before : Sigma Payload} {ctx : Ctx} {b : Ballot}
    {touched previous now : Nat} {chain : DepartedChain}
    (validTime : touched ≤ previous) (monotonic : previous ≤ now)
    (departed : (Keeper.step (.live before) (.discard b) (timedCtx ctx touched now)).1 =
      .departed chain) :
    LocalStep before.params.quietMs (frameOf before touched previous) ⟨now, touched, some b⟩
      (.discard b) := by
  simp only [Keeper.step, Keeper.stepWithGuard, Keeper.discard] at departed
  split at departed
  · simp [Keeper.reply] at departed
  · split at departed
    · simp [Keeper.reply] at departed
    · rename_i admitted
      have fence : FenceAdmits before.promised b := by simpa using admitted
      exact ⟨validTime, monotonic, fence, rfl, rfl⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem restart_projects (state : Sigma Payload) {touched previous now : Nat}
    (validTime : touched ≤ previous) (monotonic : previous ≤ now) :
    LocalStep state.params.quietMs (frameOf state touched previous) (frameOf state now now) .touch :=
  ⟨validTime, monotonic, rfl, rfl⟩

end Logkeeper.Takeover

namespace Logkeeper.Takeover

open Kernel

private instance : PayloadSize Nat := ⟨fun _ => 1⟩

private def writerBallot : Ballot := ⟨1, 1, 1, .writer⟩
private def repairBallot : Ballot := ⟨2, 2, 1, .custody⟩
private def writerCtx : Ctx := ⟨1, .writer, 1, 10, 0⟩
private def repairCtx : Ctx := ⟨2, .repairer, 1, 10, 0⟩

private def controlGenesis : Genesis :=
  ⟨0, 1, 0, 0, ⟨3, 10, 100, 100, 100⟩, [(⟨1, 10⟩, 1), (⟨2, 20⟩, 2), (⟨3, 30⟩, 3)]⟩

private def writerImage : Sigma Nat :=
  { genesis := controlGenesis
    promised := some writerBallot
    synced := some writerBallot
    log := [.link (.seal 1 0 1 .writer)] }

private def controlKeeper : TimedKeeper Nat := ⟨.live writerImage, 0⟩

private def promisedReply : KReply Nat → Bool
  | .promised .. => true
  | _ => false

private def afterAppend : TimedKeeper Nat :=
  (controlKeeper.deliver 12 (.accept writerBallot 1 [.record 10] 1 1) writerCtx).1

-- The old quiet probe can race with a real entry admitted before the Promise.
#guard (afterAppend.deliver 13 (.promise repairBallot .none) repairCtx).2.1 == .active 10
#guard promisedReply (Keeper.stepWithGuard false afterAppend.life (.promise repairBallot .none)
  { repairCtx with idleMs := 1 }).2.1

-- Sampling idle once for a whole keeper round would miss the admission above.
#guard promisedReply (Keeper.step afterAppend.life (.promise repairBallot .none)
  { repairCtx with idleMs := 13 }).2.1

private def afterGrant : TimedKeeper Nat :=
  (controlKeeper.deliver 10 (.promise repairBallot .none) repairCtx).1

-- The guard exempts an identical retry but treats a different grant as activity.
#guard promisedReply (afterGrant.deliver 10 (.promise repairBallot .none) repairCtx).2.1
private def nextRepair : Ballot := { repairBallot with epoch := 3 }
#guard (afterGrant.deliver 11 (.promise nextRepair .none) repairCtx).2.1 == .active 10
#guard promisedReply (({ afterGrant with touched := 0 } : TimedKeeper Nat).deliver 11
  (.promise nextRepair .none) repairCtx).2.1

-- Restart and an authenticated holder confirmation both invalidate the old idle sample.
#guard ((controlKeeper.restart 12).deliver 13 (.promise repairBallot .none) repairCtx).2.1 == .active 10
#guard promisedReply (controlKeeper.deliver 13 (.promise repairBallot .none) repairCtx).2.1
private def confirmed : TimedKeeper Nat :=
  (controlKeeper.deliver 12 (.observe (some writerBallot) 0) writerCtx).1
#guard (confirmed.deliver 13 (.promise repairBallot .none) repairCtx).2.1 == .active 10
#guard !(controlKeeper.deliver 12 (.observe (some writerBallot) 0)
  { writerCtx with identity := 3 }).2.2

#guard !(controlKeeper.deliver 12 (.observe (some writerBallot) 0)
  { writerCtx with «class» := .client }).2.2

-- The Writer guard reports the requested duration until either bound is met.
private def takeoverWriter : Ballot := {writerBallot with epoch := 2}
#guard (controlKeeper.deliver 9 (.promise takeoverWriter (.quiet 20)) writerCtx).2.1 == .active 20
#guard promisedReply (controlKeeper.deliver 10 (.promise takeoverWriter (.quiet 20)) writerCtx).2.1
#guard promisedReply (controlKeeper.deliver 1 (.promise takeoverWriter .none) writerCtx).2.1
#guard promisedReply (controlKeeper.deliver 10 (.promise repairBallot (.quiet 20)) repairCtx).2.1

-- A fresh learner has no earlier holder to fence, even immediately after Join.
private def learner : TimedKeeper Nat := ⟨.absent, 12⟩
private def joined := (learner.deliver 12 (.join controlGenesis .learn) repairCtx).1
#guard promisedReply (joined.deliver 12 (.promise repairBallot .none) repairCtx).2.1

-- The record before the custody seal is adopted. A new one after it is refused.
private def custodyImage : TimedKeeper Nat :=
  let state := { writerImage with
    promised := some repairBallot
    synced := some repairBallot
    log := writerImage.log ++ [.record 10, .link (.seal 2 1 1 .custody)] }
  ⟨.live state, 12⟩
#guard (custodyImage.deliver 14 (.accept repairBallot 3 [.record 20] 3 1) repairCtx).2.1 ==
  .invalidLink

end Logkeeper.Takeover
