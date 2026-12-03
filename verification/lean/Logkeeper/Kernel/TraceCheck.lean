import Logkeeper.Kernel.Holder
import Logkeeper.Kernel.Seal
import Logkeeper.Kernel.Observe
import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Laws
import Logkeeper.Kernel.Quorum
import Logkeeper.Kernel.System

namespace Logkeeper.Kernel.TraceCheck

set_option warningAsError true

structure KeeperRow (Payload : Type) where
  before : Life Payload
  request : KRequest Payload
  context : Ctx
  result : Keeper.Result Payload
  deriving DecidableEq, Repr

def checkStep [DecidableEq Payload] [PayloadSize Payload] (row : KeeperRow Payload) : Bool :=
  decide (Keeper.step row.before row.request row.context = row.result)

def checkSteps [DecidableEq Payload] [PayloadSize Payload] (rows : List (KeeperRow Payload)) :
    Bool :=
  rows.all checkStep

namespace Examples

private instance : PayloadSize Nat := ⟨fun _ => 1⟩

private def ballot (epoch : Nat) : Ballot := ⟨epoch, 0, epoch, .writer⟩

private def ctx (keeper : KeeperId) : Ctx := ⟨0, .writer, keeper, keeper, 0⟩

private def genesis (n : Nat) : Genesis :=
  ⟨0, 0, 0, 0, ⟨n, 10_000, 100, 10, 20⟩,
    (List.range n).map fun keeper => (⟨keeper, keeper⟩, keeper)⟩

private def sealEntry (epoch size : Nat) : Entry Nat := .link (.seal epoch size epoch .writer)

private def step (keeper : KeeperId) (life : Life Nat) (request : KRequest Nat) : Life Nat :=
  (Keeper.step life request (ctx keeper)).1

private def joined (keeper : KeeperId) : Life Nat :=
  step keeper .absent (.join (genesis 3) .create)

private def firstVoteIn (count : Nat) (keeper : KeeperId) : Life Nat :=
  let copy := step keeper .absent (.join (genesis count) .create)
  let promised := step keeper copy (.promise (ballot 1) .none)
  let sealed := step keeper promised (.accept (ballot 1) 0 [sealEntry 1 0] 0 1)
  let published := step keeper sealed (.accept (ballot 1) 1 [] 1 1)
  step keeper published (.accept (ballot 1) 1 [.record 10] 1 1)

private def firstVote : KeeperId → Life Nat := firstVoteIn 3

private def log (life : Life Nat) : List (Entry Nat) :=
  match life with
  | .live state => state.log
  | _ => []

private def rankOf (life : Life Nat) : Option Nat × Nat :=
  match life with
  | .live state => rank state.synced state.log.length
  | _ => rank none 0

private def older (a b : Life Nat) : Bool :=
  let ra := rankOf a
  let rb := rankOf b
  let earlier := ra.1.elim 0 Nat.succ
  let later := rb.1.elim 0 Nat.succ
  decide (earlier < later ∨ earlier = later ∧ ra.2 < rb.2)

private def witnessedBy (history : List (Entry Nat)) (copies : List (KeeperId × Life Nat)) :
    Bool :=
  decide (majority copies.length (copies.countP fun copy => history.isPrefixOf (log copy.2)))

/-- Ballot 2 starts transferring the correctly elected history. Only one
piece reaches C before ballot 3 tries to recover. -/
def partialSeedFork : Bool :=
  let a := firstVote 0
  let b := firstVote 1
  let c := joined 2
  let promisedA := step 0 a (.promise (ballot 2) .none)
  let promisedC := step 2 c (.promise (ballot 2) .none)
  let winner2 := if older promisedA promisedC then promisedC else promisedA
  let c := step 2 promisedC (.accept (ballot 2) 0 ((log winner2).take 1) 1 1)
  let a3 := step 0 promisedA (.promise (ballot 3) .none)
  let c3 := step 2 c (.promise (ballot 3) .none)
  let winner3 := if older a3 c3 then c3 else a3
  let history3 := log winner3 ++ [sealEntry 3 (records (log winner3)).length]
  let a3 := step 0 a3 (.accept (ballot 3) 1 (history3.drop 1) 1 1)
  let c3 := step 2 c3 (.accept (ballot 3) 1 (history3.drop 1) 1 1)
  let first := [sealEntry 1 0, .record 10]
  witnessedBy first [(0, a), (1, b), (2, joined 2)] &&
    witnessedBy history3 [(0, a3), (1, b), (2, c3)] &&
    !(first.isPrefixOf history3) && !(history3.isPrefixOf first)

theorem partial_seed_preserves_chosen : partialSeedFork = false := by decide

theorem writer_guard_uses_request_or_genesis_duration :
    let guard := Guard.quiet 20_000
    let contender := Seal.start (Payload := Nat) (genesis 3) [] (ballot 2) guard 8
    let promise := KRequest.promise (Payload := Nat) (ballot 2) guard
    (Seal.advance contender (.contact 0)).2 = [.send 0 0 promise] ∧
      Keeper.step (firstVote 0) promise {ctx 0 with idleMs := 9_999} = (firstVote 0, .active 20_000, false) ∧
      (Keeper.step (firstVote 0) promise {ctx 0 with idleMs := 10_000}).2.1 =
        .promised (some (ballot 1)) 2 1 1 ∧
      (Keeper.step (firstVote 0) (.promise (ballot 2) (.quiet 1_000)) {ctx 0 with idleMs := 1_000}).2.1 =
        .promised (some (ballot 1)) 2 1 1 := by
  exact ⟨rfl, rfl, rfl, rfl⟩

private def rotatedHistoryKey : Life Nat :=
  let copy := firstVote 0
  let rotation : Entry Nat := .link (.reconfigure 1 1 0 ⟨0, 9⟩ 0 0)
  step 0 copy (.accept (ballot 1) 2 [rotation] 3 1)

/-- The old history key cannot discard the durable image of the same keeper. -/
theorem rekey_keeps_physical_copy :
    Keeper.step rotatedHistoryKey (.discard (ballot 1)) (ctx 0) =
      (rotatedHistoryKey, .invalidLink, false) := by decide

private def survivesLoss (count losses : Nat) : Bool :=
  let copies := (List.range count).map fun keeper =>
    (keeper, if keeper < losses then .gone else firstVoteIn count keeper)
  witnessedBy [sealEntry 1 0, .record 10] copies

#eval survivesLoss 3 1
#eval survivesLoss 5 2
#eval partialSeedFork

end Examples
end Logkeeper.Kernel.TraceCheck

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private instance : PayloadSize Nat := ⟨fun _ => 1⟩
private abbrev Model := System Nat

private def member (k : KeeperId) : Member := ⟨k, k + 10⟩

private def genesis : Genesis :=
  ⟨0, 0, 0, 0, ⟨3, 10_000, 32, 4, 8⟩,
    [(member 0, 0), (member 1, 1), (member 2, 2)]⟩

