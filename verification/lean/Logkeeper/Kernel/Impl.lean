import Logkeeper.Kernel.Laws
import Logkeeper.Kernel.Holder
import Logkeeper.Kernel.Seal

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type}

/-- What the driver knows from matching durable responses to this holder's
tickets. An accepted storage fragment can serve as an anchor. Only a
response covering the holder's own Seal supplies a vote. -/
structure HolderEvidence (g : Genesis) (s : System Payload) (holder : Holder.State Payload) : Prop where
  genesis : holder.genesis = g
  issued : s.issued holder.ballot = holder.issued
  seeded : (s.seed holder.ballot).isSome
  floor : 0 < holder.floor
  inherited : ∃ earlier, earlier.epoch ≤ holder.ballot.epoch ∧
    Chosen g s earlier (holder.issued.take holder.inheritedCut)
  bounds : ∀ keeper, (holder.lanes keeper).acked ≤ holder.issued.length
  anchors : ∀ k : Member, 0 < (holder.lanes k.keeper).acked →
    AcceptedCopy s k holder.ballot (holder.issued.take (holder.lanes k.keeper).acked)
  votes : ∀ k : Member, 0 < Holder.voteLength holder k.keeper →
    Holds s holder.ballot k (holder.issued.take (Holder.voteLength holder k.keeper))

private theorem voters_through_cut (g : Genesis) (history : List (Entry Payload))
    {i cut : Nat} (within : i < cut) : voters g (history.take cut) i = voters g history i := by
  have before : gov g (history.take cut) i = gov g history i := by
    simp [gov, List.take_take, Nat.min_eq_left (Nat.le_of_lt within)]
  have after : gov g (history.take cut) (i + 1) = gov g history (i + 1) := by
    simp [gov, List.take_take, Nat.min_eq_left (Nat.succ_le_of_lt within)]
  simp [voters, before, after, List.getElem?_take_of_lt within]

private theorem quorum_from_lanes (ensemble : Ensemble) (accepted : KeeperId → Bool)
    (quorate : Outcome.majority ensemble accepted = true) :
    Quorum (members ensemble) (fun k => accepted k.keeper = true) := by
  refine ⟨accepted ∘ Member.keeper, ?_, fun _ _ accepted => accepted⟩
  have count := of_decide_eq_true quorate
  simpa only [Majority, members, Outcome.keepers, List.length_map, List.countP_map,
    Function.comp_def] using count

private theorem chosen_within_issued (holder : Holder.State Payload)
    (inheritedFits : holder.inheritedCut ≤ holder.issued.length) :
    Holder.chosen holder ≤ holder.issued.length := by
  have covered := (List.takeWhile_prefix
    (l := (List.range holder.issued.length).drop holder.inheritedCut)
    (Holder.covered holder (Holder.voteLength holder))).length_le
  simp only [List.length_drop, List.length_range] at covered
  unfold Holder.chosen
  omega

