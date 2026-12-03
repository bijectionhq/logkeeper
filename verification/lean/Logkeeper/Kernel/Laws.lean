import Logkeeper.Kernel.Observe
import Logkeeper.Kernel.Prefix
import Logkeeper.Kernel.Seal

import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Quorum

namespace Logkeeper.Kernel.Keeper

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- KK1. The checks are evaluated in the order shown here. -/
theorem promise_admits (s : Sigma Payload) (b : Ballot) (guard : Guard) (ctx : Ctx) :
    (step (.live s) (.promise b guard) ctx).2.2 = true ↔
      Authorized ctx b ∧ FenceAdmits s.promised b ∧
        GuardAdmits s.promised b guard ctx.idleMs s.params.quietMs := by
  by_cases auth : Authorized ctx b <;> by_cases fence : FenceAdmits s.promised b <;>
    by_cases quiet : GuardAdmits s.promised b guard ctx.idleMs s.params.quietMs <;>
    simp [step, stepWithGuard, promise, reply, auth, fence, quiet]

theorem promise_refusal_order (s : Sigma Payload) (b : Ballot) (guard : Guard) (ctx : Ctx) :
    (¬Authorized ctx b → step (.live s) (.promise b guard) ctx = reply (.live s) .unauthorized) ∧
    (Authorized ctx b → ¬FenceAdmits s.promised b →
      step (.live s) (.promise b guard) ctx = reply (.live s) (.fenced s.promised)) ∧
    (Authorized ctx b → FenceAdmits s.promised b →
      ¬GuardAdmits s.promised b guard ctx.idleMs s.params.quietMs →
      step (.live s) (.promise b guard) ctx = reply (.live s) (guardRefusal b guard s.params.quietMs)) := by
  constructor
  · intro auth
    simp [step, stepWithGuard, promise, auth]
  constructor
  · intro auth fence
    simp [step, stepWithGuard, promise, auth, fence]
  · intro auth fence quiet
    simp [step, stepWithGuard, promise, auth, fence, quiet]

theorem promise_eq_grant (s : Sigma Payload) (b : Ballot) (guard : Guard) (ctx : Ctx)
    (auth : Authorized ctx b) (fence : FenceAdmits s.promised b)
    (quiet : GuardAdmits s.promised b guard ctx.idleMs s.params.quietMs) :
    step (.live s) (.promise b guard) ctx =
      (.live {s with promised := some b}, .promised s.synced s.log.length s.cut s.floor, true) := by
  simp [step, stepWithGuard, promise, auth, fence, quiet]

theorem fence_epoch {old b : Ballot} (grant : FenceAdmits (some old) b) :
    old.epoch ≤ b.epoch ∧ (old.epoch = b.epoch → old = b) := by
  simp [FenceAdmits] at grant
  rcases grant with higher | rfl
  · exact ⟨Nat.le_of_lt higher, fun equal => False.elim (Nat.ne_of_lt higher equal)⟩
  · exact ⟨Nat.le_refl _, fun _ => rfl⟩

/-- State changes of a live keeper, with the premises established by the actual step. -/
inductive Change (s : Sigma Payload) (ctx : Ctx) : KRequest Payload → Life Payload → Prop
  | unchanged (request) : Change s ctx request (.live s)
  | promise (b : Ballot) (guard : Guard) (auth : Authorized ctx b) (fence : FenceAdmits s.promised b) :
      Change s ctx (.promise b guard) (.live {s with promised := some b})
  | accept (b : Ballot) (start : Nat) (entries : List (Entry Payload)) (cut floor : Nat)
      (plan : AcceptPlan Payload) (auth : Authorized ctx b) (promised : s.promised = some b)
      (planned : planAccept s b start entries = some plan)
      (installed : s.synced.isSome → installsSeal plan b = true)
      (valid : validSuffix s.genesis plan.kept plan.added = true)
      (tenure : TenureAdmits b plan) (input : acceptInputAdmits s b plan cut floor = true)
      (limits : recordLimits s.params plan (max s.floor floor) = true) :
      Change s ctx (.accept b start entries cut floor) (.live (install s b plan cut floor))
  | trim (b : Ballot) (through : Nat)
      (auth : Authorized ctx b) (writer : b.tenure = .writer)
      (promised : s.promised = some b) (synced : s.synced = some b) (within : through ≤ head s) :
      Change s ctx (.trim b through) (.live {s with floor := max s.floor (through + 1)})
  | discard (b : Ballot) (auth : Authorized ctx b) (fence : FenceAdmits s.promised b)
      (removed : ctx.keeper ∉ keeperIds (gov s.genesis s.log s.log.length)) :
      Change s ctx (.discard b)
        (.departed ⟨links s.log, (links (committedLog s)).length⟩)

theorem step_changes (s : Sigma Payload) (request : KRequest Payload) (ctx : Ctx) :
    Change s ctx request (step (.live s) request ctx).1 := by
  cases request with
  | join g role =>
      by_cases admitted : joinAdmits ctx.class
      · simp only [step, stepWithGuard, join, admitted, not_true_eq_false, ite_false, reply]
        exact .unchanged _
      · simp [step, stepWithGuard, join, admitted, reply, Change.unchanged]
  | promise b guard =>
      by_cases auth : Authorized ctx b <;> by_cases fence : FenceAdmits s.promised b <;>
        by_cases quiet : GuardAdmits s.promised b guard ctx.idleMs s.params.quietMs <;>
        simp [step, stepWithGuard, promise, reply, auth, fence, quiet, Change.unchanged,
          Change.promise]
  | accept b start entries cut floor =>
      change Change s ctx (.accept b start entries cut floor) (accept s b start entries cut floor ctx).1
      unfold accept
      split
      · exact .unchanged _
      · rename_i auth
        split
        · exact .unchanged _
        · rename_i promised
          split
          · exact .unchanged _
          · rename_i plan planned
            split
            · exact .unchanged _
            · rename_i installed
              split
              · exact .unchanged _
              · rename_i valid
                split
                · exact .unchanged _
                · rename_i input
                  split
                  · exact .unchanged _
                  · rename_i limits
                    have validInput : acceptInputAdmits s b plan cut floor = true := by
                      cases actual : acceptInputAdmits s b plan cut floor
                      · exact False.elim (input actual)
                      · rfl
                    have hasSeal (someVote : s.synced.isSome) : installsSeal plan b = true := by
                      cases value : installsSeal plan b
                      · exact False.elim (installed ⟨someVote, value⟩)
                      · rfl
                    have inLimits : recordLimits s.params plan (max s.floor floor) = true := by
                      cases value : recordLimits s.params plan (max s.floor floor)
                      · exact False.elim (limits value)
                      · rfl
                    have admissible := Decidable.not_not.mp valid
                    exact .accept b start entries cut floor plan (Decidable.not_not.mp auth)
                      (Decidable.not_not.mp promised) planned hasSeal admissible.1 admissible.2 validInput inLimits
  | fetch b fromIdx maxEntries =>
      by_cases auth : Authorized ctx b <;> by_cases promised : s.promised = some b <;>
        simp [step, stepWithGuard, fetch, reply, auth, promised, Change.unchanged]
  | trim b through =>
      change Change s ctx (.trim b through) (trim s b through ctx).1
      unfold trim
      split
      · exact .unchanged _
      · rename_i authorized
        split
        · exact .unchanged _
        · rename_i promised
          split
          · exact .unchanged _
          · rename_i within
            exact .trim b through (Decidable.not_not.mp (fun h => authorized (Or.inl h)))
              (Decidable.not_not.mp (fun h => authorized (Or.inr h)))
              (Decidable.not_not.mp promised)
              (Decidable.not_not.mp (fun h => within (Or.inl h)))
              (Nat.le_of_not_gt (fun h => within (Or.inr h)))
  | observe b afterLink => exact .unchanged _
  | discard b =>
      by_cases auth : Authorized ctx b <;> by_cases fence : FenceAdmits s.promised b <;>
        by_cases member : ctx.keeper ∈ keeperIds (gov s.genesis s.log s.log.length) <;>
        simp [step, stepWithGuard, discard, reply, auth, fence, member, Change.unchanged,
          Change.discard]

omit [PayloadSize Payload] in
theorem plan_preserves_cut {s : Sigma Payload} {b : Ballot} {start : Nat}
    {entries : List (Entry Payload)} {plan : AcceptPlan Payload}
    (cutFits : s.cut ≤ s.log.length) (planned : planAccept s b start entries = some plan) :
    plan.log.take s.cut = committedLog s ∧ s.cut ≤ plan.log.length := by
  have kept : plan.log.take s.cut = committedLog s := by
    unfold planAccept at planned
    split at planned
    · dsimp only at planned
      split at planned
      · cases Option.some.inj planned
        simp [AcceptPlan.log, committedLog, List.take_append_of_le_length cutFits]
      · contradiction
    · dsimp only at planned
      split at planned
      · rename_i h
        cases Option.some.inj planned
        exact h.2
      · contradiction
  have lengths := congrArg List.length kept
  simp [committedLog, List.length_take, Nat.min_eq_left cutFits] at lengths
  exact ⟨kept, by omega⟩

omit [PayloadSize Payload] in
theorem plan_extends_synced {s : Sigma Payload} {b : Ballot} {start : Nat}
    {entries : List (Entry Payload)} {plan : AcceptPlan Payload}
    (synced : s.synced = some b) (planned : planAccept s b start entries = some plan) :
    s.log <+: plan.log := by
  simp only [planAccept, synced, ite_true] at planned
  split at planned
  · cases Option.some.inj planned
    exact List.prefix_append _ _
  · contradiction

/-- A synced vote never names a ballot higher than the installed promise. -/
def SyncedBound (s : Sigma Payload) : Prop :=
  ∀ b, s.synced = some b → ∃ p, s.promised = some p ∧ b.epoch ≤ p.epoch ∧
    (b.epoch = p.epoch → b = p)

/-- KK2. Full-ballot promises are monotone and keep the installed vote bounded. -/
theorem promise_stable {s t : Sigma Payload} {request : KRequest Payload} {ctx : Ctx}
    (bound : SyncedBound s) (next : Change s ctx request (.live t)) :
    SyncedBound t ∧ ∀ old, s.promised = some old →
      ∃ new, t.promised = some new ∧ old.epoch ≤ new.epoch ∧
        (old.epoch = new.epoch → old = new) := by
  cases next with
  | unchanged => exact ⟨bound, fun old specified => ⟨old, specified, Nat.le_refl _, fun _ => rfl⟩⟩
  | promise b guard auth fence =>
      have advances : ∀ old, s.promised = some old →
          old.epoch ≤ b.epoch ∧ (old.epoch = b.epoch → old = b) := by
        intro old oldPromise
        exact fence_epoch (oldPromise ▸ fence)
      refine ⟨?_, fun old prior => ⟨b, rfl, advances old prior⟩⟩
      intro q selected
      obtain ⟨old, prior, voteBound, voteTie⟩ := bound q selected
      obtain ⟨oldBound, oldTie⟩ := advances old prior
      refine ⟨b, rfl, Nat.le_trans voteBound oldBound, fun eq => ?_⟩
      exact (voteTie (by omega)).trans (oldTie (by omega))
  | accept b start entries cut floor plan auth promised planned installed valid tenure input limits =>
      constructor
      · intro q selected
        simp only [install] at selected
        split at selected
        · cases Option.some.inj selected
          exact ⟨b, promised, Nat.le_refl _, fun _ => rfl⟩
        · contradiction
      · exact fun old specified => ⟨old, specified, Nat.le_refl _, fun _ => rfl⟩
  | trim => exact ⟨bound, fun old specified => ⟨old, specified, Nat.le_refl _, fun _ => rfl⟩⟩

/-- KK3. Changes to replicated data require the keeper's complete promise. -/
theorem mutation_bound {s t : Sigma Payload} {request : KRequest Payload} {ctx : Ctx}
    (next : Change s ctx request (.live t))
    (changed : s.log ≠ t.log ∨ s.synced ≠ t.synced ∨ s.cut ≠ t.cut ∨ s.floor ≠ t.floor) :
    ∃ b, s.promised = some b ∧
      ((∃ start entries cut floor, request = .accept b start entries cut floor) ∨
       (∃ through, request = .trim b through)) := by
  cases next with
  | unchanged | promise => simp at changed
  | accept b start entries cut floor plan auth promised =>
      exact ⟨b, promised, Or.inl ⟨start, entries, cut, floor, rfl⟩⟩
  | trim b through auth writer promised =>
      exact ⟨b, promised, Or.inr ⟨through, rfl⟩⟩

/-- KK4. Publication never rewrites its prefix or moves past the log. -/
theorem committed_stable {s t : Sigma Payload} {request : KRequest Payload} {ctx : Ctx}
    (next : Change s ctx request (.live t)) (cutFits : s.cut ≤ s.log.length) :
    t.log.take s.cut = committedLog s ∧ s.cut ≤ t.cut ∧ t.cut ≤ t.log.length := by
  cases next with
  | unchanged | promise | trim => exact ⟨rfl, Nat.le_refl _, cutFits⟩
  | accept b start entries cut floor plan auth promised planned =>
      obtain ⟨kept, fits⟩ := plan_preserves_cut cutFits planned
      refine ⟨kept, ?_, ?_⟩ <;> simp only [install] <;> omega

/-- KK5. All coexisting votes at the same ballot are append-only. -/
theorem extend_within_ballot {s t : Sigma Payload} {ctx : Ctx}
    {b : Ballot} {start cut floor : Nat} {entries : List (Entry Payload)}
    (next : Change s ctx (.accept b start entries cut floor) (.live t))
    (synced : s.synced = some b) : s.log <+: t.log := by
  cases next with
  | unchanged => exact List.prefix_rfl
  | accept b start entries cut floor plan auth promised planned =>
      exact plan_extends_synced synced planned

/-- KK6. Each newly installed suffix is checked against its preceding history. -/
theorem valid_links {s : Sigma Payload} {ctx : Ctx} {b : Ballot} {start cut floor : Nat}
    {entries : List (Entry Payload)} {t : Sigma Payload}
    (next : Change s ctx (.accept b start entries cut floor) (.live t)) (changed : s.log ≠ t.log) :
    ∃ plan : AcceptPlan Payload, t.log = plan.log ∧ validSuffix s.genesis plan.kept plan.added = true := by
  cases next with
  | unchanged => exact False.elim (changed rfl)
  | accept b start entries cut floor plan auth promised planned installed valid =>
      exact ⟨plan, rfl, valid⟩

/-- KK7. Non-live keepers have no vote, including on a correctly authenticated promise. -/
theorem no_vote_without_life (life : Life Payload) (request : KRequest Payload) (ctx : Ctx)
    (nonLive : ∀ s, life ≠ .live s)
    (nonJoin : ∀ g role, request ≠ .join g role) :
    step life request ctx = reply life .gone ∨ step life request ctx = reply life .departed := by
  cases life with
  | live s => exact False.elim (nonLive s rfl)
  | _ =>
      cases request <;> first | exact False.elim (nonJoin _ _ rfl) | exact Or.inl rfl | exact Or.inr rfl

/-- KK8. Replicating a Writer's floor can raise a learner's local floor. A
Custody holder cannot advance the stream floor by issuing Trim. -/
theorem custody_confined {s t : Sigma Payload} {ctx : Ctx} {b : Ballot}
    {start cut floor : Nat} {entries : List (Entry Payload)} (custody : b.tenure = .custody)
    (next : Change s ctx (.accept b start entries cut floor) (.live t)) :
    t = s ∨ ∃ plan, t = install s b plan cut floor ∧
      custodySuffix b ((links plan.kept).any (Link.isSeal b)) plan.added = true := by
  cases next with
  | unchanged => exact Or.inl rfl
  | accept b start entries cut floor plan auth promised planned installed valid tenure =>
      exact Or.inr ⟨plan, rfl, tenure.resolve_left (by simp [custody])⟩

/-- KK9. An authorized fetch returns precisely its slice. -/
theorem fetch_exact (s : Sigma Payload) (b : Ballot) (fromIdx maxEntries : Nat) (ctx : Ctx)
    (auth : Authorized ctx b) (promised : s.promised = some b) :
    step (.live s) (.fetch b fromIdx maxEntries) ctx =
      reply (.live s) (.entries fromIdx ((s.log.drop fromIdx).take maxEntries)) := by
  simp [step, stepWithGuard, fetch, auth, promised]

/-- KK10. A trim can only change a Writer's floor below the committed head. -/
theorem trim_rules {s t : Sigma Payload} {ctx : Ctx} {b : Ballot} {through : Nat}
    (next : Change s ctx (.trim b through) (.live t)) (floorFits : s.floor ≤ head s + 1) :
    s.floor ≤ t.floor ∧ t.floor ≤ head t + 1 ∧
      (s.floor ≠ t.floor → b.tenure = .writer ∧ s.promised = some b ∧ s.synced = some b) := by
  cases next with
  | unchanged => exact ⟨Nat.le_refl _, floorFits, fun changed => False.elim (changed rfl)⟩
  | trim b through auth writer promised synced within =>
      refine ⟨?_, ?_, fun _ => ⟨writer, promised, synced⟩⟩
      · exact Nat.le_max_left _ _
      · change max s.floor (through + 1) ≤ head s + 1
        exact Nat.max_le.mpr ⟨floorFits, Nat.succ_le_succ within⟩

theorem trim_never_busy (s : Sigma Payload) (b : Ballot) (through : Nat) (ctx : Ctx) :
    (step (.live s) (.trim b through) ctx).2.1 ≠ .busy := by
  change (trim s b through ctx).2.1 ≠ .busy
  unfold trim
  repeat' first | (simp [reply]; done) | split

theorem trim_reply_exact (life : Life Payload) (b : Ballot) (through floor : Lsn) (ctx : Ctx)
    (answered : (step life (.trim b through) ctx).2.1 = .trimmed floor) :
    ∃ before, life = .live before ∧ Authorized ctx b ∧ b.tenure = .writer ∧
      before.promised = some b ∧ before.synced = some b ∧ through ≤ head before ∧
      floor = max before.floor (through + 1) ∧
      (step life (.trim b through) ctx).1 = .live {before with floor} := by
  cases life with
  | absent | gone | departed => contradiction
  | live before =>
      change (trim before b through ctx).2.1 = .trimmed floor at answered
      unfold trim at answered
      split at answered
      · simp [reply] at answered
      · rename_i permitted
        split at answered
        · simp [reply] at answered
        · rename_i promised
          split at answered
          · simp [reply] at answered
          · rename_i admitted
            have auth := Decidable.not_not.mp (not_or.mp permitted).1
            have writer := Decidable.not_not.mp (not_or.mp permitted).2
            have current := Decidable.not_not.mp promised
            have synced := Decidable.not_not.mp (not_or.mp admitted).1
            have within := Nat.le_of_not_gt (not_or.mp admitted).2
            have exactFloor : floor = max before.floor (through + 1) := (KReply.trimmed.inj answered).symm
            refine ⟨before, rfl, auth, writer, current, synced, within, exactFloor, ?_⟩
            simp [step, stepWithGuard, trim, permitted, promised, admitted, exactFloor, reply]

/-- KK11. Confirmation needs the matching identity even though observing is public. -/
theorem activity_exact (s : Sigma Payload) (b : Option Ballot) (afterLink : Nat) (ctx : Ctx) :
    (step (.live s) (.observe b afterLink) ctx).2.2 = true ↔
      ∃ ballot, b = some ballot ∧ b = s.promised ∧ ballot.identity = ctx.identity ∧
        ctx.class ≠ .client := by
  cases b <;> simp [step, stepWithGuard, observe, confirms, and_assoc, and_comm]

theorem join_inactive (life : Life Payload) (g : Genesis) (role : JoinRole) (ctx : Ctx) :
    (step life (.join g role) ctx).2.2 = false := by
  by_cases auth : joinAdmits ctx.class
  · cases life <;> simp [step, stepWithGuard, join, auth, reply]
    split <;> rfl
  · simp [step, stepWithGuard, join, auth, reply]

/-- KK12. A retry or a keeper with no promise is exempt from the guard. -/
theorem identical_retry_unguarded {promised : Option Ballot} {b : Ballot} {guard : Guard} {idle quiet : Nat}
    (retry : promised = some b ∨ promised = none) : GuardAdmits promised b guard idle quiet := by
  rcases retry with same | fresh
  · exact Or.inr (Or.inl same)
  · exact Or.inl fresh

/-- KK13. The guard adds only a stuttering refusal. -/
theorem guard_erasure (life : Life Payload) (request : KRequest Payload) (ctx : Ctx) :
    step life request ctx = stepWithGuard false life request ctx ∨
      ∃ b guard quiet, step life request ctx = reply life (guardRefusal b guard quiet) := by
  cases life <;> cases request <;> try exact Or.inl rfl
  rename_i state b guard
  by_cases auth : Authorized ctx b <;> by_cases fence : FenceAdmits state.promised b <;>
    by_cases quiet : GuardAdmits state.promised b guard ctx.idleMs state.params.quietMs <;>
    simp [step, stepWithGuard, promise, auth, fence, quiet]
  exact Or.inr ⟨b, guard, state.params.quietMs, rfl⟩

/-- KK14. The same local triple gives the same result. -/
theorem step_deterministic_local {life : Life Payload} {request : KRequest Payload} {ctx : Ctx}
    {first second : Result Payload} (a : step life request ctx = first)
    (b : step life request ctx = second) : first = second :=
  a.symm.trans b

omit [DecidableEq Payload] in
theorem record_free_limits (p : Params) (plan : AcceptPlan Payload) (floor : Lsn)
    (recordFree : records plan.added = []) : recordLimits p plan floor = true := by
  simp [recordLimits, recordFree]

omit [DecidableEq Payload] in
/-- A shorter cut at a later floor uses at most the bytes of its extension
at the earlier floor. -/
theorem retained_bytes_bound {shorter longer : List (Entry Payload)} {earlierFloor laterFloor : Lsn}
    (ordered : shorter <+: longer) (floorOrder : earlierFloor ≤ laterFloor) :
    retainedBytes shorter laterFloor ≤ retainedBytes longer earlierFloor := by
  obtain ⟨suffix, exactRecords⟩ := records_prefix ordered
  let bytes := fun (log : List (Entry Payload)) => (records log).map PayloadSize.byteSize
  have byCut : (bytes shorter).drop (laterFloor - 1) <+: (bytes longer).drop (laterFloor - 1) := by
    dsimp only [bytes]
    rw [← exactRecords, List.map_append, List.drop_append]
    exact List.prefix_append _ _
  have floorOffsets : earlierFloor - 1 ≤ laterFloor - 1 := Nat.sub_le_sub_right floorOrder 1
  let removed := (laterFloor - 1) - (earlierFloor - 1)
  have starts : earlierFloor - 1 + removed = laterFloor - 1 := Nat.add_sub_of_le floorOffsets
  have byFloor : (bytes longer).drop (laterFloor - 1) <:+ (bytes longer).drop (earlierFloor - 1) := by
    refine ⟨((bytes longer).drop (earlierFloor - 1)).take removed, ?_⟩
    rw [← starts, ← List.drop_drop]
    exact List.take_append_drop _ _
  obtain ⟨extra, retained⟩ := byCut
  obtain ⟨removedBytes, atFloor⟩ := byFloor
  have countCut : ((bytes shorter).drop (laterFloor - 1)).sum ≤ ((bytes longer).drop (laterFloor - 1)).sum := by
    rw [← retained, List.sum_append_nat]
    exact Nat.le_add_right _ _
  have countFloor : ((bytes longer).drop (laterFloor - 1)).sum ≤ ((bytes longer).drop (earlierFloor - 1)).sum := by
    rw [← atFloor, List.sum_append_nat]
    exact Nat.le_add_left _ _
  simpa only [retainedBytes, bytes, ← List.map_drop, List.sum_eq_foldl_nat, List.foldl_map] using
    Nat.le_trans countCut countFloor

/-- KK15. A record-only backstop refusal leaves the keeper untouched. -/
theorem backstop_refusals (s : Sigma Payload) (ctx : Ctx) (b : Ballot)
    (start cut floor : Nat) (entries : List (Entry Payload))
    (busy : (step (.live s) (.accept b start entries cut floor) ctx).2.1 = .busy) :
    (step (.live s) (.accept b start entries cut floor) ctx).1 = .live s ∧
      ∃ plan, planAccept s b start entries = some plan ∧ records plan.added ≠ [] := by
  change (accept s b start entries cut floor ctx).2.1 = .busy at busy
  change (accept s b start entries cut floor ctx).1 = .live s ∧ _
  by_cases auth : Authorized ctx b
  · by_cases promised : s.promised = some b
    · cases planned : planAccept s b start entries with
      | none => simp [accept, auth, promised, planned, reply] at busy
      | some plan =>
          by_cases installable : s.synced.isSome = true ∧ installsSeal plan b = false
          · simp [accept, auth, promised, planned, installable, reply] at busy
          · by_cases valid : validSuffix s.genesis plan.kept plan.added = true ∧ TenureAdmits b plan
            · cases input : acceptInputAdmits s b plan cut floor with
              | false => simp [accept, auth, promised, planned, installable, valid, input, reply] at busy
              | true =>
                  cases limits : recordLimits s.params plan (max s.floor floor) with
                  | false =>
                      refine ⟨?_, plan, rfl, fun free => ?_⟩
                      · simp [accept, auth, promised, planned, installable, valid, input, limits, reply]
                      · rw [record_free_limits s.params plan _ free] at limits
                        contradiction
                  | true => simp [accept, auth, promised, planned, installable, valid, input, limits] at busy
            · simp [accept, auth, promised, planned, installable, valid, reply] at busy
              split at busy
              · contradiction
              · cases saved : committedEnd s <;> simp [saved] at busy
    · simp [accept, auth, promised, reply] at busy
  · simp [accept, auth, reply] at busy

/-- KK16. Creation binds the keeper and history key present in genesis. -/
theorem join_rules (g : Genesis) (ctx : Ctx) (auth : joinAdmits ctx.class) :
    step (.absent : Life Payload) (.join g .create) ctx =
      if ctx.member ∈ members g.members then reply (.live {genesis := g}) .joined
      else reply .absent .notMember := by
  simp [step, stepWithGuard, join, auth]

theorem join_learner (g : Genesis) (ctx : Ctx) (auth : joinAdmits ctx.class) :
    step (.absent : Life Payload) (.join g .learn) ctx = reply (.live {genesis := g}) .joined := by
  simp [step, stepWithGuard, join, auth]

theorem join_client (life : Life Payload) (g : Genesis) (role : JoinRole) (ctx : Ctx)
    (client : ctx.class = .client) :
    step life (.join g role) ctx = reply life .unauthorized := by
  simp [step, stepWithGuard, join, joinAdmits, client]

/-- KK17. A live-state mutation is authorized by its transport identity and role. -/
theorem mutation_authorized {s t : Sigma Payload} {ctx : Ctx} {request : KRequest Payload}
    (next : Change s ctx request (.live t)) (changed : t ≠ s) :
    ∃ b, Authorized ctx b := by
  cases next with
  | unchanged => exact False.elim (changed rfl)
  | promise b _ auth | accept b _ _ _ _ _ auth | trim b _ auth => exact ⟨b, auth⟩

/-- KK18. A departure fences the request and checks the whole accepted configuration. -/
theorem discard_sound {s : Sigma Payload} {ctx : Ctx} {request : KRequest Payload}
    {chain : DepartedChain} (next : Change s ctx request (.departed chain)) :
    ∃ b, request = .discard b ∧ Authorized ctx b ∧ FenceAdmits s.promised b ∧
      ctx.keeper ∉ keeperIds (gov s.genesis s.log s.log.length) := by
  cases next with
  | discard b auth fenced removed => exact ⟨b, rfl, auth, fenced, removed⟩

/-- KK19. The reserve never changes the decision on a record-free plan. -/
def reserveAdmits (belowReserve : Bool) (plan : AcceptPlan Payload) : Bool :=
  !belowReserve || (records plan.added).isEmpty

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem reserve_admits_record_free (belowReserve : Bool) (plan : AcceptPlan Payload)
    (recordFree : records plan.added = []) : reserveAdmits belowReserve plan = true := by
  simp [reserveAdmits, recordFree]

/-- KK20. The accept carries forward the larger floor. The durability
projection preserves leaves for entries below that floor. -/
theorem floor_on_accept {s t : Sigma Payload} {ctx : Ctx} {b : Ballot} {start cut floor : Nat}
    {entries : List (Entry Payload)} (next : Change s ctx (.accept b start entries cut floor) (.live t))
    (changed : t ≠ s) : t.floor = max s.floor floor := by
  cases next with
  | unchanged => exact False.elim (changed rfl)
  | accept => rfl

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem accepted_floor_bounds {s : Sigma Payload} {b : Ballot} {plan : AcceptPlan Payload} {cut floor : Nat}
    (admitted : acceptInputAdmits s b plan cut floor = true) :
    0 < (install s b plan cut floor).floor ∧
      (install s b plan cut floor).floor ≤ head (install s b plan cut floor) + 1 := by
  have fits := of_decide_eq_true (Bool.and_eq_true_iff.mp admitted).2
  exact ⟨Nat.lt_of_lt_of_le fits.1 (Nat.le_max_right _ _), fits.2.1⟩

/-- Custody can import a previously established floor while installing its
ballot. Once installed, it cannot increase the local floor. -/
theorem custody_keeps_installed_floor {s t : Sigma Payload} {ctx : Ctx} {b : Ballot}
    {start cut floor : Nat} {entries : List (Entry Payload)}
    (next : Change s ctx (.accept b start entries cut floor) (.live t))
    (installed : s.synced = some b) (custody : b.tenure = .custody) : t.floor = s.floor := by
  cases next with
  | unchanged => rfl
  | accept ballot start entries cut floor plan auth promised planned good valid tenure input limits =>
      have fits := of_decide_eq_true (Bool.and_eq_true_iff.mp input).2
      exact Nat.max_eq_left (fits.2.2 installed custody)

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem accepted_link_admits_ballot {s : Sigma Payload} {b : Ballot} {plan : AcceptPlan Payload}
    {cut floor : Nat} (accepted : acceptInputAdmits s b plan cut floor = true)
    {link : Link} (added : link ∈ links plan.added) : link.epoch ≤ b.epoch ∧
      (∀ epoch position proposal tenure, link = .seal epoch position proposal tenure → epoch = b.epoch →
        link.isSeal b = true) := by
  have allowed := List.all_eq_true.mp (Bool.and_eq_true_iff.mp accepted).1 link added
  have admits := Bool.and_eq_true_iff.mp allowed
  refine ⟨of_decide_eq_true admits.1, ?_⟩
  intro epoch position proposal tenure equal current
  rw [equal] at admits ⊢
  simpa only [current, ne_eq, not_true_eq_false, decide_false, Bool.false_or] using admits.2

theorem accepted_plan (state : Sigma Payload) (b : Ballot) (start : Nat)
    (entries : List (Entry Payload)) (cut floor length : Nat) (ctx : Ctx)
    (answer : (step (.live state) (.accept b start entries cut floor) ctx).2.1 = .accepted length) :
    ∃ plan, planAccept state b start entries = some plan ∧
      Authorized ctx b ∧ state.promised = some b ∧
      (state.synced.isSome → installsSeal plan b = true) ∧
      validSuffix state.genesis plan.kept plan.added = true ∧ TenureAdmits b plan ∧
      acceptInputAdmits state b plan cut floor = true ∧
      step (.live state) (.accept b start entries cut floor) ctx =
        (.live (install state b plan cut floor), .accepted length, !plan.added.isEmpty) := by
  change (accept state b start entries cut floor ctx).2.1 = .accepted length at answer
  change ∃ plan, _ ∧ _ ∧ _ ∧ _ ∧ _ ∧ _ ∧ _ ∧
    accept state b start entries cut floor ctx =
      (.live (install state b plan cut floor), .accepted length, !plan.added.isEmpty)
  by_cases auth : Authorized ctx b
  · by_cases promised : state.promised = some b
    · cases planned : planAccept state b start entries with
      | none => simp [accept, auth, promised, planned, reply] at answer
      | some plan =>
          by_cases installable : state.synced.isSome = true ∧ installsSeal plan b = false
          · simp [accept, auth, promised, planned, installable, reply] at answer
          · by_cases valid : validSuffix state.genesis plan.kept plan.added = true ∧
                TenureAdmits b plan
            · cases input : acceptInputAdmits state b plan cut floor with
              | false => simp [accept, auth, promised, planned, installable, valid, input, reply] at answer
              | true =>
                  cases limits : recordLimits state.params plan (max state.floor floor) with
                  | false => simp [accept, auth, promised, planned, installable, valid, input, limits, reply] at answer
                  | true =>
                      have installed (someVote : state.synced.isSome) : installsSeal plan b = true := by
                        cases actual : installsSeal plan b
                        · exact False.elim (installable ⟨someVote, actual⟩)
                        · rfl
                      refine ⟨plan, rfl, auth, promised, installed, valid.1, valid.2, input, ?_⟩
                      simp [accept, auth, promised, planned, installable, valid, input, limits] at answer ⊢
                      exact answer
            · simp [accept, auth, promised, planned, installable, valid, reply] at answer
              split at answer
              · contradiction
              · cases saved : committedEnd state <;> simp [saved] at answer
    · simp [accept, auth, promised, reply] at answer
  · simp [accept, auth, reply] at answer