private def b (epoch : Nat) : Ballot := ⟨epoch, 0, epoch, .writer⟩
private def ctx (k : KeeperId) : Ctx := ⟨0, .writer, k, k + 10, 0⟩
private def request (k : KeeperId) (req : KRequest Nat) : Message Nat := ⟨req, ctx k⟩

private def play (s : Model) (m : Message Nat) : Model :=
  (s.send m).deliver m

private def deliveredBy (s : Model) (m : Message Nat) : Delivery Nat :=
  .step m (s.keepers m.context.member)

private theorem played {s : Model} (reachable : Reachable genesis s) (m : Message Nat)
    (admit : CanSend genesis s m) : Reachable genesis (play s m) :=
  ⟨reachable.1, .next (.next reachable.2 (.send m admit)) (.deliver m List.mem_cons_self)⟩

private theorem two_members (supports : Member → Prop)
    (left : supports (member 0)) (right : supports (member 1)) :
    Quorum (members genesis.members) supports := by
  refine ⟨fun k => decide (k = member 0 ∨ k = member 1), by decide, ?_⟩
  intro k _ voted
  rcases of_decide_eq_true voted with rfl | rfl
  · exact left
  · exact right

private def joinedA : Model := play initial (request 0 (.join genesis .create))
private def joined : Model := play joinedA (request 1 (.join genesis .create))

private def gA : Message Nat := request 0 (.promise (b 1) .none)
private def gB : Message Nat := request 1 (.promise (b 1) .none)
private def grantedA : Model := play joined gA
private def granted : Model := play grantedA gB

private def promiseA : Delivery Nat := deliveredBy joined gA
private def promiseB : Delivery Nat := deliveredBy grantedA gB
private def joinedImage : Sigma Nat := {genesis}

private def firstRound : SealRound genesis granted (b 1) where
  known := []
  promises := [promiseA, promiseB]
  winner := none
  knownCommitted := Or.inl rfl
  granted := by
    intro d listed
    simp only [List.mem_cons, List.not_mem_nil, or_false] at listed
    rcases listed with rfl | rfl
    · exact ⟨joinedImage, List.mem_cons_of_mem _ List.mem_cons_self, ⟨.none, rfl⟩, rfl, rfl⟩
    · exact ⟨joinedImage, List.mem_cons_self, ⟨.none, rfl⟩, rfl, rfl⟩
  olderSnapshots := by
    intro d listed image vote saved hasVote
    simp only [List.mem_cons, List.not_mem_nil, or_false] at listed
    rcases listed with rfl | rfl <;>
      have same := Life.live.inj (show Life.live joinedImage = Life.live image from saved) <;>
      subst image <;> contradiction
  quorate := by
    intro ensemble named
    change ensemble ∈ [genesis.members] at named
    have exactEnsemble := List.mem_singleton.mp named
    subst ensemble
    exact two_members _ ⟨promiseA, List.mem_cons_self, rfl⟩
      ⟨promiseB, List.mem_cons_of_mem _ List.mem_cons_self, rfl⟩
  winnerSource := by simp
  winnerFresh := by simp
  rankMax := by
    intro d listed image saved hasVote
    simp only [List.mem_cons, List.not_mem_nil, or_false] at listed
    rcases listed with rfl | rfl <;>
      have same := Life.live.inj (show Life.live joinedImage = Life.live image from saved) <;>
      subst image <;> contradiction

private def seal₁ : Entry Nat := .link (ownSeal (b 1) ([] : List (Entry Nat)))
private def ready₁ : Model := granted.finishSeal (b 1) firstRound.history
private def vote₁ (k : KeeperId) : Message Nat := request k (.accept (b 1) 0 [seal₁] 0 1)
private def votedA : Model := play ready₁ (vote₁ 0)
private def voted₁ : Model := play votedA (vote₁ 1)

private theorem assemble : Reachable genesis ready₁ := by
  have initialized : Reachable genesis (initial : Model) := by
    refine ⟨?_, .refl _⟩
    refine ⟨by decide, by decide, by decide, by decide, by decide⟩
  have playedA : Reachable genesis joinedA := played initialized _ rfl
  have joinedBoth : Reachable genesis joined := played playedA _ rfl
  have aPrompt : Reachable genesis grantedA := played joinedBoth _ trivial
  have electing : Reachable genesis granted := played aPrompt _ trivial
  exact ⟨initialized.1, .next electing.2 (.sealDone (b 1) firstRound rfl (by decide))⟩

private theorem vote₁_admissible (k : KeeperId) {s : Model}
    (seeded : s.seed (b 1) = some [seal₁]) (queue : s.issued (b 1) = [seal₁]) :
    CanSend genesis s (vote₁ k) := by
  simp only [CanSend, vote₁, request, seeded, queue]
  exact ⟨rfl, Nat.zero_le _, List.prefix_rfl, Nat.zero_le _, ⟨b 1, .empty _, Nat.le_refl _⟩,
    Or.inl trivial, by decide⟩

private theorem reached_voted : Reachable genesis voted₁ :=
  played (played assemble _ (vote₁_admissible 0 rfl rfl)) _ (vote₁_admissible 1 rfl rfl)

private theorem first_is_chosen : Chosen genesis voted₁ (b 1) [seal₁] := by
  refine .extend (.empty (b 1)) (Nat.le_refl _) ?_
  intro ensemble found
  change ensemble ∈ [genesis.members] at found
  have same := List.mem_singleton.mp found
  subst ensemble
  apply two_members
  · exact ⟨[seal₁], ⟨deliveredBy ready₁ (vote₁ 0), List.mem_cons_of_mem _ List.mem_cons_self,
      rfl, 0, [seal₁], 0, 1, 1, _, rfl, rfl, rfl, rfl, rfl⟩, List.prefix_rfl⟩
  · exact ⟨[seal₁], ⟨deliveredBy votedA (vote₁ 1), List.mem_cons_self,
      rfl, 0, [seal₁], 0, 1, 1, _, rfl, rfl, rfl, rfl, rfl⟩, List.prefix_rfl⟩


private theorem accepted_from_zero (s : Model) (ballot : Ballot) (k cut : Nat)
    (log : List (Entry Nat)) (seeded : (s.seed ballot).isSome)
    (issued : s.issued ballot = log) (inLog : cut ≤ log.length)
    (chosen : CommittedBy genesis s ballot.epoch (log.take cut)) :
    CanSend genesis s (request k (.accept ballot 0 log cut 1)) := by
  simp only [CanSend, request, issued, List.drop_zero]
  exact ⟨seeded, Nat.zero_le _, List.prefix_rfl, inLog, chosen, Or.inl trivial, by decide⟩

private theorem play_keeps_choice {s : Model} {ballot : Ballot} {log : List (Entry Nat)}
    (m : Message Nat) (chosen : Chosen genesis s ballot log) :
    Chosen genesis (play s m) ballot log :=
  chosen_of_deliveries (List.subset_cons_self _ _) chosen