/-- Turn the holder's prefix-closed scan into historical votes. Counts are
witnesses from the same KeeperId even when a move replaces its history key. -/
theorem holder_chosen_committed {g : Genesis} {s : System Payload}
    {holder : Holder.State Payload} (evidence : HolderEvidence g s holder)
    {i : Nat} (withinIssued : i ≤ holder.issued.length) (within : i ≤ Holder.chosen holder) :
    ∃ b, b.epoch ≤ holder.ballot.epoch ∧ Chosen g s b (holder.issued.take i) := by
  induction i with
  | zero => exact ⟨holder.ballot, Nat.le_refl _, .empty _⟩
  | succ i prior =>
      by_cases inherited : i + 1 ≤ holder.inheritedCut
      · obtain ⟨b, old, found⟩ := evidence.inherited
        obtain ⟨q, chosen, before⟩ := found.prefix (List.take_prefix_take_left inherited)
        exact ⟨q, Nat.le_trans before old, chosen⟩
      · have index : i < holder.issued.length := withinIssued
        have priorIssued : i ≤ holder.issued.length := Nat.le_of_lt index
        have priorChosen : i ≤ Holder.chosen holder := by omega
        obtain ⟨previous, epoch, basis⟩ := prior priorIssued priorChosen
        have covered := Holder.chosen_covers_entry holder i (by omega) within
        simp only [Holder.covered, Outcome.quorate, Bool.and_eq_true_iff, List.all_eq_true] at covered
        refine ⟨holder.ballot, Nat.le_refl _, ?_⟩
        rw [List.take_succ_eq_append_getElem index]
        refine .extend basis epoch ?_
        intro ensemble membersOf
        have takenLength : (holder.issued.take i).length = i := by simp [Nat.min_eq_left priorIssued]
        rw [takenLength, ← List.take_succ_eq_append_getElem index,
          voters_through_cut g holder.issued (Nat.lt_succ_self _)] at membersOf
        have quorate := covered.2 ensemble (evidence.genesis.symm ▸ membersOf)
        have voted := quorum_from_lanes ensemble (fun keeper => i < Holder.voteLength holder keeper) quorate
        apply voted.mono
        intro member _ yes
        have necessary : i < Holder.voteLength holder member.keeper := of_decide_eq_true yes
        obtain ⟨log, held, contains⟩ := evidence.votes member (by omega)
        have initialPart := (List.take_prefix_take_left (l := holder.issued) (Nat.succ_le_of_lt necessary))
        rw [List.take_succ_eq_append_getElem index] at initialPart
        exact ⟨log, held, initialPart.trans contains⟩

/-- The outgoing Accept is an exact slice of the issue queue and advertises a
committed cut. The proof uses durable receipts instead of trusting lane counts. -/
theorem holder_drive_can_send {g : Genesis} {s : System Payload} {holder : Holder.State Payload}
    (evidence : HolderEvidence g s holder) {keeper rpc maxEntries : Nat} {request : KRequest Payload}
    (sent : Holder.Effect.send rpc keeper request ∈ (Holder.drive holder keeper maxEntries).2)
    (ctx : Ctx) (route : ctx.keeper = keeper) : CanSend g s ⟨request, ctx⟩ := by
  dsimp only [Holder.drive] at sent
  split at sent
  · simp at sent
  · split at sent
    · simp at sent
    · simp only [List.mem_singleton, Holder.Effect.send.injEq] at sent
      rw [sent.2.2]
      simp only [CanSend, evidence.issued]
      have startsWithin := evidence.bounds keeper
      let start := (holder.lanes keeper).acked
      let entries := (holder.issued.drop start).take (max maxEntries (holder.sealCut - start))
      have added : entries.length ≤ holder.issued.length - start := by
        simp only [entries, List.length_take, List.length_drop]
        exact Nat.min_le_right _ _
      have fits : min (start + entries.length) (Holder.chosen holder) ≤ holder.issued.length :=
        Nat.le_trans (Nat.min_le_left _ _) (by
          change start ≤ holder.issued.length at startsWithin
          omega)
      obtain ⟨b, _, covered⟩ := holder_chosen_committed evidence fits (Nat.min_le_right _ _)
      refine ⟨evidence.seeded, startsWithin, List.take_prefix _ _, fits, ⟨b, covered⟩, ?_, evidence.floor⟩
      · by_cases zero : (holder.lanes keeper).acked = 0
        · exact Or.inl zero
        · exact Or.inr (by simpa only [Ctx.member, route] using
            evidence.anchors ctx.member (by simpa only [Ctx.member, route] using Nat.pos_of_ne_zero zero))