theorem promised_grant (s : Sigma Payload) (b : Ballot) (guard : Guard) (ctx : Ctx)
    {synced : Option Ballot} {len cut floor : Nat}
    (answer : (step (.live s) (.promise b guard) ctx).2.1 = .promised synced len cut floor) :
    FenceAdmits s.promised b ∧
      step (.live s) (.promise b guard) ctx =
        (.live {s with promised := some b}, .promised s.synced s.log.length s.cut s.floor, true) := by
  by_cases auth : Authorized ctx b
  · by_cases fence : FenceAdmits s.promised b
    · by_cases quiet : GuardAdmits s.promised b guard ctx.idleMs s.params.quietMs
      · exact ⟨fence, promise_eq_grant s b guard ctx auth fence quiet⟩
      · rw [(promise_refusal_order s b guard ctx).2.2 auth fence quiet] at answer
        unfold guardRefusal at answer
        split at answer <;> contradiction
    · simp [(promise_refusal_order s b guard ctx).2.1 auth fence, reply] at answer
  · simp [(promise_refusal_order s b guard ctx).1 auth, reply] at answer

/-- A competing Writer Promise requires either the requested quiet interval
or the genesis quiet interval. KK12 exempts first promises and exact retries. -/
theorem competing_writer_promise_requires_idle (s : Sigma Payload) (b old : Ballot) (ms : Nat) (ctx : Ctx)
    (prior : s.promised = some old) (competing : old ≠ b) (writer : b.tenure = .writer)
    {synced : Option Ballot} {len cut floor : Nat}
    (answer : (step (.live s) (.promise b (.quiet ms)) ctx).2.1 = .promised synced len cut floor) :
    ms ≤ ctx.idleMs ∨ s.params.quietMs ≤ ctx.idleMs := by
  have active : (step (.live s) (.promise b (.quiet ms)) ctx).2.2 = true := by
    rw [(promised_grant s b (.quiet ms) ctx answer).2]
  have admitted := ((promise_admits s b (.quiet ms) ctx).mp active).2.2
  simpa [GuardAdmits, prior, competing, writer] using admitted

/-- Active on a guarded Writer Promise carries the requested quiet interval.
It preserves the keeper image and leaves activity untouched. -/
theorem writer_promise_active_iff (s : Sigma Payload) (b : Ballot) (ms : Nat) (ctx : Ctx)
    (writer : b.tenure = .writer) {reported : Nat} :
    let result := step (.live s) (.promise b (.quiet ms)) ctx
    result.2.1 = .active reported ↔ reported = ms ∧ Authorized ctx b ∧ FenceAdmits s.promised b ∧
      s.promised ≠ none ∧ s.promised ≠ some b ∧ ctx.idleMs < ms ∧ ctx.idleMs < s.params.quietMs ∧
      result.1 = .live s ∧ result.2.2 = false := by
  dsimp only
  have refusedBound : ¬GuardAdmits s.promised b (.quiet ms) ctx.idleMs s.params.quietMs ↔
      s.promised ≠ none ∧ s.promised ≠ some b ∧ ctx.idleMs < ms ∧ ctx.idleMs < s.params.quietMs := by
    simp [GuardAdmits, writer, not_or]
  have refusals := promise_refusal_order s b (.quiet ms) ctx
  by_cases authorized : Authorized ctx b
  · by_cases fence : FenceAdmits s.promised b
    · by_cases quiet : GuardAdmits s.promised b (.quiet ms) ctx.idleMs s.params.quietMs
      · rw [promise_eq_grant s b (.quiet ms) ctx authorized fence quiet]
        simp
      · rw [refusals.2.2 authorized fence quiet]
        obtain ⟨prior, distinct, recent, belowGenesis⟩ := refusedBound.mp quiet
        simp [reply, guardRefusal, writer, authorized, fence, prior, distinct, recent, belowGenesis, eq_comm]
    · rw [refusals.2.1 authorized fence]
      simp [reply, fence]
  · rw [refusals.1 authorized]
    simp [reply, authorized]

theorem step_gone (request : KRequest Payload) (ctx : Ctx) :
    (step .gone request ctx).1 = .gone := by
  cases request <;> try rfl
  by_cases auth : joinAdmits ctx.class <;> simp [step, stepWithGuard, join, auth, reply]

theorem step_absent (request : KRequest Payload) (ctx : Ctx) :
    (step .absent request ctx).1 = .absent ∨
      ∃ genesis, (step .absent request ctx).1 = .live {genesis := genesis} ∧
        ∃ role, request = .join genesis role := by
  cases request with
  | join g role =>
      change (join .absent g role ctx).1 = .absent ∨ _
      by_cases admitted : joinAdmits ctx.class
      · by_cases member : role = .learn ∨ ctx.member ∈ members g.members
        · refine Or.inr ⟨g, ?_, role, rfl⟩
          change (join (.absent : Life Payload) g role ctx).1 = .live {genesis := g}
          simp [join, admitted, member, reply]
        · exact Or.inl (by simp [join, admitted, member, reply])
      · exact Or.inl (by simp [join, admitted, reply])
  | _ => exact Or.inl rfl

theorem step_departed (chain : DepartedChain) (request : KRequest Payload) (ctx : Ctx) :
    (step (.departed chain) request ctx).1 = .departed chain := by
  cases request <;> try rfl
  by_cases auth : joinAdmits ctx.class <;> simp [step, stepWithGuard, join, auth, reply]

omit [PayloadSize Payload] in
/-- Connect an accepted copy to the issuer's send range. -/
theorem accepted_log_prefix {s : Sigma Payload} {b : Ballot} {start : Nat}
    {entries issued : List (Entry Payload)} {plan : AcceptPlan Payload}
    (cutFits : s.cut ≤ s.log.length) (planned : planAccept s b start entries = some plan)
    (range : entries <+: issued.drop start)
    (existing : start ≠ 0 ∨ s.synced = some b → s.log <+: issued) :
    plan.log <+: issued := by
  by_cases synced : s.synced = some b
  · have old := existing (Or.inr synced)
    simp only [planAccept, synced, ite_true] at planned
    split at planned
    · rename_i checks
      obtain ⟨startFits, _⟩ := checks
      cases Option.some.inj planned
      simp only [AcceptPlan.log]
      by_cases before : entries.length ≤ (s.log.drop start).length
      · rw [Nat.min_eq_right before, List.drop_length, List.append_nil]
        exact old
      · have takeMore : (s.log.drop start).length ≤ entries.length := by omega
        rw [Nat.min_eq_left takeMore]
        have number : start + (s.log.drop start).length = s.log.length := by
          simp
          omega
        obtain ⟨suffix, exactRange⟩ := range
        have remaining : issued.drop s.log.length = entries.drop (s.log.drop start).length ++ suffix := by
          rw [← number, ← List.drop_drop, ← exactRange, List.drop_append_of_le_length takeMore]
        refine ⟨suffix, ?_⟩
        rw [List.append_assoc, ← remaining]
        exact List.prefix_iff_eq_append.mp old
    · contradiction
  · simp only [planAccept, synced, ite_false] at planned
    split at planned
    · rename_i checks
      have startFits := Nat.le_trans checks.1 cutFits
      cases Option.some.inj planned
      have kept : s.log.take start = issued.take start := by
        by_cases zero : start = 0
        · simp [zero]
        · obtain ⟨suffix, prior⟩ := existing (Or.inl zero)
          rw [← prior, List.take_append_of_le_length startFits]
      obtain ⟨suffix, exactRange⟩ := range
      refine ⟨suffix, ?_⟩
      simp only [AcceptPlan.log, kept, List.append_assoc]
      rw [exactRange, List.take_append_drop]
    · contradiction

theorem refused_accept (s : Sigma Payload) (b : Ballot) (start : Nat)
    (entries : List (Entry Payload)) (cut floor : Nat) (ctx : Ctx)
    (refused : ∀ len, (step (.live s) (.accept b start entries cut floor) ctx).2.1 ≠ .accepted len) :
    (step (.live s) (.accept b start entries cut floor) ctx).1 = .live s := by
  change (accept s b start entries cut floor ctx).1 = .live s
  change ∀ len, (accept s b start entries cut floor ctx).2.1 ≠ .accepted len at refused
  unfold accept
  split
  · rfl
  · rename_i auth
    split
    · rfl
    · rename_i promised
      split
      · rfl
      · rename_i plan planned
        split
        · rfl
        · rename_i installable
          split
          · rfl
          · rename_i valid
            split
            · rfl
            · rename_i input
              split
              · rfl
              · rename_i limits
                exact (refused plan.log.length (by simp only [accept, ite_eq_right auth,
                  ite_eq_right promised, planned, ite_eq_right installable, ite_eq_right valid,
                  ite_eq_right input, ite_eq_right limits])).elim

theorem refused_promise (s : Sigma Payload) (b : Ballot) (guard : Guard) (ctx : Ctx)
    (refused : (step (.live s) (.promise b guard) ctx).2.1 ≠
      .promised s.synced s.log.length s.cut s.floor) :
    (step (.live s) (.promise b guard) ctx).1 = .live s := by
  by_cases auth : Authorized ctx b
  · by_cases fence : FenceAdmits s.promised b
    · by_cases quiet : GuardAdmits s.promised b guard ctx.idleMs s.params.quietMs
      · exact (refused (congrArg (fun result : Result Payload => result.2.1)
          (promise_eq_grant s b guard ctx auth fence quiet))).elim
      · rw [(promise_refusal_order s b guard ctx).2.2 auth fence quiet]
        rfl
    · rw [(promise_refusal_order s b guard ctx).2.1 auth fence]
      rfl
  · rw [(promise_refusal_order s b guard ctx).1 auth]
    rfl

end Logkeeper.Kernel.Keeper

namespace Logkeeper.Kernel.System

open Keeper DurableAcceptor

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private abbrev WasAccepted (s : System Payload) (member : KeeperId) (ballot : Ballot) : Prop :=
  s.AcceptedAt member ballot []

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem AcceptedAt.any_accept {s : System Payload} {member : KeeperId} {b : Ballot}
    {history : List (Entry Payload)} (held : s.AcceptedAt member b history) :
    WasAccepted s member b := by
  obtain ⟨d, recorded, destination, start, entries, cut, floor, len, state, sent,
    accepted, copied, _⟩ := held
  exact ⟨d, recorded, destination, start, entries, cut, floor, len, state, sent,
    accepted, copied, List.nil_prefix⟩

private structure LiveEvidence (g : Genesis) (s : System Payload) (k : KeeperId)
    (image : Sigma Payload) : Prop where
  cutFits : image.cut ≤ image.log.length
  cutCommitted : CommittedBy g s ((image.promised.map Ballot.epoch).getD 0) (committedLog image)
  promiseEvidence : ∀ b, WasAccepted s k b → ∃ current, image.promised = some current ∧
    BallotLE b current
  syncedEvidence : ∀ b, image.synced = some b → WasAccepted s k b
  issuerAnchor : ∀ b, image.promised = some b → WasAccepted s k b → image.log <+: s.issued b
  floorBound : 0 < image.floor ∧ image.floor ≤ head image + 1

private def CopiesAgree (g : Genesis) (s : System Payload) : Prop :=
  ∀ k, match s.images k with
  | .live image => LiveEvidence g s k image
  | .absent => ∀ b, ¬WasAccepted s k b
  | _ => True

private theorem snapshot_before {s : System Payload} (m : Message Payload) :
    (Delivery.step m (s.images m.context.keeper)).before = s.images m.context.keeper := rfl

private theorem delivered_copy_cases {s : System Payload} {m : Message Payload}
    {k : KeeperId} {b : Ballot} {history : List (Entry Payload)}
    (ack : (s.deliver m).AcceptedAt k b history) :
    s.AcceptedAt k b history ∨
      DeliveryAcceptanceAt (Delivery.step m (s.images m.context.keeper)) k b history := by
  obtain ⟨d, stored, copied⟩ := ack
  rcases List.mem_cons.mp stored with rfl | earlier
  · exact Or.inr copied
  · exact Or.inl ⟨d, earlier, copied⟩

private theorem existing_copy_after {s : System Payload} {m : Message Payload}
    {k : KeeperId} {b : Ballot} (seen : WasAccepted s k b) :
    WasAccepted (s.deliver m) k b := by
  obtain ⟨d, stored, witness⟩ := seen
  exact ⟨d, List.mem_cons_of_mem _ stored, witness⟩

private theorem delivery_payload_anchors {g : Genesis} {s : System Payload} {m : Message Payload}
    {image : Sigma Payload} {b : Ballot} {start cut floor len : Nat} {entries : List (Entry Payload)}
    (admission : CanSend g s m) (live : s.images m.context.keeper = .live image)
    (request : m.request = .accept b start entries cut floor)
    (answer : (Delivery.step m (s.images m.context.keeper)).answer = .accepted len)
    (evidence : LiveEvidence g s m.context.keeper image) :
    ∃ plan, Keeper.planAccept image b start entries = some plan ∧ image.promised = some b ∧
      (Delivery.step m (s.images m.context.keeper)).after =
        .live (Keeper.install image b plan cut floor) ∧
      (Keeper.install image b plan cut floor).log <+: s.issued b ∧
      acceptInputAdmits image b plan cut floor = true := by
  unfold CanSend at admission
  rw [request] at admission
  obtain ⟨_, _, range, _, _, anchor, _⟩ := admission
  have replied : (Keeper.step (.live image) (.accept b start entries cut floor) m.context).2.1 =
      .accepted len := by
    simpa [Delivery.step, live, request] using answer
  obtain ⟨plan, installed, _, promise, _, _, _, allowed, exactStep⟩ :=
    Keeper.accepted_plan image b start entries cut floor len m.context replied
  refine ⟨plan, installed, promise, ?_, ?_, allowed⟩
  · simp [Delivery.step, live, request, exactStep]
  · have prior (shared : start ≠ 0 ∨ image.synced = some b) : WasAccepted s m.context.keeper b := by
      rcases shared with nonzero | already
      · exact (anchor.resolve_left nonzero).any_accept
      · exact evidence.syncedEvidence b already
    exact Keeper.accepted_log_prefix evidence.cutFits installed range
      (fun shared => evidence.issuerAnchor b promise (prior shared))

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem initial_cut {g : Genesis} {s : System Payload} {image : Sigma Payload}
    (empty : image.log = []) :
    CommittedBy g s ((image.promised.map Ballot.epoch).getD 0) (committedLog image) := by
  simp only [committedLog, empty, List.take_nil]
  exact ⟨⟨0, 0, 0, .writer⟩, .empty _, Nat.zero_le _⟩

omit [PayloadSize Payload] in
private theorem install_committed {g : Genesis} {s : System Payload} {m : Message Payload}
    {image : Sigma Payload} {b : Ballot} {start cut floor : Nat} {entries : List (Entry Payload)}
    {plan : AcceptPlan Payload} (request : m.request = .accept b start entries cut floor)
    (installed : planAccept image b start entries = some plan)
    (admitted : CanSend g s m) (evidence : LiveEvidence g s m.context.keeper image)
    (fromIssue : plan.log <+: s.issued b) (promise : image.promised = some b) :
    CommittedBy g s b.epoch (committedLog (install image b plan cut floor)) := by
  have saved := Keeper.plan_preserves_cut evidence.cutFits installed
  unfold CanSend at admitted
  rw [request] at admitted
  have localLand := admitted.2.2.2.2.1
  change CommittedBy g s b.epoch (plan.log.take (max image.cut (min cut plan.log.length)))
  by_cases retained : min cut plan.log.length ≤ image.cut
  · rw [Nat.max_eq_left retained, saved.1]
    simpa only [promise, Option.map_some, Option.getD_some] using evidence.cutCommitted
  · rw [Nat.max_eq_right (Nat.le_of_lt (Nat.lt_of_not_ge retained))]
    have withinLog : min cut plan.log.length ≤ plan.log.length := Nat.min_le_right _ _
    rw [take_of_prefix fromIssue withinLog]
    exact localLand.prefix (List.take_prefix_take_left (Nat.min_le_left _ _))


private theorem accept_evidence {g : Genesis} {s : System Payload} {m : Message Payload}
    {image : Sigma Payload} {b : Ballot}
    (admission : CanSend g s m) (live : s.images m.context.keeper = .live image)
    (evidence : LiveEvidence g s m.context.keeper image)
    (copied : DeliveryAcceptanceAt (Delivery.step m (s.images m.context.keeper)) m.context.keeper b []) :
    match (s.deliver m).images m.context.keeper with
    | .live after => LiveEvidence g (s.deliver m) m.context.keeper after
    | .absent => ∀ b, ¬WasAccepted (s.deliver m) m.context.keeper b
    | _ => True := by
  obtain ⟨_, start, entries, cut, floor, len, _, request, answer, _, _⟩ := copied
  obtain ⟨plan, installed, promise, after, issued, allowed⟩ :=
    delivery_payload_anchors admission live request answer evidence
  have rewritten : (s.deliver m).images m.context.keeper =
      .live (install image b plan cut floor) := by
    simp [System.deliver, System.replace, after]
  rw [rewritten]
  have cutFits : (install image b plan cut floor).cut ≤ plan.log.length := by
    have saved := Keeper.plan_preserves_cut evidence.cutFits installed
    exact Nat.max_le.mpr ⟨saved.2, Nat.min_le_right _ _⟩
  have fromSend := install_committed request installed admission evidence issued promise
  refine ⟨cutFits, ?_, ?_, ?_, ?_, accepted_floor_bounds allowed⟩
  · change CommittedBy g (s.deliver m) ((image.promised.map Ballot.epoch).getD 0) _
    rw [promise]
    exact fromSend.carry (List.subset_cons_self _ _) (Nat.le_refl _)
  · intro ballot seen
    rcases delivered_copy_cases seen with earlier | atDelivery
    · obtain ⟨current, recorded, bound⟩ := evidence.promiseEvidence ballot earlier
      have same := Option.some.inj (recorded.symm.trans promise)
      exact ⟨b, promise, same ▸ bound⟩
    · obtain ⟨_, _, _, _, _, _, _, requestOther, _, _, _⟩ := atDelivery
      have same := (KRequest.accept.inj (request.symm.trans requestOther)).1
      subst ballot
      exact ⟨b, promise, ballot_refl b⟩
  · intro ballot synced
    change (if installsSeal plan b then some b else none) = some ballot at synced
    split at synced
    · have same := Option.some.inj synced
      subst ballot
      exact ⟨Delivery.step m (s.images m.context.keeper), List.mem_cons_self, rfl,
        start, entries, cut, floor, len, install image b plan cut floor, request, answer, after,
        List.nil_prefix⟩
    · contradiction
  · intro ballot atPromise _
    change image.promised = some ballot at atPromise
    have same := Option.some.inj (atPromise.symm.trans promise)
    exact same ▸ issued

private theorem deliver_evidence {g : Genesis} {s : System Payload} {m : Message Payload}
    (admission : CanSend g s m) (prior : CopiesAgree g s) :
    CopiesAgree g (s.deliver m) := by
  intro member
  let target := m.context.keeper
  by_cases same : member = target
  · subst member
    have old := prior target
    cases was : s.images target with
    | absent =>
        simp only [was] at old
        have noNew (b : Ballot) (ack : WasAccepted (s.deliver m) target b) : False := by
          rcases delivered_copy_cases ack with seen | copied
          · exact old b seen
          · obtain ⟨_, start, es, cut, floor, len, _, request, response, _, _⟩ := copied
            change m.request = .accept b start es cut floor at request
            simp [Delivery.step, show s.images m.context.keeper = .absent from was, request,
              Keeper.step, Keeper.stepWithGuard, Keeper.reply] at response
        rcases Keeper.step_absent m.request m.context with stayed | ⟨genesis, created, role, request⟩
        · have after : (s.deliver m).images target = .absent := by
            simp [System.deliver, System.replace, target, Delivery.step, was, stayed]
          rw [after]
          exact noNew
        · have after : (s.deliver m).images target = .live {genesis := genesis} := by
            simp [System.deliver, System.replace, target, Delivery.step, was, created]
          rw [after]
          exact ⟨Nat.le_refl _, initial_cut rfl, fun b seen => (noNew b seen).elim,
            fun _ impossible => by contradiction, fun b _ seen => (noNew b seen).elim,
            ⟨Nat.zero_lt_one, Nat.le_refl _⟩⟩
    | gone =>
        have after : (s.deliver m).images target = .gone := by
          simp [System.deliver, System.replace, target, Delivery.step, was, Keeper.step_gone]
        simp [after]
    | departed chain =>
        have after : (s.deliver m).images target = .departed chain := by
          simp [System.deliver, System.replace, target, Delivery.step, was, Keeper.step_departed]
        simp [after]
    | live image =>
        simp only [was] at old
        by_cases arrived : ∃ b, DeliveryAcceptanceAt
            (Delivery.step m (s.images target)) target b []
        · obtain ⟨b, receipt⟩ := arrived
          exact accept_evidence admission was old receipt
        · have noNew (b : Ballot) (accepted : WasAccepted (s.deliver m) target b) :
              WasAccepted s target b :=
            (delivered_copy_cases accepted).resolve_right (fun proof => arrived ⟨b, proof⟩)
          have liftCut := old.cutCommitted.carry (t := s.deliver m)
            (List.subset_cons_self _ _) (Nat.le_refl _)
          have changed := Keeper.step_changes image m.request m.context
          have after : (s.deliver m).images target = (Keeper.step (.live image) m.request m.context).1 := by
            simp [System.deliver, System.replace, target, Delivery.step, was]
          rw [after]
          generalize traced : (Keeper.step (.live image) m.request m.context).1 = result
          rw [traced] at changed
          generalize requestEq : m.request = request at changed traced
          cases changed with
          | unchanged request =>
              exact ⟨old.cutFits, liftCut, fun b seen => old.promiseEvidence b (noNew b seen),
                fun b synced => existing_copy_after (old.syncedEvidence b synced),
                fun b held seen => old.issuerAnchor b held (noNew b seen), old.floorBound⟩
          | promise b guard auth fence =>
              refine ⟨old.cutFits, ?_, ?_, ?_, ?_, old.floorBound⟩
              · have bound : (image.promised.map Ballot.epoch).getD 0 ≤ b.epoch := by
                  cases selected : image.promised with
                  | none => exact Nat.zero_le _
                  | some prior => exact (Keeper.fence_epoch (selected ▸ fence)).1
                exact liftCut.carry (List.Subset.refl _) bound
              · intro ballot seen
                obtain ⟨p, selected, aged⟩ := old.promiseEvidence ballot (noNew ballot seen)
                exact ⟨b, rfl, ballot_trans aged (ballot_le_of_fence (selected ▸ fence))⟩
              · exact fun b synced => existing_copy_after (old.syncedEvidence b synced)
              · intro ballot exactPromise seen
                have currentB := Option.some.inj exactPromise
                subst ballot
                obtain ⟨p, selected, aged⟩ := old.promiseEvidence b (noNew b seen)
                have advances := ballot_le_of_fence (selected ▸ fence)
                have tie : b.epoch = p.epoch := by
                  have a := aged.1
                  have d := advances.1
                  omega
                have same := aged.2 tie
                exact old.issuerAnchor b (same ▸ selected) (noNew b seen)
          | accept b start entries cut floor plan auth promised planned authorized valid tenure input limits =>
              have noReply len :
                  (Keeper.step (.live image) (.accept b start entries cut floor) m.context).2.1 ≠
                    .accepted len := by
                intro answered
                have response : (Delivery.step m (s.images target)).answer = .accepted len := by
                  simp [Delivery.step, was, requestEq, answered]
                have copied : (Delivery.step m (s.images target)).after =
                    .live (install image b plan cut floor) := by
                  simp [Delivery.step, was, requestEq, traced]
                exact arrived ⟨b, rfl, start, entries, cut, floor, len, _,
                  requestEq, response, copied, List.nil_prefix⟩
              have impossible := Keeper.refused_accept image b start entries cut floor m.context noReply
              have same := Life.live.inj (traced.symm.trans impossible)
              rw [same]
              exact ⟨old.cutFits, liftCut, fun b seen => old.promiseEvidence b (noNew b seen),
                fun b synced => existing_copy_after (old.syncedEvidence b synced),
                fun b held seen => old.issuerAnchor b held (noNew b seen), old.floorBound⟩
          | trim ballot through authorized writer promised synced within =>
              exact ⟨old.cutFits, liftCut, fun b seen => old.promiseEvidence b (noNew b seen),
                fun b synced => existing_copy_after (old.syncedEvidence b synced),
                fun b held seen => old.issuerAnchor b held (noNew b seen),
                ⟨Nat.lt_of_lt_of_le old.floorBound.1 (Nat.le_max_left _ _),
                  Nat.max_le.mpr ⟨old.floorBound.2, Nat.succ_le_succ within⟩⟩⟩
          | discard => trivial
  · have old := prior member
    have unaffected : (s.deliver m).images member = s.images member := by
      simp [System.deliver, System.replace, target, same]
    have noNew (b : Ballot) (ack : WasAccepted (s.deliver m) member b) : WasAccepted s member b :=
      (delivered_copy_cases ack).resolve_right (fun copied => same copied.1.symm)
    rw [unaffected]
    cases was : s.images member with
    | live image =>
        simp only [was] at old
        have liftCut := old.cutCommitted.carry (t := s.deliver m)
          (List.subset_cons_self _ _) (Nat.le_refl _)
        exact ⟨old.cutFits, liftCut, fun b seen => old.promiseEvidence b (noNew b seen),
          fun b synced => existing_copy_after (old.syncedEvidence b synced),
          fun b held seen => old.issuerAnchor b held (noNew b seen), old.floorBound⟩
    | absent =>
        simp only [was] at old
        exact fun b seen => old b (noNew b seen)
    | gone | departed => trivial


private theorem carry_image_evidence {g : Genesis} {s t : System Payload}
    (prior : CopiesAgree g s) (edge : Next g s t) (ready : IssuedOnlyAfterSeal s)
    (received : t.delivered = s.delivered)
    (images : ∀ member, t.images member = s.images member ∨ t.images member = .gone) :
    CopiesAgree g t := by
  intro member
  rcases images member with kept | gone
  · have old := prior member
    have same (b : Ballot) : WasAccepted t member b ↔ WasAccepted s member b := by
      simp only [WasAccepted, AcceptedAt, received]
    rw [kept]
    cases was : s.images member with
    | absent => exact fun b seen => (was ▸ old) b ((same b).mp seen)
    | gone | departed => trivial
    | live image =>
        rw [was] at old
        refine ⟨old.cutFits, ?_, ?_, ?_, ?_, old.floorBound⟩
        · exact old.cutCommitted.carry edge.deliveries_mono (Nat.le_refl _)
        · exact fun b seen => old.promiseEvidence b ((same b).mp seen)
        · exact fun b synced => (same b).mpr (old.syncedEvidence b synced)
        · exact fun b promise seen => (old.issuerAnchor b promise ((same b).mp seen)).trans
            (edge.issued_extends ready b)
  · rw [gone]
    trivial

private theorem reach_copies_agree {g : Genesis} {s : System Payload}
    (reached : Reachable g s) : CopiesAgree g s := by
  obtain ⟨formed, trail⟩ := reached
  induction trail with
  | refl => intro member ballot; simp [initial, WasAccepted, AcceptedAt]
  | next previous edge ih =>
      have reached := And.intro formed previous
      have ready := issued_only_after_seal reached
      cases edge with
      | deliver message pending => exact deliver_evidence (pending_admitted reached message pending) ih
      | lose member =>
          apply carry_image_evidence ih (.lose member) ready rfl
          intro other
          by_cases same : other = member.keeper
          · exact Or.inr (by simp [lose, replace, same])
          · exact Or.inl (by simp [lose, replace, same])
      | wipe keeper =>
          apply carry_image_evidence ih (.wipe keeper) ready rfl
          intro other
          by_cases same : other = keeper
          · exact Or.inr (by simp [wipe, same])
          · exact Or.inl (by simp [wipe, same])
      | send m admitted => exact carry_image_evidence ih (.send m admitted) ready rfl (fun _ => Or.inl rfl)
      | drop m pending => exact carry_image_evidence ih (.drop m pending) ready rfl (fun _ => Or.inl rfl)
      | dup m pending => exact carry_image_evidence ih (.dup m pending) ready rfl (fun _ => Or.inl rfl)
      | restart => exact ih
      | sealDone b round fresh valid =>
          exact carry_image_evidence ih (.sealDone b round fresh valid) ready rfl (fun _ => Or.inl rfl)
      | issue b entry admitted =>
          exact carry_image_evidence ih (.issue b entry admitted) ready rfl (fun _ => Or.inl rfl)

/-- KL3. Every live keeper's cut has a durable quorum history. -/
theorem keeper_cut_committed {g : Genesis} {s : System Payload} {member : Member}
    {image : Sigma Payload} (reached : Reachable g s) (live : s.keepers member = .live image) :
    Committed g s (committedLog image) := by
  have invariant := reach_copies_agree reached member.keeper
  rw [show s.images member.keeper = .live image from live] at invariant
  obtain ⟨author, chosen, _⟩ := invariant.cutCommitted
  exact ⟨author, chosen⟩

/-- All live floors fit below the next record position of a committed cut. -/
theorem keeper_floor_fits {g : Genesis} {s : System Payload} {keeper : KeeperId} {image : Sigma Payload}
    (reached : Reachable g s) (live : s.images keeper = .live image) :
    0 < image.floor ∧ image.floor ≤ head image + 1 := by
  have evidence := reach_copies_agree reached keeper
  rw [live] at evidence
  exact evidence.floorBound

/-- KL23, identity part. A whole-disk wipe can never rejoin under a retired keeper id. -/
theorem retired_keeper_gone {g : Genesis} {s : System Payload} {member : Member}
    (reached : Reachable g s) (retired : s.retired member.keeper) :
    s.keepers member = .gone := by
  have trail := reached.2
  clear reached
  induction trail with
  | refl => exact False.elim retired
  | next previous edge ih =>
      cases edge with
      | wipe keeper =>
          by_cases wiped : member.keeper = keeper
          · simp [System.keepers, wipe, wiped]
          · simp only [System.keepers, wipe, wiped, ite_false, false_or] at retired ⊢
            exact ih retired
      | lose affected =>
          by_cases same : member.keeper = affected.keeper
          · simp [System.keepers, lose, replace, same]
          · simpa [System.keepers, lose, replace, same] using ih retired
      | deliver message pending =>
          have old := ih retired
          by_cases same : member.keeper = message.context.keeper
          · simp only [System.keepers, same] at old
            simp [System.keepers, System.deliver, System.replace, same, Delivery.step, old,
              Keeper.step_gone]
          · simpa [System.keepers, System.deliver, System.replace, same] using old
      | _ => exact ih retired


omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem seed_in_ranked_log {s : System Payload} {b : Ballot}
    {seed log : List (Entry Payload)} (shape : SeedShape s) (selected : s.seed b = some seed)
    (issued : log <+: s.issued b) (ranked : (links log).any (Link.isSeal b) = true) :
    seed <+: log := by
  obtain ⟨adopted, suffix, seedEq, clean, allIssued⟩ := shape b seed selected
  have seedIssued : seed <+: s.issued b := by rw [allIssued]; exact List.prefix_append _ _
  by_cases enough : seed.length ≤ log.length
  · exact List.prefix_of_prefix_length_le seedIssued issued enough
  · have length : log.length ≤ adopted.length := by
      rw [seedEq, List.length_append, List.length_singleton] at enough
      omega
    have oldIssued : adopted <+: s.issued b := by
      rw [seedEq] at seedIssued
      exact (List.prefix_append adopted _).trans seedIssued
    have oldPrefix := List.prefix_of_prefix_length_le issued oldIssued length
    obtain ⟨marker, present, ownSeal⟩ := List.any_eq_true.mp ranked
    have inOlder := (links_prefix oldPrefix).subset present
    have impossible := List.any_eq_true.mpr ⟨marker, inOlder, ownSeal⟩
    rw [clean] at impossible
    contradiction

private theorem recent_vote_follows_issuer {g : Genesis} {s : System Payload} {message : Message Payload}
    {member : Member} {b : Ballot} {log : List (Entry Payload)} (reached : Reachable g s)
    (admission : CanSend g s message)
    (accepted : DeliveryVote (Delivery.step message (s.keepers message.context.member))
      member b log) :
    ∃ seed, s.seed b = some seed ∧ seed <+: log ∧ log <+: s.issued b := by
  obtain ⟨destination, start, entries, cut, floor, length, nextImage, request, answer, after,
    synced, rfl⟩ := accepted
  change message.request = .accept b start entries cut floor at request
  have planned := reach_copies_agree reached message.context.keeper
  cases live : s.keepers message.context.member with
  | live prior =>
      rw [show s.images message.context.keeper = .live prior from live] at planned
      obtain ⟨plan, installed, _, saved, fromIssue, _⟩ :=
        delivery_payload_anchors admission live request answer planned
      have actualState := Life.live.inj (after.symm.trans saved)
      subst nextImage
      have hasOwnSeal : installsSeal plan b = true := by
        change (if installsSeal plan b then some b else none) = some b at synced
        split at synced
        · assumption
        · contradiction
      have issuedSeed : (s.seed b).isSome := by
        unfold CanSend at admission
        rw [request] at admission
        exact admission.1
      obtain ⟨seed, selected⟩ := Option.isSome_iff_exists.mp issuedSeed
      exact ⟨seed, selected, seed_in_ranked_log (seed_shape reached) selected fromIssue hasOwnSeal,
        fromIssue⟩
  | _ => simp [Delivery.step, live, request, Keeper.step, Keeper.stepWithGuard, Keeper.reply] at answer