private def publish (k : KeeperId) : Message Nat := request k (.accept (b 1) 0 [seal₁] 1 1)
private def publishedA : Model := play voted₁ (publish 0)
private def published : Model := play publishedA (publish 1)
private def row : Entry Nat := .record 17
private def issued : Model := published.issue (b 1) row
private def putRequest : Message Nat := request 0 (.accept (b 1) 1 [row] 1 1)
private def oneLane : Model := play issued putRequest
private def checkShort (k : KeeperId) : Message Nat := request k (.observe none 0)
private def observedA : Model := play oneLane (checkShort 0)
private def observed : Model := play observedA (checkShort 1)

private theorem before_adoption : Reachable genesis observed := by
  have pubA : Reachable genesis publishedA :=
    played reached_voted _ (accepted_from_zero _ _ _ _ _ rfl rfl (by decide)
      ⟨b 1, first_is_chosen, Nat.le_refl _⟩)
  have didPublish : Reachable genesis published :=
    played pubA _ (accepted_from_zero _ _ _ _ _ rfl rfl (by decide)
      ⟨b 1, play_keeps_choice (publish 0) first_is_chosen, Nat.le_refl _⟩)
  have appended : Reachable genesis issued :=
    ⟨didPublish.1, .next didPublish.2 (.issue (b 1) row ⟨rfl, rfl, Or.inl rfl, trivial⟩)⟩
  have selected : Chosen genesis issued (b 1) [seal₁] :=
    chosen_of_deliveries (s := published) (t := issued) (List.Subset.refl _)
      (play_keeps_choice (publish 1) (play_keeps_choice (publish 0) first_is_chosen))
  have start : AcceptedCopy issued (member 0) (b 1) [seal₁] :=
    ⟨deliveredBy voted₁ (publish 0), List.mem_cons_of_mem _ List.mem_cons_self,
      rfl, 0, [seal₁], 1, 1, 1, _, rfl, rfl, rfl, List.prefix_rfl⟩
  have oneAccepted : Reachable genesis oneLane :=
    played appended putRequest ⟨rfl, by decide, List.prefix_rfl, by decide, ⟨b 1, selected, Nat.le_refl _⟩,
      Or.inr start, by decide⟩
  exact played (played oneAccepted (checkShort 0) trivial) (checkShort 1) trivial

private def promptA : Message Nat := request 0 (.promise (b 2) .none)
private def promptB : Message Nat := request 1 (.promise (b 2) .none)
private def surveyedA : Model := play observed promptA
private def surveyed : Model := play surveyedA promptB
private def savedA : Delivery Nat := deliveredBy observed promptA
private def savedB : Delivery Nat := deliveredBy surveyedA promptB

private def acceptedA : Sigma Nat :=
  {genesis, promised := some (b 1), synced := some (b 1), log := [seal₁, row], cut := 1}

private def acceptedB : Sigma Nat :=
  {genesis, promised := some (b 1), synced := some (b 1), log := [seal₁], cut := 1}

private theorem from_saved {d : Delivery Nat} (fromEither : d ∈ [savedA, savedB]) :
    (d = savedA ∧ d.before = .live acceptedA) ∨ (d = savedB ∧ d.before = .live acceptedB) := by
  simp only [List.mem_cons, List.not_mem_nil, or_false] at fromEither
  rcases fromEither with rfl | rfl
  · exact Or.inl ⟨rfl, rfl⟩
  · exact Or.inr ⟨rfl, rfl⟩

private def secondRound : SealRound genesis surveyed (b 2) where
  known := []
  promises := [savedA, savedB]
  winner := some acceptedA
  knownCommitted := Or.inl rfl
  granted := by
    intro d listed
    rcases from_saved listed with ⟨rfl, previous⟩ | ⟨rfl, previous⟩
    · exact ⟨acceptedA, List.mem_cons_of_mem _ List.mem_cons_self, ⟨.none, rfl⟩, previous, rfl⟩
    · exact ⟨acceptedB, List.mem_cons_self, ⟨.none, rfl⟩, previous, rfl⟩
  olderSnapshots := by
    intro d listed image vote previous ranked
    rcases from_saved listed with ⟨_, a⟩ | ⟨_, a⟩ <;>
      have same := Life.live.inj (previous.symm.trans a) <;>
      subst image <;>
      have epoch := Option.some.inj ranked <;>
      subst vote <;> decide
  quorate := by
    intro ensemble named
    change ensemble ∈ [genesis.members] at named
    have exactEnsemble := List.mem_singleton.mp named
    subst ensemble
    exact two_members _ ⟨savedA, List.mem_cons_self, rfl⟩
      ⟨savedB, List.mem_cons_of_mem _ List.mem_cons_self, rfl⟩
  winnerSource := by
    intro state selected
    have same := Option.some.inj selected
    subst state
    exact ⟨savedA, List.mem_cons_self, rfl, rfl⟩
  winnerFresh := by
    intro state selected
    have same := Option.some.inj selected
    subst state
    rfl
  rankMax := by
    intro d listed image previous _
    refine ⟨acceptedA, rfl, ?_⟩
    rcases from_saved listed with ⟨_, a⟩ | ⟨_, a⟩ <;>
      have same := Life.live.inj (previous.symm.trans a) <;>
      subst image <;>
      exact ⟨by decide, fun _ => by decide⟩

private def ready₂ : Model := surveyed.finishSeal (b 2) secondRound.history
private def recoverEntry (k : KeeperId) : Message Nat :=
  request k (.accept (b 2) 0 secondRound.history 0 1)
private def recoveredA : Model := play ready₂ (recoverEntry 0)
private def recovered : Model := play recoveredA (recoverEntry 1)

private theorem after_adoption : Reachable genesis recovered := by
  have prepared : Reachable genesis surveyed :=
    played (played before_adoption promptA trivial) promptB trivial
  have decided : Reachable genesis ready₂ :=
    ⟨prepared.1, .next prepared.2 (.sealDone (b 2) secondRound rfl (by decide))⟩
  exact played (played decided _ (accepted_from_zero _ _ _ _ _ rfl rfl (by decide)
      ⟨b 2, .empty _, Nat.le_refl _⟩))
    _ (accepted_from_zero _ _ _ _ _ rfl rfl (by decide) ⟨b 2, .empty _, Nat.le_refl _⟩)

