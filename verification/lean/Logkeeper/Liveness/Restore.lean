import Logkeeper.Liveness.Progress
import Logkeeper.Takeover.Decide

namespace Logkeeper.Liveness

open Kernel Takeover

private theorem after_timer {clock : Nat → Nat} {budget start localMs : Nat}
    (ordered : ∀ a b, a ≤ b → clock a ≤ clock b) {atTime : Nat}
    (expired : localMs ≤ clock (start + budget) - clock start)
    (late : start + budget ≤ atTime) : localMs ≤ clock atTime - clock start :=
  Nat.le_trans expired (Nat.sub_le_sub_right (ordered _ _ late) _)

def LocalDue (clock : Nat → Nat) (since timeout : Nat) (slot : Nat) (atTime : Nat) : Prop :=
  statusDue timeout slot (.silent (clock atTime - clock since)) = some (.lost slot)

theorem due_after_timeout {sync clock since timeout slot}
    (rate : ClockRate sync clock) (stable : sync.gst ≤ since) {atTime}
    (elapsed : since + timerBudget sync timeout ≤ atTime) :
    LocalDue clock since timeout slot atTime := by
  have reached := after_timer rate.1 (timer_expires rate stable timeout) elapsed
  simp [LocalDue, statusDue, reached]

/-- LV5. The existing writer consumes the shared due event and drives a move
under its current ballot. The service plan only has catch-up and link rounds. -/
theorem live_writer_restores {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {sync clock since timeout slot nextTick catchup link} {watched caughtUp : Nat → Prop}
    (holder : Nat → Holder.State Payload) (writer : Ballot)
    (rate : ClockRate sync clock) (stable : sync.gst ≤ since)
    (watch : ∀ t, LocalDue clock since timeout slot t → RespondsIn watched t nextTick)
    (catchupPlan : Rounds sync watched caughtUp catchup)
    (linkPlan : Rounds sync caughtUp
      (fun t => (holder t).ballot = writer ∧ resolvesMove (holder t)) link) :
    RespondsIn (fun t => (holder t).ballot = writer ∧ resolvesMove (holder t)) since
      (timerBudget sync timeout + nextTick + (catchup + link) * (2 * sync.delay)) := by
  let expires := since + timerBudget sync timeout
  have triggered := due_after_timeout (slot := slot) rate stable (atTime := expires) (Nat.le_refl _)
  obtain ⟨observed, ht, bt, ready⟩ := watch expires triggered
  have observedStable : sync.gst ≤ observed := by
    dsimp [expires] at ht
    omega
  obtain ⟨caught, hc, bc, copied⟩ := catchupPlan.run observedStable ready
  obtain ⟨finish, hf, bf, done⟩ := linkPlan.run (Nat.le_trans observedStable hc) copied
  refine ⟨finish, ?_, ?_, done⟩
  · dsimp [expires] at ht
    omega
  · rw [Nat.add_mul]
    dsimp [expires] at bt
    omega

def initiallyReady (sync : PartialSync) (lastWriter loss quiet timeout : Nat) : Nat :=
  max (lastWriter + timerBudget sync quiet) (loss + timerBudget sync timeout)

theorem initially_ready_timers {sync watcherClock lastWriter loss quiet timeout}
    (ensemble : List KeeperId) (responsive : KeeperId → Bool) (keeperClock : KeeperId → Nat → Nat)
    (live : Majority ensemble responsive)
    (keeperRate : ∀ keeper, responsive keeper = true → ClockRate sync (keeperClock keeper))
    (watcherRate : ClockRate sync watcherClock)
    (pastWriter : sync.gst ≤ lastWriter) (pastLoss : sync.gst ≤ loss) :
    let ready := initiallyReady sync lastWriter loss quiet timeout
    Quorum ensemble (fun keeper => quiet ≤ keeperClock keeper ready - keeperClock keeper lastWriter) ∧
      timeout ≤ watcherClock ready - watcherClock loss := by
  refine ⟨⟨responsive, live, ?_⟩,
    after_timer watcherRate.1 (timer_expires watcherRate pastLoss timeout) (Nat.le_max_right _ _)⟩
  intro keeper _ up
  exact after_timer (keeperRate keeper up).1 (timer_expires (keeperRate keeper up) pastWriter quiet)
    (Nat.le_max_left _ _)

/-- Each interfering attempt has already consumed its fresh ballot. Its
last reset either clears within one timer budget (plus scheduling overhead),
or a winning attempt is already ready. A retry does not add a fresh contender. -/
inductive Contention (passes : Nat) (ready : Nat → Prop) : Nat → Nat → Prop
  | clear (available : ready start) : Contention passes ready 0 start
  | yield (mid : Nat) (after : start ≤ mid) (before : mid ≤ start + passes)
      (remaining : Contention passes ready count mid) : Contention passes ready (count + 1) start

private theorem Contention.resolves {passes ready contenders start}
    (losers : Contention passes ready contenders start) :
    RespondsIn ready start (contenders * passes) := by
  induction contenders generalizing start with
  | zero =>
    cases losers with
    | clear available => exact ⟨start, Nat.le_refl _, by simp, available⟩
  | succ contenders ih =>
    cases losers with
    | yield mid after before remaining =>
      obtain ⟨finish, hm, hb, done⟩ := ih remaining
      refine ⟨finish, Nat.le_trans after hm, ?_, done⟩
      rw [Nat.add_mul]
      omega

/-- LV6. Wait for both initial timers, observe one winning attempt's probe,
and charge one quiet window to each interfering fresh contender. Join and
Promise of the chosen spare must succeed for catch-up to be enabled. -/
theorem idle_stream_restored {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {sync watcherClock lastWriter loss quiet timeout period overhead repairers sealRounds rounds}
    {uncontended selected sealed : Nat → Prop} (holder : Nat → Holder.State Payload)
    (ensemble : List KeeperId) (responsive : KeeperId → Bool) (keeperClock : KeeperId → Nat → Nat)
    (live : Majority ensemble responsive)
    (keeperRate : ∀ keeper, responsive keeper = true → ClockRate sync (keeperClock keeper))
    (watcherRate : ClockRate sync watcherClock)
    (pastWriter : sync.gst ≤ lastWriter) (pastLoss : sync.gst ≤ loss)
    (boundedContention : ∀ ready, Quorum ensemble
        (fun keeper => quiet ≤ keeperClock keeper ready - keeperClock keeper lastWriter) →
      timeout ≤ watcherClock ready - watcherClock loss →
      Contention (timerBudget sync quiet + overhead) uncontended (repairers - 1) ready)
    (probe : ∀ t, uncontended t → RespondsIn selected t period)
    (sealPlan : Rounds sync selected sealed sealRounds)
    (joinAndMove : Rounds sync sealed
      (fun t => (holder t).ballot.tenure = .custody ∧ resolvesMove (holder t)) rounds) :
    RespondsIn (fun t => (holder t).ballot.tenure = .custody ∧ resolvesMove (holder t))
      (initiallyReady sync lastWriter loss quiet timeout)
      ((repairers - 1) * (timerBudget sync quiet + overhead) +
        period + (sealRounds + rounds) * (2 * sync.delay)) := by
  let ready := initiallyReady sync lastWriter loss quiet timeout
  obtain ⟨quietElapsed, dueElapsed⟩ := initially_ready_timers ensemble responsive keeperClock live keeperRate watcherRate pastWriter pastLoss
  obtain ⟨free, hf, bf, freeAttempt⟩ := (boundedContention ready quietElapsed dueElapsed).resolves
  obtain ⟨start, hs, bs, attempt⟩ := probe free freeAttempt
  have stable : sync.gst ≤ start := by
    have := Nat.le_max_left (lastWriter + timerBudget sync quiet) (loss + timerBudget sync timeout)
    dsimp [ready, initiallyReady] at hf
    omega
  obtain ⟨installed, hi, bi, sealDone⟩ := sealPlan.run stable attempt
  obtain ⟨finish, hd, bd, done⟩ := joinAndMove.run (Nat.le_trans stable hi) sealDone
  refine ⟨finish, ?_, ?_, done⟩
  · omega
  · rw [Nat.add_mul]
    omega

/-- LV7. Where a move needs Custody, each fence against an earlier holder
has a quiet witness. Consecutive custody attempts on that named ensemble are
likewise quiet-separated. A sufficiently active Writer rules out both. -/
theorem one_fence_per_move {quiet : Nat} {runs : KeeperId → LocalRun quiet}
    {ensemble : List KeeperId} {writer previous current : Ballot}
    (holder : QuorumEvents runs ensemble
      (fun run index => run.event index = .accept writer ∨ run.event index = .confirm writer))
    (prior : QuorumEvents runs ensemble (fun run index => Granted run index previous))
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index current))
    (writerOlder : writer.epoch < current.epoch) (priorOlder : previous.epoch < current.epoch)
    (custody : current.tenure = .custody) :
    (∃ k ∈ ensemble, holder.votes k = true ∧ grant.votes k = true ∧ quiet ≤
      ((runs k).frame (grant.atIndex k + 1)).now - ((runs k).frame (holder.atIndex k + 1)).now) ∧
    (∃ k ∈ ensemble, prior.votes k = true ∧ grant.votes k = true ∧ quiet ≤
      ((runs k).frame (grant.atIndex k + 1)).now - ((runs k).frame (prior.atIndex k + 1)).now) := by
  obtain ⟨k, member, confirmed, granted, _, slack⟩ :=
    holder_confirmation_counts holder grant writerOlder custody
  obtain ⟨other, named, older, newer, _, separation⟩ :=
    custody_grants_separated prior grant priorOlder custody
  exact ⟨⟨k, member, confirmed, granted, slack⟩, ⟨other, named, older, newer, separation⟩⟩

