import Logkeeper.Kernel.Laws
import Logkeeper.Kernel.Holder
import Logkeeper.Kernel.Interface
import Logkeeper.Kernel.Seal

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type}

private def recordOffsets (issued : List (Entry Payload)) : List Nat :=
  (List.range issued.length).filter fun index => (issued[index]?.bind Entry.record?).isSome

private theorem record_offsets_cons (entry : Entry Payload) (rest : List (Entry Payload)) :
    recordOffsets (entry :: rest) =
      (if entry.record?.isSome then [0] else []) ++ (recordOffsets rest).map Nat.succ := by
  simp only [recordOffsets, List.length_cons, List.range_succ_eq_map, List.filter_cons, List.filter_map,
    Function.comp_def, List.getElem?_cons_zero, List.getElem?_cons_succ, Option.bind_some]
  split <;> rfl

private theorem record_offsets_length (issued : List (Entry Payload)) :
    (recordOffsets issued).length = (records issued).length := by
  induction issued with
  | nil => rfl
  | cons entry rest prior =>
      rw [record_offsets_cons]
      cases entry <;> simp [Entry.record?, records, List.filterMap_cons, prior]

private theorem record_offset_cut {issued : List (Entry Payload)} {lsnOffset position : Nat}
    (found : (recordOffsets issued)[lsnOffset]? = some position) :
    position < issued.length ∧ records (issued.take (position + 1)) = (records issued).take (lsnOffset + 1) := by
  induction issued generalizing lsnOffset position with
  | nil => contradiction
  | cons entry rest prior =>
      rw [record_offsets_cons] at found
      cases entry with
      | record bytes =>
          simp only [Entry.record?, Option.isSome_some, ite_true, List.singleton_append] at found
          cases lsnOffset with
          | zero =>
              simp at found
              subst position
              exact ⟨Nat.zero_lt_succ _, rfl⟩
          | succ lsn =>
              simp only [List.getElem?_cons_succ, List.getElem?_map, Option.map_eq_some_iff] at found
              obtain ⟨earlier, stored, rfl⟩ := found
              obtain ⟨within, cut⟩ := prior stored
              refine ⟨Nat.succ_lt_succ within, ?_⟩
              simp [records, Entry.record?, List.take_succ_cons] at cut ⊢
              exact cut
      | link marker =>
          simp only [Entry.record?, Option.isSome_none, Bool.false_eq_true, ite_false, List.nil_append,
            List.getElem?_map, Option.map_eq_some_iff] at found
          obtain ⟨earlier, stored, rfl⟩ := found
          obtain ⟨within, cut⟩ := prior stored
          refine ⟨Nat.succ_lt_succ within, ?_⟩
          simpa [records, Entry.record?, List.take_succ_cons, List.filterMap_cons] using cut

/-- A record position turns the wire entry count into the exact LSN cut. -/
theorem holder_record_index_cut (issued : List (Entry Payload)) (lsn : Lsn)
    (positive : 0 < lsn) (available : lsn ≤ (records issued).length) :
    let stop := Holder.recordIndex issued lsn + 1
    stop ≤ issued.length ∧ records (issued.take stop) = (records issued).take lsn := by
  have offset : lsn - 1 < (recordOffsets issued).length := by
    rw [record_offsets_length]
    exact Nat.lt_of_lt_of_le (Nat.sub_lt positive (by decide)) available
  let position := (recordOffsets issued)[lsn - 1]
  have found : (recordOffsets issued)[lsn - 1]? = some position := List.getElem?_eq_getElem offset
  have exactIndex : Holder.recordIndex issued lsn = position := by
    change (recordOffsets issued)[lsn - 1]?.getD issued.length = position
    rw [found]
    rfl
  obtain ⟨within, exactPrefix⟩ := record_offset_cut found
  have count : lsn - 1 + 1 = lsn := Nat.sub_add_cancel positive
  simpa only [exactIndex, count] using And.intro (Nat.succ_le_of_lt within) exactPrefix

theorem holder_floor_cut_covers_records (holder : Holder.State Payload) (cut : Nat)
    (inside : cut ≤ holder.issued.length) (pastFloor : Holder.floorCut holder ≤ cut) :
    Holder.sendFloor holder ≤ (records (holder.issued.take cut)).length + 1 := by
  by_cases initial : Holder.sendFloor holder ≤ 1
  · exact Nat.le_trans initial (Nat.succ_le_succ (Nat.zero_le _))
  · rw [Holder.floorCut, ite_eq_right initial] at pastFloor
    let trimmed := Holder.sendFloor holder - 1
    have positive : 0 < trimmed := Nat.sub_pos_of_lt (Nat.lt_of_not_ge initial)
    have enough : trimmed ≤ (records holder.issued).length := by
      apply Nat.le_of_not_gt
      intro missing
      have noIndex : (recordOffsets holder.issued)[trimmed - 1]? = none := by
        apply List.getElem?_eq_none_iff.mpr
        rw [record_offsets_length]
        exact Nat.le_pred_of_lt missing
      have empty : Holder.recordIndex holder.issued trimmed = holder.issued.length := by
        change (recordOffsets holder.issued)[trimmed - 1]?.getD holder.issued.length = _
        simp [noIndex]
      change Holder.recordIndex holder.issued trimmed + 1 ≤ cut at pastFloor
      rw [empty] at pastFloor
      exact Nat.not_succ_le_self _ (Nat.le_trans pastFloor inside)
    have exactPrefix := (holder_record_index_cut holder.issued trimmed positive enough).2
    have stored := (records_prefix (List.take_prefix_take_left (l := holder.issued) pastFloor)).length_le
    rw [exactPrefix, List.length_take, Nat.min_eq_left enough] at stored
    rw [← Nat.sub_add_cancel (Nat.le_of_lt (Nat.lt_of_not_ge initial))]
    exact Nat.succ_le_succ stored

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
      let start := (holder.lanes keeper).acked
      have sliceAdmitted (run : Nat) :
          let entries := (holder.issued.drop start).take run
          CanSend g s ⟨.accept holder.ballot start entries
            (min (start + entries.length) (Holder.chosen holder)) (Holder.sendFloor holder), ctx⟩ := by
        let entries := (holder.issued.drop start).take run
        simp only [CanSend, evidence.issued]
        have startsWithin : start ≤ holder.issued.length := evidence.bounds keeper
        have added : entries.length ≤ holder.issued.length - start := by
          simp only [entries, List.length_take, List.length_drop]
          exact Nat.min_le_right _ _
        have fits : min (start + entries.length) (Holder.chosen holder) ≤ holder.issued.length :=
          Nat.le_trans (Nat.min_le_left _ _) (by omega)
        obtain ⟨b, age, covered⟩ := holder_chosen_committed evidence fits (Nat.min_le_right _ _)
        refine ⟨evidence.seeded, startsWithin, List.take_prefix _ _, fits, ⟨b, covered, age⟩, ?_, Nat.lt_of_lt_of_le evidence.floor (Holder.floor_le_sendFloor holder)⟩
        · by_cases zero : start = 0
          · exact Or.inl zero
          · exact Or.inr (by simpa only [start, Ctx.member, route] using
              evidence.anchors ctx.member (by simpa only [start, Ctx.member, route] using Nat.pos_of_ne_zero zero))
      exact sliceAdmitted _


/-- A peer's transfer through a newly issued link is backed by the
learner's durable acknowledgement of that same prefix. -/
theorem holder_drive_peer_waited_for_learner {g : Genesis} {s : System Payload}
    {holder : Holder.State Payload} (evidence : HolderEvidence g s holder)
    {index epoch size slot rosterAt : Nat} {incoming : Member} {zone : Zone}
    (linked : holder.moving = .linked index)
    (entry : holder.issued[index]? = some (.link (.reconfigure epoch size slot incoming zone rosterAt)))
    {keeper limit rpc start cut floor : Nat} {entries : List (Entry Payload)}
    (peer : keeper ≠ incoming.keeper) (nonempty : entries ≠ []) (crosses : index < start + entries.length)
    (sent : Holder.Effect.send rpc keeper (.accept holder.ballot start entries cut floor) ∈
      (Holder.drive holder keeper limit).2) :
    AcceptedCopy s incoming holder.ballot (holder.issued.take (index + 1)) := by
  have within := (Holder.drive_respects_transfer_bounds holder keeper limit rpc start cut floor entries sent).2 nonempty
  have learner : index < (holder.lanes incoming.keeper).acked := by
    apply Nat.lt_of_not_ge
    intro behind
    rw [Holder.move_waits_for_link_receipt holder keeper index epoch size slot rosterAt incoming zone
      linked entry peer behind] at within
    exact Nat.not_lt_of_ge within crosses
  obtain ⟨d, recorded, actual, fromIdx, incomingEntries, outgoingCut, outgoingFloor, len, image,
    acceptedRequest, answer, alive, copied⟩ := evidence.anchors incoming (Nat.lt_of_le_of_lt (Nat.zero_le _) learner)
  exact ⟨d, recorded, actual, fromIdx, incomingEntries, outgoingCut, outgoingFloor, len, image,
    acceptedRequest, answer, alive, (List.take_prefix_take_left (Nat.succ_le_of_lt learner)).trans copied⟩

theorem holder_drive_publishes_floor {g : Genesis} {s : System Payload}
    {holder : Holder.State Payload} (evidence : HolderEvidence g s holder)
    {keeper limit rpc start cut : Nat} {entries : List (Entry Payload)}
    (sent : Holder.Effect.send rpc keeper (.accept holder.ballot start entries cut (Holder.sendFloor holder)) ∈
      (Holder.drive holder keeper limit).2) (ctx : Ctx) (route : ctx.keeper = keeper) :
    Holder.sendFloor holder ≤ (records (holder.issued.take cut)).length + 1 := by
  have admission := holder_drive_can_send evidence sent ctx route
  have fits : cut ≤ holder.issued.length := evidence.issued ▸ admission.2.2.2.1
  have published := (Holder.drive_respects_transfer_bounds holder keeper limit rpc start cut
    (Holder.sendFloor holder) entries sent).1
  exact holder_floor_cut_covers_records holder cut fits published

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
  ownLsn : after.firstOwnLsn = before.firstOwnLsn
  acked : ∀ keeper, (after.lanes keeper).acked = (before.lanes keeper).acked

private theorem drive_does_not_change_issued (holder : Holder.State Payload)
    (keeper : KeeperId) (maxEntries : Nat) :
    HolderDrivePreserves holder (Holder.drive holder keeper maxEntries).1 := by
  dsimp only [Holder.drive]
  split
  · exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ => rfl⟩
  · split
    · exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ => rfl⟩
    · refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, ?_⟩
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

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem no_indexed_end {history : List (Entry Payload)}
    (missing : (history.zipIdx.findSome? (fun (item, index) =>
      match item with | .link (.end_ epoch size) => some (index, Link.end_ epoch size) | _ => none)) = none) :
    endSize (links history) = none := by
  apply List.findSome?_eq_none_iff.mpr
  intro link included
  cases link with
  | «seal» | reconfigure => rfl
  | end_ epoch size =>
      obtain ⟨entry, present, picked⟩ := List.mem_filterMap.mp included
      cases entry with
      | record => contradiction
      | link found =>
          cases Option.some.inj picked
          have inZipMap : Entry.link (.end_ epoch size) ∈ (history.zipIdx.map Prod.fst) := by
            rwa [List.zipIdx_map_fst]
          obtain ⟨position, inZip, exactEntry⟩ := List.mem_map.mp inZipMap
          have check := List.findSome?_eq_none_iff.mp missing position inZip
          obtain ⟨entry, index⟩ := position
          cases exactEntry
          contradiction

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem holder_end_changes (holder : Holder.State Payload) (ticket : Nat) (size : Lsn)
    (changed : (Holder.proposeEnd holder ticket size).1.issued ≠ holder.issued) :
    holder.ballot.tenure = .writer ∧ size = Holder.head holder ∧ endSize (links holder.issued) = none ∧
      (Holder.proposeEnd holder ticket size).1 = { holder with
        issued := holder.issued ++ [.link (.end_ holder.ballot.epoch size)]
        waiting := holder.waiting ++ [(ticket, .end_ holder.issued.length size)] } := by
  unfold Holder.proposeEnd at changed ⊢
  split at changed
  · exact False.elim (changed rfl)
  · rename_i writer
    rw [ite_eq_right writer]
    split at changed
    · exact False.elim (changed rfl)
    · rename_i openHolder
      rw [ite_eq_right openHolder]
      split at changed
      · exact False.elim (changed rfl)
      · rename_i progressing
        rw [ite_eq_right progressing]
        split at changed
        · split at changed
          · exact False.elim (changed rfl)
          · split at changed <;> exact False.elim (changed rfl)
        · rename_i missing
          have absent : (holder.issued.zipIdx.findSome? (fun (item, index) =>
              match item with | .link (.end_ epoch size) => some (index, Link.end_ epoch size) | _ => none)) = none := by
            cases found : holder.issued.zipIdx.findSome? _ with
            | none => rfl
            | some pair => exact False.elim (missing pair.1 pair.2 found)
          split at changed
          · exact False.elim (changed rfl)
          · rename_i settled
            rw [ite_eq_right settled]
            split at changed
            · exact False.elim (changed rfl)
            · rename_i head
              rw [ite_eq_right head]
              exact ⟨Classical.byContradiction writer, Classical.byContradiction head, no_indexed_end absent, rfl⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem issue_move_shape (holder : Holder.State Payload) (destination : Holder.Destination)
    (holding : holder.moving = .holding destination)
    (changed : (Holder.issueMove holder).1.issued ≠ holder.issued) :
    (Holder.issueMove holder).1 = { holder with
      issued := holder.issued ++ [.link (destination.link holder.ballot.epoch (Holder.head holder))]
      moving := .linked holder.issued.length } := by
  simp only [Holder.issueMove, holding] at changed ⊢
  split at changed
  · rename_i admitted
    simp only [admitted, ite_true]
  · exact False.elim (changed rfl)

private theorem holder_issue_extends {g : Genesis} {driver : HolderDriver Payload}
    (proof : HolderEvidence g driver.kernel driver.holder)
    (inheritedFits : driver.holder.inheritedCut ≤ driver.holder.issued.length)
    {entry : Entry Payload} (admissible : CanIssue g driver.kernel driver.holder.ballot entry) :
    let next := driver.kernel.issue driver.holder.ballot entry
    HolderEvidence g next {driver.holder with issued := driver.holder.issued ++ [entry]} ∧
      Steps g driver.kernel next := by
  let holder := driver.holder
  let next := driver.kernel.issue holder.ballot entry
  have allowed : Next g driver.kernel next := .issue _ _ admissible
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


/-- The issued Reconfigure action extends the same queue and preserves
receipt evidence for the existing lanes. The learner barrier is checked first. -/
theorem holder_move_refines {g : Genesis} {driver : HolderDriver Payload}
    (proof : HolderEvidence g driver.kernel driver.holder)
    (inheritedFits : driver.holder.inheritedCut ≤ driver.holder.issued.length)
    {destination : Holder.Destination} (holding : driver.holder.moving = .holding destination)
    (changed : (Holder.issueMove driver.holder).1.issued ≠ driver.holder.issued) :
    let link := destination.link driver.holder.ballot.epoch (Holder.head driver.holder)
    let next := driver.kernel.issue driver.holder.ballot (.link link)
    HolderEvidence g next (Holder.issueMove driver.holder).1 ∧ Steps g driver.kernel next := by
  have expanded := issue_move_shape driver.holder destination holding changed
  obtain ⟨next, steps⟩ := holder_issue_extends proof inheritedFits (holder_move_can_issue proof holding changed)
  dsimp only
  rw [expanded]
  exact ⟨⟨next.genesis, next.issued, next.seeded, next.floor, next.inherited,
    next.bounds, next.anchors, next.votes⟩, steps⟩

/-- The End event may append one terminal link with the Writer's epoch and
record count. A retry of an existing End only adds a waiter. -/
theorem holder_end_refines {g : Genesis} {driver : HolderDriver Payload}
    (reached : Reachable g driver.kernel) (proof : HolderEvidence g driver.kernel driver.holder)
    (inheritedFits : driver.holder.inheritedCut ≤ driver.holder.issued.length)
    (ticket : Nat) (size : Lsn) (changed : (Holder.proposeEnd driver.holder ticket size).1.issued ≠ driver.holder.issued) :
    let next := driver.kernel.issue driver.holder.ballot (.link (.end_ driver.holder.ballot.epoch size))
    HolderEvidence g next (Holder.proposeEnd driver.holder ticket size).1 ∧ Steps g driver.kernel next := by
  let holder := driver.holder
  obtain ⟨writer, head, openStream, expanded⟩ := holder_end_changes holder ticket size changed
  have valid : ValidNext g (driver.kernel.issued holder.ballot) (.end_ holder.ballot.epoch size) := by
    change size = (records (driver.kernel.issued holder.ballot)).length ∧
      chainEpoch (links (driver.kernel.issued holder.ballot)) = some holder.ballot.epoch ∧
      endSize (links (driver.kernel.issued holder.ballot)) = none
    have epoch := issued_epoch reached proof.seeded
    rw [proof.issued] at epoch ⊢
    exact ⟨head, epoch, openStream⟩
  have admits : CanIssue g driver.kernel holder.ballot (.link (.end_ holder.ballot.epoch size)) :=
    ⟨proof.seeded, decide_eq_true valid, Or.inl writer, trivial⟩
  obtain ⟨next, steps⟩ := holder_issue_extends proof inheritedFits admits
  change HolderEvidence _ _ (Holder.proposeEnd holder ticket size).1 ∧ _
  rw [expanded]
  exact ⟨⟨next.genesis, next.issued, next.seeded, next.floor, next.inherited,
    next.bounds, next.anchors, next.votes⟩, steps⟩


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

private theorem accepted_append_arguments (holder : Holder.State Payload) (first : Lsn) (batch : List Payload)
    (accepted : Holder.refusal holder first batch = none) :
    let overlap := min batch.length (Holder.head holder + 1 - first)
    0 < first ∧ batch ≠ [] ∧ first ≤ Holder.head holder + 1 ∧
      (((records holder.issued).drop (first - 1)).take overlap) = batch.take overlap := by
  have writer := refusal_none_writer holder first batch accepted
  have nonzero : first ≠ 0 := by
    intro zero
    simp [Holder.refusal, writer, zero] at accepted
  have nonempty : batch ≠ [] := by
    intro empty
    simp [Holder.refusal, writer, empty] at accepted
  have touches : first ≤ Holder.head holder + 1 := by
    apply Nat.le_of_not_gt
    intro gap
    unfold Holder.refusal at accepted
    simp only [writer, ne_eq, not_true_eq_false, ite_false, decide_eq_true gap, Bool.true_or] at accepted
    repeat' first | contradiction | split at accepted
  refine ⟨Nat.zero_lt_of_ne_zero nonzero, nonempty, touches, ?_⟩
  generalize length : min batch.length (Holder.head holder + 1 - first) = overlap
  by_cases zero : overlap = 0
  · simp [zero]
  · apply Decidable.byContradiction
    intro different
    unfold Holder.refusal at accepted
    simp only [length, decide_eq_true (Nat.zero_lt_of_ne_zero zero), decide_eq_true different,
      Bool.true_and, Bool.or_true] at accepted
    repeat' first | contradiction | split at accepted

theorem holder_submit_enqueues_span (holder : Holder.State Payload) (ticket : Nat) (first : Lsn)
    (batch : List Payload) (openHolder : holder.closed = false)
    (accepted : Holder.refusal holder first batch = none) (holding : Holder.holding holder.moving = false)
    (unused : holder.waiting.lookup ticket = none) :
    let issued := holder.issued ++ (batch.drop (Holder.head holder + 1 - first)).map Entry.record
    let last := first + batch.length - 1
    let updated := (Holder.advance holder (.submit ticket first batch)).1
    updated.issued = issued ∧ updated.firstOwnLsn = holder.firstOwnLsn ∧ updated.waiting.lookup ticket = some
      (.submit ⟨Holder.recordIndex issued first, Holder.recordIndex issued last + 1, last⟩) := by
  simp only [Holder.advance, Holder.submit, openHolder, Bool.false_eq_true, ite_false, accepted, holding]
  refine ⟨rfl, rfl, ?_⟩
  change (holder.waiting ++ [_]).lookup ticket = _
  simp [List.lookup_append, unused]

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

private def submitKernel (s : System Payload) (before after : Holder.State Payload) : System Payload :=
  issueRecords s before.ballot (records (after.issued.drop before.issued.length))

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem records_of_issued (payloads : List Payload) : records (payloads.map Entry.record) = payloads := by
  induction payloads with
  | nil => rfl
  | cons first rest ih =>
      change first :: records (rest.map Entry.record) = first :: rest
      rw [ih]

/-- Admission charges the retained issued prefix and all newly appended bytes.
A retry with no new records does not consume any additional budget. -/
theorem holder_admits_append_budget (holder : Holder.State Payload) (first : Lsn) (batch : List Payload)
    (admitted : Holder.refusal holder first batch = none)
    (addsRecords : (batch.drop (min batch.length (Holder.head holder + 1 - first))).isEmpty = false) :
    let added := batch.drop (min batch.length (Holder.head holder + 1 - first))
    Keeper.retainedBytes (holder.issued ++ added.map Entry.record) holder.floor ≤ holder.genesis.params.quotaBytes := by
  let added := batch.drop (min batch.length (Holder.head holder + 1 - first))
  have fits : Holder.retainedBytes holder + (added.map PayloadSize.byteSize).sum ≤ holder.genesis.params.quotaBytes := by
    apply Nat.le_of_not_gt
    intro overflow
    have full : (!added.isEmpty && decide (holder.genesis.params.quotaBytes <
        Holder.retainedBytes holder + (added.map PayloadSize.byteSize).sum)) = true := by
      simp [show added.isEmpty = false from addsRecords, overflow]
    unfold Holder.refusal at admitted
    dsimp only at admitted
    repeat' first | contradiction | split at admitted
  have floor : holder.floor ≤ first := by
    apply Nat.le_of_not_gt
    intro trims
    unfold Holder.refusal at admitted
    dsimp only at admitted
    repeat' first | contradiction | split at admitted
  have endOfIssued := (accepted_append_arguments holder first batch admitted).2.2.1
  have within : holder.floor - 1 ≤ (records holder.issued).length := by
    change first ≤ (records holder.issued).length + 1 at endOfIssued
    exact Nat.sub_le_iff_le_add.mpr (Nat.le_trans floor endOfIssued)
  change Keeper.retainedBytes (holder.issued ++ added.map Entry.record) holder.floor ≤ _
  unfold Keeper.retainedBytes
  rw [records_append, records_of_issued, List.drop_append_of_le_length within, ← List.foldl_map,
    ← List.sum_eq_foldl_nat, List.map_append, List.sum_append_nat]
  exact fits

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem append_suffix_slice (prior batch : List Payload) (offset : Nat)
    (within : offset ≤ prior.length)
    (agrees : (prior.drop offset).take (min batch.length (prior.length - offset)) =
      batch.take (min batch.length (prior.length - offset))) :
    (((prior ++ batch.drop (prior.length - offset)).drop offset).take batch.length) = batch := by
  rw [List.drop_append, Nat.sub_eq_zero_of_le within, List.drop_zero, List.take_append, List.length_drop]
  have overlap : (prior.drop offset).take batch.length =
      (prior.drop offset).take (min batch.length (prior.length - offset)) := by
    simpa only [List.length_drop] using (List.take_eq_take_min (l := prior.drop offset) (i := batch.length))
  have length : (batch.drop (prior.length - offset)).length = batch.length - (prior.length - offset) :=
    List.length_drop
  have newRecords : (batch.drop (prior.length - offset)).take (batch.length - (prior.length - offset)) =
      batch.drop (prior.length - offset) := by
    rw [← length, List.take_length]
  rw [overlap, agrees, newRecords, List.drop_eq_drop_min (l := batch), Nat.min_comm (prior.length - offset),
    List.take_append_drop]

/-- Admission preserves the exact retry overlap and adds just the new suffix.
The recorded batch lies entirely inside the holder's issue queue. -/
theorem holder_submit_records (holder : Holder.State Payload) (ticket : Nat) (first : Lsn)
    (batch : List Payload) (openHolder : holder.closed = false)
    (accepted : Holder.refusal holder first batch = none) (holding : Holder.holding holder.moving = false)
    (unused : holder.waiting.lookup ticket = none) :
    let updated := (Holder.advance holder (.submit ticket first batch)).1
    0 < first ∧ 0 < first + batch.length - 1 ∧
      first + batch.length - 1 ≤ (records updated.issued).length ∧
      (((records updated.issued).drop (first - 1)).take batch.length) = batch := by
  obtain ⟨positive, nonempty, noGap, overlap⟩ := accepted_append_arguments holder first batch accepted
  obtain ⟨issued, _⟩ := holder_submit_enqueues_span holder ticket first batch openHolder accepted holding unused
  let prior := records holder.issued
  let offset := first - 1
  have within : offset ≤ prior.length := Nat.sub_le_iff_le_add.mpr noGap
  have start : offset + 1 = first := Nat.sub_add_cancel positive
  have remaining : prior.length - offset = Holder.head holder + 1 - first := by
    rw [← start]
    change prior.length - offset = (prior.length + 1) - (offset + 1)
    exact (Nat.add_sub_add_right _ _ _).symm
  have validSlice := append_suffix_slice prior batch offset within (remaining ▸ overlap)
  have updatedRecords : records (Holder.advance holder (.submit ticket first batch)).1.issued =
      prior ++ batch.drop (prior.length - offset) := by
    rw [issued, records_append, records_of_issued, remaining]
  have count : batch.length ≤ (prior ++ batch.drop (prior.length - offset)).length - offset := by
    calc
      batch.length = (((prior ++ batch.drop (prior.length - offset)).drop offset).take batch.length).length :=
        (congrArg List.length validSlice).symm
      _ ≤ ((prior ++ batch.drop (prior.length - offset)).drop offset).length := List.length_take_le' _ _
      _ = _ := List.length_drop
  have exactLast : first + batch.length - 1 = offset + batch.length := by
    exact Nat.sub_add_comm positive
  have batchNonempty := List.length_pos_iff.mpr nonempty
  simp only [updatedRecords, exactLast]
  refine ⟨positive, Nat.lt_of_lt_of_le batchNonempty (Nat.le_add_left _ _), ?_, validSlice⟩
  exact Nat.add_le_of_le_sub' (Nat.le_trans within (List.prefix_append prior _).length_le) count

/-- The pending ticket identifies the exact committed cut needed to
acknowledge the submitted bytes, including any identical retry overlap. -/
theorem holder_submit_span_records (holder : Holder.State Payload) (ticket : Nat) (first : Lsn)
    (batch : List Payload) (openHolder : holder.closed = false)
    (accepted : Holder.refusal holder first batch = none) (holding : Holder.holding holder.moving = false)
    (unused : holder.waiting.lookup ticket = none) :
    let updated := (Holder.advance holder (.submit ticket first batch)).1
    let last := first + batch.length - 1
    let span : Holder.Span := ⟨Holder.recordIndex updated.issued first,
      Holder.recordIndex updated.issued last + 1, last⟩
    let cut := records (updated.issued.take span.stop)
    updated.waiting.lookup ticket = some (.submit span) ∧ span.stop ≤ updated.issued.length ∧
      cut.length = last ∧ ((cut.drop (first - 1)).take batch.length) = batch := by
  let updated := (Holder.advance holder (.submit ticket first batch)).1
  let last := first + batch.length - 1
  obtain ⟨issued, _, pending⟩ := holder_submit_enqueues_span holder ticket first batch openHolder accepted holding unused
  obtain ⟨positive, lastPositive, lastInRange, batchSlice⟩ :=
    holder_submit_records holder ticket first batch openHolder accepted holding unused
  rw [← issued] at pending
  obtain ⟨within, recordsAtCut⟩ := holder_record_index_cut updated.issued last lastPositive lastInRange
  refine ⟨pending, within, ?_, ?_⟩
  · rw [recordsAtCut, List.length_take_of_le lastInRange]
  · have length : last - (first - 1) = batch.length := by
      dsimp only [last]
      rw [Nat.sub_add_comm positive, Nat.add_sub_cancel_left]
    rw [recordsAtCut, List.drop_take, length, List.take_take, Nat.min_self]
    exact batchSlice

/-- An admitted submission issues just its new records. Every element of the
batch is represented by its own atomic issue step before an Accept can send it. -/
theorem holder_submit_refines {g : Genesis} {driver : HolderDriver Payload}
    (proof : HolderEvidence g driver.kernel driver.holder)
    (inheritedFits : driver.holder.inheritedCut ≤ driver.holder.issued.length)
    (ticket : Nat) (first : Lsn) (batch : List Payload) :
    let nextHolder := (Holder.submit driver.holder ticket first batch).1
    let after := submitKernel driver.kernel driver.holder nextHolder
    Steps g driver.kernel after ∧ HolderEvidence g after nextHolder := by
  let h := driver.holder
  have stayed : submitKernel driver.kernel h h = driver.kernel := by
    simp [submitKernel, issueRecords, records]
  dsimp only
  unfold Holder.submit
  split
  · rw [show submitKernel driver.kernel h h = driver.kernel from stayed]
    exact ⟨.refl _, proof⟩
  · split
    · split <;>
        rw [show submitKernel driver.kernel h h = driver.kernel from stayed] <;> exact ⟨.refl _, proof⟩
    · rename_i permitted
      have accepted : Holder.refusal h first batch = none := by
        cases refusal : Holder.refusal h first batch with
        | none => rfl
        | some reason => exact False.elim (permitted reason refusal)
      split
      · rw [show submitKernel driver.kernel h h = driver.kernel from stayed]
        exact ⟨.refl _, proof⟩
      · let added := batch.drop (Holder.head h + 1 - first)
        let next := issueRecords driver.kernel h.ballot added
        let actual := issueRecords driver.kernel h.ballot
          (records ((h.issued ++ added.map Entry.record).drop h.issued.length))
        have exactSystem : actual = next := by
          simp [actual, records_of_issued, next]
        change Steps g driver.kernel actual ∧ HolderEvidence g actual _
        rw [exactSystem]
        have queue : driver.kernel.issued h.ballot = h.issued := proof.issued
        have updates : Steps g driver.kernel next ∧
            next.issued h.ballot = h.issued ++ added.map Entry.record ∧
            next.seed = driver.kernel.seed ∧ next.delivered = driver.kernel.delivered := by
          by_cases empty : added = []
          · have noChange : next = driver.kernel := by simp [next, issueRecords, empty]
            rw [noChange]
            exact ⟨.refl _, by simp [queue, empty], rfl, rfl⟩
          · have writer := refusal_none_writer h first batch accepted
            have openHistory := refusal_none_open h first batch accepted empty
            obtain ⟨steps, exactQueue, installed, delivered⟩ :=
              issueRecords_refines (g := g) proof.seeded writer (queue ▸ openHistory) added
            exact ⟨steps, by rw [show next.issued h.ballot = driver.kernel.issued h.ballot ++
              added.map Entry.record from exactQueue, queue], installed, delivered⟩
        obtain ⟨steps, exactQueue, installed, delivered⟩ := updates
        refine ⟨steps, proof.genesis, exactQueue, ?_, proof.floor, ?_, ?_, ?_, ?_⟩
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

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem seal_report_fence_hint {machine : Seal.State Payload} {hinted : Ballot}
    (reported : Seal.report machine = some (.fenced hinted)) :
    Outcome.classify machine.ballot (Seal.required machine) (Seal.votes machine) false = .fenced hinted := by
  cases phase : machine.phase with
  | installing | done => simp [Seal.report, phase] at reported
  | recovering =>
      simp only [Seal.report, phase] at reported
      split at reported
      · simp at reported
      · split at reported
        · rename_i ballot classification
          split at reported
          · have ballotEq := Seal.Result.fenced.inj (Option.some.inj reported)
            exact classification.trans (congrArg Outcome.Result.fenced ballotEq)
          · simp at reported
        · simp at reported
        · simp at reported
        · split at reported <;> simp at reported

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type}

theorem holder_drive_tracks_request {holder : Holder.State Payload}
    {keeper rpc maxEntries start cut floor : Nat} {entries : List (Entry Payload)}
    (sent : Holder.Effect.send rpc keeper (.accept holder.ballot start entries cut floor) ∈
      (Holder.drive holder keeper maxEntries).2) :
    ((Holder.drive holder keeper maxEntries).1.lanes keeper).flight =
      some (rpc, ⟨start, start + entries.length, cut, floor⟩) := by
  dsimp only [Holder.drive] at sent ⊢
  split at sent
  · exact False.elim (List.not_mem_nil sent)
  · rename_i opened
    rw [ite_eq_right opened]
    split at sent
    · exact False.elim (List.not_mem_nil sent)
    · rename_i sends
      rw [ite_eq_right sends]
      simp only [List.mem_singleton, Holder.Effect.send.injEq, KRequest.accept.injEq] at sent
      obtain ⟨rpc, _, _, first, range, published, retained⟩ := sent
      simp only [Outcome.put, ite_true, rpc, first, range, published, retained]

variable [DecidableEq Payload] [PayloadSize Payload]

/-- Receipt provenance bridges the durable keeper reply to the two lane
frontiers advanced by the actual holder machine. -/
theorem holder_matched_accept_copy {g : Genesis} {s : System Payload}
    {holder : Holder.State Payload} {d : Delivery Payload} {keeper start cut floor len : Nat}
    {entries : List (Entry Payload)}
    (reached : Reachable g s) (evidence : HolderEvidence g s holder)
    (recorded : d ∈ s.delivered) (route : d.message.context.keeper = keeper)
    (sent : d.message.request = .accept holder.ballot start entries cut floor)
    (receipt : d.answer = .accepted len)
    (stored : start + entries.length ≤ len) (within : cut ≤ start + entries.length) :
    ∀ key,
      AcceptedCopy s ⟨keeper, key⟩ holder.ballot
        (holder.issued.take (start + entries.length)) ∧
      PublishedCopy s holder.ballot ⟨keeper, key⟩ (holder.issued.take cut) := by
  obtain ⟨image, after, accepted, count, published, _, _⟩ :=
    accepted_delivery_receipt reached recorded sent receipt
  rw [evidence.issued] at accepted
  have slice : holder.issued.take (start + entries.length) <+: image.log := by
    have length : start + entries.length ≤ image.log.length := count ▸ stored
    exact List.prefix_of_prefix_length_le (List.take_prefix _ _) accepted
      (Nat.le_trans (List.length_take_le _ _) length)
  have cutPrefix := (List.take_prefix_take_left (l := holder.issued) within).trans slice
  have bound : cut ≤ image.cut := by
    rw [Nat.min_eq_left (Nat.le_trans within stored)] at published
    exact published
  intro key
  exact ⟨⟨d, recorded, route, start, entries, cut, floor, len, image, sent, receipt, after, slice⟩,
    d, recorded,
      ⟨route, start, entries, cut, floor, len, image, sent, receipt, after, cutPrefix⟩,
      image, after, Nat.le_trans (List.length_take_le _ _) bound⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem own_reseal_waits_for_chosen (holder : Holder.State Payload) (ticket : Nat)
    (openHolder : holder.closed = false) (unused : holder.waiting.lookup ticket = none) :
    (Holder.reseal holder ticket).1.waiting.lookup ticket = some (.reseal (Holder.chosen holder) holder.nextRpc) := by
  simp [Holder.reseal, openHolder, List.lookup_append, unused]