/-- KL7. Every ranked vote contains the full elected seed and is a prefix of
the issue queue for that ballot. -/
theorem votes_follow_issuer {g : Genesis} {s : System Payload} {member : Member} {b : Ballot}
    {log : List (Entry Payload)} (reached : Reachable g s) (voted : s.Votes member b log) :
    ∃ seed, s.seed b = some seed ∧ seed <+: log ∧ log <+: s.issued b := by
  obtain ⟨wellFormed, trail⟩ := reached
  induction trail with
  | refl =>
      obtain ⟨d, recorded, _⟩ := voted
      exact False.elim (List.not_mem_nil recorded)
  | next previous edge ih =>
      rename_i before after
      have retained (earlier : ∃ seed, before.seed b = some seed ∧ seed <+: log ∧
          log <+: before.issued b) :
          ∃ seed, after.seed b = some seed ∧ seed <+: log ∧ log <+: after.issued b := by
        obtain ⟨seed, selected, covers, included⟩ := earlier
        exact ⟨seed, edge.seed_stable selected, covers,
          included.trans (edge.issued_extends (issued_only_after_seal ⟨wellFormed, previous⟩) b)⟩
      cases edge with
      | deliver message pending =>
          obtain ⟨d, recorded, vote⟩ := voted
          rcases List.mem_cons.mp recorded with rfl | earlier
          · have reached := And.intro wellFormed previous
            exact retained (recent_vote_follows_issuer reached (pending_admitted reached message pending) vote)
          · exact retained (ih ⟨d, earlier, vote⟩)
      | _ => exact retained (ih voted)


private def sigmaVote (s : Sigma Payload) : Option (Vote Payload) :=
  s.synced.map fun b => ⟨b, s.log⟩

private def MatchesImage (a : DurableAcceptor.State Payload) : Life Payload → Prop
  | .absent => a.promised = none ∧ a.latest = none
  | .live s => a.promised = s.promised ∧ a.latest = sigmaVote s
  | _ => True

private structure ProjectDelivery (a next : DurableAcceptor.State Payload)
    (d : Delivery Payload) : Prop where
  reached : DurableAcceptor.Reachable next
  active : next.live = true
  image : MatchesImage next d.after
  votes : ∀ v, next.votes v ↔ a.votes v ∨ DeliveryVote d d.message.context.member v.ballot v.log
  pastReplies : ∀ b snapshot, a.replies b snapshot → next.replies b snapshot
  captured : ∀ b state, (∃ guard, d.message.request = .promise b guard) →
    d.before = .live state → d.answer = .promised state.synced state.log.length state.cut state.floor →
    next.replies b (sigmaVote state)

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem quiet_delivery {a : DurableAcceptor.State Payload} {d : Delivery Payload}
    (reached : DurableAcceptor.Reachable a) (active : a.live = true)
    (imageMatch : MatchesImage a d.after)
    (noVotes : ∀ v : Vote Payload, ¬DeliveryVote d d.message.context.member v.ballot v.log)
    (noGrant : ∀ b state, (∃ guard, d.message.request = .promise b guard) →
      d.before = .live state →
      d.answer ≠ .promised state.synced state.log.length state.cut state.floor) :
    ProjectDelivery a a d := by
  refine ⟨reached, active, imageMatch, ?_, ?_, ?_⟩
  · intro v
    exact ⟨Or.inl, fun earlier => earlier.resolve_right (noVotes v)⟩
  · exact fun _ _ earlier => earlier
  · intro b state request prior answer
    exact (noGrant b state request prior answer).elim

omit [PayloadSize Payload] in
private theorem vote_project {a : DurableAcceptor.State Payload} {d : Delivery Payload}
    {image : Sigma Payload} {b : Ballot} {start cut floor len : Nat} {entries : List (Entry Payload)}
    {plan : AcceptPlan Payload} (reached : DurableAcceptor.Reachable a) (active : a.live = true)
    (matching : MatchesImage a (.live image))
    (planned : Keeper.planAccept image b start entries = some plan)
    (promised : image.promised = some b)
    (keepsOldVote : image.synced.isSome → Keeper.installsSeal plan b = true)
    (request : d.message.request = .accept b start entries cut floor)
    (accepted : d.answer = .accepted len) (after : d.after = .live (install image b plan cut floor)) :
    ∃ next, ProjectDelivery a next d := by
  have noGrant q state (sent : ∃ guard, d.message.request = .promise q guard) :
      d.before = .live state →
      d.answer ≠ .promised state.synced state.log.length state.cut state.floor := by
    intro _ _
    obtain ⟨guard, sent⟩ := sent
    rw [request] at sent
    contradiction
  cases installed : Keeper.installsSeal plan b with
  | false =>
      have oldUnranked : image.synced = none := by
        cases previously : image.synced with
        | none => rfl
        | some old =>
            have hasVote : image.synced.isSome := by simp [previously]
            have impossible := keepsOldVote hasVote
            simp [installed] at impossible
      have imageMatch : MatchesImage a d.after := by
        rw [after]
        exact ⟨matching.1, by simp [sigmaVote, install, installed, matching.2, oldUnranked]⟩
      refine ⟨a, quiet_delivery reached active imageMatch ?_ noGrant⟩
      intro vote fact
      obtain ⟨_, _, _, _, _, _, state, _, _, afterVote, synced, _⟩ := fact
      have equal := Life.live.inj (afterVote.symm.trans after)
      subst state
      simp [install, installed] at synced
  | true =>
      let v : Vote Payload := ⟨b, plan.log⟩
      have installedPromise : a.promised = some b := matching.1.trans promised
      have ranked (previous : Vote Payload) (previously : a.latest = some previous) :
          Vote.RankLE previous v := by
        obtain ⟨_, bound, inForce, monotone⟩ := (reachable_sound reached).latestRecorded previous previously
        have eq := Option.some.inj (inForce.symm.trans installedPromise)
        have upper : BallotLE previous.ballot b := eq ▸ monotone
        refine ⟨upper.1, ?_⟩
        intro tie
        have same := upper.2 tie
        have epochIsFull : image.synced = some previous.ballot ∧ previous.log = image.log := by
          have seen := matching.2.symm.trans previously
          cases saved : image.synced with
          | none => simp [sigmaVote, saved] at seen
          | some qb =>
              have sameCopy : (⟨qb, image.log⟩ : Vote Payload) = previous := by
                simpa [sigmaVote, saved] using seen
              cases sameCopy
              exact ⟨rfl, rfl⟩
        have growth := Keeper.plan_extends_synced (same ▸ epochIsFull.1) planned
        exact epochIsFull.2.symm ▸ growth.length_le
      have recorded : DeliveryVote d d.message.context.member v.ballot v.log :=
        ⟨rfl, start, entries, cut, floor, len, _, request, accepted, after, by simp [install, installed, v], rfl⟩
      refine ⟨writeVote a v, .mk (.next reached (.vote v active installedPromise ranked)) active
        ?_ ?_ (fun _ _ past => past) ?_⟩
      · rw [after]
        exact ⟨matching.1, by simp [writeVote, sigmaVote, install, installed, v]⟩
      · intro original
        change (a.votes original ∨ original = v) ↔ _
        constructor
        · intro evidence
          rcases evidence with earlier | rfl
          · exact Or.inl earlier
          · exact Or.inr recorded
        · intro evidence
          rcases evidence with earlier | vote
          · exact Or.inl earlier
          · obtain ⟨_, _, _, _, _, _, state, sent, _, afterVote, synced, actualLog⟩ := vote
            have ballotEq := (KRequest.accept.inj (sent.symm.trans request)).1
            have stateEq := Life.live.inj (afterVote.symm.trans after)
            subst state
            have logEq : original.log = plan.log := actualLog.symm
            exact Or.inr (by cases original; cases ballotEq; cases logEq; rfl)
      · intro ballot state sent prior reply
        exact (noGrant ballot state sent prior reply).elim

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem promise_project {a : DurableAcceptor.State Payload} {d : Delivery Payload}
    {image : Sigma Payload} {b : Ballot} {guard : Guard}
    (reached : DurableAcceptor.Reachable a) (active : a.live = true)
    (matching : MatchesImage a (.live image)) (fence : FenceAdmits image.promised b)
    (request : d.message.request = .promise b guard) (before : d.before = .live image)
    (after : d.after = .live {image with promised := some b}) :
    ∃ next, ProjectDelivery a next d := by
  have allowed : FenceAdmits a.promised b := matching.1.symm ▸ fence
  refine ⟨prepare a b, .mk (.next reached (.prepare b active allowed)) active ?_ ?_
    (fun _ _ past => Or.inl past) ?_⟩
  · rw [after]
    exact ⟨rfl, matching.2⟩
  · intro vote
    apply Iff.intro Or.inl
    intro stored
    refine stored.resolve_right ?_
    intro ⟨_, start, entries, cut, floor, len, state, sent, _⟩
    rw [request] at sent
    contradiction
  · intro q state sent prior _
    obtain ⟨guard, sent⟩ := sent
    have exactBallot := (KRequest.promise.inj (sent.symm.trans request)).1
    have exactState := Life.live.inj (prior.symm.trans before)
    exact Or.inr ⟨exactBallot, exactState ▸ matching.2.symm⟩


private theorem project_step (m : Message Payload) (life : Life Payload)
    {a : DurableAcceptor.State Payload} (reached : DurableAcceptor.Reachable a)
    (active : a.live = true) (matching : MatchesImage a life) :
    ∃ next, ProjectDelivery a next (Delivery.step m life) := by
  let d := Delivery.step m life
  have raw (value : KReply Payload) : d.answer = value ↔
      (Keeper.step life m.request m.context).2.1 = value := Iff.rfl
  change ∃ next, ProjectDelivery a next d
  cases life with
  | gone | departed =>
      refine ⟨a, quiet_delivery reached active ?_ ?_ ?_⟩
      · change MatchesImage a (Keeper.step _ m.request m.context).1
        first
        | rw [Keeper.step_gone]; trivial
        | rw [Keeper.step_departed]; trivial
      · intro vote stored
        obtain ⟨_, start, entries, cut, floor, len, _, sent, answer, _, _, _⟩ := stored
        change m.request = .accept vote.ballot start entries cut floor at sent
        rw [raw] at answer
        simp [sent, Keeper.step, Keeper.stepWithGuard, Keeper.reply] at answer
      · intro b state sent before
        contradiction
  | absent =>
      refine ⟨a, quiet_delivery reached active ?_ ?_ ?_⟩
      · change MatchesImage a (Keeper.step .absent m.request m.context).1
        rcases Keeper.step_absent m.request m.context with stayed | ⟨_, joined, _⟩
        · rw [stayed]; exact matching
        · rw [joined]; exact matching
      · intro vote stored
        obtain ⟨_, start, entries, cut, floor, len, _, sent, answer, _, _, _⟩ := stored
        change m.request = .accept vote.ballot start entries cut floor at sent
        rw [raw] at answer
        simp [sent, Keeper.step, Keeper.stepWithGuard, Keeper.reply] at answer
      · intro b state sent before
        contradiction
  | live image =>
      by_cases admitted : ∃ b start entries cut floor len,
          m.request = .accept b start entries cut floor ∧ d.answer = .accepted len
      · obtain ⟨b, start, entries, cut, floor, len, sent, accepted⟩ := admitted
        have reply := (raw _).mp accepted
        rw [sent] at reply
        obtain ⟨plan, installed, _, promised, keepsVote, _, _, _, after⟩ :=
          Keeper.accepted_plan image b start entries cut floor len m.context reply
        exact vote_project reached active matching installed promised keepsVote sent accepted
          (by simp [d, Delivery.step, sent, after])
      by_cases granted : ∃ b guard, m.request = .promise b guard ∧
          d.answer = .promised image.synced image.log.length image.cut image.floor
      · obtain ⟨b, guard, sent, answer⟩ := granted
        have granted := (raw _).mp answer
        rw [sent] at granted
        obtain ⟨fence, after⟩ := Keeper.promised_grant image b guard m.context granted
        exact promise_project reached active matching fence sent rfl (by simp [d, Delivery.step, sent, after])
      refine ⟨a, quiet_delivery reached active ?_ ?_ ?_⟩
      · change MatchesImage a (Keeper.step (.live image) m.request m.context).1
        have effect := Keeper.step_changes image m.request m.context
        generalize afterEq : (Keeper.step (.live image) m.request m.context).1 = after at effect ⊢
        generalize sentEq : m.request = request at effect afterEq
        cases effect with
        | unchanged => exact matching
        | trim => exact matching
        | discard => trivial
        | promise b guard _ _ =>
            have refused : (Keeper.step (.live image) (.promise b guard) m.context).2.1 ≠
                .promised image.synced image.log.length image.cut image.floor := by
              intro accepted
              apply granted
              refine ⟨b, guard, sentEq, (raw _).mpr ?_⟩
              rwa [sentEq]
            have noChange := Keeper.refused_promise image b guard m.context refused
            rw [afterEq] at noChange
            rw [noChange]
            exact matching
        | accept b start entries cut floor plan =>
            have refused len :
                (Keeper.step (.live image) (.accept b start entries cut floor) m.context).2.1 ≠
                  .accepted len := by
              intro accepted
              apply admitted
              refine ⟨b, start, entries, cut, floor, len, sentEq, (raw _).mpr ?_⟩
              rwa [sentEq]
            have noChange := Keeper.refused_accept image b start entries cut floor m.context refused
            rw [afterEq] at noChange
            rw [noChange]
            exact matching
      · intro vote ⟨_, start, entries, cut, floor, len, _, sent, answer, _, _, _⟩
        exact admitted ⟨vote.ballot, start, entries, cut, floor, len, sent, answer⟩
      · intro ballot state ⟨guard, sent⟩ before answer
        have same : image = state := Life.live.inj before
        subst state
        exact granted ⟨ballot, guard, sent, answer⟩


private structure RecordedAcceptors (s : System Payload) where
  acceptor : KeeperId → DurableAcceptor.State Payload
  reachable : ∀ member, DurableAcceptor.Reachable (acceptor member)
  active : ∀ member, (acceptor member).live = true
  image : ∀ member, MatchesImage (acceptor member) (s.images member)
  votes : ∀ member (vote : Vote Payload),
    (acceptor member).votes vote ↔ s.VotesAt member vote.ballot vote.log
  replies : ∀ b delivery state, s.PromisedCopy b delivery state →
    (acceptor delivery.message.context.keeper).replies b (sigmaVote state)

private def RecordedAcceptors.carry {s t : System Payload} (prior : RecordedAcceptors s)
    (received : t.delivered = s.delivered)
    (images : ∀ member, t.images member = s.images member ∨ t.images member = .gone) :
    RecordedAcceptors t where
  acceptor := prior.acceptor
  reachable := prior.reachable
  active := prior.active
  image := by
    intro member
    rcases images member with kept | gone
    · rw [kept]; exact prior.image member
    · rw [gone]; trivial
  votes := by
    intro member vote
    simpa [VotesAt, received] using prior.votes member vote
  replies := by
    intro b delivery state observed
    exact prior.replies b delivery state (by simpa [PromisedCopy, received] using observed)

private theorem projected_delivery {s : System Payload} (prior : RecordedAcceptors s)
    (message : Message Payload) : Nonempty (RecordedAcceptors (s.deliver message)) := by
  let member := message.context.keeper
  let d := Delivery.step message (s.images member)
  obtain ⟨next, proof⟩ := project_step message (s.images member) (prior.reachable member)
    (prior.active member) (prior.image member)
  have both {k : KeeperId} {v : Vote Payload} :
      (s.deliver message).VotesAt k v.ballot v.log ↔
        s.VotesAt k v.ballot v.log ∨ DeliveryVoteAt d k v.ballot v.log := by
    constructor
    · intro ⟨delivery, seen, vote⟩
      rcases List.mem_cons.mp seen with rfl | earlier
      · exact Or.inr vote
      · exact Or.inl ⟨delivery, earlier, vote⟩
    · intro seen
      rcases seen with ⟨delivery, earlier, vote⟩ | present
      · exact ⟨delivery, List.mem_cons_of_mem _ earlier, vote⟩
      · exact ⟨d, List.mem_cons_self, present⟩
  refine ⟨{
    acceptor := replace prior.acceptor member next
    reachable := ?_
    active := ?_
    image := ?_
    votes := ?_
    replies := ?_ }⟩
  · intro k
    by_cases same : k = member
    · subst k; simpa [replace] using proof.reached
    · simpa [replace, same] using prior.reachable k
  · intro k
    by_cases same : k = member
    · subst k; simpa [replace] using proof.active
    · simpa [replace, same] using prior.active k
  · intro k
    by_cases same : k = member
    · subst k; simpa [System.deliver, replace, d, member] using proof.image
    · simpa [System.deliver, replace, member, same] using prior.image k
  · intro k vote
    rw [both]
    by_cases same : k = member
    · subst k
      rw [show replace prior.acceptor member next member = next by simp [replace],
        proof.votes vote, prior.votes member vote]
      rfl
    · simp only [replace, ite_eq_right same]
      rw [prior.votes k vote]
      exact ⟨Or.inl, fun earlier => earlier.resolve_right (fun vote => same vote.1.symm)⟩
  · intro b delivery state ⟨observed, sent, previous, answer⟩
    rcases List.mem_cons.mp observed with rfl | stored
    · change (replace prior.acceptor member next member).replies b (sigmaVote state)
      simpa [replace] using proof.captured b state sent previous answer
    · have older := prior.replies b delivery state ⟨stored, sent, previous, answer⟩
      by_cases same : delivery.message.context.keeper = member
      · rw [same] at older
        simpa [replace, same] using proof.pastReplies b (sigmaVote state) older
      · simpa [replace, same] using older

private theorem reachable_acceptors {g : Genesis} {s : System Payload}
    (reached : Reachable g s) : Nonempty (RecordedAcceptors s) := by
  have trail := reached.2
  clear reached
  induction trail with
  | refl =>
      refine ⟨{
        acceptor := fun _ => DurableAcceptor.initial
        reachable := fun _ => .initial
        active := fun _ => rfl
        image := fun _ => ⟨rfl, rfl⟩
        votes := ?_
        replies := ?_ }⟩
      · intro member vote
        simp [DurableAcceptor.initial, VotesAt, System.initial]
      · intro b delivery state observed
        exact False.elim (List.not_mem_nil observed.1)
  | next _ edge ih =>
      obtain ⟨prior⟩ := ih
      cases edge with
      | deliver message pending => exact projected_delivery prior message
      | lose member =>
          refine ⟨prior.carry rfl ?_⟩
          intro other
          by_cases same : other = member.keeper
          · exact Or.inr (by simp [lose, replace, same])
          · exact Or.inl (by simp [lose, replace, same])
      | wipe keeper =>
          refine ⟨prior.carry rfl ?_⟩
          intro other
          by_cases same : other = keeper
          · exact Or.inr (by simp [wipe, same])
          · exact Or.inl (by simp [wipe, same])
      | _ => exact ⟨prior.carry rfl (fun _ => Or.inl rfl)⟩

theorem prefix_rules {g : Genesis} {s : System Payload} (reached : Reachable g s) :
    Nonempty (PrefixAgreement.Rules g s) := by
  obtain ⟨recorded⟩ := reachable_acceptors reached
  exact ⟨{
    acceptor := recorded.acceptor
    sound := fun keeper => DurableAcceptor.reachable_sound (recorded.reachable keeper)
    votes := fun member vote => (recorded.votes member.keeper vote).mpr
    replies := recorded.replies
    issued := fun keeper vote h => votes_follow_issuer (member := ⟨keeper, 0⟩)
      reached ((recorded.votes keeper vote).mp h)
    rounds := seed_has_round reached }⟩

/-- KL1. Every pair of committed histories is ordered by the prefix relation. -/
theorem one_history {g : Genesis} {s : System Payload} {a b : List (Entry Payload)}
    (reached : Reachable g s) (first : Committed g s a) (second : Committed g s b) :
    a <+: b ∨ b <+: a := by
  obtain ⟨rules⟩ := prefix_rules reached
  exact PrefixAgreement.one_history rules first second

/-- KL5. Every earlier chosen prefix is recovered by the new seal. -/
theorem seal_covers {g : Genesis} {s : System Payload} {b q : Ballot}
    {seed history : List (Entry Payload)} (reached : Reachable g s)
    (installed : s.seed b = some seed) (chosen : Chosen g s q history)
    (below : q.epoch < b.epoch) : history <+: seed.dropLast := by
  obtain ⟨rules⟩ := prefix_rules reached
  exact PrefixAgreement.seal_covers rules installed chosen below

/-- KL8. A single ballot owns each epoch in a reachable execution. -/
theorem one_owner_per_epoch {g : Genesis} {s : System Payload} {b c : Ballot}
    {seed other : List (Entry Payload)} (reached : Reachable g s)
    (first : s.seed b = some seed) (second : s.seed c = some other)
    (tie : b.epoch = c.epoch) : b = c := by
  obtain ⟨rules⟩ := prefix_rules reached
  exact PrefixAgreement.one_owner_per_epoch rules first second tie


omit [DecidableEq Payload] [PayloadSize Payload] in
theorem links_take_no_lsn (history : List (Entry Payload)) (i : Nat) (within : i < history.length) :
    (records (history.take (i + 1))).length = (records (history.take i)).length ↔
      history[i].link?.isSome := by
  rw [List.take_succ_eq_append_getElem within, records_append, List.length_append]
  cases history[i] <;> simp [records, List.filterMap_cons, Entry.record?, Entry.link?]

private theorem prefix_item {α : Type} {a b : List α} {i : Nat} {item : α}
    (ordered : a <+: b) (found : a[i]? = some item) : b[i]? = some item := by
  have within := (List.getElem?_eq_some_iff.mp found).1
  obtain ⟨suffix, rfl⟩ := ordered
  simpa only [List.getElem?_append_left within] using found

theorem one_record_per_lsn {g : Genesis} {s : System Payload} {a b : List (Entry Payload)}
    (reached : Reachable g s) (first : Committed g s a) (second : Committed g s b)
    {i : Nat} {x y : Payload} (left : (records a)[i]? = some x) (right : (records b)[i]? = some y) :
    x = y := by
  rcases one_history reached first second with earlier | later
  · exact Option.some.inj ((prefix_item (records_prefix earlier) left).symm.trans right)
  · exact Option.some.inj (left.symm.trans (prefix_item (records_prefix later) right))

theorem one_link_per_index {g : Genesis} {s : System Payload} {a b : List (Entry Payload)}
    (reached : Reachable g s) (first : Committed g s a) (second : Committed g s b)
    {i : Nat} {x y : Link} (left : (links a)[i]? = some x) (right : (links b)[i]? = some y) :
    x = y := by
  rcases one_history reached first second with earlier | later
  · exact Option.some.inj ((prefix_item (links_prefix earlier) left).symm.trans right)
  · exact Option.some.inj (left.symm.trans (prefix_item (links_prefix later) right))

theorem Steps.append {g : Genesis} {s t u : System Payload}
    (into : Steps g s t) (after : Steps g t u) : Steps g s u := by
  induction after with
  | refl => exact into
  | next _ next ih => exact .next ih next

theorem Steps.seed_stable {g : Genesis} {s t : System Payload} (steps : Steps g s t)
    {b : Ballot} {seed : List (Entry Payload)} (installed : s.seed b = some seed) :
    t.seed b = some seed := by
  induction steps with
  | refl => exact installed
  | next _ next ih => exact next.seed_stable ih

theorem fenced_after_seal {g : Genesis} {s t : System Payload} {b q : Ballot}
    {seed history : List (Entry Payload)} (reached : Reachable g s) (later : Steps g s t)
    (installed : s.seed b = some seed) (chosen : Chosen g t q history)
    (below : q.epoch < b.epoch ∨ (q.epoch = b.epoch ∧ q ≠ b)) : history <+: seed := by
  have proof : Reachable g t := ⟨reached.1, reached.2.append later⟩
  have stillInstalled := later.seed_stable installed
  rcases below with earlier | ⟨tie, different⟩
  · exact (seal_covers proof stillInstalled chosen earlier).trans (List.dropLast_prefix _)
  · by_cases empty : history = []
    · exact empty ▸ List.nil_prefix
    have ballots := PrefixAgreement.final_quorum chosen empty
    obtain ⟨member, _, ⟨log, persists, _⟩, _⟩ := quorum_overlap ballots ballots
    obtain ⟨other, elected, _, _⟩ := votes_follow_issuer proof persists
    exact (different (one_owner_per_epoch proof elected stillInstalled tie)).elim

theorem seed_issued {g : Genesis} {s : System Payload} {b : Ballot} {seed : List (Entry Payload)}
    (reached : Reachable g s) (installed : s.seed b = some seed) :
    seed.dropLast = [] ∨ ∃ prior, prior.epoch < b.epoch ∧ seed.dropLast <+: s.issued prior := by
  obtain ⟨round, shape⟩ := seed_has_round reached b seed installed
  have adopted : seed.dropLast = round.adopted := by rw [shape]; simp [SealRound.history]
  rw [adopted]
  cases selected : round.winner with
  | none => exact Or.inl (by simp [SealRound.adopted, selected])
  | some image =>
      obtain ⟨d, enrolled, current, voted⟩ := round.winnerSource image selected
      obtain ⟨q, synced⟩ := Option.isSome_iff_exists.mp voted
      obtain ⟨saved, promised⟩ := round.granted d enrolled
      have same := Life.live.inj (promised.2.2.1.symm.trans current)
      subst saved
      obtain ⟨rules⟩ := prefix_rules reached
      have verified := rules.replies b d image promised
      obtain ⟨persisted, _⟩ :=
        (rules.sound d.message.context.keeper).replyFaithful b _ ⟨q, image.log⟩ verified
          (by simp [synced])
      obtain ⟨_, _, _, original⟩ := rules.issued d.message.context.keeper ⟨q, image.log⟩ persisted
      exact Or.inr ⟨q, round.olderSnapshots d enrolled image q current synced,
        by simpa [SealRound.adopted, selected] using original⟩

theorem handoff_exact {g : Genesis} {s : System Payload} {b q : Ballot}
    {seed committed : List (Entry Payload)} (reached : Reachable g s)
    (installed : s.seed b = some seed) (chosen : Chosen g s q committed)
    (prior : q.epoch < b.epoch)
    (quiet : ∀ a, a.epoch < b.epoch → s.issued a <+: committed) :
    seed.dropLast = committed := by
  have covers := seal_covers reached installed chosen prior
  have exactCut : seed.dropLast <+: committed := by
    rcases seed_issued reached installed with empty | ⟨a, lower, copies⟩
    · exact empty ▸ List.nil_prefix
    · exact copies.trans (quiet a lower)
  exact exactCut.eq_of_length_le covers.length_le

omit [DecidableEq Payload] [PayloadSize Payload] in
/-- KL14. An adopted position is committed once the new ballot chooses the seed. -/
theorem adopted_is_committed {g : Genesis} {s : System Payload} {b : Ballot}
    {seed : List (Entry Payload)} (chosen : Chosen g s b seed) (i : Nat) :
    Committed g s (seed.take i) :=
  Committed.prefix ⟨b, chosen⟩ (List.take_prefix _ _)

/-- KL18 names the actual promise witnesses, which survive as evidence after
a keeper leaves service. -/
theorem seal_needs_majorities {g : Genesis} {s : System Payload} {b : Ballot}
    {history : List (Entry Payload)} (reached : Reachable g s)
    (installed : s.seed b = some history) :
    ∃ round : SealRound g s b, history = round.history ∧
      ∀ ensemble ∈ namedEnsembles g (links round.known)
          (round.promises.map fun d => (replyLinks d).drop (links round.known).length),
        Quorum (members ensemble) (fun member =>
          ∃ d ∈ round.promises, d.message.context.keeper = member.keeper ∧
            ∃ image, PromisedCopy s b d image) := by
  obtain ⟨round, seed⟩ := seed_has_round reached b history installed
  refine ⟨round, seed, fun ensemble named => (round.quorate ensemble named).mono ?_⟩
  intro member _ ⟨d, enrolled, owner⟩
  exact ⟨d, enrolled, owner, round.granted d enrolled⟩


private theorem surviving_voter_holds {g : Genesis} {s : System Payload} {member : Member}
    {image : Sigma Payload} {b : Ballot} {history : List (Entry Payload)}
    (reached : Reachable g s) (chosen : Chosen g s b history)
    (held : s.Holds b member history) (alive : s.keepers member = .live image) :
    history <+: image.log := by
  obtain ⟨recorded⟩ := reachable_acceptors reached
  obtain ⟨old, hasVote, included⟩ := held
  have knownVote := (recorded.votes member.keeper ⟨b, old⟩).mpr hasVote
  have faithful := DurableAcceptor.reachable_sound (recorded.reachable member.keeper)
  obtain ⟨v, latest, rank⟩ := faithful.dominates ⟨b, old⟩ knownVote
  have imageState := recorded.image member.keeper
  rw [show s.images member.keeper = .live image from alive] at imageState
  have votingImage : sigmaVote image = some v := imageState.2.symm.trans latest
  have logExact : v.log = image.log := by
    cases saved : image.synced with
    | none => simp [sigmaVote, saved] at votingImage
    | some ballot =>
        have exactVote : (⟨ballot, image.log⟩ : Vote Payload) = v := by
          simpa [sigmaVote, saved] using votingImage
        exact (congrArg Vote.log exactVote).symm
  have nowVote := (faithful.latestRecorded v latest).1
  obtain ⟨oldSeed, wasInstalled, _, oldIssue⟩ := votes_follow_issuer reached hasVote
  obtain ⟨nowSeed, installed, seedLog, newIssue⟩ :=
    votes_follow_issuer reached ((recorded.votes member.keeper v).mp nowVote)
  rw [← logExact]
  by_cases tie : b.epoch = v.ballot.epoch
  · have fullBallot := one_owner_per_epoch reached wasInstalled installed tie
    rw [fullBallot] at oldIssue
    exact included.trans (List.prefix_of_prefix_length_le oldIssue newIssue (rank.2 tie))
  · have later := Nat.lt_of_le_of_ne rank.1 tie
    exact (seal_covers reached installed chosen later).trans ((List.dropLast_prefix _).trans seedLog)

/-- KL15a. The governing ensemble at the committed tip supplied a quorum of
full-prefix votes. Surviving members of those votes still hold the prefix. -/
theorem majority_holds {g : Genesis} {s : System Payload} {tip history : List (Entry Payload)}
    (reached : Reachable g s) (committedTip : Committed g s tip)
    (through : history <+: tip) (nonempty : tip ≠ []) :
    Quorum (members (gov g tip tip.length)) (fun member =>
      (∃ b, s.Holds b member history) ∧
        ∀ image, s.keepers member = .live image → history <+: image.log) := by
  obtain ⟨b, chosen⟩ := committedTip
  exact (PrefixAgreement.final_quorum chosen nonempty).mono (fun member _ held =>
    ⟨⟨b, by
      obtain ⟨log, received, vote⟩ := held
      exact ⟨log, received, through.trans vote⟩⟩,
      fun image alive => through.trans (surviving_voter_holds reached chosen held alive)⟩)

theorem surviving_copy_holds {g : Genesis} {s : System Payload} {tip history : List (Entry Payload)}
    (reached : Reachable g s) (committedTip : Committed g s tip) (through : history <+: tip)
    (nonempty : tip ≠ []) {f : Nat} {lost : Member × Zone → Bool}
    (size : (gov g tip tip.length).length = 2 * f + 1)
    (domains : DomainOK (gov g tip tip.length) f)
    (loss : (gov g tip tip.length).countP lost ≤ f ∨
      ∃ zone, ∀ member ∈ gov g tip tip.length, lost member → member.2 = zone)
    (available : ∀ member ∈ gov g tip tip.length, lost member = false →
      ∃ image, s.keepers member.1 = .live image) :
    ∃ member ∈ members (gov g tip tip.length), LiveHolds s member history := by
  obtain ⟨votes, majority, evidence⟩ := majority_holds reached committedTip through nonempty
  have quorum : Majority (gov g tip tip.length) (votes ∘ Prod.fst) := by
    simpa [members, Majority, List.countP_map] using majority
  obtain ⟨member, present, voted, alive⟩ := survives_f_or_one_domain size quorum domains loss
  have enrolled : member.1 ∈ members (gov g tip tip.length) :=
    List.mem_map.mpr ⟨member, present, rfl⟩
  obtain ⟨image, attests⟩ := available member present alive
  exact ⟨member.1, enrolled, image, attests, (evidence member.1 enrolled voted).2 image attests⟩


inductive ValidHistory (g : Genesis) : List (Entry Payload) → Prop
  | empty : ValidHistory g []
  | append {history entry} (valid : ValidHistory g history)
      (next : validEntry g history entry = true) : ValidHistory g (history ++ [entry])

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem ValidHistory.prefix {g : Genesis} {history basis : List (Entry Payload)}
    (valid : ValidHistory g history) (part : basis <+: history) : ValidHistory g basis := by
  induction valid with
  | empty => exact (List.eq_nil_of_prefix_nil part).symm ▸ .empty
  | @append history entry earlier valid prior =>
      by_cases endOfLog : basis = history ++ [entry]
      · exact endOfLog.symm ▸ .append earlier valid
      · have len := part.length_le
        have differentLen : basis.length ≠ (history ++ [entry]).length :=
          fun equal => endOfLog (part.eq_of_length equal)
        have fits : basis.length ≤ history.length := by
          simp at len differentLen
          omega
        exact prior (List.prefix_of_prefix_length_le part (List.prefix_append _ _) fits)

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem append_valid_suffix {g : Genesis} {history suffix : List (Entry Payload)}
    (prefixValid : ValidHistory g history) (suffixValid : validSuffix g history suffix = true) :
    ValidHistory g (history ++ suffix) := by
  induction suffix generalizing history with
  | nil => simpa using prefixValid
  | cons entry rest ih =>
      have valid := Bool.and_eq_true_iff.mp suffixValid
      simpa only [List.append_assoc, List.singleton_append] using
        ih (.append prefixValid valid.1) valid.2

omit [PayloadSize Payload] in
private theorem accept_keeps_prefix {image : Sigma Payload} {b : Ballot} {start : Nat}
    {entries : List (Entry Payload)} {plan : AcceptPlan Payload}
    (planned : planAccept image b start entries = some plan) : plan.kept <+: image.log := by
  unfold planAccept at planned
  split at planned <;> dsimp only at planned
  · split at planned
    · cases Option.some.inj planned
      exact List.prefix_rfl
    · contradiction
  · split at planned
    · cases Option.some.inj planned
      exact List.take_prefix _ _
    · contradiction

