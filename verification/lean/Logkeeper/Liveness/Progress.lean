import Logkeeper.Liveness.PartialSync
import Logkeeper.Liveness.Machine
import Logkeeper.Takeover.Guard

namespace Logkeeper.Liveness

open Kernel Takeover

/-- Each constructor bounds a phase by the actual request and reply delivery.
The phase is enabled by the result of the previous phase. Its receive handler
runs when the reply arrives. The driver supplies that scheduling premise. -/
inductive Rounds (sync : PartialSync) : (Nat → Prop) → (Nat → Prop) → Nat → Prop
  | done (ready : ∀ t, t ≥ sync.gst → before t → after t) : Rounds sync before after 0
  | next {received ready : Nat → Prop}
      (request : ∀ t, t ≥ sync.gst → before t → RespondsIn received t sync.delay)
      (reply : ∀ t, received t → RespondsIn ready t sync.delay)
      (following : Rounds sync ready after count) : Rounds sync before after (count + 1)

theorem Rounds.run {sync start rounds} {before after : Nat → Prop}
    (plan : Rounds sync before after rounds) (afterGST : sync.gst ≤ start) (ready : before start) :
    RespondsIn after start (rounds * (2 * sync.delay)) := by
  induction plan generalizing start with
  | done delivered => exact ⟨start, Nat.le_refl _, by simp, delivered start afterGST ready⟩
  | next request reply _ ih =>
    obtain ⟨mid, hs, hd, replied⟩ := (request start afterGST ready).thenDo reply
    obtain ⟨finish, hm, hb, finished⟩ := ih (Nat.le_trans afterGST hs) replied
    refine ⟨finish, Nat.le_trans hs hm, ?_, finished⟩
    rw [Nat.add_mul]
    omega

theorem RespondsIn.weaken {post : Nat → Prop} {start bound larger : Nat}
    (result : RespondsIn post start bound) (within : bound ≤ larger) :
    RespondsIn post start larger := by
  obtain ⟨finish, before, bound, done⟩ := result
  exact ⟨finish, before, Nat.le_trans bound (Nat.add_le_add_left within _), done⟩

/-- The round deadline covers a responsive majority in every named ensemble.
Replies can arrive at different times. The per-round slots retain each one
until the round ends, so they can be used together at the deadline. -/
theorem named_majorities_reply {sync : PartialSync} {start : Nat}
    (ensembles : List (List KeeperId)) (responsive : KeeperId → Bool)
    (received replied : KeeperId → Nat → Prop)
    (majorities : ∀ ensemble ∈ ensembles, Majority ensemble responsive)
    (endpoints : ∀ k, responsive k = true → Responsive sync (received k) (replied k))
    (retained : ∀ k earlier later, earlier ≤ later → replied k earlier → replied k later)
    (stable : sync.gst ≤ start) :
    ∀ ensemble ∈ ensembles,
      Quorum ensemble (fun k => replied k (start + 2 * sync.delay)) := by
  intro ensemble named
  refine ⟨responsive, majorities ensemble named, ?_⟩
  intro k _ responds
  obtain ⟨arrival, _, deadline, reply⟩ := responsive_round_trip (endpoints k responds) stable
  exact retained k arrival _ deadline reply

/-- Install rounds include choosing and publishing the seal. Fetch and install
may both require several chunks. For batched I/O each count is the longest
sequence of exchanges on any required lane, rather than a count of copies. -/
structure SealWork where
  namedPasses : Nat
  fetchRounds : Nat
  installRounds : Nat

def SealWork.rounds (work : SealWork) : Nat :=
  work.namedPasses + work.fetchRounds + work.installRounds

def SealWork.budget (work : SealWork) (sync : PartialSync) : Nat :=
  work.rounds * (2 * sync.delay)