private theorem finished_reseal (holder : Holder.State Payload) (ticket cut firstRpc head : Nat)
    (waiting : holder.waiting.lookup ticket = some (.reseal cut firstRpc))
    (replied : Holder.Effect.resolve ticket (.ok head) ∈ (Holder.advance holder (.finish ticket)).2) :
    Holder.resealReady holder cut firstRpc = true ∧ head = (cutOf holder.issued cut).1 := by
  change Holder.Effect.resolve ticket (.ok head) ∈
    (match (holder.waiting.lookup ticket).bind (fun
      | .submit span => Holder.appendOutcome holder span
      | .end_ index size => if index < Holder.published holder then some (.ok size) else none
      | .reseal p rpc => if Holder.resealReady holder p rpc then some (.ok (cutOf holder.issued p).1) else none) with
    | none => (holder, [])
    | some result =>
      let closed := holder.closed || match result with | .fenced _ => true | _ => false
      ({holder with waiting := holder.waiting.filter (fun pair => pair.1 != ticket), closed},
       [Holder.Effect.resolve (Payload := Payload) ticket result])).2 at replied
  rw [waiting] at replied
  by_cases published : Holder.resealReady holder cut firstRpc = true
  · have reported : Holder.Result.ok head = .ok (cutOf holder.issued cut).1 := by
      simpa only [Option.bind_some, published, ite_true, List.mem_singleton,
        Holder.Effect.resolve.injEq, true_and] using replied
    exact ⟨published, Holder.Result.ok.inj reported⟩
  · simp [published] at replied

/-- Own re-seal publishes the chosen cut it pinned before starting the round.
It covers each previously acknowledged record of that holder. -/
theorem reseal_covers_own_acks {before after : Holder.State Payload}
    (span : Holder.Span) (ticket last head : Nat)
    (previous : Holder.appendOutcome before span = some (.ok last))
    (index : last = (records (before.issued.take span.stop)).length)
    (extended : before.issued <+: after.issued)
    (request : after.waiting.lookup ticket = some (.reseal (Holder.chosen before) before.nextRpc))
    (response : Holder.Effect.resolve ticket (.ok head) ∈ (Holder.advance after (.finish ticket)).2) :
    last ≤ head := by
  obtain ⟨published, _⟩ := Holder.append_ok_covers_span before span last previous
  have inherited : span.stop ≤ Holder.chosen before :=
    Nat.le_trans published (Holder.published_le_chosen before)
  obtain ⟨_, exactHead⟩ := finished_reseal after ticket _ _ head request response
  have priorInAfter := (List.take_prefix span.stop before.issued).trans extended
  have shorter : before.issued.take span.stop <+: after.issued.take (Holder.chosen before) := by
    apply List.prefix_of_prefix_length_le priorInAfter (List.take_prefix _ _)
    simpa only [List.length_take] using (Nat.le_min.mpr
      ⟨Nat.le_trans (List.length_take_le _ _) inherited, priorInAfter.length_le⟩)
  rw [index, exactHead]
  exact (records_prefix shorter).length_le

theorem fenced_suffix_never_commits {g : Genesis} {s t : System Payload}
    {old newer : Ballot} {seed wanted later : List (Entry Payload)}
    (reached : Reachable g s) (installed : s.seed newer = some seed)
    (excluded : ¬ wanted <+: seed)
    (fenced : old.epoch < newer.epoch ∨ (old.epoch = newer.epoch ∧ old ≠ newer))
    (remaining : Steps g s t) (vote : Chosen g t old later) :
    ¬ wanted <+: later := by
  intro included
  exact excluded (included.trans (fenced_after_seal reached remaining installed vote fenced))

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload]

private def witnessedCut (adopted : List (Entry Payload)) (copy : Seal.Copy Payload) : Nat :=
  let (_, grant, entries) := copy
  if entries.take grant.cut = adopted.take grant.cut && grant.cut ≤ adopted.length then grant.cut else 0

private def knownCut (known : List Link) : Nat :=
  (known.getLast?.map (fun link => link.at + known.length)).getD 0

/-- Election output identifies an actual maximum-ranked copy. A fresh
election appends its own Seal. An identical resumed installation can only use
an already installed own Seal at the end of the elected copy. -/
theorem recovery_shape {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (recovered : Seal.recover state = some recovery) :
    ∃ pick : Seal.Copy Payload,
      Seal.winner (Seal.readyCopies state) = some pick ∧
        recovery.winner = pick.1 ∧ recovery.grant = pick.2.1 ∧ recovery.adopted = pick.2.2 ∧
        ((ValidNext state.genesis recovery.adopted (ownSeal state.ballot recovery.adopted) ∧
          recovery.seed = recovery.adopted ++ [.link (ownSeal state.ballot recovery.adopted)]) ∨
         (recovery.grant.synced = some state.ballot ∧
          recovery.adopted.getLast? = some (.link (ownSeal state.ballot recovery.adopted)) ∧
          recovery.seed = recovery.adopted)) ∧
        recovery.floor = (Seal.readyCopies state).foldl (fun floor copy => max floor copy.2.1.floor) 1 ∧
        recovery.inheritedCut = min ((Seal.readyCopies state).foldl
          (fun cut copy => max cut (witnessedCut recovery.adopted copy)) (knownCut state.known))
          (recovery.seed.length - 1) := by
  unfold Seal.recover at recovered
  split at recovered
  · contradiction
  · change (Seal.winner (Seal.readyCopies state)).bind _ = some recovery at recovered
    cases chose : Seal.winner (Seal.readyCopies state) with
    | none =>
        simp only [chose, Option.bind_none] at recovered
        contradiction
    | some pick =>
        obtain ⟨keeper, grant, log⟩ := pick
        simp only [chose, Option.bind_some] at recovered
        split at recovered
        · contradiction
        · split at recovered
          · contradiction
          · rename_i eligible
            split at recovered
            · have same := Option.some.inj recovered
              subst recovery
              refine ⟨⟨keeper, grant, log⟩, rfl, rfl, rfl, rfl, ?_, rfl, rfl⟩
              by_cases fresh : ValidNext state.genesis log
                (.seal state.ballot.epoch (records log).length state.ballot.proposal state.ballot.tenure)
              · refine .inl ⟨fresh, ?_⟩
                change (if decide (ValidNext state.genesis log (ownSeal state.ballot log)) = true then
                  log ++ [.link (ownSeal state.ballot log)] else log) =
                    log ++ [.link (ownSeal state.ballot log)]
                exact ite_eq_left (decide_eq_true fresh)
              · have active : grant.synced = some state.ballot ∧
                    log.getLast? = some (.link (ownSeal state.ballot log)) := by
                  simpa [fresh, ownSeal] using eligible
                refine .inr ⟨active.1, active.2, ?_⟩
                change (if decide (ValidNext state.genesis log (ownSeal state.ballot log)) = true then
                  log ++ [.link (ownSeal state.ballot log)] else log) = log
                exact ite_eq_right (fun allowed => fresh (of_decide_eq_true allowed))
            · contradiction

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type}

structure SealReceipt (s : System Payload) (b : Ballot) (copy : Seal.Copy Payload) where
  delivery : Delivery Payload
  image : Sigma Payload
  granted : PromisedCopy s b delivery image
  keeper : delivery.message.context.keeper = copy.1
  grant : copy.2.1 = ⟨image.synced, image.log.length, image.cut, image.floor⟩
  entries : copy.2.2 = image.log

/-- A driver may start from stale verified authority. Its supplied links
come from a committed prefix of this stream. -/
def KnownChain (g : Genesis) (s : System Payload) (known : List Link) : Prop :=
  ∃ history, known = links history ∧ Committed g s history

/-- Promise replies and paged Fetch replies are bound to their exact keeper
and ticket. The result of each completed Fetch is the promise's log snapshot. -/
structure SealReceipts (g : Genesis) (s : System Payload) (state : Seal.State Payload) where
  genesis : state.genesis = g
  known : List (Entry Payload)
  knownChain : state.known = links known
  knownBefore : known = [] ∨ ∃ prior, prior.epoch < state.ballot.epoch ∧ Chosen g s prior known
  ready : ∀ copy ∈ Seal.readyCopies state, SealReceipt s state.ballot copy
  counted : ∀ keeper, Seal.votes state keeper = some .ok →
    ∃ grant log, (keeper, grant, log) ∈ Seal.readyCopies state

private def electedImage {s : System Payload} {b : Ballot} {copy : Seal.Copy Payload}
    (receipt : SealReceipt s b copy) : Option (Sigma Payload) :=
  if receipt.image.synced.isSome then some receipt.image else none

private def rankedCopy (copy : Seal.Copy Payload) : Seal.Copy Payload :=
  if copy.2.1.synced.isSome then copy else (copy.1, {copy.2.1 with len := 0, cut := 0}, [])

private theorem rankable_eq_map (copies : List (Seal.Copy Payload)) :
    Seal.rankableCopies copies = copies.map rankedCopy := by
  apply List.map_congr_left
  intro copy _
  rcases copy with ⟨keeper, grant, log⟩
  rfl

private theorem ranked_copy_log {s : System Payload} {b : Ballot} {copy : Seal.Copy Payload}
    (receipt : SealReceipt s b copy) :
    (rankedCopy copy).2.2 = ((electedImage receipt).map Sigma.log).getD [] := by
  simp only [rankedCopy, electedImage, receipt.grant]
  split
  · exact receipt.entries
  · rfl

private theorem rank_before_of_receipts {s : System Payload} {b : Ballot}
    {first second : Seal.Copy Payload} (a : SealReceipt s b first) (c : SealReceipt s b second)
    (ranked : c.image.synced.isSome)
    (best : Seal.rankBefore (rankedCopy first).2.1 (rankedCopy second).2.1 = false) :
    a.image.synced.isSome ∧ compareSnapshot c.image a.image := by
  cases aSynced : a.image.synced with
  | none =>
      cases cSynced : c.image.synced with
      | none => simp [cSynced] at ranked
      | some ballot =>
          have advances : Seal.rankBefore (rankedCopy first).2.1 (rankedCopy second).2.1 = true := by
            simp only [rankedCopy, a.grant, c.grant, aSynced, cSynced, Option.isSome_none,
              Option.isSome_some, Bool.false_eq_true, ite_false, ite_true, Seal.rankBefore, rank]
            apply decide_eq_true
            exact .inl (Nat.zero_lt_succ _)
          rw [advances] at best
          contradiction
  | some ballotA =>
      cases cSynced : c.image.synced with
      | none => simp [cSynced] at ranked
      | some ballotC =>
          have ordered : ¬ (ballotA.epoch + 1 < ballotC.epoch + 1 ∨
              (ballotA.epoch + 1 = ballotC.epoch + 1 ∧ a.image.log.length < c.image.log.length)) := by
            apply of_decide_eq_false
            simp only [rankedCopy, a.grant, c.grant, aSynced, cSynced, Option.isSome_some,
              ite_true, Seal.rankBefore, rank] at best
            exact best
          refine ⟨rfl, ?_⟩
          simp only [compareSnapshot, rank, aSynced, cSynced, Option.map_some, Option.elim_some]
          exact ⟨by omega, fun same => by omega⟩

private def survey {g : Genesis} {s : System Payload} {state : Seal.State Payload}
    (receipts : SealReceipts g s state) : List (Delivery Payload) :=
  (Seal.readyCopies state).attach.map fun copy => (receipts.ready copy.1 copy.2).delivery

private theorem surveyed_of_ready {g : Genesis} {s : System Payload} {state : Seal.State Payload}
    (receipts : SealReceipts g s state) {copy : Seal.Copy Payload} (present : copy ∈ Seal.readyCopies state) :
    (receipts.ready copy present).delivery ∈ survey receipts :=
  List.mem_map.mpr ⟨⟨copy, present⟩, by simp, rfl⟩

private theorem survey_discovery {g : Genesis} {s : System Payload} {state : Seal.State Payload}
    (receipts : SealReceipts g s state) :
    (survey receipts).map (fun d => (replyLinks d).drop (links receipts.known).length) =
      (Seal.readyCopies state).map (fun copy => (links copy.2.2).drop state.known.length) := by
  calc
    _ = (Seal.readyCopies state).attach.map
        (fun copy => (links copy.1.2.2).drop state.known.length) := by
      rw [survey, List.map_map]
      apply List.map_congr_left
      intro copy _
      let receipt := receipts.ready copy.1 copy.2
      change (replyLinks receipt.delivery).drop (links receipts.known).length =
        (links copy.1.2.2).drop state.known.length
      rw [receipts.knownChain, receipt.entries]
      simp [replyLinks, snapshot, receipt.granted.2.2.1]
    _ = _ := List.attach_map_val (f := fun copy : Seal.Copy Payload =>
      (links copy.2.2).drop state.known.length)

variable [DecidableEq Payload] [PayloadSize Payload]

omit [PayloadSize Payload] in
private theorem seal_ready_quorum {g : Genesis} {s : System Payload} {state : Seal.State Payload}
    {recovery : Seal.Recovery Payload} (receipts : SealReceipts g s state)
    (recovered : Seal.recover state = some recovery) {ensemble : Ensemble}
    (named : ensemble ∈ Seal.required state) : Quorum (members ensemble) (fun member =>
      ∃ grant log, (member.keeper, grant, log) ∈ Seal.readyCopies state) := by
  have majority := Seal.seal_needs_majorities state recovery recovered ensemble named
  refine ⟨(fun member => Seal.votes state member.keeper == some .ok), ?_, ?_⟩
  · simpa only [Majority, members, Outcome.keepers, List.length_map, List.countP_map,
      Function.comp_def] using majority
  · intro member _ vote
    exact receipts.counted member.keeper (beq_iff_eq.mp vote)