theorem holder_move_can_issue {g : Genesis} {s : System Payload}
    {holder : Holder.State Payload} (evidence : HolderEvidence g s holder)
    {destination : Holder.Destination} (holding : holder.moving = .holding destination)
    (issued : (Holder.issueMove holder).1.issued ≠ holder.issued) :
    CanIssue g s holder.ballot (.link (destination.link holder.ballot.epoch (Holder.head holder))) := by
  simp only [Holder.issueMove, holding] at issued
  split at issued
  · rename_i permitted
    have checks := Bool.and_eq_true_iff.mp permitted
    have both := Bool.and_eq_true_iff.mp checks.1
    have valid := (Bool.and_eq_true_iff.mp both.2).2
    have barrier := (Holder.barrier_has_accepted_prefix holder destination both.1).1
    have reaches := Nat.le_antisymm (evidence.bounds destination.member.keeper) barrier
    have nonempty : 0 < holder.issued.length := by
      by_cases empty : holder.issued = []
      · have parses : ValidNext holder.genesis holder.issued
            (destination.link holder.ballot.epoch (Holder.head holder)) :=
          of_decide_eq_true valid
        simp [empty, Holder.Destination.link, ValidNext, ValidLink, chainEpoch, links] at parses
      · exact List.length_pos_iff.mpr empty
    have stored := evidence.anchors destination.member (reaches ▸ nonempty)
    have admitted : Keeper.TenureAdmits holder.ballot
        ⟨holder.issued, [.link (destination.link holder.ballot.epoch (Holder.head holder))]⟩ := by
      apply Or.inr
      cases own : (links holder.issued).any (Link.isSeal holder.ballot) <;> rfl
    simp only [CanIssue, evidence.issued, Holder.Destination.link, validEntry]
    exact ⟨evidence.seeded, evidence.genesis ▸ valid, admitted,
      by simpa only [reaches, List.take_length] using stored⟩
  · exact False.elim (issued rfl)

/-- Durability evidence for a publication response. A reply is recorded
only after the cut and corresponding prefix are durable. -/
def PublishedCopy (s : System Payload) (b : Ballot) (member : Member)
    (history : List (Entry Payload)) : Prop :=
  ∃ d ∈ s.delivered, DeliveryAcceptanceAt d member.keeper b history ∧
    ∃ image, d.after = .live image ∧ history.length ≤ image.cut

structure HolderPublication (g : Genesis) (s : System Payload) (holder : Holder.State Payload) : Prop
    extends HolderEvidence g s holder where
  cuts : ∀ member : Member, 0 < (holder.lanes member.keeper).published →
    PublishedCopy s holder.ballot member
      (holder.issued.take (holder.lanes member.keeper).published)

private theorem PublishedCopy.prefix {s : System Payload} {b : Ballot} {member : Member}
    {longer shorter : List (Entry Payload)} (held : PublishedCopy s b member longer)
    (included : shorter <+: longer) : PublishedCopy s b member shorter := by
  obtain ⟨d, recorded, accepted, image, current, cut⟩ := held
  obtain ⟨keeper, start, entries, endCut, floor, len, data, request, answer, after, log⟩ := accepted
  exact ⟨d, recorded, ⟨keeper, start, entries, endCut, floor, len, data, request, answer, after,
    included.trans log⟩, image, current, Nat.le_trans included.length_le cut⟩

/-- KL13 for the holder's acknowledgement: the span is committed, and the
publication of every new entry in the span has a quorum in every required ensemble. -/
theorem ok_is_exact {g : Genesis} {s : System Payload} {holder : Holder.State Payload}
    (proof : HolderPublication g s holder) (inheritedFits : holder.inheritedCut ≤ holder.issued.length)
    {span : Holder.Span} {last : Lsn} (newSpan : holder.inheritedCut ≤ span.first)
    (answered : Holder.appendOutcome holder span = some (.ok last)) :
    last = span.last ∧ Committed g s (holder.issued.take span.stop) ∧
      ∀ i, span.first ≤ i → i < span.stop →
        ∀ ensemble ∈ voters g holder.issued i,
          Quorum (members ensemble) (fun member =>
            PublishedCopy s holder.ballot member (holder.issued.take (i + 1))) := by
  obtain ⟨published, exactLast⟩ := Holder.append_ok_covers_span holder span last answered
  have chosen := Nat.le_trans published (Holder.published_le_chosen holder)
  have length := Nat.le_trans chosen (chosen_within_issued holder inheritedFits)
  obtain ⟨b, _, covered⟩ := holder_chosen_committed proof.toHolderEvidence length chosen
  refine ⟨exactLast, ⟨b, covered⟩, ?_⟩
  intro i fromIndex beforeStop ensemble inGroups
  have stored := Holder.published_covers_entry holder i (Nat.le_trans newSpan fromIndex)
    (Nat.lt_of_lt_of_le beforeStop published)
  simp only [Holder.covered, Outcome.quorate, Bool.and_eq_true_iff, List.all_eq_true] at stored
  have quorate := stored.2 ensemble (proof.genesis.symm ▸ inGroups)
  have holds := quorum_from_lanes ensemble (fun k => i < (holder.lanes k).published) quorate
  apply holds.mono
  intro member _ voted
  have enough : i < (holder.lanes member.keeper).published := of_decide_eq_true voted
  exact (proof.cuts member (by omega)).prefix (List.take_prefix_take_left (Nat.succ_le_of_lt enough))