/-- A responsive, unobstructed seal follows the promise, fetch and
install exchanges in its plan. The plan carries the enabling condition
between exchanges, so a failed keeper reply cannot count as a successful round. -/
private theorem seal_rounds {sync : PartialSync} {start : Nat} {work : SealWork}
    {entered promised fetched sealed : Nat → Prop}
    (promises : Rounds sync entered promised work.namedPasses)
    (fetch : Rounds sync promised fetched work.fetchRounds)
    (install : Rounds sync fetched sealed work.installRounds)
    (afterGST : sync.gst ≤ start) (ready : entered start) :
    RespondsIn sealed start (work.budget sync) := by
  obtain ⟨p, hp, bp, promiseDone⟩ := promises.run afterGST ready
  obtain ⟨f, hf, bf, fetchDone⟩ := fetch.run (Nat.le_trans afterGST hp) promiseDone
  obtain ⟨i, hi, bi, done⟩ := install.run
    (Nat.le_trans afterGST (Nat.le_trans hp hf)) fetchDone
  refine ⟨i, Nat.le_trans hp (Nat.le_trans hf hi), ?_, done⟩
  unfold SealWork.budget SealWork.rounds
  simp only [Nat.add_mul]
  omega

/-- LV2. Racing replies may alter the recovery plan but may not block
an installed seed once the final required publication quorum is ready. -/
theorem seal_obstruction_free {Payload : Type} [DecidableEq Payload]
    {sync : PartialSync} {start : Nat} {work : SealWork}
    {entered promised fetched : Nat → Prop} (machine : Nat → Seal.State Payload)
    (promises : Rounds sync entered promised work.namedPasses)
    (fetch : Rounds sync promised fetched work.fetchRounds)
    (install : Rounds sync fetched
      (fun t => ∃ holder, (machine t).phase = .installing holder ∧
        holder.issued.length ≤ Holder.published holder) work.installRounds)
    (afterGST : sync.gst ≤ start) (ready : entered start) :
    RespondsIn (fun t => SealCompleted (Seal.advance (machine t) .finish).2) start (work.budget sync) := by
  obtain ⟨finish, fromStart, byDeadline, holder, installing, published⟩ :=
    seal_rounds promises fetch install afterGST ready
  exact ⟨finish, fromStart, byDeadline, finish_seal installing published⟩

theorem seal_three_round_bound {sync : PartialSync} {start links : Nat} {work : SealWork} {sealed : Nat → Prop}
    (done : RespondsIn sealed start (work.budget sync))
    (fetchAndInstallFit : work.rounds ≤ (links + 1) * 3) :
    RespondsIn sealed start ((links + 1) * 3 * (2 * sync.delay)) :=
  done.weaken (Nat.mul_le_mul_right _ fetchAndInstallFit)

/-- A responsive Writer Quiet seal waits at most the slow-clock guard
budget plus the unobstructed seal exchanges. Use a start snapshot after the
last keeper activity, with no reset during the waiting interval. -/
theorem guarded_writer_progress {Payload : Type} [DecidableEq Payload]
    {sync : PartialSync} {start requested : Nat} {work : SealWork}
    {entered promised fetched : Nat → Prop} (machine : Nat → Seal.State Payload)
    (request : ∀ t, (machine t).ballot.tenure = .writer ∧ (machine t).guard = .quiet requested)
    (committees : List (List KeeperId)) (responsive : KeeperId → Bool)
    (clock : KeeperId → Nat → Nat) (touched : KeeperId → Nat)
    (majorities : ∀ ensemble ∈ committees, Majority ensemble responsive)
    (rate : ∀ keeper, responsive keeper = true → ClockRate sync (clock keeper))
    (stable : sync.gst ≤ start) (prior : ∀ keeper, responsive keeper = true → touched keeper ≤ clock keeper start)
    (enter : ∀ t, (∀ ensemble ∈ committees,
      Quorum ensemble (fun keeper => requested ≤ clock keeper t - touched keeper)) → entered t)
    (promises : Rounds sync entered promised work.namedPasses)
    (fetch : Rounds sync promised fetched work.fetchRounds)
    (install : Rounds sync fetched
      (fun t => ∃ holder, (machine t).phase = .installing holder ∧
        holder.issued.length ≤ Holder.published holder) work.installRounds) :
    RespondsIn (fun t => (machine t).ballot.tenure = .writer ∧ (machine t).guard = .quiet requested ∧
      SealCompleted (Seal.advance (machine t) .finish).2) start
      (timerBudget sync requested + work.budget sync) := by
  let afterWait := start + timerBudget sync requested
  have reached : ∀ ensemble ∈ committees,
      Quorum ensemble (fun keeper => requested ≤ clock keeper afterWait - touched keeper) := by
    intro ensemble named
    refine ⟨responsive, majorities ensemble named, ?_⟩
    intro keeper _ up
    exact Nat.le_trans (timer_expires (rate keeper up) stable requested)
      (Nat.sub_le_sub_left (prior keeper up) _)
  have started : start ≤ afterWait := Nat.le_add_right _ _
  obtain ⟨finish, ordered, deadline, sealed⟩ :=
    seal_obstruction_free machine promises fetch install (Nat.le_trans stable started) (enter afterWait reached)
  exact ⟨finish, Nat.le_trans started ordered, by simpa [afterWait, Nat.add_assoc] using deadline,
    (request finish).1, (request finish).2, sealed⟩