/-- Lift a fresh W6 election to the kernel election. The sample quorum and
the elected rank are extracted from the machine. Only provenance and the
known lower bound are inputs from the transport and preceding calls. -/
theorem election_refines {g : Genesis} {s : System Payload} {state : Seal.State Payload}
    {recovery : Seal.Recovery Payload}
    (reached : Reachable g s) (fresh : s.seed state.ballot = none)
    (receipts : SealReceipts g s state) (recovered : Seal.recover state = some recovery) :
    ∃ round : SealRound g s state.ballot, round.history = recovery.seed ∧
      round.adopted = recovery.adopted ∧ ValidNext g round.adopted (ownSeal state.ballot round.adopted) := by
  obtain ⟨picked, chosen, _, grant, adopted, installed, _, _⟩ := recovery_shape recovered
  have chosenMember : picked ∈ Seal.rankableCopies (Seal.readyCopies state) :=
    Outcome.bestBy_mem chosen
  rw [rankable_eq_map] at chosenMember
  obtain ⟨source, sourceReady, rated⟩ := List.mem_map.mp chosenMember
  let selected := receipts.ready source sourceReady
  have exactImage : recovery.adopted = (((electedImage selected).map Sigma.log).getD []) := by
    rw [adopted, ← rated]
    exact ranked_copy_log selected
  have compatible : ValidNext g recovery.adopted (ownSeal state.ballot recovery.adopted) ∧
      recovery.seed = recovery.adopted ++ [.link (ownSeal state.ballot recovery.adopted)] := by
    rcases installed with novel | resumed
    · exact ⟨receipts.genesis ▸ novel.1, novel.2⟩
    · have syncedGrant : source.2.1.synced = selected.image.synced :=
        congrArg Seal.Grant.synced selected.grant
      have kept : (rankedCopy source).2.1.synced = selected.image.synced := by
        unfold rankedCopy
        split <;> exact syncedGrant
      have impossible : selected.image.synced = some state.ballot := by
        rw [← kept, rated, ← grant]
        exact resumed.1
      exact False.elim (Nat.lt_irrefl _ (fresh_promise_snapshot_older reached fresh selected.granted impossible))
  have valid : ValidHistory g recovery.adopted := by
    rw [exactImage]
    unfold electedImage
    split
    · exact promise_snapshot_valid reached selected.granted
    · exact .empty
  have clean := valid.new_seal_has_no_reused_link compatible.1
  let round : SealRound g s state.ballot :=
    { known := receipts.known
      promises := survey receipts
      winner := electedImage selected
      knownCommitted := receipts.knownBefore
      granted := by
        intro delivery recorded
        obtain ⟨copy, _, rfl⟩ := List.mem_map.mp recorded
        exact ⟨_, (receipts.ready copy.1 copy.2).granted⟩
      olderSnapshots := by
        intro delivery recorded image vote live synced
        obtain ⟨copy, _, rfl⟩ := List.mem_map.mp recorded
        let actual := receipts.ready copy.1 copy.2
        have equal : actual.image = image := Life.live.inj (actual.granted.2.2.1.symm.trans live)
        exact fresh_promise_snapshot_older reached fresh actual.granted (equal ▸ synced)
      quorate := by
        intro ensemble named
        change ensemble ∈ namedEnsembles g (links receipts.known)
          ((survey receipts).map (fun d => (replyLinks d).drop (links receipts.known).length)) at named
        rw [survey_discovery receipts, ← receipts.knownChain] at named
        have included : ensemble ∈ Seal.required state := by
          simpa only [Seal.required, receipts.genesis] using named
        apply (seal_ready_quorum receipts recovered included).mono
        intro member _ readyCopy
        obtain ⟨grant, log, ready⟩ := readyCopy
        exact ⟨_, surveyed_of_ready receipts ready, (receipts.ready _ ready).keeper⟩
      winnerSource := by
        intro image found
        unfold electedImage at found
        split at found
        · rename_i synced
          have same := Option.some.inj found
          subst image
          exact ⟨_, surveyed_of_ready receipts sourceReady, selected.granted.2.2.1, synced⟩
        · contradiction
      winnerFresh := by
        intro image found
        rw [found] at exactImage
        change recovery.adopted = image.log at exactImage
        exact exactImage ▸ clean
      rankMax := by
        intro delivery recorded image live ranked
        obtain ⟨copy, _, rfl⟩ := List.mem_map.mp recorded
        let contender := receipts.ready copy.1 copy.2
        have same : contender.image = image := Life.live.inj (contender.granted.2.2.1.symm.trans live)
        subst image
        have present : rankedCopy copy.1 ∈ Seal.rankableCopies (Seal.readyCopies state) := by
          rw [rankable_eq_map]
          exact List.mem_map.mpr ⟨_, copy.2, rfl⟩
        have below := Seal.winner_rank_maximal _ picked (rankedCopy copy.1) chosen present
        rw [← rated] at below
        obtain ⟨hasRank, outranks⟩ := rank_before_of_receipts selected contender ranked below
        exact ⟨selected.image, by simp [electedImage, hasRank], outranks⟩ }
  have roundAdopted : round.adopted = recovery.adopted := exactImage.symm
  refine ⟨round, ?_, roundAdopted, ?_⟩
  · rw [SealRound.history, roundAdopted, compatible.2]
  · rw [roundAdopted]
    exact compatible.1

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Initial installation records one seed in the abstract model. Later
publishing RPCs preserve that seed even if the driver retries. -/
theorem elected_seed_steps {g : Genesis} {s : System Payload}
    {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (reached : Reachable g s) (fresh : s.seed state.ballot = none)
    (receipts : SealReceipts g s state) (recovered : Seal.recover state = some recovery) :
    Next g s (s.finishSeal state.ballot recovery.seed) := by
  obtain ⟨round, seed, _, valid⟩ := election_refines reached fresh receipts recovered
  exact seed ▸ Next.sealDone state.ballot round fresh valid

omit [PayloadSize Payload] in
theorem recovery_floor_positive {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (answered : Seal.recover state = some recovery) : 0 < recovery.floor := by
  obtain ⟨_, _, _, _, _, _, floor, _⟩ := recovery_shape answered
  rw [floor]
  exact Nat.lt_of_lt_of_le Nat.zero_lt_one (fold_max_covers _ _ _).1

/-- A seal inherits a floor that reached a majority before its Promise
round, provided the recovery discovers that ensemble. -/
theorem recovery_covers_prior_floor {g : Genesis} {invoked s : System Payload}
    {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (receipts : SealReceipts g s state) (recovered : Seal.recover state = some recovery)
    {ensemble : Ensemble} (named : ensemble ∈ Seal.required state) (floor : Lsn)
    (published : Quorum (members ensemble) (fun member =>
      ∃ (before : System Payload) (image : Sigma Payload), Reachable g before ∧
        before.images member.keeper = .live image ∧ floor ≤ image.floor ∧ Steps g before invoked))
    (matched : ∀ copy (ready : copy ∈ Seal.readyCopies state),
      ∃ before : System Payload, Steps g invoked before ∧
        (receipts.ready copy ready).delivery = Delivery.step (receipts.ready copy ready).delivery.message
          (before.images copy.1)) : floor ≤ recovery.floor := by
  obtain ⟨member, _, publishedCopy, readyCopy⟩ :=
    quorum_overlap published (seal_ready_quorum receipts recovered named)
  obtain ⟨before, image, reached, live, stored, later⟩ := publishedCopy
  obtain ⟨grant, log, ready⟩ := readyCopy
  let receipt := receipts.ready (member.keeper, grant, log) ready
  obtain ⟨promiseState, subsequent, exactDelivery⟩ := matched _ ready
  have stillLive : promiseState.images member.keeper = .live receipt.image :=
    (congrArg Delivery.before exactDelivery).symm.trans receipt.granted.2.2.1
  have retained := (live_cut_floor_persists reached (later.append subsequent) live stillLive).2
  have grantFloor : grant.floor = receipt.image.floor := congrArg Seal.Grant.floor receipt.grant
  have storedAtGrant : floor ≤ grant.floor := by
    rw [grantFloor]
    exact Nat.le_trans stored retained
  obtain ⟨_, _, _, _, _, _, recoveredFloor, _⟩ := recovery_shape recovered
  rw [recoveredFloor]
  exact Nat.le_trans storedAtGrant
    ((fold_max_covers (Seal.readyCopies state) (fun copy => copy.2.1.floor) 1).2 _ ready)

private theorem fold_max_holds {Item : Type} {holds : Nat → Prop} (items : List Item)
    (measure : Item → Nat) (start : Nat) (baseline : holds start)
    (witnessed : ∀ item ∈ items, holds (measure item)) :
    holds (items.foldl (fun lower item => max lower (measure item)) start) := by
  induction items generalizing start with
  | nil => exact baseline
  | cons head tail ih =>
      apply ih (max start (measure head)) _ (fun item found => witnessed item (List.mem_cons_of_mem _ found))
      rcases Nat.le_total (measure head) start with below | above
      · rw [Nat.max_eq_left below]
        exact baseline
      · rw [Nat.max_eq_right above]
        exact witnessed head List.mem_cons_self

private theorem witnessed_recovery_cut {g : Genesis} {s : System Payload}
    {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (reached : Reachable g s) (receipts : SealReceipts g s state)
    (recovered : Seal.recover state = some recovery) (knownPrefix : receipts.known <+: recovery.seed) :
    CommittedBy g s state.ballot.epoch
      (recovery.seed.take (min recovery.inheritedCut recovery.seed.length)) := by
  obtain ⟨_, _, _, _, _, shape, _, inherited⟩ := recovery_shape recovered
  have seedStart : recovery.adopted <+: recovery.seed := by
    rcases shape with fresh | resumed
    · rw [fresh.2]
      exact List.prefix_append _ _
    · rw [resumed.2.2]
      exact List.prefix_rfl
  have knownWitness :
      CommittedBy g s state.ballot.epoch (recovery.seed.take (knownCut state.known)) := by
    rcases receipts.knownBefore with empty | ⟨previous, older, chosen⟩
    · rw [receipts.knownChain, empty]
      exact ⟨state.ballot, .empty _, Nat.le_refl _⟩
    · have bound : knownCut state.known ≤ receipts.known.length := by
        rw [receipts.knownChain]
        exact (committed_valid reached ⟨previous, chosen⟩).last_link_fits
      rw [← take_of_prefix knownPrefix bound]
      exact CommittedBy.prefix ⟨previous, chosen, Nat.le_of_lt older⟩ (List.take_prefix _ _)
  have copiedWitness : ∀ copy ∈ Seal.readyCopies state,
      CommittedBy g s state.ballot.epoch (recovery.seed.take (witnessedCut recovery.adopted copy)) := by
    intro copy found
    obtain ⟨keeper, grant, entries⟩ := copy
    let receipt := receipts.ready (keeper, grant, entries) found
    unfold witnessedCut
    dsimp only
    split
    · rename_i matching
      have stored := promise_snapshot_cut reached receipt.granted
      have equalCut := of_decide_eq_true (Bool.and_eq_true_iff.mp matching).1
      have fits := of_decide_eq_true (Bool.and_eq_true_iff.mp matching).2
      have exactCut : entries.take grant.cut = Keeper.committedLog receipt.image := by
        have exactGrant : grant = ⟨receipt.image.synced, receipt.image.log.length, receipt.image.cut,
          receipt.image.floor⟩ := receipt.grant
        calc
          _ = receipt.image.log.take grant.cut := congrArg (List.take grant.cut) receipt.entries
          _ = _ := congrArg (fun cut => receipt.image.log.take cut) (congrArg Seal.Grant.cut exactGrant)
      rw [← take_of_prefix seedStart fits, ← equalCut, exactCut]
      exact stored
    · exact ⟨state.ballot, .empty _, Nat.le_refl _⟩
  let published := (Seal.readyCopies state).foldl
    (fun cut copy => max cut (witnessedCut recovery.adopted copy)) (knownCut state.known)
  have committed : CommittedBy g s state.ballot.epoch (recovery.seed.take published) :=
    fold_max_holds (holds := fun cut => CommittedBy g s state.ballot.epoch (recovery.seed.take cut))
      (Seal.readyCopies state) (witnessedCut recovery.adopted) (knownCut state.known) knownWitness copiedWitness
  have within : min recovery.inheritedCut recovery.seed.length ≤ published := by
    rw [inherited]
    exact Nat.le_trans (Nat.min_le_left _ _) (Nat.min_le_left _ _)
  exact committed.prefix (List.take_prefix_take_left within)

/-- Every inherited cut comes from a known committed link or a matching
Promise snapshot. A fresh own Seal is outside that cut. -/
theorem recovery_inherited_committed {g : Genesis} {s : System Payload}
    {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (reached : Reachable g s) (fresh : s.seed state.ballot = none)
    (receipts : SealReceipts g s state) (recovered : Seal.recover state = some recovery) :
    CommittedBy g s state.ballot.epoch
      (recovery.seed.take (min recovery.inheritedCut recovery.seed.length)) := by
  apply witnessed_recovery_cut reached receipts recovered
  rcases receipts.knownBefore with empty | ⟨previous, older, chosen⟩
  · rw [empty]
    exact List.nil_prefix
  · have step := elected_seed_steps reached fresh receipts recovered
    have after : Reachable g (s.finishSeal state.ballot recovery.seed) :=
      ⟨reached.1, .next reached.2 step⟩
    have installed : (s.finishSeal state.ballot recovery.seed).seed state.ballot = some recovery.seed := by
      simp [System.finishSeal, System.replace]
    exact (seal_covers after installed (chosen_of_deliveries step.deliveries_mono chosen) older).trans
      (List.dropLast_prefix _)

/-- A resumed installation keeps the same original seed and its publication
bound even if some of the first attempt's replies were lost. -/
theorem resumed_inherited_committed {g : Genesis} {s : System Payload}
    {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (reached : Reachable g s) (installed : s.seed state.ballot = some recovery.seed)
    (receipts : SealReceipts g s state) (recovered : Seal.recover state = some recovery) :
    CommittedBy g s state.ballot.epoch
      (recovery.seed.take (min recovery.inheritedCut recovery.seed.length)) := by
  apply witnessed_recovery_cut reached receipts recovered
  rcases receipts.knownBefore with empty | ⟨_, older, chosen⟩
  · rw [empty]
    exact List.nil_prefix
  · exact (seal_covers reached installed chosen older).trans (List.dropLast_prefix _)

/-- An installation retry may continue an unconsumed issue queue. Authority
already used for a later entry cannot be reopened as a new holder. -/
theorem resumed_seed_matches_queue {g : Genesis} {s : System Payload}
    {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (reached : Reachable g s) (recovered : Seal.recover state = some recovery)
    (present : s.seed state.ballot = some recovery.seed)
    (sameLength : (s.issued state.ballot).length = recovery.seed.length) :
    s.issued state.ballot = recovery.seed ∧
      ValidNext state.genesis recovery.adopted (ownSeal state.ballot recovery.adopted) ∨
    s.issued state.ballot = recovery.seed ∧
      recovery.grant.synced = some state.ballot ∧
      recovery.adopted.getLast? = some (.link (ownSeal state.ballot recovery.adopted)) := by
  obtain ⟨_, suffix, _, _, installed⟩ := seed_shape reached state.ballot recovery.seed present
  have fromSeed : recovery.seed <+: s.issued state.ballot := by
    rw [installed]
    exact List.prefix_append recovery.seed suffix
  have exactQueue := (fromSeed.eq_of_length sameLength.symm).symm
  obtain ⟨_, _, _, _, _, shape, _, _⟩ := recovery_shape recovered
  exact shape.imp (fun fresh => ⟨exactQueue, fresh.1⟩)
    (fun resumed => ⟨exactQueue, resumed.1, resumed.2.1⟩)

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

structure RpcTag where
  actor : Nat
  ticket : Nat
  deriving DecidableEq, Repr

structure TaggedRequest (Payload : Type) where
  tag : RpcTag
  message : Message Payload
  deriving DecidableEq, Repr

structure TaggedReply (Payload : Type) where
  tag : RpcTag
  delivery : Delivery Payload
  deriving DecidableEq, Repr

/-- Drivers track tickets separately from the durable kernel. Two tickets
can carry the same request, including an identical retry. -/
structure DriverTransport (Payload : Type) where
  pending : List (TaggedRequest Payload) := []
  replies : List (TaggedReply Payload) := []

namespace DriverTransport

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

structure Sound (network : DriverTransport Payload) (kernel : System Payload) : Prop where
  requests : (network.pending.map TaggedRequest.message).Perm kernel.net
  recorded : ∀ reply ∈ network.replies, reply.delivery ∈ kernel.delivered

def send (network : DriverTransport Payload) (packet : TaggedRequest Payload) :
    DriverTransport Payload :=
  {network with pending := packet :: network.pending}

def removeRequest (network : DriverTransport Payload) (packet : TaggedRequest Payload) :
    DriverTransport Payload :=
  {network with pending := network.pending.erase packet}

def deliver (network : DriverTransport Payload) (kernel : System Payload)
    (packet : TaggedRequest Payload) : DriverTransport Payload :=
  let written := Delivery.step packet.message (kernel.images packet.message.context.keeper)
  {network.removeRequest packet with replies := ⟨packet.tag, written⟩ :: network.replies}

def spend (network : DriverTransport Payload) (reply : TaggedReply Payload) : DriverTransport Payload :=
  {network with replies := network.replies.erase reply}

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem Sound.request_pending {network : DriverTransport Payload} {kernel : System Payload}
    (tracks : network.Sound kernel) {packet : TaggedRequest Payload} (pending : packet ∈ network.pending) :
    packet.message ∈ kernel.net :=
  tracks.requests.mem_iff.mp (List.mem_map_of_mem pending)

omit [PayloadSize Payload] in
private theorem Sound.erase_request {network : DriverTransport Payload} {kernel : System Payload}
    (tracks : network.Sound kernel) {packet : TaggedRequest Payload} (pending : packet ∈ network.pending) :
    ((network.removeRequest packet).pending.map TaggedRequest.message).Perm
      (kernel.drop packet.message).net := by
  have whole := (List.perm_cons_erase pending).map TaggedRequest.message
  have snapshot := List.perm_cons_erase (tracks.request_pending pending)
  exact (whole.symm.trans (tracks.requests.trans snapshot)).cons_inv

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem Sound.send {network : DriverTransport Payload} {kernel : System Payload}
    (tracks : network.Sound kernel) (packet : TaggedRequest Payload) :
    (network.send packet).Sound (kernel.send packet.message) :=
  ⟨tracks.requests.cons _, tracks.recorded⟩

omit [PayloadSize Payload] in
theorem Sound.removeRequest {network : DriverTransport Payload} {kernel : System Payload}
    (tracks : network.Sound kernel) (packet : TaggedRequest Payload) (pending : packet ∈ network.pending) :
    (network.removeRequest packet).Sound (kernel.drop packet.message) :=
  ⟨tracks.erase_request pending, tracks.recorded⟩

theorem Sound.deliver {network : DriverTransport Payload} {kernel : System Payload}
    (tracks : network.Sound kernel) (packet : TaggedRequest Payload) (pending : packet ∈ network.pending) :
    (network.deliver kernel packet).Sound (kernel.deliver packet.message) := by
  refine ⟨tracks.erase_request pending, ?_⟩
  intro reply seen
  rcases List.mem_cons.mp seen with rfl | earlier
  · exact List.mem_cons_self
  · exact List.mem_cons_of_mem _ (tracks.recorded reply earlier)

omit [PayloadSize Payload] in
theorem Sound.spend {network : DriverTransport Payload} {kernel : System Payload}
    (tracks : network.Sound kernel) (reply : TaggedReply Payload) :
    (network.spend reply).Sound kernel :=
  ⟨tracks.requests, fun found queued => tracks.recorded found (List.mem_of_mem_erase queued)⟩

end DriverTransport
end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

variable {Payload : Type}

/-- Starting a move learns only a new physical replica. Rotating a present
member's history key stays on its existing lane without sending Join. -/
theorem move_learner_join [DecidableEq Payload] [PayloadSize Payload] {state : Holder.State Payload}
    {destination : Holder.Destination} {rpc : Nat} {keeper : KeeperId} {genesis : Genesis}
    (emitted : Holder.Effect.send rpc keeper (.join genesis .learn) ∈
      (Holder.advance state (.startMove destination)).2) :
    keeper = destination.member.keeper ∧ genesis = state.genesis ∧
      keeper ∉ Outcome.keepers (Holder.governing state) := by
  change Holder.Effect.send rpc keeper (.join genesis .learn) ∈
    ((if _ then _ else _) : Holder.Transition Payload).2 at emitted
  split at emitted
  · exact False.elim (List.not_mem_nil emitted)
  · rename_i starts
    split at emitted
    · exact False.elim (List.not_mem_nil emitted)
    · rename_i noRotation
      have admits : Holder.moveAdmissible state destination = true := by
        by_cases granted : Holder.moveAdmissible state destination = true
        · exact granted
        · exact False.elim (starts (by simp [Bool.eq_false_of_ne_true granted]))
      have different := Bool.eq_false_of_ne_true noRotation
      have outside : destination.member.keeper ∉ Outcome.keepers (Holder.governing state) := by
        simp only [Holder.moveAdmissible, different, Bool.false_or, Bool.and_eq_true] at admits
        simpa [List.contains_iff_mem] using admits.1
      have exactSend := Holder.Effect.send.inj (List.mem_singleton.mp emitted)
      exact ⟨exactSend.2.1, (KRequest.join.inj exactSend.2.2).1, exactSend.2.1.symm ▸ outside⟩

/-- Move admission promises only to its new physical learner, on the same
ballot. A history-key rotation continues on the existing lane. -/
theorem move_learner_promise {state : Holder.State Payload}
    {destination : Holder.Destination} {pending rpc : Nat} {keeper : KeeperId} {ballot : Ballot}
    (joining : state.moving = .joining destination pending) (route : keeper = destination.member.keeper)
    (emitted : Holder.Effect.send rpc keeper (.promise ballot .none) ∈
      (Holder.receive state pending keeper (some .joined)).2) :
    ballot = state.ballot ∧ keeper ∉ Outcome.keepers (Holder.governing state) := by
  subst keeper
  simp only [Holder.receive, joining] at emitted
  split at emitted
  · split at emitted
    · change Holder.Effect.send rpc destination.member.keeper (.promise ballot .none) ∈
          [.moveDone .unavailable] at emitted
      simp at emitted
    · rename_i permitted
      have facts := List.mem_singleton.mp emitted
      have asked := (Holder.Effect.send.inj facts).2.2
      exact ⟨(KRequest.promise.inj asked).1, by
        simpa only [List.contains_iff_mem] using permitted⟩
  · rename_i mismatched
    exact False.elim (mismatched (by simp))

/-- Joining and transferring the current ballot leave a governing member's
promise intact. The move's only Promise is routed outside those members. -/
theorem own_move_never_fences [DecidableEq Payload] [PayloadSize Payload]
    {holder : Holder.State Payload} {kernel : System Payload} {packet : Message Payload}
    {keeper : KeeperId} {before : Sigma Payload}
    (governs : keeper ∈ Outcome.keepers (Holder.governing holder))
    (live : kernel.images keeper = .live before)
    (transfer :
      (∃ genesis, packet.request = .join genesis .learn) ∨
      (∃ start entries cut floor, packet.request = .accept holder.ballot start entries cut floor) ∨
      (∃ guard, packet.request = .promise holder.ballot guard ∧
        packet.context.keeper ∉ Outcome.keepers (Holder.governing holder))) :
    ∃ after, (kernel.deliver packet).images keeper = .live after ∧ after.promised = before.promised := by
  by_cases routed : keeper = packet.context.keeper
  · have framed :
        ∃ after, (Keeper.step (.live before) packet.request packet.context).1 = .live after ∧
          after.promised = before.promised := by
      rcases transfer with ⟨genesis, join⟩ | ⟨start, entries, cut, floor, accept⟩ | ⟨_, _, outside⟩
      · rw [join]
        have changes := Keeper.step_changes before (.join genesis .learn) packet.context
        generalize (Keeper.step (.live before) (.join genesis .learn) packet.context).1 = result at changes ⊢
        cases changes
        exact ⟨before, rfl, rfl⟩
      · rw [accept]
        have changes := Keeper.step_changes before (.accept holder.ballot start entries cut floor) packet.context
        generalize (Keeper.step (.live before) (.accept holder.ballot start entries cut floor)
          packet.context).1 = result at changes ⊢
        cases changes <;> exact ⟨_, rfl, rfl⟩
      · exact False.elim (outside (routed ▸ governs))
    obtain ⟨after, installed, preserved⟩ := framed
    refine ⟨after, ?_, preserved⟩
    simpa [System.deliver, System.replace, Delivery.step, ← routed, live] using installed
  · exact ⟨before, by simpa [System.deliver, System.replace, routed] using live, rfl⟩

/-- A move's issue step cannot change its ballot or any issued record. -/
theorem move_keeps_ballot_and_records (state : Holder.State Payload) :
    let next := (Holder.issueMove state).1
    next.ballot = state.ballot ∧ records next.issued = records state.issued := by
  unfold Holder.issueMove
  split
  · split
    · simp only [records_append, show records ([.link _] : List (Entry Payload)) = [] from rfl,
        List.append_nil, true_and]
    · exact ⟨rfl, rfl⟩
  · exact ⟨rfl, rfl⟩

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

variable {Payload : Type}

private def markAccepted (lane : Holder.Lane) (rpc : Nat) (flight : Holder.AcceptFlight) : Holder.Lane :=
  { lane with
    flight := none
    vote := some .ok
    needsPromise := false
    publication := some (rpc, flight.cut)
    acked := max lane.acked flight.stop
    published := max lane.published flight.cut
    floor := max lane.floor flight.floor }

/-- The outstanding move ticket belongs to Join or Promise, not Accept. -/
def Holder.Move.acceptsTicket (mode : Holder.Move) (keeper : KeeperId) (rpc : Nat) : Prop :=
  match mode with
  | .joining destination pending | .promising destination pending =>
    ¬ (rpc = pending ∧ keeper = destination.member.keeper)
  | _ => True

/-- A matched, successful Accept clears its flight and advances the active
lane using the request's own acknowledged range and publication cut. A
learner reply also preserves the move because it records a successful vote. -/
theorem holder_accept_updates_lane (holder : Holder.State Payload) (keeper : KeeperId)
    (rpc length : Nat) (flight : Holder.AcceptFlight)
    (routed : holder.moving.acceptsTicket keeper rpc)
    (notRenewal : (holder.lanes keeper).promiseFlight ≠ some rpc)
    (pending : (holder.lanes keeper).flight = some (rpc, flight))
    (covered : flight.stop ≤ length) :
    Holder.receive holder rpc keeper (some (.accepted length)) =
      ({holder with lanes := Outcome.put holder.lanes keeper (markAccepted (holder.lanes keeper) rpc flight)}, []) := by
  let updated := {holder with lanes := Outcome.put holder.lanes keeper (markAccepted (holder.lanes keeper) rpc flight)}
  change Holder.receive holder rpc keeper (some (.accepted length)) = (updated, [])
  have nextVote : (updated.lanes keeper).vote = some .ok := by
    simp [updated, Outcome.put, markAccepted]
  cases phase : holder.moving with
  | idle | linked =>
      simp only [Holder.receive, phase]
      change (if (holder.lanes keeper).promiseFlight = some rpc then _ else _) = _
      rw [ite_eq_right notRenewal]
      change (match (holder.lanes keeper).flight with | some (pending, sent) => _ | none => _) = _
      rw [pending]
      simp [covered, updated, markAccepted]
  | joining destination ticket | promising destination ticket =>
      have notMove : ¬ (rpc = ticket ∧ keeper = destination.member.keeper) := by
        simpa [Holder.Move.acceptsTicket, phase] using routed
      simp only [Holder.receive, phase]
      rw [ite_eq_right (fun hits => notMove ⟨of_decide_eq_true (Bool.and_eq_true_iff.mp hits).1,
        of_decide_eq_true (Bool.and_eq_true_iff.mp hits).2⟩)]
      change (if (holder.lanes keeper).promiseFlight = some rpc then _ else _) = _
      rw [ite_eq_right notRenewal]
      change (match (holder.lanes keeper).flight with | some (pending, sent) => _ | none => _) = _
      rw [pending]
      simp [covered, updated, markAccepted]
  | catchingUp destination | holding destination =>
      simp only [Holder.receive, phase]
      let finish (result : Holder.Transition Payload) : Holder.Transition Payload :=
        if keeper = destination.member.keeper && (holder.lanes keeper).flight.any (fun p => p.1 == rpc) &&
            (result.1.lanes keeper).vote != some .ok then
          ({result.1 with moving := .idle}, [.moveDone .unavailable])
        else (result.1, result.2)
      change finish _ = (updated, [])
      have same : finish (updated, []) = (updated, []) := by
        simp [finish, nextVote]
      rw [← same]
      congr 1
      change (if (holder.lanes keeper).promiseFlight = some rpc then _ else _) = _
      rw [ite_eq_right notRenewal]
      change (match (holder.lanes keeper).flight with | some (pending, sent) => _ | none => _) = _
      rw [pending]
      simp [covered, updated, markAccepted]

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- A matched reply preserves the holder's issue queue and substitutes
durable receipt evidence for the advanced acceptance and publication bounds. -/
theorem holder_accept_preserves_publication {g : Genesis} {s : System Payload}
    {holder : Holder.State Payload} {d : Delivery Payload} {seed entries : List (Entry Payload)}
    {keeper : KeeperId} {rpc start cut floor len : Nat}
    (reached : Reachable g s) (prior : HolderPublication g s holder)
    (seeded : s.seed holder.ballot = some seed) (sealCut : holder.sealCut = seed.length)
    (routed : holder.moving.acceptsTicket keeper rpc)
    (notRenewal : (holder.lanes keeper).promiseFlight ≠ some rpc)
    (pending : (holder.lanes keeper).flight = some (rpc, ⟨start, start + entries.length, cut, floor⟩))
    (recorded : d ∈ s.delivered) (route : d.message.context.keeper = keeper)
    (request : d.message.request = .accept holder.ballot start entries cut floor)
    (received : d.answer = .accepted len) (stored : start + entries.length ≤ len)
    (within : cut ≤ start + entries.length) :
    HolderPublication g s (Holder.receive holder rpc keeper (some (.accepted len))).1 := by
  let stop := start + entries.length
  let flight : Holder.AcceptFlight := ⟨start, stop, cut, floor⟩
  let after := {holder with lanes := Outcome.put holder.lanes keeper (markAccepted (holder.lanes keeper) rpc flight)}
  have actual := holder_accept_updates_lane holder keeper rpc len flight routed notRenewal pending stored
  rw [actual]
  change HolderPublication g s after
  have copies := holder_matched_accept_copy reached prior.toHolderEvidence recorded route request received stored within
  obtain ⟨image, _, issued, length, _, _, _⟩ := accepted_delivery_receipt reached recorded request received
  have fits : stop ≤ holder.issued.length := by
    rw [← prior.issued]
    exact Nat.le_trans (length ▸ stored) issued.length_le
  have exactLane : after.lanes keeper = markAccepted (holder.lanes keeper) rpc flight := by
    simp [after, Outcome.put]
  have otherLane (k : KeeperId) (other : k ≠ keeper) : after.lanes k = holder.lanes k := by
    simp [after, Outcome.put, other]
  have acked : (after.lanes keeper).acked = max (holder.lanes keeper).acked stop := by
    rw [exactLane]
    rfl
  have published : (after.lanes keeper).published = max (holder.lanes keeper).published cut := by
    rw [exactLane]
    rfl
  refine ⟨⟨prior.genesis, prior.issued, prior.seeded, prior.floor, prior.inherited, ?_, ?_, ?_⟩, ?_⟩
  · intro k
    by_cases same : k = keeper
    · subst k
      rw [acked]
      exact Nat.max_le.mpr ⟨prior.bounds keeper, fits⟩
    · rw [otherLane k same]
      exact prior.bounds k
  · intro member positive
    by_cases same : member.keeper = keeper
    · rw [same, acked] at positive ⊢
      by_cases smaller : stop ≤ (holder.lanes keeper).acked
      · rw [Nat.max_eq_left smaller] at positive ⊢
        simpa only [same] using prior.anchors member (by simpa only [same] using positive)
      · rw [Nat.max_eq_right (Nat.le_of_not_ge smaller)]
        obtain ⟨id, key⟩ := member
        change id = keeper at same
        subst id
        exact (copies key).1
    · rw [otherLane member.keeper same] at positive ⊢
      exact prior.anchors member positive
  · intro member positive
    by_cases same : member.keeper = keeper
    · by_cases smaller : stop ≤ (holder.lanes keeper).acked
      · have kept : Holder.voteLength after member.keeper = Holder.voteLength holder member.keeper := by
          simp only [Holder.voteLength, show after.sealCut = holder.sealCut from rfl, same, acked,
            Nat.max_eq_left smaller]
        rw [kept] at positive ⊢
        exact prior.votes member positive
      · have advanced : (after.lanes member.keeper).acked = stop := by
          rw [same, acked, Nat.max_eq_right (Nat.le_of_not_ge smaller)]
        have entered : holder.sealCut ≤ stop := by
          by_cases enough : holder.sealCut ≤ stop
          · exact enough
          · simp only [Holder.voteLength, show after.sealCut = holder.sealCut from rfl, advanced,
              ite_eq_right enough, Nat.lt_irrefl] at positive
        have voted := accepted_receipt_votes reached recorded request received seeded
          (Nat.le_trans (sealCut ▸ entered) stored)
        obtain ⟨log, exactVote, order, logLen⟩ := voted
        refine ⟨log, ⟨d, recorded, (route.trans same.symm) ▸ exactVote⟩, ?_⟩
        simp only [Holder.voteLength, show after.sealCut = holder.sealCut from rfl, advanced,
          ite_eq_left entered, show after.issued = holder.issued from rfl]
        rw [← prior.issued]
        exact List.prefix_of_prefix_length_le (List.take_prefix _ _) order
          (Nat.le_trans (List.length_take_le _ _) (logLen ▸ stored))
    · have kept : Holder.voteLength after member.keeper = Holder.voteLength holder member.keeper := by
        simp only [Holder.voteLength, show after.sealCut = holder.sealCut from rfl, otherLane _ same]
      rw [kept] at positive ⊢
      exact prior.votes member positive
  · intro member positive
    by_cases same : member.keeper = keeper
    · rw [same, published] at positive ⊢
      by_cases smaller : cut ≤ (holder.lanes keeper).published
      · rw [Nat.max_eq_left smaller] at positive ⊢
        simpa only [same] using prior.cuts member (by simpa only [same] using positive)
      · rw [Nat.max_eq_right (Nat.le_of_not_ge smaller)]
        obtain ⟨id, key⟩ := member
        change id = keeper at same
        subst id
        exact (copies key).2
    · rw [otherLane member.keeper same] at positive ⊢
      exact prior.cuts member positive

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type}

structure ImplState (Payload : Type) where
  kernel : System Payload
  transport : DriverTransport Payload
  holders : Ballot → Option (Holder.State Payload) := fun _ => none
  elections : Nat → Option (Seal.State Payload) := fun _ => none
  observers : Nat → Option Observe.State := fun _ => none
  writers : List (WriterEvent Nat Nat) := []

def abs (state : ImplState Payload) : System Payload := state.kernel

variable [DecidableEq Payload] [PayloadSize Payload]

structure HolderAt (g : Genesis) (kernel : System Payload) (b : Ballot) (holder : Holder.State Payload) : Prop where
  ballot : holder.ballot = b
  publication : HolderPublication g kernel holder
  seed : ∃ seed, kernel.seed holder.ballot = some seed ∧ holder.sealCut = seed.length ∧
    holder.firstOwnLsn = (records seed).length + 1
  inheritedFits : holder.inheritedCut ≤ holder.issued.length
  publishedFits : ∀ keeper, (holder.lanes keeper).published ≤ holder.issued.length

omit [DecidableEq Payload] [PayloadSize Payload] in
/-- The published index selects a committed prefix of the actual issue queue. -/
theorem HolderAt.published_cut {g : Genesis} {kernel : System Payload} {b : Ballot}
    {holder : Holder.State Payload} (evidence : HolderAt g kernel b holder) :
    Holder.published holder ≤ holder.issued.length ∧
      Committed g kernel (holder.issued.take (Holder.published holder)) := by
  have chosen := Holder.published_le_chosen holder
  have fits := Nat.le_trans chosen (chosen_within_issued holder evidence.inheritedFits)
  obtain ⟨winner, _, published⟩ :=
    holder_chosen_committed evidence.publication.toHolderEvidence fits chosen
  exact ⟨fits, ⟨winner, published⟩⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
/-- When a Holder has finished publishing its issue queue, the published
index identifies that entire committed history. -/
theorem HolderAt.complete_publication {g : Genesis} {kernel : System Payload} {b : Ballot}
    {holder : Holder.State Payload} (evidence : HolderAt g kernel b holder)
    (ready : holder.issued.length ≤ Holder.published holder) :
    Holder.published holder = holder.issued.length ∧ Committed g kernel holder.issued := by
  obtain ⟨fits, published⟩ := evidence.published_cut
  have exactCut := Nat.le_antisymm fits ready
  exact ⟨exactCut, by simpa [exactCut] using published⟩

/-- Admission rejects overlap with the inherited epochs. A new append at the
end of the issue queue also begins at or after the first own LSN. -/
theorem holder_admitted_first_owned {g : Genesis} {kernel : System Payload} {b : Ballot}
    {holder : Holder.State Payload} (reached : Reachable g kernel) (ready : HolderAt g kernel b holder)
    (first : Lsn) (batch : List Payload) (accepted : Holder.refusal holder first batch = none) :
    holder.firstOwnLsn ≤ first := by
  obtain ⟨seed, installed, _, start⟩ := ready.seed
  obtain ⟨tail, queue, _⟩ := issued_seed_tail reached installed
  have basis : seed <+: holder.issued := by
    rw [← ready.publication.issued, queue]
    exact List.prefix_append _ tail
  have firstOwnFits : holder.firstOwnLsn ≤ Holder.head holder + 1 := by
    rw [start]
    exact Nat.succ_le_succ (records_prefix basis).length_le
  obtain ⟨_, nonempty, _, _⟩ := accepted_append_arguments holder first batch accepted
  apply Nat.le_of_not_gt
  intro inherited
  have overlap : 0 < min batch.length (Holder.head holder + 1 - first) :=
    Nat.lt_min.mpr ⟨List.length_pos_iff.mpr nonempty, Nat.sub_pos_of_lt (Nat.lt_of_lt_of_le inherited firstOwnFits)⟩
  unfold Holder.refusal at accepted
  simp only [decide_eq_true overlap, decide_eq_true inherited, Bool.true_or, Bool.true_and, Bool.or_true] at accepted
  repeat' first | contradiction | split at accepted

structure Inv (g : Genesis) (state : ImplState Payload) : Prop where
  reachable : Reachable g (abs state)
  transport : state.transport.Sound (abs state)
  holders : ∀ b h, state.holders b = some h → HolderAt g (abs state) b h
  writers : WriterDiscipline state.writers

def ImplState.initial : ImplState Payload := ⟨System.initial, {}, fun _ => none, fun _ => none, fun _ => none, []⟩

theorem impl_initial_inv {g : Genesis} (formed : g.WellFormed) : Inv g (ImplState.initial : ImplState Payload) :=
  ⟨⟨formed, .refl _⟩, ⟨.nil, fun _ pending => False.elim (List.not_mem_nil pending)⟩,
    fun _ _ absent => by contradiction,
    ⟨fun _ appears => False.elim (List.not_mem_nil appears),
      fun appears => False.elim (List.not_mem_nil appears)⟩⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem HolderEvidence.carry {g : Genesis} {s t : System Payload}
    {h : Holder.State Payload} (evidence : HolderEvidence g s h)
    (queue : t.issued h.ballot = s.issued h.ballot)
    (seed : t.seed h.ballot = s.seed h.ballot)
    (receipts : s.delivered ⊆ t.delivered) : HolderEvidence g t h := by
  refine ⟨evidence.genesis, queue.trans evidence.issued, seed.symm ▸ evidence.seeded,
    evidence.floor, ?_, evidence.bounds, ?_, ?_⟩
  · obtain ⟨b, compatible, committed⟩ := evidence.inherited
    exact ⟨b, compatible, chosen_of_deliveries receipts committed⟩
  · intro member positive
    exact accepted_copy_preserved (evidence.anchors member positive) receipts
  · intro member positive
    obtain ⟨log, ⟨d, recorded, voted⟩, covered⟩ := evidence.votes member positive
    exact ⟨log, ⟨d, receipts recorded, voted⟩, covered⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem PublishedCopy.retained {s t : System Payload} {ballot : Ballot}
    {member : Member} {history : List (Entry Payload)} (held : PublishedCopy s ballot member history)
    (received : s.delivered ⊆ t.delivered) : PublishedCopy t ballot member history := by
  obtain ⟨d, recorded, accepted, image, live, through⟩ := held
  exact ⟨d, received recorded, accepted, image, live, through⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem HolderAt.carry {g : Genesis} {s t : System Payload} {b : Ballot}
    {holder : Holder.State Payload} (ready : HolderAt g s b holder)
    (queue : t.issued holder.ballot = s.issued holder.ballot)
    (seed : t.seed holder.ballot = s.seed holder.ballot)
    (received : s.delivered ⊆ t.delivered) : HolderAt g t b holder := by
  exact ⟨ready.ballot,
    ⟨ready.publication.toHolderEvidence.carry queue seed received,
      fun member positive => (ready.publication.cuts member positive).retained received⟩,
    seed.symm ▸ ready.seed, ready.inheritedFits, ready.publishedFits⟩

inductive NetworkEvent (Payload : Type) where
  | deliver (packet : TaggedRequest Payload)
  | drop (packet : TaggedRequest Payload)
  | duplicate (packet : TaggedRequest Payload)
  | spend (reply : TaggedReply Payload)
  | restart
  | lose (member : Member)
  | wipe (keeper : KeeperId)

def NetworkEvent.enabled (state : ImplState Payload) : NetworkEvent Payload → Prop
  | .deliver packet | .drop packet | .duplicate packet => packet ∈ state.transport.pending
  | .spend reply => reply ∈ state.transport.replies
  | _ => True

def ImplState.networkStep (state : ImplState Payload) : NetworkEvent Payload → ImplState Payload
  | .deliver packet =>
      { state with
        kernel := state.kernel.deliver packet.message
        transport := state.transport.deliver state.kernel packet }
  | .drop packet =>
      { state with
        kernel := state.kernel.drop packet.message
        transport := state.transport.removeRequest packet }
  | .duplicate packet =>
      { state with
        kernel := state.kernel.send packet.message
        transport := state.transport.send packet }
  | .spend reply => {state with transport := state.transport.spend reply}
  | .restart => state
  | .lose member => {state with kernel := state.kernel.lose member}
  | .wipe keeper => {state with kernel := state.kernel.wipe keeper}

private theorem network_abstract_step {g : Genesis} {state : ImplState Payload}
    (tracks : state.transport.Sound state.kernel) (event : NetworkEvent Payload)
    (enabled : event.enabled state) :
    Next g (abs state) (abs (state.networkStep event)) := by
  cases event with
  | deliver packet => exact .deliver packet.message (tracks.request_pending enabled)
  | drop packet => exact .drop packet.message (tracks.request_pending enabled)
  | duplicate packet => exact .dup packet.message (tracks.request_pending enabled)
  | spend | restart => exact .restart _
  | lose member => exact .lose member
  | wipe keeper => exact .wipe keeper

private theorem network_tracks {state : ImplState Payload}
    (tracks : state.transport.Sound state.kernel) (event : NetworkEvent Payload)
    (enabled : event.enabled state) :
    (state.networkStep event).transport.Sound (abs (state.networkStep event)) := by
  cases event with
  | deliver packet => exact tracks.deliver packet enabled
  | drop packet => exact tracks.removeRequest packet enabled
  | duplicate packet => exact tracks.send packet
  | spend reply => exact tracks.spend reply
  | restart => exact tracks
  | lose | wipe => exact ⟨tracks.requests, tracks.recorded⟩

theorem impl_network_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (event : NetworkEvent Payload) (enabled : event.enabled state) :
    let after := state.networkStep event
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let after := state.networkStep event
  have reached := network_abstract_step (g := g) safe.transport event enabled
  refine ⟨⟨⟨safe.reachable.1, .next safe.reachable.2 reached⟩,
    network_tracks safe.transport event enabled, ?_, ?_⟩, .next (.refl _) reached⟩
  · intro b holder installed
    have same : after.holders b = state.holders b := by cases event <;> rfl
    have prior := safe.holders b holder (same.symm.trans installed)
    exact prior.carry (by cases event <;> rfl) (by cases event <;> rfl) reached.deliveries_mono
  · cases event <;> exact safe.writers

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type}

private def tagHolderSend (actor : Nat) (ctx : Ctx) : Holder.Effect Payload → Option (TaggedRequest Payload)
  | .send rpc keeper request => if keeper = ctx.keeper then some ⟨⟨actor, rpc⟩, ⟨request, ctx⟩⟩ else none
  | _ => none

private theorem tag_projects_send (actor : Nat) (ctx : Ctx) (effect : Holder.Effect Payload) :
    (tagHolderSend actor ctx effect).map TaggedRequest.message = deliverable ctx effect := by
  cases effect with
  | send rpc keeper request =>
      simp only [tagHolderSend, deliverable]
      split <;> rfl
  | resolve | moveDone => rfl

private theorem drive_packet_sound (state : ImplState Payload) (holder : Holder.State Payload)
    (actor : Nat) (ctx : Ctx) (limit : Nat) (tracks : state.transport.Sound state.kernel) :
    let packet := (Holder.drive holder ctx.keeper limit).2.head?.bind (tagHolderSend actor ctx)
    let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
    let network := (packet.map state.transport.send).getD state.transport
    network.Sound (driver.drive ctx limit).kernel := by
  let effect := (Holder.drive holder ctx.keeper limit).2.head?
  let packet := effect.bind (tagHolderSend actor ctx)
  let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
  have sent : packet.map TaggedRequest.message = effect.bind (deliverable ctx) := by
    cases choice : effect <;> simp [packet, choice, tag_projects_send]
  change ((packet.map state.transport.send).getD state.transport).Sound
    (match effect.bind (deliverable ctx) with
    | none => state.kernel
    | some message => state.kernel.send message)
  rw [← sent]
  cases packet with
  | none => exact tracks
  | some packet => exact tracks.send packet

def ImplState.holderDrive (state : ImplState Payload) (actor : Nat) (ballot : Ballot)
    (holder : Holder.State Payload) (ctx : Ctx) (maxEntries : Nat) : ImplState Payload :=
  let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
  let after := driver.drive ctx maxEntries
  let packet := (Holder.drive holder ctx.keeper maxEntries).2.head?.bind (tagHolderSend actor ctx)
  { state with
    kernel := after.kernel
    holders := System.replace state.holders ballot (some after.holder)
    transport := (packet.map state.transport.send).getD state.transport }

private theorem drive_keeps_published (holder : Holder.State Payload) (target member : KeeperId)
    (maxEntries : Nat) :
    ((Holder.drive holder target maxEntries).1.lanes member).published = (holder.lanes member).published := by
  dsimp only [Holder.drive]
  split
  · rfl
  · split
    · rfl
    · by_cases same : member = target
      · subst member
        simp [Outcome.put]
      · simp [Outcome.put, same]

variable [DecidableEq Payload] [PayloadSize Payload]

theorem impl_holder_drive_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (ballot : Ballot) (holder : Holder.State Payload)
    (present : state.holders ballot = some holder) (ctx : Ctx) (maxEntries : Nat) :
    let after := state.holderDrive actor ballot holder ctx maxEntries
    Inv g after ∧ Steps g (abs state) (abs after) := by
  have active := safe.holders ballot holder present
  let sound := active.publication.toHolderEvidence
  let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
  let after := state.holderDrive actor ballot holder ctx maxEntries
  obtain ⟨nextHolder, advances⟩ := holder_drive_refines (driver := driver) sound ctx maxEntries
  refine ⟨⟨⟨safe.reachable.1, safe.reachable.2.append advances⟩,
    drive_packet_sound state holder actor ctx maxEntries safe.transport, ?_, safe.writers⟩, advances⟩
  intro b updated installed
  by_cases same : b = ballot
  · subst b
    have equality : (driver.drive ctx maxEntries).holder = updated := by
      exact Option.some.inj (by simpa only [ImplState.holderDrive, System.replace, ite_true] using installed)
    subst updated
    have shape := drive_does_not_change_issued holder ctx.keeper maxEntries
    have seed : (driver.drive ctx maxEntries).kernel.seed holder.ballot = state.kernel.seed holder.ballot := by
      unfold HolderDriver.drive
      split <;> split <;> rfl
    refine ⟨shape.ballot.trans active.ballot, ⟨nextHolder, ?_⟩, ?_, ?_, ?_⟩
    · intro member positive
      have published := drive_keeps_published holder ctx.keeper member.keeper maxEntries
      change 0 < ((Holder.drive holder ctx.keeper maxEntries).1.lanes member.keeper).published at positive
      rw [published] at positive
      change PublishedCopy (driver.drive ctx maxEntries).kernel (Holder.drive holder ctx.keeper maxEntries).1.ballot
        member ((Holder.drive holder ctx.keeper maxEntries).1.issued.take
          ((Holder.drive holder ctx.keeper maxEntries).1.lanes member.keeper).published)
      rw [shape.ballot, shape.issued, published]
      exact (active.publication.cuts member positive).retained advances.deliveries_mono
    · obtain ⟨seedValue, installed, exactLength, ownLsn⟩ := active.seed
      refine ⟨seedValue, ?_, shape.sealCut.trans exactLength, shape.ownLsn.trans ownLsn⟩
      change (driver.drive ctx maxEntries).kernel.seed (Holder.drive holder ctx.keeper maxEntries).1.ballot =
        some seedValue
      rwa [shape.ballot, seed]
    · change (Holder.drive holder ctx.keeper maxEntries).1.inheritedCut ≤
        (Holder.drive holder ctx.keeper maxEntries).1.issued.length
      rw [shape.inherited, shape.issued]
      exact active.inheritedFits
    · intro keeper
      change ((Holder.drive holder ctx.keeper maxEntries).1.lanes keeper).published ≤
        (Holder.drive holder ctx.keeper maxEntries).1.issued.length
      rw [drive_keeps_published, shape.issued]
      exact active.publishedFits keeper
  · have prior := safe.holders b updated (by simpa [ImplState.holderDrive, System.replace, same] using installed)
    refine prior.carry ?_ ?_ advances.deliveries_mono
    · change (driver.drive ctx maxEntries).kernel.issued updated.ballot = _
      unfold HolderDriver.drive
      split <;> split <;> rfl
    · change (driver.drive ctx maxEntries).kernel.seed updated.ballot = _
      unfold HolderDriver.drive
      split <;> split <;> rfl

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type}

private def ImplState.queue (state : ImplState Payload) :
    Option (TaggedRequest Payload) → ImplState Payload
  | none => state
  | some packet => {state with kernel := state.kernel.send packet.message, transport := state.transport.send packet}

private theorem from_head {Input Output : Type} {effects : List Input} {encode : Input → Option Output}
    {packet : Output} (tagged : effects.head?.bind encode = some packet) :
    ∃ effect ∈ effects, encode effect = some packet := by
  obtain ⟨effect, found, result⟩ := Option.bind_eq_some_iff.mp tagged
  exact ⟨effect, List.mem_of_head? found, result⟩

private def routed (actor : Nat) (ctx : Ctx) (rpc : Nat) (keeper : KeeperId)
    (request : KRequest Payload) : Option (TaggedRequest Payload) :=
  if keeper = ctx.keeper then some ⟨⟨actor, rpc⟩, ⟨request, ctx⟩⟩ else none

private theorem routed_request {actor : Nat} {ctx : Ctx} {rpc : Nat} {keeper : KeeperId}
    {request : KRequest Payload} {packet : TaggedRequest Payload}
    (exact : routed actor ctx rpc keeper request = some packet) :
    packet.message.request = request := by
  unfold routed at exact
  split at exact
  · have same := Option.some.inj exact
    exact same ▸ rfl
  · contradiction

private def observePacket (actor : Nat) (ctx : Ctx) : Observe.Effect Payload → Option (TaggedRequest Payload)
  | .send rpc keeper request => routed actor ctx rpc keeper request
  | .complete _ => none

private def sealPacket (actor : Nat) (ctx : Ctx) : Seal.Effect Payload → Option (TaggedRequest Payload)
  | .send rpc keeper request => routed actor ctx rpc keeper request
  | _ => none

def ImplState.observeContact (state : ImplState Payload) (actor : Nat) (ctx : Ctx)
    (reader : Observe.State) : ImplState Payload :=
  let (next, fired) := Observe.advance (Payload := Payload) reader (.contact ctx.keeper)
  let queued := state.queue (fired.head?.bind (observePacket actor ctx))
  {queued with observers := System.replace state.observers actor (some next)}

variable [DecidableEq Payload] [PayloadSize Payload]

private theorem queue_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (packet : Option (TaggedRequest Payload))
    (allowed : ∀ tagged, packet = some tagged → CanSend g state.kernel tagged.message) :
    Inv g (state.queue packet) ∧ Steps g (abs state) (abs (state.queue packet)) := by
  cases packet with
  | none => exact ⟨safe, .refl _⟩
  | some tagged =>
      have send : Next g state.kernel (state.kernel.send tagged.message) :=
        .send _ (allowed tagged rfl)
      refine ⟨⟨⟨safe.reachable.1, .next safe.reachable.2 send⟩,
        safe.transport.send tagged, ?_, safe.writers⟩, .next (.refl _) send⟩
      intro b holder installed
      have prior := safe.holders b holder installed
      exact prior.carry rfl rfl send.deliveries_mono

theorem impl_observe_contact_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (ctx : Ctx) (reader : Observe.State) :
    let after := state.observeContact actor ctx reader
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let transition := Observe.advance (Payload := Payload) reader (.contact ctx.keeper)
  let packet := transition.2.head?.bind (observePacket actor ctx)
  have allowed (tagged : TaggedRequest Payload) (assembled : packet = some tagged) :
      CanSend g state.kernel tagged.message := by
    obtain ⟨effect, emitted, exact⟩ := from_head assembled
    cases effect with
    | complete => contradiction
    | send rpc keeper request =>
        have actualReq := routed_request exact
        by_cases done : reader.phase = .done
        · simp [transition, Observe.advance, done] at emitted
        · have probe : ∃ ballot, request = .observe ballot reader.known.length := by
            apply Observe.contact_is_read_only reader ctx.keeper keeper rpc request
            simpa only [transition, Observe.advance, ite_eq_right done] using emitted
          obtain ⟨ballot, query⟩ := probe
          simp [CanSend, actualReq, query]
  obtain ⟨well, frame⟩ := queue_refines safe packet allowed
  exact ⟨⟨well.reachable, well.transport, well.holders, well.writers⟩, frame⟩

omit [PayloadSize Payload] in
def ImplState.sealContact (state : ImplState Payload) (actor : Nat) (ctx : Ctx)
    (sealer : Seal.State Payload) : ImplState Payload :=
  let (next, fired) := Seal.advance sealer (.contact ctx.keeper)
  let queued := state.queue (fired.head?.bind (sealPacket actor ctx))
  {queued with elections := System.replace state.elections actor (some next)}

theorem impl_seal_contact_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (ctx : Ctx) (sealer : Seal.State Payload)
    (recovering : sealer.phase = .recovering) :
    let after := state.sealContact actor ctx sealer
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let transition := Seal.advance sealer (.contact ctx.keeper)
  let packet := transition.2.head?.bind (sealPacket actor ctx)
  have allowed (tagged : TaggedRequest Payload) (assembled : packet = some tagged) :
      CanSend g state.kernel tagged.message := by
    obtain ⟨effect, emitted, exact⟩ := from_head assembled
    cases effect with
    | complete | seeded => contradiction
    | send rpc keeper request =>
        have actualReq := routed_request exact
        have phase : keeper = ctx.keeper ∧ request = .promise sealer.ballot sealer.guard := by
          apply Seal.contact_carries_guard sealer ctx.keeper rpc keeper request
          simpa only [transition, Seal.advance, Seal.phaseNext, recovering] using emitted
        simp [CanSend, actualReq, phase.2]
  obtain ⟨well, frame⟩ := queue_refines safe packet allowed
  exact ⟨⟨well.reachable, well.transport, well.holders, well.writers⟩, frame⟩

def ImplState.sealReply (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (reply : TaggedReply Payload) : ImplState Payload :=
  let ctx := reply.delivery.message.context
  let (next, fired) := Seal.advance machine (.reply reply.tag.ticket ctx.keeper reply.delivery.answer)
  let spent := {state with transport := state.transport.spend reply}
  let queued := spent.queue (fired.head?.bind (sealPacket actor ctx))
  {queued with elections := System.replace state.elections actor (some next)}

theorem impl_seal_reply_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (machine : Seal.State Payload) (reply : TaggedReply Payload)
    (recovering : machine.phase = .recovering) :
    Inv g (state.sealReply actor machine reply) ∧
      Steps g (abs state) (abs (state.sealReply actor machine reply)) := by
  let ctx := reply.delivery.message.context
  let transition := Seal.advance machine (.reply reply.tag.ticket ctx.keeper reply.delivery.answer)
  let packet := transition.2.head?.bind (sealPacket actor ctx)
  let spent := {state with transport := state.transport.spend reply}
  have spentSafe : Inv g spent := ⟨safe.reachable, safe.transport.spend reply, safe.holders, safe.writers⟩
  have allowed (tagged : TaggedRequest Payload) (assembled : packet = some tagged) :
      CanSend g spent.kernel tagged.message := by
    obtain ⟨effect, emitted, exact⟩ := from_head assembled
    cases effect with
    | complete | seeded => contradiction
    | send rpc keeper request =>
        have actualReq := routed_request exact
        obtain ⟨_, start, limit, fetch⟩ := seal_recovery_reply_only_fetches recovering emitted
        simp [CanSend, actualReq, fetch]
  obtain ⟨well, frame⟩ := queue_refines spentSafe packet allowed
  exact ⟨⟨well.reachable, well.transport, well.holders, well.writers⟩, frame⟩

omit [PayloadSize Payload] in
def ImplState.sealExpire (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (rpc : Nat) (keeper : KeeperId) : ImplState Payload :=
  let next := (Seal.advance machine (.expired rpc keeper)).1
  {state with elections := System.replace state.elections actor (some next)}

omit [PayloadSize Payload] in
def ImplState.sealExhaust (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload) :
    ImplState Payload :=
  let next := (Seal.advance machine .exhaust).1
  {state with elections := System.replace state.elections actor (some next)}

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def installingHolder (machine : Seal.State Payload) (recovery : Seal.Recovery Payload) :
    Holder.State Payload :=
  { Holder.ofSeed machine.genesis machine.ballot recovery.seed
      recovery.inheritedCut recovery.floor machine.guard with
    nextRpc := machine.nextRpc }

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem installing_holder_at {g : Genesis} {kernel : System Payload}
    {machine : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (genesis : machine.genesis = g) (queue : kernel.issued machine.ballot = recovery.seed)
    (seed : kernel.seed machine.ballot = some recovery.seed) (floor : 0 < recovery.floor)
    (inherited : CommittedBy g kernel machine.ballot.epoch
      (recovery.seed.take (min recovery.inheritedCut recovery.seed.length))) :
    HolderAt g kernel machine.ballot (installingHolder machine recovery) := by
  refine ⟨rfl, ⟨⟨genesis, queue, ?_, floor, ?_, ?_, ?_, ?_⟩, ?_⟩, ⟨recovery.seed, seed, rfl, rfl⟩, ?_, ?_⟩
  · simp [installingHolder, Holder.ofSeed, seed]
  · obtain ⟨earlier, chosen, age⟩ := inherited
    exact ⟨earlier, age, chosen⟩
  · exact fun _ => Nat.zero_le _
  · intro _ positive
    exact False.elim ((Nat.lt_irrefl 0) positive)
  · intro member positive
    simp [Holder.voteLength, installingHolder, Holder.ofSeed] at positive
  · intro _ positive
    exact False.elim ((Nat.lt_irrefl 0) positive)
  · exact Nat.min_le_right _ _
  · exact fun _ => Nat.zero_le _

omit [PayloadSize Payload] in
private def ImplState.installElection (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (recovery : Seal.Recovery Payload) : ImplState Payload :=
  { state with
    elections := System.replace state.elections actor (some (Seal.advance machine .elect).1)
    holders := System.replace state.holders machine.ballot (some (installingHolder machine recovery)) }

omit [PayloadSize Payload] in
def ImplState.elect (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (recovery : Seal.Recovery Payload) : ImplState Payload :=
  let selected := {state with kernel := state.kernel.finishSeal machine.ballot recovery.seed}
  selected.installElection actor machine recovery

theorem impl_seal_election_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (machine : Seal.State Payload)
    (recovery : Seal.Recovery Payload)
    (receipts : SealReceipts g state.kernel machine)
    (result : Seal.recover machine = some recovery) (fresh : state.kernel.seed machine.ballot = none) :
    let after := state.elect actor machine recovery
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let after := state.elect actor machine recovery
  have floor := recovery_floor_positive result
  have inherited := recovery_inherited_committed safe.reachable fresh receipts result
  have event : Next g state.kernel after.kernel :=
    elected_seed_steps safe.reachable fresh receipts result
  refine ⟨⟨⟨safe.reachable.1, .next safe.reachable.2 event⟩,
    ⟨safe.transport.requests, safe.transport.recorded⟩, ?_, safe.writers⟩, .next (.refl _) event⟩
  intro b holder present
  by_cases same : b = machine.ballot
  · subst b
    have exactHolder : installingHolder machine recovery = holder := by
      exact Option.some.inj (by simpa [after, ImplState.elect, ImplState.installElection, System.replace] using present)
    subst holder
    have queue : after.kernel.issued machine.ballot = recovery.seed := by
      change (state.kernel.finishSeal machine.ballot recovery.seed).issued machine.ballot = _
      simp [System.finishSeal, System.replace]
    have installed : after.kernel.seed machine.ballot = some recovery.seed := by
      change (state.kernel.finishSeal machine.ballot recovery.seed).seed machine.ballot = _
      simp [System.finishSeal, System.replace]
    exact installing_holder_at receipts.genesis queue installed floor
      (inherited.carry event.deliveries_mono (Nat.le_refl _))
  · have existing : state.holders b = some holder := by
      simpa [after, ImplState.elect, ImplState.installElection, System.replace, same] using present
    have prior := safe.holders b holder existing
    have other : holder.ballot ≠ machine.ballot := fun equal => same (prior.ballot.symm.trans equal)
    refine prior.carry ?_ ?_ event.deliveries_mono
    · simp [abs, ImplState.elect, ImplState.installElection, System.finishSeal, System.replace, other]
    · simp [abs, ImplState.elect, ImplState.installElection, System.finishSeal, System.replace, other]


/-- Retry an interrupted installation only while the original seed is the
entire issue queue. Earlier durability remains evidence in the abstract state. -/
theorem impl_seal_resume_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (machine : Seal.State Payload) (recovery : Seal.Recovery Payload)
    (receipts : SealReceipts g state.kernel machine)
    (result : Seal.recover machine = some recovery) (seed : state.kernel.seed machine.ballot = some recovery.seed)
    (unextended : (state.kernel.issued machine.ballot).length = recovery.seed.length) :
    let after := state.installElection actor machine recovery
    Inv g after ∧ Steps g (abs state) (abs after) := by
  refine ⟨⟨safe.reachable, safe.transport, ?_, safe.writers⟩, .refl _⟩
  intro b holder present
  by_cases same : b = machine.ballot
  · subst b
    have exactHolder : installingHolder machine recovery = holder := Option.some.inj (by
      simpa only [ImplState.installElection, System.replace, ite_true] using present)
    subst holder
    have queue := resumed_seed_matches_queue safe.reachable result seed unextended
    exact installing_holder_at receipts.genesis (queue.elim And.left And.left) seed
      (recovery_floor_positive result) (resumed_inherited_committed safe.reachable seed receipts result)
  · exact safe.holders b holder (by
      simpa only [ImplState.installElection, System.replace, ite_eq_right same] using present)

omit [PayloadSize Payload] in
def ImplState.sealReport (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload) :
    ImplState Payload :=
  {state with elections := System.replace state.elections actor (some (Seal.advance machine .elect).1)}

omit [PayloadSize Payload] in
private def ImplState.recordSealEvent (state : ImplState Payload) (actor : Nat)
    (machine : Seal.State Payload) (holder : Holder.State Payload) (event : Seal.Event Payload) :
    ImplState Payload :=
  let running := {machine with phase := .installing holder}
  let next := (Seal.advance running event).1
  {state with elections := System.replace state.elections actor (some next)}

omit [PayloadSize Payload] in
def ImplState.finishElection (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (holder : Holder.State Payload) : ImplState Payload :=
  state.recordSealEvent actor machine holder .finish

def ImplState.driveInstallation (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (holder : Holder.State Payload) (ctx : Ctx) (maxEntries : Nat) : ImplState Payload :=
  let queued := state.holderDrive actor machine.ballot holder ctx maxEntries
  queued.recordSealEvent actor machine holder (.drive ctx.keeper maxEntries)

omit [PayloadSize Payload] in
theorem seal_drive_installs_holder_state (machine : Seal.State Payload) (holder : Holder.State Payload)
    (keeper : KeeperId) (limit : Nat) :
    (Seal.advance {machine with phase := .installing holder} (.drive keeper limit)).1.phase =
      .installing (Holder.drive holder keeper limit).1 :=
  rfl

theorem seal_reply_installs_holder_state (machine : Seal.State Payload) (holder : Holder.State Payload)
    (active : holder.closed = false) (rpc : Nat) (keeper : KeeperId) (reply : KReply Payload) :
    (Seal.advance {machine with phase := .installing holder} (.reply rpc keeper reply)).1.phase =
      .installing (Holder.advance holder (.reply rpc keeper reply)).1 := by
  have opened : (Holder.advance holder (.reply rpc keeper reply)).1 =
      (Holder.receive holder rpc keeper (some reply)).1 := by
    simp only [Holder.advance, active, Bool.false_eq_true, ite_false]
  rw [opened]
  rfl

theorem seal_expiry_installs_holder_state (machine : Seal.State Payload) (holder : Holder.State Payload)
    (active : holder.closed = false) (rpc : Nat) (keeper : KeeperId) :
    (Seal.advance {machine with phase := .installing holder} (.expired rpc keeper)).1.phase =
      .installing (Holder.advance holder (.expired rpc keeper)).1 := by
  have opened : (Holder.advance holder (.expired rpc keeper)).1 =
      (Holder.receive holder rpc keeper none).1 := by
    simp only [Holder.advance, active, Bool.false_eq_true, ite_false]
  rw [opened]
  rfl

theorem impl_seal_installation_drive_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
    (present : state.holders machine.ballot = some holder) (ctx : Ctx) (maxEntries : Nat) :
    let after := state.driveInstallation actor machine holder ctx maxEntries
    Inv g after ∧ Steps g (abs state) (abs after) := by
  obtain ⟨stable, sent⟩ :=
    impl_holder_drive_refines safe actor machine.ballot holder present ctx maxEntries
  exact ⟨⟨stable.reachable, stable.transport, stable.holders, stable.writers⟩, sent⟩

omit [PayloadSize Payload] in
/-- Seal success is backed by the holder's complete issued history and its
quorum publication. The head and terminal size come from that same cut. -/
theorem seal_finish_committed {g : Genesis} {kernel : System Payload}
    {holder result : Holder.State Payload} {machine : Seal.State Payload} {b : Ballot}
    (holderAt : HolderAt g kernel b holder) {head floor : Lsn} {ensemble : Ensemble}
    {ended : Option Lsn}
    (success : Seal.Effect.complete (.sealed result head floor ensemble ended) ∈
      (Seal.advance {machine with phase := .installing holder} .finish).2) :
    result = holder ∧ head = (records holder.issued).length ∧ floor = holder.floor ∧
      ensemble = gov g holder.issued holder.issued.length ∧ ended = endSize (links holder.issued) ∧
      Holder.published holder = holder.issued.length ∧ CommittedBy g kernel b.epoch holder.issued := by
  simp only [Seal.advance, Seal.phaseNext] at success
  split at success
  · rename_i published
    have same := Seal.Effect.complete.inj (List.mem_singleton.mp success)
    obtain ⟨sameHolder, rfl, rfl, rfl, rfl⟩ := Seal.Result.sealed.inj same
    subst result
    have within := chosen_within_issued holder holderAt.inheritedFits
    have publishedAll : Holder.published holder = holder.issued.length :=
      Nat.le_antisymm (Nat.le_trans (Holder.published_le_chosen holder) within) published
    obtain ⟨epoch, atMost, exactHistory⟩ := holder_chosen_committed holderAt.publication.toHolderEvidence
      (Nat.le_refl _) (Nat.le_trans published (Holder.published_le_chosen holder))
    rw [List.take_length] at exactHistory
    refine ⟨rfl, rfl, rfl, ?_, rfl, publishedAll, epoch, exactHistory, ?_⟩
    · unfold Holder.governing
      rw [holderAt.publication.genesis]
    · exact holderAt.ballot ▸ atMost
  · exact False.elim (List.not_mem_nil success)

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

structure AcceptReceipt (holder : Holder.State Payload) (reply : TaggedReply Payload) where
  start : Nat
  cut : Nat
  floor : Nat
  len : Nat
  entries : List (Entry Payload)
  request : reply.delivery.message.request = .accept holder.ballot start entries cut floor
  answer : reply.delivery.answer = .accepted len
  active : holder.closed = false
  routed : holder.moving.acceptsTicket reply.delivery.message.context.keeper reply.tag.ticket
  notRenewal : (holder.lanes reply.delivery.message.context.keeper).promiseFlight ≠ some reply.tag.ticket
  pending : (holder.lanes reply.delivery.message.context.keeper).flight =
    some (reply.tag.ticket, ⟨start, start + entries.length, cut, floor⟩)
  through : cut ≤ start + entries.length

def ImplState.receiveAccepted (state : ImplState Payload) (b : Ballot) (holder : Holder.State Payload)
    (reply : TaggedReply Payload) : ImplState Payload :=
  let event := Holder.Event.reply reply.tag.ticket reply.delivery.message.context.keeper reply.delivery.answer
  let next := (Holder.advance holder event).1
  { state with
    holders := System.replace state.holders b (some next)
    transport := state.transport.spend reply }

theorem impl_accept_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (reply : TaggedReply Payload)
    (inFlight : reply ∈ state.transport.replies)
    {start cut floor len : Nat} {entries : List (Entry Payload)}
    (request : reply.delivery.message.request = .accept holder.ballot start entries cut floor)
    (received : reply.delivery.answer = .accepted len)
    (active : holder.closed = false)
    (routed : holder.moving.acceptsTicket reply.delivery.message.context.keeper reply.tag.ticket)
    (notRenewal : (holder.lanes reply.delivery.message.context.keeper).promiseFlight ≠ some reply.tag.ticket)
    (pending : (holder.lanes reply.delivery.message.context.keeper).flight =
        some (reply.tag.ticket, ⟨start, start + entries.length, cut, floor⟩))
    (through : cut ≤ start + entries.length) :
    let after := state.receiveAccepted b holder reply
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let after := state.receiveAccepted b holder reply
  let keeper := reply.delivery.message.context.keeper
  let rpc := reply.tag.ticket
  let event := Holder.Event.reply rpc keeper reply.delivery.answer
  let next := (Holder.advance holder event).1
  have prior := safe.holders b holder present
  obtain ⟨seed, installed, exactLength, ownLsn⟩ := prior.seed
  have d := safe.transport.recorded reply inFlight
  obtain ⟨accepted, _, full, amount, _, stored, _⟩ := accepted_delivery_receipt safe.reachable d request received
  have publication : HolderPublication g state.kernel next := by
    have accepted := holder_accept_preserves_publication
      (s := state.kernel) (keeper := keeper) (rpc := rpc) safe.reachable prior.publication installed exactLength
      routed notRenewal pending d rfl request received stored through
    change HolderPublication g state.kernel (Holder.advance holder (.reply rpc keeper reply.delivery.answer)).1
    rw [received]
    simp only [Holder.advance, active, Bool.false_eq_true, ite_false]
    exact accepted
  let flight : Holder.AcceptFlight := ⟨start, start + entries.length, cut, floor⟩
  let updated := {holder with lanes := Outcome.put holder.lanes keeper (markAccepted (holder.lanes keeper) rpc flight)}
  have exactNext : next = updated := by
    change (Holder.advance holder (.reply rpc keeper reply.delivery.answer)).1 = updated
    rw [received]
    have simplified := holder_accept_updates_lane holder keeper rpc len flight routed notRenewal pending stored
    simp [Holder.advance, active, simplified, updated]
  have withinQueue : cut ≤ holder.issued.length := by
    rw [← prior.publication.issued]
    exact Nat.le_trans through (Nat.le_trans (amount ▸ stored) full.length_le)
  refine ⟨⟨safe.reachable, safe.transport.spend reply, ?_, safe.writers⟩, .refl _⟩
  intro q h seen
  by_cases same : q = b
  · subst q
    have exactHolder : next = h := Option.some.inj (by
      simpa [ImplState.receiveAccepted, System.replace, next, event, keeper, rpc] using seen)
    subst h
    rw [exactNext] at publication ⊢
    refine ⟨prior.ballot, publication, ⟨seed, installed, exactLength, ownLsn⟩, prior.inheritedFits, ?_⟩
    intro copy
    by_cases same : copy = keeper
    · subst copy
      simp only [updated, Outcome.put, ite_true, markAccepted]
      exact Nat.max_le.mpr ⟨prior.publishedFits keeper, withinQueue⟩
    · simpa only [updated, Outcome.put, ite_eq_right same] using prior.publishedFits copy
  · exact safe.holders q h (by simpa [ImplState.receiveAccepted, System.replace, same] using seen)

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem issue_records_keeps_frame (s : System Payload) (b : Ballot) (payloads : List Payload) :
    let next := issueRecords s b payloads
    next.seed = s.seed ∧ next.delivered = s.delivered ∧ next.net = s.net ∧
      ∀ q, q ≠ b → next.issued q = s.issued q := by
  induction payloads generalizing s with
  | nil => exact ⟨rfl, rfl, rfl, fun _ _ => rfl⟩
  | cons payload rest ih =>
      let changed := s.issue b (.record payload)
      obtain ⟨seed, received, net, other⟩ := ih changed
      refine ⟨seed, received, net, ?_⟩
      intro q different
      change (issueRecords changed b rest).issued q = s.issued q
      rw [other q different]
      simp [changed, System.issue, System.replace, different]

private structure SubmitShape (old new : Holder.State Payload) : Prop where
  ballot : new.ballot = old.ballot
  sealCut : new.sealCut = old.sealCut
  ownLsn : new.firstOwnLsn = old.firstOwnLsn
  inherited : new.inheritedCut = old.inheritedCut
  lanes : new.lanes = old.lanes
  issues : old.issued <+: new.issued

private theorem submit_shape (holder : Holder.State Payload) (ticket : Nat) (first : Lsn)
    (batch : List Payload) : SubmitShape holder (Holder.submit holder ticket first batch).1 := by
  unfold Holder.submit
  split
  · exact ⟨rfl, rfl, rfl, rfl, rfl, List.prefix_rfl⟩
  · split
    · split <;> exact ⟨rfl, rfl, rfl, rfl, rfl, List.prefix_rfl⟩
    · split
      · exact ⟨rfl, rfl, rfl, rfl, rfl, List.prefix_rfl⟩
      · exact ⟨rfl, rfl, rfl, rfl, rfl, List.prefix_append _ _⟩

def ImplState.submit (state : ImplState Payload) (session actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (ticket : Nat) (first : Lsn) (batch : List Payload) : ImplState Payload :=
  let next := (Holder.submit holder ticket first batch).1
  { state with
    kernel := submitKernel state.kernel holder next
    holders := System.replace state.holders b (some next)
    writers := if holder.issued.length < next.issued.length then
      .issue session actor holder.ballot :: state.writers else state.writers }

/-- KL25. A local refusal leaves the kernel, transport and writer issue
events unchanged, including when the proposed error is still pending. -/
theorem impl_refused_submit_stutters {state : ImplState Payload} {b : Ballot}
    {holder : Holder.State Payload} (present : state.holders b = some holder)
    (session actor ticket first : Nat) (batch : List Payload) {reason : Holder.Refusal}
    (refused : Holder.refusal holder first batch = some reason) :
    state.submit session actor b holder ticket first batch = state := by
  have unchanged : (Holder.submit holder ticket first batch).1 = holder :=
    (Holder.holder_refusal_nothing_sent holder ticket first batch reason refused).1
  have holders : System.replace state.holders b (some holder) = state.holders := by
    funext queried
    by_cases same : queried = b
    · subst queried
      simp [System.replace, present]
    · simp [System.replace, same]
  simp [ImplState.submit, unchanged, submitKernel, issueRecords, records, holders]

/-- A returned Ended append identifies the Holder's complete committed
cut. The refused batch would add a record beyond that cut. -/
theorem holder_ended_append_committed {g : Genesis} {kernel : System Payload} {b : Ballot}
    {holder : Holder.State Payload} (evidence : HolderAt g kernel b holder)
    (ticket first : Nat) (batch : List Payload) {size : Lsn}
    (returned : (Holder.submit holder ticket first batch).2 = [.resolve ticket (.refused (.ended size))]) :
    Committed g kernel holder.issued ∧ endSize (links holder.issued) = some size ∧
      0 < first ∧ batch ≠ [] ∧ Holder.head holder < first + batch.length - 1 := by
  have reasons : Holder.refusal holder first batch = some (.ended size) ∧
      holder.issued.length ≤ Holder.published holder := by
    unfold Holder.submit at returned
    split at returned
    · cases returned
    · split at returned
      · rename_i refusal known
        split at returned
        · rename_i permitted
          cases returned
          exact ⟨known, of_decide_eq_true permitted⟩
        · cases returned
      · split at returned <;> cases returned
  have committed := (evidence.complete_publication reasons.2).2
  have author : holder.ballot.tenure = .writer := by
    by_cases writer : holder.ballot.tenure = .writer
    · exact writer
    · have refused := reasons.1
      simp [Holder.refusal, writer] at refused
  have shape : (batch.isEmpty || decide (first = 0) || decide (first + batch.length - 1 ≥ 2 ^ 64 - 1)) = false := by
    cases invalid : (batch.isEmpty || decide (first = 0) || decide (first + batch.length - 1 ≥ 2 ^ 64 - 1))
    · rfl
    · have refused := reasons.1
      simp [Holder.refusal, author, invalid] at refused
  have ⟨form, _⟩ := Bool.or_eq_false_iff.mp shape
  obtain ⟨nonempty, position⟩ := Bool.or_eq_false_iff.mp form
  have terminal : endSize (links holder.issued) = some size ∧
      (batch.drop (min batch.length (Holder.head holder + 1 - first))).isEmpty = false := by
    have refused := reasons.1
    dsimp only [Holder.refusal] at refused
    repeat' split at refused
    all_goals cases refused
    have observed : (if (batch.drop (min batch.length (Holder.head holder + 1 - first))).isEmpty then
        none else endSize (links holder.issued)) = some size := by assumption
    split at observed
    · cases observed
    · exact ⟨observed, Bool.eq_false_iff.mpr (by assumption)⟩
  have beyond : Holder.head holder + 1 - first < batch.length := by
    by_cases remaining : Holder.head holder + 1 - first < batch.length
    · exact remaining
    · have overlap := Nat.min_eq_left (Nat.le_of_not_gt remaining)
      simp [overlap] at terminal
  have reaches : Holder.head holder + 1 < first + batch.length := by
    by_cases starts : first ≤ Holder.head holder + 1
    · exact (Nat.sub_lt_iff_lt_add' starts).mp beyond
    · exact Nat.lt_of_lt_of_le (Nat.lt_of_not_ge starts) (Nat.le_add_right _ _)
  exact ⟨committed, terminal.1,
    Nat.zero_lt_of_ne_zero (of_decide_eq_false position), List.isEmpty_eq_false_iff.mp nonempty,
    Nat.lt_sub_iff_add_lt.mpr reaches⟩

theorem impl_submit_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (session actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (present : state.holders b = some holder)
    (ticket : Nat) (first : Lsn) (batch : List Payload)
    (discipline : WriterDiscipline (state.submit session actor b holder ticket first batch).writers) :
    let after := state.submit session actor b holder ticket first batch
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let next := (Holder.submit holder ticket first batch).1
  let after := state.submit session actor b holder ticket first batch
  let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
  have prior := safe.holders b holder present
  obtain ⟨advanced, sound⟩ := holder_submit_refines
    (driver := driver) prior.publication.toHolderEvidence prior.inheritedFits ticket first batch
  have renamed : SubmitShape holder next := submit_shape holder ticket first batch
  have shape := issue_records_keeps_frame state.kernel holder.ballot
    (records (next.issued.drop holder.issued.length))
  have queue : after.kernel.seed = state.kernel.seed := shape.1
  have retained : state.kernel.delivered ⊆ after.kernel.delivered := advanced.deliveries_mono
  have transport : after.transport.Sound after.kernel :=
    ⟨shape.2.2.1.symm ▸ safe.transport.requests, fun reply queued =>
      retained (safe.transport.recorded reply queued)⟩
  refine ⟨⟨⟨safe.reachable.1, safe.reachable.2.append advanced⟩,
    transport, ?_, discipline⟩, advanced⟩
  intro q h active
  by_cases same : q = b
  · subst q
    have exactHolder : next = h := Option.some.inj (by
      simpa only [ImplState.submit, System.replace, ite_true, next] using active)
    subst h
    refine ⟨renamed.ballot.trans prior.ballot, ⟨sound, ?_⟩, ?_, ?_, ?_⟩
    · intro member observable
      rw [renamed.lanes] at observable ⊢
      rw [renamed.ballot, ← take_of_prefix renamed.issues (prior.publishedFits member.keeper)]
      exact (prior.publication.cuts member observable).retained retained
    · obtain ⟨seed, found, width, ownLsn⟩ := prior.seed
      refine ⟨seed, ?_, renamed.sealCut.trans width, renamed.ownLsn.trans ownLsn⟩
      change after.kernel.seed next.ballot = some seed
      rwa [renamed.ballot, queue]
    · rw [renamed.inherited]
      exact Nat.le_trans prior.inheritedFits renamed.issues.length_le
    · intro keeper
      rw [renamed.lanes]
      exact Nat.le_trans (prior.publishedFits keeper) renamed.issues.length_le
  · have old := safe.holders q h (by simpa [ImplState.submit, System.replace, same] using active)
    have different : h.ballot ≠ holder.ballot := fun equals => same (old.ballot.symm.trans (equals.trans prior.ballot))
    exact old.carry (shape.2.2.2 h.ballot different) (congrFun queue _) retained

/-- One admitted append tags its new issue suffix with the exact Writer
session and holder instance. Already issued retry overlap stays in place. -/
theorem impl_submit_attributes_records {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (session actor : Nat) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (ticket : Nat) (first : Lsn) (batch : List Payload)
    (openHolder : holder.closed = false) (admitted : Holder.refusal holder first batch = none)
    (moving : Holder.holding holder.moving = false) (unused : holder.waiting.lookup ticket = none)
    (newRecords : Holder.head holder + 1 - first < batch.length) :
    let after := state.submit session actor b holder ticket first batch
    after.kernel.issued b = holder.issued ++ (batch.drop (Holder.head holder + 1 - first)).map Entry.record ∧
      after.writers = .issue session actor b :: state.writers := by
  let next := (Holder.submit holder ticket first batch).1
  let added := batch.drop (Holder.head holder + 1 - first)
  let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
  have prior := safe.holders b holder present
  obtain ⟨_, evidence⟩ := holder_submit_refines (driver := driver) prior.publication.toHolderEvidence
    prior.inheritedFits ticket first batch
  have issued : next.issued = holder.issued ++ added.map Entry.record :=
    (holder_submit_enqueues_span holder ticket first batch openHolder admitted moving unused).1
  have later : holder.issued.length < next.issued.length := by
    rw [issued, List.length_append, List.length_map]
    exact Nat.lt_add_of_pos_right (by simpa [added] using Nat.sub_pos_of_lt newRecords)
  have ballot := (submit_shape holder ticket first batch).ballot
  refine ⟨?_, ?_⟩
  · change (submitKernel state.kernel holder next).issued b = _
    rw [← prior.ballot, ← ballot]
    exact evidence.issued.trans issued
  · simp only [ImplState.submit, next, later, ite_true, prior.ballot]

omit [DecidableEq Payload] [PayloadSize Payload] in
private def ImplState.issueLink (state : ImplState Payload) (session actor : Nat) (b : Ballot)
    (holder next : Holder.State Payload) (link : Link) : ImplState Payload :=
  { state with
    kernel := state.kernel.issue holder.ballot (.link link)
    holders := System.replace state.holders b (some next)
    writers := .issue session actor holder.ballot :: state.writers }

private theorem impl_issue_link_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (session actor : Nat) (b : Ballot)
    (holder next : Holder.State Payload) (present : state.holders b = some holder) (link : Link)
    (shape : SubmitShape holder next)
    (sound : HolderEvidence g (state.kernel.issue holder.ballot (.link link)) next)
    (advanced : Steps g state.kernel (state.kernel.issue holder.ballot (.link link)))
    (discipline : WriterDiscipline (.issue session actor holder.ballot :: state.writers)) :
    let after := state.issueLink session actor b holder next link
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let after := state.issueLink session actor b holder next link
  have prior := safe.holders b holder present
  refine ⟨⟨⟨safe.reachable.1, safe.reachable.2.append advanced⟩,
    ⟨safe.transport.requests, safe.transport.recorded⟩, ?_, discipline⟩, advanced⟩
  intro q h active
  by_cases same : q = b
  · subst q
    have exactHolder : next = h := Option.some.inj (by
      simpa only [ImplState.issueLink, System.replace, ite_true] using active)
    subst h
    refine ⟨shape.ballot.trans prior.ballot, ⟨sound, ?_⟩, ?_, ?_, ?_⟩
    · intro member observable
      rw [shape.lanes] at observable ⊢
      rw [shape.ballot, ← take_of_prefix shape.issues (prior.publishedFits member.keeper)]
      exact prior.publication.cuts member observable
    · obtain ⟨seed, found, width, ownLsn⟩ := prior.seed
      refine ⟨seed, ?_, shape.sealCut.trans width, shape.ownLsn.trans ownLsn⟩
      change state.kernel.seed next.ballot = some seed
      rwa [shape.ballot]
    · rw [shape.inherited]
      exact Nat.le_trans prior.inheritedFits shape.issues.length_le
    · intro keeper
      rw [shape.lanes]
      exact Nat.le_trans (prior.publishedFits keeper) shape.issues.length_le
  · have old := safe.holders q h (by simpa [ImplState.issueLink, System.replace, same] using active)
    have different : h.ballot ≠ holder.ballot := fun equal => same (old.ballot.symm.trans (equal.trans prior.ballot))
    exact old.carry (by simp [abs, ImplState.issueLink, System.issue, System.replace, different])
      rfl (List.Subset.refl _)

theorem impl_issue_move_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (session actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (present : state.holders b = some holder)
    (destination : Holder.Destination) (holding : holder.moving = .holding destination)
    (changed : (Holder.issueMove holder).1.issued ≠ holder.issued)
    (discipline : WriterDiscipline (.issue session actor holder.ballot :: state.writers)) :
    let after := state.issueLink session actor b holder (Holder.issueMove holder).1
      (destination.link holder.ballot.epoch (Holder.head holder))
    Inv g after ∧ Steps g (abs state) (abs after) := by
  have old := safe.holders b holder present
  have shape := issue_move_shape holder destination holding changed
  let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
  obtain ⟨evidence, steps⟩ := holder_move_refines (driver := driver) old.publication.toHolderEvidence
    old.inheritedFits holding changed
  apply impl_issue_link_refines safe session actor b holder _ present _
  · rw [shape]
    exact ⟨rfl, rfl, rfl, rfl, rfl, List.prefix_append _ _⟩
  · exact evidence
  · exact steps
  · exact discipline

theorem impl_issue_end_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (session actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (present : state.holders b = some holder)
    (ticket : Nat) (size : Lsn) (changed : (Holder.proposeEnd holder ticket size).1.issued ≠ holder.issued)
    (discipline : WriterDiscipline (.issue session actor holder.ballot :: state.writers)) :
    let after := state.issueLink session actor b holder (Holder.proposeEnd holder ticket size).1
      (.end_ holder.ballot.epoch size)
    Inv g after ∧ Steps g (abs state) (abs after) := by
  have old := safe.holders b holder present
  obtain ⟨_, _, _, shape⟩ := holder_end_changes holder ticket size changed
  let driver : HolderDriver Payload := ⟨state.kernel, holder⟩
  obtain ⟨evidence, steps⟩ := holder_end_refines (driver := driver) safe.reachable
    old.publication.toHolderEvidence old.inheritedFits ticket size changed
  apply impl_issue_link_refines safe session actor b holder _ present _
  · rw [shape]
    exact ⟨rfl, rfl, rfl, rfl, rfl, List.prefix_append _ _⟩
  · exact evidence
  · exact steps
  · exact discipline

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

def ImplState.observeReply (state : ImplState Payload) (actor : Nat) (reader : Observe.State)
    (reply : TaggedReply Payload) : ImplState Payload :=
  let event := Observe.Event.reply reply.tag.ticket reply.delivery.message.context.keeper reply.delivery.answer
  let next := (Observe.advance reader event).1
  { state with
    observers := System.replace state.observers actor (some next)
    transport := state.transport.spend reply }

omit [DecidableEq Payload] [PayloadSize Payload] in
def ImplState.observeEvaluate (state : ImplState Payload) (actor : Nat) (reader : Observe.State) :
    ImplState Payload :=
  let next := (Observe.advance (Payload := Payload) reader .evaluate).1
  {state with observers := System.replace state.observers actor (some next)}

omit [DecidableEq Payload] [PayloadSize Payload] in
def ImplState.observeExhaust (state : ImplState Payload) (actor : Nat) (reader : Observe.State) :
    ImplState Payload :=
  let next := (Observe.advance (Payload := Payload) reader .exhaust).1
  {state with observers := System.replace state.observers actor (some next)}

omit [DecidableEq Payload] [PayloadSize Payload] in
def ImplState.observeExpire (state : ImplState Payload) (actor : Nat) (reader : Observe.State)
    (rpc : Nat) (keeper : KeeperId) : ImplState Payload :=
  let next := (Observe.advance (Payload := Payload) reader (.expired rpc keeper)).1
  {state with observers := System.replace state.observers actor (some next)}

theorem impl_observe_reply_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (reader : Observe.State) (reply : TaggedReply Payload) :
    Inv g (state.observeReply actor reader reply) ∧
      Steps g (abs state) (abs (state.observeReply actor reader reply)) :=
  ⟨⟨safe.reachable, safe.transport.spend reply, safe.holders, safe.writers⟩, .refl _⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
/-- An Observe parser retains all fields needed for one atomic cut.
Discovery may restart the read phase and keeps the accepted links. -/
theorem observe_reply_keeps_sample (reader : Observe.State) (rpc : Nat) (keeper : KeeperId)
    (sample : Observe.Sample) (idle : Nat) (active : reader.phase ≠ .done)
    (pending : reader.slots keeper = some (.pending rpc)) :
    let event := Observe.Event.reply (Payload := Payload) rpc keeper (sample.onWire idle)
    Observe.samples (Observe.advance reader event).1 keeper = some sample := by
  exact Observe.observed_reply_keeps_sample reader rpc keeper sample idle active pending

end Logkeeper.Kernel

namespace Logkeeper.Kernel

set_option warningAsError true

open _root_.Logkeeper.Kernel.System

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

omit [DecidableEq Payload] [PayloadSize Payload] in
def ImplState.beginObserve (state : ImplState Payload) (actor : Nat) (genesis : Genesis)
    (known : List Link) (mode : Observe.Mode) (retries : Nat) : ImplState Payload :=
  {state with observers := System.replace state.observers actor (some (Observe.start genesis known mode retries))}

omit [DecidableEq Payload] [PayloadSize Payload] in
def ImplState.relocateObserve (state : ImplState Payload) (actor : Nat) (reader : Observe.State)
    (known : List Link) (retries : Nat) : ImplState Payload :=
  {state with observers := System.replace state.observers actor (some (Observe.restart reader known retries))}

omit [DecidableEq Payload] [PayloadSize Payload] in
def ImplState.beginSeal (state : ImplState Payload) (actor session : Nat) (genesis : Genesis)
    (known : List Link) (ballot : Ballot) (guard : Guard) (limit : Nat) : ImplState Payload :=
  { state with
    elections := System.replace state.elections actor (some (Seal.start genesis known ballot guard limit))
    writers := .open session ballot :: state.writers }

inductive HolderLocalEvent (Payload : Type) where
  | finish (ticket : Nat)
  | finishMove
  | hold (maxEntries : Nat)
  | endRetry (ticket : Nat) (size : Lsn)
  | reseal (ticket : Nat)
  | trimmed (through : Lsn) (replies : List (KeeperId × Lsn))
  | superseded (successor : Holder.State Payload)
  | close

def HolderLocalEvent.machine : HolderLocalEvent Payload → Holder.Event Payload
  | .finish ticket => .finish ticket
  | .finishMove => .finishMove
  | .hold maxEntries => .hold maxEntries
  | .endRetry ticket size => .end_ ticket size
  | .reseal ticket => .reseal ticket
  | .trimmed through replies => .trimmed through replies
  | .superseded successor => .superseded successor
  | .close => .close

def HolderLocalEvent.enabled (state : ImplState Payload) (holder : Holder.State Payload) :
    HolderLocalEvent Payload → Prop
  | .endRetry ticket size => (Holder.proposeEnd holder ticket size).1.issued = holder.issued ∧
      holder.waiting.lookup ticket = none
  | .reseal ticket => holder.waiting.lookup ticket = none
  | .trimmed through replies => ∀ keeper floor, (keeper, floor) ∈ replies →
      ∃ reply ∈ state.kernel.delivered, reply.message.context.keeper = keeper ∧
        reply.message.request = .trim holder.ballot through ∧ reply.answer = .trimmed floor
  | .superseded successor => state.holders successor.ballot = some successor
  | _ => True

/-- Advancing the holder's floor requires a majority of durable replies from
the governing ensemble at its published cut. -/
theorem holder_trim_durable_quorum {g : Genesis} {state : ImplState Payload}
    (reached : Reachable g (abs state)) (holder : Holder.State Payload) (through : Lsn)
    (replies : List (KeeperId × Lsn)) (matched : (HolderLocalEvent.trimmed through replies).enabled state holder)
    (advanced : holder.floor < (Holder.applyTrim holder through replies).floor) :
    (Holder.applyTrim holder through replies).floor = max holder.floor (through + 1) ∧
    Quorum (members (gov holder.genesis holder.issued (Holder.published holder))) (fun member =>
      ∃ (d : Delivery Payload) (image : Sigma Payload),
        d ∈ state.kernel.delivered ∧ d.message.context.keeper = member.keeper ∧
        d.message.request = .trim holder.ballot through ∧ d.answer = .trimmed image.floor ∧
        d.after = .live image ∧ image.promised = some holder.ballot ∧ image.synced = some holder.ballot ∧
        max holder.floor (through + 1) ≤ image.floor) := by
  unfold Holder.applyTrim at advanced ⊢
  dsimp only at advanced ⊢
  split at advanced
  · rename_i guard
    simp only [guard, ite_true]
    refine ⟨True.intro, ?_⟩
    have accepted := (Bool.and_eq_true_iff.mp guard).2
    apply (quorum_from_lanes _ _ accepted).mono
    intro member _ available
    cases response : replies.lookup member.keeper with
    | none => simp [response] at available
    | some floor =>
        have enough : max holder.floor (through + 1) ≤ floor := by simpa [response] using available
        obtain ⟨before, after, ordered, _⟩ := List.lookup_eq_some_iff.mp response
        have received : (member.keeper, floor) ∈ replies := by rw [ordered]; simp
        obtain ⟨d, recorded, routed, requested, answer⟩ := matched _ _ received
        obtain ⟨priorState, _, _, delivered, _⟩ := delivery_origin reached recorded
        let life := priorState.images d.message.context.keeper
        have heard : (Keeper.step life (.trim holder.ballot through) d.message.context).2.1 = .trimmed floor := by
          rw [← requested]
          change (Delivery.step d.message life).answer = _
          rw [← delivered]
          exact answer
        obtain ⟨prior, _, _, _, promised, synced, _, _, stored⟩ :=
          Keeper.trim_reply_exact life holder.ballot through floor d.message.context heard
        have durable : d.after = .live {prior with floor} := by
          rw [delivered]
          change (Keeper.step life d.message.request d.message.context).1 = _
          rwa [requested]
        exact ⟨d, {prior with floor}, recorded, routed, requested, answer, durable, promised, synced, enough⟩
  · exact False.elim (Nat.lt_irrefl _ advanced)

private structure HolderLocalFrame (holder next : Holder.State Payload) : Prop where
  genesis : next.genesis = holder.genesis
  ballot : next.ballot = holder.ballot
  issued : next.issued = holder.issued
  sealCut : next.sealCut = holder.sealCut
  ownLsn : next.firstOwnLsn = holder.firstOwnLsn
  inherited : next.inheritedCut = holder.inheritedCut
  frontiers : ∀ keeper, (next.lanes keeper).acked = (holder.lanes keeper).acked ∧
    (next.lanes keeper).published = (holder.lanes keeper).published
  floor : holder.floor ≤ next.floor

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem HolderLocalFrame.ofLanes {holder next : Holder.State Payload}
    (genesis : next.genesis = holder.genesis) (ballot : next.ballot = holder.ballot)
    (issued : next.issued = holder.issued) (sealCut : next.sealCut = holder.sealCut)
    (ownLsn : next.firstOwnLsn = holder.firstOwnLsn) (inherited : next.inheritedCut = holder.inheritedCut) (lanes : next.lanes = holder.lanes)
    (floor : holder.floor ≤ next.floor) : HolderLocalFrame holder next :=
  ⟨genesis, ballot, issued, sealCut, ownLsn, inherited, fun keeper => ⟨by rw [lanes], by rw [lanes]⟩, floor⟩

private theorem holder_local_frame (state : ImplState Payload) (holder : Holder.State Payload)
    (event : HolderLocalEvent Payload) (enabled : event.enabled state holder) :
    HolderLocalFrame holder (Holder.advance holder event.machine).1 := by
  cases event with
  | finish ticket =>
      change HolderLocalFrame holder (((match (holder.waiting.lookup ticket).bind (β := Holder.Result) _ with
        | none => _ | some _ => _) : Holder.Transition Payload).1)
      split <;> exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  | finishMove =>
      change HolderLocalFrame holder (((match holder.moving with
        | .linked _ => _ | _ => _) : Holder.Transition Payload).1)
      split
      · split <;> exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
      · exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  | hold maxEntries =>
      change HolderLocalFrame holder (((if holder.closed then _ else _) : Holder.Transition Payload).1)
      split
      · exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
      · change HolderLocalFrame holder (((match holder.moving with
          | .catchingUp _ => _ | _ => _) : Holder.Transition Payload).1)
        split
        · split <;> exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
        · exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  | endRetry ticket size =>
      change HolderLocalFrame holder (Holder.proposeEnd holder ticket size).1
      apply HolderLocalFrame.ofLanes _ _ enabled.1 _ _ _ _
      all_goals
        unfold Holder.proposeEnd
        repeat' first | rfl | exact Nat.le_refl _ | split
  | reseal ticket =>
      change HolderLocalFrame holder (Holder.reseal holder ticket).1
      unfold Holder.reseal
      split <;> exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  | trimmed through replies =>
      change HolderLocalFrame holder (Holder.applyTrim holder through replies)
      unfold Holder.applyTrim
      dsimp only
      split
      · exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_max_left _ _)
      · exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  | superseded successor =>
      change HolderLocalFrame holder (Holder.superseded holder successor).1
      unfold Holder.superseded
      split <;> exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  | close => exact .ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem HolderAt.local {g : Genesis} {kernel : System Payload} {b : Ballot}
    {holder next : Holder.State Payload} (prior : HolderAt g kernel b holder)
    (changed : HolderLocalFrame holder next) : HolderAt g kernel b next := by
  refine ⟨changed.ballot.trans prior.ballot, ⟨⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩, ?_⟩, ?_, ?_, ?_⟩
  · exact changed.genesis.trans prior.publication.genesis
  · rw [changed.ballot, changed.issued]
    exact prior.publication.issued
  · exact changed.ballot.symm ▸ prior.publication.seeded
  · exact Nat.lt_of_lt_of_le prior.publication.floor changed.floor
  · rw [changed.ballot, changed.issued, changed.inherited]
    exact prior.publication.inherited
  · intro keeper
    rw [(changed.frontiers keeper).1, changed.issued]
    exact prior.publication.bounds keeper
  · intro member positive
    rw [(changed.frontiers member.keeper).1] at positive ⊢
    rw [changed.ballot, changed.issued]
    exact prior.publication.anchors member positive
  · intro member positive
    have votes : Holder.voteLength next member.keeper = Holder.voteLength holder member.keeper := by
      simp only [Holder.voteLength, changed.sealCut, (changed.frontiers member.keeper).1]
    rw [votes] at positive ⊢
    rw [changed.ballot, changed.issued]
    exact prior.publication.votes member positive
  · intro member positive
    rw [(changed.frontiers member.keeper).2] at positive ⊢
    rw [changed.ballot, changed.issued]
    exact prior.publication.cuts member positive
  · obtain ⟨seed, installed, length, ownLsn⟩ := prior.seed
    exact ⟨seed, changed.ballot.symm ▸ installed, changed.sealCut.trans length, changed.ownLsn.trans ownLsn⟩
  · rw [changed.inherited, changed.issued]
    exact prior.inheritedFits
  · intro keeper
    rw [(changed.frontiers keeper).2, changed.issued]
    exact prior.publishedFits keeper

def ImplState.holderLocal (state : ImplState Payload) (b : Ballot) (holder : Holder.State Payload)
    (event : HolderLocalEvent Payload) : ImplState Payload :=
  let next := (Holder.advance holder event.machine).1
  {state with holders := System.replace state.holders b (some next)}

theorem impl_holder_local_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (event : HolderLocalEvent Payload)
    (enabled : event.enabled state holder) :
    let after := state.holderLocal b holder event
    Inv g after ∧ Steps g (abs state) (abs after) := by
  refine ⟨⟨safe.reachable, safe.transport, ?_, safe.writers⟩, .refl _⟩
  intro q h installed
  by_cases same : q = b
  · subst q
    have actual : (Holder.advance holder event.machine).1 = h := Option.some.inj (by
      simpa only [ImplState.holderLocal, System.replace, ite_true] using installed)
    subst h
    exact (safe.holders b holder present).local (holder_local_frame state holder event enabled)
  · exact safe.holders q h (by simpa only [ImplState.holderLocal, System.replace, ite_eq_right same] using installed)

inductive HolderRequestEvent where
  | startMove (destination : Holder.Destination)
  | renew (keeper : KeeperId)

def HolderRequestEvent.machine : HolderRequestEvent → Holder.Event Payload
  | .startMove destination => .startMove destination
  | .renew keeper => .renew keeper

private theorem put_preserves_frontiers (lanes : KeeperId → Holder.Lane) (target : KeeperId)
    (updated : Holder.Lane) (acked : updated.acked = (lanes target).acked)
    (published : updated.published = (lanes target).published) (keeper : KeeperId) :
    ((Outcome.put lanes target updated) keeper).acked = (lanes keeper).acked ∧
      ((Outcome.put lanes target updated) keeper).published = (lanes keeper).published := by
  by_cases same : keeper = target
  · subst keeper
    simpa only [Outcome.put, ite_true] using And.intro acked published
  · simp [Outcome.put, same]

private def HolderRequestStep (g : Genesis) (kernel : System Payload) (holder : Holder.State Payload)
    (next : Holder.Transition Payload) : Prop :=
  HolderLocalFrame holder next.1 ∧ ∀ rpc keeper request, Holder.Effect.send rpc keeper request ∈ next.2 →
    ∀ ctx : Ctx, CanSend g kernel ⟨request, ctx⟩

private theorem holder_request_admitted {g : Genesis} {kernel : System Payload}
    {holder : Holder.State Payload} (genesis : holder.genesis = g) (event : HolderRequestEvent) :
    HolderRequestStep g kernel holder (Holder.advance holder event.machine) := by
  cases event with
  | renew keeper =>
      change HolderRequestStep g kernel holder (Holder.renew holder keeper)
      unfold Holder.renew
      dsimp only
      split
      · exact ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _),
          fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
      · refine ⟨⟨rfl, rfl, rfl, rfl, rfl, rfl, fun k => put_preserves_frontiers holder.lanes keeper
          {holder.lanes keeper with promiseFlight := some holder.nextRpc, vote := none} rfl rfl k, Nat.le_refl _⟩, ?_⟩
        intro ticket target request sent ctx
        have same := (Holder.Effect.send.inj (List.mem_singleton.mp sent)).2.2
        simp [CanSend, same]
  | startMove destination =>
      change HolderRequestStep g kernel holder ((if _ then _ else _) : Holder.Transition Payload)
      have retains (k : KeeperId) := put_preserves_frontiers holder.lanes destination.member.keeper
        {holder.lanes destination.member.keeper with vote := none} rfl rfl k
      split
      · exact ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _),
          fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
      · split
        · exact ⟨⟨rfl, rfl, rfl, rfl, rfl, rfl, retains, Nat.le_refl _⟩,
            fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
        · refine ⟨⟨rfl, rfl, rfl, rfl, rfl, rfl, retains, Nat.le_refl _⟩, ?_⟩
          intro ticket target request sent ctx
          have same := (Holder.Effect.send.inj (List.mem_singleton.mp sent)).2.2
          simp [CanSend, same, genesis]

private def holderPacket (actor : Nat) (ctx : Ctx) : Holder.Effect Payload → Option (TaggedRequest Payload)
  | .send rpc keeper request => routed actor ctx rpc keeper request
  | _ => none

private def ImplState.dispatchHolder (state : ImplState Payload) (actor : Nat) (b : Ballot)
    (ctx : Ctx) (transition : Holder.Transition Payload) : ImplState Payload :=
  let queued := state.queue (transition.2.head?.bind (holderPacket actor ctx))
  {queued with holders := System.replace state.holders b (some transition.1)}

private theorem dispatch_holder_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (ctx : Ctx) (transition : Holder.Transition Payload)
    (preserved : HolderRequestStep g state.kernel holder transition) :
    let after := state.dispatchHolder actor b ctx transition
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let packet := transition.2.head?.bind (holderPacket actor ctx)
  let queued := state.queue packet
  obtain ⟨moved, sends⟩ := preserved
  have allowed (tagged : TaggedRequest Payload) (assembled : packet = some tagged) :
      CanSend g state.kernel tagged.message := by
    obtain ⟨effect, emitted, exact⟩ := from_head assembled
    cases effect with
    | resolve | moveDone => contradiction
    | send rpc keeper request =>
        have sent := sends rpc keeper request emitted tagged.message.context
        have actualReq := routed_request exact
        cases tagged with
        | mk tag message =>
          cases message with
          | mk req ctx =>
            change req = request at actualReq
            subst req
            exact sent
  obtain ⟨good, frame⟩ := queue_refines safe packet allowed
  refine ⟨⟨good.reachable, good.transport, ?_, good.writers⟩, frame⟩
  intro q h installed
  by_cases same : q = b
  · subst q
    have actual : transition.1 = h := Option.some.inj (by
      simpa only [ImplState.dispatchHolder, System.replace, ite_true] using installed)
    subst h
    have belongs : queued.holders b = some holder := by
      dsimp only [queued]
      cases packet <;> exact present
    exact (good.holders b holder belongs).local moved
  · have belongs : queued.holders q = some h := by
      have before : state.holders q = some h := by
        simpa only [ImplState.dispatchHolder, System.replace, ite_eq_right same] using installed
      dsimp only [queued]
      cases packet <;> exact before
    exact good.holders q h belongs

def ImplState.holderRequest (state : ImplState Payload) (actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (ctx : Ctx) (event : HolderRequestEvent) : ImplState Payload :=
  state.dispatchHolder actor b ctx (Holder.advance holder event.machine)

theorem impl_holder_request_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (ctx : Ctx) (event : HolderRequestEvent) :
    let after := state.holderRequest actor b holder ctx event
    Inv g after ∧ Steps g (abs state) (abs after) :=
  dispatch_holder_refines safe actor b holder present ctx _
    (holder_request_admitted (safe.holders b holder present).publication.genesis event)

def ImplState.renewInstallation (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (holder : Holder.State Payload) (ctx : Ctx) : ImplState Payload :=
  let queued := state.holderRequest actor machine.ballot holder ctx (.renew ctx.keeper)
  queued.recordSealEvent actor machine holder (.renew ctx.keeper)

omit [PayloadSize Payload] in
theorem seal_renew_installs_holder_state (machine : Seal.State Payload) (holder : Holder.State Payload)
    (keeper : KeeperId) :
    (Seal.advance {machine with phase := .installing holder} (.renew keeper)).1.phase =
      .installing (Holder.renew holder keeper).1 := rfl

theorem impl_seal_installation_renew_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
    (present : state.holders machine.ballot = some holder) (ctx : Ctx) :
    let after := state.renewInstallation actor machine holder ctx
    Inv g after ∧ Steps g (abs state) (abs after) := by
  obtain ⟨stable, sent⟩ :=
    impl_holder_request_refines safe actor machine.ballot holder present ctx (.renew ctx.keeper)
  exact ⟨⟨stable.reachable, stable.transport, stable.holders, stable.writers⟩, sent⟩

/-- The issued Join or Promise owns the move's ticket until the response or
expiry. Normal Accept replies use their own lane ticket. -/
def Holder.Move.admissionRequest (move : Holder.Move) (keeper : KeeperId) (ticket : Nat)
    (g : Genesis) (ballot : Ballot) : Option (KRequest Payload) :=
  match move with
  | .joining destination rpc =>
      if ticket = rpc ∧ keeper = destination.member.keeper then some (.join g .learn) else none
  | .promising destination rpc =>
      if ticket = rpc ∧ keeper = destination.member.keeper then some (.promise ballot .none) else none
  | _ => none

private theorem holder_admission_reply_admitted {g : Genesis} {kernel : System Payload}
    (holder : Holder.State Payload) (rpc : Nat) (keeper : KeeperId) (answer : KReply Payload)
    (request : KRequest Payload)
    (matching : holder.moving.admissionRequest keeper rpc holder.genesis holder.ballot = some request) :
    HolderRequestStep g kernel holder (Holder.advance holder (.reply rpc keeper answer)) := by
  have aborted : HolderRequestStep g kernel holder
      ({holder with moving := .idle}, [.moveDone .unavailable]) := by
    refine ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), ?_⟩
    intro _ _ _ sent
    cases List.mem_singleton.mp sent
  change HolderRequestStep g kernel holder (if holder.closed then _ else _)
  split
  · exact ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _),
      fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
  · cases phase : holder.moving with
    | idle | catchingUp | holding | linked =>
        simp [Holder.Move.admissionRequest, phase] at matching
    | joining destination ticket =>
        have hit : rpc = ticket ∧ keeper = destination.member.keeper := by
          by_cases found : rpc = ticket ∧ keeper = destination.member.keeper
          · exact found
          · simp [Holder.Move.admissionRequest, phase, found] at matching
        simp only [Holder.receive, phase, hit.1, hit.2, decide_true, Bool.true_and, ite_true]
        cases answer <;> try exact aborted
        change HolderRequestStep g kernel holder (if
          (Outcome.keepers (Holder.governing holder)).contains destination.member.keeper then _ else _)
        split
        · exact aborted
        · refine ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), ?_⟩
          intro response target outgoing sent ctx
          have same := (Holder.Effect.send.inj (List.mem_singleton.mp sent)).2.2
          simp [CanSend, same]
    | promising destination ticket =>
        have hit : rpc = ticket ∧ keeper = destination.member.keeper := by
          by_cases found : rpc = ticket ∧ keeper = destination.member.keeper
          · exact found
          · simp [Holder.Move.admissionRequest, phase, found] at matching
        simp only [Holder.receive, phase, hit.1, hit.2, decide_true, Bool.true_and, ite_true]
        cases answer <;> try exact aborted
        exact ⟨⟨rfl, rfl, rfl, rfl, rfl, rfl, fun k => put_preserves_frontiers holder.lanes destination.member.keeper
          {holder.lanes destination.member.keeper with needsPromise := false} rfl rfl k, Nat.le_refl _⟩,
          fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩

def ImplState.admissionReply (state : ImplState Payload) (actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (reply : TaggedReply Payload) : ImplState Payload :=
  let ctx := reply.delivery.message.context
  let transition := Holder.advance holder (.reply reply.tag.ticket ctx.keeper reply.delivery.answer)
  let spent := {state with transport := state.transport.spend reply}
  spent.dispatchHolder actor b ctx transition

theorem impl_admission_reply_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (reply : TaggedReply Payload)
    (matching : holder.moving.admissionRequest reply.delivery.message.context.keeper reply.tag.ticket
      holder.genesis holder.ballot = some reply.delivery.message.request) :
    let after := state.admissionReply actor b holder reply
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let spent := {state with transport := state.transport.spend reply}
  have spentSafe : Inv g spent := ⟨safe.reachable, safe.transport.spend reply, safe.holders, safe.writers⟩
  exact dispatch_holder_refines spentSafe actor b holder present reply.delivery.message.context _
    (holder_admission_reply_admitted holder reply.tag.ticket reply.delivery.message.context.keeper
      reply.delivery.answer reply.delivery.message.request matching)

private theorem holder_admission_expiry_admitted {g : Genesis} {kernel : System Payload}
    (holder : Holder.State Payload) (rpc : Nat) (keeper : KeeperId) (request : KRequest Payload)
    (matching : holder.moving.admissionRequest keeper rpc holder.genesis holder.ballot = some request) :
    HolderRequestStep g kernel holder (Holder.advance holder (.expired rpc keeper)) := by
  have aborted : HolderRequestStep g kernel holder
      ({holder with moving := .idle}, [.moveDone .unavailable]) := by
    refine ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), ?_⟩
    intro _ _ _ sent
    cases List.mem_singleton.mp sent
  change HolderRequestStep g kernel holder (if holder.closed then _ else _)
  split
  · exact ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _),
      fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
  · cases phase : holder.moving with
    | idle | catchingUp | holding | linked =>
        simp [Holder.Move.admissionRequest, phase] at matching
    | joining destination ticket | promising destination ticket =>
        have hit : rpc = ticket ∧ keeper = destination.member.keeper := by
          by_cases found : rpc = ticket ∧ keeper = destination.member.keeper
          · exact found
          · simp [Holder.Move.admissionRequest, phase, found] at matching
        simp only [Holder.receive, phase, hit.1, hit.2, decide_true, Bool.true_and, ite_true]
        exact aborted

/-- A matching successful Accept may grow the durable frontiers. Renewal,
expiry, and rejection keep both frontiers and change only lane bookkeeping. -/
def Holder.receiptAdvances (holder : Holder.State Payload) (keeper : KeeperId)
    (ticket : Nat) (answer : Option (KReply Payload)) : Prop :=
  ∃ flight len, (holder.lanes keeper).flight = some (ticket, flight) ∧
    answer = some (.accepted len) ∧ flight.stop ≤ len

private def moveCallbackOutcome (abort : Holder.Transition Payload → Bool)
    (next : Holder.Transition Payload) : Holder.Transition Payload :=
  if abort next then ({ next.1 with moving := .idle }, [.moveDone .unavailable]) else (next.1, next.2)

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem move_callback_preserves {g : Genesis} {kernel : System Payload} {holder : Holder.State Payload}
    {next : Holder.Transition Payload} {abort : Holder.Transition Payload → Bool}
    (sound : HolderRequestStep g kernel holder next) : HolderRequestStep g kernel holder (moveCallbackOutcome abort next) := by
  obtain ⟨unchanged, allowed⟩ := sound
  unfold moveCallbackOutcome
  split
  · refine ⟨⟨unchanged.genesis, unchanged.ballot, unchanged.issued, unchanged.sealCut, unchanged.ownLsn,
      unchanged.inherited, unchanged.frontiers, unchanged.floor⟩, ?_⟩
    intro _ _ _ sent
    cases List.mem_singleton.mp sent
  · exact ⟨unchanged, allowed⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem holder_routed_reply_preserves {g : Genesis} {kernel : System Payload}
    (holder : Holder.State Payload) (rpc : Nat) (keeper : KeeperId) (answer : Option (KReply Payload))
    (routed : holder.moving.acceptsTicket keeper rpc)
    (noAdvance : ¬Holder.receiptAdvances holder keeper rpc answer) :
    HolderRequestStep g kernel holder (Holder.receive holder rpc keeper answer) := by
  have unchanged : HolderRequestStep g kernel holder (holder, []) :=
    ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _),
      fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
  cases phase : holder.moving <;> simp only [Holder.receive, phase]
  case' joining destination ticket | promising destination ticket =>
    have noMove : ¬ (rpc = ticket ∧ keeper = destination.member.keeper) := by
      simpa [Holder.Move.acceptsTicket, phase] using routed
    rw [ite_eq_right (fun hits => noMove ⟨of_decide_eq_true (Bool.and_eq_true_iff.mp hits).1,
      of_decide_eq_true (Bool.and_eq_true_iff.mp hits).2⟩)]
  case' catchingUp destination | holding destination =>
    let mustAbort (next : Holder.Transition Payload) := keeper = destination.member.keeper &&
      (holder.lanes keeper).flight.any (fun p => p.1 == rpc) && (next.1.lanes keeper).vote != some .ok
    change HolderRequestStep g kernel holder (moveCallbackOutcome mustAbort _)
    apply move_callback_preserves
  all_goals
    change HolderRequestStep g kernel holder (if (holder.lanes keeper).promiseFlight = some rpc then _ else _)
  all_goals
    split
    · refine ⟨⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, Nat.le_refl _⟩,
        fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
      intro viewed
      by_cases same : viewed = keeper <;> simp [Outcome.put, same]
    · change HolderRequestStep g kernel holder (match (holder.lanes keeper).flight with
        | some (_, _) => _
        | none => _)
      cases pending : (holder.lanes keeper).flight with
      | none => simpa only [pending] using unchanged
      | some held =>
          obtain ⟨ticket, flight⟩ := held
          change HolderRequestStep g kernel holder (if ticket ≠ rpc then _ else _)
          split
          · exact unchanged
          · rename_i matching
            have same : ticket = rpc := Classical.byContradiction matching
            subst ticket
            let confirmed : Option (KReply Payload) → Bool := fun response => match response with
              | some (.accepted len) => decide (flight.stop ≤ len)
              | _ => false
            have rejected : confirmed answer = false := by
              cases answer with
              | none => rfl
              | some reply =>
                  cases reply <;> try rfl
                  apply decide_eq_false
                  intro success
                  exact noAdvance ⟨flight, _, pending, rfl, success⟩
            refine ⟨⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, Nat.le_refl _⟩,
              fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩
            intro viewed
            by_cases same : viewed = keeper
            · subst viewed
              simp only [Outcome.put, ite_true]
              let lane := holder.lanes keeper
              change (if confirmed answer then max lane.acked flight.stop else lane.acked) = lane.acked ∧
                (if confirmed answer then max lane.published flight.cut else lane.published) = lane.published
              rw [rejected]
              exact ⟨rfl, rfl⟩
            · simp [Outcome.put, same]

private def holderCallback (holder : Holder.State Payload) (rpc : Nat) (keeper : KeeperId)
    (answer : Option (KReply Payload)) : Holder.Transition Payload :=
  let event := answer.elim (.expired rpc keeper) (Holder.Event.reply rpc keeper)
  Holder.advance holder event

private theorem holder_routed_callback_preserves {g : Genesis} {kernel : System Payload}
    (holder : Holder.State Payload) (rpc : Nat) (keeper : KeeperId) (answer : Option (KReply Payload))
    (routed : holder.moving.acceptsTicket keeper rpc) (noAdvance : ¬Holder.receiptAdvances holder keeper rpc answer) :
    HolderRequestStep g kernel holder (holderCallback holder rpc keeper answer) := by
  have preserved := holder_routed_reply_preserves (g := g) (kernel := kernel) holder rpc keeper answer routed noAdvance
  unfold holderCallback
  cases answer <;> simp only [Option.elim_none, Option.elim_some, Holder.advance] <;> split
  all_goals first | exact preserved | exact
    ⟨.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), fun _ _ _ sent => False.elim (List.not_mem_nil sent)⟩

def ImplState.holderReply (state : ImplState Payload) (actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (reply : TaggedReply Payload) : ImplState Payload :=
  let ctx := reply.delivery.message.context
  let transition := holderCallback holder reply.tag.ticket ctx.keeper (some reply.delivery.answer)
  let spent := {state with transport := state.transport.spend reply}
  spent.dispatchHolder actor b ctx transition

theorem impl_holder_reply_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (reply : TaggedReply Payload)
    (routed : holder.moving.acceptsTicket reply.delivery.message.context.keeper reply.tag.ticket)
    (noAdvance : ¬Holder.receiptAdvances holder reply.delivery.message.context.keeper
      reply.tag.ticket (some reply.delivery.answer)) :
    let after := state.holderReply actor b holder reply
    Inv g after ∧ Steps g (abs state) (abs after) := by
  let spent := {state with transport := state.transport.spend reply}
  have spentSafe : Inv g spent := ⟨safe.reachable, safe.transport.spend reply, safe.holders, safe.writers⟩
  exact dispatch_holder_refines spentSafe actor b holder present reply.delivery.message.context _
    (holder_routed_callback_preserves holder reply.tag.ticket reply.delivery.message.context.keeper
      (some reply.delivery.answer) routed noAdvance)

def ImplState.holderExpire (state : ImplState Payload) (actor : Nat) (b : Ballot)
    (holder : Holder.State Payload) (rpc : Nat) (ctx : Ctx) : ImplState Payload :=
  state.dispatchHolder actor b ctx (holderCallback holder rpc ctx.keeper none)

theorem impl_holder_expire_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
    (present : state.holders b = some holder) (rpc : Nat) (ctx : Ctx)
    (routed : holder.moving.acceptsTicket ctx.keeper rpc) :
    let after := state.holderExpire actor b holder rpc ctx
    Inv g after ∧ Steps g (abs state) (abs after) := by
  have noAdvance : ¬Holder.receiptAdvances holder ctx.keeper rpc none := by
    intro receipt
    obtain ⟨_, _, _, incompatible, _⟩ := receipt
    contradiction
  exact dispatch_holder_refines safe actor b holder present ctx _
    (holder_routed_callback_preserves holder rpc ctx.keeper none routed noAdvance)

structure SealInstallation (state : ImplState Payload) (actor : Nat)
    (machine : Seal.State Payload) (holder : Holder.State Payload) : Prop where
  election : state.elections actor = some machine
  stage : ∃ original, machine.phase = .installing original
  current : state.holders machine.ballot = some holder

def ImplState.receiveInstallation (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (holder : Holder.State Payload) (reply : TaggedReply Payload) (accepted : Bool) : ImplState Payload :=
  let keeper := reply.delivery.message.context.keeper
  let event := Seal.Event.reply reply.tag.ticket keeper reply.delivery.answer
  let next := if accepted then state.receiveAccepted machine.ballot holder reply
    else state.holderReply actor machine.ballot holder reply
  next.recordSealEvent actor machine holder event

def ImplState.expireInstallation (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (holder : Holder.State Payload) (rpc : Nat) (ctx : Ctx) : ImplState Payload :=
  let next := state.holderExpire actor machine.ballot holder rpc ctx
  next.recordSealEvent actor machine holder (.expired rpc ctx.keeper)

/-- Creation and departed-copy cleanup use the same tagged transport
and keeper step as proposer traffic. -/
inductive ShellSend (g : Genesis) (kernel : System Payload) : Message Payload → Prop
  | create (ctx : Ctx) : ShellSend g kernel ⟨.join g .create, ctx⟩
  | discard (ctx : Ctx) (ballot : Ballot) (departed : CanSend g kernel ⟨.discard ballot, ctx⟩) :
      ShellSend g kernel ⟨.discard ballot, ctx⟩

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem ShellSend.admitted {g : Genesis} {kernel : System Payload} {message : Message Payload}
    (shell : ShellSend g kernel message) : CanSend g kernel message := by
  cases shell with
  | create => rfl
  | discard _ _ departed => exact departed

def ImplState.holderTrimDispatch (state : ImplState Payload) (packet : TaggedRequest Payload)
    (ballot : Ballot) (holder : Holder.State Payload) (through : Lsn) : ImplState Payload :=
  {state.queue (some packet) with
    holders := System.replace state.holders ballot (some (holder.noteTrimDispatch through))}

private theorem holder_trim_dispatch_refines {g : Genesis} {state : ImplState Payload}
    (safe : Inv g state) (packet : TaggedRequest Payload) (ballot : Ballot)
    (holder : Holder.State Payload) (through : Lsn)
    (present : state.holders ballot = some holder) (request : packet.message.request = .trim ballot through) :
    let after := state.holderTrimDispatch packet ballot holder through
    Inv g after ∧ Steps g (abs state) (abs after) := by
  have admitted : CanSend g state.kernel packet.message := by
    change CanSend g state.kernel ⟨packet.message.request, packet.message.context⟩
    rw [request]
    trivial
  obtain ⟨queued, path⟩ := queue_refines safe (some packet) (fun made same => Option.some.inj same ▸ admitted)
  refine ⟨⟨queued.reachable, queued.transport, ?_, queued.writers⟩, path⟩
  intro selected next installed
  by_cases same : selected = ballot
  · subst selected
    have exactHolder : holder.noteTrimDispatch through = next := Option.some.inj
      (by simpa only [ImplState.holderTrimDispatch, System.replace, ite_true] using installed)
    subst next
    exact (queued.holders ballot holder present).local (.ofLanes rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
  · exact queued.holders selected next
      (by simpa only [ImplState.holderTrimDispatch, ImplState.queue, System.replace, ite_eq_right same] using installed)

inductive ImplNext (g : Genesis) : ImplState Payload → ImplState Payload → Prop
  | network {state} (event : NetworkEvent Payload) (pending : event.enabled state) :
      ImplNext g state (state.networkStep event)
  | shellSend {state} (packet : TaggedRequest Payload) (shell : ShellSend g state.kernel packet.message) :
      ImplNext g state (state.queue (some packet))
  | holderTrimDispatch {state} (packet : TaggedRequest Payload) (b : Ballot)
      (holder : Holder.State Payload) (through : Lsn) (present : state.holders b = some holder)
      (request : packet.message.request = .trim b through)
      (enabled : holder.canDispatchTrim packet.message.context.keeper through = true) :
      ImplNext g state (state.holderTrimDispatch packet b holder through)
  | beginObserve {state} (actor : Nat) (known : List Link) (mode : Observe.Mode) (retries : Nat)
      (vacant : state.observers actor = none) (verified : KnownChain g state.kernel known) :
      ImplNext g state (state.beginObserve actor g known mode retries)
  | beginSeal {state} (actor session : Nat) (known : List Link) (ballot : Ballot) (guard : Guard)
      (limit : Nat) (vacant : state.elections actor = none) (verified : KnownChain g state.kernel known)
      (discipline : WriterDiscipline (.open session ballot :: state.writers)) :
      ImplNext g state (state.beginSeal actor session g known ballot guard limit)
  | observeContact {state} (actor : Nat) (ctx : Ctx) (reader : Observe.State)
      (active : state.observers actor = some reader) :
      ImplNext g state (state.observeContact actor ctx reader)
  | observeReply {state} (actor : Nat) (reader : Observe.State)
      (active : state.observers actor = some reader) (reply : TaggedReply Payload)
      (received : reply ∈ state.transport.replies) (recipient : reply.tag.actor = actor) :
      ImplNext g state (state.observeReply actor reader reply)
  | observeEvaluate {state} (actor : Nat) (reader : Observe.State)
      (active : state.observers actor = some reader) :
      ImplNext g state (state.observeEvaluate actor reader)
  | observeRelocate {state} (actor : Nat) (reader : Observe.State) (known : List Link) (retries : Nat)
      (active : state.observers actor = some reader)
      (locating : (Observe.advance (Payload := Payload) reader .evaluate).2 = [.complete .locate])
      (verified : KnownChain g state.kernel known) :
      ImplNext g state (state.relocateObserve actor reader known retries)
  | observeExhaust {state} (actor : Nat) (reader : Observe.State)
      (active : state.observers actor = some reader) :
      ImplNext g state (state.observeExhaust actor reader)
  | observeExpire {state} (actor : Nat) (reader : Observe.State)
      (active : state.observers actor = some reader) (rpc : Nat) (keeper : KeeperId) :
      ImplNext g state (state.observeExpire actor reader rpc keeper)
  | sealContact {state} (actor : Nat) (ctx : Ctx) (machine : Seal.State Payload)
      (active : state.elections actor = some machine) (recovering : machine.phase = .recovering) :
      ImplNext g state (state.sealContact actor ctx machine)
  | sealReply {state} (actor : Nat) (machine : Seal.State Payload)
      (active : state.elections actor = some machine) (recovering : machine.phase = .recovering)
      (reply : TaggedReply Payload) (received : reply ∈ state.transport.replies)
      (recipient : reply.tag.actor = actor) :
      ImplNext g state (state.sealReply actor machine reply)
  | sealExpire {state} (actor : Nat) (machine : Seal.State Payload)
      (active : state.elections actor = some machine) (recovering : machine.phase = .recovering)
      (rpc : Nat) (keeper : KeeperId) :
      ImplNext g state (state.sealExpire actor machine rpc keeper)
  | sealExhaust {state} (actor : Nat) (machine : Seal.State Payload)
      (active : state.elections actor = some machine) :
      ImplNext g state (state.sealExhaust actor machine)
  | election {state} (actor : Nat) (machine : Seal.State Payload) (recovery : Seal.Recovery Payload)
      (active : state.elections actor = some machine) (recovering : machine.phase = .recovering)
      (receipts : SealReceipts g state.kernel machine) (selected : Seal.recover machine = some recovery)
      (fresh : state.kernel.seed machine.ballot = none) :
      ImplNext g state (state.elect actor machine recovery)
  | resumeElection {state} (actor : Nat) (machine : Seal.State Payload) (recovery : Seal.Recovery Payload)
      (active : state.elections actor = some machine) (recovering : machine.phase = .recovering)
      (receipts : SealReceipts g state.kernel machine) (selected : Seal.recover machine = some recovery)
      (seed : state.kernel.seed machine.ballot = some recovery.seed)
      (unextended : (state.kernel.issued machine.ballot).length = recovery.seed.length) :
      ImplNext g state (state.installElection actor machine recovery)
  | sealReport {state} (actor : Nat) (machine : Seal.State Payload)
      (active : state.elections actor = some machine) (recovering : machine.phase = .recovering)
      (noSeed : Seal.recover machine = none) (verified : KnownChain g state.kernel machine.known) :
      ImplNext g state (state.sealReport actor machine)
  | sealFinish {state} (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
      (installing : SealInstallation state actor machine holder) :
      ImplNext g state (state.finishElection actor machine holder)
  | sealInstallDrive {state} (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
      (installing : SealInstallation state actor machine holder) (ctx : Ctx) (maxEntries : Nat) :
      ImplNext g state (state.driveInstallation actor machine holder ctx maxEntries)
  | sealInstallRenew {state} (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
      (installing : SealInstallation state actor machine holder) (ctx : Ctx) :
      ImplNext g state (state.renewInstallation actor machine holder ctx)
  | sealInstallAccepted {state} (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
      (installing : SealInstallation state actor machine holder) (reply : TaggedReply Payload)
      (inFlight : reply ∈ state.transport.replies) (recipient : reply.tag.actor = actor)
      (receipt : AcceptReceipt holder reply) :
      ImplNext g state (state.receiveInstallation actor machine holder reply true)
  | sealInstallReply {state} (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
      (installing : SealInstallation state actor machine holder) (reply : TaggedReply Payload)
      (inFlight : reply ∈ state.transport.replies) (recipient : reply.tag.actor = actor)
      (active : holder.closed = false)
      (routed : holder.moving.acceptsTicket reply.delivery.message.context.keeper reply.tag.ticket)
      (noAdvance : ¬Holder.receiptAdvances holder reply.delivery.message.context.keeper reply.tag.ticket
        (some reply.delivery.answer)) :
      ImplNext g state (state.receiveInstallation actor machine holder reply false)
  | sealInstallExpiry {state} (actor : Nat) (machine : Seal.State Payload) (holder : Holder.State Payload)
      (installing : SealInstallation state actor machine holder) (rpc : Nat) (ctx : Ctx)
      (active : holder.closed = false) (routed : holder.moving.acceptsTicket ctx.keeper rpc) :
      ImplNext g state (state.expireInstallation actor machine holder rpc ctx)
  | drive {state} (actor : Nat) (ballot : Ballot) (holder : Holder.State Payload)
      (present : state.holders ballot = some holder) (ctx : Ctx) (maxEntries : Nat) :
      ImplNext g state (state.holderDrive actor ballot holder ctx maxEntries)
  | accepted {state} (b : Ballot) (holder : Holder.State Payload) (present : state.holders b = some holder)
      (reply : TaggedReply Payload) (inFlight : reply ∈ state.transport.replies)
      (receipt : AcceptReceipt holder reply) :
      ImplNext g state (state.receiveAccepted b holder reply)
  | submit {state} (session actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (sealed : holder.sealCut ≤ Holder.published holder)
      (ticket : Nat) (first : Lsn) (batch : List Payload)
      (unused : holder.waiting.lookup ticket = none)
      (discipline : WriterDiscipline (state.submit session actor b holder ticket first batch).writers) :
      ImplNext g state (state.submit session actor b holder ticket first batch)
  | issueMove {state} (session actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (destination : Holder.Destination)
      (holding : holder.moving = .holding destination)
      (changed : (Holder.issueMove holder).1.issued ≠ holder.issued)
      (discipline : WriterDiscipline (.issue session actor holder.ballot :: state.writers)) :
      ImplNext g state (state.issueLink session actor b holder (Holder.issueMove holder).1
        (destination.link holder.ballot.epoch (Holder.head holder)))
  | issueEnd {state} (session actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (ticket : Nat) (size : Lsn)
      (unused : holder.waiting.lookup ticket = none)
      (changed : (Holder.proposeEnd holder ticket size).1.issued ≠ holder.issued)
      (discipline : WriterDiscipline (.issue session actor holder.ballot :: state.writers)) :
      ImplNext g state (state.issueLink session actor b holder (Holder.proposeEnd holder ticket size).1
        (.end_ holder.ballot.epoch size))
  | localHolder {state} (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (event : HolderLocalEvent Payload)
      (enabled : event.enabled state holder) :
      ImplNext g state (state.holderLocal b holder event)
  | holderRequest {state} (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (ctx : Ctx) (event : HolderRequestEvent) :
      ImplNext g state (state.holderRequest actor b holder ctx event)
  | admissionReply {state} (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (reply : TaggedReply Payload)
      (received : reply ∈ state.transport.replies) (recipient : reply.tag.actor = actor)
      (matching : holder.moving.admissionRequest reply.delivery.message.context.keeper reply.tag.ticket
        holder.genesis holder.ballot = some reply.delivery.message.request) :
      ImplNext g state (state.admissionReply actor b holder reply)
  | holderReply {state} (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (reply : TaggedReply Payload)
      (received : reply ∈ state.transport.replies) (recipient : reply.tag.actor = actor)
      (routed : holder.moving.acceptsTicket reply.delivery.message.context.keeper reply.tag.ticket)
      (noAdvance : ¬Holder.receiptAdvances holder reply.delivery.message.context.keeper
        reply.tag.ticket (some reply.delivery.answer)) :
      ImplNext g state (state.holderReply actor b holder reply)
  | holderExpire {state} (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (rpc : Nat) (ctx : Ctx)
      (routed : holder.moving.acceptsTicket ctx.keeper rpc) :
      ImplNext g state (state.holderExpire actor b holder rpc ctx)
  | admissionExpiry {state} (actor : Nat) (b : Ballot) (holder : Holder.State Payload)
      (present : state.holders b = some holder) (rpc : Nat) (ctx : Ctx) (request : KRequest Payload)
      (matching : holder.moving.admissionRequest ctx.keeper rpc holder.genesis holder.ballot = some request) :
      ImplNext g state (state.holderExpire actor b holder rpc ctx)

theorem impl_refines {g : Genesis} {state after : ImplState Payload}
    (safe : Inv g state) (next : ImplNext g state after) :
    Inv g after ∧ Steps g (abs state) (abs after) := by
  cases next with
  | network event pending => exact impl_network_refines safe event pending
  | shellSend packet shell =>
      exact queue_refines safe (some packet) (fun made same => Option.some.inj same ▸ shell.admitted)
  | holderTrimDispatch packet b holder through present request _ =>
      exact holder_trim_dispatch_refines safe packet b holder through present request
  | beginObserve =>
      exact ⟨⟨safe.reachable, safe.transport, safe.holders, safe.writers⟩, .refl _⟩
  | beginSeal _ _ _ _ _ _ _ _ discipline =>
      exact ⟨⟨safe.reachable, safe.transport, safe.holders, discipline⟩, .refl _⟩
  | observeContact actor ctx reader _ => exact impl_observe_contact_refines safe actor ctx reader
  | observeReply actor reader _ reply _ _ =>
      exact impl_observe_reply_refines safe actor reader reply
  | observeEvaluate | observeRelocate | observeExhaust | observeExpire =>
      exact ⟨⟨safe.reachable, safe.transport, safe.holders, safe.writers⟩, .refl _⟩
  | sealContact actor ctx machine _ recovering => exact impl_seal_contact_refines safe actor ctx machine recovering
  | sealReply actor machine _ recovering reply _ _ =>
      exact impl_seal_reply_refines safe actor machine reply recovering
  | sealExpire | sealExhaust =>
      exact ⟨⟨safe.reachable, safe.transport, safe.holders, safe.writers⟩, .refl _⟩
  | election actor machine recovery _ _ receipts selected fresh =>
      exact impl_seal_election_refines safe actor machine recovery receipts selected fresh
  | resumeElection actor machine recovery _ _ receipts selected seed unextended =>
      exact impl_seal_resume_refines safe actor machine recovery receipts selected seed unextended
  | sealReport | sealFinish =>
      exact ⟨⟨safe.reachable, safe.transport, safe.holders, safe.writers⟩, .refl _⟩
  | sealInstallDrive actor machine holder installation ctx maxEntries =>
      exact impl_seal_installation_drive_refines safe actor machine holder installation.current ctx maxEntries
  | sealInstallRenew actor machine holder installation ctx =>
      exact impl_seal_installation_renew_refines safe actor machine holder installation.current ctx
  | sealInstallAccepted actor machine holder installation reply inFlight _ receipt =>
      obtain ⟨stable, steps⟩ := impl_accept_refines safe machine.ballot holder installation.current reply inFlight
        receipt.request receipt.answer receipt.active receipt.routed receipt.notRenewal receipt.pending receipt.through
      exact ⟨⟨stable.reachable, stable.transport, stable.holders, stable.writers⟩, steps⟩
  | sealInstallReply actor machine holder installation reply _ _ _ routed noAdvance =>
      obtain ⟨stable, steps⟩ := impl_holder_reply_refines safe actor machine.ballot holder installation.current reply
        routed noAdvance
      exact ⟨⟨stable.reachable, stable.transport, stable.holders, stable.writers⟩, steps⟩
  | sealInstallExpiry actor machine holder installation rpc ctx _ routed =>
      obtain ⟨stable, steps⟩ := impl_holder_expire_refines safe actor machine.ballot holder installation.current rpc ctx
        routed
      exact ⟨⟨stable.reachable, stable.transport, stable.holders, stable.writers⟩, steps⟩
  | drive actor ballot holder present ctx maxEntries =>
      exact impl_holder_drive_refines safe actor ballot holder present ctx maxEntries
  | accepted b holder present reply inFlight receipt =>
      exact impl_accept_refines safe b holder present reply inFlight receipt.request receipt.answer receipt.active
        receipt.routed receipt.notRenewal receipt.pending receipt.through
  | submit session actor b holder present _ ticket first batch _ discipline =>
      exact impl_submit_refines safe session actor b holder present ticket first batch discipline
  | issueMove session actor b holder present destination holding changed discipline =>
      exact impl_issue_move_refines safe session actor b holder present destination holding changed discipline
  | issueEnd session actor b holder present ticket size _ changed discipline =>
      exact impl_issue_end_refines safe session actor b holder present ticket size changed discipline
  | localHolder b holder present event enabled => exact impl_holder_local_refines safe b holder present event enabled
  | holderRequest actor b holder present ctx event =>
      exact impl_holder_request_refines safe actor b holder present ctx event
  | admissionReply actor b holder present reply _ _ matching =>
      exact impl_admission_reply_refines safe actor b holder present reply matching
  | holderReply actor b holder present reply _ _ routed noAdvance =>
      exact impl_holder_reply_refines safe actor b holder present reply routed noAdvance
  | holderExpire actor b holder present rpc ctx routed =>
      exact impl_holder_expire_refines safe actor b holder present rpc ctx routed
  | admissionExpiry actor b holder present rpc ctx request matching =>
      exact dispatch_holder_refines safe actor b holder present ctx _
        (holder_admission_expiry_admitted holder rpc ctx.keeper request matching)

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem queue_keeps_writer_events (state : ImplState Payload) (packet : Option (TaggedRequest Payload)) :
    (state.queue packet).writers = state.writers := by
  cases packet <;> rfl

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem queue_keeps_issued (state : ImplState Payload) (packet : Option (TaggedRequest Payload)) :
    (state.queue packet).kernel.issued = state.kernel.issued := by
  cases packet <;> rfl

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem drive_keeps_issued (state : HolderDriver Payload) (ctx : Ctx) (maxEntries : Nat) :
    (state.drive ctx maxEntries).kernel.issued = state.kernel.issued := by
  unfold HolderDriver.drive
  dsimp only
  split <;> rfl

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem new_link_at_issue (kernel : System Payload) (ballot owner : Ballot) (link : Link)
    (index : Nat) (entry : Entry Payload) (fresh : (kernel.issued ballot).length ≤ index)
    (found : ((kernel.issue owner (.link link)).issued ballot)[index]? = some entry) :
    ballot = owner ∧ index = (kernel.issued ballot).length ∧ entry = .link link := by
  by_cases same : ballot = owner
  · subst owner
    simp only [System.issue, System.replace, ite_true, List.getElem?_append_right fresh] at found
    have fits := (List.getElem?_eq_some_iff.mp found).1
    change index - (kernel.issued ballot).length < 1 at fits
    have sameIndex : index = (kernel.issued ballot).length := by omega
    subst index
    have exactLink := List.mem_of_getElem? found
    exact ⟨rfl, rfl, List.mem_singleton.mp exactLink⟩
  · simp only [System.issue, System.replace, same, ite_false] at found
    exact False.elim (Nat.not_lt_of_ge fresh (List.getElem?_eq_some_iff.mp found).1)

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem issue_records_only_appends (kernel : System Payload) (ballot : Ballot) (payloads : List Payload) :
    (issueRecords kernel ballot payloads).issued ballot = kernel.issued ballot ++ payloads.map Entry.record := by
  induction payloads generalizing kernel with
  | nil => simp [issueRecords]
  | cons first rest prior =>
      change (issueRecords (kernel.issue ballot (.record first)) ballot rest).issued ballot = _
      rw [prior]
      simp [System.issue, System.replace, List.append_assoc]

omit [PayloadSize Payload] in
private theorem election_issues_only_seed (state : ImplState Payload) (actor : Nat) (machine : Seal.State Payload)
    (recovery : Seal.Recovery Payload) (ballot : Ballot) (seed : List (Entry Payload)) (index : Nat)
    (installed : (state.elect actor machine recovery).kernel.seed ballot = some seed)
    (own : seed.length ≤ index) (fresh : (state.kernel.issued ballot).length ≤ index)
    (found : index < ((state.elect actor machine recovery).kernel.issued ballot).length) : False := by
  by_cases same : ballot = machine.ballot
  · subst ballot
    have seedMatches : recovery.seed = seed := by
      simpa [ImplState.elect, ImplState.installElection, System.finishSeal, System.replace] using installed
    exact Nat.not_lt_of_ge own (by
      simpa [ImplState.elect, ImplState.installElection, System.finishSeal, System.replace, seedMatches] using found)
  · exact Nat.not_lt_of_ge fresh (by
      simpa [ImplState.elect, ImplState.installElection, System.finishSeal, System.replace, same] using found)

private theorem holder_submit_growth (holder : Holder.State Payload) (ticket : Nat) (first : Lsn)
    (batch : List Payload) (unused : holder.waiting.lookup ticket = none)
    (grew : holder.issued.length < (Holder.submit holder ticket first batch).1.issued.length) :
    holder.closed = false ∧ Holder.refusal holder first batch = none ∧ Holder.holding holder.moving = false ∧
      Holder.head holder + 1 - first < batch.length := by
  cases closed : holder.closed with
  | true => simp [Holder.submit, closed] at grew
  | false =>
      cases refused : Holder.refusal holder first batch with
      | some reason =>
          cases ready : Holder.refusalReady holder reason <;> simp [Holder.submit, closed, refused, ready] at grew
      | none =>
          cases moving : Holder.holding holder.moving with
          | true => simp [Holder.submit, closed, refused, moving] at grew
          | false =>
              have queued : (Holder.submit holder ticket first batch).1.issued =
                  holder.issued ++ (batch.drop (Holder.head holder + 1 - first)).map Entry.record :=
                (holder_submit_enqueues_span holder ticket first batch closed refused moving unused).1
              rw [queued, List.length_append, List.length_map, List.length_drop] at grew
              change holder.issued.length + 0 <
                holder.issued.length + (batch.length - (Holder.head holder + 1 - first)) at grew
              have increased := Nat.lt_of_add_lt_add_left grew
              exact ⟨rfl, rfl, rfl, Nat.sub_pos_iff_lt.mp increased⟩

/-- The first issue of a record identifies the append and its exact element
after the already-issued overlap. -/
structure AppendIssueAt (before after : ImplState Payload) (ballot : Ballot) (index : Nat) (payload : Payload) where
  session : Nat
  actor : Nat
  holder : Holder.State Payload
  ticket : Nat
  first : Lsn
  batch : List Payload
  present : before.holders ballot = some holder
  sealed : holder.sealCut ≤ Holder.published holder
  unused : holder.waiting.lookup ticket = none
  admitted : Holder.refusal holder first batch = none
  fresh : holder.issued.length ≤ index
  input : (batch.drop (Holder.head holder + 1 - first))[index - holder.issued.length]? = some payload
  submitted : after = before.submit session actor ballot holder ticket first batch
  attributed : after.writers = .issue session actor ballot :: before.writers

theorem AppendIssueAt.deliveries_unchanged {before after : ImplState Payload} {ballot : Ballot}
    {index : Nat} {payload : Payload} (issue : AppendIssueAt before after ballot index payload) :
    before.kernel.delivered = after.kernel.delivered := by
  rw [issue.submitted]
  exact (issue_records_keeps_frame before.kernel issue.holder.ballot _).2.1.symm

/-- Only an admitted Append can add an entry past the ballot's seed that
contains record bytes. A new Seal only installs its seed, and End and Move
insert links. -/
theorem ImplNext.record_issue {g : Genesis} {state after : ImplState Payload}
    (safe : Inv g state) (edge : ImplNext g state after) {ballot : Ballot} {seed : List (Entry Payload)}
    (installed : after.kernel.seed ballot = some seed) {index : Nat} {payload : Payload}
    (own : seed.length ≤ index) (fresh : (state.kernel.issued ballot).length ≤ index)
    (found : (after.kernel.issued ballot)[index]? = some (.record payload)) :
    Nonempty (AppendIssueAt state after ballot index payload) := by
  have fits := (List.getElem?_eq_some_iff.mp found).1
  have unchanged (same : after.kernel.issued ballot = state.kernel.issued ballot) : False :=
    Nat.not_lt_of_ge fresh (same ▸ fits)
  cases edge <;> try exact False.elim (unchanged rfl)
  case network event pending => cases event <;> exact False.elim (unchanged rfl)
  case election actor machine recovery _ _ _ _ _ =>
    exact False.elim (election_issues_only_seed state actor machine recovery ballot seed index installed own fresh fits)
  case issueMove => cases (new_link_at_issue _ _ _ _ _ _ fresh found).2.2
  case issueEnd => cases (new_link_at_issue _ _ _ _ _ _ fresh found).2.2
  case submit session actor b holder present sealed ticket first batch unused discipline =>
    by_cases same : ballot = holder.ballot
    · have prior := safe.holders b holder present
      have authority := same.trans prior.ballot
      clear same
      subst ballot
      let next := (Holder.submit holder ticket first batch).1
      have oldQueue : state.kernel.issued b = holder.issued := by
        rw [← prior.ballot]
        exact prior.publication.issued
      obtain ⟨_, evidence⟩ := holder_submit_refines (driver := ⟨state.kernel, holder⟩)
        prior.publication.toHolderEvidence prior.inheritedFits ticket first batch
      have nextQueue : (state.submit session actor b holder ticket first batch).kernel.issued b = next.issued := by
        change (submitKernel state.kernel holder next).issued b = next.issued
        rw [← prior.ballot, ← (submit_shape holder ticket first batch).ballot]
        exact evidence.issued
      have newIndex : holder.issued.length ≤ index := oldQueue ▸ fresh
      have grew : holder.issued.length < next.issued.length :=
        Nat.lt_of_le_of_lt newIndex (nextQueue ▸ fits)
      obtain ⟨opened, admitted, moving, suffix⟩ := holder_submit_growth holder ticket first batch unused grew
      obtain ⟨queue, attributed⟩ := impl_submit_attributes_records safe session actor b holder present
        ticket first batch opened admitted moving unused suffix
      rw [queue, List.getElem?_append_right newIndex, List.getElem?_map] at found
      have input : (batch.drop (Holder.head holder + 1 - first))[index - holder.issued.length]? = some payload := by
        cases item : (batch.drop (Holder.head holder + 1 - first))[index - holder.issued.length]? with
        | none => simp [item] at found
        | some value => simpa only [item, Option.map_some, Option.some.injEq, Entry.record.injEq] using found
      exact ⟨⟨session, actor, holder, ticket, first, batch, present, sealed, unused, admitted, newIndex,
        input, rfl, attributed⟩⟩
    · let next := (Holder.submit holder ticket first batch).1
      exact False.elim (unchanged ((issue_records_keeps_frame state.kernel holder.ballot
        (records (next.issued.drop holder.issued.length))).2.2.2 ballot same))
  all_goals
    apply False.elim (unchanged ?_)
    simp only [ImplState.observeContact, ImplState.sealContact, ImplState.sealReply,
      ImplState.renewInstallation, ImplState.recordSealEvent, ImplState.receiveInstallation,
      ImplState.expireInstallation, ImplState.holderRequest, ImplState.holderReply,
      ImplState.holderExpire, ImplState.admissionReply, ImplState.dispatchHolder, ImplState.holderDrive,
      ImplState.driveInstallation, Bool.false_eq_true, ite_false, queue_keeps_issued, drive_keeps_issued]

/-- A first End issue records the Writer call and the exact head it ended. -/
structure EndIssueAt (before after : ImplState Payload) (ballot : Ballot) (index : Nat) (size : Lsn) where
  session : Nat
  actor : Nat
  holder : Holder.State Payload
  ticket : Nat
  present : before.holders ballot = some holder
  unused : holder.waiting.lookup ticket = none
  writer : ballot.tenure = .writer
  atHead : size = Holder.head holder
  openStream : endSize (links holder.issued) = none
  endIndex : index = holder.issued.length
  issued : after.kernel = before.kernel.issue ballot (.link (.end_ ballot.epoch size))
  nextHolder : after.holders ballot = some (Holder.proposeEnd holder ticket size).1
  attributed : after.writers = .issue session actor ballot :: before.writers

omit [DecidableEq Payload] [PayloadSize Payload] in
theorem EndIssueAt.deliveries_unchanged {before after : ImplState Payload} {ballot : Ballot}
    {index : Nat} {size : Lsn} (issue : EndIssueAt before after ballot index size) :
    before.kernel.delivered = after.kernel.delivered :=
  (congrArg System.delivered issue.issued).symm

/-- Only a newly issued Writer End can add a terminal link after its seed. -/
theorem ImplNext.end_issue {g : Genesis} {state after : ImplState Payload}
    (safe : Inv g state) (edge : ImplNext g state after) {ballot : Ballot} {seed : List (Entry Payload)}
    (installed : after.kernel.seed ballot = some seed) {index : Nat} {size : Lsn}
    (own : seed.length ≤ index) (fresh : (state.kernel.issued ballot).length ≤ index)
    (found : (after.kernel.issued ballot)[index]? = some (.link (.end_ ballot.epoch size))) :
    Nonempty (EndIssueAt state after ballot index size) := by
  have fits := (List.getElem?_eq_some_iff.mp found).1
  have unchanged (same : after.kernel.issued ballot = state.kernel.issued ballot) : False :=
    Nat.not_lt_of_ge fresh (same ▸ fits)
  cases edge <;> try exact False.elim (unchanged rfl)
  case network event pending => cases event <;> exact False.elim (unchanged rfl)
  case election actor machine recovery _ _ _ _ _ =>
    exact False.elim (election_issues_only_seed state actor machine recovery ballot seed index installed own fresh fits)
  case issueMove => cases (new_link_at_issue _ _ _ _ _ _ fresh found).2.2
  case issueEnd session actor b holder present ticket requested unused changed discipline =>
    obtain ⟨same, position, exactLink⟩ := new_link_at_issue _ _ _ _ _ _ fresh found
    have prior := safe.holders b holder present
    have authority := same.trans prior.ballot
    clear same
    subst ballot
    have exactSize := (Link.end_.inj (Entry.link.inj exactLink)).2
    subst requested
    obtain ⟨writer, head, openStream, _⟩ := holder_end_changes holder ticket size changed
    have queue : state.kernel.issued holder.ballot = holder.issued := prior.publication.issued
    have indexAt : index = holder.issued.length := by
      rw [position, ← prior.ballot, queue]
    exact ⟨⟨session, actor, holder, ticket, present, unused, prior.ballot ▸ writer, head, openStream, indexAt,
      by simp [ImplState.issueLink, prior.ballot], by simp [ImplState.issueLink, System.replace],
      by simp [ImplState.issueLink, prior.ballot]⟩⟩
  case submit session actor b holder present sealed ticket first batch unused discipline =>
    let tail := records ((Holder.submit holder ticket first batch).1.issued.drop holder.issued.length)
    by_cases same : ballot = holder.ballot
    · subst ballot
      change ((issueRecords state.kernel holder.ballot tail).issued holder.ballot)[index]? =
        some (.link (.end_ holder.ballot.epoch size)) at found
      rw [issue_records_only_appends, List.getElem?_append_right fresh] at found
      obtain ⟨_, _, wrongKind⟩ := List.mem_map.mp (List.mem_of_getElem? found)
      cases wrongKind
    · exact False.elim (unchanged ((issue_records_keeps_frame state.kernel holder.ballot tail).2.2.2 ballot same))
  all_goals
    apply False.elim (unchanged ?_)
    simp only [ImplState.observeContact, ImplState.sealContact, ImplState.sealReply,
      ImplState.renewInstallation, ImplState.recordSealEvent, ImplState.receiveInstallation,
      ImplState.expireInstallation, ImplState.holderRequest, ImplState.holderReply,
      ImplState.holderExpire, ImplState.admissionReply, ImplState.dispatchHolder, ImplState.holderDrive,
      ImplState.driveInstallation, Bool.false_eq_true, ite_false, queue_keeps_issued, drive_keeps_issued]

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem queue_keeps_seeds (state : ImplState Payload) (packet : Option (TaggedRequest Payload)) :
    (state.queue packet).kernel.seed = state.kernel.seed := by
  cases packet <;> rfl

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem drive_keeps_seeds (state : HolderDriver Payload) (ctx : Ctx) (maxEntries : Nat) :
    (state.drive ctx maxEntries).kernel.seed = state.kernel.seed := by
  unfold HolderDriver.drive
  dsimp only
  split <;> rfl

/-- A seed is first issued by the active election, whose machine carries
the call's original ballot and guard. -/
structure SeedIssueAt (g : Genesis) (before after : ImplState Payload) (ballot : Ballot)
    (seed : List (Entry Payload)) where
  actor : Nat
  machine : Seal.State Payload
  recovery : Seal.Recovery Payload
  active : before.elections actor = some machine
  recovering : machine.phase = .recovering
  receipts : SealReceipts g before.kernel machine
  selected : Seal.recover machine = some recovery
  requested : machine.ballot = ballot
  inherited : recovery.seed = seed
  issued : after = before.elect actor machine recovery

omit [PayloadSize Payload] in
theorem SeedIssueAt.deliveries_unchanged {g : Genesis} {before after : ImplState Payload} {ballot : Ballot}
    {seed : List (Entry Payload)} (issue : SeedIssueAt g before after ballot seed) :
    before.kernel.delivered = after.kernel.delivered := by
  rw [issue.issued]
  rfl

/-- Resume, submission and network activity preserve previously issued
seeds. The first seed can only come from an actual election result. -/
theorem ImplNext.seed_issue {g : Genesis} {state after : ImplState Payload}
    (edge : ImplNext g state after) {ballot : Ballot} {seed : List (Entry Payload)}
    (fresh : state.kernel.seed ballot = none) (installed : after.kernel.seed ballot = some seed) :
    Nonempty (SeedIssueAt g state after ballot seed) := by
  have unchanged (same : after.kernel.seed ballot = state.kernel.seed ballot) : False := by
    simp [same, fresh] at installed
  cases edge <;> try exact False.elim (unchanged rfl)
  case network event pending => cases event <;> exact False.elim (unchanged rfl)
  case election actor machine recovery active recovering receipts selected _ =>
    by_cases same : ballot = machine.ballot
    · subst ballot
      have seedMatches : recovery.seed = seed := by
        simpa [ImplState.elect, ImplState.installElection, System.finishSeal, System.replace] using installed
      exact ⟨⟨actor, machine, recovery, active, recovering, receipts, selected, rfl, seedMatches, rfl⟩⟩
    · exact False.elim (unchanged (by
        simp [ImplState.elect, ImplState.installElection, System.finishSeal, System.replace, same]))
  case submit session actor b holder present sealed ticket first batch unused discipline =>
    let tail := records ((Holder.submit holder ticket first batch).1.issued.drop holder.issued.length)
    exact False.elim (unchanged (congrFun (issue_records_keeps_frame state.kernel holder.ballot tail).1 ballot))
  all_goals
    apply False.elim (unchanged ?_)
    simp only [ImplState.observeContact, ImplState.sealContact, ImplState.sealReply,
      ImplState.renewInstallation, ImplState.recordSealEvent, ImplState.receiveInstallation,
      ImplState.expireInstallation, ImplState.holderRequest, ImplState.holderReply,
      ImplState.holderExpire, ImplState.admissionReply, ImplState.dispatchHolder, ImplState.holderDrive,
      ImplState.driveInstallation, Bool.false_eq_true, ite_false, queue_keeps_seeds, drive_keeps_seeds]

/-- Every driver transition retains the earlier Writer events in order.
Restart, loss, and holder replacement preserve the same discipline history. -/
theorem ImplNext.writer_events_persist {g : Genesis} {state after : ImplState Payload}
    (next : ImplNext g state after) : state.writers <:+ after.writers := by
  cases next <;> try exact List.suffix_rfl
  case network event _ => cases event <;> exact List.suffix_rfl
  case beginSeal => simp only [ImplState.beginSeal, List.suffix_cons]
  case issueMove => simp only [ImplState.issueLink, List.suffix_cons]
  case issueEnd => simp only [ImplState.issueLink, List.suffix_cons]
  case submit =>
    simp only [ImplState.submit]
    split
    · exact List.suffix_cons _ _
    · exact List.suffix_rfl
  all_goals
    simp only [ImplState.observeContact, ImplState.sealContact, ImplState.sealReply,
      ImplState.renewInstallation, ImplState.recordSealEvent, ImplState.receiveInstallation,
      ImplState.expireInstallation, ImplState.holderRequest, ImplState.holderReply,
      ImplState.holderExpire, ImplState.admissionReply, ImplState.dispatchHolder,
      Bool.false_eq_true, ite_false, queue_keeps_writer_events, List.suffix_rfl]

private theorem ImplNext.delivery_frame {g : Genesis} {before after : ImplState Payload}
    (edge : ImplNext g before after) :
    (before.kernel.delivered = after.kernel.delivered ∧ after.transport.replies ⊆ before.transport.replies) ∨
    ∃ packet, after = before.networkStep (.deliver packet) := by
  have queuedDeliveries (state : ImplState Payload) (packet : Option (TaggedRequest Payload)) :
      (state.queue packet).kernel.delivered = state.kernel.delivered := by
    cases packet <;> rfl
  have queuedReplies (state : ImplState Payload) (packet : Option (TaggedRequest Payload)) :
      (state.queue packet).transport.replies = state.transport.replies := by
    cases packet <;> rfl
  have sent (transport : DriverTransport Payload) (packet : Option (TaggedRequest Payload)) :
      ((packet.map transport.send).getD transport).replies = transport.replies := by
    cases packet <;> rfl
  have spent (transport : DriverTransport Payload) (reply : TaggedReply Payload) :
      (transport.spend reply).replies ⊆ transport.replies := by
    intro other seen
    exact List.mem_of_mem_erase seen
  have driven (driver : HolderDriver Payload) (ctx : Ctx) (maxEntries : Nat) :
      (driver.drive ctx maxEntries).kernel.delivered = driver.kernel.delivered := by
    unfold HolderDriver.drive
    dsimp only
    split <;> rfl
  cases edge <;> try exact .inl ⟨rfl, List.Subset.refl _⟩
  case network event pending =>
    cases event with
    | deliver packet => exact .inr ⟨packet, rfl⟩
    | spend reply => exact .inl ⟨rfl, spent _ reply⟩
    | drop | duplicate | restart | lose | wipe => exact .inl ⟨rfl, List.Subset.refl _⟩
  case submit session actor ballot holder present sealed ticket first batch unused discipline =>
    exact .inl ⟨(issue_records_keeps_frame before.kernel holder.ballot
      (records ((Holder.submit holder ticket first batch).1.issued.drop holder.issued.length))).2.1.symm,
      List.Subset.refl _⟩
  all_goals
    apply Or.inl
    simp only [ImplState.observeContact, ImplState.observeReply, ImplState.sealContact, ImplState.sealReply,
      ImplState.renewInstallation, ImplState.recordSealEvent, ImplState.receiveInstallation,
      ImplState.expireInstallation, ImplState.receiveAccepted, ImplState.holderRequest, ImplState.holderReply,
      ImplState.holderExpire, ImplState.admissionReply, ImplState.dispatchHolder, ImplState.holderDrive,
      ImplState.driveInstallation, Bool.false_eq_true, eq_self, ite_false, ite_true, queuedDeliveries, queuedReplies, driven, sent,
      spent, List.Subset.refl, true_and]

private def observerSampleAt (state : ImplState Payload) (actor : Nat) (known : List Link)
    (keeper : KeeperId) : Option Observe.Sample :=
  (state.observers actor).bind fun reader =>
    if reader.known = known then Observe.samples reader keeper else none

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem new_sample_after_observe_advance {before after : ImplState Payload}
    {actor updated : Nat} {known : List Link} {keeper : KeeperId} {sample : Observe.Sample}
    (reader : Observe.State) (event : Observe.Event Payload)
    (active : before.observers updated = some reader)
    (changed : after.observers = System.replace before.observers updated (some (Observe.advance reader event).1))
    (absent : observerSampleAt before actor known keeper ≠ some sample)
    (present : observerSampleAt after actor known keeper = some sample) :
    actor = updated ∧ reader.known = known ∧ ∃ rpc idle, event = .reply rpc keeper (sample.onWire idle) := by
  by_cases sameActor : actor = updated
  · subst updated
    by_cases sameBasis : reader.known = known
    · have saved : Observe.samples (Observe.advance reader event).1 keeper = some sample := by
        simpa [observerSampleAt, changed, System.replace, Observe.advance_keeps_known, sameBasis] using present
      rcases Observe.advance_sample_origin reader event keeper sample saved with prior | reported
      · exact False.elim (absent (by simp [observerSampleAt, active, sameBasis, prior]))
      · exact ⟨rfl, sameBasis, reported⟩
    · simp [observerSampleAt, changed, System.replace, Observe.advance_keeps_known, sameBasis] at present
  · exact False.elim (absent (by simpa [observerSampleAt, changed, System.replace, sameActor] using present))

private theorem ImplNext.new_observer_sample {g : Genesis} {before after : ImplState Payload}
    (edge : ImplNext g before after) {actor : Nat} {known : List Link} {keeper : KeeperId} {sample : Observe.Sample}
    (absent : observerSampleAt before actor known keeper ≠ some sample)
    (present : observerSampleAt after actor known keeper = some sample) :
    ∃ (reply : TaggedReply Payload) (reader : Observe.State) (idle : Nat),
      reply ∈ before.transport.replies ∧ reply.tag.actor = actor ∧
      reply.delivery.message.context.keeper = keeper ∧ reply.delivery.answer = sample.onWire idle ∧
      before.observers actor = some reader ∧ reader.known = known ∧ after = before.observeReply actor reader reply := by
  have unmodified (same : after.observers = before.observers) : False := by
    apply absent
    simpa only [observerSampleAt, same] using present
  have queuing (state : ImplState Payload) (packet : Option (TaggedRequest Payload)) :
      (state.queue packet).observers = state.observers := by cases packet <;> rfl
  cases edge <;> try exact False.elim (unmodified rfl)
  case network event available => cases event <;> exact False.elim (unmodified rfl)
  case beginObserve updated basis mode retries vacant verified =>
    by_cases same : actor = updated
    · simp [observerSampleAt, ImplState.beginObserve, System.replace, same, Observe.start, Observe.samples] at present
    · exact False.elim (absent (by simpa [observerSampleAt, ImplState.beginObserve, System.replace, same] using present))
  case observeRelocate updated reader basis retries active locating verified =>
    by_cases same : actor = updated
    · simp [observerSampleAt, ImplState.relocateObserve, System.replace, same, Observe.restart_no_sample] at present
    · exact False.elim (absent (by simpa [observerSampleAt, ImplState.relocateObserve, System.replace, same] using present))
  case observeContact updated ctx reader active =>
    obtain ⟨_, _, _, _, impossible⟩ :=
      new_sample_after_observe_advance reader (.contact ctx.keeper) active rfl absent present
    contradiction
  case observeReply updated reader active reply received recipient =>
    let event := Observe.Event.reply reply.tag.ticket reply.delivery.message.context.keeper reply.delivery.answer
    obtain ⟨rfl, basis, _, idle, recorded⟩ :=
      new_sample_after_observe_advance reader event active rfl absent present
    have fields := Observe.Event.reply.inj recorded
    exact ⟨reply, reader, idle, received, recipient, fields.2.1, fields.2.2, active, basis, rfl⟩
  case observeEvaluate updated reader active =>
    obtain ⟨_, _, _, _, impossible⟩ :=
      new_sample_after_observe_advance reader .evaluate active rfl absent present
    contradiction
  case observeExpire updated reader active rpc keeper =>
    obtain ⟨_, _, _, _, impossible⟩ :=
      new_sample_after_observe_advance reader (.expired rpc keeper) active rfl absent present
    contradiction
  case observeExhaust updated reader active =>
    obtain ⟨_, _, _, _, impossible⟩ :=
      new_sample_after_observe_advance reader .exhaust active rfl absent present
    contradiction
  all_goals
    apply False.elim (unmodified ?_)
    simp only [ImplState.sealContact, ImplState.sealReply, ImplState.renewInstallation, ImplState.recordSealEvent,
      ImplState.receiveInstallation, ImplState.expireInstallation, ImplState.holderRequest,
      ImplState.holderReply, ImplState.holderExpire, ImplState.admissionReply, ImplState.dispatchHolder, Bool.false_eq_true, eq_self, ite_false, queuing]

inductive ImplReachable (g : Genesis) : ImplState Payload → Prop
  | initial (formed : g.WellFormed) : ImplReachable g ImplState.initial
  | next {state after} : ImplReachable g state → ImplNext g state after → ImplReachable g after

theorem ImplReachable.inv {g : Genesis} {state : ImplState Payload}
    (prior : ImplReachable g state) : Inv g state := by
  induction prior with
  | initial formed => exact impl_initial_inv formed
  | next _ next safe => exact (impl_refines safe next).1

theorem impl_laws {g : Genesis} {state : ImplState Payload}
    (execution : ImplReachable g state) : Reachable g (abs state) :=
  execution.inv.reachable

/-- Every sample in a reachable observer's slot belongs to that round's
contacts, including after Locate and retry. -/
theorem ImplReachable.observer_slots_contacted {g : Genesis} {final : ImplState Payload}
    (reached : ImplReachable g final) :
    ∀ actor reader, final.observers actor = some reader → Observe.SlotsContacted reader := by
  induction reached with
  | initial _ =>
    intro actor reader active
    contradiction
  | @next before after _ edge prior =>
    have unchanged (same : after.observers = before.observers) :
        ∀ actor reader, after.observers actor = some reader → Observe.SlotsContacted reader := by
      intro actor reader active
      rw [same] at active
      exact prior actor reader active
    have update (actor : Nat) (reader : Observe.State) (ready : Observe.SlotsContacted reader)
        (written : after.observers = System.replace before.observers actor (some reader)) :
        ∀ source sample, after.observers source = some sample → Observe.SlotsContacted sample := by
      intro source sample linked
      rw [written, System.replace] at linked
      by_cases same : source = actor
      · have exactReader : reader = sample := Option.some.inj (by simpa only [ite_eq_left same] using linked)
        exact exactReader ▸ ready
      · exact prior source sample (by simpa only [ite_eq_right same] using linked)
    have queuing (state : ImplState Payload) (packet : Option (TaggedRequest Payload)) :
        (state.queue packet).observers = state.observers := by cases packet <;> rfl
    cases edge <;> try exact unchanged rfl
    case network event available => cases event <;> exact unchanged rfl
    case beginObserve actor known mode retries vacant verified =>
      exact update actor _ (Observe.start_slots_contacted g known mode retries) rfl
    case observeRelocate actor reader known retries active locating verified =>
      exact update actor _ (Observe.restart_slots_contacted reader known retries) rfl
    case observeContact actor ctx reader active =>
      exact update actor _ (Observe.advance_preserves_slot_contacts reader
        (.contact ctx.keeper : Observe.Event Payload) (prior actor reader active)) rfl
    case observeReply actor reader active reply received recipient =>
      exact update actor _ (Observe.advance_preserves_slot_contacts reader
        (.reply reply.tag.ticket reply.delivery.message.context.keeper reply.delivery.answer) (prior actor reader active)) rfl
    case observeEvaluate actor reader active =>
      exact update actor _ (Observe.advance_preserves_slot_contacts reader
        (.evaluate : Observe.Event Payload) (prior actor reader active)) rfl
    case observeExpire actor reader active rpc keeper =>
      exact update actor _ (Observe.advance_preserves_slot_contacts reader
        (.expired rpc keeper : Observe.Event Payload) (prior actor reader active)) rfl
    case observeExhaust actor reader active =>
      exact update actor _ (Observe.advance_preserves_slot_contacts reader
        (.exhaust : Observe.Event Payload) (prior actor reader active)) rfl
    all_goals
      apply unchanged
      simp only [ImplState.sealContact, ImplState.sealReply, ImplState.renewInstallation, ImplState.recordSealEvent,
        ImplState.receiveInstallation, ImplState.expireInstallation, ImplState.holderRequest,
        ImplState.holderReply, ImplState.holderExpire, ImplState.admissionReply, ImplState.dispatchHolder,
        Bool.false_eq_true, eq_self, ite_false, queuing]

/-- Event positions are driver sequence numbers. They order invocation,
delivery, and return even when wall-clock readings coincide. -/
structure DriverTimeline (g : Genesis) (Payload : Type) [DecidableEq Payload] [PayloadSize Payload] where
  stop : Nat
  state : Nat → ImplState Payload
  formed : g.WellFormed
  initial : state 0 = ImplState.initial
  advance : ∀ position < stop, ImplNext g (state position) (state (position + 1))

/-- The transition evidence of a reachable state supplies a finite timeline,
including the last transition that reached that state. -/
theorem ImplReachable.timeline {g : Genesis} {final : ImplState Payload}
    (reached : ImplReachable g final) :
    ∃ timeline : DriverTimeline g Payload, timeline.state timeline.stop = final := by
  induction reached with
  | initial formed =>
    refine ⟨⟨0, fun _ => ImplState.initial, formed, rfl, ?_⟩, rfl⟩
    intro position impossible
    exact (Nat.not_lt_zero position impossible).elim
  | @next state after _ step prior =>
    obtain ⟨timeline, last⟩ := prior
    let states position := if position ≤ timeline.stop then timeline.state position else after
    have initial : states 0 = ImplState.initial := by
      simpa only [states, ite_eq_left (Nat.zero_le timeline.stop)] using timeline.initial
    refine ⟨⟨timeline.stop + 1, states, timeline.formed, initial, ?_⟩, ?_⟩
    · intro position inside
      by_cases previous : position < timeline.stop
      · simpa only [states, ite_eq_left (Nat.le_of_lt previous), ite_eq_left (Nat.succ_le_of_lt previous)] using timeline.advance position previous
      · have atEnd : position = timeline.stop := by omega
        subst position
        simpa only [states, ite_eq_left (Nat.le_refl _), ite_eq_right (Nat.not_succ_le_self _), last] using step
    · exact ite_eq_right (Nat.not_succ_le_self timeline.stop)

theorem DriverTimeline.reached {g : Genesis} (timeline : DriverTimeline g Payload)
    {position : Nat} (inside : position ≤ timeline.stop) : ImplReachable g (timeline.state position) := by
  induction position with
  | zero =>
      rw [timeline.initial]
      exact .initial timeline.formed
  | succ previous earlier =>
      exact .next (earlier (by omega)) (timeline.advance previous (by omega))

theorem DriverTimeline.between {g : Genesis} (timeline : DriverTimeline g Payload)
    {first last : Nat} (ordered : first ≤ last) (bounded : last ≤ timeline.stop) :
    Steps g (abs (timeline.state first)) (abs (timeline.state last)) := by
  induction last with
  | zero =>
      have start : first = 0 := by omega
      subst first
      exact .refl _
  | succ point prior =>
      by_cases same : first = point + 1
      · subst first
        exact .refl _
      · have reached := (timeline.reached (position := point) (by omega)).inv
        exact (prior (by omega) (by omega)).append ((impl_refines reached (timeline.advance point (by omega))).2)

private theorem DriverTimeline.first_issue_at_index {g : Genesis} (timeline : DriverTimeline g Payload)
    {horizon : Nat} (bounded : horizon ≤ timeline.stop) {ballot : Ballot} {seed : List (Entry Payload)}
    (installed : (timeline.state horizon).kernel.seed ballot = some seed) {index : Nat} {entry : Entry Payload}
    (found : ((timeline.state horizon).kernel.issued ballot)[index]? = some entry) :
    ∃ position < horizon, (timeline.state (position + 1)).kernel.seed ballot = some seed ∧
      ((timeline.state position).kernel.issued ballot).length ≤ index ∧
      ((timeline.state (position + 1)).kernel.issued ballot)[index]? = some entry := by
  induction horizon with
  | zero => simp [timeline.initial, ImplState.initial, System.initial] at found
  | succ previous earlier =>
      have previousBound := Nat.le_trans (Nat.le_succ previous) bounded
      have safe := (timeline.reached previousBound).inv
      have steps := timeline.between (Nat.le_succ previous) bounded
      by_cases existsAlready : index < ((timeline.state previous).kernel.issued ballot).length
      · have retained := steps.issued_extends safe.reachable ballot
        obtain ⟨_, exactEntry⟩ := List.getElem?_eq_some_iff.mp found
        have earlierEntry : ((timeline.state previous).kernel.issued ballot)[index]? = some entry :=
          List.getElem?_eq_some_iff.mpr ⟨existsAlready, (retained.getElem existsAlready).trans exactEntry⟩
        cases earlierSeed : (timeline.state previous).kernel.seed ballot with
        | none =>
            have empty := issued_only_after_seal safe.reachable ballot earlierSeed
            change (timeline.state previous).kernel.issued ballot = [] at empty
            simp [empty] at existsAlready
        | some previousSeed =>
            have sameSeed := Option.some.inj ((steps.seed_stable earlierSeed).symm.trans installed)
            obtain ⟨position, inside, origin⟩ := earlier previousBound (sameSeed ▸ earlierSeed) earlierEntry
            exact ⟨position, Nat.lt_trans inside (Nat.lt_succ_self _), origin⟩
      · exact ⟨previous, Nat.lt_succ_self _, installed, Nat.le_of_not_gt existsAlready, found⟩

/-- A record in the ballot's own suffix has an attributed Append at the
first event where its entry index exists in the issue queue. -/
theorem DriverTimeline.record_issue {g : Genesis} (timeline : DriverTimeline g Payload)
    {horizon : Nat} (bounded : horizon ≤ timeline.stop) {ballot : Ballot} {seed : List (Entry Payload)}
    (installed : (timeline.state horizon).kernel.seed ballot = some seed) {index : Nat} {payload : Payload}
    (own : seed.length ≤ index)
    (found : ((timeline.state horizon).kernel.issued ballot)[index]? = some (.record payload)) :
    ∃ position < horizon, Nonempty (AppendIssueAt (timeline.state position) (timeline.state (position + 1))
      ballot index payload) := by
  obtain ⟨position, inside, chosen, fresh, added⟩ := timeline.first_issue_at_index bounded installed found
  have point := Nat.lt_of_lt_of_le inside bounded
  exact ⟨position, inside, (timeline.advance position point).record_issue
    (timeline.reached (Nat.le_of_lt point)).inv chosen own fresh added⟩

/-- The terminal link in an issuer's own suffix identifies an End event
that changes the queue, with its original ticket and head. -/
theorem DriverTimeline.end_issue {g : Genesis} (timeline : DriverTimeline g Payload)
    {horizon : Nat} (bounded : horizon ≤ timeline.stop) {ballot : Ballot} {seed : List (Entry Payload)}
    (installed : (timeline.state horizon).kernel.seed ballot = some seed) {index : Nat} {size : Lsn}
    (own : seed.length ≤ index)
    (found : ((timeline.state horizon).kernel.issued ballot)[index]? = some (.link (.end_ ballot.epoch size))) :
    ∃ position < horizon, Nonempty (EndIssueAt (timeline.state position) (timeline.state (position + 1))
      ballot index size) := by
  obtain ⟨position, inside, chosen, fresh, added⟩ := timeline.first_issue_at_index bounded installed found
  have point := Nat.lt_of_lt_of_le inside bounded
  exact ⟨position, inside, (timeline.advance position point).end_issue
    (timeline.reached (Nat.le_of_lt point)).inv chosen own fresh added⟩

/-- The first issuance of a ballot's seed identifies its active Seal
machine, before any installation retry can use that seed. -/
theorem DriverTimeline.seed_issue {g : Genesis} (timeline : DriverTimeline g Payload)
    {horizon : Nat} (bounded : horizon ≤ timeline.stop) {ballot : Ballot} {seed : List (Entry Payload)}
    (installed : (timeline.state horizon).kernel.seed ballot = some seed) :
    ∃ position < horizon, Nonempty (SeedIssueAt g (timeline.state position) (timeline.state (position + 1))
      ballot seed) := by
  induction horizon with
  | zero => simp [timeline.initial, ImplState.initial, System.initial] at installed
  | succ previous earlier =>
      have previousBound := Nat.le_trans (Nat.le_succ previous) bounded
      have steps := timeline.between (Nat.le_succ previous) bounded
      cases earlierSeed : (timeline.state previous).kernel.seed ballot with
      | none => exact ⟨previous, Nat.lt_succ_self _,
          (timeline.advance previous (by omega)).seed_issue earlierSeed installed⟩
      | some previousSeed =>
          have sameSeed := Option.some.inj ((steps.seed_stable earlierSeed).symm.trans installed)
          obtain ⟨position, inside, origin⟩ := earlier previousBound (sameSeed ▸ earlierSeed)
          exact ⟨position, Nat.lt_trans inside (Nat.lt_succ_self _), origin⟩

/-- Writer identity and issuer evidence is comparable across the whole
execution, including calls issued before a restart. -/
theorem DriverTimeline.writer_events_persist {g : Genesis} (timeline : DriverTimeline g Payload)
    {first last : Nat} (ordered : first ≤ last) (bounded : last ≤ timeline.stop) :
    (timeline.state first).writers <:+ (timeline.state last).writers := by
  induction last with
  | zero =>
      have start : first = 0 := by omega
      subst first
      exact List.suffix_rfl
  | succ point prior =>
      by_cases same : first = point + 1
      · subst first
        exact List.suffix_rfl
      · exact (prior (by omega) (by omega)).trans (timeline.advance point (by omega)).writer_events_persist

noncomputable def DriverTimeline.tipAt {g : Genesis} (timeline : DriverTimeline g Payload)
    (position : Nat) (bounded : position ≤ timeline.stop) : List (Entry Payload) :=
  committedTip (impl_laws (timeline.reached bounded))

theorem DriverTimeline.tip_grows {g : Genesis} (timeline : DriverTimeline g Payload)
    {first last : Nat} (ordered : first ≤ last) (bounded : last ≤ timeline.stop) :
    timeline.tipAt first (Nat.le_trans ordered bounded) <+: timeline.tipAt last bounded :=
  committed_tip_grows (impl_laws (timeline.reached (Nat.le_trans ordered bounded)))
    (impl_laws (timeline.reached bounded)) (timeline.between ordered bounded)

theorem DriverTimeline.initial_tip {g : Genesis} (timeline : DriverTimeline g Payload) :
    timeline.tipAt 0 (Nat.zero_le _) = [] := by
  have committed := (committed_tip_spec (impl_laws (timeline.reached (Nat.zero_le timeline.stop)))).1
  change Committed g (abs (timeline.state 0)) (timeline.tipAt 0 (Nat.zero_le _)) at committed
  have initial : abs (timeline.state 0) = System.initial := congrArg abs timeline.initial
  exact initial_committed_empty (initial ▸ committed)

/-- Each final entry has an event that first adds it to the committed tip. -/
theorem DriverTimeline.first_commit {g : Genesis} (timeline : DriverTimeline g Payload)
    {index last : Nat} (bounded : last ≤ timeline.stop) (present : index < (timeline.tipAt last bounded).length) :
    ∃ (position : Nat) (inside : position < last),
      (timeline.tipAt position (Nat.le_trans (Nat.le_of_lt inside) bounded)).length ≤ index ∧
      index < (timeline.tipAt (position + 1) (Nat.le_trans inside bounded)).length := by
  induction last with
  | zero =>
    rw [timeline.initial_tip] at present
    exact False.elim (Nat.not_lt_zero _ present)
  | succ previous earlier =>
    have previousBound := Nat.le_trans (Nat.le_succ previous) bounded
    by_cases already : index < (timeline.tipAt previous previousBound).length
    · obtain ⟨position, inside, before, after⟩ := earlier previousBound already
      exact ⟨position, Nat.lt_trans inside (Nat.lt_succ_self _), before, after⟩
    · exact ⟨previous, Nat.lt_succ_self _, Nat.le_of_not_gt already, present⟩

theorem DriverTimeline.first_commit_unique {g : Genesis} (timeline : DriverTimeline g Payload)
    {index first second : Nat} (firstInside : first < timeline.stop) (secondInside : second < timeline.stop)
    (firstAbsent : (timeline.tipAt first (Nat.le_of_lt firstInside)).length ≤ index)
    (firstPresent : index < (timeline.tipAt (first + 1) firstInside).length)
    (secondAbsent : (timeline.tipAt second (Nat.le_of_lt secondInside)).length ≤ index)
    (secondPresent : index < (timeline.tipAt (second + 1) secondInside).length) : first = second := by
  rcases Nat.lt_trichotomy first second with earlier | same | later
  · have retained := (timeline.tip_grows (Nat.succ_le_of_lt earlier) (Nat.le_of_lt secondInside)).length_le
    exact False.elim (Nat.not_lt_of_ge (Nat.le_trans retained secondAbsent) firstPresent)
  · exact same
  · have retained := (timeline.tip_grows (Nat.succ_le_of_lt later) (Nat.le_of_lt firstInside)).length_le
    exact False.elim (Nat.not_lt_of_ge (Nat.le_trans retained firstAbsent) secondPresent)

/-- Committed indices are in event order, with an ordinal when one delivery
chooses more than one entry. -/
theorem DriverTimeline.first_commits_ordered {g : Genesis} (timeline : DriverTimeline g Payload)
    {leftIndex rightIndex first second : Nat} (indices : leftIndex < rightIndex)
    (firstInside : first < timeline.stop) (secondInside : second < timeline.stop)
    (firstAbsent : (timeline.tipAt first (Nat.le_of_lt firstInside)).length ≤ leftIndex)
    (secondPresent : rightIndex < (timeline.tipAt (second + 1) secondInside).length) :
    first < second ∨ (first = second ∧
      leftIndex - (timeline.tipAt first (Nat.le_of_lt firstInside)).length <
        rightIndex - (timeline.tipAt second (Nat.le_of_lt secondInside)).length) := by
  rcases Nat.lt_trichotomy first second with earlier | rfl | later
  · exact Or.inl earlier
  · exact Or.inr ⟨rfl, Nat.sub_lt_sub_right firstAbsent indices⟩
  · have retained : (timeline.tipAt (second + 1) secondInside).length ≤
        (timeline.tipAt first (Nat.le_of_lt firstInside)).length :=
      (timeline.tip_grows (Nat.succ_le_of_lt later) (Nat.le_of_lt firstInside)).length_le
    exact False.elim (Nat.not_lt_of_ge (Nat.le_trans retained (Nat.le_trans firstAbsent (Nat.le_of_lt indices))) secondPresent)

theorem DriverTimeline.first_commit_has_new_delivery {g : Genesis} (timeline : DriverTimeline g Payload)
    {position index : Nat} (inside : position < timeline.stop)
    (absent : (timeline.tipAt position (Nat.le_of_lt inside)).length ≤ index)
    (present : index < (timeline.tipAt (position + 1) inside).length) :
    (abs (timeline.state position)).delivered ≠ (abs (timeline.state (position + 1))).delivered := by
  intro same
  have equal := committed_tip_of_same_deliveries
    (impl_laws (timeline.reached (Nat.le_of_lt inside))) (impl_laws (timeline.reached inside)) same
  change timeline.tipAt position (Nat.le_of_lt inside) = timeline.tipAt (position + 1) inside at equal
  rw [← equal] at present
  exact Nat.not_lt_of_ge absent present

private theorem DriverTimeline.issued_before_new_delivery {g : Genesis} (timeline : DriverTimeline g Payload)
    {issuedAt deliveredAt : Nat} (beforeNext : issuedAt < deliveredAt + 1)
    (delivered : (timeline.state deliveredAt).kernel.delivered ≠ (timeline.state (deliveredAt + 1)).kernel.delivered)
    (unchanged : (timeline.state issuedAt).kernel.delivered = (timeline.state (issuedAt + 1)).kernel.delivered) :
    issuedAt < deliveredAt := by
  by_cases earlier : issuedAt < deliveredAt
  · exact earlier
  · have same := Nat.le_antisymm (Nat.le_of_lt_succ beforeNext) (Nat.le_of_not_gt earlier)
    exact False.elim (delivered (same ▸ unchanged))

/-- Entering a new committed index in the driver requires an atomic keeper
acceptance on that event's projected execution. -/
theorem DriverTimeline.first_commit_receipt {g : Genesis} (timeline : DriverTimeline g Payload)
    {position index : Nat} (inside : position < timeline.stop)
    (absent : (timeline.tipAt position (Nat.le_of_lt inside)).length ≤ index)
    (present : index < (timeline.tipAt (position + 1) inside).length) :
    let history := (timeline.tipAt (position + 1) inside).take (index + 1)
    ∃ (before : System Payload) (message : Message Payload) (ballot : Ballot) (log prefixCut : List (Entry Payload)),
      Steps g (abs (timeline.state position)) before ∧ ¬ Committed g before history ∧ message ∈ before.net ∧
      Committed g (before.deliver message) history ∧ Steps g (before.deliver message) (abs (timeline.state (position + 1))) ∧
      prefixCut <+: history ∧ 0 < prefixCut.length ∧ prefixCut <+: log ∧
      DeliveryVoteAt (Delivery.step message (before.images message.context.keeper)) message.context.keeper ballot log := by
  let history := (timeline.tipAt (position + 1) inside).take (index + 1)
  have current := impl_laws (timeline.reached (Nat.le_of_lt inside))
  have next := impl_laws (timeline.reached inside)
  have length : history.length = index + 1 := by
    simp [history, Nat.min_eq_left (Nat.succ_le_of_lt present)]
  have fresh : ¬ Committed g (abs (timeline.state position)) history := by
    intro existing
    have covered := ((committed_tip_spec current).2 _ existing).length_le
    change history.length ≤ (timeline.tipAt position (Nat.le_of_lt inside)).length at covered
    omega
  have newCut : Committed g (abs (timeline.state (position + 1))) history :=
    (committed_tip_spec next).1.prefix (List.take_prefix _ _)
  exact (timeline.between (Nat.le_succ position) inside).first_commit_vote fresh newCut

/-- Ordinals identify prefixes when one delivered event chooses several
entries. Each available cut is already committed after that event. -/
noncomputable def DriverTimeline.eventCut {g : Genesis} (timeline : DriverTimeline g Payload)
    (position ordinal : Nat) (inside : position < timeline.stop) : List (Entry Payload) :=
  (timeline.tipAt (position + 1) inside).take
    ((timeline.tipAt position (Nat.le_of_lt inside)).length + ordinal)

theorem DriverTimeline.event_cut_committed {g : Genesis} (timeline : DriverTimeline g Payload)
    (position ordinal : Nat) (inside : position < timeline.stop) :
    Committed g (abs (timeline.state (position + 1))) (timeline.eventCut position ordinal inside) := by
  have reached := impl_laws (timeline.reached (position := position + 1) inside)
  exact (committed_tip_spec reached).1.prefix (List.take_prefix _ _)

/-- Consecutive ordinals inside a delivery's new suffix differ by exactly
one entry, even when the delivery chooses a batch. -/
theorem DriverTimeline.event_cut_step {g : Genesis} (timeline : DriverTimeline g Payload)
    (position ordinal : Nat) (inside : position < timeline.stop)
    (newEntry : (timeline.tipAt position (Nat.le_of_lt inside)).length + ordinal <
      (timeline.tipAt (position + 1) inside).length) :
    timeline.eventCut position (ordinal + 1) inside = timeline.eventCut position ordinal inside ++
      [(timeline.tipAt (position + 1) inside)[(timeline.tipAt position (Nat.le_of_lt inside)).length + ordinal]] := by
  unfold eventCut
  rw [← Nat.add_assoc]
  exact List.take_succ_eq_append_getElem newEntry

/-- A record that first commits at this ordinal has an exact Append issue
at an earlier driver event, including when another ballot adopts the record. -/
theorem DriverTimeline.committed_record_issue {g : Genesis} (timeline : DriverTimeline g Payload)
    {position ordinal : Nat} (inside : position < timeline.stop)
    (newEntry : (timeline.tipAt position (Nat.le_of_lt inside)).length + ordinal <
      (timeline.tipAt (position + 1) inside).length)
    {basis : List (Entry Payload)} {payload : Payload}
    (record : timeline.eventCut position (ordinal + 1) inside = basis ++ [.record payload]) :
    ∃ (ballot : Ballot) (issuedAt : Nat), issuedAt < position ∧ (latestSeal basis).any (Link.isSeal ballot) = true ∧
      Nonempty (AppendIssueAt (timeline.state issuedAt) (timeline.state (issuedAt + 1))
        ballot basis.length payload) := by
  have reached := impl_laws (timeline.reached (position := position + 1) inside)
  have committed := timeline.event_cut_committed position (ordinal + 1) inside
  rw [record] at committed
  obtain ⟨chosenBy, chosen⟩ := committed
  obtain ⟨owner, seed, installed, prior, issued, _⟩ := committed_record_issuer reached basis payload chosen
  have basisIssued := (List.prefix_append basis [.record payload]).trans issued
  obtain ⟨_, latest⟩ := latest_seal_of_seeded_prefix reached installed prior basisIssued
  have owned : (latestSeal basis).any (Link.isSeal owner) = true := by
    rw [latest]
    simp [ownSeal, Link.isSeal]
  have atBasis : (basis ++ [.record payload])[basis.length]? = some (.record payload) := by
    rw [List.getElem?_append_right (Nat.le_refl _)]
    simp
  obtain ⟨inCut, exactRecord⟩ := List.getElem?_eq_some_iff.mp atBasis
  have found : ((timeline.state (position + 1)).kernel.issued owner)[basis.length]? = some (.record payload) :=
    List.getElem?_eq_some_iff.mpr ⟨Nat.lt_of_lt_of_le inCut issued.length_le,
      (issued.getElem inCut).symm.trans exactRecord⟩
  obtain ⟨issuedAt, beforeNext, ⟨origin⟩⟩ := timeline.record_issue inside installed prior.length_le found
  have delivered := timeline.first_commit_has_new_delivery inside (Nat.le_add_right _ ordinal) newEntry
  have earlier := timeline.issued_before_new_delivery beforeNext delivered origin.deliveries_unchanged
  exact ⟨owner, issuedAt, earlier, owned, ⟨origin⟩⟩

/-- A first committed End has an earlier Writer End issue, including
when a later ballot adopts the terminal cut. -/
theorem DriverTimeline.committed_end_issue {g : Genesis} (timeline : DriverTimeline g Payload)
    {position ordinal : Nat} (inside : position < timeline.stop)
    (newEntry : (timeline.tipAt position (Nat.le_of_lt inside)).length + ordinal <
      (timeline.tipAt (position + 1) inside).length)
    {basis : List (Entry Payload)} {epoch : Nat} {size : Lsn}
    (ending : timeline.eventCut position (ordinal + 1) inside = basis ++ [.link (.end_ epoch size)]) :
    ∃ (ballot : Ballot) (issuedAt : Nat), issuedAt < position ∧ ballot.epoch = epoch ∧
      Nonempty (EndIssueAt (timeline.state issuedAt) (timeline.state (issuedAt + 1)) ballot basis.length size) := by
  have reached := impl_laws (timeline.reached (position := position + 1) inside)
  have committed := timeline.event_cut_committed position (ordinal + 1) inside
  rw [ending] at committed
  obtain ⟨_, chosen⟩ := committed
  obtain ⟨owner, seed, installed, prior, issued, ownerEpoch⟩ := committed_end_issuer reached basis epoch size chosen
  have atBasis : (basis ++ [.link (.end_ epoch size)])[basis.length]? = some (.link (.end_ epoch size)) := by
    rw [List.getElem?_append_right (Nat.le_refl _)]
    simp
  obtain ⟨inCut, exactEnd⟩ := List.getElem?_eq_some_iff.mp atBasis
  have found : ((timeline.state (position + 1)).kernel.issued owner)[basis.length]? =
      some (.link (.end_ owner.epoch size)) := by
    rw [ownerEpoch]
    exact List.getElem?_eq_some_iff.mpr ⟨Nat.lt_of_lt_of_le inCut issued.length_le,
      (issued.getElem inCut).symm.trans exactEnd⟩
  obtain ⟨issuedAt, beforeNext, ⟨origin⟩⟩ := timeline.end_issue inside installed prior.length_le found
  have delivered := timeline.first_commit_has_new_delivery inside (Nat.le_add_right _ ordinal) newEntry
  have earlier := timeline.issued_before_new_delivery beforeNext delivered origin.deliveries_unchanged
  exact ⟨owner, issuedAt, earlier, ownerEpoch, ⟨origin⟩⟩

/-- The original Seal machine issued the exact committed prefix ending in
its Seal link, even when a later election completes publication. -/
theorem DriverTimeline.committed_seal_issue {g : Genesis} (timeline : DriverTimeline g Payload)
    {position ordinal : Nat} (inside : position < timeline.stop)
    (newEntry : (timeline.tipAt position (Nat.le_of_lt inside)).length + ordinal <
      (timeline.tipAt (position + 1) inside).length)
    {basis : List (Entry Payload)} {epoch size proposal : Nat} {tenure : Tenure}
    (sealed : timeline.eventCut position (ordinal + 1) inside = basis ++ [.link (.seal epoch size proposal tenure)]) :
    ∃ (ballot : Ballot) (issuedAt : Nat), issuedAt < position ∧
      Link.seal epoch size proposal tenure = ownSeal ballot basis ∧
      Nonempty (SeedIssueAt g (timeline.state issuedAt) (timeline.state (issuedAt + 1)) ballot
        (basis ++ [.link (.seal epoch size proposal tenure)])) := by
  have reached := impl_laws (timeline.reached (position := position + 1) inside)
  have committed := timeline.event_cut_committed position (ordinal + 1) inside
  rw [sealed] at committed
  obtain ⟨owner, installed, marker⟩ := committed_seal_cut_is_seed reached basis epoch size proposal tenure committed
  obtain ⟨issuedAt, beforeNext, ⟨origin⟩⟩ := timeline.seed_issue inside installed
  have delivered := timeline.first_commit_has_new_delivery inside (Nat.le_add_right _ ordinal) newEntry
  have earlier := timeline.issued_before_new_delivery beforeNext delivered origin.deliveries_unchanged
  exact ⟨owner, issuedAt, earlier, marker, ⟨origin⟩⟩

def DriverTimeline.keeperCut {g : Genesis} (timeline : DriverTimeline g Payload)
    (keeper : KeeperId) (time : Nat) : List (Entry Payload) :=
  match (abs (timeline.state (min time timeline.stop))).images keeper with
  | .live image => Keeper.committedLog image
  | _ => []

/-- The attestation interface uses the same durable history after every
prefix of the driver execution. Durability supplies the leaf hypothesis. -/
noncomputable def DriverTimeline.attestationInterface {g : Genesis} {Digest : Type}
    (timeline : DriverTimeline g Payload) (leaf : Payload → Digest)
    (leafAt : KeeperId → Nat → Lsn → Option Digest)
    (leaves : ∀ keeper time lsn payload, 0 < lsn →
      (records (timeline.keeperCut keeper time))[lsn - 1]? = some payload →
      leafAt keeper time lsn = some (leaf payload)) : Interface Payload Digest where
  genesis := g
  leaf := leaf
  history := fun time => timeline.tipAt (min time timeline.stop) (Nat.min_le_right _ _)
  keeperCut := timeline.keeperCut
  leafAt := leafAt
  grows := by
    intro earlier later ordered
    apply timeline.tip_grows
    exact Nat.le_min.mpr ⟨Nat.le_trans (Nat.min_le_left _ _) ordered, Nat.min_le_right _ _⟩
  keeperCutPrefix := by
    intro keeper time
    let position := min time timeline.stop
    let kernel := abs (timeline.state position)
    have reached : Reachable g kernel := impl_laws (timeline.reached (Nat.min_le_right time timeline.stop))
    change (match kernel.images keeper with
      | .live image => Keeper.committedLog image
      | _ => []) <+: committedTip reached
    split
    · rename_i image live
      exact (committed_tip_spec reached).2 _ (keeper_cut_committed (member := ⟨keeper, 0⟩) reached live)
    · exact List.nil_prefix
  leavesDurable := leaves

/-- Each selected Observe sample retains the driver's matching delivered wire
reply and its delivery position, within the call's invocation and return. -/
def DriverTimeline.ReadMatches {g : Genesis} (timeline : DriverTimeline g Payload)
    (invocation response : Nat) (reader : Observe.State) : Prop :=
  ∀ keeper sample, Observe.samples reader keeper = some sample →
    keeper ∈ reader.contacted ∧ ∃ (position : Nat) (d : Delivery Payload),
      invocation ≤ position ∧ position < response ∧ d.message.context.keeper = keeper ∧
      (∃ caller, d.message.request = .observe caller reader.known.length) ∧
      d = Delivery.step d.message ((abs (timeline.state position)).images keeper) ∧
      abs (timeline.state (position + 1)) = (abs (timeline.state position)).deliver d.message ∧
      d.answer = sample.onWire d.message.context.idleMs

theorem DriverTimeline.read_at {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response : Nat} {reader : Observe.State}
    (matched : timeline.ReadMatches invocation response reader) {keeper : KeeperId} {sample : Observe.Sample}
    (recorded : Observe.samples reader keeper = some sample) :
    keeper ∈ reader.contacted ∧ ∃ (position : Nat) (image : Sigma Payload),
      invocation ≤ position ∧ position < response ∧ (abs (timeline.state position)).images keeper = .live image ∧
      sample = observeSnapshot image reader.known.length := by
  obtain ⟨contacted, position, d, invoked, responded, _, ⟨caller, sent⟩, delivered, _, answer⟩ :=
    matched keeper sample recorded
  have received : (Keeper.step ((abs (timeline.state position)).images keeper)
      d.message.request d.message.context).2.1 = sample.onWire d.message.context.idleMs := by
    change (Delivery.step d.message ((abs (timeline.state position)).images keeper)).answer = _
    rw [← delivered]
    exact answer
  rw [sent] at received
  obtain ⟨image, live, snapshot⟩ := atomic_observe_sample _ caller reader.known.length _ sample received
  exact ⟨contacted, position, image, invoked, responded, live, snapshot⟩

theorem DriverTimeline.observe_window {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response : Nat} (bounded : response ≤ timeline.stop) {reader : Observe.State}
    (matched : timeline.ReadMatches invocation response reader) :
    ObservationWindow g (abs (timeline.state invocation)) (abs (timeline.state response)) reader := by
  intro keeper sample recorded
  obtain ⟨contacted, position, image, invoked, responded, live, snapshot⟩ := timeline.read_at matched recorded
  refine ⟨contacted, abs (timeline.state position), image, ?_, ?_, live, snapshot⟩
  · exact timeline.between invoked (Nat.le_trans (Nat.le_of_lt responded) bounded)
  · exact timeline.between (Nat.le_of_lt responded) bounded

private theorem DriverTimeline.entered {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response : Nat} {property : ImplState Payload → Prop} (ordered : invocation ≤ response)
    (absent : ¬ property (timeline.state invocation)) (present : property (timeline.state response)) :
    ∃ position, invocation ≤ position ∧ position < response ∧
      ¬ property (timeline.state position) ∧ property (timeline.state (position + 1)) := by
  induction response with
  | zero =>
    have start : invocation = 0 := Nat.eq_zero_of_le_zero ordered
    exact False.elim (absent (start ▸ present))
  | succ previous prior =>
    by_cases earlier : invocation ≤ previous
    · by_cases already : property (timeline.state previous)
      · obtain ⟨position, started, returned, before, after⟩ := prior earlier already
        exact ⟨position, started, Nat.lt_trans returned (Nat.lt_succ_self _), before, after⟩
      · exact ⟨previous, earlier, Nat.lt_succ_self _, already, present⟩
    · have start : invocation = previous + 1 := by omega
      exact False.elim (absent (start ▸ present))

/-- A new recorded delivery within a window identifies the driver's actual
network event and the keeper image that produced it. -/
theorem DriverTimeline.delivery_at {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response : Nat} (ordered : invocation ≤ response) (bounded : response ≤ timeline.stop)
    {delivery : Delivery Payload} (absent : delivery ∉ (timeline.state invocation).kernel.delivered)
    (present : delivery ∈ (timeline.state response).kernel.delivered) :
    ∃ (position : Nat) (packet : TaggedRequest Payload), invocation ≤ position ∧ position < response ∧
      timeline.state (position + 1) = (timeline.state position).networkStep (.deliver packet) ∧
      delivery = Delivery.step packet.message ((timeline.state position).kernel.images packet.message.context.keeper) := by
  obtain ⟨position, started, returned, before, after⟩ := timeline.entered
    (property := fun state => delivery ∈ state.kernel.delivered) ordered absent present
  rcases (timeline.advance position (Nat.lt_of_lt_of_le returned bounded)).delivery_frame with same | ⟨packet, delivered⟩
  · exact False.elim (before (same.1.symm ▸ after))
  · rw [delivered] at after
    exact ⟨position, packet, started, returned, delivered, (List.mem_cons.mp after).resolve_right before⟩

/-- A new tagged reply identifies its delivered packet even if an earlier
request generated the identical untagged response. -/
theorem DriverTimeline.tagged_reply_at {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response : Nat} (ordered : invocation ≤ response) (bounded : response ≤ timeline.stop)
    {reply : TaggedReply Payload} (absent : reply ∉ (timeline.state invocation).transport.replies)
    (present : reply ∈ (timeline.state response).transport.replies) :
    ∃ (position : Nat) (packet : TaggedRequest Payload), invocation ≤ position ∧ position < response ∧
      timeline.state (position + 1) = (timeline.state position).networkStep (.deliver packet) ∧
      reply = ⟨packet.tag, Delivery.step packet.message
        ((timeline.state position).kernel.images packet.message.context.keeper)⟩ := by
  obtain ⟨position, started, returned, before, after⟩ := timeline.entered
    (property := fun state => reply ∈ state.transport.replies) ordered absent present
  rcases (timeline.advance position (Nat.lt_of_lt_of_le returned bounded)).delivery_frame with same | ⟨packet, delivered⟩
  · exact False.elim (before (same.2 after))
  · rw [delivered] at after
    exact ⟨position, packet, started, returned, delivered, (List.mem_cons.mp after).resolve_right before⟩

/-- The selected samples refer to replies that were present when the
read driver received them. The transport invariant binds those replies to
real deliveries and the window excludes earlier duplicate traffic. -/
theorem DriverTimeline.read_matches_of_recorded_replies {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response : Nat} (bounded : response ≤ timeline.stop) {reader : Observe.State}
    (received : ∀ keeper sample, Observe.samples reader keeper = some sample →
      keeper ∈ reader.contacted ∧ ∃ (receivedAt : Nat) (reply : TaggedReply Payload),
        invocation ≤ receivedAt ∧ receivedAt ≤ response ∧
        reply ∈ (timeline.state receivedAt).transport.replies ∧
        reply ∉ (timeline.state invocation).transport.replies ∧
        reply.delivery.message.context.keeper = keeper ∧
        (∃ caller, reply.delivery.message.request = .observe caller reader.known.length) ∧
        reply.delivery.answer = sample.onWire reply.delivery.message.context.idleMs) :
    timeline.ReadMatches invocation response reader := by
  intro keeper sample recorded
  obtain ⟨contacted, receivedAt, reply, afterStart, within, sent, fresh, recipient, request, answer⟩ :=
    received keeper sample recorded
  have atReceipt := Nat.le_trans within bounded
  obtain ⟨position, packet, started, beforeReceipt, delivered, sameReply⟩ :=
    timeline.tagged_reply_at afterStart atReceipt fresh sent
  have exactReply := congrArg TaggedReply.delivery sameReply
  refine ⟨contacted, position, reply.delivery, started, Nat.lt_of_lt_of_le beforeReceipt within,
    recipient, request, ?_, ?_, answer⟩
  · have message := congrArg Delivery.message exactReply
    change reply.delivery.message = packet.message at message
    have keeperExact : packet.message.context.keeper = keeper :=
      (congrArg (fun m => m.context.keeper) message).symm.trans recipient
    simpa only [message, keeperExact, abs] using exactReply
  · change (timeline.state (position + 1)).kernel = (timeline.state position).kernel.deliver reply.delivery.message
    rw [delivered]
    have message := congrArg Delivery.message exactReply
    change reply.delivery.message = packet.message at message
    rw [message]
    rfl

/-- Each sample of an actual observer comes from a tagged reply handled in
that call. A Locate with a new verified basis clears all older samples. -/
theorem DriverTimeline.observe_sample_reply_at {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response actor : Nat} (ordered : invocation ≤ response) (bounded : response ≤ timeline.stop)
    {final : Observe.State} (vacant : (timeline.state invocation).observers actor = none)
    (finished : (timeline.state response).observers actor = some final) {keeper : KeeperId} {sample : Observe.Sample}
    (sampled : Observe.samples final keeper = some sample) :
    ∃ (position : Nat) (reply : TaggedReply Payload) (reader : Observe.State) (idle : Nat),
      invocation ≤ position ∧ position < response ∧
      reply ∈ (timeline.state position).transport.replies ∧ reply.tag.actor = actor ∧
      reply.delivery.message.context.keeper = keeper ∧ reply.delivery.answer = sample.onWire idle ∧
      (timeline.state position).observers actor = some reader ∧ reader.known = final.known ∧
      timeline.state (position + 1) = (timeline.state position).observeReply actor reader reply := by
  have empty : observerSampleAt (timeline.state invocation) actor final.known keeper ≠ some sample := by
    simp [observerSampleAt, vacant]
  have recorded : observerSampleAt (timeline.state response) actor final.known keeper = some sample := by
    simp [observerSampleAt, finished, sampled]
  obtain ⟨position, started, returned, before, after⟩ := timeline.entered
    (property := fun state => observerSampleAt state actor final.known keeper = some sample) ordered empty recorded
  obtain ⟨reply, reader, idle, receipt⟩ :=
    (timeline.advance position (Nat.lt_of_lt_of_le returned bounded)).new_observer_sample before after
  exact ⟨position, reply, reader, idle, started, returned, receipt⟩

/-- The caller's read driver supplies a fresh actor tag and matches
replies to the Observe request issued for the reader's verified basis. -/
structure DriverTimeline.ObserveRouting {g : Genesis} (timeline : DriverTimeline g Payload)
    (actor invocation response : Nat) : Prop where
  fresh : ∀ reply ∈ (timeline.state invocation).transport.replies, reply.tag.actor ≠ actor
  query : ∀ position reply reader, invocation ≤ position → position < response →
    (timeline.state position).observers actor = some reader →
    timeline.state (position + 1) = (timeline.state position).observeReply actor reader reply →
    ∃ caller, reply.delivery.message.request = .observe caller reader.known.length

theorem DriverTimeline.ObserveRouting.through {g : Genesis} {timeline : DriverTimeline g Payload}
    {actor invocation earlier response : Nat} (routing : timeline.ObserveRouting actor invocation response)
    (within : earlier ≤ response) : timeline.ObserveRouting actor invocation earlier :=
  ⟨routing.fresh, fun position reply reader started received active advanced =>
    routing.query position reply reader started (Nat.lt_of_lt_of_le received within) active advanced⟩

theorem DriverTimeline.ReadMatches.through {g : Genesis} {timeline : DriverTimeline g Payload}
    {invocation earlier response : Nat} {reader : Observe.State} (matched : timeline.ReadMatches invocation earlier reader)
    (within : earlier ≤ response) : timeline.ReadMatches invocation response reader := by
  intro keeper sample sampled
  obtain ⟨contacted, position, receipt, started, received, rest⟩ := matched keeper sample sampled
  exact ⟨contacted, position, receipt, started, Nat.lt_of_lt_of_le received within, rest⟩

/-- Actual observer samples identify the recorded keeper deliveries
inside the public call under the driver's ticket routing. -/
theorem DriverTimeline.read_matches_of_sampled_observer {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response actor : Nat} (ordered : invocation ≤ response) (bounded : response ≤ timeline.stop)
    {final : Observe.State} (vacant : (timeline.state invocation).observers actor = none)
    (finished : (timeline.state response).observers actor = some final)
    (routing : timeline.ObserveRouting actor invocation response) :
    timeline.ReadMatches invocation response final := by
  apply timeline.read_matches_of_recorded_replies bounded
  intro keeper sample sampled
  obtain ⟨position, reply, reader, idle, started, returned, received, actorTag, recipient, answer,
      active, basis, advanced⟩ := timeline.observe_sample_reply_at ordered bounded vacant finished sampled
  obtain ⟨caller, query⟩ := routing.query position reply reader started returned active advanced
  have sent : reply.delivery.message.request = .observe caller final.known.length := by
    simpa only [basis] using query
  have during := Nat.le_trans (Nat.le_of_lt returned) bounded
  have safe := (timeline.reached during).inv
  have knownReply := safe.transport.recorded reply received
  have exactReply := observed_receipt_uses_context_idle safe.reachable knownReply caller sent sample answer
  have newReply : reply ∉ (timeline.state invocation).transport.replies := fun prior => routing.fresh reply prior actorTag
  have contacts := (timeline.reached bounded).observer_slots_contacted actor final finished
  exact ⟨Observe.sample_comes_from_contacted_keeper contacts sampled, position, reply, started, Nat.le_of_lt returned,
    received, newReply, recipient, ⟨caller, sent⟩, exactReply⟩

/-- A later Seal recovers at least the retained floor of an earlier Head
when its Promise round includes the Head's confirming ensemble. -/
theorem DriverTimeline.recovery_after_confirmed_head {g : Genesis}
    (timeline : DriverTimeline g Payload) {readInvocation readResponse sealInvocation sealResponse : Nat}
    (ordered : readResponse ≤ sealInvocation) (sealWindow : sealInvocation ≤ sealResponse)
    (sealBound : sealResponse ≤ timeline.stop)
    {reader : Observe.State} (readMatches : timeline.ReadMatches readInvocation readResponse reader)
    {caller : Option Ballot} {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (answered : Observe.confirmed reader caller target = some (keeper, view))
    {selected : Observe.Sample} (chosen : Observe.samples reader keeper = some selected)
    {state : Seal.State Payload} {recovery : Seal.Recovery Payload}
    (named : Observe.committedEnsemble reader selected ∈ Seal.required state)
    (receipts : SealReceipts g (abs (timeline.state sealResponse)) state)
    (recovered : Seal.recover state = some recovery)
    (promiseMatches : ∀ copy (ready : copy ∈ Seal.readyCopies state),
      ∃ position, sealInvocation ≤ position ∧ position < sealResponse ∧
        (receipts.ready copy ready).delivery = Delivery.step (receipts.ready copy ready).delivery.message
          ((abs (timeline.state position)).images copy.1)) : view.floor ≤ recovery.floor := by
  apply recovery_covers_prior_floor (invoked := abs (timeline.state sealInvocation)) receipts recovered named view.floor
  · apply (confirmed_sample_quorum answered chosen).mono
    intro member _ confirmed
    obtain ⟨sample, sampled, _, floor⟩ := confirmed
    obtain ⟨_, position, image, _, beforeReturn, live, measured⟩ := timeline.read_at readMatches sampled
    have beforeSeal := Nat.le_trans (Nat.le_of_lt beforeReturn) ordered
    have sealStarted := Nat.le_trans sealWindow sealBound
    rw [measured] at floor
    exact ⟨_, image, impl_laws (timeline.reached (Nat.le_trans beforeSeal sealStarted)), live, floor,
      timeline.between beforeSeal sealStarted⟩
  · intro copy ready
    obtain ⟨position, invoked, responded, delivered⟩ := promiseMatches copy ready
    exact ⟨_, timeline.between invoked (Nat.le_trans (Nat.le_of_lt responded) sealBound), delivered⟩

/-- A later Head covers an earlier publication even across a move, when its
quorum is named in discovery and the Accept receipts carried both bounds. -/
theorem DriverTimeline.confirmed_after_carried_publication {g : Genesis}
    (timeline : DriverTimeline g Payload) {invocation response : Nat}
    (bounded : response ≤ timeline.stop) (ordered : invocation ≤ response)
    {reader : Observe.State} (matched : timeline.ReadMatches invocation response reader)
    {caller : Option Ballot} {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (answered : Observe.confirmed reader caller target = some (keeper, view))
    (covers : coversConfirmationFrontier reader view = true)
    {ensemble : Ensemble} (named : ensemble ∈ Observe.required reader) (ballot : Ballot) (cut floor : Nat)
    (carried : Quorum (members ensemble) (fun member =>
      ∃ d ∈ (abs (timeline.state invocation)).delivered,
        DeliveryPublishesAt d member.keeper ballot cut floor)) :
    cut ≤ view.cut ∧ floor ≤ view.floor := by
  have reached := impl_laws (timeline.reached (Nat.le_trans ordered bounded))
  apply confirmed_covers_prior_publication answered covers named cut floor
    (accept_publication_quorum reached ensemble ballot cut floor carried)
  intro source sample recorded
  obtain ⟨contacted, read, image, started, _, live, measured⟩ :=
    timeline.observe_window bounded matched source sample recorded
  exact ⟨contacted, read, image, started, live, measured⟩

/-- The source selected during confirmation identifies an actual position
in the attributed driver execution. -/
theorem DriverTimeline.confirmed_at {g : Genesis} (timeline : DriverTimeline g Payload)
    {invocation response : Nat} (bounded : response ≤ timeline.stop) {sampling reader : Observe.State}
    (samplingMatched : timeline.ReadMatches invocation response sampling)
    (matched : timeline.ReadMatches invocation response reader)
    {known : List (Entry Payload)} (knows : reader.known = links known)
    (knownCommitted : Committed g (abs (timeline.state invocation)) known)
    {caller : Option Ballot} {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (pinned : Observe.sampleTarget sampling = some target)
    (answered : Observe.confirmed reader caller target = some (keeper, view)) :
    ∃ (position : Nat) (image : Sigma Payload),
      let state := abs (timeline.state position)
      let history := Keeper.committedLog image
      invocation ≤ position ∧ position < response ∧
      state.images keeper = .live image ∧ Committed g state history ∧
      view.cut = history.length ∧ view.head = (records history).length ∧ view.floor = image.floor ∧
      ViewMetadata view history image.floor ∧
      (match target.ballot with
      | none => latestSeal history = none
      | some ballot => ∃ (adopted seed : List (Entry Payload)),
          state.seed ballot = some seed ∧ latestSeal history = some (ownSeal ballot adopted)) := by
  obtain ⟨sample, recorded, correct, ready, _⟩ := confirmed_origin answered
  obtain ⟨_, position, image, invoked, responded, live, snapshot⟩ := timeline.read_at matched recorded
  have positionBound := Nat.le_trans (Nat.le_of_lt responded) bounded
  have reached := impl_laws (timeline.reached positionBound)
  have fromInvocation := timeline.between invoked positionBound
  have throughReturn := timeline.between (Nat.le_of_lt responded) bounded
  have knownAt := committed_stable knownCommitted fromInvocation
  have atKnown : sample = observeSnapshot image (links known).length := by simpa only [knows] using snapshot
  rw [knows] at correct
  obtain ⟨committed, cut, head, floor, metadata, _⟩ :=
    observe_snapshot_view reached knownAt reached live (List.Subset.refl _) caller sample atKnown
  have exactMetadata : ViewMetadata view (Keeper.committedLog image) image.floor := correct ▸ metadata
  refine ⟨position, image, invoked, responded, live, committed, correct ▸ cut, correct ▸ head,
    correct ▸ floor, exactMetadata, ?_⟩
  have atInvocation := impl_laws (timeline.reached (Nat.le_trans invoked positionBound))
  cases ballot : target.ballot with
  | none =>
    have unsealed := confirmed_unsealed_view atInvocation knownCommitted knows
      (timeline.observe_window bounded matched) ballot answered
    have epoch := exactMetadata.1
    rw [unsealed] at epoch
    cases lastSeal : latestSeal (Keeper.committedLog image) with
    | none => rfl
    | some link => simp [lastSeal] at epoch
  | some owner =>
    exact confirmable_sample_has_seal atInvocation (timeline.observe_window bounded samplingMatched)
      ballot pinned fromInvocation throughReturn live snapshot ready

/-- Two returned views supported by the same ensemble must order both bounds
together when each covers its confirming samples. Their publication majorities
share a keeper whose two durable replies have a definite order. Disjoint call
windows fix the direction of that order. -/
theorem DriverTimeline.confirmed_frontiers_comparable {g : Genesis} (timeline : DriverTimeline g Payload)
    {firstInvocation firstResponse secondInvocation secondResponse : Nat}
    (firstBound : firstResponse ≤ timeline.stop) (secondBound : secondResponse ≤ timeline.stop)
    {first second : Observe.State} (firstMatched : timeline.ReadMatches firstInvocation firstResponse first)
    (secondMatched : timeline.ReadMatches secondInvocation secondResponse second)
    {firstCaller secondCaller : Option Ballot} {firstTarget secondTarget : Observe.Target}
    {firstKeeper secondKeeper : KeeperId} {firstView secondView : Observe.View}
    (firstAnswered : Observe.confirmed first firstCaller firstTarget = some (firstKeeper, firstView))
    (secondAnswered : Observe.confirmed second secondCaller secondTarget = some (secondKeeper, secondView))
    {firstSample secondSample : Observe.Sample}
    (firstSelected : Observe.samples first firstKeeper = some firstSample)
    (secondSelected : Observe.samples second secondKeeper = some secondSample)
    (ensemble : Observe.committedEnsemble first firstSample = Observe.committedEnsemble second secondSample)
    (firstCovers : coversConfirmationFrontier first firstView = true)
    (secondCovers : coversConfirmationFrontier second secondView = true) :
    let firstBefore := firstView.cut ≤ secondView.cut ∧ firstView.floor ≤ secondView.floor
    let secondBefore := secondView.cut ≤ firstView.cut ∧ secondView.floor ≤ firstView.floor
    (firstBefore ∨ secondBefore) ∧
      (firstResponse ≤ secondInvocation → firstBefore) ∧ (secondResponse ≤ firstInvocation → secondBefore) := by
  have firstQuorum := confirmed_sample_quorum firstAnswered firstSelected
  have secondQuorum := confirmed_sample_quorum secondAnswered secondSelected
  rw [← ensemble] at secondQuorum
  obtain ⟨member, _, ⟨left, seenLeft, supportsLeftCut, supportsLeftFloor⟩,
    ⟨right, seenRight, supportsRightCut, supportsRightFloor⟩⟩ := quorum_overlap firstQuorum secondQuorum
  obtain ⟨contactedLeft, firstPoint, firstImage, firstStarted, firstInWindow, firstLive, exactLeft⟩ :=
    timeline.read_at firstMatched seenLeft
  obtain ⟨contactedRight, secondPoint, secondImage, secondStarted, secondInWindow, secondLive, exactRight⟩ :=
    timeline.read_at secondMatched seenRight
  have firstPointBound := Nat.le_trans (Nat.le_of_lt firstInWindow) firstBound
  have secondPointBound := Nat.le_trans (Nat.le_of_lt secondInWindow) secondBound
  rcases Nat.le_total firstPoint secondPoint with ordered | ordered
  · have bigger : left.cut ≤ right.cut ∧ left.floor ≤ right.floor := by
      rw [exactLeft, exactRight]
      exact observe_snapshots_monotone (impl_laws (timeline.reached firstPointBound))
        (timeline.between ordered secondPointBound) firstLive secondLive _ _
    have covered := confirmation_covers_sample secondCovers contactedRight seenRight
    have advances : firstView.cut ≤ secondView.cut ∧ firstView.floor ≤ secondView.floor :=
      ⟨Nat.le_trans supportsLeftCut (Nat.le_trans bigger.1 covered.1),
        Nat.le_trans supportsLeftFloor (Nat.le_trans bigger.2 covered.2)⟩
    exact ⟨.inl advances, fun _ => advances, fun prior => by omega⟩
  · have bigger : right.cut ≤ left.cut ∧ right.floor ≤ left.floor := by
      rw [exactRight, exactLeft]
      exact observe_snapshots_monotone (impl_laws (timeline.reached secondPointBound))
        (timeline.between ordered firstPointBound) secondLive firstLive _ _
    have covered := confirmation_covers_sample firstCovers contactedLeft seenLeft
    have advances : secondView.cut ≤ firstView.cut ∧ secondView.floor ≤ firstView.floor :=
      ⟨Nat.le_trans supportsRightCut (Nat.le_trans bigger.1 covered.1),
        Nat.le_trans supportsRightFloor (Nat.le_trans bigger.2 covered.2)⟩
    exact ⟨.inr advances, fun prior => by omega, fun _ => advances⟩

/-- Create enters the machine execution using a real Join receipt. The same
keeper image can then vote in an election. -/
theorem impl_create_reaches_live {g : Genesis} (formed : g.WellFormed)
    (actor ticket : Nat) (ctx : Ctx) (authorized : Keeper.joinAdmits ctx.class)
    (member : ctx.member ∈ members g.members) :
    ∃ state : ImplState Payload, ImplReachable g state ∧
      (abs state).images ctx.keeper = .live {genesis := g} := by
  let packet : TaggedRequest Payload := ⟨⟨actor, ticket⟩, ⟨.join g .create, ctx⟩⟩
  let pending := (ImplState.initial : ImplState Payload).queue (some packet)
  let stored := pending.networkStep (.deliver packet)
  have opening : ImplReachable g pending :=
    .next (.initial formed) (.shellSend packet (.create ctx))
  have enqueued : (NetworkEvent.deliver packet).enabled pending := List.mem_cons_self
  refine ⟨stored, .next opening (.network (.deliver packet) enqueued), ?_⟩
  simp [stored, pending, packet, abs, ImplState.networkStep, ImplState.queue, System.deliver,
    ImplState.initial, System.initial, System.send, System.replace, Delivery.step,
    Keeper.step, Keeper.stepWithGuard, Keeper.join, authorized, member, Keeper.reply]

end Logkeeper.Kernel