private def CopiesValid (g : Genesis) (s : System Payload) : Prop :=
  (∀ member image, s.images member = .live image →
    image.genesis = g ∧ ValidHistory g image.log) ∧
  (∀ delivery ∈ s.delivered, ∀ image, delivery.after = .live image →
    image.genesis = g ∧ ValidHistory g image.log)

private theorem next_live_valid {g : Genesis} {s : System Payload} {m : Message Payload}
    {image : Sigma Payload} (admitted : CanSend g s m) (prior : CopiesValid g s)
    (after : (Delivery.step m (s.keepers m.context.member)).after = .live image) :
    image.genesis = g ∧ ValidHistory g image.log := by
  have exactStep : (Keeper.step (s.keepers m.context.member) m.request m.context).1 = .live image := after
  cases was : s.keepers m.context.member with
  | absent =>
      rw [was] at exactStep
      rcases Keeper.step_absent m.request m.context with stayed | ⟨genesis, joined, role, request⟩
      · rw [stayed] at exactStep
        contradiction
      · have exactImage := Life.live.inj (exactStep.symm.trans joined)
        subst image
        unfold CanSend at admitted
        rw [request] at admitted
        exact ⟨admitted, .empty⟩
  | gone =>
      rw [was, Keeper.step_gone] at exactStep
      contradiction
  | departed chain =>
      rw [was, Keeper.step_departed] at exactStep
      contradiction
  | live before =>
      have valid := prior.1 m.context.keeper before was
      rw [was] at exactStep
      have effect := Keeper.step_changes before m.request m.context
      rw [exactStep] at effect
      generalize m.request = request at effect
      cases effect with
      | unchanged | promise | trim => exact valid
      | accept b start entries cut floor plan auth promised planned installed validated =>
          refine ⟨valid.1, ?_⟩
          have prefixValid := valid.2.prefix (accept_keeps_prefix planned)
          exact append_valid_suffix prefixValid (valid.1 ▸ validated)

private theorem reach_copies_valid {g : Genesis} {s : System Payload}
    (reached : Reachable g s) : CopiesValid g s := by
  obtain ⟨formed, trail⟩ := reached
  induction trail with
  | refl => simp [CopiesValid, initial]
  | next previous edge ih =>
      cases edge with
      | deliver message pending =>
          have allowed := pending_admitted (And.intro formed previous) message pending
          constructor
          · intro member image alive
            by_cases same : member = message.context.keeper
            · subst member
              exact next_live_valid allowed ih (by simpa [System.deliver, System.replace, System.keepers, Ctx.member] using alive)
            · exact ih.1 member image (by simpa [System.deliver, System.replace, same] using alive)
          · intro d seen image installed
            rcases List.mem_cons.mp seen with rfl | earlier
            · exact next_live_valid allowed ih installed
            · exact ih.2 d earlier image installed
      | lose member =>
          refine ⟨?_, ih.2⟩
          intro other image live
          by_cases same : other = member.keeper
          · simp [lose, replace, same] at live
          · exact ih.1 other image (by simpa [lose, replace, same] using live)
      | wipe keeper =>
          refine ⟨?_, ih.2⟩
          intro other image live
          by_cases same : other = keeper
          · simp [wipe, same] at live
          · exact ih.1 other image (by simpa [wipe, same] using live)
      | _ => exact ih

theorem committed_valid {g : Genesis} {s : System Payload} {history : List (Entry Payload)}
    (reached : Reachable g s) (committed : Committed g s history) : ValidHistory g history := by
  by_cases empty : history = []
  · rw [empty]
    exact .empty
  obtain ⟨b, chosen⟩ := committed
  have quorum := PrefixAgreement.final_quorum chosen empty
  obtain ⟨member, _, ⟨log, ⟨d, recorded, vote⟩, included⟩, _⟩ := quorum_overlap quorum quorum
  obtain ⟨_, _, _, _, _, _, image, _, _, installed, _, rfl⟩ := vote
  exact ((reach_copies_valid reached).2 d recorded image installed).2.prefix included

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem ValidHistory.domains {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) (origin : DomainOK g.members g.params.f) :
    DomainOK (gov g history history.length) g.params.f := by
  induction valid with
  | empty => exact origin
  | @append h entry prior justified ih =>
      have base : gov g h h.length = (links h).foldl applyLink g.members := by
        simp [gov]
      simp only [gov, List.take_length, links_append, List.foldl_append]
      rw [base] at ih
      cases entry with
      | record payload => exact ih
      | link link =>
          cases link with
          | «seal» => exact ih
          | end_ => exact ih
          | reconfigure epoch pos slot member zone rosterAt =>
              have admitted : ValidNext g h (.reconfigure epoch pos slot member zone rosterAt) :=
                of_decide_eq_true justified
              exact admitted.2.2.2.2.2

/-- KL16a. Every configuration in a committed history has the genesis zone bound. -/
theorem domains_hold {g : Genesis} {s : System Payload} {history : List (Entry Payload)}
    (reached : Reachable g s) (committed : Committed g s history) (i : Nat) :
    DomainOK (gov g history i) g.params.f := by
  have valid := committed_valid reached committed
  have bounded := (valid.prefix (List.take_prefix i history)).domains reached.1.2.2.2.2
  simpa only [gov, List.take_length] using bounded

end Logkeeper.Kernel.System
namespace Logkeeper.Kernel.System

open Keeper

set_option warningAsError true

variable {Payload : Type}

private theorem valid_suffix_concat (g : Genesis) (history a b : List (Entry Payload)) :
    validSuffix g history (a ++ b) =
      (validSuffix g history a && validSuffix g (history ++ a) b) := by
  induction a generalizing history with
  | nil => simp [validSuffix]
  | cons entry rest ih =>
      have join : history ++ entry :: rest = (history ++ [entry]) ++ rest := by
        simp [List.append_assoc]
      simp only [List.cons_append, validSuffix, ih, join, Bool.and_assoc]

private theorem ValidHistory.checked {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) : validSuffix g [] history = true := by
  induction valid with
  | empty => rfl
  | @append history entry earlier justified prior =>
      simp [valid_suffix_concat, prior, validSuffix, justified]

theorem endSize_append (a b : List Link) :
    endSize (a ++ b) = (endSize a).or (endSize b) := by
  simp [endSize]

def EntryAllowedAfterEnd (entry : Entry Payload) : Prop :=
  match entry with
  | .link (.seal ..) | .link (.reconfigure ..) => True
  | _ => False

private theorem next_after_end {g : Genesis} {history : List (Entry Payload)} {z : Lsn}
    {entry : Entry Payload} (ended : endSize (links history) = some z)
    (validated : validEntry g history entry = true) :
    EntryAllowedAfterEnd entry ∧ entry.record? = none := by
  cases entry with
  | record payload => simp [validEntry, ended] at validated
  | link link =>
      cases link with
      | «seal» | reconfigure => exact ⟨trivial, rfl⟩
      | end_ epoch size =>
          have allowed : ValidNext g history (.end_ epoch size) := of_decide_eq_true validated
          have previous : endSize (links history) = none := allowed.2.2
          rw [ended] at previous
          contradiction

private theorem suffix_after_end {g : Genesis} {history suffix : List (Entry Payload)} {size : Lsn}
    (ended : endSize (links history) = some size)
    (valid : validSuffix g history suffix = true) :
    records suffix = [] ∧ ∀ entry ∈ suffix, EntryAllowedAfterEnd entry := by
  induction suffix generalizing history with
  | nil => simp [records]
  | cons entry tail ih =>
      obtain ⟨first, rest⟩ := Bool.and_eq_true_iff.mp valid
      obtain ⟨link, noRecord⟩ := next_after_end ended first
      have persistent : endSize (links (history ++ [entry])) = some size := by
        simp [links_append, endSize_append, ended]
      obtain ⟨none, allowed⟩ := ih persistent rest
      constructor
      · change List.filterMap Entry.record? (entry :: tail) = []
        rw [List.filterMap_cons, noRecord]
        exact none
      · intro item present
        rcases List.mem_cons.mp present with rfl | later
        · exact link
        · exact allowed item later

variable [DecidableEq Payload] [PayloadSize Payload]

theorem committed_last_link_valid {g : Genesis} {s : System Payload}
    {history : List (Entry Payload)} {link : Link} (reached : Reachable g s)
    (committed : Committed g s (history ++ [.link link])) : ValidNext g history link := by
  have checked := (committed_valid reached committed).checked
  rw [valid_suffix_concat g [] history [Entry.link link]] at checked
  have last := (Bool.and_eq_true_iff.mp checked).2
  rw [List.nil_append] at last
  exact of_decide_eq_true (Bool.and_eq_true_iff.mp last).1

/-- KL17a. Once the history contains the End, only Seal and Reconfigure
links can extend it, with the original record count. -/
theorem end_terminal {g : Genesis} {s : System Payload}
    {history tail : List (Entry Payload)} {epoch size : Nat} (reached : Reachable g s)
    (committed : Committed g s ((history ++ [.link (.end_ epoch size)]) ++ tail)) :
    (records ((history ++ [.link (.end_ epoch size)]) ++ tail)).length = size ∧
      ∀ entry ∈ tail, EntryAllowedAfterEnd entry := by
  have checked := (committed_valid reached committed).checked
  have splitEnd := valid_suffix_concat g [] (history ++ [Entry.link (Link.end_ epoch size)]) tail
  rw [splitEnd] at checked
  have validTail := (Bool.and_eq_true_iff.mp checked).2
  rw [List.nil_append] at validTail
  have allowed := committed_last_link_valid reached
    (committed.prefix (List.prefix_append (history ++ [.link (.end_ epoch size)]) tail))
  have atEnd : size = (records history).length := allowed.1
  have lastEnd : endSize (links (history ++ [.link (.end_ epoch size)])) = some size := by
    have old : endSize (links history) = none := allowed.2.2
    rw [links_append, endSize_append, old]
    rfl
  obtain ⟨noRecords, onlyLinks⟩ := suffix_after_end lastEnd validTail
  have terminalRecord : records ([.link (.end_ epoch size)] : List (Entry Payload)) = [] := rfl
  refine ⟨?_, onlyLinks⟩
  simp only [records_append, terminalRecord, noRecords, List.append_nil]
  exact atEnd.symm

theorem committed_end_head {g : Genesis} {s : System Payload} {history : List (Entry Payload)}
    (reached : Reachable g s) (committed : Committed g s history) {size : Lsn}
    (ended : endSize (links history) = some size) : (records history).length = size := by
  obtain ⟨marker, present, picked⟩ := List.exists_of_findSome?_eq_some ended
  cases marker with
  | «seal» | reconfigure => contradiction
  | end_ epoch head =>
      have exactSize : head = size := Option.some.inj picked
      subst head
      obtain ⟨entry, found, selected⟩ := List.mem_filterMap.mp present
      cases entry with
      | record => contradiction
      | link marker =>
          have exactLink : marker = .end_ epoch size := Option.some.inj selected
          subst marker
          obtain ⟨basis, tail, arranged⟩ := List.append_of_mem found
          have shape : history = (basis ++ [Entry.link (.end_ epoch size)]) ++ tail := by
            simpa only [List.append_assoc, List.singleton_append] using arranged
          rw [shape] at committed ⊢
          exact (end_terminal reached committed).1

end Logkeeper.Kernel.System
namespace Logkeeper.Kernel.Keeper

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

def lifeEnd (life : Life Payload) : Option Lsn :=
  match life with
  | .live state => committedEnd state
  | .departed chain => endSize (chain.links.take chain.committedLinks)
  | _ => none

theorem ended_reply_origin (life : Life Payload) (request : KRequest Payload)
    (ctx : Ctx) (size : Lsn)
    (observed : (step life request ctx).2.1 = .ended size) :
    lifeEnd life = some size := by
  cases life <;> cases request <;>
    simp only [step, stepWithGuard, join, accept, promise, fetch, trim, observe, discard,
      guardRefusal, reply, lifeEnd] at observed ⊢ <;>
    try contradiction
  all_goals
    repeat' first
    | solve | contradiction | exact observed
    | split at observed
    | simp only [Option.elim] at observed
  all_goals
    simp_all

end Logkeeper.Kernel.Keeper
namespace Logkeeper.Kernel.System

open Keeper

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def DeparturesSound (g : Genesis) (s : System Payload) : Prop :=
  ∀ keeper chain, s.images keeper = .departed chain →
    ∃ history, Committed g s history ∧ links history = chain.links.take chain.committedLinks

private theorem published_before_departure {g : Genesis} {s : System Payload} {m : Message Payload}
    {chain : DepartedChain} (reached : Reachable g s) (prior : DeparturesSound g s)
    (departure : (Delivery.step m (s.images m.context.keeper)).after = .departed chain) :
    ∃ history, Committed g s history ∧ links history = chain.links.take chain.committedLinks := by
  change (Keeper.step (s.images m.context.keeper) m.request m.context).1 = .departed chain at departure
  cases was : s.images m.context.keeper with
  | gone =>
      rw [was, Keeper.step_gone] at departure
      contradiction
  | absent =>
      rw [was] at departure
      rcases Keeper.step_absent m.request m.context with stayed | ⟨_, joined, _⟩
      · rw [stayed] at departure
        contradiction
      · rw [joined] at departure
        contradiction
  | departed past =>
      rw [was, Keeper.step_departed] at departure
      have same := Life.departed.inj departure
      subst past
      exact prior _ _ was
  | live before =>
      rw [was] at departure
      have actual := Keeper.step_changes before m.request m.context
      rw [departure] at actual
      generalize m.request = request at actual
      cases actual with
      | discard =>
          have committed := keeper_cut_committed (member := m.context.member) reached was
          have prefixCut := links_prefix (List.take_prefix before.cut before.log)
          exact ⟨committedLog before, committed, List.prefix_iff_eq_take.mp prefixCut⟩

private theorem reached_departures {g : Genesis} {s : System Payload} (reached : Reachable g s) :
    DeparturesSound g s := by
  obtain ⟨formed, trail⟩ := reached
  induction trail with
  | refl => intro keeper chain departure; contradiction
  | next previous edge ih =>
      rename_i before after
      intro keeper chain departure
      have carry (earlier : ∃ history, Committed g before history ∧
          links history = chain.links.take chain.committedLinks) :
          ∃ history, Committed g after history ∧
            links history = chain.links.take chain.committedLinks := by
        obtain ⟨history, chosen, exactChain⟩ := earlier
        exact ⟨history, committed_stable chosen (.next (.refl before) edge), exactChain⟩
      cases edge with
      | deliver message pending =>
          by_cases same : keeper = message.context.keeper
          · subst keeper
            exact carry (published_before_departure ⟨formed, previous⟩ ih
              (by simpa [System.deliver, System.replace] using departure))
          · exact carry (ih keeper chain (by simpa [System.deliver, System.replace, same] using departure))
      | lose member =>
          by_cases same : keeper = member.keeper
          · simp [lose, replace, same] at departure
          · exact carry (ih keeper chain (by simpa [lose, replace, same] using departure))
      | wipe retired =>
          by_cases same : keeper = retired
          · simp [wipe, same] at departure
          · exact carry (ih keeper chain (by simpa [wipe, same] using departure))
      | _ => exact carry (ih keeper chain departure)

/-- KL17b. A definite Ended reply is backed by an End in a committed cut. -/
theorem ended_reply_definite {g : Genesis} {s : System Payload} {delivery : Delivery Payload} {z : Lsn}
    (reached : Reachable g s) (recorded : delivery ∈ s.delivered)
    (answered : delivery.answer = .ended z) :
    ∃ committed, Committed g s committed ∧ endSize (links committed) = some z := by
  obtain ⟨formed, trail⟩ := reached
  induction trail with
  | refl => exact False.elim (List.not_mem_nil recorded)
  | next previous edge ih =>
      rename_i before after
      have carry (prior : ∃ committed, Committed g before committed ∧ endSize (links committed) = some z) :
          ∃ committed, Committed g after committed ∧ endSize (links committed) = some z := by
        obtain ⟨h, committed, ended⟩ := prior
        exact ⟨h, committed_stable committed (.next (.refl before) edge), ended⟩
      cases edge with
      | deliver message pending =>
          rcases List.mem_cons.mp recorded with rfl | earlier
          · have origin := ended_reply_origin (before.images message.context.keeper)
                message.request message.context z answered
            have prev : Reachable g before := ⟨formed, previous⟩
            cases live : before.images message.context.keeper with
            | live state =>
                rw [live] at origin
                exact carry ⟨_, keeper_cut_committed (member := message.context.member) prev live, origin⟩
            | departed chain =>
                rw [live] at origin
                obtain ⟨history, committed, named⟩ := reached_departures prev _ _ live
                exact carry ⟨history, committed, by simpa [named, lifeEnd] using origin⟩
            | gone | absent =>
                rw [live] at origin
                contradiction
          · exact carry (ih earlier)
      | _ => exact carry (ih recorded)

end Logkeeper.Kernel.System
namespace Logkeeper.Kernel.System

open Keeper

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def RetainedCut (history : List (Entry Payload)) (floor : Lsn) : Life Payload → Prop
  | .absent => False
  | .live image => history <+: committedLog image ∧ floor ≤ image.floor
  | _ => True

private theorem deliver_retains_cut {g : Genesis} {s : System Payload}
    (reached : Reachable g s) (message : Message Payload) {history : List (Entry Payload)} {floor : Lsn}
    (prior : RetainedCut history floor (s.images message.context.keeper)) :
    RetainedCut history floor ((s.deliver message).images message.context.keeper) := by
  have ran : (s.deliver message).images message.context.keeper =
      (Keeper.step (s.images message.context.keeper) message.request message.context).1 := by
    simp [System.deliver, System.replace, Delivery.step]
  rw [ran]
  cases before : s.images message.context.keeper with
  | absent =>
      rw [before] at prior
      exact False.elim prior
  | gone => simp [Keeper.step_gone, RetainedCut]
  | departed chain => simp [Keeper.step_departed, RetainedCut]
  | live image =>
      rw [before] at prior
      have validImage := reach_copies_agree reached message.context.keeper
      rw [before] at validImage
      have changed := Keeper.step_changes image message.request message.context
      generalize result : (Keeper.step (.live image) message.request message.context).1 = live
        at changed ⊢
      cases live with
      | absent =>
          generalize message.request = request at changed
          cases changed
      | gone | departed => trivial
      | live after =>
          have ⟨stable, advance, _⟩ := Keeper.committed_stable changed validImage.cutFits
          have prefixAfter : committedLog image <+: committedLog after := by
            rw [← stable]
            exact List.take_prefix_take_left advance
          have floorAfter : image.floor ≤ after.floor := by
            generalize message.request = request at changed
            cases changed <;> first | exact Nat.le_refl _ | exact Nat.le_max_left _ _
          exact ⟨prior.1.trans prefixAfter, Nat.le_trans prior.2 floorAfter⟩

/-- A keeper that can still answer retains its committed cut and passes its
previous floor after any execution suffix. -/
theorem live_cut_floor_persists {g : Genesis} {s t : System Payload} {keeper : KeeperId}
    {old current : Sigma Payload} (reached : Reachable g s) (steps : Steps g s t)
    (earlier : s.images keeper = .live old) (later : t.images keeper = .live current) :
    committedLog old <+: committedLog current ∧ old.floor ≤ current.floor := by
  have retained : RetainedCut (committedLog old) old.floor (t.images keeper) := by
    clear later
    induction steps with
    | refl => rw [earlier]; exact ⟨List.prefix_rfl, Nat.le_refl _⟩
    | next previous edge prior =>
        have current : Reachable g _ := ⟨reached.1, reached.2.append previous⟩
        cases edge with
        | deliver message pending =>
            by_cases same : keeper = message.context.keeper
            · subst keeper
              exact deliver_retains_cut current message prior
            · simpa [System.deliver, System.replace, same] using prior
        | lose member =>
            by_cases same : keeper = member.keeper
            · simp [lose, replace, same, RetainedCut]
            · simpa [lose, replace, same] using prior
        | wipe retired =>
            by_cases same : keeper = retired
            · simp [wipe, same, RetainedCut]
            · simpa [wipe, same] using prior
        | _ => exact prior
  simpa only [later, RetainedCut] using retained

theorem live_cut_persists {g : Genesis} {s t : System Payload} {keeper : KeeperId}
    {old current : Sigma Payload} (reached : Reachable g s) (steps : Steps g s t)
    (earlier : s.images keeper = .live old) (later : t.images keeper = .live current) :
    committedLog old <+: committedLog current :=
  (live_cut_floor_persists reached steps earlier later).1

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel.Keeper

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

theorem fenced_reply_origin (life : Life Payload) (request : KRequest Payload)
    (ctx : Ctx) (q : Ballot) (replyOnWire : (step life request ctx).2.1 = .fenced (some q)) :
    ∃ state, life = .live state ∧ state.promised = some q := by
  cases life <;> cases request <;>
    simp only [step, stepWithGuard, join, accept, promise, fetch, trim, observe, discard,
      guardRefusal, reply] at replyOnWire <;> try contradiction
  all_goals
    repeat' first
    | solve | contradiction | exact ⟨_, rfl, KReply.fenced.inj replyOnWire⟩
    | split at replyOnWire
    | simp only [Option.elim] at replyOnWire

end Logkeeper.Kernel.Keeper

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Every delivered reply has a definite point in the same execution. This
also captures a durable reply received after that keeper lost the stream. -/
theorem delivery_origin {g : Genesis} {s : System Payload} {d : Delivery Payload}
    (reached : Reachable g s) (recorded : d ∈ s.delivered) :
    ∃ before, Reachable g before ∧ d.message ∈ before.net ∧
      d = Delivery.step d.message (before.images d.message.context.keeper) ∧
      Steps g (before.deliver d.message) s := by
  obtain ⟨formed, trail⟩ := reached
  induction trail with
  | refl => exact False.elim (List.not_mem_nil recorded)
  | next earlier edge ih =>
      rename_i before after
      have advance (source : ∃ start, Reachable g start ∧ d.message ∈ start.net ∧
          d = Delivery.step d.message (start.images d.message.context.keeper) ∧
          Steps g (start.deliver d.message) before) :
          ∃ start, Reachable g start ∧ d.message ∈ start.net ∧
            d = Delivery.step d.message (start.images d.message.context.keeper) ∧
            Steps g (start.deliver d.message) after := by
        obtain ⟨start, reachable, pending, exactReply, suffix⟩ := source
        exact ⟨start, reachable, pending, exactReply, .next suffix edge⟩
      cases edge with
      | deliver message pending =>
          rcases List.mem_cons.mp recorded with rfl | earlierReply
          · exact ⟨before, ⟨formed, earlier⟩, pending, rfl, .refl _⟩
          · exact advance (ih earlierReply)
      | _ => exact advance (ih recorded)

/-- A durable competing Writer grant witnesses the request or genesis
quiet interval at the keeper that issued the reply. -/
theorem competing_writer_delivery_requires_idle {g : Genesis} {s : System Payload} {d : Delivery Payload}
    (reached : Reachable g s) (recorded : d ∈ s.delivered) {state : Sigma Payload} {b old : Ballot}
    (live : d.before = .live state) (prior : state.promised = some old) (competing : old ≠ b)
    (writer : b.tenure = .writer) {ms : Nat} (requested : d.message.request = .promise b (.quiet ms))
    {synced : Option Ballot} {len cut floor : Nat} (granted : d.answer = .promised synced len cut floor) :
    ms ≤ d.message.context.idleMs ∨ state.params.quietMs ≤ d.message.context.idleMs := by
  obtain ⟨before, _, _, delivered, _⟩ := delivery_origin reached recorded
  have observedBefore : d.before = before.images d.message.context.keeper := congrArg Delivery.before delivered
  have observedReply : d.answer = (Keeper.step (before.images d.message.context.keeper)
      d.message.request d.message.context).2.1 := congrArg Delivery.answer delivered
  rw [← observedBefore, live, requested] at observedReply
  exact Keeper.competing_writer_promise_requires_idle state b old ms d.message.context prior competing writer
    (observedReply.symm.trans granted)

/-- A durable Writer Activity reply records the full guard interval and no
keeper or activity update. Only a competing Promise can produce it. -/
theorem writer_active_delivery {g : Genesis} {s : System Payload} {d : Delivery Payload}
    (reached : Reachable g s) (recorded : d ∈ s.delivered) {b : Ballot} {ms reported : Nat}
    (writer : b.tenure = .writer) (sent : d.message.request = .promise b (.quiet ms))
    (answered : d.answer = .active reported) :
    reported = ms ∧ d.message.context.idleMs < ms ∧ d.after = d.before ∧ d.activity = false := by
  obtain ⟨before, _, _, delivered, _⟩ := delivery_origin reached recorded
  let life := before.images d.message.context.keeper
  have ran : d = Delivery.step d.message life := delivered
  have active : (Keeper.step life (.promise b (.quiet ms)) d.message.context).2.1 = .active reported := by
    rw [← sent]
    exact (congrArg Delivery.answer ran).symm.trans answered
  cases live : life with
  | absent | gone | departed => simp [live, Keeper.step, Keeper.stepWithGuard, Keeper.reply] at active
  | live image =>
      rw [live] at active
      obtain ⟨quiet, _, _, _, _, idle, _, kept, inactive⟩ :=
        (Keeper.writer_promise_active_iff image b ms d.message.context writer).mp active
      refine ⟨quiet, idle, ?_, ?_⟩
      · have result : d.after = (Keeper.step life d.message.request d.message.context).1 :=
          congrArg Delivery.after ran
        rw [result, congrArg Delivery.before ran, live, sent]
        exact kept
      · have result : d.activity = (Keeper.step life d.message.request d.message.context).2.2 :=
          congrArg Delivery.activity ran
        rwa [result, live, sent]

/-- KL10, kernel origin. The promise existed at the replying keeper at
delivery, even if that keeper is now gone or has since promised again. -/
theorem fenced_reply_promised {g : Genesis} {s : System Payload} {d : Delivery Payload} {q : Ballot}
    (reached : Reachable g s) (recorded : d ∈ s.delivered) (fenced : d.answer = .fenced (some q)) :
    ∃ (before : System Payload) (state : Sigma Payload),
      Reachable g before ∧ before.images d.message.context.keeper = .live state ∧
      state.promised = some q := by
  obtain ⟨before, source, _, reply, _⟩ := delivery_origin reached recorded
  have observed : (Keeper.step (before.images d.message.context.keeper) d.message.request
      d.message.context).2.1 = .fenced (some q) := by
    change (Delivery.step d.message (before.images d.message.context.keeper)).answer = _
    rw [← reply]
    exact fenced
  obtain ⟨state, alive, promised⟩ := Keeper.fenced_reply_origin _ _ _ _ observed
  exact ⟨before, state, source, alive, promised⟩

theorem Steps.retired_stable {g : Genesis} {s t : System Payload}
    (steps : Steps g s t) {keeper : KeeperId} (retired : s.retired keeper) :
    t.retired keeper := by
  induction steps with
  | refl => exact retired
  | next _ edge earlier =>
      cases edge with
      | wipe _ => exact Or.inr earlier
      | _ => exact earlier

/-- A wiped physical identity remains unable to host the same genesis.
Any previously committed history still belongs to the same prefix chain. -/
theorem id_not_reused {g : Genesis} {s t : System Payload} {keeper : KeeperId}
    (reached : Reachable g s) (later : Steps g (s.wipe keeper) t)
    {past future : List (Entry Payload)} (old : Committed g s past) (new : Committed g t future) :
    t.images keeper = .gone ∧ (past <+: future ∨ future <+: past) := by
  have wiped : Steps g s (s.wipe keeper) := .next (.refl _) (.wipe keeper)
  have run := wiped.append later
  have reachedLater : Reachable g t := ⟨reached.1, reached.2.append run⟩
  have retired : t.retired keeper :=
    later.retired_stable (by simp [wipe])
  exact ⟨retired_keeper_gone (member := ⟨keeper, 0⟩) reachedLater retired,
    one_history reachedLater (committed_stable old run) new⟩

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel.Keeper

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

theorem accepted_length {s : Sigma Payload} {b : Ballot} {start cut floor len : Nat}
    {entries : List (Entry Payload)} {plan : AcceptPlan Payload} {ctx : Ctx}
    (planned : planAccept s b start entries = some plan)
    (accepted : (step (.live s) (.accept b start entries cut floor) ctx).2.1 = .accepted len) :
    len = plan.log.length := by
  simp only [step, stepWithGuard, accept, planned, reply] at accepted
  repeat' first
  | contradiction
  | solve | exact (KReply.accepted.inj accepted).symm
  | split at accepted
  | simp only [Option.elim] at accepted

omit [PayloadSize Payload] in
/-- An Accept planning success covers the end of the transmitted interval.
An idempotent retry may retain an even longer accepted log. -/
theorem plan_covers_range {image : Sigma Payload} {b : Ballot} {start : Nat}
    {entries : List (Entry Payload)} {plan : AcceptPlan Payload}
    (cutFits : image.cut ≤ image.log.length) (planned : planAccept image b start entries = some plan) :
    start + entries.length ≤ plan.log.length := by
  unfold planAccept at planned
  split at planned
  · dsimp only at planned
    split at planned
    · rename_i fits
      cases Option.some.inj planned
      simp only [AcceptPlan.log, List.length_append, List.length_drop]
      have begins := fits.1
      omega
    · contradiction
  · dsimp only at planned
    split at planned
    · rename_i fits
      have before := Nat.le_trans fits.1 cutFits
      cases Option.some.inj planned
      simp [AcceptPlan.log, Nat.min_eq_left before]
    · contradiction

end Logkeeper.Kernel.Keeper

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

theorem Steps.issued_extends {g : Genesis} {s t : System Payload}
    (steps : Steps g s t) (reached : Reachable g s) (b : Ballot) :
    s.issued b <+: t.issued b := by
  induction steps with
  | refl => exact List.prefix_rfl
  | next segment edge ih =>
      have prior : Reachable g _ := ⟨reached.1, reached.2.append segment⟩
      exact ih.trans (edge.issued_extends (issued_only_after_seal prior) b)

/-- Recover the exact durable range and publication bound from a matched
Accept reply. The receiver can use a delayed receipt after loss. -/
theorem accepted_delivery_receipt {g : Genesis} {s : System Payload} {d : Delivery Payload}
    {b : Ballot} {start cut floor len : Nat} {entries : List (Entry Payload)}
    (reached : Reachable g s) (recorded : d ∈ s.delivered)
    (sent : d.message.request = .accept b start entries cut floor)
    (received : d.answer = .accepted len) :
    ∃ image, d.after = .live image ∧ image.log <+: s.issued b ∧
      len = image.log.length ∧ min cut len ≤ image.cut ∧ start + entries.length ≤ len ∧
      floor ≤ image.floor := by
  obtain ⟨before, atDelivery, pending, computation, later⟩ := delivery_origin reached recorded
  have admitted := pending_admitted atDelivery d.message pending
  have response : (Delivery.step d.message (before.images d.message.context.keeper)).answer =
      .accepted len := computation ▸ received
  cases live : before.images d.message.context.keeper with
  | live prior =>
      have evidence := reach_copies_agree atDelivery d.message.context.keeper
      rw [live] at evidence
      obtain ⟨plan, installed, _, after, fromIssue, _⟩ :=
        delivery_payload_anchors admitted live sent response evidence
      have answered : (Keeper.step (.live prior) (.accept b start entries cut floor) d.message.context).2.1 =
          .accepted len := by
        simpa [Delivery.step, live, sent] using response
      let image := Keeper.install prior b plan cut floor
      have amount : len = image.log.length := Keeper.accepted_length installed answered
      have fullRun := (Steps.next (.refl before) (Next.deliver d.message pending)).append later
      exact ⟨image, computation.symm ▸ after, fromIssue.trans (fullRun.issued_extends atDelivery b),
        amount, by rw [amount]; exact Nat.le_max_right _ _,
        amount.symm ▸ Keeper.plan_covers_range evidence.cutFits installed, Nat.le_max_right _ _⟩
  | absent | gone | departed =>
      simp [Delivery.step, live, sent, Keeper.step, Keeper.stepWithGuard, Keeper.reply] at response

/-- A successful Accept supplies both bounds at the same durable delivery.
The receipt stays valid when the reply is processed after a later delivery or loss. -/
theorem accepted_delivery_publication {g : Genesis} {s : System Payload} {d : Delivery Payload}
    {b : Ballot} {start cut floor len : Nat} {entries : List (Entry Payload)}
    (reached : Reachable g s) (recorded : d ∈ s.delivered)
    (sent : d.message.request = .accept b start entries cut floor)
    (received : d.answer = .accepted len) :
    ∃ (published : System Payload) (image : Sigma Payload), Reachable g published ∧
      published.images d.message.context.keeper = .live image ∧
      min cut len ≤ image.cut ∧ floor ≤ image.floor ∧ Steps g published s := by
  obtain ⟨image, stored, _, _, cutBound, _, floorBound⟩ :=
    accepted_delivery_receipt reached recorded sent received
  obtain ⟨before, atDelivery, pending, computation, later⟩ := delivery_origin reached recorded
  refine ⟨before.deliver d.message, image,
    ⟨atDelivery.1, .next atDelivery.2 (.deliver d.message pending)⟩, ?_, cutBound, floorBound, later⟩
  have exactAfter := (congrArg Delivery.after computation.symm).trans stored
  simpa [System.deliver, System.replace] using exactAfter

/-- The accepted wire range covers both bounds claimed by the publication. -/
def DeliveryPublishesAt (d : Delivery Payload) (keeper : KeeperId) (ballot : Ballot)
    (cut floor : Nat) : Prop :=
  d.message.context.keeper = keeper ∧
    ∃ start entries offeredCut offeredFloor len,
      d.message.request = .accept ballot start entries offeredCut offeredFloor ∧
      d.answer = .accepted len ∧ cut ≤ min offeredCut len ∧ floor ≤ offeredFloor