private theorem recovered_record : Chosen genesis recovered (b 2) [seal₁, row] := by
  let voted (history : List (Entry Nat)) (initialPart : history <+: secondRound.history) :=
    two_members (fun k => Holds recovered (b 2) k history)
      ⟨secondRound.history, ⟨deliveredBy ready₂ (recoverEntry 0),
        List.mem_cons_of_mem _ List.mem_cons_self, rfl, 0, secondRound.history, 0, 1, 3, _,
        rfl, rfl, rfl, rfl, rfl⟩, initialPart⟩
      ⟨secondRound.history, ⟨deliveredBy recoveredA (recoverEntry 1),
        List.mem_cons_self, rfl, 0, secondRound.history, 0, 1, 3, _,
        rfl, rfl, rfl, rfl, rfl⟩, initialPart⟩
  apply Chosen.extend (earlier := b 2) (history := [seal₁]) (entry := row)
  · refine .extend (.empty (b 2)) (Nat.le_refl _) ?_
    intro ensemble named
    change ensemble ∈ [genesis.members] at named
    have same := List.mem_singleton.mp named
    subst ensemble
    exact voted [seal₁] (List.prefix_append [seal₁] _)
  · exact Nat.le_refl _
  · intro ensemble named
    change ensemble ∈ [genesis.members] at named
    have same := List.mem_singleton.mp named
    subst ensemble
    exact voted [seal₁, row] (List.prefix_append [seal₁, row] _)

/-- KL20's recovery schedule. The old writer's record was accepted on one
lane. Both observations show the prior cut. A later seal adopts the record
and its installation quorum makes that record committed. -/
theorem adoption_witness :
    ∃ before after : Model,
      Reachable genesis before ∧ Reachable genesis after ∧
      (deliveredBy oneLane (checkShort 0)) ∈ before.delivered ∧
      (deliveredBy observedA (checkShort 1)) ∈ before.delivered ∧
      (deliveredBy oneLane (checkShort 0)).answer =
        .observed 2 1 1 (some (b 1)) (some (b 1)) false 0 0 [ownSeal (Payload := Nat) (b 1) []] ∧
      (deliveredBy observedA (checkShort 1)).answer =
        .observed 1 1 1 (some (b 1)) (some (b 1)) false 0 0 [ownSeal (Payload := Nat) (b 1) []] ∧
      after.seed (b 2) = some secondRound.history ∧ Chosen genesis after (b 2) [seal₁, row] := by
  exact ⟨observed, recovered, before_adoption, after_adoption,
    List.mem_cons_of_mem _ List.mem_cons_self, List.mem_cons_self, rfl, rfl, rfl, recovered_record⟩

end Logkeeper.Kernel.TraceCheck.Adoption

namespace Logkeeper.Kernel.TraceCheck

set_option warningAsError true

/-- Each row gives the event and the externally visible effects. The checker
recomputes the state and uses it as input to the next row. -/
def replay [DecidableEq Effect] (advance : State → Event → State × List Effect) :
    State → List (Event × List Effect) → Option State
  | state, [] => some state
  | state, (event, expected) :: rest =>
      let (next, emitted) := advance state event
      if emitted = expected then replay advance next rest else none

inductive Replayed (advance : State → Event → State × List Effect) :
    State → List (Event × List Effect) → State → Prop
  | finished (state) : Replayed advance state [] state
  | advance {state next final event expected rest} :
      advance state event = (next, expected) → Replayed advance next rest final →
      Replayed advance state ((event, expected) :: rest) final

theorem replay_sound [DecidableEq Effect] (advance : State → Event → State × List Effect)
    {before after : State} {rows : List (Event × List Effect)}
    (checked : replay advance before rows = some after) : Replayed advance before rows after := by
  induction rows generalizing before with
  | nil =>
      have same := Option.some.inj checked
      exact same ▸ .finished before
  | cons row rest ih =>
      obtain ⟨event, expected⟩ := row
      cases stepped : advance before event with
      | mk next emitted =>
          by_cases same : emitted = expected
          · have remaining : replay advance next rest = some after := by
              simpa [replay, stepped, same] using checked
            exact .advance (same ▸ stepped) (ih remaining)
          · simp [replay, stepped, same] at checked

variable {Payload : Type}

inductive SealVerdict (Payload : Type) where
  | sealed (ballot : Ballot) (issued : List (Entry Payload))
      (head floor : Lsn) (ensemble : Ensemble) (ended : Option Lsn)
  | fenced (promise : Ballot)
  | active (quietMs : Nat)
  | unauthorized
  | locate
  | unavailable
  deriving DecidableEq, Repr

private def sealVerdict : Seal.Result Payload → SealVerdict Payload
  | .sealed holder head floor ensemble ended => .sealed holder.ballot holder.issued head floor ensemble ended
  | .fenced promise => .fenced promise
  | .active quietMs => .active quietMs
  | .unauthorized => .unauthorized
  | .locate => .locate
  | .unavailable => .unavailable

inductive SealEffect (Payload : Type) where
  | send (rpc : Nat) (keeper : KeeperId) (request : KRequest Payload)
  | seeded (recovery : Seal.Recovery Payload)
  | complete (verdict : SealVerdict Payload)
  deriving DecidableEq, Repr

private def sealEffect : Seal.Effect Payload → SealEffect Payload
  | .send rpc keeper request => .send rpc keeper request
  | .seeded recovery => .seeded recovery
  | .complete verdict => .complete (sealVerdict verdict)

def replaySeal [DecidableEq Payload] (before : Seal.State Payload)
    (rows : List (Seal.Event Payload × List (SealEffect Payload))) : Option (Seal.State Payload) :=
  replay (fun state event =>
    let (next, effects) := Seal.advance state event
    (next, effects.map sealEffect)) before rows

def replayHolder [DecidableEq Payload] [PayloadSize Payload] (before : Holder.State Payload)
    (rows : List (Holder.Event Payload × List (Holder.Effect Payload))) : Option (Holder.State Payload) :=
  replay Holder.advance before rows

def replayObserve [DecidableEq Payload] (before : Observe.State)
    (rows : List (Observe.Event Payload × List (Observe.Effect Payload))) : Option Observe.State :=
  replay Observe.advance before rows

end Logkeeper.Kernel.TraceCheck

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private def querySeal
    (machine : Seal.State Nat) (keeper : KeeperId) (kernel : Model) : Seal.State Nat :=
  let contacted := Seal.advance machine (.contact keeper)
  match contacted.2 with
  | [.send rpc _ request] =>
    let answer := (Keeper.step (kernel.images keeper) request (ctx keeper)).2.1
    (Seal.advance contacted.1 (.reply rpc keeper answer)).1
  | _ => contacted.1

private def highMachine := Seal.start (Payload := Nat) genesis [] (b 2) .none 8
private def highA := play joined (request 0 (.promise (b 2) .none))
private def highQuorum := play highA (request 1 (.promise (b 2) .none))
private def expiredHigh := Seal.advance (querySeal (querySeal highMachine 0 joined) 1 highA) .exhaust
private def lowMachine := Seal.start (Payload := Nat) genesis [] (b 1) .none 8
private def lowA := play highQuorum (request 0 (.promise (b 1) .none))
private def lowQuorum := play lowA (request 1 (.promise (b 1) .none))
private def deniedLow := Seal.advance (querySeal (querySeal lowMachine 0 highQuorum) 1 lowA) .elect

private def completedAs (effects : List (Seal.Effect Nat)) (expected : Option Ballot) : Bool :=
  match effects, expected with
  | [.complete .unavailable], none => true
  | [.complete (.fenced q)], some ballot => q == ballot
  | _, _ => false