/-- The participating keeper receives at most one new request on a drive.
The ticket remains in the holder for matching the response. -/
private def deliverable (ctx : Ctx) : Holder.Effect Payload → Option (Message Payload)
  | .send _ keeper request => if keeper = ctx.keeper then some ⟨request, ctx⟩ else none
  | _ => none

structure HolderDriver (Payload : Type) where
  kernel : System Payload
  holder : Holder.State Payload

def HolderDriver.drive (state : HolderDriver Payload) (ctx : Ctx) (maxEntries : Nat) :
    HolderDriver Payload :=
  let (holder, effects) := Holder.drive state.holder ctx.keeper maxEntries
  let kernel := match effects.head?.bind (deliverable ctx) with
    | none => state.kernel
    | some message => state.kernel.send message
  ⟨kernel, holder⟩

private structure HolderDrivePreserves (before after : Holder.State Payload) : Prop where
  genesis : after.genesis = before.genesis
  ballot : after.ballot = before.ballot
  issued : after.issued = before.issued
  floor : after.floor = before.floor
  inherited : after.inheritedCut = before.inheritedCut
  sealCut : after.sealCut = before.sealCut
  acked : ∀ keeper, (after.lanes keeper).acked = (before.lanes keeper).acked

private theorem drive_does_not_change_issued (holder : Holder.State Payload)
    (keeper : KeeperId) (maxEntries : Nat) :
    HolderDrivePreserves holder (Holder.drive holder keeper maxEntries).1 := by
  dsimp only [Holder.drive]
  split
  · exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, fun _ => rfl⟩
  · split
    · exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, fun _ => rfl⟩
    · refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_⟩
      intro copy
      by_cases same : copy = keeper
      · subst copy
        simp [Outcome.put]
      · simp [Outcome.put, same]

variable [DecidableEq Payload] [PayloadSize Payload]