/-- The same majority certifies the cut and floor from its Accept receipts.
Use this after publishing a move to carry a previously observed floor. -/
theorem accept_publication_quorum {g : Genesis} {s : System Payload}
    (reached : Reachable g s) (ensemble : Ensemble) (ballot : Ballot) (cut floor : Nat)
    (confirmed : Quorum (members ensemble) (fun member =>
      ∃ d ∈ s.delivered, DeliveryPublishesAt d member.keeper ballot cut floor)) :
    Quorum (members ensemble) (fun member =>
      ∃ (published : System Payload) (image : Sigma Payload), Reachable g published ∧
        published.keepers member = .live image ∧
        cut ≤ image.cut ∧ floor ≤ image.floor ∧ Steps g published s) := by
  apply confirmed.mono
  intro member _ response
  obtain ⟨d, recorded, route, start, entries, offeredCut, offeredFloor, len, sent, received, covers, carries⟩ :=
    response
  obtain ⟨published, image, earlier, alive, cutBound, floorBound, later⟩ :=
    accepted_delivery_publication reached recorded sent received
  change published.images d.message.context.keeper = .live image at alive
  rw [route] at alive
  exact ⟨published, image, earlier, alive, Nat.le_trans covers cutBound, Nat.le_trans carries floorBound, later⟩

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel

set_option warningAsError true

theorem entry_count {Payload : Type} (history : List (Entry Payload)) :
    (records history).length + (links history).length = history.length := by
  induction history with
  | nil => rfl
  | cons entry rest count =>
      cases entry <;>
        simp only [links, records, List.filterMap_cons, Entry.record?, Entry.link?, List.length_cons] at count ⊢ <;>
        omega

namespace System

variable {Payload : Type}

private def linkInCut (cut : Nat) (positioned : Link × Nat) : Bool :=
  decide (positioned.1.at + positioned.2 < cut)

private theorem ValidHistory.position_bound {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) :
    ∀ positioned ∈ (links history).zipIdx, positioned.1.at + positioned.2 < history.length := by
  induction valid with
  | empty => intro positioned found; exact False.elim (List.not_mem_nil found)
  | @append history entry earlier admitted bound =>
      intro positioned found
      cases entry with
      | record payload =>
          have sameLinks : links (history ++ [.record payload]) = links history := by
            rw [links_append]
            exact List.append_nil _
          rw [sameLinks] at found
          have previous := bound positioned found
          simp only [List.length_append, List.length_cons, List.length_nil]
          omega
      | link link =>
          have exactPosition : link.at = (records history).length := (of_decide_eq_true admitted).1
          have atTail : links (history ++ [.link link]) = links history ++ [link] := links_append _ _
          rw [atTail, List.zipIdx_append] at found
          rcases List.mem_append.mp found with before | last
          · have previous := bound positioned before
            simp only [List.length_append, List.length_cons, List.length_nil]
            omega
          · have same : positioned = (link, (links history).length) := List.mem_singleton.mp (by simpa only [List.zipIdx_singleton, Nat.zero_add] using last)
            rw [same, exactPosition, entry_count]
            simp

theorem ValidHistory.last_link_fits {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) :
    ((links history).getLast?.map (fun link => link.at + (links history).length)).getD 0 ≤ history.length := by
  cases last : (links history).getLast? with
  | none => exact Nat.zero_le _
  | some link =>
      have nonempty : 0 < (links history).length :=
        List.length_pos_iff.mpr (List.ne_nil_of_mem (List.mem_of_getLast? last))
      have tail : ((links history).zipIdx).getLast? = some (link, (links history).length - 1) := by
        simp [List.getLast?_zipIdx, last]
      have fits := valid.position_bound _ (List.mem_of_getLast? tail)
      change link.at + ((links history).length - 1) < history.length at fits
      change link.at + (links history).length ≤ history.length
      omega

private theorem takeWhile_all {Item : Type} (items : List Item) (keep : Item → Bool)
    (accepted : items.all keep = true) : items.takeWhile keep = items := by
  induction items with
  | nil => rfl
  | cons item rest ih =>
      have every := Bool.and_eq_true_iff.mp accepted
      simp only [List.takeWhile_cons, every.1, ite_true, ih every.2]

/-- An observation reconstructs the committed links using the cut, the
record count on each link, and its index in the link chain. -/
theorem ValidHistory.links_at_cut {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) (cut : Nat) :
    ((links history).zipIdx.takeWhile (linkInCut cut)).map Prod.fst = links (history.take cut) := by
  induction valid with
  | empty => simp [links]
  | @append history entry earlier admitted prior =>
      by_cases within : cut ≤ history.length
      · rw [List.take_append_of_le_length within, ← prior]
        cases entry with
        | record payload =>
            have same : links (history ++ [.record payload]) = links history := by
              rw [links_append]
              exact List.append_nil _
            rw [same]
        | link link =>
            have pos : link.at = (records history).length := (of_decide_eq_true admitted).1
            have atTail : links (history ++ [.link link]) = links history ++ [link] := links_append _ _
            have beyond : linkInCut cut (link, (links history).length) = false := by
              apply decide_eq_false
              change ¬ link.at + (links history).length < cut
              rw [pos, entry_count]
              omega
            rw [atTail, List.zipIdx_append, List.takeWhile_append]
            split
            · rename_i allEarlier
              have kept : (links history).zipIdx.takeWhile (linkInCut cut) = (links history).zipIdx :=
                (List.takeWhile_prefix (linkInCut cut)).eq_of_length allEarlier
              simp only [List.zipIdx_singleton, Nat.zero_add, List.takeWhile_cons, beyond,
                Bool.false_eq_true, ite_false, List.append_nil, kept]
            · rfl
      · have complete : (history ++ [entry]).length ≤ cut := by simp; omega
        rw [List.take_of_length_le complete]
        have allWithin :
            ((links (history ++ [entry])).zipIdx).all (linkInCut cut) = true := by
          apply List.all_eq_true.mpr
          intro positioned member
          apply decide_eq_true
          exact Nat.lt_of_lt_of_le ((ValidHistory.append earlier admitted).position_bound _ member)
            complete
        rw [takeWhile_all _ _ allWithin]
        exact List.zipIdx_map_fst _ _

end System
end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- The selected read page is the requested slice of one committed image.
The page source matches the physical keeper from the read-only scan. -/
theorem read_committed {g : Genesis} {s : System Payload}
    (reached : Reachable g s) (ensemble : Ensemble) (replies : KeeperId → Option (List Payload))
    (valid : List Payload → Bool) (start maxEntries : Nat) (keeper : KeeperId) (page : List Payload)
    (selected : Observe.selectPage ensemble replies valid = some (keeper, page))
    (origin : ∀ keeper page, replies keeper = some page → valid page = true →
      ∃ image, s.images keeper = .live image ∧
        page = ((records (Keeper.committedLog image)).drop start).take maxEntries) :
    ∃ history, Committed g s history ∧ page = ((records history).drop start).take maxEntries := by
  obtain ⟨_, returned, verified⟩ := Observe.read_source ensemble replies valid keeper page selected
  obtain ⟨image, alive, exactPage⟩ := origin keeper page returned verified
  exact ⟨Keeper.committedLog image, keeper_cut_committed (member := ⟨keeper, 0⟩) reached alive, exactPage⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

def observeSnapshot (image : Sigma Payload) (afterLink : Nat) : Observe.Sample :=
  ⟨image.log.length, image.cut, image.floor, image.promised, image.synced,
    (Keeper.committedEnd image).isSome, Keeper.retainedBytes (Keeper.committedLog image) image.floor,
    (links image.log).drop afterLink⟩

theorem observe_snapshots_monotone {g : Genesis} {s t : System Payload} {keeper : KeeperId}
    {old current : Sigma Payload} (reached : Reachable g s) (steps : Steps g s t)
    (earlier : s.images keeper = .live old) (later : t.images keeper = .live current)
    (oldCursor newCursor : Nat) :
    (observeSnapshot old oldCursor).cut ≤ (observeSnapshot current newCursor).cut ∧
    (observeSnapshot old oldCursor).floor ≤ (observeSnapshot current newCursor).floor := by
  obtain ⟨published, floor⟩ := live_cut_floor_persists reached steps earlier later
  have oldFits := reach_copies_agree reached keeper
  have currentFits := reach_copies_agree (show Reachable g t from ⟨reached.1, reached.2.append steps⟩) keeper
  rw [earlier] at oldFits
  rw [later] at currentFits
  have cut : old.cut ≤ current.cut := by
    simpa [Keeper.committedLog, Nat.min_eq_left oldFits.cutFits, Nat.min_eq_left currentFits.cutFits]
      using published.length_le
  exact ⟨cut, floor⟩

theorem atomic_observe_sample_with_idle (life : Life Payload) (caller : Option Ballot) (afterLink : Nat)
    (ctx : Ctx) (sample : Observe.Sample) {idle : Nat}
    (answer : (Keeper.step life (.observe caller afterLink) ctx).2.1 = sample.onWire idle) :
    ∃ image, life = .live image ∧ sample = observeSnapshot image afterLink ∧ idle = ctx.idleMs := by
  cases life with
  | live image =>
      cases sample
      simp only [Keeper.step, Keeper.stepWithGuard, Keeper.observe, Observe.Sample.onWire,
        KReply.observed.injEq] at answer
      rcases answer with ⟨len, cut, floor, promised, synced, ended, retained, exactIdle, exactLinks⟩
      refine ⟨image, rfl, ?_, exactIdle.symm⟩
      simp only [observeSnapshot, Observe.Sample.mk.injEq]
      exact ⟨len.symm, cut.symm, floor.symm, promised.symm, synced.symm, ended.symm,
        retained.symm, exactLinks.symm⟩
  | absent | gone | departed => cases sample <;> contradiction

theorem atomic_observe_sample (life : Life Payload) (caller : Option Ballot) (afterLink : Nat)
    (ctx : Ctx) (sample : Observe.Sample)
    (answer : (Keeper.step life (.observe caller afterLink) ctx).2.1 = sample.onWire ctx.idleMs) :
    ∃ image, life = .live image ∧ sample = observeSnapshot image afterLink := by
  obtain ⟨image, live, snapshot, _⟩ := atomic_observe_sample_with_idle life caller afterLink ctx sample answer
  exact ⟨image, live, snapshot⟩

/-- The on-wire idle field is the value supplied to the actual keeper step. -/
theorem observed_receipt_uses_context_idle {g : Genesis} {s : System Payload} {d : Delivery Payload} {afterLink : Nat}
    (reached : Reachable g s) (recorded : d ∈ s.delivered) (caller : Option Ballot)
    (sent : d.message.request = .observe caller afterLink) (sample : Observe.Sample) {idle : Nat}
    (answer : d.answer = sample.onWire idle) : d.answer = sample.onWire d.message.context.idleMs := by
  obtain ⟨before, _, _, actual, _⟩ := delivery_origin reached recorded
  have observed : (Keeper.step (before.images d.message.context.keeper) d.message.request d.message.context).2.1 =
      sample.onWire idle := by
    change (Delivery.step d.message (before.images d.message.context.keeper)).answer = _
    rw [← actual]
    exact answer
  rw [sent] at observed
  obtain ⟨_, _, _, exactIdle⟩ := atomic_observe_sample_with_idle _ caller afterLink _ sample observed
  rwa [exactIdle] at answer

/-- The scan uses fields from one actual Observe delivery. Keepers can lose
the returned image while the response is in transit. -/
theorem observed_receipt {g : Genesis} {s : System Payload} {d : Delivery Payload} {afterLink : Nat}
    (reached : Reachable g s) (recorded : d ∈ s.delivered) (caller : Option Ballot)
    (sent : d.message.request = .observe caller afterLink) (sample : Observe.Sample)
    (answer : d.answer = sample.onWire d.message.context.idleMs) :
    ∃ (before : System Payload) (image : Sigma Payload),
      Reachable g before ∧ before.images d.message.context.keeper = .live image ∧
        sample = observeSnapshot image afterLink ∧
        Steps g (before.deliver d.message) s := by
  obtain ⟨before, atDelivery, _, actual, later⟩ := delivery_origin reached recorded
  have observed : (Keeper.step (before.images d.message.context.keeper) d.message.request
      d.message.context).2.1 = sample.onWire d.message.context.idleMs := by
    change (Delivery.step d.message (before.images d.message.context.keeper)).answer = _
    rw [← actual]
    exact answer
  rw [sent] at observed
  obtain ⟨image, live, snapshot⟩ := atomic_observe_sample _ caller afterLink _ sample observed
  exact ⟨before, image, atDelivery, live, snapshot, later⟩

omit [DecidableEq Payload] in
private theorem reconstruct_cut_chain {g : Genesis} {image : Sigma Payload} {known : List (Entry Payload)}
    (validImage : ValidHistory g image.log) (validKnown : ValidHistory g known)
    (fits : image.cut ≤ image.log.length)
    (comparable : known <+: Keeper.committedLog image ∨ Keeper.committedLog image <+: known) :
    Observe.committedChain (links known) (observeSnapshot image (links known).length) =
      links (Keeper.committedLog image) := by
  let c := Keeper.committedLog image
  let suffix := (links image.log).drop (links known).length
  have cLength : c.length = image.cut := by simp [c, Keeper.committedLog, Nat.min_eq_left fits]
  change (((links known ++ suffix).zipIdx.takeWhile (fun link => decide (link.1.at + link.2 < image.cut))).map
    Prod.fst) = links c
  by_cases within : (links known).length ≤ (links c).length
  · have agreed : links known <+: links c := by
      rcases comparable with first | second
      · exact links_prefix first
      · have shared := links_prefix second
        exact (shared.eq_of_length (Nat.le_antisymm shared.length_le within)).symm ▸ List.prefix_rfl
    have accepted := agreed.trans (links_prefix (List.take_prefix image.cut image.log))
    change links known <+: links image.log at accepted
    have exactLinks := List.prefix_iff_eq_take.mp accepted
    have full : links known ++ suffix = links image.log :=
      (congrArg (· ++ suffix) exactLinks).trans (List.take_append_drop _ _)
    rw [full]
    exact validImage.links_at_cut image.cut
  · have shared : c <+: known := by
      rcases comparable with tooShort | longEnough
      · exact False.elim (within (links_prefix tooShort).length_le)
      · exact longEnough
    have readKnown := validKnown.links_at_cut image.cut
    rw [← cLength, ← List.prefix_iff_eq_take.mp shared] at readKnown
    have less : ((links known).zipIdx.takeWhile (fun link =>
        decide (link.1.at + link.2 < image.cut))).length < (links known).length := by
      have count := congrArg List.length readKnown
      simp only [List.length_map, cLength] at count
      change ((links known).zipIdx.takeWhile (System.linkInCut image.cut)).length < (links known).length
      rw [count]
      exact Nat.lt_of_not_ge within
    rw [List.zipIdx_append, List.takeWhile_append]
    rw [← cLength]
    split
    · rename_i all
      have impossible : ((links known).zipIdx.takeWhile (fun link =>
          decide (link.1.at + link.2 < image.cut))).length = (links known).length := by
        simpa only [cLength, List.length_zipIdx] using all
      exact False.elim (Nat.ne_of_lt less impossible)
    · exact readKnown

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def ObservedFrom (s : System Payload) (known : List Link) (keeper : KeeperId)
    (sample : Observe.Sample) : Prop :=
  ∃ d ∈ s.delivered, d.message.context.keeper = keeper ∧
    (∃ caller, d.message.request = .observe caller known.length) ∧
    d.answer = sample.onWire d.message.context.idleMs

def latestSeal (history : List (Entry Payload)) : Option Link :=
  (links history).reverse.find? fun link => match link with
    | .seal .. => true
    | _ => false

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem latest_seal_shape {history : List (Entry Payload)} {link : Link}
    (selected : latestSeal history = some link) :
    ∃ epoch size proposal tenure, link = .seal epoch size proposal tenure := by
  have sealLink := List.find?_some selected
  cases link with
  | «seal» epoch size proposal tenure => exact ⟨epoch, size, proposal, tenure, rfl⟩
  | reconfigure | end_ => contradiction

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem System.ValidHistory.latest_seal_epoch {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) : (latestSeal history).map Link.epoch = chainEpoch (links history) := by
  induction valid with
  | empty => rfl
  | @append history entry earlier admitted prior =>
      cases entry with
      | record payload =>
          have noLink : links (history ++ [Entry.record payload]) = links history := by
            rw [links_append]
            exact List.append_nil _
          simpa only [latestSeal, noLink] using prior
      | link marker =>
          have tail : chainEpoch (links (history ++ [Entry.link marker])) = some marker.epoch := by
            simp [chainEpoch, links, Entry.link?]
          rw [tail]
          cases marker with
          | «seal» => simp [latestSeal, links, Entry.link?, Link.epoch]
          | reconfigure epoch size slot incoming zone rosterAt =>
              have valid : ValidNext g history (.reconfigure epoch size slot incoming zone rosterAt) :=
                of_decide_eq_true admitted
              simpa [latestSeal, links_append, links, Entry.link?, Link.epoch] using prior.trans valid.2.1
          | end_ epoch size =>
              have valid : ValidNext g history (.end_ epoch size) := of_decide_eq_true admitted
              simpa [latestSeal, links_append, links, Entry.link?, Link.epoch] using prior.trans valid.2.1

def ViewMetadata (view : Observe.View) (history : List (Entry Payload)) (floor : Lsn) : Prop :=
  view.epoch = (latestSeal history).map Link.epoch ∧
    view.tenure = (latestSeal history).bind (fun link => match link with
      | .seal _ _ _ tenure => some tenure
      | _ => none) ∧
    view.ended = (endSize (links history)).isSome ∧
    view.retainedBytes = Keeper.retainedBytes history floor

theorem observe_snapshot_view {g : Genesis} {s before : System Payload}
    {known : List (Entry Payload)} {keeper : KeeperId} {image : Sigma Payload}
    (reached : Reachable g s) (knownCommitted : Committed g s known)
    (earlier : Reachable g before) (arrived : before.images keeper = .live image)
    (store : before.delivered ⊆ s.delivered) (caller : Option Ballot) (sample : Observe.Sample)
    (sampled : sample = observeSnapshot image (links known).length) :
    let history := Keeper.committedLog image
    let view := Observe.view (links known) caller sample
    Committed g s history ∧ view.cut = history.length ∧ view.head = (records history).length ∧
      view.floor = image.floor ∧ ViewMetadata view history image.floor ∧
      (view.mine = true → ∃ b, caller = some b ∧ image.promised = some b ∧ image.synced = some b ∧
        (latestSeal history).any (Link.isSeal b) = true) := by
  have installed := (reach_copies_valid earlier).1 keeper image arrived
  have fits := reach_copies_agree earlier keeper
  rw [arrived] at fits
  let history := Keeper.committedLog image
  obtain ⟨b, chosen⟩ := keeper_cut_committed (member := ⟨keeper, 0⟩) earlier arrived
  have original : Committed g s history := ⟨b, chosen_of_deliveries store chosen⟩
  have compared := one_history reached knownCommitted original
  have exactChain := reconstruct_cut_chain installed.2 (committed_valid reached knownCommitted)
    fits.cutFits compared
  have cut : history.length = image.cut := by
    simp [history, Keeper.committedLog, Nat.min_eq_left fits.cutFits]
  have count := entry_count history
  refine ⟨original, ?_, ?_, ?_, ?_, ?_⟩
  · rw [sampled]
    exact cut.symm
  · rw [sampled]
    change image.cut - (Observe.committedChain (links known)
      (observeSnapshot image (links known).length)).length = _
    rw [exactChain, ← cut, ← count]
    change (records history).length + (links history).length - (links history).length =
      (records history).length
    exact Nat.add_sub_cancel _ _
  · rw [sampled]
    rfl
  · rw [sampled]
    have last : (Observe.committedChain (links known) (observeSnapshot image (links known).length)).reverse.find?
        (fun link => match link with | .seal .. => true | _ => false) = latestSeal history := by
      rw [exactChain]
      rfl
    refine ⟨congrArg (Option.map Link.epoch) last, ?_, rfl, rfl⟩
    exact congrArg (fun (candidate : Option Link) => candidate.bind fun link => match link with
      | .seal _ _ _ tenure => some tenure
      | _ => none) last
  · rw [sampled]
    intro mine
    cases caller with
    | none => contradiction
    | some b =>
        refine ⟨b, rfl, ?_⟩
        simp only [Observe.view, Option.any_some, Bool.and_eq_true, beq_iff_eq,
          observeSnapshot] at mine
        have current := mine.2
        change ((Observe.committedChain (links known) (observeSnapshot image (links known).length)).reverse.find?
          (fun link => match link with | .seal .. => true | _ => false)).any (Link.isSeal b) = true at current
        rw [exactChain] at current
        exact ⟨mine.1.1, mine.1.2, current⟩

/-- A selected source has one committed cut from one real atomic sample,
including on a reader starting with a committed but stale known chain. -/
theorem observed_view_at_cut {g : Genesis} {s : System Payload} {known : List (Entry Payload)}
    (reached : Reachable g s) (knownCommitted : Committed g s known)
    (caller : Option Ballot) (keeper : KeeperId) (sample : Observe.Sample)
    (source : ObservedFrom s (links known) keeper sample) :
    let view := Observe.view (links known) caller sample
    ∃ (before : System Payload) (image : Sigma Payload) (history : List (Entry Payload)),
      Reachable g before ∧ before.images keeper = .live image ∧
      history = Keeper.committedLog image ∧ Committed g s history ∧
      view.cut = history.length ∧ view.head = (records history).length ∧
      view.floor = image.floor ∧ ViewMetadata view history image.floor ∧
      (view.mine = true → ∃ b, caller = some b ∧ image.promised = some b ∧ image.synced = some b ∧
        (latestSeal history).any (Link.isSeal b) = true) := by
  obtain ⟨d, recorded, route, ⟨requested, sent⟩, answered⟩ := source
  obtain ⟨before, image, earlier, arrived, sampled, retained⟩ :=
    observed_receipt reached recorded requested sent sample answered
  have store : before.delivered ⊆ s.delivered :=
    (List.subset_cons_self _ _).trans retained.deliveries_mono
  have exactView := observe_snapshot_view reached knownCommitted earlier arrived store caller sample sampled
  exact ⟨before, image, _, earlier, route ▸ arrived, rfl, exactView⟩

theorem acknowledged_committed_cut {g : Genesis} {s : System Payload} {known : List (Entry Payload)}
    (reached : Reachable g s) (knownCommitted : Committed g s known)
    {state : Observe.State} (knows : state.known = links known) (keeper : KeeperId) (view : Observe.View)
    (answered : Observe.acknowledged state = some (keeper, view))
    (receipts : ∀ keeper sample, Observe.samples state keeper = some sample →
      ObservedFrom s state.known keeper sample) :
    ∃ history, Committed g s history ∧ view.cut = history.length ∧
      view.head = (records history).length ∧ view.mine = false := by
  obtain ⟨sample, sampled, computed⟩ := Observe.acknowledged_origin state keeper view answered
  have source := receipts keeper sample sampled
  rw [knows] at source computed
  obtain ⟨_, _, history, _, _, _, committed, cut, head, _, _, _⟩ :=
    observed_view_at_cut reached knownCommitted none keeper sample source
  exact ⟨history, committed, computed ▸ cut, computed ▸ head, computed ▸ rfl⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem chosen_outgoing_quorum {g : Genesis} {s : System Payload}
    {b : Ballot} {basis : List (Entry Payload)} {next : Entry Payload}
    (chosen : Chosen g s b (basis ++ [next])) :
    Quorum (members (gov g basis basis.length)) (fun member => s.Holds b member (basis ++ [next])) := by
  generalize equation : basis ++ [next] = history at chosen
  cases chosen with
  | empty => simp at equation
  | @extend previous current tail entry prior ordered evidence =>
      have antecedent := congrArg List.dropLast equation
      simp only [List.dropLast_concat] at antecedent
      subst tail
      exact evidence _ (equation ▸ outgoing_voters g basis next)

/-- The reply set names every ensemble it finds by probing. Each usable lane
identifies a live image sampled during this call. -/
def DiscoverySamples (g : Genesis) (since : System Payload) (known : List (Entry Payload))
    (replies : List (List Link)) : Prop :=
  ∀ ensemble ∈ namedEnsembles g (links known) replies,
    Quorum (members ensemble) (fun member =>
      ∃ (found : System Payload) (image : Sigma Payload), Steps g since found ∧
        found.keepers member = .live image ∧
        (links image.log).drop (links known).length ∈ replies)

private theorem follow_chosen_configurations {g : Genesis} {since : System Payload}
    {known : List (Entry Payload)} {replies : List (List Link)}
    (reached : Reachable g since) (scanned : DiscoverySamples g since known replies)
    {basis : List (Entry Payload)} (bound : known <+: basis)
    (basisNamed : gov g basis basis.length ∈ namedEnsembles g (links known) replies)
    (tail : List (Entry Payload)) (committed : Committed g since (basis ++ tail)) :
    gov g (basis ++ tail) (basis ++ tail).length ∈ namedEnsembles g (links known) replies := by
  induction tail generalizing basis with
  | nil => simpa using basisNamed
  | cons entry rest ih =>
      let extended := basis ++ [entry]
      have extendedPrefix : extended <+: basis ++ entry :: rest := by
        rw [← List.singleton_append, ← List.append_assoc]
        exact List.prefix_append _ _
      obtain ⟨ballot, choice⟩ := committed.prefix extendedPrefix
      have quorum := chosen_outgoing_quorum choice
      obtain ⟨member, _, held, found, image, steps, alive, named⟩ :=
        quorum_overlap quorum (scanned _ basisNamed)
      have sampled : Reachable g found := ⟨reached.1, reached.2.append steps⟩
      have advanced := chosen_of_deliveries steps.deliveries_mono choice
      have historic : found.Holds ballot member extended := by
        obtain ⟨log, ⟨delivery, seen, vote⟩, included⟩ := held
        exact ⟨log, ⟨delivery, steps.deliveries_mono seen, vote⟩, included⟩
      have stored := surviving_voter_holds sampled advanced historic alive
      have knownPart := bound.trans (List.prefix_append basis [entry])
      have extendedNamed := gov_named (g := g) knownPart stored named
      simpa only [extended, List.append_assoc, List.singleton_append] using
        ih knownPart extendedNamed (by simpa only [extended, List.append_assoc, List.singleton_append] using committed)

/-- A reader starting with a committed chain can discover any configuration
already chosen at invocation. Intersect each surveyed quorum with the
outgoing quorum for the next chosen entry, using accepted links for discovery. -/
theorem observe_discovers_committed {g : Genesis} {since : System Payload}
    {known history : List (Entry Payload)} {replies : List (List Link)}
    (reached : Reachable g since) (committed : Committed g since history)
    (knownBound : known <+: history) (scanned : DiscoverySamples g since known replies) :
    gov g history history.length ∈ namedEnsembles g (links known) replies := by
  obtain ⟨tail, rfl⟩ := knownBound
  apply follow_chosen_configurations reached scanned List.prefix_rfl _ tail committed
  simp [gov, namedEnsembles]

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel.System

open Keeper DurableAcceptor

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Every ranked snapshot in a first-round election is from a strictly
earlier ballot. An identical resumed installation uses a different path. -/
theorem fresh_promise_snapshot_older {g : Genesis} {s : System Payload}
    {b vote : Ballot} {delivery : Delivery Payload} {image : Sigma Payload}
    (reached : Reachable g s) (fresh : s.seed b = none)
    (promise : s.PromisedCopy b delivery image) (synced : image.synced = some vote) :
    vote.epoch < b.epoch := by
  obtain ⟨recorded⟩ := reachable_acceptors reached
  let keeper := delivery.message.context.keeper
  have reply := recorded.replies b delivery image promise
  have snapshot : sigmaVote image = some ⟨vote, image.log⟩ := by simp [sigmaVote, synced]
  have sound := DurableAcceptor.reachable_sound (recorded.reachable keeper)
  obtain ⟨witnessed, ordered⟩ := sound.replyFaithful b (sigmaVote image) ⟨vote, image.log⟩ reply snapshot
  rcases Nat.lt_or_eq_of_le ordered.1 with before | same
  · exact before
  · have equalBallot := ordered.2 same
    have voteAt : s.VotesAt keeper vote image.log :=
      (recorded.votes keeper ⟨vote, image.log⟩).mp witnessed
    obtain ⟨seed, installed, _, _⟩ :=
      votes_follow_issuer (member := ⟨keeper, 0⟩) reached voteAt
    change vote = b at equalBallot
    rw [equalBallot, fresh] at installed
    contradiction

theorem promise_snapshot_valid {g : Genesis} {s : System Payload}
    {b : Ballot} {delivery : Delivery Payload} {image : Sigma Payload}
    (reached : Reachable g s) (promise : s.PromisedCopy b delivery image) : ValidHistory g image.log := by
  obtain ⟨before, atDelivery, _, actual, _⟩ := delivery_origin reached promise.1
  have live : before.images delivery.message.context.keeper = .live image := by
    change (Delivery.step delivery.message (before.images delivery.message.context.keeper)).before = _
    rw [← actual]
    exact promise.2.2.1
  exact ((reach_copies_valid atDelivery).1 _ _ live).2

/-- A granted Promise's reported publication was chosen no later than its
requested ballot, including when a later recovery handles the reply. -/
theorem promise_snapshot_cut {g : Genesis} {s : System Payload}
    {b : Ballot} {delivery : Delivery Payload} {image : Sigma Payload}
    (reached : Reachable g s) (promise : s.PromisedCopy b delivery image) :
    CommittedBy g s b.epoch (committedLog image) := by
  obtain ⟨before, atDelivery, _, actual, remaining⟩ := delivery_origin reached promise.1
  have live : before.images delivery.message.context.keeper = .live image := by
    change (Delivery.step delivery.message (before.images delivery.message.context.keeper)).before = _
    rw [← actual]
    exact promise.2.2.1
  obtain ⟨guard, asked⟩ := promise.2.1
  have answer : (Keeper.step (.live image) (.promise b guard) delivery.message.context).2.1 =
      .promised image.synced image.log.length image.cut image.floor := by
    calc
      _ = (Delivery.step delivery.message (before.images delivery.message.context.keeper)).answer := by
        simp only [Delivery.step, live, asked]
      _ = delivery.answer := congrArg Delivery.answer actual.symm
      _ = _ := promise.2.2.2
  have admitted := (Keeper.promised_grant image b guard delivery.message.context answer).1
  have bound : (image.promised.map Ballot.epoch).getD 0 ≤ b.epoch := by
    cases current : image.promised with
    | none => exact Nat.zero_le _
    | some prior => exact (Keeper.fence_epoch (current ▸ admitted)).1
  have evidence := reach_copies_agree atDelivery delivery.message.context.keeper
  rw [live] at evidence
  have recorded : before.delivered ⊆ s.delivered :=
    (List.subset_cons_self _ _).trans remaining.deliveries_mono
  exact evidence.cutCommitted.carry recorded bound

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem final_epoch_bounds_links {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) :
    ∀ link ∈ links history, ∃ last, chainEpoch (links history) = some last ∧ link.epoch ≤ last := by
  induction valid with
  | empty => intro link included; exact False.elim (List.not_mem_nil included)
  | @append history entry earlier admitted prior =>
      intro link included
      cases entry with
      | record payload =>
          have same : links (history ++ [Entry.record payload]) = links history := by
            rw [links_append]
            exact List.append_nil _
          rw [same] at included ⊢
          exact prior link included
      | link new =>
          have joined : links (history ++ [Entry.link new]) = links history ++ [new] := links_append _ _
          have newest : chainEpoch (links (history ++ [Entry.link new])) = some new.epoch := by
            rw [joined]
            simp [chainEpoch]
          refine ⟨new.epoch, newest, ?_⟩
          rw [joined] at included
          rcases List.mem_append.mp included with old | latest
          · obtain ⟨last, epoch, age⟩ := prior link old
            apply Nat.le_trans age
            have checked : ValidNext g history new := of_decide_eq_true admitted
            cases new <;> simp [ValidNext, ValidLink, epoch, Link.epoch] at checked ⊢
            · exact Nat.le_of_lt checked.2
            · exact Nat.le_of_eq checked.2.1
            · exact Nat.le_of_eq checked.2.1
          · exact (List.mem_singleton.mp latest) ▸ Nat.le_refl new.epoch

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem ValidHistory.link_before_latest_seal {g : Genesis} {history : List (Entry Payload)}
    (valid : ValidHistory g history) {link : Link} (included : link ∈ links history) :
    ∃ latest, latestSeal history = some latest ∧ link.epoch ≤ latest.epoch := by
  obtain ⟨epoch, chain, bound⟩ := final_epoch_bounds_links valid link included
  have current := valid.latest_seal_epoch.trans chain
  cases found : latestSeal history with
  | none => simp [found] at current
  | some latest =>
      have exactEpoch : latest.epoch = epoch := Option.some.inj (by simpa only [found, Option.map_some] using current)
      exact ⟨latest, rfl, exactEpoch.symm ▸ bound⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem ValidHistory.new_seal_has_no_reused_link {g : Genesis} {history : List (Entry Payload)}
    {b : Ballot} (valid : ValidHistory g history) (fresh : ValidNext g history (ownSeal b history)) :
    (links history).any (Link.isSeal b) = false := by
  cases all : (links history).any (Link.isSeal b) with
  | false => rfl
  | true =>
      obtain ⟨link, included, stamp⟩ := List.any_eq_true.mp all
      have stampEpoch : link.epoch = b.epoch := by
        cases link <;> simp [Link.isSeal, Link.epoch] at stamp ⊢
        exact stamp.1
      obtain ⟨last, epoch, age⟩ := final_epoch_bounds_links valid link included
      have newer : last < b.epoch := by
        simpa [ownSeal, epoch] using fresh.2
      omega

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel.Keeper

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Activity is exactly a granted promise, storage of new entries, or an
observation from the matching holder. -/
def Activity (life : Life Payload) (request : KRequest Payload) (ctx : Ctx) : Prop :=
  ∃ image, life = .live image ∧
    match request with
    | .promise b guard =>
        Authorized ctx b ∧ FenceAdmits image.promised b ∧
          GuardAdmits image.promised b guard ctx.idleMs image.params.quietMs
    | .accept b start entries cut floor =>
        Authorized ctx b ∧ image.promised = some b ∧
          ∃ plan, planAccept image b start entries = some plan ∧
            ¬ (image.synced.isSome = true ∧ installsSeal plan b = false) ∧
            (validSuffix image.genesis plan.kept plan.added = true ∧ TenureAdmits b plan) ∧
            acceptInputAdmits image b plan cut floor = true ∧
            recordLimits image.params plan (max image.floor floor) = true ∧ plan.added ≠ []
    | .observe b _ =>
        ∃ ballot, b = some ballot ∧ b = image.promised ∧ ballot.identity = ctx.identity ∧
          ctx.class ≠ .client
    | _ => False