private def requestsLocate (effects : List (Seal.Effect Nat)) : Bool :=
  match effects with
  | [.complete .locate] => true
  | _ => false

/-- A Promise-only fence asks the shell to locate verified authority. The
higher attempt expires before election or installation. -/
theorem promise_only_fence :
    Reachable genesis lowQuorum ∧ lowQuorum.seed (b 2) = none ∧
      completedAs expiredHigh.2 none = true ∧ requestsLocate deniedLow.2 = true := by
  have formed : genesis.WellFormed := assemble.1
  have first := played (⟨formed, .refl initial⟩ : Reachable genesis (initial : Model))
    (request 0 (.join genesis .create)) rfl
  have second := played first (request 1 (.join genesis .create)) rfl
  have highFirst := played second (request 0 (.promise (b 2) .none)) trivial
  have highBoth := played highFirst (request 1 (.promise (b 2) .none)) trivial
  have lowFirst := played highBoth (request 0 (.promise (b 1) .none)) trivial
  have lowBoth := played lowFirst (request 1 (.promise (b 1) .none)) trivial
  exact ⟨lowBoth, rfl, rfl, rfl⟩

end Logkeeper.Kernel.TraceCheck.Adoption

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private def sendTo (holder : Holder.State Nat) (keeper : KeeperId) (kernel : Model) :
    Holder.State Nat × List (Holder.Effect Nat) :=
  let step := Holder.advance holder (.drive keeper 8)
  match step.2 with
  | [.send rpc _ request] =>
    let reply := (Keeper.step (kernel.images keeper) request (ctx keeper)).2.1
    ((Holder.advance step.1 (.reply rpc keeper reply)).1, step.2)
  | _ => step

private def installedHolder : Holder.State Nat :=
  let fresh := Holder.ofSeed genesis (b 1) [seal₁] 0 1
  let syncedA := (sendTo fresh 0 ready₁).1
  let synced := (sendTo syncedA 1 votedA).1
  let publicationA := (sendTo synced 0 voted₁).1
  (sendTo publicationA 1 publishedA).1

private def issuedByHolder :=
  (Holder.advance installedHolder (.submit 11 1 [17])).1

private def putByHolder := sendTo issuedByHolder 0 issued
private def failedByHolder := Holder.advance putByHolder.1 .close

private def observeAt (reader : Observe.State) (keeper : KeeperId) (kernel : Model) : Observe.State :=
  let contacted := Observe.advance (Payload := Nat) reader (.contact keeper)
  match contacted.2 with
  | [.send rpc _ request] =>
    let reply := (Keeper.step (kernel.images keeper) request (ctx keeper)).2.1
    (Observe.advance contacted.1 (.reply rpc keeper reply)).1
  | _ => contacted.1

private def reader := Observe.start genesis [] .acknowledged 0
private def checkedReader := observeAt (observeAt reader 0 oneLane) 1 observedA

/-- The issued row used by the kernel adoption witness is the exact outgoing
request from an append that reports Unavailable. The actual read machine sees
the earlier committed head before the later seal adopts that row. -/
theorem adopted_after_unavailable :
    putByHolder.2 = [.send 4 0 putRequest.request] ∧
      failedByHolder.2 = [.resolve 11 .unavailable] ∧
      (Observe.acknowledged checkedReader).any (fun (_, view) => view.head = 0) = true ∧
      Reachable genesis observed ∧ Reachable genesis recovered ∧
      Chosen genesis recovered (b 2) [seal₁, row] := by
  exact ⟨rfl, rfl, rfl, before_adoption, after_adoption, recovered_record⟩

end Logkeeper.Kernel.TraceCheck.Adoption

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private abbrev Run := Holder.State Nat × Model

private def runHolder : Nat → Run → Holder.Event Nat → Run × List (Holder.Effect Nat)
  | 0, prior, _ => (prior, [])
  | fuel + 1, (holder, kernel), event =>
      let (nextHolder, emitted) := Holder.advance holder event
      match emitted with
      | [.send rpc keeper payload] =>
          let call := request keeper payload
          let delivery := deliveredBy kernel call
          runHolder fuel (nextHolder, play kernel call) (.reply rpc keeper delivery.answer)
      | _ => ((nextHolder, kernel), emitted)

private def driveRun (prior : Run) (keeper : KeeperId) : Run :=
  (runHolder 3 prior (.drive keeper 8)).1

end Logkeeper.Kernel.TraceCheck.Adoption

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private abbrev Sealing := Seal.State Nat × Model

private def runSeal : Nat → Sealing → Seal.Event Nat → Sealing × List (Seal.Effect Nat)
  | 0, prior, _ => (prior, [])
  | fuel + 1, (machine, kernel), event =>
      let (next, emitted) := Seal.advance machine event
      match emitted with
      | [.send rpc keeper payload] =>
          let call := request keeper payload
          let delivery := deliveredBy kernel call
          runSeal fuel (next, play kernel call) (.reply rpc keeper delivery.answer)
      | [.seeded recovery] => ((next, kernel.finishSeal next.ballot recovery.seed), emitted)
      | _ => ((next, kernel), emitted)

private def appendWithoutMove (ticket : Nat) : Run × List (Holder.Effect Nat) :=
  let submitted := (runHolder 1 (installedHolder, published) (.submit ticket 1 [17])).1
  let issued := (submitted.1, submitted.2.issue (b 1) row)
  let written := ([0, 1, 0, 1] : List KeeperId).foldl driveRun issued
  runHolder 1 written (.finish ticket)

private def appendedRun (ticket : Nat) : Run := (appendWithoutMove ticket).1

private def endedRun : Run :=
  let acknowledged := appendedRun 8
  let ended := (runHolder 1 acknowledged (.end_ 9 1)).1
  let issuedEnd := (ended.1, ended.2.issue (b 1) (.link (.end_ 1 1)))
  ([0, 1, 0, 1] : List KeeperId).foldl driveRun issuedEnd

private def driveNewSeal (prior : Sealing) (keeper : KeeperId) : Sealing :=
  (runSeal 4 prior (.drive keeper 8)).1

private def installNextSeal (kernel : Model) (ballot : Ballot) : Sealing × List (Seal.Effect Nat) :=
  let fresh := Seal.start genesis [] ballot .none 8
  let contacted := ([0, 1, 2] : List KeeperId).foldl
    (fun prior keeper => (runSeal 4 prior (.contact keeper)).1) (fresh, kernel)
  let elected := (runSeal 1 contacted .elect).1
  let installed := ([0, 1, 0, 1] : List KeeperId).foldl driveNewSeal elected
  runSeal 1 installed .finish

private def sealSecond (kernel : Model) : Sealing × List (Seal.Effect Nat) := installNextSeal kernel (b 2)

private def sealAfterEnd : Sealing × List (Seal.Effect Nat) := sealSecond endedRun.2

