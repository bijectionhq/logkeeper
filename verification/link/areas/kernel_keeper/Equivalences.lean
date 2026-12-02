import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Keeper

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated.kernel_keeper

open Classical

private abbrev IdentityRep := Kernel.IdentityId → Vector UInt8 32
private abbrev PreservesIdentity (rep : IdentityRep) :=
  Function.Injective fun id => (rep id).toList

private def role : Kernel.Role → IdentityClass
  | .client => .Client
  | .writer => .Writer
  | .repairer => .Repairer

private def tenure : Kernel.Tenure → Tenure
  | .writer => .Writer
  | .custody => .Custody

private def joinRole : Kernel.JoinRole → JoinRole
  | .create => .Create
  | .learn => .Learn

private def requestGuard : Kernel.Guard → Option Nat
  | .none => none
  | .quiet ms => some ms

private def cappedGuard (guard : Kernel.Guard) (quiet : Nat) : Kernel.Guard :=
  match guard with
  | .none => .none
  | .quiet ms => .quiet (min ms quiet)

private def ballot (rep : IdentityRep) (b : Kernel.Ballot) : Ballot :=
  ⟨b.epoch, rep b.identity, b.proposal, tenure b.tenure⟩

private def context (rep : IdentityRep) (ctx : Kernel.Ctx) : Ctx :=
  ⟨rep ctx.identity, role ctx.class, ⟨ctx.keeper⟩, Vector.replicate 32 0, ctx.idleMs, false⟩

private theorem identity_eq {rep : IdentityRep} (injective : PreservesIdentity rep)
    (a b : Kernel.IdentityId) : (rep a).toList = (rep b).toList ↔ a = b :=
  ⟨fun h => injective h, congrArg (fun id => (rep id).toList)⟩

private theorem tenure_eq (a b : Kernel.Tenure) : tenure a = tenure b ↔ a = b := by
  cases a <;> cases b <;> simp [tenure]

private theorem matchingBallots (rep : IdentityRep) (injective : PreservesIdentity rep)
    (a b : Kernel.Ballot) : spec_same_ballot (ballot rep a) (ballot rep b) ↔ a = b := by
  cases a
  cases b
  simp [spec_same_ballot, ballot, identity_eq injective, tenure_eq, and_assoc]

theorem link_role_allows (r : Kernel.Role) (t : Kernel.Tenure) :
    role_allows (role r) (tenure t) ↔ Kernel.RoleAllows r t := by
  cases r <;> cases t <;> simp [role_allows, Kernel.RoleAllows, role, tenure]

theorem link_authorized (rep : IdentityRep) (injective : PreservesIdentity rep)
    (ctx : Kernel.Ctx) (b : Kernel.Ballot) :
    spec_authorized (context rep ctx) (ballot rep b) ↔ Kernel.Authorized ctx b := by
  simpa [spec_authorized, spec_role_allows, role_allows, Kernel.Authorized,
    ballot, context, identity_eq injective] using
    and_congr_right (fun _ : b.identity = ctx.identity => link_role_allows ctx.class b.tenure)

private theorem confirmedPromise (rep : IdentityRep) (injective : PreservesIdentity rep)
    (promised : Option Kernel.Ballot) (b : Kernel.Ballot) :
    spec_promised_matches (promised.map (ballot rep)) (ballot rep b) ↔ promised = some b := by
  cases promised <;> simp [spec_promised_matches, matchingBallots rep injective]

private theorem fencedPromise (rep : IdentityRep) (injective : PreservesIdentity rep)
    (promised : Option Kernel.Ballot) (b : Kernel.Ballot) :
    spec_fence_admits (promised.map (ballot rep)) (ballot rep b) ↔ Kernel.FenceAdmits promised b := by
  cases promised with
  | none => simp [spec_fence_admits, Kernel.FenceAdmits]
  | some p =>
    change (p.epoch < b.epoch ∨ spec_same_ballot (ballot rep p) (ballot rep b)) ↔ _
    simpa [Kernel.FenceAdmits] using or_congr Iff.rfl (matchingBallots rep injective p b)