theorem step_activity_exact (life : Life Payload) (request : KRequest Payload) (ctx : Ctx) :
    (step life request ctx).2.2 = true ↔ Activity life request ctx := by
  cases life with
  | absent | gone | departed =>
    cases request <;> first
      | rw [join_inactive]; simp [Activity]
      | simp [Activity, step, stepWithGuard, reply]
  | live state =>
    cases request with
    | join g role => simp [Activity, join_inactive]
    | promise ballot guard =>
        by_cases auth : Authorized ctx ballot <;>
          by_cases order : FenceAdmits state.promised ballot <;>
          by_cases quiet : GuardAdmits state.promised ballot guard ctx.idleMs state.params.quietMs <;>
          simp [Activity, step, stepWithGuard, promise, reply, auth, order, quiet]
    | accept ballot start entries cut floor =>
        by_cases auth : Authorized ctx ballot
        · by_cases order : state.promised = some ballot
          · cases planned : planAccept state ballot start entries with
            | none => simp [Activity, step, stepWithGuard, accept, reply, auth, order, planned]
            | some plan =>
                by_cases installed : state.synced.isSome = true ∧ installsSeal plan ballot = false
                · simp [Activity, step, stepWithGuard, accept, reply, auth, order, planned, installed]
                · by_cases valid : validSuffix state.genesis plan.kept plan.added = true ∧
                    TenureAdmits ballot plan
                  · cases input : acceptInputAdmits state ballot plan cut floor <;>
                      cases space : recordLimits state.params plan (max state.floor floor) <;>
                      cases added : plan.added <;>
                      rw [added] at valid <;>
                      simp [Activity, step, stepWithGuard, accept, reply, auth, order, planned,
                        installed, valid.1, valid.2, input, space, added]
                    intro prior
                    cases sealed : installsSeal plan ballot with
                    | false => exact False.elim (installed ⟨prior, sealed⟩)
                    | true => rfl
                  · simp [Activity, step, stepWithGuard, accept, reply, auth, order, planned,
                      installed, valid]
          · simp [Activity, step, stepWithGuard, accept, reply, auth, order]
        · simp [Activity, step, stepWithGuard, accept, reply, auth]
    | observe ballot afterLink =>
        simpa [Activity] using activity_exact state ballot afterLink ctx
    | fetch ballot fromIdx maxEntries =>
        simp only [Activity, Life.live.injEq, step, stepWithGuard, fetch]
        repeat' split
        all_goals simp [reply]
    | trim ballot through =>
        simp only [Activity, Life.live.injEq, step, stepWithGuard, trim]
        repeat' split
        all_goals simp [reply]
    | discard ballot =>
        simp only [Activity, Life.live.injEq, step, stepWithGuard, discard]
        repeat' split
        all_goals simp [reply]

end Logkeeper.Kernel.Keeper

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Every deletion reduces availability while the same reachable-execution
proof continues to govern votes, committed contents, domains, and replies. -/
theorem lose_preserves_laws {g : Genesis} {s t : System Payload}
    (reached : Reachable g s)
    (change : (∃ member, t = s.lose member) ∨ (∃ keeper, t = s.wipe keeper) ∨
      ∃ (message : Message Payload) (ballot : Ballot), message ∈ s.net ∧
        message.request = .discard ballot ∧ t = s.deliver message) :
    Reachable g t ∧
      (∀ a b, Committed g t a → Committed g t b → a <+: b ∨ b <+: a) ∧
      (∀ member image, t.keepers member = .live image → Committed g t (Keeper.committedLog image)) ∧
      (∀ history, Committed g t history → DomainOK (gov g history history.length) g.params.f) := by
  have removable : Next g s t := by
    rcases change with ⟨member, rfl⟩ | ⟨keeper, rfl⟩ | ⟨message, _, pending, _, rfl⟩
    · exact .lose member
    · exact .wipe keeper
    · exact .deliver message pending
  have after : Reachable g t := ⟨reached.1, .next reached.2 removable⟩
  exact ⟨after,
    fun _ _ first second => one_history after first second,
    fun _ _ alive => keeper_cut_committed after alive,
    fun history committed => domains_hold after committed history.length⟩

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- An Accept receipt covering the ballot's seed is a vote for that ballot.
An earlier receipt is only a storage acknowledgement. -/
theorem accepted_receipt_votes {g : Genesis} {s : System Payload} {d : Delivery Payload}
    {b : Ballot} {start cut floor len : Nat} {entries seed : List (Entry Payload)}
    (reached : Reachable g s) (recorded : d ∈ s.delivered)
    (request : d.message.request = .accept b start entries cut floor) (receipt : d.answer = .accepted len)
    (installed : s.seed b = some seed) (covers : seed.length ≤ len) :
    ∃ log, DeliveryVoteAt d d.message.context.keeper b log ∧
      log <+: s.issued b ∧ len = log.length := by
  obtain ⟨image, stored, queue, length, _, _, _⟩ := accepted_delivery_receipt reached recorded request receipt
  obtain ⟨adopted, suffix, seedShape, _, issued⟩ := seed_shape reached b seed installed
  have seedPrefix : seed <+: s.issued b := by
    rw [issued]
    exact List.prefix_append seed suffix
  have seeded := List.prefix_of_prefix_length_le seedPrefix queue (length ▸ covers)
  have hasStamp : ownSeal b adopted ∈ links image.log := by
    apply (links_prefix seeded).subset
    rw [seedShape, links_append]
    exact List.mem_append_right _ List.mem_cons_self
  have ranked : (links image.log).any (Link.isSeal b) = true :=
    List.any_eq_true.mpr ⟨_, hasStamp, by simp [Link.isSeal, ownSeal]⟩
  obtain ⟨before, _, _, computed, _⟩ := delivery_origin reached recorded
  have heard : (Keeper.step (before.images d.message.context.keeper) d.message.request d.message.context).2.1 =
      .accepted len := by
    change (Delivery.step d.message (before.images d.message.context.keeper)).answer = _
    rw [← computed]
    exact receipt
  have durable : (Keeper.step (before.images d.message.context.keeper) d.message.request d.message.context).1 =
      .live image := by
    change (Delivery.step d.message (before.images d.message.context.keeper)).after = _
    rw [← computed]
    exact stored
  have synced : image.synced = some b := by
    rw [request] at heard durable
    cases live : before.images d.message.context.keeper with
    | absent | gone | departed =>
        simp [live, Keeper.step, Keeper.stepWithGuard, Keeper.reply] at heard
    | live prior =>
        rw [live] at heard durable
        obtain ⟨plan, _, _, _, _, _, _, _, result⟩ :=
          Keeper.accepted_plan prior b start entries cut floor len d.message.context heard
        rw [result] at durable
        have exactImage : Keeper.install prior b plan cut floor = image := Life.live.inj durable
        subst image
        have closes : Keeper.installsSeal plan b = true := ranked
        simp [Keeper.install, closes]
  exact ⟨image.log, ⟨rfl, start, entries, cut, floor, len, image, request, receipt, stored, synced, rfl⟩,
    queue, length⟩

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

private def usableSample (state : Observe.State) (sample : Observe.Sample) : Bool :=
  let head := (Observe.view state.known none sample).head
  0 < sample.floor && sample.floor ≤ head + 1 && sample.cut ≤ sample.len

private def observedCandidates (state : Observe.State) (eligible : Observe.Sample → Bool) :
    List (KeeperId × Observe.Sample) :=
  state.contacted.filterMap fun keeper => do
    let sample ← Observe.samples state keeper
    if eligible sample then some (keeper, sample) else none

private theorem candidate_sample {state : Observe.State} {eligible : Observe.Sample → Bool}
    {keeper : KeeperId} {sample : Observe.Sample}
    (present : (keeper, sample) ∈ observedCandidates state eligible) :
    Observe.samples state keeper = some sample ∧ eligible sample = true ∧ keeper ∈ state.contacted := by
  obtain ⟨copy, contacted, reported⟩ := List.mem_filterMap.mp present
  cases value : Observe.samples state copy with
  | none => simp [value] at reported
  | some seen =>
      cases admitted : eligible seen <;> simp [value, admitted] at reported
      obtain ⟨rfl, rfl⟩ := reported
      exact ⟨value, admitted, contacted⟩

theorem acknowledged_selects_maximum_cut (state : Observe.State) (source : KeeperId)
    (view : Observe.View) (responded : Observe.acknowledged state = some (source, view))
    (other : KeeperId) (sample : Observe.Sample)
    (contacted : other ∈ state.contacted) (matched : Observe.samples state other = some sample)
    (usable : usableSample state sample = true) :
    sample.cut ≤ view.cut := by
  unfold Observe.acknowledged at responded
  split at responded
  · contradiction
  · let ranked := fun (a b : KeeperId × Observe.Sample) => decide (a.2.cut < b.2.cut)
    let candidates := observedCandidates state (usableSample state)
    change (Outcome.bestBy ranked candidates).bind (fun (keeper, s) =>
      some (keeper, Observe.view state.known none s)) = some (source, view) at responded
    obtain ⟨⟨keeper, chosen⟩, selected, report⟩ := Option.bind_eq_some_iff.mp responded
    have exactView : Observe.view state.known none chosen = view :=
      congrArg Prod.snd (Option.some.inj report)
    have result : view.cut = chosen.cut := congrArg Observe.View.cut exactView.symm
    have compared : (other, sample) ∈ candidates := by
      exact List.mem_filterMap.mpr ⟨other, contacted, by simp [matched, usable]⟩
    have maximal := Outcome.bestBy_maximal (less := ranked)
      (by simp [ranked]) (by simp [ranked]; omega) (by simp [ranked]; omega) selected compared
    rw [result]
    exact Nat.le_of_not_gt (of_decide_eq_false maximal)

theorem confirmed_origin {state : Observe.State} {caller : Option Ballot}
    {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (confirmed : Observe.confirmed state caller target = some (keeper, view)) :
    ∃ sample, Observe.samples state keeper = some sample ∧ view = Observe.view state.known caller sample ∧
      Observe.confirmable state target sample = true ∧
      Observe.publicationMajority state target.ballot sample = true := by
  obtain ⟨_, sample, received, returned, eligible, published, _⟩ :=
    Observe.confirmed_sample state caller target keeper view confirmed
  exact ⟨sample, received, returned, eligible, published⟩

/-- The machine emits a successful result only from the active observation
mode and round whose samples produced it. -/
theorem observe_completion_uses_result {Payload : Type} (state : Observe.State) (keeper : KeeperId) (view : Observe.View)
    (completed : (Observe.advance (Payload := Payload) state .evaluate).2 = [.complete (.ok keeper view)]) :
    Observe.result state = some (keeper, view) := by
  by_cases done : state.phase = .done
  · simp [Observe.advance, done] at completed
  simp only [Observe.advance, ite_eq_right done] at completed
  conv at completed =>
    lhs
    arg 1
    whnf
  split at completed
  · rename_i source picked answer
    change [Observe.Effect.complete (Payload := Payload) (.ok source picked)] = _ at completed
    cases completed
    exact answer
  · repeat' first | contradiction | split at completed
    all_goals
      first
      | cases completed
      | cases state with
        | mk genesis known mode retries phase discovered contacted slots nextRpc observedCut observedFloor =>
            cases retries <;> cases completed

theorem observe_completion_confirms {Payload : Type} {sampling reader : Observe.State} {caller : Option Ballot}
    {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (mode : reader.mode = .linearizable caller)
    (phase : (reader = sampling ∧ reader.phase = .sampling) ∨ reader.phase = .confirming target)
    (pinned : Observe.sampleTarget sampling = some target)
    (completed : (Observe.advance (Payload := Payload) reader .evaluate).2 = [.complete (.ok keeper view)]) :
    Observe.confirmed reader caller target = some (keeper, view) := by
  have result := observe_completion_uses_result reader keeper view completed
  rcases phase with ⟨rfl, samplingPhase⟩ | confirmingPhase
  · simpa only [Observe.result, mode, samplingPhase, pinned, Option.bind_some] using result
  · simpa only [Observe.result, mode, confirmingPhase] using result

/-- A confirming round must publish the head and floor bounds it saw
together before returning a linearizable view. -/
def coversConfirmationFrontier (state : Observe.State) (view : Observe.View) : Bool :=
  state.contacted.all fun keeper =>
    (Observe.samples state keeper).all fun sample => sample.cut ≤ view.cut && sample.floor ≤ view.floor

theorem confirmation_covers_sample {state : Observe.State} {view : Observe.View}
    (covers : coversConfirmationFrontier state view = true) {keeper : KeeperId} {sample : Observe.Sample}
    (contacted : keeper ∈ state.contacted) (matched : Observe.samples state keeper = some sample) :
    sample.cut ≤ view.cut ∧ sample.floor ≤ view.floor := by
  have seen := List.all_eq_true.mp covers keeper contacted
  simp only [matched, Option.all_some, Bool.and_eq_true, decide_eq_true_eq] at seen
  exact seen

theorem confirmed_sample_quorum {state : Observe.State} {caller : Option Ballot}
    {target : Observe.Target} {keeper : KeeperId} {view : Observe.View} {selected : Observe.Sample}
    (answered : Observe.confirmed state caller target = some (keeper, view))
    (matched : Observe.samples state keeper = some selected) :
    Quorum (members (Observe.committedEnsemble state selected)) (fun member =>
      ∃ sample, Observe.samples state member.keeper = some sample ∧ view.cut ≤ sample.cut ∧ view.floor ≤ sample.floor) := by
  obtain ⟨actual, recorded, returned, _, published⟩ := confirmed_origin answered
  have same := Option.some.inj (matched.symm.trans recorded)
  subst actual
  let confirms := fun keeper => (Observe.samples state keeper).any
    (Observe.confirmable state ⟨target.ballot, selected.cut, selected.floor⟩)
  change Outcome.majority (Observe.committedEnsemble state selected) confirms = true at published
  have majority := of_decide_eq_true published
  refine ⟨confirms ∘ Member.keeper, ?_, ?_⟩
  · simpa only [Majority, members, Outcome.keepers, List.length_map, List.countP_map,
      Function.comp_def] using majority
  · intro member _ counted
    change (Observe.samples state member.keeper).any
      (Observe.confirmable state ⟨target.ballot, selected.cut, selected.floor⟩) = true at counted
    cases seen : Observe.samples state member.keeper with
    | none => simp [seen] at counted
    | some sample =>
      have confirmed : Observe.confirmable state ⟨target.ballot, selected.cut, selected.floor⟩ sample = true := by
        simpa only [seen, Option.any_some] using counted
      have bounds := Bool.and_eq_true_iff.mp confirmed
      exact ⟨sample, rfl, returned ▸ of_decide_eq_true (Bool.and_eq_true_iff.mp bounds.1).2,
        returned ▸ of_decide_eq_true bounds.2⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

private theorem acknowledged_quorum {state : Observe.State} {source : KeeperId} {view : Observe.View}
    (answered : Observe.acknowledged state = some (source, view)) {ensemble : Ensemble}
    (named : ensemble ∈ Observe.required state) :
    Quorum (members ensemble) (fun member =>
      ∃ sample, Observe.samples state member.keeper = some sample ∧ usableSample state sample = true) := by
  let responds := fun k => (Observe.samples state k).any (usableSample state)
  have covers := Observe.acknowledged_needs_majorities state source view answered
  change Outcome.quorate (Observe.required state) responds = true at covers
  simp only [Outcome.quorate, Bool.and_eq_true, List.all_eq_true] at covers
  have quorum := of_decide_eq_true (covers.2 ensemble named)
  refine ⟨responds ∘ Member.keeper, ?_, ?_⟩
  · simpa only [Majority, members, Outcome.keepers, List.length_map, List.countP_map,
      Function.comp_def] using quorum
  · intro member _ counted
    change (Observe.samples state member.keeper).any (usableSample state) = true at counted
    cases observed : Observe.samples state member.keeper with
    | none => simp [observed] at counted
    | some sample => exact ⟨sample, rfl, by simpa [observed] using counted⟩

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Every prior publication on a named ensemble overlaps the read quorum.
The overlapped live image retains the old cut, and the reducer chooses a
sample at least as large as that witness. -/
theorem acknowledged_covers_prior_cut {g : Genesis} {invoked : System Payload}
    {state : Observe.State} {source : KeeperId} {view : Observe.View}
    (answered : Observe.acknowledged state = some (source, view))
    {ensemble : Ensemble} (named : ensemble ∈ Observe.required state)
    {history : List (Entry Payload)}
    (published : Quorum (members ensemble) (fun member =>
      ∃ (before : System Payload) (image : Sigma Payload), Reachable g before ∧
        before.keepers member = .live image ∧ history <+: Keeper.committedLog image ∧
        Steps g before invoked))
    (replies : ∀ k sample, Observe.samples state k = some sample →
      k ∈ state.contacted ∧ ∃ (read : System Payload) (image : Sigma Payload),
        Steps g invoked read ∧ read.images k = .live image ∧
          sample = observeSnapshot image state.known.length) :
    history.length ≤ view.cut := by
  obtain ⟨member, _, publishedCopy, observation⟩ :=
    quorum_overlap published (acknowledged_quorum answered named)
  obtain ⟨before, earlier, atPublication, stored, prefixCut, invokedAfter⟩ := publishedCopy
  obtain ⟨sample, received, valid⟩ := observation
  obtain ⟨contacted, sampled, image, started, alive, measured⟩ :=
    replies member.keeper sample received
  have current := live_cut_persists atPublication (invokedAfter.append started) stored alive
  have headBound := (prefixCut.trans current).length_le
  have observedLength : (Keeper.committedLog image).length ≤ image.cut := List.length_take_le _ _
  have smaller := Nat.le_trans headBound observedLength
  have sampleCut : sample.cut = image.cut := congrArg Observe.Sample.cut measured
  rw [← sampleCut] at smaller
  exact Nat.le_trans smaller (acknowledged_selects_maximum_cut state source view answered
    member.keeper sample contacted received valid)

/-- A confirming read returns the cut of its selected publication sample.
The promise and accepted ballot witnessing mine come from that same image. -/
theorem confirmed_committed_cut {g : Genesis} {s : System Payload} {known : List (Entry Payload)}
    (reached : Reachable g s) (knownCommitted : Committed g s known)
    {state : Observe.State} (knows : state.known = links known)
    (caller : Option Ballot) (target : Observe.Target) (keeper : KeeperId) (view : Observe.View)
    (answered : Observe.confirmed state caller target = some (keeper, view))
    (receipts : ∀ keeper sample, Observe.samples state keeper = some sample →
      ObservedFrom s state.known keeper sample) :
    ∃ (before : System Payload) (image : Sigma Payload) (history : List (Entry Payload)),
      Reachable g before ∧ before.images keeper = .live image ∧
      history = Keeper.committedLog image ∧ Committed g s history ∧
      view.cut = history.length ∧ view.head = (records history).length ∧
      target.cut ≤ view.cut ∧ target.floor ≤ view.floor ∧
      (view.mine = true → ∃ b, caller = some b ∧ image.promised = some b ∧ image.synced = some b ∧
        (latestSeal history).any (Link.isSeal b) = true) := by
  obtain ⟨sample, matched, computed, ready, _⟩ := confirmed_origin answered
  have receipt := receipts keeper sample matched
  rw [knows] at receipt computed
  obtain ⟨before, image, history, reached, alive, published, committed, cut, head, _, _, mine⟩ :=
    observed_view_at_cut reached knownCommitted caller keeper sample receipt
  have allowed := Bool.and_eq_true_iff.mp ready
  have targetCut : target.cut ≤ sample.cut :=
    of_decide_eq_true (Bool.and_eq_true_iff.mp allowed.1).2
  have targetFloor : target.floor ≤ sample.floor := of_decide_eq_true allowed.2
  refine ⟨before, image, history, reached, alive, published, committed, computed ▸ cut, computed ▸ head,
    ?_, ?_, computed ▸ mine⟩
  · exact computed ▸ targetCut
  · exact computed ▸ targetFloor

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload]

/-- Recovering Seal attempts emit Fetch in response to replies. Accepts
belong to the later installation phase. -/
theorem seal_recovery_reply_only_fetches {state : Seal.State Payload} {keeper target : KeeperId}
    {rpc responseTicket : Nat} {reply : KReply Payload} {request : KRequest Payload}
    (recovering : state.phase = .recovering)
    (emitted : Seal.Effect.send responseTicket target request ∈
      (Seal.advance state (.reply rpc keeper reply)).2) :
    target = keeper ∧ ∃ start limit, request = .fetch state.ballot start limit := by
  simp only [Seal.advance, Seal.phaseNext, recovering] at emitted
  change Seal.Effect.send responseTicket target request ∈
    ((match state.lanes keeper with
    | some (.promising pending) => _
    | some (.fetching pending grant fetched requested) => _
    | _ => _) : Seal.Transition Payload).2 at emitted
  cases phase : state.lanes keeper with
  | none =>
      simp only [phase] at emitted
      exact False.elim (List.not_mem_nil emitted)
  | some lane =>
      cases lane with
      | ready | refused =>
          simp only [phase] at emitted
          exact False.elim (List.not_mem_nil emitted)
      | promising pending =>
          simp only [phase] at emitted
          by_cases matching : rpc = pending
          · subst pending
            simp only [ne_eq, not_true_eq_false, ite_false] at emitted
            cases reply <;> try exact False.elim (List.not_mem_nil emitted)
            rename_i synced len cut floor
            change Seal.Effect.send responseTicket target request ∈
              ((if cut ≤ len then _ else _) : Seal.Transition Payload).2 at emitted
            split at emitted
            · change Seal.Effect.send responseTicket target request ∈
                ((if _ then _ else _) : Seal.Transition Payload).2 at emitted
              split at emitted
              · exact False.elim (List.not_mem_nil emitted)
              · have sent := (Seal.Effect.send.inj (List.mem_singleton.mp emitted)).2
                exact ⟨sent.1, _, _, sent.2⟩
            · exact False.elim (List.not_mem_nil emitted)
          · simp only [ne_eq, matching, not_false_eq_true, ite_true] at emitted
            exact False.elim (List.not_mem_nil emitted)
      | fetching pending grant fetched requested =>
          simp only [phase] at emitted
          by_cases matching : rpc = pending
          · subst pending
            simp only [ne_eq, not_true_eq_false, ite_false] at emitted
            cases reply <;> try exact False.elim (List.not_mem_nil emitted)
            rename_i offset entries
            change Seal.Effect.send responseTicket target request ∈
              ((if offset = fetched.length && !entries.isEmpty && entries.length ≤ requested then
                  _ else _) : Seal.Transition Payload).2 at emitted
            split at emitted
            · change Seal.Effect.send responseTicket target request ∈
                ((if _ then _ else _) : Seal.Transition Payload).2 at emitted
              split at emitted
              · exact False.elim (List.not_mem_nil emitted)
              · have sent := (Seal.Effect.send.inj (List.mem_singleton.mp emitted)).2
                exact ⟨sent.1, _, _, sent.2⟩
            · exact False.elim (List.not_mem_nil emitted)
          · simp only [ne_eq, matching, not_false_eq_true, ite_true] at emitted
            exact False.elim (List.not_mem_nil emitted)

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

theorem fold_max_covers {Item : Type} (items : List Item) (measure : Item → Nat)
    (start : Nat) : start ≤ items.foldl (fun low item => max low (measure item)) start ∧
      ∀ item ∈ items, measure item ≤ items.foldl (fun low item => max low (measure item)) start := by
  induction items generalizing start with
  | nil => exact ⟨Nat.le_refl _, fun _ impossible => False.elim (List.not_mem_nil impossible)⟩
  | cons head tail ih =>
      have later := ih (max start (measure head))
      refine ⟨Nat.le_trans (Nat.le_max_left _ _) later.1, ?_⟩
      intro item found
      rcases List.mem_cons.mp found with rfl | inTail
      · exact Nat.le_trans (Nat.le_max_right _ _) later.1
      · exact later.2 item inTail

private theorem sample_target_origin {state : Observe.State} {target : Observe.Target}
    (answered : Observe.sampleTarget state = some target) :
    ∃ keeper sample, Observe.samples state keeper = some sample ∧
      sample.promised = target.ballot ∧ sample.synced = target.ballot ∧ sample.len ≤ target.cut := by
  unfold Observe.sampleTarget at answered
  split at answered
  · contradiction
  · let candidate := fun sample => Observe.eligible sample.promised sample &&
      Outcome.majority (Observe.committedEnsemble state sample) (fun keeper =>
        (Observe.samples state keeper).any (Observe.eligible sample.promised))
    change (Outcome.bestBy _ (observedCandidates state candidate)).bind _ = some target at answered
    obtain ⟨⟨source, winner⟩, selected, returned⟩ := Option.bind_eq_some_iff.mp answered
    obtain ⟨matched, admitted, contacted⟩ := candidate_sample (Outcome.bestBy_mem selected)
    have eligible : Observe.eligible winner.promised winner = true := (Bool.and_eq_true_iff.mp admitted).1
    have synced : winner.synced = winner.promised := by
      simpa [Observe.eligible] using eligible
    have ballot : winner.promised = target.ballot := congrArg Observe.Target.ballot (Option.some.inj returned)
    let copies := observedCandidates state (fun _ => true)
    let measure := fun (copy : KeeperId × Observe.Sample) =>
      if Observe.eligible winner.promised copy.2 then copy.2.len else copy.2.cut
    have cut : target.cut = copies.foldl (fun low copy => max low (measure copy)) 0 :=
      congrArg Observe.Target.cut (Option.some.inj returned).symm
    have included : (source, winner) ∈ copies := by
      exact List.mem_filterMap.mpr ⟨source, contacted, by rw [matched]; rfl⟩
    have bound := (fold_max_covers copies measure 0).2 (source, winner) included
    exact ⟨source, winner, matched, ballot, synced.trans ballot, by simpa [cut, measure, eligible] using bound⟩

/-- The sampling round pins every observed cut, including cuts from an
older ballot. Accepted but unpublished entries are counted only at the
selected ballot. -/
theorem sample_target_covers_reply_cut {state : Observe.State} {target : Observe.Target}
    (answered : Observe.sampleTarget state = some target) (keeper : KeeperId)
    (sample : Observe.Sample) (contacted : keeper ∈ state.contacted)
    (matched : Observe.samples state keeper = some sample) (stored : sample.cut ≤ sample.len) :
    sample.cut ≤ target.cut := by
  unfold Observe.sampleTarget at answered
  split at answered
  · contradiction
  · change (Outcome.bestBy _ _).bind _ = some target at answered
    obtain ⟨⟨source, winner⟩, _, returned⟩ := Option.bind_eq_some_iff.mp answered
    let copies := observedCandidates state (fun _ => true)
    let measure := fun (copy : KeeperId × Observe.Sample) =>
      if Observe.eligible winner.promised copy.2 then copy.2.len else copy.2.cut
    have cut : target.cut = copies.foldl (fun low copy => max low (measure copy)) 0 :=
      congrArg Observe.Target.cut (Option.some.inj returned).symm
    have included : (keeper, sample) ∈ copies := by
      apply List.mem_filterMap.mpr
      exact ⟨keeper, contacted, by rw [matched]; rfl⟩
    rw [cut]
    exact Nat.le_trans (by dsimp only [measure]; split <;> first | exact stored | exact Nat.le_refl _)
      ((fold_max_covers copies measure 0).2 (keeper, sample) included)

private theorem confirmed_target_lower {state : Observe.State} {caller : Option Ballot}
    {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (answered : Observe.confirmed state caller target = some (keeper, view)) : target.cut ≤ view.cut := by
  obtain ⟨sample, _, rfl, ready, _⟩ := confirmed_origin answered
  exact of_decide_eq_true (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ready).1).2

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private theorem samples_cover_known_ensemble {state : Observe.State} {ensemble : Ensemble}
    (named : ensemble ∈ Observe.required state) (observed : Observe.observedQuorums state = true) :
    Quorum (members ensemble) (fun member => ∃ sample, Observe.samples state member.keeper = some sample) := by
  let responds := fun k => (Observe.samples state k).any (fun _ => true)
  change Outcome.quorate (Observe.required state) responds = true at observed
  simp only [Outcome.quorate, Bool.and_eq_true, List.all_eq_true] at observed
  have majority := of_decide_eq_true (observed.2 ensemble named)
  refine ⟨responds ∘ Member.keeper, ?_, ?_⟩
  · simpa only [Majority, members, Outcome.keepers, List.length_map, List.countP_map,
      Function.comp_def] using majority
  · intro member _ counted
    change (Observe.samples state member.keeper).any (fun _ => true) = true at counted
    cases matched : Observe.samples state member.keeper with
    | none => simp [matched] at counted
    | some sample => exact ⟨sample, rfl⟩

/-- A confirming read covers any publication that completed before the
sampling round, including one through an ensemble learned by discovery. -/
theorem confirmed_covers_prior_cut {g : Genesis} {invoked : System Payload}
    {sampling confirming : Observe.State} {target : Observe.Target} {caller : Option Ballot}
    {source : KeeperId} {view : Observe.View}
    (pinned : Observe.sampleTarget sampling = some target)
    (answered : Observe.confirmed confirming caller target = some (source, view))
    {ensemble : Ensemble} (named : ensemble ∈ Observe.required sampling) {history : List (Entry Payload)}
    (published : Quorum (members ensemble) (fun member =>
      ∃ (before : System Payload) (image : Sigma Payload), Reachable g before ∧
        before.keepers member = .live image ∧ history <+: Keeper.committedLog image ∧
        Steps g before invoked))
    (replies : ∀ k sample, Observe.samples sampling k = some sample →
      k ∈ sampling.contacted ∧ ∃ (read : System Payload) (image : Sigma Payload),
        Steps g invoked read ∧ read.images k = .live image ∧
          sample = observeSnapshot image sampling.known.length) :
    history.length ≤ view.cut := by
  have sampled : Observe.observedQuorums sampling = true := by
    cases observed : Observe.observedQuorums sampling with
    | true => rfl
    | false => simp [Observe.sampleTarget, observed] at pinned
  obtain ⟨member, _, publishedCopy, observation⟩ :=
    quorum_overlap published (samples_cover_known_ensemble named sampled)
  obtain ⟨before, earlier, atPublication, stored, prefixCut, invokedAfter⟩ := publishedCopy
  obtain ⟨sample, matched⟩ := observation
  obtain ⟨contacted, sampledState, image, started, alive, measured⟩ := replies member.keeper sample matched
  have current := live_cut_persists atPublication (invokedAfter.append started) stored alive
  have headBound := (prefixCut.trans current).length_le
  have observedLength : (Keeper.committedLog image).length ≤ image.cut := List.length_take_le _ _
  have smaller := Nat.le_trans headBound observedLength
  have sampleCut : sample.cut = image.cut := congrArg Observe.Sample.cut measured
  have fits : sample.cut ≤ sample.len := by
    have reached : Reachable g sampledState := ⟨atPublication.1,
      atPublication.2.append (invokedAfter.append started)⟩
    have bounds := reach_copies_agree reached member.keeper
    rw [alive] at bounds
    rw [measured]
    exact bounds.cutFits
  rw [← sampleCut] at smaller
  exact Nat.le_trans smaller (Nat.le_trans
    (sample_target_covers_reply_cut pinned member.keeper sample contacted matched fits)
    (confirmed_target_lower answered))

/-- A read that covers both bounds of its confirming replies also covers the
cut and floor carried to the same majority of an ensemble it names. -/
theorem confirmed_covers_prior_publication {g : Genesis} {invoked : System Payload}
    {state : Observe.State} {target : Observe.Target} {caller : Option Ballot}
    {source : KeeperId} {view : Observe.View}
    (answered : Observe.confirmed state caller target = some (source, view))
    (covers : coversConfirmationFrontier state view = true)
    {ensemble : Ensemble} (named : ensemble ∈ Observe.required state) (cut floor : Nat)
    (published : Quorum (members ensemble) (fun member =>
      ∃ (before : System Payload) (image : Sigma Payload), Reachable g before ∧
        before.keepers member = .live image ∧
        cut ≤ image.cut ∧ floor ≤ image.floor ∧ Steps g before invoked))
    (replies : ∀ k sample, Observe.samples state k = some sample →
      k ∈ state.contacted ∧ ∃ (read : System Payload) (image : Sigma Payload),
        Steps g invoked read ∧ read.images k = .live image ∧
          sample = observeSnapshot image state.known.length) : cut ≤ view.cut ∧ floor ≤ view.floor := by
  have sampled := (Observe.confirmation_needs_publication state caller target source view answered).1
  obtain ⟨member, _, publishedCopy, observation⟩ :=
    quorum_overlap published (samples_cover_known_ensemble named sampled)
  obtain ⟨before, earlier, atPublication, stored, cutCarried, floorCarried, invokedAfter⟩ := publishedCopy
  obtain ⟨sample, matched⟩ := observation
  obtain ⟨contacted, sampledState, image, started, alive, measured⟩ := replies member.keeper sample matched
  have retained := observe_snapshots_monotone atPublication (invokedAfter.append started)
    stored alive state.known.length state.known.length
  have lower : cut ≤ sample.cut ∧ floor ≤ sample.floor := by
    rw [measured]
    exact ⟨Nat.le_trans cutCarried retained.1, Nat.le_trans floorCarried retained.2⟩
  have within := confirmation_covers_sample covers contacted matched
  exact ⟨Nat.le_trans lower.1 within.1, Nat.le_trans lower.2 within.2⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload]