/-- A holder drive refines one abstract send or a stutter. A send never
marks the request as acknowledged until its ticket receives a durable reply. -/
theorem holder_drive_refines {g : Genesis} {driver : HolderDriver Payload}
    (evidence : HolderEvidence g driver.kernel driver.holder) (ctx : Ctx) (maxEntries : Nat) :
    let next := driver.drive ctx maxEntries
    HolderEvidence g next.kernel next.holder ∧ Steps g driver.kernel next.kernel := by
  let raw := Holder.drive driver.holder ctx.keeper maxEntries
  have shape : HolderDrivePreserves driver.holder raw.1 :=
    drive_does_not_change_issued driver.holder ctx.keeper maxEntries
  let emitted := raw.2.head?.bind (deliverable ctx)
  have oldEvidence : HolderEvidence g (driver.drive ctx maxEntries).kernel driver.holder := by
    change HolderEvidence g (match emitted with
      | none => driver.kernel
      | some message => driver.kernel.send message) driver.holder
    cases sent : emitted with
    | none => exact evidence
    | some message =>
      refine ⟨evidence.genesis, evidence.issued, evidence.seeded, evidence.floor, ?_,
        evidence.bounds, ?_, ?_⟩
      · obtain ⟨b, age, chosen⟩ := evidence.inherited
        exact ⟨b, age, chosen_of_deliveries (s := driver.kernel) (t := driver.kernel.send message)
          (List.Subset.refl _) chosen⟩
      · exact fun member active => evidence.anchors member active
      · exact fun member active => evidence.votes member active
  have moved : HolderEvidence g (driver.drive ctx maxEntries).kernel raw.1 := by
    refine ⟨shape.genesis.trans oldEvidence.genesis, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · simpa only [shape.ballot, shape.issued] using oldEvidence.issued
    · simpa only [shape.ballot] using oldEvidence.seeded
    · simpa only [shape.floor] using oldEvidence.floor
    · simpa only [shape.ballot, shape.issued, shape.inherited] using oldEvidence.inherited
    · intro keeper
      simpa only [shape.issued, shape.acked] using oldEvidence.bounds keeper
    · intro member active
      simp only [shape.acked] at active
      simpa only [shape.issued, shape.ballot, shape.acked] using oldEvidence.anchors member active
    · intro member active
      have count : Holder.voteLength raw.1 member.keeper = Holder.voteLength driver.holder member.keeper := by
        simp only [Holder.voteLength, shape.sealCut, shape.acked]
      rw [count] at active
      simpa only [count, shape.ballot, shape.issued] using oldEvidence.votes member active
  refine ⟨moved, ?_⟩
  change Steps g driver.kernel (match emitted with
    | none => driver.kernel
    | some message => driver.kernel.send message)
  cases sent : emitted with
  | none => exact .refl _
  | some message =>
      have sentHead : raw.2.head?.bind (deliverable ctx) = some message := sent
      obtain ⟨effect, atHead, packaged⟩ := Option.bind_eq_some_iff.mp sentHead
      have effected : effect ∈ raw.2 := by
        cases notices : raw.2 with
        | nil => simp [notices] at atHead
        | cons first rest =>
            have exactHead : first = effect := by simpa [notices] using atHead
            rw [← exactHead]
            exact List.mem_cons_self
      cases effect with
      | send rpc keeper request =>
          by_cases target : keeper = ctx.keeper
          · subst keeper
            have exactMessage : (⟨request, ctx⟩ : Message Payload) = message := by
              simpa [deliverable] using packaged
            subst message
            exact .next (.refl _) (.send _ (holder_drive_can_send evidence effected ctx rfl))
          · simp [deliverable, target] at packaged
      | _ => contradiction


/-- A refusal decided by local preflight emits no new RPC and leaves the
issue queue unchanged. The driver's ticket attribution connects this to the
span of the refused call. -/
theorem holder_refusal_nothing_sent (holder : Holder.State Payload) (ticket : Nat) (first : Lsn)
    (batch : List Payload) (reason : Holder.Refusal)
    (refused : Holder.refusal holder first batch = some reason) :
    (Holder.advance holder (.submit ticket first batch)).1.issued = holder.issued ∧
      ∀ rpc keeper request, Holder.Effect.send rpc keeper request ∉
        (Holder.advance holder (.submit ticket first batch)).2 := by
  obtain ⟨unchanged, nothingSent⟩ :=
    Holder.holder_refusal_nothing_sent holder ticket first batch reason refused
  exact ⟨congrArg Holder.State.issued unchanged, nothingSent⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem seal_fenced_sent_no_accept (state : Seal.State Payload) (holder : Holder.State Payload)
    (installing : state.phase = .installing holder) :
    ∀ q, Seal.report state ≠ some (.fenced q) := by
  rw [Seal.no_definite_report_during_install state holder installing]
  intro q h
  contradiction