private def returnedEnded (effects : List (Seal.Effect Nat)) : Bool :=
  match effects with
  | [.complete (.sealed holder head _ _ (some size))] =>
      holder.ballot == b 2 && head == 1 && size == 1
  | _ => false

private def viewAfterEnd : Option (KeeperId × Observe.View) :=
  let sealedKernel := sealAfterEnd.1.2
  let sampled := observeAt (observeAt reader 0 sealedKernel) 1 sealedKernel
  Observe.acknowledged sampled

/-- C6. A higher seal succeeds at the terminal size. Its subsequent view
retains the End marker and the same record count. -/
theorem seal_after_end_returns_size_and_ended_view :
    returnedEnded sealAfterEnd.2 = true ∧
      viewAfterEnd.any (fun (_, view) => view.head == 1 && view.ended) = true := by
  exact ⟨rfl, rfl⟩

/-- A short learner copy cannot install a floor beyond its published head.
Copying the three trimmed records and publishing the resulting cut admits it. -/
theorem learner_floor_requires_full_prefix :
    let learner : Life Nat := .live {genesis, promised := some (b 1)}
    let history := [seal₁, .record 13, .record 14, .record 15]
    (Keeper.step learner (.accept (b 1) 0 [seal₁] 1 4) (ctx 3)).2.1 = .invalidLink ∧
      (Keeper.step learner (.accept (b 1) 0 history 4 4) (ctx 3)).2.1 = .accepted 4 := by
  exact ⟨rfl, rfl⟩

private def replacement := sealSecond published

private def replacementAppend : List (Holder.Effect Nat) :=
  match replacement.2 with
  | [.complete (.sealed holder _ _ _ _)] =>
      let submitted := (runHolder 1 (holder, replacement.1.2) (.submit 14 1 [17])).1
      let issued := (submitted.1, submitted.2.issue (b 2) row)
      let written := ([0, 1, 0, 1] : List KeeperId).foldl driveRun issued
      (runHolder 1 written (.finish 14)).2
  | _ => []

/-- The old holder's local preflight can propose a stale Conflict after a
replacement has sealed and advanced the head. -/
def staleHolderResults : List (SealEffect Nat) × List (Holder.Effect Nat) × List (Holder.Effect Nat) :=
  (replacement.2.map sealEffect, replacementAppend, (Holder.advance installedHolder (.submit 41 2 [18])).2)

theorem stale_holder_conflict_needs_confirmation :
    staleHolderResults =
      ([.complete (.sealed (b 2) [seal₁, .link (.seal 2 0 2 .writer)] 0 1 genesis.members none)],
        [.resolve 14 (.ok 1)], [.resolve 41 (.refused (.conflict 0))]) := rfl

private def nextOwnBallot : Ballot := {b 1 with epoch := 2}

/-- A read pins the handle's current ballot before that same handle installs
another epoch. The confirmation can then report the newer epoch. -/
def sameSessionSealingView : List (SealEffect Nat) × Option (KeeperId × Observe.View) :=
  let attempt := installNextSeal published nextOwnBallot
  let reader := Observe.start genesis [] (.linearizable (some (b 1))) 1
  let confirmed := observeAt (observeAt reader 0 attempt.1.2) 1 attempt.1.2
  (attempt.2.map sealEffect, Observe.result confirmed)

theorem same_session_higher_seal_reads_old_ballot :
    sameSessionSealingView =
      ([.complete (.sealed ⟨2, 0, 1, .writer⟩ [seal₁, .link (.seal 2 0 1 .writer)] 0 1 genesis.members none)],
       some (1, ⟨2, 0, 1, some 2, some .writer, false, false, 0⟩)) := rfl

end Logkeeper.Kernel.TraceCheck.Adoption

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private def removed : KeeperId := 2
private def learner : KeeperId := 3
private def destination : Holder.Destination := ⟨2, member learner, 3, 0⟩

private def moveStarted : Run :=
  let copy := play published (request removed (.join genesis .create))
  (runHolder 4 (installedHolder, copy) (.startMove destination)).1

private def moveHeld : Run :=
  let ready := driveRun moveStarted learner
  (runHolder 1 ready (.hold 8)).1

private def moveIssued : Run :=
  let nextHolder := (runHolder 1 moveHeld .issueMove).1.1
  let link := destination.link 1 0
  (nextHolder, moveHeld.2.issue (b 1) (.link link))

/-- A move can hold a fresh append even when both ensembles have all their
copies. Loss bounds alone cannot equate outcomes at a finite call deadline. -/
theorem move_hold_can_delay_append_without_loss :
    Holder.holding moveHeld.1.moving = true ∧
      ([0, 1, removed, learner] : List KeeperId).all (fun keeper =>
        match moveHeld.2.images keeper with | .live _ => true | _ => false) = true ∧
      Holder.submit moveHeld.1 8 1 [17] = (moveHeld.1, []) ∧
      (runHolder 1 (([0, 1, 0, 1] : List KeeperId).foldl driveRun moveHeld) (.finish 8)).2 = [] ∧
      (appendWithoutMove 8).2 = [.resolve 8 (.ok 1)] := by
  exact ⟨rfl, rfl, rfl, rfl, rfl⟩

private def moved : Run :=
  let chosen := ([learner, 0, 1] : List KeeperId).foldl driveRun moveIssued
  let published := ([learner, 0, 1] : List KeeperId).foldl driveRun chosen
  (runHolder 1 published .finishMove).1

private def higher := Seal.start (Payload := Nat) genesis [] (b 3) .none 8
private def higherA := play moved.2 (request 0 (.promise (b 3) .none))
private def higherBoth := play higherA (request removed (.promise (b 3) .none))
private def higherUnavailable :=
  Seal.advance (querySeal (querySeal higher 0 moved.2) removed higherA) .exhaust

private def intermediate := Seal.start (Payload := Nat) genesis [] (b 2) .none 8
private def intermediateA := play higherBoth (request 0 (.promise (b 2) .none))
private def intermediateBoth := play intermediateA (request removed (.promise (b 2) .none))
private def intermediateFenced :=
  Seal.advance (querySeal (querySeal intermediate 0 higherBoth) removed intermediateA) .elect

private def afterFenceAppend : Run × List (Holder.Effect Nat) :=
  let submitted := (runHolder 1 (moved.1, intermediateBoth) (.submit 21 1 [17])).1
  let issued := (submitted.1, submitted.2.issue (b 1) row)
  let chosen := ([1, learner] : List KeeperId).foldl driveRun issued
  let published := ([1, learner] : List KeeperId).foldl driveRun chosen
  runHolder 1 published (.finish 21)

/-- Actual Seal and Append outcomes after an attempt used a retired ensemble. -/
def retiredEnsembleResults : List (SealEffect Nat) × List (SealEffect Nat) × List (Holder.Effect Nat) :=
  (higherUnavailable.2.map sealEffect, intermediateFenced.2.map sealEffect, afterFenceAppend.2)