theorem link_guard_admits (rep : IdentityRep) (injective : PreservesIdentity rep)
    (promised : Option Kernel.Ballot) (b : Kernel.Ballot) (guard : Kernel.Guard) (idle quiet : Nat) :
    spec_guard_admits (promised.map (ballot rep)) (ballot rep b) (requestGuard guard) idle quiet ↔
      Kernel.GuardAdmits promised b (cappedGuard guard quiet) idle quiet := by
  have none : optionNone (promised.map (ballot rep)) ↔ promised = none := by
    cases promised <;> simp [optionNone]
  simp only [spec_guard_admits, Kernel.GuardAdmits, none, confirmedPromise rep injective, or_assoc]
  cases h : b.tenure <;> cases guard <;>
    simp [ballot, tenure, h, requestGuard, spec_writer_guard, cappedGuard, or_assoc]
  rename_i ms
  have deadline : min ms quiet ≤ idle ↔ ms ≤ idle ∨ quiet ≤ idle := by omega
  rw [deadline]

theorem link_join_case {Payload : Type} (genesis : Kernel.Genesis) (r : Kernel.JoinRole) (ctx : Kernel.Ctx)
    (allowed : Kernel.Keeper.joinAdmits ctx.class) :
    absent_join_admits (joinRole r) (decide (ctx.member ∈ Kernel.members genesis.members)) ↔
      (Kernel.Keeper.join (Payload := Payload) .absent genesis r ctx).2.1 = .joined := by
  by_cases named : ctx.member ∈ Kernel.members genesis.members <;> cases r <;>
    simp [absent_join_admits, joinRole, Kernel.Keeper.join, Kernel.Keeper.reply, allowed, named]

theorem link_promise_admits {Payload : Type} (rep : IdentityRep) (injective : PreservesIdentity rep)
    (state : Kernel.Sigma Payload) (ctx : Kernel.Ctx) (b : Kernel.Ballot) (guard : Kernel.Guard) :
    spec_promise_admits (state.promised.map (ballot rep)) (ballot rep b) (requestGuard guard)
      (context rep ctx) state.params.quietMs ↔
      (Kernel.Keeper.promise true state b (cappedGuard guard state.params.quietMs) ctx).2.2 = true := by
  rw [spec_promise_admits, link_authorized rep injective, fencedPromise rep injective]
  change (_ ∧ spec_guard_admits _ _ _ ctx.idleMs _) ↔ _
  rw [link_guard_admits rep injective]
  by_cases authorized : Kernel.Authorized ctx b <;>
    by_cases fenced : Kernel.FenceAdmits state.promised b <;>
    by_cases quiet : Kernel.GuardAdmits state.promised b (cappedGuard guard state.params.quietMs)
      ctx.idleMs state.params.quietMs <;>
    simp [Kernel.Keeper.promise, Kernel.Keeper.reply, authorized, fenced, quiet]

theorem link_accept_admits {Payload : Type} [DecidableEq Payload]
    (state : Kernel.Sigma Payload) (b : Kernel.Ballot) (start : Nat) (entries : List (Kernel.Entry Payload))
    (cutBound : state.cut ≤ state.log.length)
    (same : state.synced = some b →
      let old := state.log.drop start
      let overlap := min old.length entries.length
      old.take overlap = entries.take overlap)
    (adoption : state.synced ≠ some b →
      ((Kernel.Keeper.committedLog state).drop start).take entries.length =
        entries.take (state.cut - start)) :
    accepts_span start (start + entries.length)
      (if state.synced = some b then state.log.length else state.cut) (decide (state.synced = some b)) ↔
      (Kernel.Keeper.planAccept state b start entries).isSome = true := by
  by_cases installed : state.synced = some b
  · have matching := same installed
    simp [List.length_drop] at matching
    simp [accepts_span, Kernel.Keeper.planAccept, installed, matching]
  · by_cases before : start ≤ state.cut
    · have keptLength : (state.log.take start).length = start :=
        List.length_take_of_le (Nat.le_trans before cutBound)
      have cutLength : (Kernel.Keeper.committedLog state).length = state.cut :=
        List.length_take_of_le cutBound
      have matchingCut : (state.log.take start ++ entries).take state.cut = Kernel.Keeper.committedLog state ↔
          state.cut ≤ start + entries.length := by
        constructor
        · intro equal
          have lengthEqual := congrArg List.length equal
          rw [List.length_take, List.length_append, keptLength, cutLength] at lengthEqual
          omega
        · intro enough
          have covered : ((Kernel.Keeper.committedLog state).drop start).length ≤ entries.length := by
            rw [List.length_drop, cutLength]
            omega
          have tail := adoption installed
          rw [List.take_of_length_le covered] at tail
          have front : (Kernel.Keeper.committedLog state).take start = state.log.take start := by
            simp [Kernel.Keeper.committedLog, List.take_take, Nat.min_eq_left before]
          rw [List.take_append, keptLength, List.take_take, Nat.min_eq_right before, ← tail, ← front,
            List.take_append_drop]
      simp [accepts_span, Kernel.Keeper.planAccept, installed, before, matchingCut, ge_iff_le]
    · simp [accepts_span, Kernel.Keeper.planAccept, installed, before]