/-- The issued Reconfigure action extends the same queue and preserves
evidence for the existing lanes. The learner barrier is checked first. -/
theorem holder_move_refines {g : Genesis} {driver : HolderDriver Payload}
    (proof : HolderEvidence g driver.kernel driver.holder)
    (inheritedFits : driver.holder.inheritedCut ≤ driver.holder.issued.length)
    {destination : Holder.Destination} (holding : driver.holder.moving = .holding destination)
    (changed : (Holder.issueMove driver.holder).1.issued ≠ driver.holder.issued) :
    let link := destination.link driver.holder.ballot.epoch (Holder.head driver.holder)
    let next := driver.kernel.issue driver.holder.ballot (.link link)
    HolderEvidence g next (Holder.issueMove driver.holder).1 ∧ Steps g driver.kernel next := by
  let holder := driver.holder
  let stamp := destination.link holder.ballot.epoch (Holder.head holder)
  let entry : Entry Payload := .link stamp
  let next := driver.kernel.issue holder.ballot entry
  have admissible := holder_move_can_issue proof holding changed
  have allowed : Next g driver.kernel next := .issue _ _ admissible
  have extension : (Holder.issueMove holder).1 =
      {holder with issued := holder.issued ++ [entry], moving := .linked holder.issued.length} := by
    change holder.moving = .holding destination at holding
    change (Holder.issueMove holder).1.issued ≠ holder.issued at changed
    simp only [Holder.issueMove, holding] at changed ⊢
    split at changed
    · rename_i admitted
      simp only [admitted, ite_true]
      rfl
    · exact False.elim (changed rfl)
  change HolderEvidence g next (Holder.issueMove holder).1 ∧ Steps g driver.kernel next
  rw [extension]
  refine ⟨?_, .next (.refl _) allowed⟩
  refine ⟨proof.genesis, ?_, proof.seeded, proof.floor, ?_, ?_, ?_, ?_⟩
  · change System.replace driver.kernel.issued holder.ballot
        (driver.kernel.issued holder.ballot ++ [entry]) holder.ballot = holder.issued ++ [entry]
    simp [System.replace, show driver.kernel.issued holder.ballot = holder.issued from proof.issued]
  · obtain ⟨b, age, chosen⟩ := proof.inherited
    refine ⟨b, age, ?_⟩
    change Chosen g next b ((holder.issued ++ [entry]).take holder.inheritedCut)
    rw [List.take_append_of_le_length inheritedFits]
    exact chosen_of_deliveries (s := driver.kernel) (t := next) (List.Subset.refl _) chosen
  · intro keeper
    change (holder.lanes keeper).acked ≤ (holder.issued ++ [entry]).length
    exact Nat.le_trans (proof.bounds keeper) (List.prefix_append holder.issued [entry]).length_le
  · intro member positive
    change AcceptedCopy next member holder.ballot
      ((holder.issued ++ [entry]).take (holder.lanes member.keeper).acked)
    rw [List.take_append_of_le_length (proof.bounds member.keeper)]
    exact proof.anchors member positive
  · intro member positive
    have length : Holder.voteLength holder member.keeper ≤ holder.issued.length := by
      by_cases voted : holder.sealCut ≤ (holder.lanes member.keeper).acked
      · simpa only [Holder.voteLength, ite_eq_left voted] using proof.bounds member.keeper
      · simp only [Holder.voteLength, ite_eq_right voted, Nat.zero_le]
    change Holds next holder.ballot member
      ((holder.issued ++ [entry]).take (Holder.voteLength holder member.keeper))
    rw [List.take_append_of_le_length length]
    exact proof.votes member positive

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def issueRecords (s : System Payload) (b : Ballot) (payloads : List Payload) : System Payload :=
  payloads.foldl (fun next payload => next.issue b (.record payload)) s