/-- LV3. Responsive Writer operations take at most an acceptance and a
publication exchange in the normal case. Include one exchange for a staged
publication barrier when the learner already has the required prefix. -/
theorem holder_progress {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {sync start rounds} {entered : Nat → Prop} (operation : WriterOperation Payload)
    (duringMove : Bool) (plan : Rounds sync entered operation.completed rounds)
    (roundsFit : rounds ≤ 2 + duringMove.toNat)
    (afterGST : sync.gst ≤ start) (ready : entered start) :
    RespondsIn operation.completed start ((2 + duringMove.toNat) * (2 * sync.delay)) :=
  (plan.run afterGST ready).weaken (Nat.mul_le_mul_right _ roundsFit)

/-- Relate each keeper's timestamped event trace to a clock running in real time. -/
structure Synchronized {quiet : Nat} (sync : PartialSync) (runs : KeeperId → LocalRun quiet) where
  atTime : KeeperId → Nat → Nat
  clock : KeeperId → Nat → Nat
  rate : ∀ keeper, ClockRate sync (clock keeper)
  frameTime : ∀ keeper i, ((runs keeper).frame i).now = clock keeper (atTime keeper i)
  ordered : ∀ keeper i j, i ≤ j → atTime keeper i ≤ atTime keeper j

/-- The active holder's dispatched confirmations or writes arrived on each
responsive keeper with a recent bound at the instant of the attempted fence. -/
def RecentOn {quiet : Nat} {runs : KeeperId → LocalRun quiet} {sync : PartialSync}
    (timed : Synchronized sync runs) (old : Ballot) (gap : Nat)
    (responsive : KeeperId → Bool) (ensemble : List KeeperId) (grantIndex : KeeperId → Nat) : Prop :=
  ∀ k ∈ ensemble, responsive k = true →
    ∃ a < grantIndex k, BallotActivity (runs k) a old ∧
      sync.gst ≤ timed.atTime k (a + 1) ∧
      timed.atTime k (grantIndex k + 1) - timed.atTime k (a + 1) ≤ gap + sync.delay

/-- LV4. A responsive majority with timely holder activity intersects every
grant quorum. Local elapsed time at that keeper contradicts the custody guard. -/
theorem logkeeper_never_obstructs {quiet : Nat} {runs : KeeperId → LocalRun quiet}
    {sync old newer gap ensemble responsive} (timed : Synchronized sync runs)
    (live : Majority ensemble responsive)
    (margin : (gap + sync.delay) * (ppm + sync.drift) + (ppm - 1) < quiet * ppm)
    (rises : old.epoch < newer.epoch) (custody : newer.tenure = .custody)
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index newer))
    (recent : RecentOn timed old gap responsive ensemble grant.atIndex) : False := by
  obtain ⟨k, member, votesOld, votesNew⟩ :=
    majorities_overlap ensemble responsive grant.votes live grant.majority
  obtain ⟨activityAt, prior, activity, stable, lag⟩ := recent k member votesOld
  have within := activity_stays_recent (timed.rate k) stable
    (timed.ordered k _ _ (by omega)) lag margin
  have guard := (local_custody_gap activity (grant.occurs k member votesNew) rises custody).2
  rw [timed.frameTime, timed.frameTime] at guard
  omega