theorem link_fetch_admits {Payload : Type} (rep : IdentityRep) (injective : PreservesIdentity rep)
    (state : Kernel.Sigma Payload) (ctx : Kernel.Ctx) (b : Kernel.Ballot) (start max : Nat) :
    spec_fetch_admits (state.promised.map (ballot rep)) (ballot rep b) (context rep ctx) ↔
      (Kernel.Keeper.fetch state b start max ctx).2.1 = .entries start ((state.log.drop start).take max) := by
  rw [spec_fetch_admits, link_authorized rep injective, confirmedPromise rep injective]
  by_cases authorized : Kernel.Authorized ctx b <;> by_cases promised : state.promised = some b <;>
    simp [Kernel.Keeper.fetch, Kernel.Keeper.reply, authorized, promised]

theorem link_trim_admits {Payload : Type} (state : Kernel.Sigma Payload) (ctx : Kernel.Ctx)
    (b : Kernel.Ballot) (through : Nat) (allowed : Kernel.Authorized ctx b) (promised : state.promised = some b) :
    trim_admits through (Kernel.Keeper.head state) (decide (state.synced = some b)) (tenure b.tenure) ↔
      (Kernel.Keeper.trim state b through ctx).2.1 = .trimmed (max state.floor (through + 1)) := by
  cases current : b.tenure <;> by_cases installed : state.synced = some b <;>
    by_cases within : through ≤ Kernel.Keeper.head state <;>
    simp [trim_admits, Kernel.Keeper.trim, Kernel.Keeper.reply, tenure, current, installed, within,
      Nat.not_lt_of_ge, Nat.lt_of_not_ge, allowed, promised]

theorem link_observe_activity {Payload : Type} (rep : IdentityRep) (injective : PreservesIdentity rep)
    (state : Kernel.Sigma Payload) (ctx : Kernel.Ctx) (b : Option Kernel.Ballot) :
    observe_activity (b.map (ballot rep)) (state.promised.map (ballot rep)) (context rep ctx) ↔
      Kernel.Keeper.confirms state b ctx = true := by
  cases b with
  | none => simp [observe_activity, Kernel.Keeper.confirms]
  | some requested =>
    change (role ctx.class ≠ .Client ∧
      (spec_promised_matches (state.promised.map (ballot rep)) (ballot rep requested) ∧
        (rep requested.identity).toList = (rep ctx.identity).toList)) ↔ _
    rw [confirmedPromise rep injective, identity_eq injective]
    by_cases confirmed : state.promised = some requested
    · cases h : ctx.class <;> simp [Kernel.Keeper.confirms, confirmed, h, role]
    · have other : some requested ≠ state.promised := Ne.symm confirmed
      cases h : ctx.class <;> simp [Kernel.Keeper.confirms, confirmed, other, h, role]

theorem link_discard_admits {Payload : Type} (rep : IdentityRep) (injective : PreservesIdentity rep)
    (state : Kernel.Sigma Payload) (ctx : Kernel.Ctx) (b : Kernel.Ballot) :
    let named := ctx.member ∈ Kernel.members (Kernel.gov state.genesis state.log state.log.length)
    discard_admits (ballot rep b) (state.promised.map (ballot rep)) (decide named) (context rep ctx) ↔
      (Kernel.Keeper.discard state b ctx).2.1 = .departed := by
  dsimp
  rw [discard_admits, link_authorized rep injective, fencedPromise rep injective]
  by_cases allowed : Kernel.Authorized ctx b <;> by_cases fenced : Kernel.FenceAdmits state.promised b <;>
    by_cases named : ctx.member ∈ Kernel.members (Kernel.gov state.genesis state.log state.log.length) <;>
    simp [Kernel.Keeper.discard, Kernel.Keeper.reply, allowed, fenced, named]