private theorem issueRecords_refines {g : Genesis} {s : System Payload} {b : Ballot}
    (seeded : (s.seed b).isSome) (writer : b.tenure = .writer)
    (openForRecords : endSize (links (s.issued b)) = none) (payloads : List Payload) :
    let next := issueRecords s b payloads
    Steps g s next ∧
      next.issued b = s.issued b ++ payloads.map Entry.record ∧
      next.seed = s.seed ∧ next.delivered = s.delivered := by
  induction payloads generalizing s with
  | nil => exact ⟨.refl _, by simp [issueRecords], rfl, rfl⟩
  | cons payload more prior =>
      let changed := s.issue b (.record payload)
      have allowed : CanIssue g s b (.record payload) :=
        ⟨seeded, by simp only [validEntry, openForRecords, Option.isNone_none], .inl writer, trivial⟩
      have issued : changed.issued b = s.issued b ++ [.record payload] := by
        simp [changed, System.issue, System.replace]
      have continues : endSize (links (changed.issued b)) = none := by
        rw [issued, links_append]
        change endSize (links (s.issued b) ++ []) = none
        rwa [List.append_nil]
      have seededAfter : (changed.seed b).isSome := seeded
      obtain ⟨suffix, exactQueue, seed, deliveries⟩ := prior (s := changed) seededAfter continues
      have first : Steps g s changed := .next (.refl s) (.issue b (.record payload) allowed)
      refine ⟨first.append suffix, ?_, seed, deliveries⟩
      change (issueRecords changed b more).issued b = s.issued b ++ (payload :: more).map Entry.record
      rw [exactQueue, issued, List.append_assoc]
      rfl

private theorem refusal_none_writer (h : Holder.State Payload) (first : Lsn) (batch : List Payload)
    (accepted : Holder.refusal h first batch = none) : h.ballot.tenure = .writer := by
  unfold Holder.refusal at accepted
  split at accepted
  · contradiction
  · rename_i notOther
    exact Decidable.byContradiction notOther

private theorem refusal_none_open (h : Holder.State Payload) (first : Lsn) (batch : List Payload)
    (accepted : Holder.refusal h first batch = none)
    (added : batch.drop (Holder.head h + 1 - first) ≠ []) :
    endSize (links h.issued) = none := by
  have dropped : batch.drop (min batch.length (Holder.head h + 1 - first)) =
      batch.drop (Holder.head h + 1 - first) := by
    by_cases enough : Holder.head h + 1 - first ≤ batch.length
    · simp [Nat.min_eq_right enough]
    · have length : batch.length ≤ Holder.head h + 1 - first :=
        Nat.le_of_lt (Nat.lt_of_not_ge enough)
      simp [Nat.min_eq_left length, List.drop_eq_nil_of_le length]
  have nonempty : (batch.drop (Holder.head h + 1 - first)).isEmpty = false :=
    List.isEmpty_eq_false_iff.mpr added
  cases ended : endSize (links h.issued) with
  | none => rfl
  | some size =>
      unfold Holder.refusal at accepted
      simp only [dropped, nonempty, ended] at accepted
      repeat' first | contradiction | split at accepted