/-- A repair sequence emits at most one seal and one reconfiguration.
Retries reuse the same ballot and do not write another seal link. -/
inductive AttemptLinks where
  | unavailable
  | sealed
  | moved
  deriving DecidableEq

def AttemptLinks.count : AttemptLinks → Nat
  | .unavailable => 0
  | .sealed => 1
  | .moved => 2

def emittedLinks : Decision → Nat
  | .seal _ | .reconfigure _ _ => 1
  | _ => 0

/-- LV8. No valid replacement or usable majority means no authority growth.
For a window partition with one completed attempt per window, each window
can contribute at most one Custody Seal and one Reconfigure. -/
theorem bounded_authority_growth {obs laneTimeout retries cause}
    (needed : due obs.status laneTimeout = some cause)
    (windows : List AttemptLinks) :
    (obs.usable laneTimeout < obs.majority → emittedLinks (decideRepair obs laneTimeout retries) = 0) ∧
    (obs.majority ≤ obs.usable laneTimeout → destination obs cause = none →
      emittedLinks (decideRepair obs laneTimeout retries) = 0) ∧
    (windows.map AttemptLinks.count).sum ≤ 2 * windows.length := by
  have ⟨lost, degraded⟩ := no_useless_seal (retries := retries) needed
  refine ⟨fun unavailable => by rw [lost unavailable]; rfl,
    fun usable noSpare => by rw [degraded usable noSpare]; rfl, ?_⟩
  induction windows with
  | nil => decide
  | cons attempt rest ih =>
    cases attempt <;> simp [AttemptLinks.count, Nat.mul_add] <;> omega