/-- A promise majority on a retired ensemble requests verified authority.
The current holder can still publish on the new ensemble. -/
theorem retired_ensemble_fence_leaves_live_holder :
    Holder.governing moved.1 = [(member 0, 0), (member 1, 1), (member learner, 3)] ∧
      Holder.published moved.1 = 2 ∧
      completedAs higherUnavailable.2 none = true ∧
      requestsLocate intermediateFenced.2 = true ∧
      afterFenceAppend.2 = [.resolve 21 (.ok 1)] := by
  exact ⟨rfl, rfl, rfl, rfl, rfl⟩

private def higherOnNewEnsemble : Sealing × List (Seal.Effect Nat) :=
  let linger := play moved.2 (request removed (.promise (b 1) .none))
  let fresh := Seal.start genesis (links moved.1.issued) (b 3) .none 8
  let contacted := ([1, learner] : List KeeperId).foldl
    (fun prior keeper => (runSeal 4 prior (.contact keeper)).1) (fresh, linger)
  let waiting := (Seal.advance contacted.1 (.contact 0)).1
  let settled := (Seal.advance waiting (.expired (waiting.nextRpc - 1) 0)).1
  let elected := (runSeal 1 (settled, contacted.2) .elect).1
  let installed := ([1, learner, 1, learner] : List KeeperId).foldl driveNewSeal elected
  runSeal 1 installed .finish

/-- An old ensemble can have enough recently active copies to refuse a
guarded attempt even after the incoming ensemble has published a newer Seal. -/
def retiredEnsembleActivity : List (SealEffect Nat) × List (SealEffect Nat) :=
  let (installed, higher) := higherOnNewEnsemble
  let stale := Seal.start genesis [] (b 2) (.quiet 40) 8
  let answered := querySeal (querySeal stale 0 installed.2) removed installed.2
  let contacted := (Seal.advance answered (.contact 1)).1
  let expired := (Seal.advance contacted (.expired (contacted.nextRpc - 1) 1)).1
  (higher.map sealEffect, (Seal.advance expired .elect).2.map sealEffect)

theorem retired_ensemble_activity_needs_confirmation :
    retiredEnsembleActivity =
      ([.complete (.sealed (b 3) [seal₁, .link (destination.link 1 0), .link (.seal 3 0 3 .writer)]
        0 1 [(member 0, 0), (member 1, 1), (member learner, 3)] none)],
       [.complete (.active 40)]) := rfl

end Logkeeper.Kernel.TraceCheck.Adoption

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private def readBy (kernel : Model) (readers : List KeeperId) (reader : Observe.State) : Observe.State :=
  readers.foldl (fun reader keeper => observeAt reader keeper kernel) reader

private def headReader : Observe.State := Observe.start genesis [] (.linearizable none) 1

private def firstHead : Model :=
  let agreed := play observed (request 1 (.accept (b 1) 1 [row] 1 1))
  let published := ([0, 1] : List KeeperId).foldl (fun kernel keeper =>
    play kernel (request keeper (.accept (b 1) 2 [] 2 1))) agreed
  let joined := play published (request 2 (.join genesis .create))
  let granted := play joined (request 2 (.promise (b 1) .none))
  play granted (request 2 (.accept (b 1) 0 [seal₁, row] 2 1))

/-- A reply-lost Trim can raise one physical floor while a later
linearizable Observe completes on the other two keepers. -/
def singleTrimShadow : KReply Nat × Lsn × Option (KeeperId × Observe.View) :=
  let trim := request 0 (.trim (b 1) 1)
  let after := play firstHead trim
  let localFloor := match after.images 0 with
    | .live image => image.floor
    | _ => 0
  ((deliveredBy firstHead trim).answer, localFloor, Observe.result (readBy after [1, 2] headReader))

theorem single_trim_floor_is_local :
    singleTrimShadow =
      (.trimmed 2, 2, some (2, ⟨2, 1, 1, some 1, some .writer, false, false, 1⟩)) := rfl

private theorem first_head_reached : Reachable genesis firstHead := by
  let voteB := request 1 (.accept (b 1) 1 [row] 1 1)
  let agreed := play observed voteB
  let publishRecord k := request k (.accept (b 1) 2 [] 2 1)
  let publishedLeft := play agreed (publishRecord 0)
  let publishedBoth := play publishedLeft (publishRecord 1)
  let enrolled := play publishedBoth (request 2 (.join genesis .create))
  let granted := play enrolled (request 2 (.promise (b 1) .none))
  have sealInObserved : Chosen genesis observed (b 1) [seal₁] :=
    chosen_of_deliveries (s := voted₁) (t := observed) (fun d present =>
      List.mem_cons_of_mem _ (List.mem_cons_of_mem _ (List.mem_cons_of_mem _
        (List.mem_cons_of_mem _ (List.mem_cons_of_mem _ present))))) first_is_chosen
  have voteOnSeal : AcceptedCopy observed (member 1) (b 1) [seal₁] :=
    ⟨deliveredBy publishedA (publish 1), by decide, rfl, 0, [seal₁], 1, 1, 1, _, rfl, rfl, rfl, List.prefix_rfl⟩
  have votedBoth := played before_adoption voteB
    ⟨rfl, by decide, List.prefix_rfl, by decide, ⟨b 1, sealInObserved, Nat.le_refl _⟩,
      Or.inr voteOnSeal, by decide⟩
  let left := deliveredBy issued putRequest
  let right := deliveredBy observed voteB
  have recordChosen : Chosen genesis agreed (b 1) [seal₁, row] := by
    refine .extend (play_keeps_choice voteB sealInObserved) (Nat.le_refl _) ?_
    intro ensemble found
    change ensemble ∈ [genesis.members] at found
    have same := List.mem_singleton.mp found
    subst ensemble
    exact two_members _
      ⟨[seal₁, row], ⟨left, by decide, rfl, 1, [row], 1, 1, 2, _, rfl, rfl, rfl, rfl, rfl⟩, List.prefix_rfl⟩
      ⟨[seal₁, row], ⟨right, by decide, rfl, 1, [row], 1, 1, 2, _, rfl, rfl, rfl, rfl, rfl⟩, List.prefix_rfl⟩
  have acceptedLeft : AcceptedCopy agreed (member 0) (b 1) [seal₁, row] :=
    ⟨left, by decide, rfl, 1, [row], 1, 1, 2, _, rfl, rfl, rfl, List.prefix_rfl⟩
  have releasedLeft : Reachable genesis publishedLeft :=
    played votedBoth (publishRecord 0)
      ⟨rfl, by decide, List.prefix_rfl, by decide, ⟨b 1, recordChosen, Nat.le_refl _⟩,
        Or.inr acceptedLeft, by decide⟩
  have acceptedRight : AcceptedCopy publishedLeft (member 1) (b 1) [seal₁, row] :=
    ⟨right, by decide, rfl, 1, [row], 1, 1, 2, _, rfl, rfl, rfl, List.prefix_rfl⟩
  have releasedBoth : Reachable genesis publishedBoth :=
    played releasedLeft (publishRecord 1)
      ⟨rfl, by decide, List.prefix_rfl, by decide,
        ⟨b 1, play_keeps_choice (publishRecord 0) recordChosen, Nat.le_refl _⟩, Or.inr acceptedRight, by decide⟩
  have enrolledThird : Reachable genesis enrolled := played releasedBoth _ rfl
  have grantedThird : Reachable genesis granted := played enrolledThird _ trivial
  have stable := play_keeps_choice (request 2 (.promise (b 1) .none))
    (play_keeps_choice (request 2 (.join genesis .create))
      (play_keeps_choice (publishRecord 1) (play_keeps_choice (publishRecord 0) recordChosen)))
  exact played grantedThird _ (accepted_from_zero _ _ _ _ _ rfl rfl (by decide)
    ⟨b 1, stable, Nat.le_refl _⟩)