/-- The arithmetic checks on a keeper observation against the known prefix. -/
def ReadableSample (state : Observe.State) (sample : Observe.Sample) : Prop :=
  0 < sample.floor ∧ sample.floor ≤ (Observe.view state.known none sample).head + 1 ∧ sample.cut ≤ sample.len

private theorem acknowledged_covers_sample {state : Observe.State} {source keeper : KeeperId}
    {answer : Observe.View} {sample : Observe.Sample}
    (result : Observe.acknowledged state = some (source, answer))
    (contacted : keeper ∈ state.contacted) (seen : Observe.samples state keeper = some sample)
    (readable : ReadableSample state sample) :
    sample.cut ≤ answer.cut := by
  let eligible (s : Observe.Sample) : Bool :=
    0 < s.floor && s.floor ≤ (Observe.view state.known none s).head + 1 && s.cut ≤ s.len
  let rows := state.contacted.filterMap fun k => do
    let s ← Observe.samples state k
    if eligible s then some (k, s) else none
  let less (a b : KeeperId × Observe.Sample) : Bool := a.2.cut < b.2.cut
  have item : (keeper, sample) ∈ rows := by
    refine List.mem_filterMap.mpr ⟨keeper, contacted, ?_⟩
    obtain ⟨floor, within, withinLen⟩ := readable
    simp [seen, eligible, floor, within, withinLen]
  unfold Observe.acknowledged at result
  split at result
  · contradiction
  · change (do
      let (voter, picked) ← Outcome.bestBy less rows
      some (voter, Observe.view state.known none picked)) = some (source, answer) at result
    cases selected : Outcome.bestBy less rows with
    | none => simp [selected] at result
    | some row =>
      obtain ⟨voter, chosen⟩ := row
      simp [selected] at result
      obtain ⟨_, rfl⟩ := result
      have maximal := Outcome.bestBy_maximal
        (fun a => by simp [less])
        (fun a b ab => by simp [less] at ab ⊢; omega)
        (fun a b c ab bc => by simp [less] at ab bc ⊢; omega)
        selected item
      change sample.cut ≤ chosen.cut
      simpa [less] using maximal

/-- LV9. Intersect the live observation quorum with the historical publication
quorum in a named ensemble. The actual read-only Observe machine takes the
maximum usable cut, so it covers the acknowledgement through writer loss. -/
theorem acknowledged_head_after_writer_loss {state : Observe.State} {source : KeeperId}
    {answer : Observe.View} {ensemble : Ensemble} {acknowledged : Nat}
    (named : ensemble ∈ Observe.required state)
    (reported : Observe.acknowledged state = some (source, answer))
    (durable : KeeperId → Prop)
    (publication : Quorum (Outcome.keepers ensemble) durable)
    (sampled : ∀ e ∈ Observe.required state, Quorum (Outcome.keepers e) fun keeper =>
      keeper ∈ state.contacted ∧
        ∃ sample, Observe.samples state keeper = some sample ∧ ReadableSample state sample)
    (publicationPersists : ∀ keeper ∈ Outcome.keepers ensemble, durable keeper →
      ∀ sample, Observe.samples state keeper = some sample → acknowledged ≤ sample.cut) :
    acknowledged ≤ answer.cut := by
  obtain ⟨k, member, earlier, contacted, sample, seen, readable⟩ := quorum_overlap publication (sampled ensemble named)
  exact Nat.le_trans (publicationPersists k member earlier sample seen)
    (acknowledged_covers_sample reported contacted seen readable)

end Logkeeper.Liveness