private def suffix {Payload : Type} (admit : Bool → Bool → Bool → Prop)
    (b : Kernel.Ballot) (sealed : Bool) : List (Kernel.Entry Payload) → Prop
  | [] => True
  | .record _ :: rest => admit (decide (b.tenure = .custody)) sealed false ∧ suffix admit b sealed rest
  | .link link :: rest => admit (decide (b.tenure = .custody)) sealed link.isReconfigure ∧
      suffix admit b (sealed || link.isSeal b) rest

theorem link_tenure_admits {Payload : Type} (b : Kernel.Ballot) (plan : Kernel.Keeper.AcceptPlan Payload) :
    suffix tenure_admits b ((Kernel.links plan.kept).any (Kernel.Link.isSeal b)) plan.added ↔
      Kernel.Keeper.TenureAdmits b plan := by
  let sealed := (Kernel.links plan.kept).any (Kernel.Link.isSeal b)
  change suffix tenure_admits b sealed plan.added ↔
    b.tenure = .writer ∨ Kernel.Keeper.custodySuffix b sealed plan.added = true
  generalize plan.added = entries
  generalize sealed = start
  induction entries generalizing start with
  | nil => simp [suffix, Kernel.Keeper.custodySuffix]
  | cons entry rest ih =>
    cases entry <;> cases h : b.tenure <;> cases start <;>
      simp [suffix, tenure_admits, Kernel.Keeper.custodySuffix, ih, h]

local instance (Payload : Type) : Nonempty (Kernel.Keeper.Result Payload) :=
  ⟨(.absent, .gone, false)⟩

private def isJoin {Payload : Type} : Kernel.KRequest Payload → Bool
  | .join _ _ => true
  | _ => false

private def isLive {Payload : Type} : Kernel.Life Payload → Bool
  | .live _ => true
  | _ => false

private def isDeparted {Payload : Type} : Kernel.Life Payload → Bool
  | .departed _ => true
  | _ => false

private def joinArm {Payload : Type} (life : Kernel.Life Payload) (ctx : Kernel.Ctx)
    (req : Kernel.KRequest Payload) : Kernel.Keeper.Result Payload :=
  match req with
  | .join genesis role => Kernel.Keeper.join life genesis role ctx
  | _ => Kernel.Keeper.reply life .gone

private def liveArm {Payload : Type} [DecidableEq Payload] [Kernel.PayloadSize Payload]
    (life : Kernel.Life Payload) (ctx : Kernel.Ctx) (req : Kernel.KRequest Payload) :
    Kernel.Keeper.Result Payload :=
  match life with
  | .live state =>
    match req with
    | .join genesis role => Kernel.Keeper.join life genesis role ctx
    | .promise b guard => Kernel.Keeper.promise true state b guard ctx
    | .accept b start entries cut floor => Kernel.Keeper.accept state b start entries cut floor ctx
    | .fetch b fromIdx max => Kernel.Keeper.fetch state b fromIdx max ctx
    | .trim b through => Kernel.Keeper.trim state b through ctx
    | .observe b afterLink => Kernel.Keeper.observe state b afterLink ctx
    | .discard b => Kernel.Keeper.discard state b ctx
  | _ => Kernel.Keeper.reply life .gone

/-- The production dispatch postcondition selects the same whole transition as
`Keeper.step` when applied to the arm semantics of the abstract kernel. -/
theorem link_step {Payload : Type} [DecidableEq Payload] [Kernel.PayloadSize Payload]
    (life : Kernel.Life Payload) (req : Kernel.KRequest Payload) (ctx : Kernel.Ctx) :
    spec_step (isJoin req) (isLive life) (isDeparted life)
        (joinArm life ctx req) (liveArm life ctx req)
        (Kernel.Keeper.reply life .departed) (Kernel.Keeper.reply life .gone) =
      Kernel.Keeper.step life req ctx := by
  cases req <;> cases life <;>
    simp [spec_step, Kernel.Keeper.step, Kernel.Keeper.stepWithGuard, isJoin, isLive,
      isDeparted, joinArm, liveArm]

end Logkeeper.Generated.kernel_keeper