private theorem recovery_expiry_has_no_effects (state : Seal.State Payload)
    (recovering : state.phase = .recovering) (ticket : Nat) (keeper : KeeperId) :
    (Seal.advance state (.expired ticket keeper)).2 = [] := by
  simp only [Seal.advance, Seal.phaseNext, recovering]
  change ((match state.lanes keeper with
    | some (.promising pending) => _
    | some (.fetching pending grant fetched requested) => _
    | _ => _) : Seal.Transition Payload).2 = []
  split
  · split <;> rfl
  · split <;> rfl
  · rfl

private theorem recovery_sends_no_accept (state : Seal.State Payload) (recovering : state.phase = .recovering)
    (event : Seal.Event Payload) (ticket : Nat) (keeper : KeeperId) (b : Ballot)
    (start cut floor : Nat) (entries : List (Entry Payload)) :
    Seal.Effect.send ticket keeper (.accept b start entries cut floor) ∉ (Seal.advance state event).2 := by
  intro sent
  cases event with
  | contact destination =>
      have actual := Seal.contact_carries_guard state destination ticket keeper (.accept b start entries cut floor)
        (by simpa only [Seal.advance, Seal.phaseNext, recovering] using sent)
      cases actual.2
  | reply rpc target reply =>
      obtain ⟨_, _, _, fetch⟩ := seal_recovery_reply_only_fetches recovering sent
      cases fetch
  | expired rpc target => rw [recovery_expiry_has_no_effects state recovering rpc target] at sent; exact List.not_mem_nil sent
  | elect =>
      simp only [Seal.advance, Seal.phaseNext, recovering] at sent
      change Seal.Effect.send ticket keeper (.accept b start entries cut floor) ∈
        ((match Seal.recover state with | some recovery => _ | none => _) : Seal.Transition Payload).2 at sent
      split at sent
      · simp at sent
      · change Seal.Effect.send ticket keeper (.accept b start entries cut floor) ∈
          ((match Seal.report state with | some result => _ | none => _) : Seal.Transition Payload).2 at sent
        split at sent <;> simp at sent
  | _ => simp [Seal.advance, Seal.phaseNext, recovering] at sent

private theorem leaves_recovery (state : Seal.State Payload) (event : Seal.Event Payload)
    (left : state.phase ≠ .recovering) : (Seal.advance state event).1.phase ≠ .recovering := by
  cases phase : state.phase with
  | recovering => exact False.elim (left phase)
  | done => simp [Seal.advance, Seal.phaseNext, phase]
  | installing holder =>
      cases event <;> simp only [Seal.advance, Seal.phaseNext, phase]
      all_goals first
        | intro same; cases same
        | split <;> first | exact left | intro same; cases same

private theorem fence_only_in_recovery (state : Seal.State Payload) (event : Seal.Event Payload)
    (b : Ballot) (refused : Seal.Effect.complete (.fenced b) ∈ (Seal.advance state event).2) :
    state.phase = .recovering := by
  cases phase : state.phase with
  | recovering => rfl
  | done => simp [Seal.advance, Seal.phaseNext, phase] at refused
  | installing holder =>
      cases event <;> simp only [Seal.advance, Seal.phaseNext, phase] at refused
      all_goals first
        | exact False.elim (List.not_mem_nil refused)
        | exact False.elim (by
            obtain ⟨effect, _, mapped⟩ := List.mem_filterMap.mp refused
            cases effect <;> cases mapped)
        | split at refused <;> simp at refused
        | simp at refused

inductive SealRun : Seal.State Payload → List (Seal.Effect Payload) → Seal.State Payload → Prop
  | initial (state : Seal.State Payload) : SealRun state [] state
  | next {start before : Seal.State Payload} {earlier : List (Seal.Effect Payload)}
      (trace : SealRun start earlier before) (event : Seal.Event Payload) :
      SealRun start (earlier ++ (Seal.advance before event).2) (Seal.advance before event).1

private theorem recovering_run_no_accept {first last : Seal.State Payload} {effects : List (Seal.Effect Payload)}
    (trace : SealRun first effects last) (recovering : last.phase = .recovering)
    (ticket : Nat) (keeper : KeeperId) (b : Ballot) (start cut floor : Nat) (entries : List (Entry Payload)) :
    Seal.Effect.send ticket keeper (.accept b start entries cut floor) ∉ effects := by
  induction trace with
  | initial => exact List.not_mem_nil
  | @next before earlier trace event prior =>
      have still : before.phase = .recovering := Classical.byContradiction fun left =>
        leaves_recovery before event left recovering
      intro sent
      rcases List.mem_append.mp sent with priorSend | outgoing
      · exact prior still priorSend
      · exact recovery_sends_no_accept before still event ticket keeper b start cut floor entries outgoing

/-- KL9b. A Seal attempt that resolves Fenced has sent no Accept in any
prior step or in the step producing the refusal. -/
theorem fenced_seal_sent_no_accept {first before : Seal.State Payload} {effects : List (Seal.Effect Payload)}
    (trace : SealRun first effects before) (event : Seal.Event Payload) (fence : Ballot)
    (refused : Seal.Effect.complete (.fenced fence) ∈ (Seal.advance before event).2)
    (ticket : Nat) (keeper : KeeperId) (b : Ballot) (start cut floor : Nat) (entries : List (Entry Payload)) :
    Seal.Effect.send ticket keeper (.accept b start entries cut floor) ∉ effects ++ (Seal.advance before event).2 := by
  have recovering := fence_only_in_recovery before event fence refused
  intro sent
  rcases List.mem_append.mp sent with earlier | current
  · exact recovering_run_no_accept trace recovering ticket keeper b start cut floor entries earlier
  · exact recovery_sends_no_accept before recovering event ticket keeper b start cut floor entries current

end Logkeeper.Kernel

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- The issued queue stays under its original Seal. Only a fresh election
can create a queue at a new ballot. -/
theorem issued_epoch {g : Genesis} {s : System Payload} {b : Ballot}
    (reached : Reachable g s) (seeded : (s.seed b).isSome) :
    chainEpoch (links (s.issued b)) = some b.epoch := by
  have trail := reached.2
  clear reached
  induction trail with
  | refl => contradiction
  | next _ edge prior =>
      cases edge with
      | sealDone ballot round fresh valid =>
          by_cases same : b = ballot
          · subst ballot
            simp [finishSeal, replace, SealRound.history, links, Entry.link?, chainEpoch, ownSeal,
              Link.epoch]
          · simpa only [finishSeal, replace, ite_eq_right same] using
              prior (by simpa only [finishSeal, replace, ite_eq_right same] using seeded)
      | issue ballot entry admitted =>
          by_cases same : b = ballot
          · subst ballot
            have before := prior seeded
            simp only [System.issue, replace, ite_true, links_append]
            cases entry with
            | record => simpa [links, List.filterMap_cons, Entry.link?] using before
            | link link =>
                cases link with
                | «seal» => exact False.elim admitted.2.2.2
                | reconfigure epoch size slot incoming zone rosterAt =>
                    have valid : ValidNext g _ (.reconfigure epoch size slot incoming zone rosterAt) :=
                      of_decide_eq_true admitted.2.1
                    have equal : chainEpoch (links _) = some epoch := valid.2.1
                    have sameEpoch := Option.some.inj (equal.symm.trans before)
                    simp [links, Entry.link?, chainEpoch, Link.epoch, sameEpoch]
                | end_ epoch size =>
                    have valid : ValidNext g _ (.end_ epoch size) := of_decide_eq_true admitted.2.1
                    have equal : chainEpoch (links _) = some epoch := valid.2.1
                    have sameEpoch := Option.some.inj (equal.symm.trans before)
                    simp [links, Entry.link?, chainEpoch, Link.epoch, sameEpoch]
          · simpa only [System.issue, replace, ite_eq_right same] using prior seeded
      | _ => exact prior seeded

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem no_seal_in_links {tail : List (Entry Payload)}
    (clean : ∀ epoch size proposal tenure, Entry.link (.seal epoch size proposal tenure) ∉ tail)
    (epoch size proposal : Nat) (tenure : Tenure) : Link.seal epoch size proposal tenure ∉ links tail := by
  intro found
  obtain ⟨entry, present, body⟩ := List.mem_filterMap.mp found
  cases entry with
  | record => simp [Entry.link?] at body
  | link marker =>
      have same : marker = .seal epoch size proposal tenure := Option.some.inj body
      exact clean epoch size proposal tenure (same ▸ present)

theorem issued_seed_tail {g : Genesis} {s : System Payload} {b : Ballot}
    {seed : List (Entry Payload)} (reached : Reachable g s) (seeded : s.seed b = some seed) :
    ∃ tail, s.issued b = seed ++ tail ∧
      ∀ epoch size proposal tenure, Entry.link (.seal epoch size proposal tenure) ∉ tail := by
  have trail := reached.2
  clear reached
  induction trail with
  | refl => contradiction
  | next _ edge prior =>
      cases edge with
      | sealDone ballot round fresh valid =>
          by_cases same : b = ballot
          · subst ballot
            have selected : round.history = seed := by simpa [finishSeal, replace] using seeded
            exact ⟨[], by simp [finishSeal, replace, selected], by simp⟩
          · obtain ⟨tail, queue, clean⟩ := prior (by simpa [finishSeal, replace, same] using seeded)
            exact ⟨tail, by simpa [finishSeal, replace, same] using queue, clean⟩
      | issue ballot entry admitted =>
          obtain ⟨tail, queue, clean⟩ := prior seeded
          by_cases same : b = ballot
          · subst ballot
            refine ⟨tail ++ [entry], by simp [System.issue, replace, queue, List.append_assoc], ?_⟩
            intro epoch size proposal tenure seen
            rcases List.mem_append.mp seen with older | new
            · exact clean _ _ _ _ older
            · have same := List.mem_singleton.mp new
              subst entry
              exact admitted.2.2.2
          · exact ⟨tail, by simpa [System.issue, replace, same] using queue, clean⟩
      | _ => exact prior seeded

/-- Every committed cut between a ballot's seed and its issue queue has
that ballot's Seal as its latest one. -/
theorem latest_seal_of_seeded_prefix {g : Genesis} {s : System Payload} {b : Ballot}
    {seed history : List (Entry Payload)} (reached : Reachable g s) (seeded : s.seed b = some seed)
    (installed : seed <+: history) (covered : history <+: s.issued b) :
    ∃ adopted : List (Entry Payload), latestSeal history = some (ownSeal b adopted) := by
  obtain ⟨adopted, _, seedShape, _, _⟩ := seed_shape reached b seed seeded
  obtain ⟨tail, issued, clean⟩ := issued_seed_tail reached seeded
  obtain ⟨extension, rfl⟩ := installed
  rw [issued] at covered
  have suffixPrefix : extension <+: tail := (List.prefix_append_right_inj seed).mp covered
  have noSeal : (links extension).reverse.find? (fun link => match link with
      | .seal .. => true
      | _ => false) = none := by
    apply List.find?_eq_none.mpr
    intro link found
    cases link with
    | «seal» epoch size proposal tenure =>
        exact False.elim (no_seal_in_links clean epoch size proposal tenure
          ((links_prefix suffixPrefix).subset (List.mem_reverse.mp found)))
    | reconfigure | end_ => exact Bool.false_ne_true
  refine ⟨adopted, ?_⟩
  rw [latestSeal, links_append, List.reverse_append, List.find?_append, noSeal, seedShape,
    links_append, List.reverse_append]
  simp [links, Entry.link?, ownSeal]

private theorem ranked_copy_seed {g : Genesis} {s : System Payload} {keeper : KeeperId} {image : Sigma Payload}
    {b : Ballot} (reached : Reachable g s) (live : s.images keeper = .live image)
    (synced : image.synced = some b) :
    ∃ seed, s.seed b = some seed ∧ seed <+: image.log ∧ image.log <+: s.issued b := by
  obtain ⟨index⟩ := reachable_acceptors reached
  have projects := index.image keeper
  rw [live] at projects
  have latest : (index.acceptor keeper).latest = some ⟨b, image.log⟩ := by
    rw [projects.2]
    simp [sigmaVote, synced]
  have recorded := ((DurableAcceptor.reachable_sound (index.reachable keeper)).latestRecorded _ latest).1
  exact votes_follow_issuer (member := ⟨keeper, 0⟩) reached ((index.votes keeper _).mp recorded)

private theorem unpromised_step_empty (life : Life Payload) (message : Message Payload)
    (prior : ∀ image, life = .live image → image.promised = none → image.log = [] ∧ image.floor = 1)
    {image : Sigma Payload} (after : (Delivery.step message life).after = .live image)
    (unpromised : image.promised = none) : image.log = [] ∧ image.floor = 1 := by
  change (Keeper.step life message.request message.context).1 = .live image at after
  cases life with
  | absent =>
      rcases Keeper.step_absent message.request message.context with stayed | ⟨genesis, joined, _⟩
      · rw [stayed] at after
        contradiction
      · have initialized := Life.live.inj (after.symm.trans joined)
        subst image
        exact ⟨rfl, rfl⟩
  | gone =>
      rw [Keeper.step_gone] at after
      contradiction
  | departed chain =>
      rw [Keeper.step_departed] at after
      contradiction
  | live before =>
      have changeImage := Keeper.step_changes before message.request message.context
      rw [after] at changeImage
      generalize message.request = request at changeImage
      cases changeImage with
      | unchanged => exact prior _ rfl unpromised
      | promise => contradiction
      | accept _ _ _ _ _ _ _ promised =>
          have impossible := promised.symm.trans unpromised
          cases impossible
      | trim _ _ _ _ promised =>
          have impossible := promised.symm.trans unpromised
          cases impossible

private theorem unpromised_copy_empty {g : Genesis} {s : System Payload} {keeper : KeeperId}
    {image : Sigma Payload} (reached : Reachable g s) (live : s.images keeper = .live image)
    (unpromised : image.promised = none) : image.log = [] ∧ image.floor = 1 := by
  have trail := reached.2
  clear reached
  revert image
  induction trail with
  | refl => intro image live; contradiction
  | next _ edge prior =>
      intro image live unpromised
      cases edge with
      | deliver message pending =>
          by_cases same : keeper = message.context.keeper
          · subst keeper
            exact unpromised_step_empty _ message (fun _ alive noPromise => prior alive noPromise)
              (by simpa [System.deliver, System.replace] using live) unpromised
          · exact prior (by simpa [System.deliver, System.replace, same] using live) unpromised
      | lose member =>
          by_cases same : keeper = member.keeper
          · simp [lose, replace, same] at live
          · exact prior (by simpa [lose, replace, same] using live) unpromised
      | wipe retired =>
          by_cases same : keeper = retired
          · simp [wipe, same] at live
          · exact prior (by simpa [wipe, same] using live) unpromised
      | _ => exact prior live unpromised

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- The window attaches each read sample to its matched atomic keeper image.
The transport chooses these witnesses from its delivered Observe tickets. -/
def ObservationWindow (g : Genesis) (invoked returned : System Payload) (state : Observe.State) : Prop :=
  ∀ keeper sample, Observe.samples state keeper = some sample →
    keeper ∈ state.contacted ∧ ∃ (atRead : System Payload) (image : Sigma Payload),
      Steps g invoked atRead ∧ Steps g atRead returned ∧ atRead.images keeper = .live image ∧
      sample = observeSnapshot image state.known.length

/-- KL21, the selected cut is inside the call window. Confirmation obtains a
publication majority at that cut. The mine bit documents authority in the
same snapshot that supplied the returned head and floor. -/
theorem observe_linearizable {g : Genesis} {invoked returned : System Payload}
    (reached : Reachable g invoked)
    {known : List (Entry Payload)} (knownCommitted : Committed g invoked known)
    {state : Observe.State} (knows : state.known = links known)
    (receiptWindow : ObservationWindow g invoked returned state)
    (caller : Option Ballot) (target : Observe.Target) (keeper : KeeperId) (view : Observe.View)
    (answered : Observe.confirmed state caller target = some (keeper, view)) :
    ∃ (atRead : System Payload) (image : Sigma Payload) (history : List (Entry Payload)),
      Steps g invoked atRead ∧ Steps g atRead returned ∧ atRead.images keeper = .live image ∧
      history = Keeper.committedLog image ∧ Committed g atRead history ∧
      view.cut = history.length ∧ view.head = (records history).length ∧ view.floor = image.floor ∧
      target.cut ≤ view.cut ∧ target.floor ≤ view.floor ∧ ViewMetadata view history image.floor ∧
      (view.mine = true → ∃ b, caller = some b ∧ image.promised = some b ∧ image.synced = some b ∧
        (latestSeal history).any (Link.isSeal b) = true) := by
  obtain ⟨sample, seen, exactView, allowed, _⟩ := confirmed_origin answered
  obtain ⟨_, atRead, image, fromInvocation, toResponse, alive, exactSample⟩ := receiptWindow keeper sample seen
  have sampleReachable : Reachable g atRead := ⟨reached.1, reached.2.append fromInvocation⟩
  have exactSample : sample = observeSnapshot image (links known).length := by simpa only [knows] using exactSample
  have exactView : view = Observe.view (links known) caller sample := by simpa only [knows] using exactView
  obtain ⟨committed, cut, head, floor, metadata, mine⟩ := observe_snapshot_view sampleReachable
    (committed_stable knownCommitted fromInvocation) sampleReachable alive (List.Subset.refl _)
    caller sample exactSample
  have bounds := Bool.and_eq_true_iff.mp allowed
  refine ⟨atRead, image, _, fromInvocation, toResponse, alive, rfl, committed,
    exactView ▸ cut, exactView ▸ head, exactView ▸ floor, ?_, ?_, exactView ▸ metadata, exactView ▸ mine⟩
  · exact exactView ▸ of_decide_eq_true (Bool.and_eq_true_iff.mp bounds.1).2
  · exact exactView ▸ of_decide_eq_true bounds.2

theorem confirmable_ballot {state : Observe.State} {target : Observe.Target} {sample : Observe.Sample}
    (ready : Observe.confirmable state target sample = true) :
    sample.promised = target.ballot ∧ sample.synced = target.ballot := by
  have eligible := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ready).1).1).1
  simpa [Observe.eligible] using eligible

/-- A durable sample satisfying a pinned target includes that ballot's Seal.
The first round provides the length bound for the full initial seed. -/
theorem confirmable_sample_has_seal {g : Genesis} {invoked returned atRead : System Payload}
    (reached : Reachable g invoked) {sampling confirming : Observe.State}
    (samplingWindow : ObservationWindow g invoked returned sampling)
    {target : Observe.Target} {b : Ballot} (ballot : target.ballot = some b)
    (pinned : Observe.sampleTarget sampling = some target)
    {keeper : KeeperId} {image : Sigma Payload} {sample : Observe.Sample}
    (started : Steps g invoked atRead) (finished : Steps g atRead returned)
    (live : atRead.images keeper = .live image)
    (exactSample : sample = observeSnapshot image confirming.known.length)
    (ready : Observe.confirmable confirming target sample = true) :
    ∃ (adopted seed : List (Entry Payload)),
      atRead.seed b = some seed ∧ latestSeal (Keeper.committedLog image) = some (ownSeal b adopted) := by
  obtain ⟨firstKeeper, firstSample, firstMatched, _, firstSynced, firstLen⟩ := sample_target_origin pinned
  obtain ⟨_, firstRead, firstImage, firstStarted, firstFinished, firstLive, firstExact⟩ :=
    samplingWindow firstKeeper firstSample firstMatched
  have firstReachable : Reachable g firstRead := ⟨reached.1, reached.2.append firstStarted⟩
  have firstRanked : firstImage.synced = some b := by
    rw [firstExact, ballot] at firstSynced
    exact firstSynced
  obtain ⟨firstSeed, firstInstalled, firstPrefix, _⟩ := ranked_copy_seed firstReachable firstLive firstRanked
  have ranked : image.synced = some b := by
    have actual := (confirmable_ballot ready).2
    rw [exactSample, ballot] at actual
    exact actual
  have atReadReachable : Reachable g atRead := ⟨reached.1, reached.2.append started⟩
  obtain ⟨seed, installed, seeded, issued⟩ := ranked_copy_seed atReadReachable live ranked
  have sameSeed := Option.some.inj ((firstFinished.seed_stable firstInstalled).symm.trans
    (finished.seed_stable installed))
  have fits := reach_copies_agree atReadReachable keeper
  rw [live] at fits
  have committedLength : (Keeper.committedLog image).length = image.cut := by
    simp [Keeper.committedLog, Nat.min_eq_left fits.cutFits]
  have targetCut : target.cut ≤ image.cut := by
    have bound := of_decide_eq_true (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ready).1).2
    rw [exactSample] at bound
    exact bound
  have firstBound : firstSeed.length ≤ target.cut := by
    rw [firstExact] at firstLen
    exact Nat.le_trans firstPrefix.length_le firstLen
  have seedDurable : seed <+: Keeper.committedLog image :=
    List.prefix_of_prefix_length_le seeded (List.take_prefix _ _) (by
      simpa only [committedLength, ← sameSeed] using (Nat.le_trans firstBound targetCut))
  obtain ⟨adopted, latest⟩ := latest_seal_of_seeded_prefix atReadReachable installed seedDurable
    ((List.take_prefix _ _).trans issued)
  exact ⟨adopted, seed, installed, latest⟩

/-- A sealed confirmation includes the Seal from its sampling ballot. Its
mine bit is true exactly when the caller supplied that ballot. -/
theorem confirmed_uses_sampled_seal {g : Genesis} {invoked returned : System Payload}
    (reached : Reachable g invoked) {known : List (Entry Payload)}
    (knownCommitted : Committed g invoked known)
    {sampling confirming : Observe.State} (knows : confirming.known = links known)
    (samplingWindow : ObservationWindow g invoked returned sampling)
    (confirmingWindow : ObservationWindow g invoked returned confirming)
    {target : Observe.Target} {b : Ballot} (ballot : target.ballot = some b)
    (pinned : Observe.sampleTarget sampling = some target)
    {caller : Option Ballot} {keeper : KeeperId} {view : Observe.View}
    (answered : Observe.confirmed confirming caller target = some (keeper, view)) :
    ∃ (atRead : System Payload) (image : Sigma Payload) (adopted : List (Entry Payload)),
      Steps g invoked atRead ∧ Steps g atRead returned ∧ atRead.images keeper = .live image ∧
      latestSeal (Keeper.committedLog image) = some (ownSeal b adopted) ∧
      (view.mine = true ↔ caller = some b) := by
  obtain ⟨sample, matched, computed, ready, _⟩ := confirmed_origin answered
  obtain ⟨_, atRead, image, started, finished, live, exactSample⟩ := confirmingWindow keeper sample matched
  obtain ⟨adopted, _, _, latest⟩ :=
    confirmable_sample_has_seal reached samplingWindow ballot pinned started finished live exactSample ready
  have fields : sample.promised = some b ∧ sample.synced = some b := ballot ▸ confirmable_ballot ready
  have atReadReachable : Reachable g atRead := ⟨reached.1, reached.2.append started⟩
  have fits := reach_copies_agree atReadReachable keeper
  rw [live] at fits
  refine ⟨atRead, image, adopted, started, finished, live, latest, ?_⟩
  have validImage := (reach_copies_valid atReadReachable).1 keeper image live
  have exactChain := reconstruct_cut_chain validImage.2
    (committed_valid atReadReachable (committed_stable knownCommitted started)) fits.cutFits
    (one_history atReadReachable (committed_stable knownCommitted started)
      (keeper_cut_committed (member := ⟨keeper, 0⟩) atReadReachable live))
  have parsed : (Observe.committedChain confirming.known sample).reverse.find? (fun link => match link with
      | .seal .. => true
      | _ => false) = some (ownSeal b adopted) := by
    rw [exactSample, knows, exactChain]
    exact latest
  rw [computed]
  change (caller.any fun owner => sample.promised == some owner && sample.synced == some owner &&
    ((Observe.committedChain confirming.known sample).reverse.find? (fun link => match link with
      | .seal .. => true
      | _ => false)).any (Link.isSeal owner)) = true ↔ _
  rw [fields.1, fields.2, parsed]
  cases caller with
  | none => simp
  | some owner =>
      by_cases same : owner = b
      · subst owner
        simp [Link.isSeal, ownSeal]
      · simp [same, Ne.symm same]

/-- A successful unsealed confirmation observes the initial live image. -/
theorem confirmed_unsealed_view {g : Genesis} {invoked returned : System Payload}
    (reached : Reachable g invoked) {known : List (Entry Payload)}
    (knownCommitted : Committed g invoked known)
    {state : Observe.State} (knows : state.known = links known)
    (receiptWindow : ObservationWindow g invoked returned state)
    {target : Observe.Target} (unsealed : target.ballot = none)
    {caller : Option Ballot} {keeper : KeeperId} {view : Observe.View}
    (answered : Observe.confirmed state caller target = some (keeper, view)) :
    view = ⟨0, 0, 1, none, none, false, false, 0⟩ := by
  obtain ⟨sample, matched, computed, ready, _⟩ := confirmed_origin answered
  obtain ⟨_, atRead, image, started, _, live, exactSample⟩ := receiptWindow keeper sample matched
  have eligible := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ready).1).1).1
  have promise : sample.promised = none := by
    have fields : sample.promised = none ∧ sample.synced = none := by
      simpa [Observe.eligible, unsealed] using eligible
    exact fields.1
  have noPromise : image.promised = none := by
    rw [exactSample] at promise
    exact promise
  have atReadReachable : Reachable g atRead := ⟨reached.1, reached.2.append started⟩
  obtain ⟨empty, floor⟩ := unpromised_copy_empty atReadReachable live noPromise
  have fits := reach_copies_agree atReadReachable keeper
  rw [live] at fits
  have noCut : image.cut = 0 := by
    have bound := fits.cutFits
    simpa [empty] using bound
  have knownBefore := committed_stable knownCommitted started
  have validImage := (reach_copies_valid atReadReachable).1 keeper image live
  have exactChain := reconstruct_cut_chain validImage.2 (committed_valid atReadReachable knownBefore)
    fits.cutFits (one_history atReadReachable knownBefore
      (keeper_cut_committed (member := ⟨keeper, 0⟩) atReadReachable live))
  have noChain : Observe.committedChain state.known sample = [] := by
    rw [exactSample, knows, exactChain]
    simp [Keeper.committedLog, empty, links]
  rw [computed]
  unfold Observe.view
  rw [noChain, exactSample]
  cases caller <;> simp [observeSnapshot, Keeper.committedEnd, Keeper.committedLog, empty, floor, noCut,
    links, records, endSize, noPromise, Keeper.retainedBytes] <;> exact ⟨rfl, by intro _ impossible; cases impossible⟩

/-- Confirmed reads leave a quorum witness for both bounds. A later read
that discovers this ensemble can cross that quorum in its sampling round. -/
theorem confirmed_view_published {g : Genesis} {invoked returned : System Payload}
    (reached : Reachable g invoked) {known : List (Entry Payload)}
    (knownCommitted : Committed g invoked known)
    {state : Observe.State} (knows : state.known = links known) (genesis : state.genesis = g)
    (receiptWindow : ObservationWindow g invoked returned state)
    (caller : Option Ballot) (target : Observe.Target) (keeper : KeeperId) (view : Observe.View)
    (answered : Observe.confirmed state caller target = some (keeper, view)) :
    ∃ history, Committed g returned history ∧ view.cut = history.length ∧
      Quorum (members (gov g history history.length)) (fun member =>
        ∃ (before : System Payload) (image : Sigma Payload), Reachable g before ∧
          before.keepers member = .live image ∧ history <+: Keeper.committedLog image ∧
          view.floor ≤ image.floor ∧ Steps g before returned) := by
  obtain ⟨selected, matched, computed, _, published⟩ := confirmed_origin answered
  obtain ⟨_, atRead, image, started, returnedAfter, arrived, sampled⟩ := receiptWindow keeper selected matched
  let history := Keeper.committedLog image
  have atSample : Reachable g atRead := ⟨reached.1, reached.2.append started⟩
  have after : Reachable g returned := ⟨reached.1, atSample.2.append returnedAfter⟩
  have knownLater := committed_stable knownCommitted (started.append returnedAfter)
  have fromSelected : Committed g returned history :=
    committed_stable (keeper_cut_committed (member := ⟨keeper, 0⟩) atSample arrived) returnedAfter
  have fitting := reach_copies_agree atSample keeper
  rw [arrived] at fitting
  have limit : history.length = image.cut := by simp [history, Keeper.committedLog, Nat.min_eq_left fitting.cutFits]
  have fromImage := (reach_copies_valid atSample).1 keeper image arrived
  have exactChain := reconstruct_cut_chain fromImage.2 (committed_valid after knownLater)
    fitting.cutFits (one_history after knownLater fromSelected)
  have ensemble : Observe.committedEnsemble state selected = gov g history history.length := by
    change (Observe.committedChain state.known selected).foldl applyLink state.genesis.members = _
    rw [sampled, knows, exactChain, genesis, gov, List.take_length]
  have exactCut : selected.cut = history.length := by rw [sampled]; exact limit.symm
  let accepts := fun copy => (Observe.samples state copy).any
    (Observe.confirmable state ⟨target.ballot, selected.cut, selected.floor⟩)
  change Outcome.majority (Observe.committedEnsemble state selected) accepts = true at published
  rw [ensemble] at published
  have forms := of_decide_eq_true published
  refine ⟨history, fromSelected, computed ▸ exactCut, accepts ∘ Member.keeper, ?_, ?_⟩
  · simpa only [Majority, members, Outcome.keepers, List.length_map, List.countP_map,
      Function.comp_def] using forms
  · intro member _ counted
    change (Observe.samples state member.keeper).any
      (Observe.confirmable state ⟨target.ballot, selected.cut, selected.floor⟩) = true at counted
    cases matchedCopy : Observe.samples state member.keeper with
    | none => simp [matchedCopy] at counted
    | some sample =>
        have checked : Observe.confirmable state ⟨target.ballot, selected.cut, selected.floor⟩ sample = true := by
          simpa only [matchedCopy, Option.any_some] using counted
        have covers : selected.cut ≤ sample.cut :=
          of_decide_eq_true (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp checked).1).2
        have floorCovers : selected.floor ≤ sample.floor := of_decide_eq_true (Bool.and_eq_true_iff.mp checked).2
        obtain ⟨_, atCopy, stored, began, completed, alive, exactSample⟩ :=
          receiptWindow member.keeper sample matchedCopy
        have atSupport : Reachable g atCopy := ⟨reached.1, reached.2.append began⟩
        have support := committed_stable (keeper_cut_committed (member := member) atSupport alive) completed
        have fits := reach_copies_agree atSupport member.keeper
        rw [alive] at fits
        have enough : sample.cut = (Keeper.committedLog stored).length := by
          rw [exactSample]
          simp [observeSnapshot, Keeper.committedLog, Nat.min_eq_left fits.cutFits]
        rw [exactCut, enough] at covers
        have agrees := one_history after fromSelected support
        have retains : history <+: Keeper.committedLog stored := by
          rcases agrees with included | reverse
          · exact included
          · exact List.prefix_of_prefix_length_le List.prefix_rfl reverse covers
        have floorRetained : view.floor ≤ stored.floor := by
          rw [computed]
          change selected.floor ≤ stored.floor
          rw [exactSample] at floorCovers
          exact floorCovers
        exact ⟨atCopy, stored, atSupport, alive, retains, floorRetained, completed⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- A later confirming read preserves a previously confirmed cut once its
sampling round has named the earlier publication ensemble. Discovery can
supply that ensemble from a committed lower bound. -/
theorem confirmed_view_monotone {g : Genesis} {firstInvoked firstReturned nextInvoked nextReturned : System Payload}
    (reached : Reachable g firstInvoked) (interval : Steps g firstReturned nextInvoked)
    {known : List (Entry Payload)} (knownCommitted : Committed g firstInvoked known)
    {first sampling confirming : Observe.State} (knows : first.known = links known) (genesis : first.genesis = g)
    (firstWindow : ObservationWindow g firstInvoked firstReturned first)
    (samplingWindow : ObservationWindow g nextInvoked nextReturned sampling)
    {caller laterCaller : Option Ballot} {earlierTarget target : Observe.Target} {oldKeeper newKeeper : KeeperId}
    {earlier later : Observe.View}
    (firstAnswer : Observe.confirmed first caller earlierTarget = some (oldKeeper, earlier))
    (pinned : Observe.sampleTarget sampling = some target)
    (nextAnswer : Observe.confirmed confirming laterCaller target = some (newKeeper, later))
    (discovered : ∀ history, Committed g firstReturned history → history.length = earlier.cut →
      gov g history history.length ∈ Observe.required sampling) : earlier.cut ≤ later.cut := by
  obtain ⟨history, chosen, exactCut, quorate⟩ := confirmed_view_published reached knownCommitted knows genesis
    firstWindow caller earlierTarget oldKeeper earlier firstAnswer
  have published : Quorum (members (gov g history history.length)) (fun member =>
      ∃ (before : System Payload) (image : Sigma Payload), Reachable g before ∧
        before.keepers member = .live image ∧ history <+: Keeper.committedLog image ∧ Steps g before nextInvoked) :=
    quorate.mono fun _ _ ⟨atCopy, image, live, stored, holds, _, completed⟩ =>
      ⟨atCopy, image, live, stored, holds, completed.append interval⟩
  rw [exactCut]
  apply confirmed_covers_prior_cut pinned nextAnswer (discovered history chosen exactCut.symm) published
  intro keeper sample matched
  obtain ⟨contacted, sampled, image, started, _, stored, measured⟩ := samplingWindow keeper sample matched
  exact ⟨contacted, sampled, image, started, stored, measured⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel.System