/-- An admitted submission issues just its new records. Every element of the
batch is represented by its own atomic issue step before an Accept can send it. -/
theorem holder_submit_refines {g : Genesis} {driver : HolderDriver Payload}
    (proof : HolderEvidence g driver.kernel driver.holder)
    (inheritedFits : driver.holder.inheritedCut ≤ driver.holder.issued.length)
    (ticket : Nat) (first : Lsn) (batch : List Payload) :
    let nextHolder := (Holder.submit driver.holder ticket first batch).1
    ∃ next, Steps g driver.kernel next ∧ HolderEvidence g next nextHolder := by
  let h := driver.holder
  change ∃ next, Steps g driver.kernel next ∧ HolderEvidence g next (Holder.submit h ticket first batch).1
  unfold Holder.submit
  split
  · exact ⟨_, .refl _, proof⟩
  · split
    · split <;> exact ⟨_, .refl _, proof⟩
    · rename_i permitted
      have accepted : Holder.refusal h first batch = none := by
        cases refusal : Holder.refusal h first batch with
        | none => rfl
        | some reason => exact False.elim (permitted reason refusal)
      split
      · exact ⟨_, .refl _, proof⟩
      · let added := batch.drop (Holder.head h + 1 - first)
        have queue : driver.kernel.issued h.ballot = h.issued := proof.issued
        have updates : ∃ next, Steps g driver.kernel next ∧
            next.issued h.ballot = h.issued ++ added.map Entry.record ∧
            next.seed = driver.kernel.seed ∧ next.delivered = driver.kernel.delivered := by
          by_cases empty : added = []
          · exact ⟨_, .refl _, by simp [queue, empty], rfl, rfl⟩
          · have writer := refusal_none_writer h first batch accepted
            have openHistory := refusal_none_open h first batch accepted empty
            obtain ⟨steps, exactQueue, installed, delivered⟩ :=
              issueRecords_refines (g := g) proof.seeded writer (queue ▸ openHistory) added
            exact ⟨_, steps, by rw [exactQueue, queue], installed, delivered⟩
        obtain ⟨next, steps, exactQueue, installed, delivered⟩ := updates
        refine ⟨next, steps, proof.genesis, exactQueue, ?_, proof.floor, ?_, ?_, ?_, ?_⟩
        · rw [installed]
          exact proof.seeded
        · obtain ⟨b, age, chosen⟩ := proof.inherited
          refine ⟨b, age, ?_⟩
          change Chosen g next b ((h.issued ++ added.map Entry.record).take h.inheritedCut)
          rw [List.take_append_of_le_length inheritedFits]
          exact chosen_of_deliveries (s := driver.kernel) (t := next)
            (by rw [delivered]; exact List.Subset.refl _) chosen
        · intro keeper
          exact Nat.le_trans (proof.bounds keeper) (List.prefix_append h.issued _).length_le
        · intro member positive
          change AcceptedCopy next member h.ballot
            ((h.issued ++ added.map Entry.record).take (h.lanes member.keeper).acked)
          rw [List.take_append_of_le_length (proof.bounds member.keeper)]
          exact accepted_copy_preserved (proof.anchors member positive) (by rw [delivered]; exact List.Subset.refl _)
        · intro member positive
          have length : Holder.voteLength h member.keeper ≤ h.issued.length := by
            by_cases voted : h.sealCut ≤ (h.lanes member.keeper).acked
            · simpa only [Holder.voteLength, ite_eq_left voted] using proof.bounds member.keeper
            · simp only [Holder.voteLength, ite_eq_right voted, Nat.zero_le]
          change Holds next h.ballot member
            ((h.issued ++ added.map Entry.record).take (Holder.voteLength h member.keeper))
          rw [List.take_append_of_le_length length]
          obtain ⟨log, ⟨delivery, witnessed, vote⟩, covers⟩ := proof.votes member positive
          exact ⟨log, ⟨delivery, by rw [delivered]; exact witnessed, vote⟩, covers⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Every last-seen fence vote used by the outcome reducer is matched to an
actual reply. The reducer supplies the epoch check and the keeper supplies the
promised tenure. -/
theorem fenced_current_witnessed {g : Genesis} {s : System Payload}
    (reached : Reachable g s) (requested actual : Ballot) (required : List Ensemble)
    (votes : Outcome.Votes) (allowEnded : Bool)
    (classified : Outcome.classify requested required votes allowEnded = .fenced actual)
    (receipts : ∀ keeper, votes keeper = some (.fenced actual) →
      ∃ d ∈ s.delivered, d.message.context.keeper = keeper ∧ d.answer = .fenced (some actual)) :
    ∃ (before : System Payload) (keeper : KeeperId) (image : Sigma Payload),
      Reachable g before ∧ before.images keeper = .live image ∧
      image.promised = some actual ∧
      (requested.epoch < actual.epoch ∨ (requested.epoch = actual.epoch ∧ requested ≠ actual)) := by
  have definite := Outcome.definite_requires_quorum requested required votes allowEnded
  rw [classified] at definite
  obtain ⟨ensemble, _, _, hint⟩ := definite
  obtain ⟨⟨keeper, _, reported⟩, epoch, different⟩ :=
    Outcome.fenced_current_witnessed requested ensemble votes actual hint
  obtain ⟨delivery, seen, route, fenced⟩ := receipts keeper reported
  obtain ⟨before, image, earlier, alive, promise⟩ := fenced_reply_promised reached seen fenced
  refine ⟨before, keeper, image, earlier, route ▸ alive, promise, ?_⟩
  rcases Nat.lt_or_eq_of_le epoch with older | same
  · exact .inl older
  · exact .inr ⟨same, Ne.symm different⟩

end Logkeeper.Kernel