theorem single_trim_floor_has_reachable_origin :
    Reachable genesis (play firstHead (request 0 (.trim (b 1) 1))) :=
  played first_head_reached _ trivial

private def secondHead : Model :=
  let next := Entry.record 18
  let issued := firstHead.issue (b 1) next
  let voted := ([0, 1] : List KeeperId).foldl (fun kernel keeper =>
    play kernel (request keeper (.accept (b 1) 2 [next] 2 1))) issued
  ([0, 1] : List KeeperId).foldl (fun kernel keeper =>
    play kernel (request keeper (.accept (b 1) 3 [] 3 1))) voted

private def floorWaiting : Observe.State :=
  (Observe.advance (Payload := Nat) (readBy observed [0, 1, 2] headReader) .evaluate).1

private def laterTrim : Model := ([1, 2] : List KeeperId).foldl (fun kernel keeper =>
  play kernel (request keeper (.trim (b 1) 1))) secondHead

/-- The second read sees the trim and the later record cut on different
copies. A majority at the older cut cannot complete that round. -/
def incomparableHeadViews : Option (KeeperId × Observe.View) × Option (KeeperId × Observe.View) :=
  (Observe.result (readBy secondHead [0, 1] headReader), Observe.result (readBy laterTrim [1, 2] floorWaiting))

theorem overlapping_heads_wait_for_joint_frontier :
    floorWaiting.phase = .confirming ⟨some (b 1), 2, 1⟩ ∧
    incomparableHeadViews =
      (some (1, ⟨3, 2, 1, some 1, some .writer, false, false, 2⟩), none) :=
  ⟨rfl, rfl⟩

private def jointFrontier (reader : Observe.State) : Option (KeeperId × Observe.View) :=
  Observe.result reader

private def combinedFrontier : Model :=
  play laterTrim (request 2 (.accept (b 1) 2 [.record 18] 3 2))

/-- Confirming both maxima rejects the split result and admits the next
round once both copies publish the later head together with the new floor. -/
theorem confirmation_waits_for_head_and_floor :
    jointFrontier (readBy laterTrim [1, 2] floorWaiting) = none ∧
    jointFrontier (readBy combinedFrontier [1, 2] floorWaiting) =
      some (2, ⟨3, 2, 2, some 1, some .writer, false, false, 1⟩) := by
  exact ⟨rfl, rfl⟩

/-- Discovering another route retains evidence received before Locate. A
reconstructed reader can finish when the jointly published bounds arrive. -/
theorem locate_retains_head_and_floor :
    let sampled := readBy laterTrim [1] floorWaiting
    let rebuilt := Observe.restart sampled [] 1
    Observe.result (readBy firstHead [0, 1] rebuilt) = none ∧
      Observe.result (readBy combinedFrontier [1, 2] rebuilt) =
        some (2, ⟨3, 2, 2, some 1, some .writer, false, false, 1⟩) := by
  exact ⟨rfl, rfl⟩

end Logkeeper.Kernel.TraceCheck.Adoption

namespace Logkeeper.Kernel.TraceCheck.Adoption

open _root_.Logkeeper.Kernel.System

set_option warningAsError true

private def issuedRecordRun : Run :=
  let (holder, kernel) := appendedRun 50
  let joined := play kernel (request removed (.join genesis .create))
  let promised := play joined (request removed (.promise (b 1) .none))
  (holder, play promised (request removed (.accept (b 1) 0 [seal₁, row] 2 1)))

private def trimWithDelayedReplies : Run :=
  let (holder, kernel) := issuedRecordRun
  (holder.noteTrimDispatch 1, ([0, removed] : List KeeperId).foldl (fun kernel keeper =>
    play kernel (request keeper (.trim (b 1) 1))) kernel)

private def moveRecordRun (before : Run) : Run × List (Holder.Effect Nat) :=
  let started := (runHolder 4 before (.startMove destination)).1
  let ready := driveRun started learner
  let held := (runHolder 1 ready (.hold 8)).1
  let nextHolder := (runHolder 1 held .issueMove).1.1
  let link := destination.link 1 1
  let issued := (nextHolder, held.2.issue (b 1) (.link link))
  let chosen := ([learner, 0, 1] : List KeeperId).foldl driveRun issued
  let advanced := ([learner, 0, 1] : List KeeperId).foldl driveRun chosen
  runHolder 1 advanced .finishMove

/-- The outgoing floor can be observable while the Trim receipts are
still in flight. Moving carries that floor into the new ensemble. -/
def moveObservedFloors : List (Holder.Effect Nat) × Option (KeeperId × Observe.View) × Option (KeeperId × Observe.View) :=
  let (moved, effects) := moveRecordRun trimWithDelayedReplies
  let old := readBy trimWithDelayedReplies.2 [0, removed] headReader
  let new := readBy moved.2 [1, learner] (Observe.start genesis (links moved.1.issued) (.linearizable none) 1)
  (effects, jointFrontier old, jointFrontier new)

theorem move_carries_dispatched_trim_without_receipts :
    moveObservedFloors =
      ([.moveDone (.ok 1)], some (2, ⟨2, 1, 2, some 1, some .writer, false, false, 0⟩),
        some (3, ⟨3, 1, 2, some 1, some .writer, false, false, 0⟩)) := rfl

/-- Accounting for the delivered trim quorum before moving carries the floor
through learner admission and joint publication. -/
theorem move_carries_confirmed_floor_after_trim_receipts :
    let accounted := (runHolder 1 trimWithDelayedReplies (.trimmed 1 [(0, 2), (removed, 2)])).1
    let (moved, effects) := moveRecordRun accounted
    let new := readBy moved.2 [1, learner] (Observe.start genesis (links moved.1.issued) (.linearizable none) 1)
    effects = [.moveDone (.ok 1)] ∧
      jointFrontier new = some (3, ⟨3, 1, 2, some 1, some .writer, false, false, 0⟩) := by
  exact ⟨rfl, rfl⟩

end Logkeeper.Kernel.TraceCheck.Adoption