set_option warningAsError true

open Keeper DurableAcceptor

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def PinnedLog (s : System Payload) (keeper : KeeperId) (b : Ballot)
    (promisedLog : List (Entry Payload)) : Prop :=
  match s.images keeper with
  | .live image => ∃ current, image.promised = some current ∧ BallotLE b current ∧
      (current = b → image.log = promisedLog)
  | .gone | .departed _ => True
  | .absent => False

private theorem pinned_log_step {g : Genesis} {s t : System Payload}
    (reached : Reachable g s) (edge : Next g s t) {keeper : KeeperId} {b : Ballot} {log : List (Entry Payload)}
    (pinned : PinnedLog s keeper b log) (unseeded : s.seed b = none) : PinnedLog t keeper b log := by
  cases edge with
  | deliver message pending =>
      by_cases route : keeper = message.context.keeper
      · subst keeper
        unfold PinnedLog at pinned ⊢
        cases live : s.images message.context.keeper with
        | absent => simp only [live] at pinned
        | gone =>
            simp [System.deliver, System.replace, Delivery.step, live, Keeper.step_gone]
        | departed chain =>
            simp [System.deliver, System.replace, Delivery.step, live, Keeper.step_departed]
        | live image =>
            simp only [live] at pinned
            obtain ⟨prior, promised, bound, unchanged⟩ := pinned
            have updates := Keeper.step_changes image message.request message.context
            have result : (s.deliver message).images message.context.keeper =
                (Keeper.step (.live image) message.request message.context).1 := by
              simp [System.deliver, System.replace, Delivery.step, live]
            rw [result]
            generalize isAfter : (Keeper.step (.live image) message.request message.context).1 = after
            rw [isAfter] at updates
            generalize sent : message.request = request at updates
            cases updates with
            | unchanged request => exact ⟨prior, promised, bound, unchanged⟩
            | promise next guard auth fence =>
                have moves := ballot_le_of_fence (promised ▸ fence)
                refine ⟨next, rfl, ballot_trans bound moves, ?_⟩
                intro same
                subst next
                have tie := Nat.le_antisymm bound.1 moves.1
                exact unchanged (bound.2 tie).symm
            | accept current start entries cut floor plan auth accepted _ _ _ _ _ _ =>
                refine ⟨current, accepted, ?_, ?_⟩
                · have same := Option.some.inj (promised.symm.trans accepted)
                  exact same ▸ bound
                · intro equal
                  subst current
                  have allowed := pending_admitted reached message pending
                  unfold CanSend at allowed
                  rw [sent] at allowed
                  have offered : (s.seed b).isSome = true := allowed.1
                  simp [unseeded] at offered
            | trim => exact ⟨prior, promised, bound, unchanged⟩
            | discard => trivial
      · have retained : (s.deliver message).images keeper = s.images keeper := by
          simp [System.deliver, System.replace, route]
        simpa only [PinnedLog, retained] using pinned
  | lose member =>
      by_cases same : keeper = member.keeper
      · simp [PinnedLog, System.lose, System.replace, same]
      · simpa only [PinnedLog, System.lose, System.replace, ite_eq_right same] using pinned
  | wipe retired =>
      by_cases same : keeper = retired
      · simp [PinnedLog, System.wipe, same]
      · simpa only [PinnedLog, System.wipe, ite_eq_right same] using pinned
  | _ => exact pinned

/-- During fresh recovery the promised ballot cannot yet accept. A later
matching Fetch therefore reads the Promise's exact log, even across a
reordered or delayed delivery. A keeper that disappears cannot rejoin. -/
theorem fresh_promise_pins_fetch_log {g : Genesis} {s t : System Payload}
    (reached : Reachable g s) (steps : Steps g s t) {keeper : KeeperId} {b : Ballot}
    {snapshot fetched : Sigma Payload} (saved : s.images keeper = .live snapshot)
    (granted : snapshot.promised = some b) (source : t.images keeper = .live fetched)
    (stillPromised : fetched.promised = some b) (fresh : t.seed b = none) : fetched.log = snapshot.log := by
  have atPromise : PinnedLog s keeper b snapshot.log := by
    unfold PinnedLog
    rw [saved]
    exact ⟨b, granted, ballot_refl _, fun _ => rfl⟩
  have after : PinnedLog t keeper b snapshot.log := by
    clear source stillPromised
    induction steps with
    | refl => exact atPromise
    | next earlier next ih =>
        rename_i prior following
        have unseeded : prior.seed b = none := by
          cases seeded : prior.seed b with
          | none => rfl
          | some seed =>
              have retained := next.seed_stable seeded
              rw [fresh] at retained
              contradiction
        exact pinned_log_step ⟨reached.1, reached.2.append earlier⟩ next (ih unseeded) unseeded
  unfold PinnedLog at after
  rw [source] at after
  obtain ⟨current, promised, _, agrees⟩ := after
  exact agrees (Option.some.inj (promised.symm.trans stillPromised))

/-- Matched Fetch pages extend precisely the promised prefix. Repeating
this step through the grant's recorded length gives the full election copy. -/
theorem fresh_fetch_extends_snapshot {g : Genesis} {s t : System Payload}
    (reached : Reachable g s) (steps : Steps g s t) {keeper : KeeperId} {b : Ballot}
    {snapshot fetched : Sigma Payload} (saved : s.images keeper = .live snapshot)
    (granted : snapshot.promised = some b) (source : t.images keeper = .live fetched)
    (stillPromised : fetched.promised = some b) (fresh : t.seed b = none)
    (start limit : Nat) (ctx : Ctx) (auth : Authorized ctx b)
    {collected page : List (Entry Payload)} (prefixMatches : collected = snapshot.log.take start)
    (reply : (Keeper.step (.live fetched) (.fetch b start limit) ctx).2.1 = .entries start page) :
    collected ++ page = snapshot.log.take (start + limit) := by
  have same := fresh_promise_pins_fetch_log reached steps saved granted source stillPromised fresh
  rw [Keeper.fetch_exact fetched b start limit ctx auth stillPromised] at reply
  have entries := (KReply.entries.inj reply).2
  rw [prefixMatches, ← entries, same, List.take_add]

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type}

/-- The learner-first send rule makes successful reconfiguration cover the
link on the learner itself. A reconfiguration can still publish after that
copy is lost under the stated loss bound. -/
theorem reconfigure_chosen_through_learner {g : Genesis} {s : System Payload} {b : Ballot}
    {basis : List (Entry Payload)} {epoch size slot : Nat} {incoming : Member} {zone : Zone} {rosterAt : Nat}
    (chosen : Chosen g s b (basis ++ [.link (.reconfigure epoch size slot incoming zone rosterAt)]))
    (peerWaited : ∀ (d : Delivery Payload), d ∈ s.delivered → d.message.context.keeper ≠ incoming.keeper →
      DeliveryAcceptanceAt d d.message.context.keeper b
        (basis ++ [.link (.reconfigure epoch size slot incoming zone rosterAt)]) →
      AcceptedCopy s incoming b (basis ++ [.link (.reconfigure epoch size slot incoming zone rosterAt)])) :
    AcceptedCopy s incoming b (basis ++ [.link (.reconfigure epoch size slot incoming zone rosterAt)]) := by
  have quorum := PrefixAgreement.final_quorum chosen (by simp)
  obtain ⟨member, _, ⟨_, ⟨d, recorded, vote⟩, included⟩, _⟩ := quorum_overlap quorum quorum
  obtain ⟨route, start, entries, cut, floor, length, image, sent, stored, alive, _, exactLog⟩ := vote
  let history : List (Entry Payload) := basis ++ [.link (.reconfigure epoch size slot incoming zone rosterAt)]
  have exactCopy : DeliveryAcceptanceAt d d.message.context.keeper b history :=
    ⟨rfl, start, entries, cut, floor, length, image, sent, stored, alive, exactLog ▸ included⟩
  by_cases learner : d.message.context.keeper = incoming.keeper
  · exact ⟨d, recorded, learner ▸ exactCopy⟩
  · exact peerWaited d recorded learner exactCopy

end Logkeeper.Kernel.System

namespace Logkeeper.Kernel.System

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private theorem earlier_issuer_of_seed_prefix {g : Genesis} {s : System Payload}
    {ballot : Ballot} {seed cut : List (Entry Payload)} (reached : Reachable g s)
    (installed : s.seed ballot = some seed) (inSeed : cut <+: seed)
    (shorter : cut.length < seed.length) (nonempty : cut ≠ []) :
    ∃ earlier, earlier.epoch < ballot.epoch ∧ cut <+: s.issued earlier := by
  have fits : cut.length ≤ seed.dropLast.length := by
    rw [List.length_dropLast]
    omega
  have adopted := List.prefix_of_prefix_length_le inSeed (List.dropLast_prefix _) fits
  rcases seed_issued reached installed with empty | ⟨earlier, below, explains⟩
  · exact False.elim (nonempty (List.eq_nil_of_prefix_nil (empty ▸ adopted)))
  · exact ⟨earlier, below, adopted.trans explains⟩

private theorem issued_seal_cut_is_seed {g : Genesis} {s : System Payload} (reached : Reachable g s)
    (basis : List (Entry Payload)) (epoch size proposal : Nat) (tenure : Tenure) (ballot : Ballot)
    (issued : basis ++ [.link (.seal epoch size proposal tenure)] <+: s.issued ballot) :
    ∃ owner, s.seed owner = some (basis ++ [.link (.seal epoch size proposal tenure)]) ∧
      Link.seal epoch size proposal tenure = ownSeal owner basis := by
  let marker := Link.seal epoch size proposal tenure
  let cut := basis ++ [.link marker]
  have origin : ∀ bound (b : Ballot), b.epoch = bound → cut <+: s.issued b →
      ∃ owner, s.seed owner = some cut ∧ marker = ownSeal owner basis := by
    intro bound
    induction bound using Nat.strongRecOn with
    | ind bound previous =>
      intro b epochOf found
      cases installed : s.seed b with
      | none =>
        have length := found.length_le
        rw [issued_only_after_seal reached b installed] at length
        simp [cut] at length
      | some seed =>
        obtain ⟨tail, queue, clean⟩ := issued_seed_tail reached installed
        have lastCut : cut[basis.length]? = some (.link marker) := by
          change (basis ++ [.link marker])[basis.length]? = _
          rw [List.getElem?_append_right (Nat.le_refl _)]
          simp
        have lastQueue := prefix_item found lastCut
        have within : basis.length < seed.length := by
          apply Nat.lt_of_not_ge
          intro beyond
          rw [queue, List.getElem?_append_right beyond] at lastQueue
          exact clean epoch size proposal tenure (List.mem_of_getElem? lastQueue)
        have cutFits : cut.length ≤ seed.length := by simpa [cut] using Nat.succ_le_of_lt within
        have seedPrefix : seed <+: s.issued b := queue ▸ List.prefix_append _ _
        have inSeed := List.prefix_of_prefix_length_le found seedPrefix cutFits
        by_cases inherited : cut.length < seed.length
        · obtain ⟨older, lower, explains⟩ :=
            earlier_issuer_of_seed_prefix reached installed inSeed inherited (by simp [cut])
          exact previous older.epoch (epochOf ▸ lower) older rfl explains
        · have same := inSeed.eq_of_length (Nat.le_antisymm cutFits (Nat.le_of_not_gt inherited))
          obtain ⟨round, shape⟩ := seed_has_round reached b seed installed
          have exactCut : basis ++ [.link marker] = round.adopted ++ [.link (ownSeal b round.adopted)] :=
            same.trans shape
          have sameBasis : basis = round.adopted := by
            simpa using congrArg List.dropLast exactCut
          have own : marker = ownSeal b basis := by
            rw [sameBasis]
            simpa only [sameBasis, List.append_cancel_left_eq, List.cons.injEq, Entry.link.injEq, and_true]
              using exactCut
          exact ⟨b, same.symm ▸ installed, own⟩
  exact origin ballot.epoch ballot rfl issued

private theorem chosen_in_issue_queue {g : Genesis} {s : System Payload} {ballot : Ballot}
    {history : List (Entry Payload)} (reached : Reachable g s) (choice : Chosen g s ballot history)
    (nonempty : history ≠ []) : history <+: s.issued ballot := by
  have quorum := PrefixAgreement.final_quorum choice nonempty
  obtain ⟨_, _, ⟨_, held, includes⟩, _⟩ := quorum_overlap quorum quorum
  obtain ⟨_, _, _, queue⟩ := votes_follow_issuer reached held
  exact includes.trans queue

/-- The committed cut ending at a Seal is exactly the seed of its issuing
ballot, even when another ballot first chose that cut during recovery. -/
theorem committed_seal_cut_is_seed {g : Genesis} {s : System Payload} (reached : Reachable g s)
    (basis : List (Entry Payload)) (epoch size proposal : Nat) (tenure : Tenure)
    (committed : Committed g s (basis ++ [.link (.seal epoch size proposal tenure)])) :
    ∃ owner, s.seed owner = some (basis ++ [.link (.seal epoch size proposal tenure)]) ∧
      Link.seal epoch size proposal tenure = ownSeal owner basis := by
  obtain ⟨ballot, choice⟩ := committed
  exact issued_seal_cut_is_seed reached basis epoch size proposal tenure ballot
    (chosen_in_issue_queue reached choice (by simp))

private theorem committed_entry_after_seed_issuer {g : Genesis} {s : System Payload}
    (reached : Reachable g s) (basis : List (Entry Payload)) (entry : Entry Payload)
    (notSeal : ∀ b (history : List (Entry Payload)), entry ≠ .link (ownSeal b history))
    {ballot : Ballot} (committed : Chosen g s ballot (basis ++ [entry])) :
    ∃ owner seed, s.seed owner = some seed ∧ seed <+: basis ∧
      basis ++ [entry] <+: s.issued owner ∧ owner.epoch ≤ ballot.epoch := by
  let cut := basis ++ [entry]
  have origin : ∀ bound (b : Ballot), b.epoch = bound → cut <+: s.issued b →
      ∃ (owner : Ballot) (seed : List (Entry Payload)), s.seed owner = some seed ∧ seed <+: basis ∧
        cut <+: s.issued owner ∧ owner.epoch ≤ bound := by
    intro bound
    induction bound using Nat.strongRecOn with
    | ind bound previous =>
      intro b epochOf found
      cases installed : s.seed b with
      | none =>
        have length := found.length_le
        rw [issued_only_after_seal reached b installed] at length
        simp [cut] at length
      | some seed =>
        obtain ⟨tail, queue, _⟩ := issued_seed_tail reached installed
        have seedPrefix : seed <+: s.issued b := queue ▸ List.prefix_append _ _
        by_cases inherited : cut.length < seed.length
        · have inSeed := List.prefix_of_prefix_length_le found seedPrefix (Nat.le_of_lt inherited)
          obtain ⟨older, below, explains⟩ :=
            earlier_issuer_of_seed_prefix reached installed inSeed inherited (by simp [cut])
          have lower : older.epoch < bound := epochOf ▸ below
          obtain ⟨owner, before, put, prior, issued, age⟩ := previous older.epoch lower older rfl explains
          exact ⟨owner, before, put, prior, issued, Nat.le_trans age (Nat.le_of_lt lower)⟩
        · have different : cut.length ≠ seed.length := by
            intro equal
            have same := (List.prefix_of_prefix_length_le found seedPrefix (Nat.le_of_eq equal)).eq_of_length equal
            obtain ⟨round, shape⟩ := seed_has_round reached b seed installed
            have last := congrArg List.getLast? (same.trans shape)
            exact notSeal b round.adopted (by simpa [cut, SealRound.history] using last)
          have seedFits : seed.length ≤ basis.length := by
            simp [cut] at inherited different
            omega
          have basisInQueue : basis <+: s.issued b := (List.prefix_append basis [entry]).trans found
          exact ⟨b, seed, installed, List.prefix_of_prefix_length_le seedPrefix basisInQueue seedFits,
            found, Nat.le_of_eq epochOf⟩
  exact origin ballot.epoch ballot rfl (chosen_in_issue_queue reached committed (by simp [cut]))

/-- Trace an adopted record through the earlier seed copies to the ballot
that issued it. That ballot's whole seed precedes the record. -/
theorem committed_record_issuer {g : Genesis} {s : System Payload}
    (reached : Reachable g s) (basis : List (Entry Payload)) (payload : Payload)
    {ballot : Ballot} (committed : Chosen g s ballot (basis ++ [.record payload])) :
    ∃ owner seed, s.seed owner = some seed ∧ seed <+: basis ∧
      basis ++ [.record payload] <+: s.issued owner ∧ owner.epoch ≤ ballot.epoch :=
  committed_entry_after_seed_issuer reached basis (.record payload) (fun _ _ impossible => by cases impossible) committed

/-- The epoch on a chosen End names its issuing ballot, even after a later
Seal adopts the terminal cut. -/
theorem committed_end_issuer {g : Genesis} {s : System Payload}
    (reached : Reachable g s) (basis : List (Entry Payload)) (epoch size : Nat)
    {ballot : Ballot} (committed : Chosen g s ballot (basis ++ [.link (.end_ epoch size)])) :
    ∃ owner seed, s.seed owner = some seed ∧ seed <+: basis ∧
      basis ++ [.link (.end_ epoch size)] <+: s.issued owner ∧ owner.epoch = epoch := by
  obtain ⟨owner, seed, installed, prior, issued, _⟩ := committed_entry_after_seed_issuer
    reached basis (.link (.end_ epoch size)) (fun _ _ impossible => by cases impossible) committed
  have basisPrefix := List.prefix_append basis ([.link (.end_ epoch size)] : List (Entry Payload))
  obtain ⟨_, latest⟩ := latest_seal_of_seeded_prefix reached installed prior (basisPrefix.trans issued)
  have valid := committed_valid reached ⟨ballot, committed⟩
  have basisEpoch := (valid.prefix basisPrefix).latest_seal_epoch
  rw [latest] at basisEpoch
  have ending : chainEpoch (links basis) = some epoch := (committed_last_link_valid reached ⟨ballot, committed⟩).2.1
  have ownEpoch : owner.epoch = epoch := Option.some.inj (basisEpoch.trans ending)
  exact ⟨owner, seed, installed, prior, issued, ownEpoch⟩

/-- A committed Seal link identifies its unique ballot through the installed
seed, including when a later ballot copied that link during recovery. -/
theorem committed_seal_owner_prefix {g : Genesis} {s : System Payload} {history : List (Entry Payload)}
    (reached : Reachable g s) (committed : Committed g s history) (epoch size proposal : Nat)
    (tenure : Tenure) (present : Link.seal epoch size proposal tenure ∈ links history) :
    ∃ owner seed, s.seed owner = some seed ∧
      (Link.seal epoch size proposal tenure).isSeal owner = true ∧ seed <+: history := by
  obtain ⟨entry, present, picked⟩ := List.mem_filterMap.mp present
  have contains : Entry.link (.seal epoch size proposal tenure) ∈ history := by
    cases entry with
    | record => contradiction
    | link link => exact Option.some.inj picked ▸ present
  obtain ⟨basis, tail, whole⟩ := List.append_of_mem contains
  have part : basis ++ [.link (.seal epoch size proposal tenure)] <+: history := by
    refine ⟨tail, ?_⟩
    rw [whole, List.append_assoc]
    rfl
  obtain ⟨owner, installed, own⟩ :=
    committed_seal_cut_is_seed reached basis epoch size proposal tenure (committed.prefix part)
  have binds : (Link.seal epoch size proposal tenure).isSeal owner = true := by
    rw [own]
    simp [ownSeal, Link.isSeal]
  exact ⟨owner, _, installed, binds, part⟩

theorem committed_seal_owner {g : Genesis} {s : System Payload} {history : List (Entry Payload)}
    (reached : Reachable g s) (committed : Committed g s history) (epoch size proposal : Nat)
    (tenure : Tenure) (present : Link.seal epoch size proposal tenure ∈ links history) :
    ∃ owner seed, s.seed owner = some seed ∧ (Link.seal epoch size proposal tenure).isSeal owner = true := by
  obtain ⟨owner, seed, installed, binds, _⟩ :=
    committed_seal_owner_prefix reached committed epoch size proposal tenure present
  exact ⟨owner, seed, installed, binds⟩

theorem seal_link_has_one_owner {g : Genesis} {s : System Payload} {a b : Ballot}
    {seedA seedB : List (Entry Payload)} (reached : Reachable g s)
    (first : s.seed a = some seedA) (second : s.seed b = some seedB)
    (epoch size proposal : Nat) (tenure : Tenure)
    (markA : (Link.seal epoch size proposal tenure).isSeal a = true)
    (markB : (Link.seal epoch size proposal tenure).isSeal b = true) : a = b := by
  have epochA := (of_decide_eq_true markA).1
  have epochB := (of_decide_eq_true markB).1
  exact one_owner_per_epoch reached first second (epochA.symm.trans epochB)

/-- Extending a verified committed cut preserves an excluding Seal. A later
Seal either belongs to the same ballot or excludes at a strictly higher epoch. -/
theorem committed_seal_exclusion_monotone {g : Genesis} {s : System Payload}
    {known history seed : List (Entry Payload)} {prior requested : Ballot} {reference : Link}
    (reached : Reachable g s) (committed : Committed g s history) (covered : known <+: history)
    (listed : reference ∈ links known) (installed : s.seed prior = some seed)
    (owns : reference.isSeal prior = true)
    (excludes : requested.epoch < prior.epoch ∨ (requested.epoch = prior.epoch ∧ requested ≠ prior)) :
    ∃ (current : Ballot) (sealed : List (Entry Payload)) (link : Link),
      latestSeal history = some link ∧ s.seed current = some sealed ∧ link.isSeal current = true ∧
      (requested.epoch < current.epoch ∨ (requested.epoch = current.epoch ∧ requested ≠ current)) := by
  have referenceEpoch : reference.epoch = prior.epoch := by
    cases reference with
    | «seal» => exact (of_decide_eq_true owns).1
    | reconfigure | end_ => contradiction
  have valid := committed_valid reached committed
  obtain ⟨latest, chainEpoch, progresses⟩ := final_epoch_bounds_links valid reference ((links_prefix covered).subset listed)
  have exactEpoch := valid.latest_seal_epoch
  rw [chainEpoch] at exactEpoch
  cases chosen : latestSeal history with
  | none => rw [chosen] at exactEpoch; contradiction
  | some link =>
      obtain ⟨epoch, size, proposal, tenure, rfl⟩ := latest_seal_shape chosen
      have topEpoch : epoch = latest := by
        rw [chosen] at exactEpoch
        exact Option.some.inj exactEpoch
      have member := List.mem_reverse.mp (List.mem_of_find?_eq_some chosen)
      obtain ⟨current, currentSeed, seeded, winner⟩ := committed_seal_owner reached committed epoch size proposal tenure member
      have ownerEpoch : epoch = current.epoch := (of_decide_eq_true winner).1
      have higher : prior.epoch ≤ current.epoch := by rwa [referenceEpoch, ← topEpoch, ownerEpoch] at progresses
      refine ⟨current, currentSeed, _, rfl, seeded, winner, ?_⟩
      rcases Nat.lt_or_eq_of_le higher with strict | sameEpoch
      · rcases excludes with earlier | ⟨equal, _⟩
        · exact .inl (Nat.lt_trans earlier strict)
        · exact .inl (equal ▸ strict)
      · exact one_owner_per_epoch reached installed seeded sameEpoch ▸ excludes

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem committed_length_bounded (g : Genesis) (s : System Payload) :
    ∃ bound : Nat, ∀ history, Committed g s history → history.length ≤ bound := by
  let lengthOf := fun d : Delivery Payload => match d.after with
    | .live image => image.log.length
    | _ => 0
  refine ⟨s.delivered.foldl (fun low d => max low (lengthOf d)) 0, ?_⟩
  intro history committed
  by_cases empty : history = []
  · simp [empty]
  · obtain ⟨_, chosen⟩ := committed
    have quorum := PrefixAgreement.final_quorum chosen empty
    obtain ⟨_, _, ⟨_, ⟨d, recorded, vote⟩, included⟩, _⟩ := quorum_overlap quorum quorum
    obtain ⟨_, _, _, _, _, _, image, _, _, copied, _, rawLog⟩ := vote
    have measured : lengthOf d = image.log.length := by simp [lengthOf, copied]
    exact Nat.le_trans ((rawLog ▸ included).length_le)
      (measured ▸ ((fold_max_covers s.delivered lengthOf 0).2 d recorded))

/-- Every reachable state's committed histories have one maximal prefix.
Its length is bounded by the finite durable delivery history. -/
theorem exists_committed_tip {g : Genesis} {s : System Payload} (reached : Reachable g s) :
    ∃ tip, Committed g s tip ∧ ∀ history, Committed g s history → history <+: tip := by
  classical
  have longest (bound : Nat) : (∀ history, Committed g s history → history.length ≤ bound) →
      ∃ tip, Committed g s tip ∧ ∀ history, Committed g s history → history.length ≤ tip.length := by
    induction bound with
    | zero =>
        intro sizes
        exact ⟨[], ⟨_, .empty ⟨0, 0, 0, .writer⟩⟩, fun history h => sizes history h⟩
    | succ limit prior =>
        intro sizes
        by_cases top : ∃ history, Committed g s history ∧ history.length = limit + 1
        · obtain ⟨tip, chosen, size⟩ := top
          refine ⟨tip, chosen, fun history h => ?_⟩
          rw [size]
          exact sizes history h
        · apply prior
          intro history chosen
          have limitLength := sizes history chosen
          have below : history.length ≠ limit + 1 := fun same => top ⟨history, chosen, same⟩
          omega
  obtain ⟨bound, sizes⟩ := committed_length_bounded g s
  obtain ⟨tip, committed, maximal⟩ := longest bound sizes
  refine ⟨tip, committed, ?_⟩
  intro history chosen
  rcases one_history reached chosen committed with earlier | later
  · exact earlier
  · exact (later.eq_of_length_le (maximal history chosen)).symm ▸ List.prefix_rfl

noncomputable def committedTip {g : Genesis} {s : System Payload} (reached : Reachable g s) : List (Entry Payload) :=
  Classical.choose (exists_committed_tip reached)

theorem committed_tip_spec {g : Genesis} {s : System Payload} (reached : Reachable g s) :
    Committed g s (committedTip reached) ∧
      ∀ history, Committed g s history → history <+: committedTip reached :=
  Classical.choose_spec (exists_committed_tip reached)

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem initial_committed_empty {g : Genesis} {history : List (Entry Payload)}
    (committed : Committed g (initial : System Payload) history) : history = [] := by
  by_cases nonempty : history = []
  · exact nonempty
  exfalso
  obtain ⟨_, chosen⟩ := committed
  have quorum := PrefixAgreement.final_quorum chosen nonempty
  obtain ⟨_, _, ⟨_, ⟨_, recorded, _⟩, _⟩, _⟩ := quorum_overlap quorum quorum
  exact List.not_mem_nil recorded

omit [DecidableEq Payload] [PayloadSize Payload] in
/-- When a new delivery is needed for a choice, it is a durable vote for
some prefix of that choice. Prior choices can use all of their old votes. -/
theorem choice_depends_on_new_vote {g : Genesis} {s t : System Payload} {receipt : Delivery Payload}
    (added : ∀ delivery ∈ t.delivered, delivery ∈ s.delivered ∨ delivery = receipt)
    {ballot : Ballot} {history : List (Entry Payload)} (chosen : Chosen g t ballot history) :
    Chosen g s ballot history ∨ ∃ b log prefixCut, prefixCut <+: history ∧ 0 < prefixCut.length ∧
      prefixCut <+: log ∧ DeliveryVoteAt receipt receipt.message.context.keeper b log := by
  classical
  induction chosen with
  | empty ballot => exact .inl (.empty ballot)
  | @extend _ current basis entry _ ordered supports prior =>
      rcases prior with oldPrefix | ⟨b, log, prefixCut, included, nonempty, holds, voted⟩
      · by_cases used : ∃ b log prefixCut, prefixCut <+: basis ++ [entry] ∧ 0 < prefixCut.length ∧
            prefixCut <+: log ∧ DeliveryVoteAt receipt receipt.message.context.keeper b log
        · exact .inr used
        · refine .inl (.extend oldPrefix ordered fun ensemble named => ?_)
          apply (supports ensemble named).mono
          intro member _ witness
          obtain ⟨log, ⟨delivery, seen, voted⟩, stores⟩ := witness
          rcases added delivery seen with earlier | rfl
          · exact ⟨log, ⟨delivery, earlier, voted⟩, stores⟩
          · exact False.elim (used ⟨current, log, basis ++ [entry], List.prefix_rfl, by simp, stores, rfl, voted.2⟩)
      · exact .inr ⟨b, log, prefixCut, included.trans (List.prefix_append _ _), nonempty, holds, voted⟩

theorem Next.new_commit_from_vote {g : Genesis} {s t : System Payload} {history : List (Entry Payload)}
    (step : Next g s t) (fresh : ¬ Committed g s history) (committed : Committed g t history) :
    ∃ (message : Message Payload) (ballot : Ballot) (log prefixCut : List (Entry Payload)),
      message ∈ s.net ∧ t = s.deliver message ∧ prefixCut <+: history ∧ 0 < prefixCut.length ∧ prefixCut <+: log ∧
      DeliveryVoteAt (Delivery.step message (s.images message.context.keeper)) message.context.keeper ballot log := by
  obtain ⟨current, chosen⟩ := committed
  have preserved (same : t.delivered = s.delivered) : False :=
    fresh ⟨current, chosen_of_deliveries (fun _ found => same ▸ found) chosen⟩
  cases step <;> try exact False.elim (preserved rfl)
  rename_i message pending
  let receipt := Delivery.step message (s.images message.context.keeper)
  have added : ∀ delivery ∈ (s.deliver message).delivered, delivery ∈ s.delivered ∨ delivery = receipt := fun _ seen =>
    (List.mem_cons.mp seen).symm
  rcases choice_depends_on_new_vote added chosen with earlier | ⟨ballot, log, prefixCut, prefixOf, positive, holds, vote⟩
  · exact False.elim (fresh ⟨current, earlier⟩)
  · exact ⟨message, ballot, log, prefixCut, pending, rfl, prefixOf, positive, holds, vote⟩

theorem Steps.first_commit_vote {g : Genesis} {s t : System Payload} {history : List (Entry Payload)}
    (steps : Steps g s t) (fresh : ¬ Committed g s history) (committed : Committed g t history) :
    ∃ (before : System Payload) (message : Message Payload) (ballot : Ballot) (log prefixCut : List (Entry Payload)),
      Steps g s before ∧ ¬ Committed g before history ∧ message ∈ before.net ∧
      Committed g (before.deliver message) history ∧ Steps g (before.deliver message) t ∧
      prefixCut <+: history ∧ 0 < prefixCut.length ∧ prefixCut <+: log ∧
      DeliveryVoteAt (Delivery.step message (before.images message.context.keeper)) message.context.keeper ballot log := by
  classical
  induction steps with
  | refl => exact False.elim (fresh committed)
  | @next prior _ elapsed edge ih =>
      by_cases wasCommitted : Committed g prior history
      · obtain ⟨before, message, ballot, log, prefixCut, toBefore, notYet, pending, chosen, after, cut, positive, held, vote⟩ :=
          ih wasCommitted
        exact ⟨before, message, ballot, log, prefixCut, toBefore, notYet, pending, chosen, .next after edge,
          cut, positive, held, vote⟩
      · obtain ⟨message, ballot, log, prefixCut, pending, rfl, cut, positive, held, vote⟩ :=
          edge.new_commit_from_vote wasCommitted committed
        exact ⟨prior, message, ballot, log, prefixCut, elapsed, wasCommitted, pending, committed, .refl _,
          cut, positive, held, vote⟩

theorem committed_tip_of_same_deliveries {g : Genesis} {s t : System Payload}
    (before : Reachable g s) (after : Reachable g t) (same : s.delivered = t.delivered) :
    committedTip before = committedTip after := by
  obtain ⟨priorBallot, prior⟩ := (committed_tip_spec before).1
  obtain ⟨laterBallot, later⟩ := (committed_tip_spec after).1
  have forward : s.delivered ⊆ t.delivered := by rw [same]; exact List.Subset.refl _
  have backward : t.delivered ⊆ s.delivered := by rw [same]; exact List.Subset.refl _
  have prefixForward := (committed_tip_spec after).2 _ ⟨priorBallot, chosen_of_deliveries forward prior⟩
  have prefixBackward := (committed_tip_spec before).2 _ ⟨laterBallot, chosen_of_deliveries backward later⟩
  exact prefixForward.eq_of_length_le prefixBackward.length_le

theorem committed_tip_grows {g : Genesis} {s t : System Payload} (before : Reachable g s)
    (after : Reachable g t) (elapsed : Steps g s t) : committedTip before <+: committedTip after :=
  (committed_tip_spec after).2 _ (committed_stable (committed_tip_spec before).1 elapsed)

end Logkeeper.Kernel.System