/-- The selected fresh spare has no prior promise. Repairs can join it and
obtain the Custody promise even with zero elapsed quiet time. -/
theorem fresh_spare_admits_custody {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (genesis : Genesis) (ballot : Ballot) (ctx : Ctx) (repairer : ctx.class = .repairer)
    (bound : ballot.identity = ctx.identity) (custody : ballot.tenure = .custody) :
    Keeper.step (.absent : Life Payload) (.join genesis .learn) ctx =
        (.live {genesis}, .joined, false) ∧
    Keeper.step (.live ({genesis} : Sigma Payload)) (.promise ballot .none) {ctx with idleMs := 0} =
        (.live {genesis, promised := some ballot}, .promised none 0 0 1, true) := by
  constructor
  · simp [Keeper.step, Keeper.stepWithGuard, Keeper.join, Keeper.joinAdmits, Keeper.reply, repairer]
  · have authorized : Authorized {ctx with idleMs := 0} ballot := by
      exact ⟨bound, Or.inr ⟨repairer, custody⟩⟩
    have fence : FenceAdmits none ballot := Or.inl rfl
    simp [Keeper.step, Keeper.stepWithGuard, Keeper.promise, authorized, fence, GuardAdmits]



/-- A named ensemble's quiet separation implies a rate-scaled lower bound
on any real-time window containing both witnessing grant times. -/
theorem grant_separation_real {quiet : Nat} {runs : KeeperId → LocalRun quiet}
    {sync start finish ensemble} (timed : Synchronized sync runs)
    {previous current : Ballot}
    (prior : QuorumEvents runs ensemble (fun run index => Granted run index previous))
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index current))
    (rises : previous.epoch < current.epoch) (custody : current.tenure = .custody)
    (stable : sync.gst ≤ start)
    (within : ∀ k ∈ ensemble, prior.votes k = true → grant.votes k = true →
      start ≤ timed.atTime k (prior.atIndex k + 1) ∧ timed.atTime k (grant.atIndex k + 1) ≤ finish) :
    quiet * ppm ≤ (finish - start) * (ppm + sync.drift) + (ppm - 1) := by
  obtain ⟨k, member, earlier, later, indexOrder, quietElapsed⟩ :=
    custody_grants_separated prior grant rises custody
  obtain ⟨fromStart, byFinish⟩ := within k member earlier later
  let a := timed.atTime k (prior.atIndex k + 1)
  let g := timed.atTime k (grant.atIndex k + 1)
  have ordered : a ≤ g :=
    timed.ordered k _ _ (Nat.add_le_add_right (Nat.le_of_lt indexOrder) 1)
  have fastClock := ((timed.rate k).2 a g (Nat.le_trans stable fromStart) ordered).2
  rw [timed.frameTime, timed.frameTime] at quietElapsed
  have localBound := Nat.le_trans (Nat.mul_le_mul_right ppm quietElapsed) fastClock
  have realBound : g - a ≤ finish - start :=
    Nat.le_trans (Nat.sub_le_sub_right byFinish _) (Nat.sub_le_sub_left fromStart _)
  have scaled := Nat.mul_le_mul_right (ppm + sync.drift) realBound
  exact Nat.le_trans localBound (Nat.add_le_add_right scaled (ppm - 1))


end Logkeeper.Liveness
