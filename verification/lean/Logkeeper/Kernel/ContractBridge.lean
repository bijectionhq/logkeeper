import Logkeeper.Contract.Check
import Logkeeper.Contract.Laws
import Logkeeper.Contract.Refinement
import Logkeeper.Kernel.Impl
import Logkeeper.Kernel.Laws
import Logkeeper.Kernel.TraceCheck

namespace Logkeeper.Kernel.ContractBridge

set_option warningAsError true

def tenure : Tenure → Logkeeper.Contract.Tenure
  | .writer => .writer
  | .custody => .custody

/-- The contract's opaque proposal distinguishes two sessions even when their
transport principals picked the same proposal number. -/
def sessionId (b : Ballot) : Nat :=
  b.proposal * (2 ^ 256) + b.identity.val

def holder (b : Ballot) : Logkeeper.Contract.Holder :=
  ⟨sessionId b, tenure b.tenure⟩

theorem sessionId_projections {a b : Ballot} (same : sessionId a = sessionId b) :
    a.identity = b.identity ∧ a.proposal = b.proposal := by
  let base : Nat := 2 ^ 256
  have withinA : a.identity.val < base := a.identity.isLt
  have withinB : b.identity.val < base := b.identity.isLt
  change a.proposal * base + a.identity.val = b.proposal * base + b.identity.val at same
  have key := congrArg (· % base) same
  have proposal := congrArg (· / base) same
  have basePositive : 0 < base := by decide
  simp [Nat.mod_eq_of_lt withinA, Nat.mod_eq_of_lt withinB] at key
  rw [Nat.mul_comm a.proposal base, Nat.mul_comm b.proposal base,
    Nat.mul_add_div basePositive, Nat.mul_add_div basePositive,
    Nat.div_eq_of_lt withinA, Nat.div_eq_of_lt withinB, Nat.add_zero, Nat.add_zero] at proposal
  exact ⟨Fin.ext key, proposal⟩

theorem holder_eq_at_epoch {a b : Ballot} (epoch : a.epoch = b.epoch) (same : holder a = holder b) :
    a = b := by
  have pair := Logkeeper.Contract.Holder.mk.inj same
  obtain ⟨identity, proposal⟩ := sessionId_projections pair.1
  have recover (left right : Tenure) (same : tenure left = tenure right) : left = right := by
    cases left <;> cases right <;> simp_all [tenure]
  have sameTenure := recover a.tenure b.tenure pair.2
  cases a
  cases b
  simp_all

/-- A-fresh keeps the projected session identifier unambiguous over all
registered Writer events. -/
theorem projected_session_unique {Session HolderInstance : Type}
    {events : List (WriterEvent Session HolderInstance)} (discipline : WriterDiscipline events)
    {first second : WriterEvent Session HolderInstance} (before : first ∈ events) (after : second ∈ events)
    (same : sessionId first.sessionBallot.2 = sessionId second.sessionBallot.2) :
    first.sessionBallot.1 = second.sessionBallot.1 := by
  obtain ⟨identity, proposal⟩ := sessionId_projections same
  exact discipline.fresh first before second after identity proposal

/-- A-issue identifies a single issuing holder instance for each epoch and
holder pair recorded in the contract. -/
theorem projected_issuer_unique {Session HolderInstance : Type}
    {events : List (WriterEvent Session HolderInstance)} (discipline : WriterDiscipline events)
    {first second : Session} {firstHolder secondHolder : HolderInstance} {a b : Ballot}
    (before : .issue first firstHolder a ∈ events) (after : .issue second secondHolder b ∈ events)
    (epoch : a.epoch = b.epoch) (same : holder a = holder b) :
    first = second ∧ firstHolder = secondHolder := by
  cases holder_eq_at_epoch epoch same
  exact discipline.oneIssuer before after

/-- An issue recorded before a restart and an issue recorded after it still
refer to the same holder instance when their projected authority matches. -/
theorem projected_issuer_stable {g : Genesis} {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (timeline : DriverTimeline g Payload) {before after : Nat}
    (ordered : before ≤ after) (bounded : after ≤ timeline.stop)
    {first second firstHolder secondHolder : Nat} {a b : Ballot}
    (earlier : .issue first firstHolder a ∈ (timeline.state before).writers)
    (later : .issue second secondHolder b ∈ (timeline.state after).writers)
    (epoch : a.epoch = b.epoch) (same : holder a = holder b) :
    first = second ∧ firstHolder = secondHolder := by
  have preserved := (timeline.writer_events_persist ordered bounded).subset earlier
  exact projected_issuer_unique (timeline.reached bounded).inv.writers preserved later epoch same

def guard : Guard → Logkeeper.Contract.Guard
  | .none => .none
  | .quiet ms => .quiet ms

def limits (params : Params) : Logkeeper.Contract.Limits :=
  ⟨params.maxRecordBytes, params.maxBatchBytes, params.quotaBytes⟩

private def advanceEpoch (epoch : Nat) : Entry Logkeeper.Contract.Bytes → Nat
  | .link (.seal next _ _ _) => next
  | _ => epoch

/-- Links update the epoch of subsequent records without consuming an LSN. -/
def projectRecords (epoch : Nat) :
    List (Entry Logkeeper.Contract.Bytes) → List Logkeeper.Contract.Record
  | [] => []
  | .record bytes :: rest => (epoch, bytes) :: projectRecords epoch rest
  | .link link :: rest => projectRecords (advanceEpoch epoch (.link link)) rest

theorem records_projection_exact (entries : List (Entry Logkeeper.Contract.Bytes)) (epoch : Nat) :
    (projectRecords epoch entries).map Prod.snd = records entries := by
  induction entries generalizing epoch with
  | nil => rfl
  | cons entry rest ih =>
      cases entry with
      | record bytes =>
          simp only [projectRecords, List.map_cons]
          change (bytes :: (projectRecords epoch rest).map Prod.snd) = bytes :: records rest
          rw [ih epoch]
      | link link =>
          cases link <;> exact ih _

theorem records_projection_prefix {earlier later : List (Entry Logkeeper.Contract.Bytes)}
    (ordered : earlier <+: later) (epoch : Nat) :
    projectRecords epoch earlier <+: projectRecords epoch later := by
  obtain ⟨extra, rfl⟩ := ordered
  induction earlier generalizing epoch with
  | nil => exact List.nil_prefix
  | cons entry rest ih =>
      cases entry with
      | record bytes => exact List.cons_prefix_cons.mpr ⟨rfl, ih epoch⟩
      | link link => cases link <;> exact ih _

theorem records_projection_length (history : List (Entry Logkeeper.Contract.Bytes)) (epoch : Nat) :
    (projectRecords epoch history).length = (records history).length := by
  rw [← records_projection_exact history epoch, List.length_map]

private theorem projectRecords_append (basis tail : List (Entry Logkeeper.Contract.Bytes)) (epoch : Nat) :
    projectRecords epoch (basis ++ tail) =
      projectRecords epoch basis ++ projectRecords (basis.foldl advanceEpoch epoch) tail := by
  induction basis generalizing epoch with
  | nil => rfl
  | cons entry rest ih =>
      cases entry <;> simp only [List.cons_append, List.foldl_cons, projectRecords, advanceEpoch, ih]

private theorem folded_epoch_is_latest (history : List (Entry Logkeeper.Contract.Bytes)) (epoch : Nat) :
    history.foldl advanceEpoch epoch = ((latestSeal history).map Link.epoch).getD epoch := by
  induction history generalizing epoch with
  | nil => rfl
  | cons entry rest ih =>
      cases entry with
      | record => exact ih epoch
      | link marker =>
          rw [List.foldl_cons, ih]
          have last : latestSeal (.link marker :: rest) = (latestSeal rest).or
              (match marker with | .seal .. => some marker | _ => none) := by
            cases marker <;> simp [latestSeal, links, Entry.link?]
          rw [last]
          cases latestSeal rest <;> cases marker <;> rfl

/-- Contract read pages use the same record slice and add one-based LSN labels. -/
theorem page_projection_exact (history : List (Entry Logkeeper.Contract.Bytes)) (epoch start max : Nat)
    (positive : 0 < start) :
    Logkeeper.Contract.Spec.pageRecords (projectRecords epoch history) (records history).length start max =
      ((((records history).drop (start - 1)).take max).zipIdx start).map Prod.swap := by
  rw [← records_projection_length history epoch]
  simp only [Logkeeper.Contract.Spec.pageRecords, Nat.ne_of_gt positive, ite_false, List.take_length]
  rw [← records_projection_exact history epoch, ← List.map_drop, ← List.map_take, ← List.map_zipIdx,
    List.map_map]
  rfl

theorem retained_bytes_project [PayloadSize Logkeeper.Contract.Bytes]
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (history : List (Entry Logkeeper.Contract.Bytes)) (epoch floor : Nat) :
    Logkeeper.Contract.Spec.retained (projectRecords epoch history) floor (records history).length =
      Keeper.retainedBytes history floor := by
  unfold Logkeeper.Contract.Spec.retained Keeper.retainedBytes
  rw (occs := .pos [1]) [← records_projection_length history epoch]
  rw [List.take_length, ← records_projection_exact history epoch, ← List.map_drop, List.foldl_map]
  simp only [sizeAgrees]

open _root_.Logkeeper.Kernel.System

/-- Appending at the current Seal attributes the new bytes to that ballot,
while keeping the original epochs on the adopted records. -/
theorem project_appended_records [PayloadSize Logkeeper.Contract.Bytes]
    {g : Genesis} {s : System Logkeeper.Contract.Bytes} {b : Ballot}
    {seed history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (installed : s.seed b = some seed) (afterSeal : seed <+: history) (issued : history <+: s.issued b)
    (bytes : List Logkeeper.Contract.Bytes) :
    projectRecords 0 (history ++ bytes.map Entry.record) =
      projectRecords 0 history ++ bytes.map (b.epoch, ·) := by
  obtain ⟨_, latest⟩ := latest_seal_of_seeded_prefix reached installed afterSeal issued
  rw [projectRecords_append, folded_epoch_is_latest, latest]
  change projectRecords 0 history ++ projectRecords b.epoch (bytes.map Entry.record) = _
  congr 1
  induction bytes with
  | nil => rfl
  | cons first rest ih => simp only [List.map_cons, projectRecords, ih]

private theorem seal_free_record_epochs (tail : List (Entry Logkeeper.Contract.Bytes)) (epoch : Nat)
    (clean : ∀ epoch size proposal tenure, Entry.link (.seal epoch size proposal tenure) ∉ tail) :
    projectRecords epoch tail = (records tail).map (epoch, ·) := by
  induction tail with
  | nil => rfl
  | cons entry rest prior =>
      have cleanRest (epoch size proposal : Nat) (tenure : Tenure)
          (found : Entry.link (.seal epoch size proposal tenure) ∈ rest) : False :=
        clean epoch size proposal tenure (List.mem_cons_of_mem _ found)
      cases entry with
      | record bytes => exact congrArg (List.cons (epoch, bytes)) (prior cleanRest)
      | link marker =>
          cases marker with
          | «seal» epoch size proposal tenure => exact False.elim (clean _ _ _ _ List.mem_cons_self)
          | reconfigure | end_ => exact prior cleanRest

/-- The first-own LSN separates adopted records from the current holder's
records. The contract projects every retained record after it with the
current ballot epoch. -/
theorem projected_holder_records_own [PayloadSize Logkeeper.Contract.Bytes]
    {g : Genesis} {s : System Logkeeper.Contract.Bytes} {b : Ballot}
    {active : Holder.State Logkeeper.Contract.Bytes} (reached : Reachable g s)
    (bound : HolderAt g s b active) :
    (projectRecords 0 active.issued).drop (active.firstOwnLsn - 1) =
      ((records active.issued).drop (active.firstOwnLsn - 1)).map (active.ballot.epoch, ·) := by
  obtain ⟨seed, installed, _, start⟩ := bound.seed
  obtain ⟨tail, queue, clean⟩ := issued_seed_tail reached installed
  have extended : seed <+: s.issued active.ballot := queue ▸ List.prefix_append _ _
  obtain ⟨_, latest⟩ := latest_seal_of_seeded_prefix reached installed List.prefix_rfl extended
  rw [← bound.publication.issued, queue, start, Nat.add_sub_cancel, records_append, List.drop_append_length,
    projectRecords_append, folded_epoch_is_latest, latest, ← records_projection_length seed 0, List.drop_append_length]
  exact seal_free_record_epochs tail active.ballot.epoch clean

private theorem projected_holder_drop [PayloadSize Logkeeper.Contract.Bytes]
    {g : Genesis} {s : System Logkeeper.Contract.Bytes} {b : Ballot}
    {active : Holder.State Logkeeper.Contract.Bytes} (reached : Reachable g s)
    (bound : HolderAt g s b active) {offset : Nat} (owned : active.firstOwnLsn - 1 ≤ offset) :
    (projectRecords 0 active.issued).drop offset =
      ((records active.issued).drop offset).map (active.ballot.epoch, ·) := by
  let base := active.firstOwnLsn - 1
  let skip := offset - base
  have split : base + skip = offset := Nat.add_sub_of_le owned
  calc
    (projectRecords 0 active.issued).drop offset = ((projectRecords 0 active.issued).drop base).drop skip := by
      rw [List.drop_drop, split]
    _ = ((records active.issued).drop offset).map (active.ballot.epoch, ·) := by
      rw [show (projectRecords 0 active.issued).drop base = _ from projected_holder_records_own reached bound,
        ← List.map_drop, List.drop_drop, split]

section SealProjection

variable [PayloadSize Logkeeper.Contract.Bytes]

/-- The selected history Seal identifies its full ballot through the system
seed index. The contract projects that ballot to its opaque holder identifier. -/
noncomputable def projectSeal (s : System Logkeeper.Contract.Bytes)
    (history : List (Entry Logkeeper.Contract.Bytes)) : Option (Nat × Logkeeper.Contract.Holder) := by
  classical
  exact match latestSeal history with
  | some (Link.seal epoch size proposal tenure) =>
      if found : ∃ ballot seed, s.seed ballot = some seed ∧
          (Link.seal epoch size proposal tenure).isSeal ballot = true then
        some (epoch, holder (Classical.choose found))
      else none
  | _ => none

noncomputable def projectLive (s : System Logkeeper.Contract.Bytes)
    (history : List (Entry Logkeeper.Contract.Bytes)) (floor : Lsn) : Logkeeper.Contract.Live :=
  ⟨projectRecords 0 history, floor, projectSeal s history, endSize (links history)⟩

def projectView (view : Observe.View) : Logkeeper.Contract.View :=
  ⟨view.head, view.floor, view.epoch, view.tenure.map tenure, view.mine, view.ended, some view.retainedBytes⟩

/-- Every committed prefix of a newly admitted append stays within quota
at the admission floor or a later floor. -/
theorem projected_admitted_cut_budget (s : System Logkeeper.Contract.Bytes)
    (active : Holder.State Logkeeper.Contract.Bytes) (first : Lsn) (batch : List Logkeeper.Contract.Bytes)
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (admitted : Holder.refusal active first batch = none)
    (addsRecords : (batch.drop (min batch.length (Holder.head active + 1 - first))).isEmpty = false)
    (cut : List (Entry Logkeeper.Contract.Bytes)) (floor : Lsn) (floorOrder : active.floor ≤ floor)
    (included : cut <+: active.issued ++ (batch.drop (min batch.length (Holder.head active + 1 - first))).map Entry.record) :
    let projected := projectLive s cut floor
    Logkeeper.Contract.Spec.retained projected.log floor projected.head ≤ (limits active.genesis.params).quota := by
  have fits := holder_admits_append_budget active first batch admitted addsRecords
  have within := Nat.le_trans (Keeper.retained_bytes_bound included floorOrder) fits
  change Logkeeper.Contract.Spec.retained (projectRecords 0 cut) floor (projectRecords 0 cut).length ≤ _
  rw [records_projection_length, retained_bytes_project sizeAgrees]
  exact within

/-- The records acknowledged at an owned issue cut have both the submitted
bytes and the epoch required by the contract. -/
theorem projected_append_acknowledgement {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {b : Ballot} {active : Holder.State Logkeeper.Contract.Bytes} (reached : Reachable g s)
    (ready : HolderAt g s b active) (entryCut first floor : Nat) (batch : List Logkeeper.Contract.Bytes)
    (own : active.firstOwnLsn - 1 ≤ first - 1)
    (exactBatch : (((records (active.issued.take entryCut)).drop (first - 1)).take batch.length) = batch) :
    Logkeeper.Contract.acknowledgedRecords (.live (projectLive s (active.issued.take entryCut) floor))
      active.ballot.epoch first batch = true := by
  let history := active.issued.take entryCut
  have basis : history <+: active.issued := List.take_prefix _ _
  have rawCut : records history = (records active.issued).take (records history).length := by
    simpa only [List.take_length] using take_of_prefix (records_prefix basis) (Nat.le_refl (records history).length)
  have projectedCut : projectRecords 0 history = (projectRecords 0 active.issued).take (records history).length := by
    have ordered := records_projection_prefix basis 0
    have same := take_of_prefix ordered (Nat.le_refl (projectRecords 0 history).length)
    rw [List.take_length] at same
    simpa only [records_projection_length] using same
  apply decide_eq_true
  change (((projectRecords 0 history).drop (first - 1)).take batch.length) = _
  rw [projectedCut, List.drop_take, projected_holder_drop reached ready own]
  simp only [← List.map_take]
  congr 1
  change (((records history).drop (first - 1)).take batch.length) = batch at exactBatch
  rwa [rawCut, List.drop_take] at exactBatch

/-- Admission attributes the future acknowledgement to this call's ticket,
record positions, and writer epoch. The cut is still subject to publication. -/
theorem projected_admitted_append {g : Genesis} {state : ImplState Logkeeper.Contract.Bytes}
    (safe : Inv g state) (session actor : Nat) (ballot : Ballot) (current : Holder.State Logkeeper.Contract.Bytes)
    (present : state.holders ballot = some current) (ticket first : Nat) (batch : List Logkeeper.Contract.Bytes)
    (discipline : WriterDiscipline (state.submit session actor ballot current ticket first batch).writers)
    (openHolder : current.closed = false) (accepted : Holder.refusal current first batch = none)
    (holding : Holder.holding current.moving = false) (unused : current.waiting.lookup ticket = none) :
    let after := state.submit session actor ballot current ticket first batch
    let next := (Holder.submit current ticket first batch).1
    let last := first + batch.length - 1
    let span : Holder.Span := ⟨Holder.recordIndex next.issued first, Holder.recordIndex next.issued last + 1, last⟩
    after.holders ballot = some next ∧ next.waiting.lookup ticket = some (.submit span) ∧
      Logkeeper.Contract.acknowledgedRecords
        (.live (projectLive after.kernel (next.issued.take span.stop) next.floor)) ballot.epoch first batch = true := by
  let after := state.submit session actor ballot current ticket first batch
  let next := (Holder.submit current ticket first batch).1
  let last := first + batch.length - 1
  let span : Holder.Span := ⟨Holder.recordIndex next.issued first, Holder.recordIndex next.issued last + 1, last⟩
  have currentReady := safe.holders ballot current present
  have own := holder_admitted_first_owned safe.reachable currentReady first batch accepted
  have sameOwn : next.firstOwnLsn = current.firstOwnLsn :=
    (holder_submit_enqueues_span current ticket first batch openHolder accepted holding unused).2.1
  have ownOffset : next.firstOwnLsn - 1 ≤ first - 1 := Nat.sub_le_sub_right (sameOwn.symm ▸ own) 1
  have registered : after.holders ballot = some next := by simp [after, next, ImplState.submit, System.replace]
  have safeAfter := (impl_submit_refines safe session actor ballot current present ticket first batch discipline).1
  have nextReady := safeAfter.holders ballot next registered
  obtain ⟨waiting, _, _, stored⟩ := holder_submit_span_records current ticket first batch
    openHolder accepted holding unused
  refine ⟨registered, waiting, ?_⟩
  exact nextReady.ballot ▸ projected_append_acknowledgement safeAfter.reachable nextReady span.stop first next.floor
    batch ownOffset stored

theorem holder_admits_contract_arguments (active : Holder.State Logkeeper.Contract.Bytes)
    (first : Lsn) (batch : List Logkeeper.Contract.Bytes)
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (admitted : Holder.refusal active first batch = none) :
    0 < first ∧ Logkeeper.Contract.Spec.argOk (limits active.genesis.params) first batch = true := by
  dsimp only [Holder.refusal] at admitted
  split at admitted
  · contradiction
  · split at admitted
    · contradiction
    · rename_i basic
      split at admitted
      · contradiction
      · rename_i count
        split at admitted
        · contradiction
        · rename_i recordsFit
          split at admitted
          · contradiction
          · rename_i batchFits
            have basic : (batch.isEmpty || decide (first = 0) ||
                decide (Logkeeper.Contract.maxLsn ≤ first + batch.length - 1)) = false := Bool.eq_false_iff.mpr basic
            obtain ⟨shape, fitsPosition⟩ := Bool.or_eq_false_iff.mp basic
            obtain ⟨nonempty, positive⟩ := Bool.or_eq_false_iff.mp shape
            have count : decide (Logkeeper.Contract.maxBatchRecords < batch.length) = false := decide_eq_false count
            have recordsFit : (batch.any fun bytes => active.genesis.params.maxRecordBytes < bytes.length) = false := by
              simpa only [sizeAgrees] using Bool.eq_false_iff.mpr recordsFit
            have sameSize : (PayloadSize.byteSize : Logkeeper.Contract.Bytes → Nat) = List.length := funext sizeAgrees
            have batchFits : decide (1 < batch.length ∧ active.genesis.params.maxBatchBytes <
                (batch.map List.length).sum) = false := by
              apply decide_eq_false
              intro tooLarge
              apply batchFits
              rw [sameSize]
              exact Bool.and_eq_true_iff.mpr ⟨decide_eq_true tooLarge.1, decide_eq_true tooLarge.2⟩
            refine ⟨Nat.zero_lt_of_ne_zero (of_decide_eq_false positive), ?_⟩
            simp [Logkeeper.Contract.Spec.argOk, Logkeeper.Contract.Spec.argRefusals,
              Logkeeper.Contract.Spec.Scalar.argOk, Logkeeper.Contract.Spec.rejectWhen,
              Logkeeper.Contract.Spec.forbid, limits, count, fitsPosition]
            refine ⟨List.isEmpty_eq_false_iff.mp nonempty, ?_, batchFits⟩
            exact fun bytes member => Bool.eq_false_iff.mpr (List.any_eq_false.mp recordsFit bytes member)

private theorem holder_too_large_argument (active : Holder.State Logkeeper.Contract.Bytes)
    (first : Lsn) (batch : List Logkeeper.Contract.Bytes) {maximum : Nat}
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (refused : Holder.refusal active first batch = some (.tooLarge maximum)) :
    .exact (.tooLarge maximum) ∈ Logkeeper.Contract.Spec.argRefusals (limits active.genesis.params) first batch := by
  have size : (PayloadSize.byteSize : Logkeeper.Contract.Bytes → Nat) = List.length := funext sizeAgrees
  dsimp only [Holder.refusal] at refused
  split at refused
  · cases refused
  · split at refused
    · cases refused
    · split at refused
      · rename_i count
        cases refused
        simp [Logkeeper.Contract.Spec.argRefusals, Logkeeper.Contract.Spec.Scalar.argOk,
          Logkeeper.Contract.Spec.rejectWhen, Logkeeper.Contract.Spec.forbid, Logkeeper.Contract.maxBatchRecords, count]
      · split at refused
        · rename_i recordSize
          cases refused
          simp only [size] at recordSize
          have oversized := List.any_eq_true.mp recordSize
          simp [Logkeeper.Contract.Spec.argRefusals, Logkeeper.Contract.Spec.Scalar.argOk,
            Logkeeper.Contract.Spec.rejectWhen, Logkeeper.Contract.Spec.forbid, limits]
          exact .inr (.inl oversized)
        · split at refused
          · rename_i batchSize
            cases refused
            have oversized : 1 < batch.length ∧ active.genesis.params.maxBatchBytes < (batch.map List.length).sum := by
              simpa [size] using batchSize
            simp [Logkeeper.Contract.Spec.argRefusals, Logkeeper.Contract.Spec.Scalar.argOk,
              Logkeeper.Contract.Spec.rejectWhen, Logkeeper.Contract.Spec.forbid, limits, oversized]
          · repeat' split at refused
            all_goals cases refused

omit [PayloadSize Logkeeper.Contract.Bytes] in
private theorem projected_append_refusal_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (epoch first : Nat) (batch : List Logkeeper.Contract.Bytes)
    (error : Logkeeper.Contract.Error) (reason : Logkeeper.Contract.Refusal)
    (admissible : reason ∈ (Logkeeper.Contract.Spec.decide x.limits frame.before.state.stream
      frame.work.call.session (.append epoch first batch)).refusals)
    (matched : reason.matches frame.before.state.stream.head error = true)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err error)
    (definite : (Logkeeper.Contract.Response.err error).unknown = false)
    (fenceHint : Logkeeper.Contract.fenceHint x.calls frame.work.call epoch = true)
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have permitted : ((Logkeeper.Contract.Spec.decide x.limits frame.before.state.stream frame.work.call.session
      (.append epoch first batch)).refusals.any
      (Logkeeper.Contract.Refusal.matches frame.before.state.stream.head error)) = true := by
    exact List.any_eq_true.mpr ⟨reason, admissible, matched⟩
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, whole, op, returned, definite, permitted,
    Logkeeper.Contract.Mut.epoch, fenceHint, Logkeeper.Contract.guarded, inert]

/-- A Holder's exact size refusal is permitted at any ordinary placement
within the append call's window. -/
theorem projected_too_large_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (active : Holder.State Logkeeper.Contract.Bytes)
    (first : Lsn) (batch : List Logkeeper.Contract.Bytes) (maximum : Nat)
    (limitsMatch : x.limits = limits active.genesis.params)
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (refused : Holder.refusal active first batch = some (.tooLarge maximum))
    (op : frame.work.call.op = .mut (.append active.ballot.epoch first batch))
    (returned : frame.work.call.result = .err (.tooLarge maximum))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have reason := holder_too_large_argument active first batch sizeAgrees refused
  rw [← limitsMatch] at reason
  exact projected_append_refusal_ordinary x frame active.ballot.epoch first batch
    (.tooLarge maximum) (.exact (.tooLarge maximum)) (List.mem_append_left _ reason)
    (by simp [Logkeeper.Contract.Refusal.matches])
    op returned rfl (by simp [Logkeeper.Contract.fenceHint, returned]) whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- An empty append's Conflict is an argument refusal. Its recorded head
may come from the Holder's earlier committed view. -/
theorem projected_empty_append_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (epoch first reportedHead : Nat)
    (op : frame.work.call.op = .mut (.append epoch first []))
    (returned : frame.work.call.result = .err (.conflict reportedHead))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have reason : .emptyBatch ∈ Logkeeper.Contract.Spec.argRefusals x.limits first [] := by
    simp [Logkeeper.Contract.Spec.argRefusals, Logkeeper.Contract.Spec.Scalar.argOk,
      Logkeeper.Contract.Spec.forbid]
  exact projected_append_refusal_ordinary x frame epoch first [] (.conflict reportedHead) .emptyBatch
    (List.mem_append_left _ reason) rfl op returned rfl (by simp [Logkeeper.Contract.fenceHint, returned])
    whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
/-- A request exceeding the position range may report Conflict with the
confirmed head, independently of its overlap with the committed log. -/
theorem projected_append_overflow_ordinary (x : Observed) (frame : KernelFrame)
    (epoch first : Nat) (batch : List Bytes) (overflow : maxLsn ≤ first + batch.length - 1)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err (.conflict frame.before.state.stream.head))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have reason : .positionOverflow ∈ Spec.argRefusals x.limits first batch := by
    simp [Spec.argRefusals, Spec.forbid, overflow]
  exact projected_append_refusal_ordinary x frame epoch first batch (.conflict frame.before.state.stream.head)
    .positionOverflow (List.mem_append_left _ reason) (by simp [Refusal.matches]) op returned rfl
    (by simp [fenceHint, returned]) whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
/-- The projected session's write authority suffices to place a definite
Unauthorized append at its ordinary cut. -/
theorem projected_unauthorized_append_ordinary (x : Observed) (frame : KernelFrame)
    (epoch first : Nat) (batch : List Bytes) (denied : frame.work.call.session.mayWrite = false)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err .unauthorized)
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  let state := frame.before.state.stream
  let session := frame.work.call.session
  let stopped := (Spec.scan x.limits session epoch first state batch).2
  have rejects : (batch.isEmpty || !stopped.isEmpty) = true := by
    cases batch with
    | nil => rfl
    | cons bytes rest =>
      have refused : (Spec.scan x.limits session epoch first state (bytes :: rest)).2 ≠ [] := by
        intro scanned
        obtain ⟨_, _, admitted⟩ := scan_first scanned
        exact Bool.noConfusion (denied.symm.trans (put_facts admitted).authorized)
      simp [stopped, List.isEmpty_eq_false_iff.mpr refused]
  have reason : .exact .unauthorized ∈ (Spec.decide x.limits state session (.append epoch first batch)).refusals := by
    dsimp only [stopped] at rejects
    simp only [Spec.decide, Spec.decideAppend, rejects, ite_true, Spec.decideWith]
    apply List.mem_append_right
    apply List.mem_append_left
    cases state <;> simp [Spec.appendRefusals, Spec.absentRefusals, Spec.writerRefusals,
      Spec.rejectWhen, Spec.forbid, session, denied]
  exact projected_append_refusal_ordinary x frame epoch first batch .unauthorized (.exact .unauthorized)
    reason (by simp [Refusal.matches]) op returned rfl (by simp [fenceHint, returned]) whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- A confirmed floor justifies Trimmed for a nonempty append starting
below it. The exact floor in the reply is the projected current floor. -/
theorem projected_trimmed_append_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (epoch first : Nat)
    (batch : List Logkeeper.Contract.Bytes) (projection : frame.before.state.stream = .live live)
    (nonempty : batch ≠ []) (below : first < live.floor)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err (.trimmed live.floor))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have stopped : (Logkeeper.Contract.Spec.scan x.limits frame.work.call.session epoch first (.live live) batch).2 ≠ [] := by
    cases batch with
    | nil => exact False.elim (nonempty rfl)
    | cons bytes rest =>
      intro scanned
      obtain ⟨_, _, firstPut⟩ := Logkeeper.Contract.scan_first scanned
      exact (Nat.not_le_of_lt below) (Logkeeper.Contract.put_facts firstPut).bounds.1
  have reason : .exact (.trimmed live.floor) ∈ (Logkeeper.Contract.Spec.decide x.limits
      frame.before.state.stream frame.work.call.session (.append epoch first batch)).refusals := by
    simp [projection, Logkeeper.Contract.Spec.decide, Logkeeper.Contract.Spec.decideAppend,
      Logkeeper.Contract.Spec.decideWith, List.isEmpty_eq_false_iff.mpr stopped,
      Logkeeper.Contract.Spec.appendRefusals, Logkeeper.Contract.Spec.Scalar.belowFloor, Nat.blt_eq.mpr below,
      Logkeeper.Contract.Spec.rejectWhen, Logkeeper.Contract.Spec.forbid]
  exact projected_append_refusal_ordinary x frame epoch first batch (.trimmed live.floor) (.exact (.trimmed live.floor))
    reason (by simp [Logkeeper.Contract.Refusal.matches]) op returned rfl
    (by simp [Logkeeper.Contract.fenceHint, returned]) whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- An exact overlap disagreement in the confirmed cut justifies Conflict
with the head of that cut. The comparison includes each record's issuing epoch. -/
theorem projected_divergent_append_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (epoch first : Nat)
    (batch : List Logkeeper.Contract.Bytes) (index : Nat) (inside : index < batch.length)
    (overlap : first - 1 + index < frame.before.state.stream.head)
    (different : frame.before.state.stream.log[first - 1 + index]? ≠ some (epoch, batch[index]))
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err (.conflict frame.before.state.stream.head))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  exact projected_append_refusal_ordinary x frame epoch first batch
    (.conflict frame.before.state.stream.head) (.exact (.conflict frame.before.state.stream.head))
    (Logkeeper.Contract.divergence_conflicts inside overlap different)
    (by simp [Logkeeper.Contract.Refusal.matches]) op returned rfl
    (by simp [Logkeeper.Contract.fenceHint, returned]) whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
/-- A confirmed head justifies an exact Conflict for a nonempty append
starting at zero or leaving a gap. -/
theorem projected_append_gap_ordinary (x : Observed) (frame : KernelFrame)
    (live : Live) (epoch first : Nat) (batch : List Bytes)
    (projection : frame.before.state.stream = .live live) (nonempty : batch ≠ [])
    (invalid : live.head + 1 < first ∨ first = 0)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err (.conflict live.head))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have stopped : (Spec.scan x.limits frame.work.call.session epoch first (.live live) batch).2 ≠ [] := by
    cases batch with
    | nil => exact False.elim (nonempty rfl)
    | cons bytes rest =>
      intro completed
      obtain ⟨_, _, admitted⟩ := scan_first completed
      obtain ⟨_, positive, within⟩ := (put_facts admitted).bounds
      exact invalid.elim (fun gap => Nat.not_le_of_lt gap within) (Nat.ne_of_gt positive)
  have included : .exact (.conflict live.head) ∈ Spec.appendStateRefusals x.limits live first epoch batch := by
    dsimp only [Spec.appendStateRefusals]
    apply List.mem_append_left
    apply List.mem_append_left
    simp [Spec.rejectWhen, Spec.forbid]
    exact invalid.elim Or.inl (Or.inr ∘ Or.inl)
  have reason : .exact (.conflict live.head) ∈ (Spec.decide x.limits frame.before.state.stream
      frame.work.call.session (.append epoch first batch)).refusals := by
    simp [projection, Spec.decide, Spec.decideAppend, Spec.decideWith, List.isEmpty_eq_false_iff.mpr stopped,
      Spec.appendRefusals, included]
  exact projected_append_refusal_ordinary x frame epoch first batch (.conflict live.head) (.exact (.conflict live.head))
    reason (by simp [Refusal.matches]) op returned rfl
    (by simp [fenceHint, returned]) whole inert outsideAdoption

/-- Confirming a completely published Holder's entry cut and floor selects
the same records, authority and retention state used in its preflight. -/
theorem confirmed_holder_projection_exact {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {ballot : Ballot} {active : Holder.State Logkeeper.Contract.Bytes}
    (reached : Reachable g s) (held : HolderAt g s ballot active)
    (completelyPublished : active.issued.length ≤ Holder.published active)
    {history : List (Entry Logkeeper.Contract.Bytes)} (confirmed : Committed g s history)
    (sameCut : history.length = Holder.published active) {floor : Lsn} (sameFloor : floor = active.floor) :
    projectLive s history floor = projectLive s active.issued active.floor := by
  obtain ⟨width, publication⟩ := held.complete_publication completelyPublished
  have size := sameCut.trans width
  have sameHistory : history = active.issued := by
    rcases one_history reached confirmed publication with forward | backward
    · exact forward.eq_of_length size
    · exact (backward.eq_of_length size.symm).symm
  rw [sameHistory, sameFloor]

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
private theorem complete_append_scan_fits_quota (limits : Limits) (session : Session) (epoch : Nat)
    (live : Live) (first : Lsn) (batch : List Bytes)
    (adds : batch.drop (live.head + 1 - first) ≠ [])
    (completed : (Spec.scan limits session epoch first (.live live) batch).2 = []) :
    Spec.retained live.log live.floor live.head + ((batch.drop (live.head + 1 - first)).map List.length).sum ≤
      limits.quota := by
  induction batch generalizing live first with
  | nil => simp at adds
  | cons bytes rest ih =>
    obtain ⟨_, next, admitted⟩ := scan_first completed
    have facts := put_facts admitted
    have remaining : (Spec.scan limits session epoch (first + 1) next rest).2 = [] := by
      simpa [Spec.scan, admitted] using completed
    simp only [Spec.put, Spec.decidePut, decideWith_success] at admitted
    by_cases atTail : first = live.head + 1
    · let extended := Spec.addRecord live (epoch, bytes)
      have afterPut : next = .live extended := by simpa [atTail, extended] using admitted.2.2
      have absent : live.log[first - 1]? = none := by simp [atTail, Live.head]
      have checked := (List.append_eq_nil_iff.mp admitted.1).2
      unfold Spec.recordRefusals at checked
      have capacity := (List.append_eq_nil_iff.mp checked).2
      simp only [absent, ite_eq_left atTail] at capacity
      have oneFits := Nat.le_of_not_gt (of_decide_eq_false ((rejectWhen_nil _ _).mp
        (List.append_eq_nil_iff.mp capacity).2))
      have offset : live.floor - 1 ≤ live.log.length := by
        apply Nat.sub_le_iff_le_add.mpr
        simpa [Stream.floor, atTail, Live.head] using facts.bounds.1
      have longer : extended.head = live.head + 1 := by simp [extended, Spec.addRecord, Live.head]
      have retained : Spec.retained extended.log extended.floor extended.head =
          Spec.retained live.log live.floor live.head + bytes.length := by
        simp only [Spec.retained, extended, Spec.addRecord, Live.head, List.take_length]
        rw [List.drop_append_of_le_length offset, List.foldl_append]
        rfl
      cases rest with
      | nil => simpa [atTail] using oneFits
      | cons nextBytes more =>
        rw [afterPut] at remaining
        have fits := ih extended (first + 1) (by simp [longer, atTail]) remaining
        rw [retained] at fits
        simpa [longer, atTail, Nat.add_assoc] using fits
    · have unchanged : next = .live live := by simpa [atTail] using admitted.2.2
      rw [unchanged] at remaining
      have bound : first ≤ live.head + 1 := facts.bounds.2.2
      have inside := Nat.lt_of_le_of_ne bound atTail
      have dropOverlap : (bytes :: rest).drop (live.head + 1 - first) =
          rest.drop (live.head + 1 - (first + 1)) := by
        rw [show live.head + 1 - first = live.head + 1 - (first + 1) + 1 by
          rw [← Nat.sub_sub, Nat.sub_add_cancel (Nat.le_sub_of_add_le' inside)]]
        rfl
      rw [dropOverlap] at adds ⊢
      exact ih live (first + 1) adds remaining

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
/-- The retained bytes and a newly appended suffix together justify Full
at the confirmed cut. Matching overlap is charged only once. -/
theorem projected_full_append_ordinary (x : Observed) (frame : KernelFrame)
    (live : Live) (epoch first : Nat) (batch : List Bytes)
    (projection : frame.before.state.stream = .live live) (positive : 0 < first)
    (within : first ≤ live.head + 1) (adds : batch.drop (live.head + 1 - first) ≠ [])
    (exceeds : x.limits.quota < Spec.retained live.log live.floor live.head +
      ((batch.drop (live.head + 1 - first)).map List.length).sum)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err .full)
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have stopped : (Spec.scan x.limits frame.work.call.session epoch first (.live live) batch).2 ≠ [] := by
    intro completed
    exact (Nat.not_le_of_lt exceeds) (complete_append_scan_fits_quota _ _ _ _ _ _ adds completed)
  have room : live.head + 1 - first < batch.length := by
    exact Nat.lt_of_not_ge (fun covered => adds (List.drop_eq_nil_of_le covered))
  have remaining : live.log.length - (first - 1) = live.head + 1 - first := by
    change live.head - (first - 1) = live.head + 1 - first
    rw [← Nat.add_sub_add_right, Nat.sub_add_cancel positive]
  have overlap : ((live.log.drop (first - 1)).take batch.length).length = live.head + 1 - first := by
    simp only [List.length_take, List.length_drop, remaining, Nat.min_eq_right (Nat.le_of_lt room)]
  have included : .exact .full ∈ Spec.appendStateRefusals x.limits live first epoch batch := by
    dsimp only [Spec.appendStateRefusals]
    rw [overlap]
    apply List.mem_append_right
    simp [Spec.rejectWhen, Spec.forbid, Nat.ne_of_gt positive, within, adds]
    simpa only [List.map_drop] using exceeds
  have reason : .exact .full ∈ (Spec.decide x.limits frame.before.state.stream frame.work.call.session
      (.append epoch first batch)).refusals := by
    simp [projection, Spec.decide, Spec.decideAppend, Spec.decideWith, List.isEmpty_eq_false_iff.mpr stopped,
      Spec.appendRefusals, included]
  exact projected_append_refusal_ordinary x frame epoch first batch .full (.exact .full)
    reason (by simp [Refusal.matches]) op returned rfl (by simp [fenceHint, returned]) whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
private theorem append_past_end_refusal (contractLimits : Logkeeper.Contract.Limits)
    (live : Logkeeper.Contract.Live) (session : Logkeeper.Contract.Session) (epoch first size : Nat)
    (batch : List Logkeeper.Contract.Bytes) (ended : live.ended = some size)
    (positive : 0 < first) (nonempty : batch ≠ []) (pastEnd : live.head < first + batch.length - 1) :
    .exact (.ended size) ∈ (Logkeeper.Contract.Spec.decide contractLimits (.live live) session
      (.append epoch first batch)).refusals := by
  have count := List.length_pos_iff.mpr nonempty
  rw [Nat.sub_add_comm positive] at pastEnd
  have stopped : (Logkeeper.Contract.Spec.scan contractLimits session epoch first (.live live) batch).2 ≠ [] := by
    intro scanned
    have last := Logkeeper.Contract.scan_exact scanned (batch.length - 1) (by omega)
    have final := Logkeeper.Contract.scan_progress
      (Logkeeper.Contract.scan_last_mem contractLimits session epoch first (.live live) batch)
    have unchanged := (final.1.terminal size ended).2
    dsimp only at last
    rw [unchanged] at last
    have inside := (List.getElem?_eq_some_iff.mp last).choose
    change first - 1 + (batch.length - 1) < live.head at inside
    have lastPosition : first - 1 + (batch.length - 1) + 1 = first - 1 + batch.length := by
      rw [Nat.add_assoc, Nat.sub_add_cancel count]
    rw [← lastPosition] at pastEnd
    exact (Nat.not_lt_of_ge (Nat.le_of_lt_succ pastEnd)) inside
  have remaining : live.head - (first - 1) < batch.length := by
    by_cases within : first - 1 ≤ live.head
    · exact Nat.sub_lt_left_of_lt_add within pastEnd
    · rw [Nat.sub_eq_zero_of_le (Nat.le_of_lt (Nat.lt_of_not_ge within))]
      exact count
  have added : min batch.length (live.log.length - (first - 1)) < batch.length :=
    Nat.lt_of_le_of_lt (Nat.min_le_right _ _) remaining
  have includes : .exact (.ended size) ∈
      Logkeeper.Contract.Spec.appendStateRefusals contractLimits live first epoch batch := by
    simp [Logkeeper.Contract.Spec.appendStateRefusals, ended]
    exact .inr (.inl added)
  simp [Logkeeper.Contract.Spec.decide, Logkeeper.Contract.Spec.decideAppend, Logkeeper.Contract.Spec.decideWith,
    List.isEmpty_eq_false_iff.mpr stopped, Logkeeper.Contract.Spec.appendRefusals, includes]

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- The terminal cut suffices to place a definite Ended append that would
extend the stream. Its terminal size stays stable across successor ballots. -/
theorem projected_ended_append_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (epoch first size : Nat)
    (batch : List Logkeeper.Contract.Bytes) (projection : frame.before.state.stream = .live live)
    (ended : live.ended = some size) (positive : 0 < first) (nonempty : batch ≠ [])
    (pastEnd : live.head < first + batch.length - 1)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .err (.ended size))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have reason := append_past_end_refusal x.limits live frame.work.call.session epoch first size batch
    ended positive nonempty pastEnd
  rw [← projection] at reason
  exact projected_append_refusal_ordinary x frame epoch first batch (.ended size) (.exact (.ended size))
    reason (by simp [Logkeeper.Contract.Refusal.matches]) op returned rfl
    (by simp [Logkeeper.Contract.fenceHint, returned]) whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
private theorem committed_end_at_tip {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {g : Genesis} {s : System Payload} (reached : Reachable g s)
    {history : List (Entry Payload)} (committed : Committed g s history)
    {size : Lsn} (terminal : endSize (links history) = some size) :
    endSize (links (committedTip reached)) = some size := by
  obtain ⟨suffix, extended⟩ := (committed_tip_spec reached).2 _ committed
  rw [← extended, links_append, endSize_append, terminal] <;> rfl

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- The classifier's terminal premise follows from each matched Keeper
delivery. CR2 then supplies either a refusal quorum or the committed End. -/
theorem projected_definite_refusal_from_deliveries {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {g : Genesis} {s : System Payload} (reached : Reachable g s) {members : List KeeperId} (distinct : members.Nodup)
    {votes : KeeperId → Option Logkeeper.Contract.AggregatedRefusal}
    (matched : ∀ keeper ∈ members, ∀ size, votes keeper = some (.ended size) →
      ∃ (d : Delivery Payload), d ∈ s.delivered ∧ d.message.context.keeper = keeper ∧ d.answer = .ended size)
    {reason : Logkeeper.Contract.AggregatedRefusal} (tally : Logkeeper.Contract.RefusalTally members votes reason) :
    Logkeeper.Contract.RefusalEvidence members votes (fun _ => endSize (links (committedTip reached))) reason := by
  apply Logkeeper.Contract.definite_classification distinct _ tally
  intro keeper member size endedVote
  obtain ⟨delivery, recorded, _, answered⟩ := matched keeper member size endedVote
  obtain ⟨_, committed, terminal⟩ := ended_reply_definite reached recorded answered
  exact committed_end_at_tip reached committed terminal

/-- A Holder's Ended append remains valid at the committed tip after later
keeper actions, including a new seal on the terminal stream. -/
theorem projected_holder_ended_reply_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) {g : Genesis} {source current : System Logkeeper.Contract.Bytes}
    {ballot : Ballot} {active : Holder.State Logkeeper.Contract.Bytes}
    (reached : Reachable g source) (later : Steps g source current)
    (held : HolderAt g source ballot active) (ticket first size floor : Nat) (batch : List Logkeeper.Contract.Bytes)
    (done : (Holder.submit active ticket first batch).2 = [.resolve ticket (.refused (.ended size))])
    (op : frame.work.call.op = .mut (.append active.ballot.epoch first batch))
    (returned : frame.work.call.result = .err (.ended size))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) :
    let atCut : Reachable g current := ⟨reached.1, reached.2.append later⟩
    frame.before.state.stream = .live (projectLive current (committedTip atCut) floor) → frame.Ordinary x := by
  intro atCut projection
  obtain ⟨committed, terminal, positive, nonempty, extendsHead⟩ :=
    holder_ended_append_committed held ticket first batch done
  have sizeBefore : Holder.head active = size := committed_end_head reached committed terminal
  have tip := committed_tip_spec atCut
  have marker := committed_end_at_tip atCut (committed_stable committed later) terminal
  let live := projectLive current (committedTip atCut) floor
  have sizeAfter : live.head = size := by
    change (projectRecords 0 (committedTip atCut)).length = size
    rw [records_projection_length]
    exact committed_end_head atCut tip.1 marker
  exact projected_ended_append_ordinary x frame live active.ballot.epoch first size batch projection marker
    positive nonempty (by simpa only [sizeAfter, sizeBefore] using extendsHead) op returned whole inert outsideAdoption

omit [PayloadSize Logkeeper.Contract.Bytes] in
private theorem acknowledged_records_extend {earlier later : Logkeeper.Contract.Stream} {epoch first : Nat}
    {batch : List Logkeeper.Contract.Bytes} (ordered : earlier.log <+: later.log)
    (before : Logkeeper.Contract.acknowledgedRecords earlier epoch first batch = true) :
    Logkeeper.Contract.acknowledgedRecords later epoch first batch = true := by
  let offset := first - 1
  have original : ((earlier.log.drop offset).take batch.length) = batch.map (epoch, ·) := of_decide_eq_true before
  have enough : batch.length ≤ (earlier.log.drop offset).length := by
    have length := congrArg List.length original
    rw [List.length_map] at length
    exact length ▸ List.length_take_le' _ _
  have tails : earlier.log.drop offset <+: later.log.drop offset := by
    obtain ⟨suffix, extension⟩ := ordered
    rw [← extension, List.drop_append]
    exact List.prefix_append _ _
  apply decide_eq_true
  change ((later.log.drop offset).take batch.length) = _
  rw [← take_of_prefix tails enough]
  exact original

/-- A later Seal covers every earlier chosen append and preserves the epoch
on those records, even when it adopts them under a new holder. -/
theorem projected_seal_keeps_prior_ack {g : Genesis} {s : System Logkeeper.Contract.Bytes} {earlier later : Ballot}
    {history installed : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (chosen : Chosen g s earlier history) (seeds : s.seed later = some installed) (newer : earlier.epoch < later.epoch)
    (oldFloor newFloor first : Nat) (batch : List Logkeeper.Contract.Bytes)
    (acknowledged : Logkeeper.Contract.acknowledgedRecords (.live (projectLive s history oldFloor))
      earlier.epoch first batch = true) :
    Logkeeper.Contract.acknowledgedRecords (.live (projectLive s installed newFloor))
      earlier.epoch first batch = true := by
  have covers := (seal_covers reached seeds chosen newer).trans (List.dropLast_prefix installed)
  exact acknowledged_records_extend (earlier := .live (projectLive s history oldFloor))
    (records_projection_prefix covers 0) acknowledged

/-- Exact, stable projection for the latest Seal in a committed cut. -/
theorem projectSeal_exact {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (epoch size proposal : Nat) (tenure : Tenure)
    (last : latestSeal history = some (.seal epoch size proposal tenure))
    {ballot : Ballot} {seed : List (Entry Logkeeper.Contract.Bytes)} (issued : s.seed ballot = some seed)
    (marker : (Link.seal epoch size proposal tenure).isSeal ballot = true) :
    projectSeal s history = some (epoch, holder ballot) := by
  classical
  have found : ∃ owner install, s.seed owner = some install ∧
      (Link.seal epoch size proposal tenure).isSeal owner = true := ⟨ballot, seed, issued, marker⟩
  unfold projectSeal
  rw [last]
  simp only [dite_eq_left found]
  obtain ⟨_, selected, binds⟩ := Classical.choose_spec found
  rw [seal_link_has_one_owner reached selected issued epoch size proposal tenure binds marker]

theorem committed_seal_projection {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (epoch size proposal : Nat) (tenure : Tenure)
    (last : latestSeal history = some (.seal epoch size proposal tenure)) :
    ∃ ballot seed, s.seed ballot = some seed ∧ (Link.seal epoch size proposal tenure).isSeal ballot = true ∧
      projectSeal s history = some (epoch, holder ballot) := by
  have included := List.mem_reverse.mp (List.mem_of_find?_eq_some last)
  obtain ⟨owner, seed, issued, binds⟩ := committed_seal_owner reached committed epoch size proposal tenure included
  exact ⟨owner, seed, issued, binds, projectSeal_exact reached epoch size proposal tenure last issued binds⟩

/-- Replaying an earlier committed cut at a later point preserves its
authority, even after a higher seal, crash or wipe. -/
theorem project_committed_cut_stable {g : Genesis} {s t : System Logkeeper.Contract.Bytes}
    {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (later : Steps g s t) (floor : Lsn) :
    projectLive t history floor = projectLive s history floor := by
  cases last : latestSeal history with
  | none => simp [projectLive, projectSeal, last]
  | some link =>
    cases link with
    | reconfigure | end_ => simp [projectLive, projectSeal, last]
    | «seal» epoch size proposal tenure =>
      obtain ⟨ballot, _, installed, matching, before⟩ :=
        committed_seal_projection reached committed epoch size proposal tenure last
      have after := projectSeal_exact ⟨reached.1, reached.2.append later⟩ epoch size proposal tenure
        last (later.seed_stable installed) matching
      simp [projectLive, before, after]

/-- Installing the ballot adds authority at the inherited cut. The records,
floor, and terminal size remain those of that cut. -/
theorem project_own_seal_cut {g : Genesis} {s : System Logkeeper.Contract.Bytes} {b : Ballot}
    (reached : Reachable g s) (history : List (Entry Logkeeper.Contract.Bytes)) (floor : Lsn)
    (installed : s.seed b = some (history ++ [.link (ownSeal b history)])) :
    projectLive s (history ++ [.link (ownSeal b history)]) floor =
      {projectLive s history floor with sealed := some (b.epoch, holder b)} := by
  have sameRecords : projectRecords 0 (history ++ [.link (ownSeal b history)]) = projectRecords 0 history := by
    rw [projectRecords_append]
    exact List.append_nil _
  have ended : endSize (links (history ++ [.link (ownSeal b history)])) = endSize (links history) := by
    rw [links_append, endSize_append]
    exact Option.or_none
  have last : latestSeal (history ++ [.link (ownSeal b history)]) =
      some (.seal b.epoch (records history).length b.proposal b.tenure) := by
    simp [latestSeal, links, Entry.link?, ownSeal]
  have ballot : (Link.seal b.epoch (records history).length b.proposal b.tenure).isSeal b = true := by
    simp [Link.isSeal]
  have authority := projectSeal_exact reached b.epoch (records history).length b.proposal b.tenure last installed ballot
  simp only [projectLive, sameRecords, ended, authority]

/-- The tape's Seal atom changes the authority at the exact committed cut,
including when a later recovery was the first to commit that Seal. -/
theorem project_committed_seal_cut {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    (reached : Reachable g s) (history : List (Entry Logkeeper.Contract.Bytes))
    (epoch size proposal floor : Nat) (tenure : Tenure)
    (committed : Committed g s (history ++ [.link (.seal epoch size proposal tenure)])) :
    ∃ owner, Link.seal epoch size proposal tenure = ownSeal owner history ∧
      projectLive s (history ++ [.link (.seal epoch size proposal tenure)]) floor =
        {projectLive s history floor with sealed := some (epoch, holder owner)} := by
  obtain ⟨owner, installed, own⟩ := committed_seal_cut_is_seed reached history epoch size proposal tenure committed
  have epochOf : epoch = owner.epoch := congrArg Link.epoch own
  refine ⟨owner, own, ?_⟩
  rw [own] at installed ⊢
  rw [epochOf]
  exact project_own_seal_cut reached history floor installed

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- Publishing a reconfiguration changes only the communication route. It
adds no public operation to the contract tape. -/
theorem project_reconfigure_cut (s : System Logkeeper.Contract.Bytes)
    (history : List (Entry Logkeeper.Contract.Bytes)) (destination : Holder.Destination)
    (epoch size floor : Nat) :
    projectLive s (history ++ [.link (destination.link epoch size)]) floor = projectLive s history floor := by
  have sameRecords : projectRecords 0 (history ++ [.link (destination.link epoch size)]) =
      projectRecords 0 history := by
    rw [projectRecords_append]
    exact List.append_nil _
  have sameSeal : latestSeal (history ++ [.link (destination.link epoch size)]) = latestSeal history := by
    rw [latestSeal, links_append, List.reverse_append]
    rfl
  have sameEnd : endSize (links (history ++ [.link (destination.link epoch size)])) =
      endSize (links history) := by
    rw [links_append, endSize_append]
    exact Option.or_none
  simp only [projectLive, projectSeal, sameRecords, sameSeal, sameEnd]

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- Committing End changes only the terminal field at its existing LSN. -/
theorem project_end_cut (s : System Logkeeper.Contract.Bytes) (history : List (Entry Logkeeper.Contract.Bytes))
    (epoch size floor : Nat) (openStream : endSize (links history) = none) :
    projectLive s (history ++ [.link (.end_ epoch size)]) floor =
      {projectLive s history floor with ended := some size} := by
  have sameRecords : projectRecords 0 (history ++ [.link (.end_ epoch size)]) = projectRecords 0 history := by
    rw [projectRecords_append]
    exact List.append_nil _
  have sameSeal : latestSeal (history ++ [.link (.end_ epoch size)]) = latestSeal history := by
    rw [latestSeal, links_append, List.reverse_append]
    rfl
  have ended : endSize (links (history ++ [.link (.end_ epoch size)])) = some size := by
    rw [links_append, endSize_append, openStream]
    rfl
  simp only [projectLive, projectSeal, sameRecords, sameSeal, ended]

/-- A chosen End supplies its exact size and has an open preceding cut. -/
theorem project_committed_end_cut {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    (reached : Reachable g s) (history : List (Entry Logkeeper.Contract.Bytes))
    (epoch size floor : Nat) (committed : Committed g s (history ++ [.link (.end_ epoch size)])) :
    (projectLive s history floor).log.length = size ∧ (projectLive s history floor).ended = none ∧
      projectLive s (history ++ [.link (.end_ epoch size)]) floor =
        {projectLive s history floor with ended := some size} := by
  have valid := committed_last_link_valid reached committed
  exact ⟨(records_projection_length history 0).trans valid.1.symm, valid.2.2,
    project_end_cut s history epoch size floor valid.2.2⟩

/-- A durable End belongs to the same authority that the contract projects
at the open cut immediately before it. -/
theorem project_committed_end_owner {g : Genesis} {s : System Logkeeper.Contract.Bytes} {ballot : Ballot}
    (reached : Reachable g s) (history : List (Entry Logkeeper.Contract.Bytes)) (epoch size : Nat)
    (committed : Chosen g s ballot (history ++ [.link (.end_ epoch size)])) :
    ∃ owner, owner.epoch = epoch ∧ projectSeal s history = some (epoch, holder owner) := by
  obtain ⟨owner, _, installed, prior, issued, actualEpoch⟩ := committed_end_issuer reached history epoch size committed
  have basis := (List.prefix_append history [.link (.end_ epoch size)]).trans issued
  obtain ⟨adopted, exactSeal⟩ := latest_seal_of_seeded_prefix reached installed prior basis
  have owned : (ownSeal owner adopted).isSeal owner = true := by simp [ownSeal, Link.isSeal]
  have authority := projectSeal_exact reached owner.epoch (records adopted).length owner.proposal
    owner.tenure exactSeal installed owned
  exact ⟨owner, actualEpoch, actualEpoch ▸ authority⟩

/-- Put at a holder's next committed LSN adds its bytes under the current Seal. -/
theorem project_record_cut {g : Genesis} {s : System Logkeeper.Contract.Bytes} {b : Ballot}
    {seed history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (installed : s.seed b = some seed) (afterSeal : seed <+: history) (issued : history <+: s.issued b)
    (bytes : Logkeeper.Contract.Bytes) (floor : Lsn) :
    projectLive s (history ++ [.record bytes]) floor =
      Logkeeper.Contract.Spec.addRecord (projectLive s history floor) (b.epoch, bytes) := by
  have record := project_appended_records reached installed afterSeal issued [bytes]
  have sameLinks : links (history ++ [.record bytes]) = links history := by
    rw [links_append]
    exact List.append_nil _
  have sameSeal : latestSeal (history ++ [.record bytes]) = latestSeal history := by
    unfold latestSeal
    rw [sameLinks]
  simp only [List.map_cons, List.map_nil] at record
  simp only [projectLive, Logkeeper.Contract.Spec.addRecord, record, projectSeal, sameSeal, sameLinks]

/-- The record's contract epoch comes from the ballot that issued it, even
when a later ballot's keeper receipt completes the commit. -/
theorem project_committed_record_cut {g : Genesis} {s : System Logkeeper.Contract.Bytes} {ballot : Ballot}
    (reached : Reachable g s) (history : List (Entry Logkeeper.Contract.Bytes))
    (bytes : Logkeeper.Contract.Bytes) (floor : Lsn)
    (committed : Chosen g s ballot (history ++ [.record bytes])) :
    ∃ owner, owner.epoch ≤ ballot.epoch ∧
      projectSeal s history = some (owner.epoch, holder owner) ∧
      projectLive s (history ++ [.record bytes]) floor =
        Logkeeper.Contract.Spec.addRecord (projectLive s history floor) (owner.epoch, bytes) := by
  obtain ⟨owner, seed, installed, sealed, issued, age⟩ := committed_record_issuer reached history bytes committed
  have basis := (List.prefix_append history [.record bytes]).trans issued
  obtain ⟨adopted, exactSeal⟩ := latest_seal_of_seeded_prefix reached installed sealed basis
  have addressed : (ownSeal owner adopted).isSeal owner = true := by simp [ownSeal, Link.isSeal]
  have authority := projectSeal_exact reached owner.epoch (records adopted).length owner.proposal
    owner.tenure exactSeal installed addressed
  exact ⟨owner, age, authority, project_record_cut reached installed sealed basis bytes floor⟩

/-- Each visible committed entry has a matching earlier driver event.
Reconfiguration is internal and consumes no public call. -/
inductive DriverEntryOrigin [PayloadSize Logkeeper.Contract.Bytes] {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) (point : Nat)
    (basis : List (Entry Logkeeper.Contract.Bytes)) : Entry Logkeeper.Contract.Bytes → Prop where
  | record (owner : Ballot) (invoked : Nat) (payload : Logkeeper.Contract.Bytes)
      (earlier : invoked < point) (issuer : (latestSeal basis).any (Link.isSeal owner) = true)
      (issue : AppendIssueAt (timeline.state invoked) (timeline.state (invoked + 1)) owner basis.length payload) :
      DriverEntryOrigin timeline point basis (.record payload)
  | seal (owner : Ballot) (invoked epoch size proposal : Nat) (tenure : Tenure)
      (earlier : invoked < point) (issuer : Link.seal epoch size proposal tenure = ownSeal owner basis)
      (issue : SeedIssueAt g (timeline.state invoked) (timeline.state (invoked + 1)) owner
        (basis ++ [.link (.seal epoch size proposal tenure)])) :
      DriverEntryOrigin timeline point basis (.link (.seal epoch size proposal tenure))
  | endStream (owner : Ballot) (invoked epoch size : Nat)
      (earlier : invoked < point) (issuer : owner.epoch = epoch)
      (issue : EndIssueAt (timeline.state invoked) (timeline.state (invoked + 1)) owner basis.length size) :
      DriverEntryOrigin timeline point basis (.link (.end_ epoch size))
  | reconfigure (epoch size slot : Nat) (member : Member) (zone : Zone) (rosterAt : Nat) :
      DriverEntryOrigin timeline point basis (.link (.reconfigure epoch size slot member zone rosterAt))

/-- The substeps of an atomic keeper delivery have exact Writer origins
from the actual preceding execution, even when one delivery adopts a batch. -/
theorem driver_commit_entry_origin
    {g : Genesis} (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    {point ordinal : Nat} (inside : point < timeline.stop)
    (newEntry : (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal <
      (timeline.tipAt (point + 1) inside).length) :
    let basis := timeline.eventCut point ordinal inside
    let entry := (timeline.tipAt (point + 1) inside)[
      (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal]
    DriverEntryOrigin timeline point basis entry := by
  dsimp only
  have extended := timeline.event_cut_step point ordinal inside newEntry
  generalize which : (timeline.tipAt (point + 1) inside)[
    (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal] = entry at extended ⊢
  cases entry with
  | record payload =>
    obtain ⟨owner, invoked, earlier, issuer, ⟨issue⟩⟩ :=
      timeline.committed_record_issue inside newEntry extended
    exact .record owner invoked payload earlier issuer issue
  | link link =>
    cases link with
    | «seal» epoch size proposal tenure =>
      obtain ⟨owner, invoked, earlier, issuer, ⟨issue⟩⟩ :=
        timeline.committed_seal_issue inside newEntry extended
      exact .seal owner invoked epoch size proposal tenure earlier issuer issue
    | end_ epoch size =>
      obtain ⟨owner, invoked, earlier, issuer, ⟨issue⟩⟩ :=
        timeline.committed_end_issue inside newEntry extended
      exact .endStream owner invoked epoch size earlier issuer issue
    | reconfigure epoch size slot member zone rosterAt =>
      exact .reconfigure epoch size slot member zone rosterAt

/-- The first driver event that commits the entry at this index. -/
noncomputable def committedEntryEvent {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) {horizon : Nat} (bounded : horizon ≤ timeline.stop)
    (index : Fin (timeline.tipAt horizon bounded).length) :
    {point : Fin horizon //
      let inside := Nat.lt_of_lt_of_le point.isLt bounded
      (timeline.tipAt point.val (Nat.le_of_lt inside)).length ≤ index.val ∧
        index.val < (timeline.tipAt (point.val + 1) inside).length} := by
  have found : Nonempty {point : Fin horizon //
      let inside := Nat.lt_of_lt_of_le point.isLt bounded
      (timeline.tipAt point.val (Nat.le_of_lt inside)).length ≤ index.val ∧
        index.val < (timeline.tipAt (point.val + 1) inside).length} := by
    obtain ⟨point, prior, absent, present⟩ := timeline.first_commit bounded index.isLt
    exact ⟨⟨⟨point, prior⟩, absent, present⟩⟩
  exact Classical.choice found

/-- The cut after the entry is chosen. An event that commits a suffix
appears once per newly committed entry at increasing ordinals. -/
noncomputable def committedEntryCut {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) {horizon : Nat} (bounded : horizon ≤ timeline.stop)
    (index : Fin (timeline.tipAt horizon bounded).length) : Nat × Nat :=
  let event := (committedEntryEvent timeline bounded index).val
  (event.val, index.val - (timeline.tipAt event.val
    (Nat.le_trans (Nat.le_of_lt event.isLt) bounded)).length + 1)

/-- Walking the final committed tip visits all of its commit cuts in
chronological order, including entries adopted in the same delivery. -/
theorem committedEntryCuts_ordered {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) {horizon : Nat} (bounded : horizon ≤ timeline.stop) :
    ((List.finRange (timeline.tipAt horizon bounded).length).map
      (committedEntryCut timeline bounded)).Pairwise (fun left right =>
        left.1 < right.1 ∨ (left.1 = right.1 ∧ left.2 < right.2)) := by
  rw [List.pairwise_map]
  apply (List.pairwise_lt_finRange _).imp
  intro left right ordered
  let first := committedEntryEvent timeline bounded left
  let second := committedEntryEvent timeline bounded right
  have firstInside := Nat.lt_of_lt_of_le first.val.isLt bounded
  have secondInside := Nat.lt_of_lt_of_le second.val.isLt bounded
  rcases timeline.first_commits_ordered ordered firstInside secondInside first.property.1 second.property.2 with
    earlier | ⟨same, ordinal⟩
  · exact .inl earlier
  · exact .inr ⟨same, Nat.succ_lt_succ ordinal⟩

/-- The selected coordinate exposes this entry for the first time and links
it to its actual origin event. -/
theorem committedEntryCut_has_origin {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) {horizon : Nat} (bounded : horizon ≤ timeline.stop)
    (index : Fin (timeline.tipAt horizon bounded).length) :
    let event := committedEntryEvent timeline bounded index
    let inside := Nat.lt_of_lt_of_le event.val.isLt bounded
    let cut := committedEntryCut timeline bounded index
    let final := timeline.tipAt horizon bounded
    let basis := final.take index.val
    let entry := final[index.val]
    timeline.eventCut cut.1 (cut.2 - 1) inside = basis ∧
      timeline.eventCut cut.1 cut.2 inside = basis ++ [entry] ∧
      DriverEntryOrigin timeline cut.1 basis entry := by
  let event := committedEntryEvent timeline bounded index
  let point := event.val.val
  have inside := Nat.lt_of_lt_of_le event.val.isLt bounded
  let ordinal := index.val - (timeline.tipAt point (Nat.le_of_lt inside)).length
  have coordinate : (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal = index.val :=
    Nat.add_sub_of_le event.property.1
  have newEntry : (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal <
      (timeline.tipAt (point + 1) inside).length := by
    rw [coordinate]
    exact event.property.2
  have growth := timeline.tip_grows (Nat.succ_le_of_lt event.val.isLt) bounded
  let final := timeline.tipAt horizon bounded
  have basis : timeline.eventCut point ordinal inside = final.take index.val := by
    unfold DriverTimeline.eventCut
    rw [coordinate]
    exact take_of_prefix growth (Nat.le_of_lt event.property.2)
  have exactEntry : (timeline.tipAt (point + 1) inside)[
      (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal] = final[index.val] := by
    rw [growth.getElem newEntry]
    have inRange : (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal < final.length := by
      rw [coordinate]
      exact index.isLt
    have same := congrArg (fun i => final[i]?) coordinate
    rw [List.getElem?_eq_getElem inRange, List.getElem?_eq_getElem index.isLt] at same
    exact Option.some.inj same
  have post := timeline.event_cut_step point ordinal inside newEntry
  have origin := driver_commit_entry_origin timeline inside newEntry
  rw [basis, exactEntry] at post origin
  change timeline.eventCut point (ordinal + 1 - 1) inside = final.take index.val ∧
    timeline.eventCut point (ordinal + 1) inside = final.take index.val ++ [final[index.val]] ∧
    DriverEntryOrigin timeline point (final.take index.val) final[index.val]
  rw [Nat.add_sub_cancel]
  exact ⟨basis, post, origin⟩

/-- Every committed entry of a finite execution, including a recovered one,
has an attributed event and ordinal before the horizon. -/
theorem committed_entry_origin_at_horizon
    {g : Genesis} (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    {horizon index : Nat} (bounded : horizon ≤ timeline.stop) {entry : Entry Logkeeper.Contract.Bytes}
    (stored : (timeline.tipAt horizon bounded)[index]? = some entry) :
    ∃ (point : Nat) (prior : point < horizon) (ordinal : Nat),
      let inside := Nat.lt_of_lt_of_le prior bounded
      let basis := (timeline.tipAt horizon bounded).take index
      (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal = index ∧
        timeline.eventCut point ordinal inside = basis ∧
        timeline.eventCut point (ordinal + 1) inside = basis ++ [entry] ∧
        DriverEntryOrigin timeline point basis entry := by
  obtain ⟨indexPresent, value⟩ := List.getElem?_eq_some_iff.mp stored
  let boundedIndex : Fin (timeline.tipAt horizon bounded).length := ⟨index, indexPresent⟩
  let event := committedEntryEvent timeline bounded boundedIndex
  let point := event.val.val
  have inside := Nat.lt_of_lt_of_le event.val.isLt bounded
  let ordinal := index - (timeline.tipAt point (Nat.le_of_lt inside)).length
  have coordinate : (timeline.tipAt point (Nat.le_of_lt inside)).length + ordinal = index :=
    Nat.add_sub_of_le event.property.1
  have attributed := committedEntryCut_has_origin timeline bounded boundedIndex
  change timeline.eventCut point (ordinal + 1 - 1) inside = (timeline.tipAt horizon bounded).take index ∧
    timeline.eventCut point (ordinal + 1) inside = (timeline.tipAt horizon bounded).take index ++
      [(timeline.tipAt horizon bounded)[index]] ∧
    DriverEntryOrigin timeline point ((timeline.tipAt horizon bounded).take index)
      (timeline.tipAt horizon bounded)[index] at attributed
  rw [Nat.add_sub_cancel, value] at attributed
  exact ⟨point, event.val.isLt, ordinal, coordinate, attributed⟩

/-- A chosen record retains the precise original Append and byte offset,
even when another ballot's install first commits it. -/
theorem committed_record_input_at_cut {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) {horizon : Nat} (bounded : horizon ≤ timeline.stop)
    (index : Fin (timeline.tipAt horizon bounded).length) (bytes : Logkeeper.Contract.Bytes)
    (stored : (timeline.tipAt horizon bounded)[index.val] = .record bytes) :
    let cut := committedEntryCut timeline bounded index
    let basis := (timeline.tipAt horizon bounded).take index.val
    ∃ (invoked : Nat) (owner : Ballot)
      (issue : AppendIssueAt (timeline.state invoked) (timeline.state (invoked + 1)) owner basis.length bytes),
      invoked < cut.1 ∧ (latestSeal basis).any (Link.isSeal owner) = true ∧
      issue.batch[Holder.head issue.holder + 1 - issue.first + (basis.length - issue.holder.issued.length)]? =
        some bytes := by
  let cut := committedEntryCut timeline bounded index
  let basis := (timeline.tipAt horizon bounded).take index.val
  have origin : DriverEntryOrigin timeline cut.1 basis (.record bytes) := by
    rw [← stored]
    exact (committedEntryCut_has_origin timeline bounded index).2.2
  cases origin with
  | record owner invoked payload earlier issuer issue =>
    refine ⟨invoked, owner, issue, earlier, issuer, ?_⟩
    simpa only [List.getElem?_drop] using issue.input

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
private theorem split_append_put_at (limits : Limits) (call : Call)
    {epoch first offset : Nat} {batch : List Bytes} {payload : Bytes}
    (op : call.op = .mut (.append epoch first batch))
    (kind : call.result.unknown = true ∨ call.acknowledges.isSome = true)
    (valid : Spec.argOk limits first batch = true) (stored : batch[offset]? = some payload) :
    (splitCall limits call)[offset]? = some (.put epoch (first + offset) payload) := by
  let puts := (batch.zipIdx first).map (fun (bytes, position) => Atom.put epoch position bytes)
  have exactPut : puts[offset]? = some (.put epoch (first + offset) payload) := by
    simp [puts, List.getElem?_map, List.getElem?_zipIdx, stored]
  have within : offset < puts.length := (List.getElem?_eq_some_iff.mp exactPut).1
  cases unknown : call.result.unknown with
  | true => simpa [splitCall, op, unknown, valid, puts] using exactPut
  | false =>
    have acknowledged := kind.resolve_left (by simp [unknown])
    have trimmed : (puts ++ [.acknowledge])[offset]? = puts[offset]? := List.getElem?_append_left within
    simpa [splitCall, op, unknown, acknowledged, valid, puts] using trimmed.trans exactPut

open Logkeeper.Contract in
/-- The selected commit cut identifies the original Append's corresponding
contract put. Its shell attribution supplies the exact call and window. -/
theorem committed_record_tracks_contract_atom {g : Genesis}
    (timeline : DriverTimeline g Bytes) (x : Observed) {horizon : Nat} (bounded : horizon ≤ timeline.stop)
    (index : Fin (timeline.tipAt horizon bounded).length) (bytes : Bytes)
    (stored : (timeline.tipAt horizon bounded)[index.val] = .record bytes)
    (recorded : ∀ invoked owner
      (issue : AppendIssueAt (timeline.state invoked) (timeline.state (invoked + 1)) owner
        ((timeline.tipAt horizon bounded).take index.val).length bytes),
      ∃ call ∈ x.calls, call.invocation ≤ invoked ∧ call.session.holder = holder owner ∧
        call.op = .mut (.append owner.epoch issue.first issue.batch) ∧
        (call.result.unknown = true ∨ call.acknowledges.isSome = true) ∧
        Spec.argOk x.limits issue.first issue.batch = true) :
    let cut := committedEntryCut timeline bounded index
    ∃ call ∈ x.calls, ∃ owner : Ballot, ∃ first offset : Nat,
      call.invocation < cut.1 ∧ call.session.holder = holder owner ∧
        (splitCall x.limits call)[offset]? = some (.put owner.epoch (first + offset) bytes) := by
  obtain ⟨invoked, owner, issue, before, _, input⟩ := committed_record_input_at_cut timeline bounded index bytes stored
  obtain ⟨call, present, started, authorized, operation, kind, valid⟩ := recorded invoked owner issue
  exact ⟨call, present, owner, issue.first, _, Nat.lt_of_le_of_lt started before, authorized,
    split_append_put_at x.limits call operation kind valid input⟩

section PublicCalls

open Logkeeper.Contract

/-- An invocation and its optional return in the driver's sequence. A call
still open at the horizon contributes its possible effects to the replay. -/
structure PublicDriverCall (horizon : Nat) where
  session : Session
  invocation : Nat
  request : Op
  reply : Option (Nat × Response)
  started : invocation ≤ horizon
  replyWindow : ∀ finish ∈ reply, invocation ≤ finish.1 ∧ finish.1 ≤ horizon

def PublicDriverCall.transcribe {horizon : Nat} (call : PublicDriverCall horizon) : Call :=
  let finish := call.reply.getD (horizon, .err .unavailable)
  ⟨call.session, call.invocation, finish.1, call.request, finish.2⟩

omit [PayloadSize Bytes] in
theorem PublicDriverCall.transcribe_ordered {horizon : Nat} (call : PublicDriverCall horizon) :
    call.transcribe.invocation ≤ call.transcribe.response ∧ call.transcribe.response ≤ horizon := by
  cases reply : call.reply with
  | none => simpa [PublicDriverCall.transcribe, reply] using And.intro call.started (Nat.le_refl horizon)
  | some finish =>
    have within := call.replyWindow finish (by simp [reply])
    simpa [PublicDriverCall.transcribe, reply] using within

/-- The caller-visible history is a projection of the recorded operations.
Open calls have an uncertain response at the finite horizon. -/
def transcribePublicCalls {horizon : Nat} (limits : Limits) (calls : List (PublicDriverCall horizon)) : Observed :=
  ⟨limits, calls.map PublicDriverCall.transcribe⟩

omit [PayloadSize Bytes] in
theorem transcribe_public_calls_well_formed {horizon : Nat} (limits : Limits)
    (calls : List (PublicDriverCall horizon)) : wellFormed (transcribePublicCalls limits calls).calls = true := by
  simp only [wellFormed, transcribePublicCalls, List.all_eq_true, List.mem_map, Nat.ble_eq]
  rintro _ ⟨call, _, rfl⟩
  exact call.transcribe_ordered.1

end PublicCalls

/-- A projected state at a driver event, placed against its original call. -/
structure AttributedCut where
  point : Nat
  ordinal : Nat
  callIndex : Nat
  state : Logkeeper.Contract.State

/-- Each cut advances only the next unplaced atom of the identified call. -/
def AttributedCut.frame (cut : AttributedCut) (node : Logkeeper.Contract.Node) :
    Option Logkeeper.Contract.KernelFrame := do
  let before := node.remaining.take cut.callIndex
  let work :: later := node.remaining.drop cut.callIndex | none
  let atom :: rest := work.atoms | none
  let after := Logkeeper.Contract.Node.after cut.state (max node.time work.call.invocation)
    before.reverse work rest later
  return ⟨cut.point, cut.ordinal, node, after, before, work, atom, rest, later⟩

omit [PayloadSize Logkeeper.Contract.Bytes] in
theorem AttributedCut.frame_structural {cut : AttributedCut} {node : Logkeeper.Contract.Node}
    {frame : Logkeeper.Contract.KernelFrame} (placed : cut.frame node = some frame) :
    frame.before = node ∧ frame.Structural := by
  cases queues : node.remaining.drop cut.callIndex with
  | nil => simp [AttributedCut.frame, queues] at placed
  | cons work later =>
    cases atoms : work.atoms with
    | nil => simp [AttributedCut.frame, queues, atoms] at placed
    | cons atom rest =>
      unfold AttributedCut.frame at placed
      simp only [queues, atoms, pure, Option.some.injEq] at placed
      subst frame
      refine ⟨rfl, ?_, atoms, rfl⟩
      simpa only [queues] using (List.take_append_drop cut.callIndex node.remaining).symm

def replayAttributed : Logkeeper.Contract.Node → List AttributedCut →
    Option (List Logkeeper.Contract.KernelFrame × Logkeeper.Contract.Node)
  | node, [] => some ([], node)
  | node, cut :: rest => do
    let frame ← cut.frame node
    let (frames, final) ← replayAttributed frame.after rest
    return (frame :: frames, final)

omit [PayloadSize Logkeeper.Contract.Bytes] in
theorem replay_attributed_tape {node final : Logkeeper.Contract.Node} {cuts : List AttributedCut}
    {frames : List Logkeeper.Contract.KernelFrame}
    (replayed : replayAttributed node cuts = some (frames, final)) :
    Logkeeper.Contract.KernelTape node frames final := by
  induction cuts generalizing node frames final with
  | nil =>
    simp [replayAttributed] at replayed
    obtain ⟨rfl, rfl⟩ := replayed
    exact .nil _
  | cons cut rest ih =>
    obtain ⟨frame, placed, remaining⟩ := Option.bind_eq_some_iff.mp replayed
    obtain ⟨⟨tail, last⟩, continued, returned⟩ := Option.bind_eq_some_iff.mp remaining
    obtain ⟨rfl, rfl⟩ := Prod.mk.inj (Option.some.inj returned)
    obtain ⟨rfl, shape⟩ := AttributedCut.frame_structural placed
    exact .cons shape (ih continued)

section

open Logkeeper.Contract

omit [PayloadSize Bytes] in
theorem AttributedCut.frame_updates_original_queue {cut : AttributedCut} {node : Node}
    {frame : KernelFrame} (placed : cut.frame node = some frame) :
    node.remaining[cut.callIndex]? = some frame.work ∧
      frame.after.remaining = node.remaining.set cut.callIndex {frame.work with atoms := frame.rest} := by
  cases queues : node.remaining.drop cut.callIndex with
  | nil => simp [AttributedCut.frame, queues] at placed
  | cons work later =>
    cases atoms : work.atoms with
    | nil => simp [AttributedCut.frame, queues, atoms] at placed
    | cons atom rest =>
      unfold AttributedCut.frame at placed
      simp only [queues, atoms, pure, Option.some.injEq] at placed
      subst frame
      have queued : node.remaining[cut.callIndex]? = some work := by
        have head := congrArg (fun (works : List Work) => works[0]?) queues
        simpa only [List.getElem?_drop, Nat.add_zero, List.getElem?_cons_zero] using head
      have laterQueues : node.remaining.drop (cut.callIndex + 1) = later := by
        have tail := congrArg (List.drop 1) queues
        simpa only [List.drop_drop, List.drop_succ_cons, List.drop_zero] using tail
      have bounded := (List.getElem?_eq_some_iff.mp queued).1
      refine ⟨queued, ?_⟩
      simp [Node.after, List.set_eq_take_append_cons_drop, bounded, laterQueues]

omit [PayloadSize Bytes] in
private theorem AttributedCut.frame_coordinate {cut : AttributedCut} {node : Node}
    {frame : KernelFrame} (placed : cut.frame node = some frame) :
    frame.point = cut.point ∧ frame.ordinal = cut.ordinal := by
  cases queues : node.remaining.drop cut.callIndex with
  | nil => simp [AttributedCut.frame, queues] at placed
  | cons work later =>
    cases atoms : work.atoms with
    | nil => simp [AttributedCut.frame, queues, atoms] at placed
    | cons atom rest =>
      simp only [AttributedCut.frame, queues, atoms, pure, Option.some.injEq] at placed
      subst frame
      exact ⟨rfl, rfl⟩

omit [PayloadSize Bytes] in
/-- Each frame uses the call originally recorded at its cut's queue index,
even after earlier frames have consumed some of that call's atoms. -/
theorem replay_attributed_frame_origin {node final : Node} {cuts : List AttributedCut}
    {frames : List KernelFrame} (replayed : replayAttributed node cuts = some (frames, final)) :
    ∀ frame ∈ frames, ∃ cut ∈ cuts, frame.point = cut.point ∧ frame.ordinal = cut.ordinal ∧
      ∃ work, node.remaining[cut.callIndex]? = some work ∧ frame.work.call = work.call := by
  induction cuts generalizing node frames final with
  | nil =>
    simp [replayAttributed] at replayed
    simp [replayed.1]
  | cons cut rest ih =>
    obtain ⟨first, placed, remaining⟩ := Option.bind_eq_some_iff.mp replayed
    obtain ⟨⟨tail, last⟩, continued, returned⟩ := Option.bind_eq_some_iff.mp remaining
    obtain ⟨rfl, rfl⟩ := Prod.mk.inj (Option.some.inj returned)
    obtain ⟨queued, updated⟩ := AttributedCut.frame_updates_original_queue placed
    intro frame present
    rcases List.mem_cons.mp present with rfl | later
    · obtain ⟨point, ordinal⟩ := AttributedCut.frame_coordinate placed
      exact ⟨cut, List.mem_cons_self, point, ordinal, frame.work, queued, rfl⟩
    · obtain ⟨next, member, point, ordinal, work, found, exactCall⟩ := ih continued frame later
      refine ⟨next, List.mem_cons_of_mem _ member, point, ordinal, ?_⟩
      by_cases same : next.callIndex = cut.callIndex
      · have within := (List.getElem?_eq_some_iff.mp queued).1
        rw [same, updated, List.getElem?_set_self within] at found
        obtain rfl := Option.some.inj found
        exact ⟨first.work, same ▸ queued, exactCall⟩
      · have original : node.remaining[next.callIndex]? = some work := by
          simpa only [updated, List.getElem?_set_ne (Ne.symm same)] using found
        exact ⟨work, original, exactCall⟩

/-- Check each cut against the recorded operation selected by its original
queue index. An uncertain reply allows an already issued effect to arrive later. -/
def AttributedCut.InCallWindow (x : Observed) (cut : AttributedCut) : Prop :=
  ∃ call, x.calls[cut.callIndex]? = some call ∧ inWindow cut.point call = true

omit [PayloadSize Bytes] in
theorem replay_attributed_call_windows (x : Observed) {cuts : List AttributedCut}
    {frames : List KernelFrame} {final : Node}
    (replayed : replayAttributed (initial x.limits x.calls) cuts = some (frames, final))
    (windows : ∀ cut ∈ cuts, cut.InCallWindow x) :
    ∀ frame ∈ frames, frame.work.call.invocation ≤ frame.point ∧
      (frame.work.call.result.unknown = false → frame.point ≤ frame.work.call.response) := by
  intro frame present
  obtain ⟨cut, member, point, _, work, queued, same⟩ := replay_attributed_frame_origin replayed frame present
  obtain ⟨call, original, within⟩ := windows cut member
  have workCall : work.call = call := by
    have expected : (initial x.limits x.calls).remaining[cut.callIndex]? =
        some ⟨cut.callIndex, call, splitCall x.limits call⟩ := by
      simp [Logkeeper.Contract.initial, split, List.getElem?_zipIdx, original]
    exact congrArg Work.call (Option.some.inj (queued.symm.trans expected))
  rw [point, same, workCall]
  simp only [inWindow, Bool.and_eq_true, Nat.ble_eq] at within
  exact ⟨within.1, fun certain => by simpa [certain] using within.2⟩

omit [PayloadSize Bytes] in
theorem replay_attributed_retains_queue_length {node final : Node} {cuts : List AttributedCut}
    {frames : List KernelFrame} (replayed : replayAttributed node cuts = some (frames, final)) :
    final.remaining.length = node.remaining.length := by
  induction cuts generalizing node frames final with
  | nil =>
    simp [replayAttributed] at replayed
    obtain ⟨rfl, rfl⟩ := replayed
    rfl
  | cons cut rest ih =>
    obtain ⟨frame, placed, remaining⟩ := Option.bind_eq_some_iff.mp replayed
    obtain ⟨⟨tail, last⟩, continued, returned⟩ := Option.bind_eq_some_iff.mp remaining
    obtain ⟨rfl, rfl⟩ := Prod.mk.inj (Option.some.inj returned)
    rw [ih continued, (AttributedCut.frame_updates_original_queue placed).2, List.length_set]

omit [PayloadSize Bytes] in
theorem replay_attributed_counts_placed_atoms {node final : Node} {cuts : List AttributedCut}
    {frames : List KernelFrame} (replayed : replayAttributed node cuts = some (frames, final))
    {index : Nat} {work : Work} (queued : node.remaining[index]? = some work) :
    final.remaining[index]? = some {work with
      atoms := work.atoms.drop (cuts.countP (fun cut => cut.callIndex == index))} := by
  induction cuts generalizing node frames final work with
  | nil =>
    simp [replayAttributed] at replayed
    obtain ⟨rfl, rfl⟩ := replayed
    simpa using queued
  | cons cut rest ih =>
    obtain ⟨frame, placed, remaining⟩ := Option.bind_eq_some_iff.mp replayed
    obtain ⟨⟨tail, last⟩, continued, returned⟩ := Option.bind_eq_some_iff.mp remaining
    obtain ⟨rfl, rfl⟩ := Prod.mk.inj (Option.some.inj returned)
    obtain ⟨selected, updated⟩ := AttributedCut.frame_updates_original_queue placed
    by_cases same : cut.callIndex = index
    · have current : frame.work = work := Option.some.inj ((same ▸ selected).symm.trans queued)
      have next : frame.after.remaining[index]? = some {work with atoms := frame.rest} := by
        rw [updated, same, current, List.getElem?_set_self (List.getElem?_eq_some_iff.mp queued).1]
      have pending : work.atoms = frame.atom :: frame.rest := by
        rw [← current]
        exact (AttributedCut.frame_structural placed).2.2.1
      have restAtoms : frame.rest = work.atoms.drop 1 := by rw [pending]; rfl
      have result := ih continued next
      rw [restAtoms] at result
      simpa [List.countP_cons, same, List.drop_drop, Nat.add_comm] using result
    · have next : frame.after.remaining[index]? = some work := by
        rw [updated, List.getElem?_set_ne same, queued]
      simpa [List.countP_cons, same] using ih continued next

omit [PayloadSize Bytes] in
private theorem AttributedCut.frame_exists (cut : AttributedCut) (node : Node) {work : Work}
    (queued : node.remaining[cut.callIndex]? = some work) (available : 0 < work.atoms.length) :
    ∃ frame, cut.frame node = some frame := by
  have atHead : (node.remaining.drop cut.callIndex)[0]? = some work := by
    simpa only [List.getElem?_drop, Nat.add_zero] using queued
  cases queues : node.remaining.drop cut.callIndex with
  | nil => simp [queues] at atHead
  | cons selected later =>
    have same : selected = work := by simpa [queues] using atHead
    subst selected
    cases atoms : work.atoms with
    | nil => simp [atoms] at available
    | cons atom rest =>
      simp [AttributedCut.frame, queues, atoms]

omit [PayloadSize Bytes] in
/-- A plan that references real call queues and never exceeds their atom
counts has a replay. The calls themselves stay in their original slots. -/
theorem replay_attributed_exists {node : Node} {cuts : List AttributedCut}
    (indices : ∀ cut ∈ cuts, cut.callIndex < node.remaining.length)
    (budget : ∀ index work, node.remaining[index]? = some work →
      cuts.countP (fun cut => cut.callIndex == index) ≤ work.atoms.length) :
    ∃ frames final, replayAttributed node cuts = some (frames, final) := by
  induction cuts generalizing node with
  | nil => exact ⟨[], node, rfl⟩
  | cons cut rest ih =>
    have present := indices cut List.mem_cons_self
    let selected := node.remaining[cut.callIndex]
    have queued : node.remaining[cut.callIndex]? = some selected := List.getElem?_eq_getElem present
    have takesOne : rest.countP (fun next => next.callIndex == cut.callIndex) + 1 ≤ selected.atoms.length := by
      simpa [List.countP_cons] using budget cut.callIndex selected queued
    obtain ⟨frame, placed⟩ := cut.frame_exists node queued (by omega)
    obtain ⟨original, updated⟩ := AttributedCut.frame_updates_original_queue placed
    have workExact : frame.work = selected := Option.some.inj (original.symm.trans queued)
    have previousCount : frame.work.atoms.length = frame.rest.length + 1 := by
      rw [(AttributedCut.frame_structural placed).2.2.1, List.length_cons]
    have remainingIndices : ∀ next ∈ rest, next.callIndex < frame.after.remaining.length := by
      intro next member
      rw [updated, List.length_set]
      exact indices next (List.mem_cons_of_mem _ member)
    have remainingBudget : ∀ index work, frame.after.remaining[index]? = some work →
        rest.countP (fun next => next.callIndex == index) ≤ work.atoms.length := by
      intro index work found
      by_cases same : cut.callIndex = index
      · subst index
        rw [updated, List.getElem?_set_self present] at found
        obtain rfl := Option.some.inj found
        rw [← workExact, previousCount] at takesOne
        exact Nat.le_of_add_le_add_right takesOne
      · rw [updated, List.getElem?_set_ne same] at found
        simpa [List.countP_cons, same] using budget index work found
    obtain ⟨frames, final, continued⟩ := ih remainingIndices remainingBudget
    exact ⟨frame :: frames, final, by simp [replayAttributed, placed, continued]⟩

omit [PayloadSize Bytes] in
theorem replay_attributed_covers_calls {node final : Node} {cuts : List AttributedCut}
    {frames : List KernelFrame} (replayed : replayAttributed node cuts = some (frames, final))
    (closed : final.state.adoptingBefore = none)
    (mandatory : ∀ index work, node.remaining[index]? = some work → work.call.mustPlace = true →
      work.atoms.length ≤ cuts.countP (fun cut => cut.callIndex == index)) :
    final.finished = true := by
  simp only [Node.finished, closed, Option.isNone_none, Bool.true_and, List.all_eq_true]
  intro latest member
  obtain ⟨index, inside, actual⟩ := List.mem_iff_getElem.mp member
  have bounded : index < node.remaining.length :=
    (replay_attributed_retains_queue_length replayed) ▸ inside
  let work := node.remaining[index]
  have queued : node.remaining[index]? = some work := List.getElem?_eq_getElem bounded
  have counted := replay_attributed_counts_placed_atoms replayed queued
  rw [List.getElem?_eq_getElem inside, actual] at counted
  obtain rfl := Option.some.inj counted
  cases needed : work.call.mustPlace
  · simp
  · have exhausted := List.drop_eq_nil_of_le (mandatory index work queued needed)
    simp [exhausted]

end

omit [PayloadSize Logkeeper.Contract.Bytes] in
private theorem ordered_tape_bounds {node final : Logkeeper.Contract.Node}
    {frames : List Logkeeper.Contract.KernelFrame} (tape : Logkeeper.Contract.KernelTape node frames final)
    (ordered : frames.Pairwise (fun left right => left.point ≤ right.point))
    (initial : ∀ frame ∈ frames, node.time ≤ frame.point)
    (invoked : ∀ frame ∈ frames, frame.work.call.invocation ≤ frame.point) :
    ∀ frame ∈ frames, frame.before.time ≤ frame.point := by
  induction tape with
  | nil => simp
  | @cons first rest final shape tail ih =>
    intro frame present
    have head : first ∈ first :: rest := List.mem_cons_self
    rcases List.mem_cons.mp present with rfl | later
    · exact initial frame head
    · obtain ⟨afterFirst, restOrdered⟩ := List.pairwise_cons.mp ordered
      have elapsed : first.after.time = max first.before.time first.work.call.invocation := by
        have equation := congrArg Logkeeper.Contract.Node.time shape.2.2
        exact equation
      have nextInitial : ∀ step ∈ rest, first.after.time ≤ step.point := by
        intro step member
        rw [elapsed]
        exact Nat.le_trans (Nat.max_le.mpr ⟨initial first head, invoked first head⟩) (afterFirst step member)
      exact ih restOrdered nextInitial (fun step member => invoked step (List.mem_cons_of_mem _ member)) frame later

omit [PayloadSize Logkeeper.Contract.Bytes] in
/-- Chronological attribution and the actual call windows determine the
placement times required by the contract tape. -/
theorem attributed_tape_windows (x : Logkeeper.Contract.Observed)
    {final : Logkeeper.Contract.Node} {frames : List Logkeeper.Contract.KernelFrame}
    (tape : Logkeeper.Contract.KernelTape (Logkeeper.Contract.initial x.limits x.calls) frames final)
    (ordered : frames.Pairwise (fun left right =>
      left.point < right.point ∨ (left.point = right.point ∧ left.ordinal < right.ordinal)))
    (invoked : ∀ frame ∈ frames, frame.work.call.invocation ≤ frame.point)
    (returned : ∀ frame ∈ frames, frame.work.call.result.unknown = false →
      frame.point ≤ frame.work.call.response) :
    ∀ frame ∈ frames, frame.before.time ≤ frame.point ∧ frame.work.call.invocation ≤ frame.point ∧
      (frame.work.call.result.unknown = false → frame.point ≤ frame.work.call.response) := by
  have monotone := ordered.imp fun earlier => earlier.elim Nat.le_of_lt (fun same => Nat.le_of_eq same.1)
  have started := ordered_tape_bounds tape monotone (fun frame _ => Nat.zero_le frame.point) invoked
  exact fun frame member => ⟨started frame member, invoked frame member, returned frame member⟩

omit [PayloadSize Logkeeper.Contract.Bytes] in
private theorem frame_adopted_is_effective {x : Logkeeper.Contract.Observed}
    {frame : Logkeeper.Contract.KernelFrame} (adopted : frame.Adopted x) : frame.Effective := by
  unfold Logkeeper.Contract.KernelFrame.Adopted Logkeeper.Contract.adopted at adopted
  split at adopted
  · contradiction
  · rename_i epoch traced
    split at adopted
    · rename_i eligible
      have uncertain := (Bool.and_eq_true_iff.mp
        (Bool.and_eq_true_iff.mp eligible).1).1
      cases request : frame.work.call.op with
      | obs observation => simp [Logkeeper.Contract.Call.adoptionEpoch, request] at traced
      | «mut» mutation =>
        cases result : frame.work.call.result <;>
          simp [Logkeeper.Contract.KernelFrame.Effective, request, result, Logkeeper.Contract.Response.unknown]
        simpa [result, Logkeeper.Contract.Response.unknown] using uncertain
    · contradiction

omit [PayloadSize Logkeeper.Contract.Bytes] in
private theorem frame_action_cases {x : Logkeeper.Contract.Observed} {frame : Logkeeper.Contract.KernelFrame}
    (used : frame.after.state ∈ Logkeeper.Contract.actions x.limits x.calls
      frame.before.state frame.work.call frame.atom) :
    frame.Ordinary x ∨ (frame.Effective ∧ frame.Adopted x) := by
  unfold Logkeeper.Contract.actions at used
  rcases List.mem_append.mp used with ordinary | adoption
  · apply Or.inl
    cases pending : frame.before.state.adoptingBefore with
    | none =>
      refine ⟨?_, by simp [pending]⟩
      simpa only [pending, Option.mem_toList] using ordinary
    | some lower =>
      simp only [pending, Option.mem_toList] at ordinary
      split at ordinary
      · rename_i higher
        obtain ⟨admissible, closed⟩ := Option.filter_eq_some_iff.mp ordinary
        refine ⟨admissible, ?_⟩
        intro earlier exactEarlier
        have same := Option.some.inj (pending.symm.trans exactEarlier)
        subst earlier
        exact ⟨higher, Option.isNone_iff_eq_none.mp closed⟩
      · contradiction
  · have applied : frame.Adopted x := Option.mem_toList.mp adoption
    exact .inr ⟨frame_adopted_is_effective applied, applied⟩

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
private theorem replay_attributed_first_call_frame {node final : Node} {cuts : List AttributedCut}
    {frames : List KernelFrame} (replayed : replayAttributed node cuts = some (frames, final))
    {index : Nat} {work : Work} (queued : node.remaining[index]? = some work)
    (used : 0 < cuts.countP (fun cut => cut.callIndex == index)) :
    ∃ frame ∈ frames, frame.work = work ∧ frame.work.atoms = frame.atom :: frame.rest := by
  induction cuts generalizing node frames final with
  | nil => simp at used
  | cons cut rest ih =>
    obtain ⟨frame, placed, remaining⟩ := Option.bind_eq_some_iff.mp replayed
    obtain ⟨⟨tail, last⟩, continued, returned⟩ := Option.bind_eq_some_iff.mp remaining
    obtain ⟨rfl, rfl⟩ := Prod.mk.inj (Option.some.inj returned)
    obtain ⟨selected, updated⟩ := AttributedCut.frame_updates_original_queue placed
    by_cases same : cut.callIndex = index
    · have original : frame.work = work := Option.some.inj ((same ▸ selected).symm.trans queued)
      exact ⟨frame, List.mem_cons_self, original, (AttributedCut.frame_structural placed).2.2.1⟩
    · have next : frame.after.remaining[index]? = some work := by
        rw [updated, List.getElem?_set_ne same, queued]
      obtain ⟨later, included, exactWork, atoms⟩ := ih continued next (by simpa [List.countP_cons, same] using used)
      exact ⟨later, List.mem_cons_of_mem _ included, exactWork, atoms⟩

omit [PayloadSize Logkeeper.Contract.Bytes] in
open Logkeeper.Contract in
/-- A returned definite fence is mandatory on the replay. Its ordinary
frame already validates the global fence hint for that call. -/
theorem replay_attributed_fence_hints (x : Observed) {cuts : List AttributedCut}
    {frames : List KernelFrame} {final : Node}
    (replayed : replayAttributed (initial x.limits x.calls) cuts = some (frames, final))
    (mandatory : ∀ index work, (initial x.limits x.calls).remaining[index]? = some work →
      work.call.mustPlace = true → work.atoms.length ≤ cuts.countP (fun cut => cut.callIndex == index))
    (matched : ∀ frame ∈ frames, frame.after.state ∈ actions x.limits x.calls
      frame.before.state frame.work.call frame.atom) :
    ∀ call ∈ x.calls, ∀ mutation epoch, call.op = .mut mutation → mutation.epoch = some epoch →
      fenceHint x.calls call epoch = true := by
  intro call present mutation epoch operation callEpoch
  by_cases good : fenceHint x.calls call epoch = true
  · exact good
  · exfalso
    cases answered : call.result with
    | ok => exact good (by simp [fenceHint, answered])
    | err reason =>
      cases reason
      case fenced current tenure =>
        obtain ⟨index, inside, atIndex⟩ := List.mem_iff_getElem.mp present
        have original : x.calls[index]? = some call := by rw [List.getElem?_eq_getElem inside, atIndex]
        let work := Work.mk index call (splitCall x.limits call)
        have queued : (initial x.limits x.calls).remaining[index]? = some work := by
          simp [Logkeeper.Contract.initial, Logkeeper.Contract.split, List.getElem?_map, List.getElem?_zipIdx, original, work]
        have required : work.call.mustPlace = true := by simp [work, Call.mustPlace, operation, answered, Response.unknown]
        have single : work.atoms = [.whole] := by
          change splitCall x.limits call = _
          cases mutation <;> simp [splitCall, operation, answered, Response.unknown, Call.acknowledges]
        have used : 0 < cuts.countP (fun cut => cut.callIndex == index) :=
          Nat.lt_of_lt_of_le (by simp [single]) (mandatory index work queued required)
        obtain ⟨frame, included, owner, shape⟩ := replay_attributed_first_call_frame replayed queued used
        have sameCall : frame.work.call = call := congrArg Work.call owner
        have whole : frame.atom = .whole := by
          rw [owner, single] at shape
          exact (List.cons.inj shape).1.symm
        have localOrdinary := (frame_action_cases (matched frame included)).resolve_right fun ⟨effect, _⟩ => by
          simp [KernelFrame.Effective, sameCall, operation, answered, Response.unknown] at effect
        have checked := localOrdinary.1
        simp [ordinary, whole, sameCall, operation, answered, Response.unknown, callEpoch, good, guarded] at checked
      all_goals exact good (by simp [fenceHint, answered])

/-- A delivery exposes one cut for each ordinal in its newly committed suffix.
The final snapshot has ordinal zero and no further cut. -/
def TimelineCutValid {g : Genesis} (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    (cut : Nat × Nat) : Prop :=
  (∃ inside : cut.1 < timeline.stop,
    (timeline.tipAt cut.1 (Nat.le_of_lt inside)).length + cut.2 ≤
      (timeline.tipAt (cut.1 + 1) inside).length) ∨ cut = (timeline.stop, 0)

noncomputable def projectTimelineCut {g : Genesis} (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    (createdAt : Nat × Nat → Bool) (floorAt : Nat × Nat → Lsn) (cut : Nat × Nat) :
    Option Logkeeper.Contract.Stream := by
  classical
  exact if !TimelineCutValid timeline cut then none
    else if !createdAt cut then some .absent
    else if inside : cut.1 < timeline.stop then
      some (.live (projectLive (abs (timeline.state (cut.1 + 1)))
        (timeline.eventCut cut.1 cut.2 inside) (floorAt cut)))
    else
      some (.live (projectLive (abs (timeline.state timeline.stop))
        (timeline.tipAt timeline.stop (Nat.le_refl _)) (floorAt cut)))

/-- The selected replay points must be real cuts of the recorded execution. -/
theorem timeline_cut_valid_of_projection {g : Genesis} {timeline : DriverTimeline g Logkeeper.Contract.Bytes}
    {createdAt : Nat × Nat → Bool} {floorAt : Nat × Nat → Lsn} {cut : Nat × Nat}
    {stream : Logkeeper.Contract.Stream}
    (projected : projectTimelineCut timeline createdAt floorAt cut = some stream) :
    TimelineCutValid timeline cut := by
  classical
  by_cases valid : TimelineCutValid timeline cut
  · exact valid
  · simp [projectTimelineCut, valid] at projected

/-- At the coordinate where an entry is first chosen, the projected
history is exactly the final history through that entry. -/
theorem project_committed_entry_cut {g : Genesis} (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    {horizon : Nat} (bounded : horizon ≤ timeline.stop) (index : Fin (timeline.tipAt horizon bounded).length)
    (createdAt : Nat × Nat → Bool) (floorAt : Nat × Nat → Lsn)
    (created : createdAt (committedEntryCut timeline bounded index) = true) :
    let cut := committedEntryCut timeline bounded index
    projectTimelineCut timeline createdAt floorAt cut =
      some (.live (projectLive (abs (timeline.state (cut.1 + 1)))
        ((timeline.tipAt horizon bounded).take (index.val + 1)) (floorAt cut))) := by
  let event := committedEntryEvent timeline bounded index
  let point := event.val.val
  let cut := committedEntryCut timeline bounded index
  have inside : cut.1 < timeline.stop := Nat.lt_of_lt_of_le event.val.isLt bounded
  have valid : TimelineCutValid timeline cut := by
    apply Or.inl
    refine ⟨inside, ?_⟩
    change (timeline.tipAt point (Nat.le_of_lt inside)).length +
      (index.val - (timeline.tipAt point (Nat.le_of_lt inside)).length + 1) ≤ _
    rw [← Nat.add_assoc, Nat.add_sub_of_le event.property.1]
    exact event.property.2
  have exactCut := (committedEntryCut_has_origin timeline bounded index).2.1
  have history : timeline.eventCut cut.1 cut.2 inside = (timeline.tipAt horizon bounded).take (index.val + 1) := by
    rw [exactCut, List.take_succ_eq_append_getElem index.isLt]
  change createdAt cut = true at created
  change projectTimelineCut timeline createdAt floorAt cut =
    some (.live (projectLive (abs (timeline.state (cut.1 + 1)))
      ((timeline.tipAt horizon bounded).take (index.val + 1)) (floorAt cut)))
  simp [projectTimelineCut, valid, created, inside, history]

/-- A replayed public tape uses cuts of the actual driver execution.
Every action is checked only at its attributed cut. -/
noncomputable def kernel_laws_of_replayed_execution {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) (x : Logkeeper.Contract.Observed)
    (createdAt : Nat × Nat → Bool) (floorAt : Nat × Nat → Lsn)
    {cuts : List AttributedCut} {frames : List Logkeeper.Contract.KernelFrame} {final : Logkeeper.Contract.Node}
    (replayed : replayAttributed (Logkeeper.Contract.initial x.limits x.calls) cuts = some (frames, final))
    (wellFormed : Logkeeper.Contract.wellFormed x.calls = true)
    (closed : final.state.adoptingBefore = none)
    (mandatory : ∀ index work,
      (Logkeeper.Contract.initial x.limits x.calls).remaining[index]? = some work → work.call.mustPlace = true →
        work.atoms.length ≤ cuts.countP (fun cut => cut.callIndex == index))
    (ordered : frames.Pairwise (fun left right =>
      left.point < right.point ∨ (left.point = right.point ∧ left.ordinal < right.ordinal)))
    (projected : ∀ frame ∈ frames, projectTimelineCut timeline createdAt floorAt (frame.point, frame.ordinal) =
      some frame.after.state.stream)
    (finalProjected : projectTimelineCut timeline createdAt floorAt (timeline.stop, 0) = some final.state.stream)
    (windows : ∀ cut ∈ cuts, cut.InCallWindow x)
    (matched : ∀ frame ∈ frames, frame.after.state ∈ Logkeeper.Contract.actions x.limits x.calls
      frame.before.state frame.work.call frame.atom) : Logkeeper.Contract.KernelLaws x := by
  let atCut cut := (projectTimelineCut timeline createdAt floorAt cut).getD .absent
  have tape := replay_attributed_tape replayed
  have within := replay_attributed_call_windows x replayed windows
  refine {
    committed := fun cut => (atCut cut).log
    floorAt := fun cut => (atCut cut).floor
    sealAt := fun cut => (atCut cut).sealed
    endAt := fun cut => (atCut cut).ended
    frames, final, wellFormed, tape
    coversCalls := replay_attributed_covers_calls replayed closed mandatory
    chronological := ordered
    cut := ?_
    finalCut := (timeline.stop, 0)
    finalProjection := ?_
    okWithin := attributed_tape_windows x tape ordered (fun frame member => (within frame member).1)
      (fun frame member => (within frame member).2)
    holderOrAdopted := ?_
    definite := ?_
    fenceHint := replay_attributed_fence_hints x replayed mandatory matched
    shadow := ?_ }
  · intro frame member
    have selected : atCut (frame.point, frame.ordinal) = frame.after.state.stream := by
      simp [atCut, projected frame member]
    dsimp only
    rw [selected]
    exact ⟨rfl, rfl, rfl, rfl⟩
  · have selected : atCut (timeline.stop, 0) = final.state.stream := by
      simp [atCut, finalProjected]
    rw [selected]
    exact ⟨rfl, rfl, rfl, rfl⟩
  · intro frame member _
    exact (frame_action_cases (matched frame member)).imp_right And.right
  · intro frame member ⟨mutation, reason, operation, result, certain⟩
    refine (frame_action_cases (matched frame member)).resolve_right fun ⟨effective, _⟩ => ?_
    simp [Logkeeper.Contract.KernelFrame.Effective, operation, result, certain] at effective
  · intro frame member ⟨observation, operation⟩
    refine (frame_action_cases (matched frame member)).resolve_right fun ⟨effective, _⟩ => ?_
    simp [Logkeeper.Contract.KernelFrame.Effective, operation] at effective

/-- The checked attribution yields a linearization of the exact call
history, with every mandatory call placed. -/
theorem writer_histories_linearizable_of_replay {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) (limits : Logkeeper.Contract.Limits)
    (calls : List (PublicDriverCall timeline.stop))
    (createdAt : Nat × Nat → Bool) (floorAt : Nat × Nat → Lsn)
    {cuts : List AttributedCut} {frames : List Logkeeper.Contract.KernelFrame} {final : Logkeeper.Contract.Node}
    (replayed : replayAttributed (Logkeeper.Contract.initial limits (transcribePublicCalls limits calls).calls) cuts = some (frames, final))
    (closed : final.state.adoptingBefore = none)
    (mandatory : ∀ index work,
      (Logkeeper.Contract.initial limits (transcribePublicCalls limits calls).calls).remaining[index]? = some work → work.call.mustPlace = true →
        work.atoms.length ≤ cuts.countP (fun cut => cut.callIndex == index))
    (ordered : frames.Pairwise (fun left right =>
      left.point < right.point ∨ (left.point = right.point ∧ left.ordinal < right.ordinal)))
    (projected : ∀ frame ∈ frames, projectTimelineCut timeline createdAt floorAt (frame.point, frame.ordinal) =
      some frame.after.state.stream)
    (finalProjected : projectTimelineCut timeline createdAt floorAt (timeline.stop, 0) = some final.state.stream)
    (windows : ∀ cut ∈ cuts, cut.InCallWindow (transcribePublicCalls limits calls))
    (matched : ∀ frame ∈ frames, frame.after.state ∈ Logkeeper.Contract.actions limits (transcribePublicCalls limits calls).calls
      frame.before.state frame.work.call frame.atom) :
    Logkeeper.Contract.Linearizable limits (transcribePublicCalls limits calls).calls :=
  Logkeeper.Contract.kernel_refines_contract
    (kernel_laws_of_replayed_execution timeline (transcribePublicCalls limits calls) createdAt floorAt replayed
      (transcribe_public_calls_well_formed limits calls) closed mandatory ordered projected finalProjected
      windows matched)

private theorem projected_seal_metadata {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) :
    (projectSeal s history).map Prod.fst = (latestSeal history).map Link.epoch ∧
      (projectSeal s history).map (fun (_, owner) => owner.tenure) =
        (latestSeal history).bind fun link => match link with
          | .seal _ _ _ owner => some (tenure owner)
          | _ => none := by
  cases last : latestSeal history with
  | none =>
      have unsealed : projectSeal s history = none := by simp [projectSeal, last]
      rw [unsealed]
      exact ⟨rfl, rfl⟩
  | some link =>
      obtain ⟨epoch, size, proposal, owner, rfl⟩ := latest_seal_shape last
      obtain ⟨ballot, _, _, binds, projected⟩ := committed_seal_projection reached committed epoch size proposal owner last
      have fields : epoch = ballot.epoch ∧ proposal = ballot.proposal ∧ owner = ballot.tenure := of_decide_eq_true binds
      rw [projected]
      exact ⟨rfl, congrArg (some ∘ tenure) fields.2.2.symm⟩

/-- The selected keeper view and contract view agree at the same committed
cut once the driver relates the observed caller ballot to its session. -/
theorem project_linearizable_view {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (session : Logkeeper.Contract.Session)
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (view : Observe.View) (floor : Lsn) (size : view.head = (records history).length)
    (retainedFloor : view.floor = floor) (metadata : ViewMetadata view history floor)
    (authority : view.mine = ((projectSeal s history).any
      (fun (_, owner) => decide (owner = session.holder)) && session.authorized)) :
    projectView view = Logkeeper.Contract.Spec.view (projectLive s history floor) session := by
  obtain ⟨epoch, chosenTenure⟩ := projected_seal_metadata reached committed
  obtain ⟨viewEpoch, viewTenure, ended, bytes⟩ := metadata
  have room := retained_bytes_project sizeAgrees history 0 floor
  have reportedTenure : view.tenure.map tenure = (projectSeal s history).map (fun (_, owner) => owner.tenure) := by
    rw [viewTenure, chosenTenure]
    cases latestSeal history with
    | none => rfl
    | some link => cases link <;> rfl
  simp only [projectView, Logkeeper.Contract.Spec.view, projectLive, Logkeeper.Contract.Live.head,
    records_projection_length, Logkeeper.Contract.View.mk.injEq]
  exact ⟨size, retainedFloor, viewEpoch.trans epoch.symm, reportedTenure, authority, ended,
    congrArg some (bytes.trans room.symm)⟩

/-- A confirmed read tests ownership against the authenticated session at
the sampled ballot. A handle keeps its identity and proposal across epochs. -/
def projectConfirmedView (authority : Option Ballot) (session : Logkeeper.Contract.Session)
    (view : Observe.View) : Logkeeper.Contract.View :=
  let mine := authority.any (fun ballot => decide (holder ballot = session.holder)) && session.authorized
  {projectView view with mine}

/-- A second confirmation used to attribute Head must retain the cut and
floor that the first round confirmed. -/
def resolveAttributedHead (authority : Option Ballot) (session : Logkeeper.Contract.Session)
    (first attributed : Observe.View) : Logkeeper.Contract.Response :=
  if first.cut ≤ attributed.cut ∧ first.floor ≤ attributed.floor then
    .ok (.view (projectConfirmedView authority session attributed))
  else .err .unavailable

omit [PayloadSize Logkeeper.Contract.Bytes] in
theorem attributed_head_keeps_frontier {authority : Option Ballot} {session : Logkeeper.Contract.Session}
    {first attributed : Observe.View} {view : Logkeeper.Contract.View}
    (returned : resolveAttributedHead authority session first attributed = .ok (.view view)) :
    first.cut ≤ attributed.cut ∧ first.floor ≤ attributed.floor ∧
      view = projectConfirmedView authority session attributed := by
  unfold resolveAttributedHead at returned
  split at returned
  · rename_i retained
    exact ⟨retained.1, retained.2, (Logkeeper.Contract.Value.view.inj (Logkeeper.Contract.Response.ok.inj returned)).symm⟩
  · contradiction

theorem project_confirmed_view_exact {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (session : Logkeeper.Contract.Session)
    (authority : Option Ballot) (verified : projectSeal s history = authority.map fun b => (b.epoch, holder b))
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (view : Observe.View) (floor : Lsn) (size : view.head = (records history).length)
    (retainedFloor : view.floor = floor) (metadata : ViewMetadata view history floor) :
    projectConfirmedView authority session view = Logkeeper.Contract.Spec.view (projectLive s history floor) session := by
  let mine := authority.any (fun ballot => decide (holder ballot = session.holder)) && session.authorized
  let sameSession : Nat × Logkeeper.Contract.Holder → Bool := fun (_, owner) => decide (owner = session.holder)
  have sameOwner : mine = ((projectSeal s history).any sameSession && session.authorized) := calc
    mine = ((authority.map fun b => (b.epoch, holder b)).any sameSession && session.authorized) := by
      simp only [mine, Option.any_map, sameSession]
    _ = ((projectSeal s history).any sameSession && session.authorized) :=
      congrArg (fun seals => seals.any sameSession && session.authorized) verified.symm
  exact project_linearizable_view reached committed session sizeAgrees {view with mine}
    floor size retainedFloor metadata sameOwner

/-- The driver's selected reply identifies a committed view at a concrete
position during Head, including the session ownership at that position. -/
theorem confirmed_head_at_driver_cut {g : Genesis} (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    {invocation response : Nat} (bounded : response ≤ timeline.stop) {sampling reader : Observe.State}
    (samplingMatched : timeline.ReadMatches invocation response sampling)
    (matched : timeline.ReadMatches invocation response reader)
    {known : List (Entry Logkeeper.Contract.Bytes)} (knows : reader.known = links known)
    (knownCommitted : Committed g (abs (timeline.state invocation)) known)
    {caller : Option Ballot} {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (mode : reader.mode = .linearizable caller)
    (phase : (reader = sampling ∧ reader.phase = .sampling) ∨ reader.phase = .confirming target)
    (pinned : Observe.sampleTarget sampling = some target)
    (completed : (Observe.advance (Payload := Logkeeper.Contract.Bytes) reader .evaluate).2 =
      [.complete (.ok keeper view)])
    (session : Logkeeper.Contract.Session)
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length) :
    ∃ (position : Nat) (image : Sigma Logkeeper.Contract.Bytes),
      let state := abs (timeline.state position)
      let history := Keeper.committedLog image
      invocation ≤ position ∧ position < response ∧ state.images keeper = .live image ∧
      Committed g state history ∧ view.cut = history.length ∧
      projectConfirmedView target.ballot session view =
        Logkeeper.Contract.Spec.view (projectLive state history image.floor) session := by
  have answered := observe_completion_confirms mode phase pinned completed
  obtain ⟨position, image, started, returned, live, committed, cut, head, floor, metadata, authority⟩ :=
    timeline.confirmed_at bounded samplingMatched matched knows knownCommitted pinned answered
  have positionBound := Nat.le_trans (Nat.le_of_lt returned) bounded
  have reached := impl_laws (timeline.reached positionBound)
  have verified : projectSeal (abs (timeline.state position)) (Keeper.committedLog image) =
      target.ballot.map (fun b => (b.epoch, holder b)) := by
    cases sampled : target.ballot with
    | none =>
      rw [sampled] at authority
      simp [projectSeal, authority]
    | some b =>
      rw [sampled] at authority
      obtain ⟨adopted, _, issued, latest⟩ := authority
      exact projectSeal_exact reached b.epoch (records adopted).length b.proposal b.tenure
        latest issued (by simp [Link.isSeal])
  exact ⟨position, image, started, returned, live, committed, cut, project_confirmed_view_exact reached committed
    session target.ballot verified sizeAgrees view image.floor head floor metadata⟩

/-- Both rounds of a linearizable Head can be attributed directly from the
observer states the driver reached. The reply projection uses the same
committed keeper image and owner that supplied the result. -/
theorem confirmed_head_from_observer_states {g : Genesis} (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    {actor invocation sampledAt response : Nat}
    (started : invocation ≤ sampledAt) (ordered : sampledAt ≤ response) (bounded : response ≤ timeline.stop)
    (vacant : (timeline.state invocation).observers actor = none) {sampling reader : Observe.State}
    (sampled : (timeline.state sampledAt).observers actor = some sampling)
    (confirmed : (timeline.state response).observers actor = some reader)
    (routing : timeline.ObserveRouting actor invocation response)
    {known : List (Entry Logkeeper.Contract.Bytes)} (knows : reader.known = links known)
    (knownCommitted : Committed g (abs (timeline.state invocation)) known)
    {caller : Option Ballot} {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (mode : reader.mode = .linearizable caller)
    (phase : (reader = sampling ∧ reader.phase = .sampling) ∨ reader.phase = .confirming target)
    (pinned : Observe.sampleTarget sampling = some target)
    (completed : (Observe.advance (Payload := Logkeeper.Contract.Bytes) reader .evaluate).2 =
      [.complete (.ok keeper view)])
    (session : Logkeeper.Contract.Session)
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length) :
    ∃ (position : Nat) (image : Sigma Logkeeper.Contract.Bytes),
      let state := abs (timeline.state position)
      let history := Keeper.committedLog image
      invocation ≤ position ∧ position < response ∧ state.images keeper = .live image ∧
      Committed g state history ∧ view.cut = history.length ∧
      projectConfirmedView target.ballot session view =
        Logkeeper.Contract.Spec.view (projectLive state history image.floor) session := by
  have first := timeline.read_matches_of_sampled_observer started (Nat.le_trans ordered bounded)
    vacant sampled (routing.through ordered)
  have final := timeline.read_matches_of_sampled_observer (Nat.le_trans started ordered) bounded
    vacant confirmed routing
  exact confirmed_head_at_driver_cut timeline bounded (first.through ordered) final knows knownCommitted
    mode phase pinned completed session sizeAgrees

/-- An acknowledged read can expose a shorter committed view under the
current history. Its seal and retained bytes come from the same prefix. -/
theorem projected_acknowledged_view_permitted {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {shadow history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (ordered : shadow <+: history)
    (session : Logkeeper.Contract.Session) (installed : List (Nat × Logkeeper.Contract.Holder))
    (sealRecorded : ∀ authority, projectSeal s shadow = some authority → authority ∈ installed)
    (sizeAgrees : ∀ bytes : Logkeeper.Contract.Bytes, PayloadSize.byteSize bytes = bytes.length)
    (view : Observe.View) (floor : Lsn) (head : view.head = (records shadow).length)
    (metadata : ViewMetadata view shadow view.floor) (readOnly : view.mine = false)
    (validFloor : 0 < view.floor ∧ view.floor ≤ view.head + 1 ∧ view.floor ≤ floor) :
    Logkeeper.Contract.Spec.permits (.live (projectLive s history floor)) installed session (.head .acknowledged)
      (.ok (.view (projectView view))) = true := by
  let live := projectLive s history floor
  have seen := committed.prefix ordered
  have ⟨epoch, viewTenure, ended, bytes⟩ := metadata
  have storedHead : view.head ≤ live.head := by
    rw [head]
    simpa [live, projectLive, Logkeeper.Contract.Live.head, records_projection_length] using (records_prefix ordered).length_le
  have terminal : view.ended = true → live.ended = some view.head := by
    intro closed
    cases terminal : endSize (links shadow) with
    | none => simp [terminal, closed] at ended
    | some size =>
      obtain ⟨suffix, exactHistory⟩ := ordered
      have sizeAtCut := (committed_end_head reached seen terminal).symm
      change endSize (links history) = some view.head
      rw [← exactHistory, links_append, endSize_append, terminal, head, sizeAtCut]
      rfl
  have shadowBounds : Logkeeper.Contract.Spec.shadowBounds live view.head view.floor view.ended = true := by
    have floorBound : view.floor ≤ min live.floor (view.head + 1) := Nat.le_min.mpr ⟨validFloor.2.2, validFloor.2.1⟩
    by_cases closed : view.ended = true
    · simp [Logkeeper.Contract.Spec.shadowBounds, Nat.ble_eq.mpr storedHead,
        Nat.ble_eq.mpr validFloor.1, Nat.ble_eq.mpr floorBound, closed, terminal closed]
    · simp [Logkeeper.Contract.Spec.shadowBounds, Nat.ble_eq.mpr storedHead,
        Nat.ble_eq.mpr validFloor.1, Nat.ble_eq.mpr floorBound, Bool.eq_false_iff.mpr closed]
  have exactBytes : Logkeeper.Contract.Spec.retained live.log view.floor view.head = view.retainedBytes := by
    have span : view.head = (projectRecords 0 shadow).length := head.trans (records_projection_length shadow 0).symm
    have kept := take_of_prefix (records_projection_prefix ordered 0) (Nat.le_of_eq span)
    unfold Logkeeper.Contract.Spec.retained
    change (((projectRecords 0 history).take view.head).drop (view.floor - 1)).foldl
      (fun size r => size + r.2.length) 0 = _
    rw [← kept, span, List.take_length]
    have retained := (retained_bytes_project sizeAgrees shadow 0 view.floor).trans bytes.symm
    simpa [Logkeeper.Contract.Spec.retained, ← records_projection_length shadow 0] using retained
  have ⟨currentEpoch, _⟩ := projected_seal_metadata reached committed
  change (live.sealed.map Prod.fst) = (latestSeal history).map Link.epoch at currentEpoch
  have authority : Logkeeper.Contract.Spec.epochLE view.epoch (live.sealed.map Prod.fst) = true ∧
      (match view.epoch, view.tenure.map tenure with
      | none, none => true
      | some e, some t => installed.any (fun (epoch, owner) => decide (epoch = e ∧ owner.tenure = t))
      | _, _ => false) = true := by
    cases selected : latestSeal shadow with
    | none => simp [selected] at epoch viewTenure
              simp [epoch, viewTenure, Logkeeper.Contract.Spec.epochLE]
    | some old =>
      obtain ⟨e, size, proposal, owner, rfl⟩ := latest_seal_shape selected
      have included := (links_prefix ordered).subset (List.mem_reverse.mp (List.mem_of_find?_eq_some selected))
      obtain ⟨latest, latestSeal, within⟩ := (committed_valid reached committed).link_before_latest_seal included
      obtain ⟨ballot, _, _, binds, projected⟩ := committed_seal_projection reached seen e size proposal owner selected
      have fields : e = ballot.epoch ∧ proposal = ballot.proposal ∧ owner = ballot.tenure := of_decide_eq_true binds
      have epochAtView : view.epoch = some e := by simpa [selected, Link.epoch] using epoch
      have tenureAtView : view.tenure = some owner := by simpa [selected] using viewTenure
      simp only [epochAtView, tenureAtView, currentEpoch, latestSeal, Option.map_some, Logkeeper.Contract.Spec.epochLE]
      exact ⟨Nat.ble_eq.mpr within, List.any_eq_true.mpr ⟨_, sealRecorded _ projected,
        decide_eq_true ⟨rfl, congrArg tenure fields.2.2.symm⟩⟩⟩
  change (Logkeeper.Contract.Spec.shadowBounds live view.head view.floor view.ended &&
    Logkeeper.Contract.Spec.epochLE view.epoch (live.sealed.map Prod.fst) && !view.mine &&
    (match view.epoch, view.tenure.map tenure with
      | none, none => true
      | some e, some t => installed.any (fun (epoch, owner) => decide (epoch = e ∧ owner.tenure = t))
      | _, _ => false) &&
    (!(Logkeeper.Contract.Spec.view live session).mine ||
      some view.retainedBytes == some (Logkeeper.Contract.Spec.retained live.log view.floor view.head))) = true
  rw [shadowBounds, authority.1, readOnly, authority.2, exactBytes] <;> simp

private def pageAt (history : List (Entry Logkeeper.Contract.Bytes)) (floor start maxEntries : Lsn) :
    Logkeeper.Contract.Page :=
  ⟨(records history).length, floor, (endSize (links history)).isSome,
    ((((records history).drop (start - 1)).take maxEntries).zipIdx start).map Prod.swap⟩

/-- A shadow page reads a committed prefix. Its physical floor may be exposed
when the current publication covers that floor. -/
theorem projected_shadow_page_permitted {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {shadow history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (ordered : shadow <+: history)
    (session : Logkeeper.Contract.Session) (installed : List (Nat × Logkeeper.Contract.Holder))
    (publishedFloor localFloor start maxEntries : Lsn)
    (positive : 0 < localFloor) (floorFits : localFloor ≤ (records shadow).length + 1)
    (supported : localFloor ≤ publishedFloor) (available : localFloor ≤ start) :
    Logkeeper.Contract.Spec.permits (.live (projectLive s history publishedFloor)) installed session
      (.read start maxEntries) (.ok (.page (pageAt shadow localFloor start maxEntries))) = true := by
  let live := projectLive s history publishedFloor
  let head := (records shadow).length
  have within : head ≤ live.head := by
    simpa [head, live, projectLive, Logkeeper.Contract.Live.head, records_projection_length] using
      (records_prefix ordered).length_le
  have terminal : (endSize (links shadow)).isSome = true → live.ended = some head := by
    intro ended
    cases last : endSize (links shadow) with
    | none => simp [last] at ended
    | some size =>
      obtain ⟨suffix, exactHistory⟩ := ordered
      have sizeAtCut := (committed_end_head reached (committed.prefix ⟨suffix, exactHistory⟩) last).symm
      change endSize (links history) = some (records shadow).length
      rw [← exactHistory, links_append, endSize_append, last, sizeAtCut]
      rfl
  have exactPrefix : (projectRecords 0 history).take head = projectRecords 0 shadow := by
    change (projectRecords 0 history).take (records shadow).length = projectRecords 0 shadow
    rw [← records_projection_length shadow 0]
    exact (take_of_prefix (records_projection_prefix ordered 0) (Nat.le_refl _)).symm.trans List.take_length
  have exactBytes : Logkeeper.Contract.Spec.pageRecords live.log head start maxEntries =
      (pageAt shadow localFloor start maxEntries).records := by
    have nonzero := Nat.ne_of_gt (Nat.lt_of_lt_of_le positive available)
    simp only [live, projectLive, Logkeeper.Contract.Spec.pageRecords, nonzero, ite_false, exactPrefix]
    simpa only [pageAt, Logkeeper.Contract.Spec.pageRecords, nonzero, ite_false,
      ← records_projection_length shadow 0, List.take_length] using
      page_projection_exact shadow 0 start maxEntries (Nat.pos_of_ne_zero nonzero)
  have supportedCopy : localFloor ≤ min live.floor (head + 1) := Nat.le_min.mpr ⟨supported, floorFits⟩
  have bounds : Logkeeper.Contract.Spec.shadowBounds live head localFloor (endSize (links shadow)).isSome = true := by
    have positiveFloor : 1 ≤ localFloor := positive
    by_cases closed : (endSize (links shadow)).isSome = true
    · simp [Logkeeper.Contract.Spec.shadowBounds, within, positiveFloor, supportedCopy, closed, terminal closed]
    · simp [Logkeeper.Contract.Spec.shadowBounds, within, positiveFloor, supportedCopy, Bool.eq_false_iff.mpr closed]
  change (Logkeeper.Contract.Spec.shadowBounds live head localFloor (endSize (links shadow)).isSome &&
    Nat.ble localFloor start && decide ((pageAt shadow localFloor start maxEntries).records =
      Logkeeper.Contract.Spec.pageRecords live.log head start maxEntries)) = true
  simp [bounds, available, exactBytes]

/-- A page of a committed cut admits the exact requested byte slice, including
the terminal size when the cut contains End. -/
theorem projected_page_permitted {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (session : Logkeeper.Contract.Session)
    (installed : List (Nat × Logkeeper.Contract.Holder)) (floor start maxEntries : Lsn)
    (positive : 0 < floor) (floorFits : floor ≤ (records history).length + 1) (available : floor ≤ start) :
    let head := (records history).length
    let ended := (endSize (links history)).isSome
    let page := ((((records history).drop (start - 1)).take maxEntries).zipIdx start).map Prod.swap
    Logkeeper.Contract.Spec.permits (.live (projectLive s history floor)) installed session (.read start maxEntries)
      (.ok (.page ⟨head, floor, ended, page⟩)) = true :=
  projected_shadow_page_permitted reached committed List.prefix_rfl session installed floor floor start maxEntries
    positive floorFits (Nat.le_refl _) available

/-- A keeper can discard records before a quorum has published the new
floor. A public response may expose only the supported floor. -/
def publishKeeperRead (supportedFloor : Lsn) (candidate : Except Lsn Logkeeper.Contract.Page) :
    Logkeeper.Contract.Response :=
  match candidate with
  | .error floor =>
      if floor ≤ supportedFloor then .err (.trimmed floor) else .err .unavailable
  | .ok page =>
      if page.floor ≤ supportedFloor then .ok (.page page) else .err .unavailable

theorem projected_keeper_page_at_tip {g : Genesis} {s : System Logkeeper.Contract.Bytes}
    (reached : Reachable g s) {member : Member} {image : Sigma Logkeeper.Contract.Bytes}
    (live : s.keepers member = .live image) (session : Logkeeper.Contract.Session)
    (installed : List (Nat × Logkeeper.Contract.Holder)) (floor supportedFloor start maxEntries : Lsn)
    (confirmed : supportedFloor ≤ floor) (available : image.floor ≤ start) :
    Logkeeper.Contract.Spec.permits (.live (projectLive s (committedTip reached) floor)) installed session
      (.read start maxEntries)
      (publishKeeperRead supportedFloor (.ok (pageAt (Keeper.committedLog image) image.floor start maxEntries))) = true := by
  unfold publishKeeperRead
  change Logkeeper.Contract.Spec.permits _ _ _ _
    (if image.floor ≤ supportedFloor then _ else _) = true
  split
  · rename_i supported
    obtain ⟨positive, fits⟩ := keeper_floor_fits reached (show s.images member.keeper = .live image from live)
    obtain ⟨committed, longest⟩ := committed_tip_spec reached
    exact projected_shadow_page_permitted reached committed (longest _ (keeper_cut_committed reached live))
      session installed floor image.floor start maxEntries positive fits (Nat.le_trans supported confirmed) available
  · rfl

omit [PayloadSize Logkeeper.Contract.Bytes] in
theorem published_trimmed_read_permitted (live : Logkeeper.Contract.Live)
    (session : Logkeeper.Contract.Session) (installed : List (Nat × Logkeeper.Contract.Holder))
    (floor supportedFloor start maxEntries : Lsn) (confirmed : supportedFloor ≤ live.floor)
    (below : start < floor) :
    Logkeeper.Contract.Spec.permits (.live live) installed session (.read start maxEntries)
      (publishKeeperRead supportedFloor (.error floor)) = true := by
  change Logkeeper.Contract.Spec.permits _ _ _ _
    (if floor ≤ supportedFloor then .err (.trimmed floor) else .err .unavailable) = true
  split
  · rename_i supported
    simp [Logkeeper.Contract.Spec.permits, below, Nat.le_trans supported confirmed]
  · rfl

end SealProjection

private theorem projected_record_put_success (quota : Logkeeper.Contract.Limits)
    (session : Logkeeper.Contract.Session) (live : Logkeeper.Contract.Live) (ballot : Ballot)
    (bytes : Logkeeper.Contract.Bytes) (position : Lsn)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : session.holder = holder ballot) (authorized : session.authorized = true)
    (available : live.floor ≤ position) (atTail : position = live.head + 1)
    (openStream : live.ended = none)
    (room : Logkeeper.Contract.Spec.retained live.log live.floor live.head + bytes.length ≤ quota.quota) :
    (Logkeeper.Contract.Spec.put quota (.live live) session ballot.epoch position bytes).success =
      some (.position position, .live (Logkeeper.Contract.Spec.addRecord live (ballot.epoch, bytes))) := by
  have canWrite : session.mayWrite = true := by
    simp [Logkeeper.Contract.Session.mayWrite, authorized, requester, holder, tenure, writer]
  have holds : Logkeeper.Contract.Spec.holds live.sealed session ballot.epoch = true :=
    Logkeeper.Contract.holds_iff.mpr ⟨by rw [requester, active], by simp [requester, holder, tenure, writer]⟩
  have writerRefusals := Logkeeper.Contract.writerRefusals_nil.mpr ⟨canWrite, holds⟩
  have floorOk : live.floor ≤ live.head + 1 := atTail ▸ available
  have noRecord : live.log[live.head]? = none := by
    exact List.getElem?_eq_none (by simp [Logkeeper.Contract.Live.head])
  simp [Logkeeper.Contract.Spec.put, Logkeeper.Contract.Spec.decidePut, Logkeeper.Contract.decideWith_success,
    writerRefusals, Logkeeper.Contract.Spec.Scalar.belowFloor, floorOk, Logkeeper.Contract.Spec.recordRefusals,
    Logkeeper.Contract.Spec.Scalar.putGap, noRecord, atTail, openStream, Nat.not_lt_of_ge room,
    Logkeeper.Contract.Spec.rejectWhen, Logkeeper.Contract.Spec.forbid]

theorem projected_record_put_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot)
    (bytes : Logkeeper.Contract.Bytes) (position : Lsn)
    (projection : frame.before.state.stream = .live live)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true)
    (available : live.floor ≤ position) (atTail : position = live.head + 1)
    (openStream : live.ended = none)
    (room : Logkeeper.Contract.Spec.retained live.log live.floor live.head + bytes.length ≤ x.limits.quota)
    (put : frame.atom = .put ballot.epoch position bytes)
    (after : frame.after.state = {frame.before.state with
      stream := .live (Logkeeper.Contract.Spec.addRecord live (ballot.epoch, bytes))})
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have added := projected_record_put_success x.limits frame.work.call.session live ballot bytes position
    active writer requester authorized available atTail openStream room
  exact ⟨by simp [Logkeeper.Contract.ordinary, put, projection, added, after], by simp [outsideAdoption]⟩

private theorem projected_matching_record_put_success (limits : Logkeeper.Contract.Limits)
    (session : Logkeeper.Contract.Session) (live : Logkeeper.Contract.Live) (ballot : Ballot)
    (bytes : Logkeeper.Contract.Bytes) (position : Lsn)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : session.holder = holder ballot) (authorized : session.authorized = true)
    (positive : 0 < position) (available : live.floor ≤ position)
    (existing : live.log[position - 1]? = some (ballot.epoch, bytes)) :
    (Logkeeper.Contract.Spec.put limits (.live live) session ballot.epoch position bytes).success =
      some (.position position, .live live) := by
  have canWrite : session.mayWrite = true := by
    simp [Logkeeper.Contract.Session.mayWrite, authorized, requester, holder, tenure, writer]
  have holds : Logkeeper.Contract.Spec.holds live.sealed session ballot.epoch = true :=
    Logkeeper.Contract.holds_iff.mpr ⟨by rw [requester, active], by simp [requester, holder, tenure, writer]⟩
  have writerRefusals := Logkeeper.Contract.writerRefusals_nil.mpr ⟨canWrite, holds⟩
  have indexFits := (List.getElem?_eq_some_iff.mp existing).1
  have within : position ≤ live.head := by
    change position ≤ live.log.length
    have bound : position - 1 + 1 ≤ live.log.length := Nat.succ_le_of_lt indexFits
    simpa only [Nat.sub_add_cancel positive] using bound
  have noGap : ¬ live.head + 1 < position := Nat.not_lt_of_ge (Nat.le_trans within (Nat.le_succ _))
  have beforeTail : position ≠ live.head + 1 := Nat.ne_of_lt (Nat.lt_of_le_of_lt within (Nat.lt_succ_self _))
  simp [Logkeeper.Contract.Spec.put, Logkeeper.Contract.Spec.decidePut, Logkeeper.Contract.decideWith_success,
    writerRefusals, Logkeeper.Contract.Spec.Scalar.belowFloor, Logkeeper.Contract.Spec.recordRefusals,
    Logkeeper.Contract.Spec.Scalar.putGap, noGap, Nat.ne_of_gt positive, existing, beforeTail, Nat.not_lt_of_ge available,
    Logkeeper.Contract.Spec.rejectWhen, Logkeeper.Contract.Spec.forbid]

/-- An Append's matching overlap consumes a put atom at the observed cut
without adding another committed record. -/
theorem projected_matching_record_put_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot)
    (bytes : Logkeeper.Contract.Bytes) (position : Lsn)
    (projection : frame.before.state.stream = .live live)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true)
    (positive : 0 < position) (available : live.floor ≤ position)
    (existing : live.log[position - 1]? = some (ballot.epoch, bytes))
    (put : frame.atom = .put ballot.epoch position bytes) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have admitted := projected_matching_record_put_success x.limits frame.work.call.session live ballot bytes position
    active writer requester authorized positive available existing
  have unchanged : {frame.before.state with stream := .live live} = frame.before.state := by
    rw [← projection]
  exact ⟨by simp [Logkeeper.Contract.ordinary, put, projection, admitted, unchanged, inert], by simp [outsideAdoption]⟩

private theorem can_adopt_issued_call (state : Logkeeper.Contract.State) (call : Logkeeper.Contract.Call)
    (ballot : Ballot) (requester : call.session.holder = holder ballot)
    (uncertain : call.result.unknown = true)
    (recorded : (ballot.epoch, holder ballot) ∈ state.installed)
    (withinEpoch : ∀ epoch, state.returnedEpoch = some epoch → epoch ≤ ballot.epoch) :
    state.canAdopt call ballot.epoch = true := by
  have listed : (state.installed.any fun installed =>
      decide (installed = (ballot.epoch, call.session.holder))) = true := by
    rw [requester]
    exact List.any_eq_true.mpr ⟨_, recorded, decide_eq_true rfl⟩
  have beforeReturn : (state.returnedEpoch.all fun epoch => Nat.ble epoch ballot.epoch) = true := by
    cases returned : state.returnedEpoch with
    | none => rfl
    | some epoch => exact Nat.ble_eq.mpr (withinEpoch epoch returned)
  simp [Logkeeper.Contract.State.canAdopt, uncertain, listed, beforeReturn]

/-- Adoption uses the issuing ballot to validate the unknown put and then
restores the visible authority until the adopting Seal takes effect. -/
theorem projected_record_put_adopted (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot)
    (bytes : Logkeeper.Contract.Bytes) (position : Lsn)
    (projection : frame.before.state.stream = .live live) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true)
    (uncertain : frame.work.call.result.unknown = true)
    (recorded : (ballot.epoch, holder ballot) ∈ frame.before.state.installed)
    (withinEpoch : ∀ epoch, frame.before.state.returnedEpoch = some epoch → epoch ≤ ballot.epoch)
    (attributed : frame.work.call.adoptionEpoch = some ballot.epoch)
    (available : live.floor ≤ position) (atTail : position = live.head + 1)
    (openStream : live.ended = none)
    (room : Logkeeper.Contract.Spec.retained live.log live.floor live.head + bytes.length ≤ x.limits.quota)
    (put : frame.atom = .put ballot.epoch position bytes)
    (after : frame.after.state = {frame.before.state with
      stream := .live (Logkeeper.Contract.Spec.addRecord live (ballot.epoch, bytes))
      adoptingBefore := some (max (frame.before.state.adoptingBefore.getD 0) ballot.epoch)}) : frame.Adopted x := by
  have canAdopt := can_adopt_issued_call frame.before.state frame.work.call ballot
    requester uncertain recorded withinEpoch
  let temporary := {live with sealed := some (ballot.epoch, holder ballot)}
  have added := projected_record_put_success x.limits frame.work.call.session temporary ballot bytes position
    rfl writer requester authorized available atTail openStream room
  have override : frame.before.state.overrideHolder ballot.epoch frame.work.call.session.holder = .live temporary := by
    simp [Logkeeper.Contract.State.overrideHolder, projection, requester, temporary]
  simp [Logkeeper.Contract.KernelFrame.Adopted, Logkeeper.Contract.adopted, attributed, canAdopt,
    Logkeeper.Contract.adoptionDecision, put, override, added, Logkeeper.Contract.State.restoreHolder,
    projection, temporary, Logkeeper.Contract.Spec.addRecord, Logkeeper.Contract.Stream.sealed, after]

theorem projected_append_ack_frame_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (epoch first : Nat) (batch : List Logkeeper.Contract.Bytes)
    (op : frame.work.call.op = .mut (.append epoch first batch))
    (returned : frame.work.call.result = .ok (.position (first + batch.length - 1)))
    (validArgs : Logkeeper.Contract.Spec.argOk x.limits first batch = true) (positive : 0 < first)
    (published : Logkeeper.Contract.acknowledgedRecords frame.before.state.stream epoch first batch = true)
    (acknowledging : frame.atom = .acknowledge) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have position : Nat.blt 0 first = true := Nat.blt_eq.mpr positive
  have ack : Logkeeper.Contract.ackResult x.limits frame.before.state frame.work.call = true := by
    simp [Logkeeper.Contract.ackResult, op, returned, validArgs, position, published]
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, acknowledging, Logkeeper.Contract.guarded, ack, inert]

theorem projected_observation_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (observation : Logkeeper.Contract.Obs)
    (op : frame.work.call.op = .obs observation)
    (permitted : Logkeeper.Contract.Spec.permits frame.before.state.stream frame.before.state.installed
      frame.work.call.session observation frame.work.call.result = true)
    (acknowledged : Logkeeper.Contract.observationAck x.calls frame.work.call observation = true)
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, whole, op, acknowledged, permitted, Logkeeper.Contract.guarded, inert]

theorem projected_linearizable_head_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (view : Logkeeper.Contract.View)
    (projection : frame.before.state.stream = .live live)
    (exactView : view = Logkeeper.Contract.Spec.view live frame.work.call.session)
    (op : frame.work.call.op = .obs (.head .linearizable))
    (returned : frame.work.call.result = .ok (.view view))
    (acknowledged : Logkeeper.Contract.ackLower x.calls frame.work.call ≤ view.head)
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have covers : Logkeeper.Contract.observationAck x.calls frame.work.call (.head .linearizable) = true := by
    simpa [Logkeeper.Contract.observationAck, returned, Nat.ble_eq] using acknowledged
  have permits : Logkeeper.Contract.Spec.permits frame.before.state.stream frame.before.state.installed
      frame.work.call.session (.head .linearizable) frame.work.call.result = true := by
    simp [Logkeeper.Contract.Spec.permits, projection, returned, exactView]
  exact projected_observation_ordinary x frame (.head .linearizable) op permits covers whole inert outsideAdoption

/-- The shell can place either the revalidated view or its unavailable
result at an ordinary Head frame. -/
theorem projected_attributed_head_ordinary (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (authority : Option Ballot) (first attributed : Observe.View)
    (confirmed : first.cut ≤ attributed.cut ∧ first.floor ≤ attributed.floor →
      ∃ live, frame.before.state.stream = .live live ∧
        projectConfirmedView authority frame.work.call.session attributed =
          Logkeeper.Contract.Spec.view live frame.work.call.session ∧
        Logkeeper.Contract.ackLower x.calls frame.work.call ≤ attributed.head)
    (op : frame.work.call.op = .obs (.head .linearizable))
    (returned : frame.work.call.result = resolveAttributedHead authority frame.work.call.session first attributed)
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  by_cases retained : first.cut ≤ attributed.cut ∧ first.floor ≤ attributed.floor
  · obtain ⟨live, projection, exactView, acknowledged⟩ := confirmed retained
    have answered : frame.work.call.result =
        .ok (.view (projectConfirmedView authority frame.work.call.session attributed)) := by
      simpa only [resolveAttributedHead, ite_eq_left retained] using returned
    exact projected_linearizable_head_ordinary x frame live _ projection exactView op answered acknowledged
      whole inert outsideAdoption
  · have unavailable : frame.work.call.result = .err .unavailable := by
      simpa only [resolveAttributedHead, ite_eq_right retained] using returned
    apply projected_observation_ordinary x frame (.head .linearizable) op _ _ whole inert outsideAdoption
    · simp [Logkeeper.Contract.Spec.permits, unavailable]
    · simp [Logkeeper.Contract.observationAck, unavailable]

/-- Equal cuts do not excuse an older floor in the attribution round. -/
theorem head_attribution_rejects_an_older_floor (session : Logkeeper.Contract.Session) :
    resolveAttributedHead none session ⟨2, 1, 2, some 1, some .writer, false, false, 0⟩
      ⟨2, 1, 1, some 1, some .writer, true, false, 1⟩ = .err .unavailable := rfl

/-- Create opens the empty genesis or stutters on a stream that is already
open under the same address. -/
theorem projected_create_ordinary (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (stream : Logkeeper.Contract.StreamId) (authorized : frame.work.call.session.mayWrite = true)
    (openStream : frame.before.state.stream.ended = none)
    (op : frame.work.call.op = .mut (.create stream)) (returned : frame.work.call.result = .ok (.stream stream))
    (whole : frame.atom = .whole) (after : frame.after.state = {
      frame.before.state with stream := Logkeeper.Contract.Spec.createState frame.before.state.stream})
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, whole, op, returned, Logkeeper.Contract.Spec.decide,
    Logkeeper.Contract.Spec.Scalar.decideCreate, openStream, authorized, Logkeeper.Contract.Spec.rejectWhen,
    Logkeeper.Contract.Spec.forbid, Logkeeper.Contract.Spec.decideWith, Logkeeper.Contract.guarded,
    Logkeeper.Contract.State.install, Logkeeper.Contract.Call.sealEpoch, Logkeeper.Contract.mutationAck, after]

/-- A durable Ended reply identifies a terminal size at the current tip,
including when the replying genesis keeper has departed. -/
theorem projected_create_ended_ordinary [PayloadSize Logkeeper.Contract.Bytes]
    (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    {g : Genesis} {s : System Logkeeper.Contract.Bytes} (reached : Reachable g s)
    {delivery : Delivery Logkeeper.Contract.Bytes} (recorded : delivery ∈ s.delivered)
    (stream : Logkeeper.Contract.StreamId) (floor size : Nat) (answered : delivery.answer = .ended size)
    (projection : frame.before.state.stream = .live (projectLive s (committedTip reached) floor))
    (op : frame.work.call.op = .mut (.create stream)) (returned : frame.work.call.result = .err (.ended size))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  obtain ⟨_, committed, terminal⟩ := ended_reply_definite reached recorded answered
  have ended : frame.before.state.stream.ended = some size := by
    rw [projection]
    exact committed_end_at_tip reached committed terminal
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, whole, op, returned, Logkeeper.Contract.Response.unknown,
    Logkeeper.Contract.Spec.decide, Logkeeper.Contract.Spec.Scalar.decideCreate, ended,
    Logkeeper.Contract.Spec.decideWith, Logkeeper.Contract.Refusal.matches, Logkeeper.Contract.Mut.epoch,
    Logkeeper.Contract.guarded, inert]

private theorem projected_seal_success (limits : Logkeeper.Contract.Limits) (session : Logkeeper.Contract.Session)
    (live : Logkeeper.Contract.Live) (ballot : Ballot) (policy : Guard)
    (requester : session.holder = holder ballot) (authorized : session.authorized = true)
    (canSeal : ∀ current owner, live.sealed = some (current, owner) →
      current < ballot.epoch ∨ (current = ballot.epoch ∧ owner = holder ballot)) :
    (Logkeeper.Contract.Spec.decide limits (.live live) session (.seal ballot.epoch (guard policy))).success =
      some (.position live.head, .live {live with sealed := some (ballot.epoch, holder ballot)}) := by
  have admitted : Logkeeper.Contract.Spec.decideSeal live.sealed session ballot.epoch = true := by
    cases sealed : live.sealed with
    | none => simp [Logkeeper.Contract.Spec.decideSeal, authorized]
    | some authority =>
      obtain ⟨current, owner⟩ := authority
      simpa [Logkeeper.Contract.Spec.decideSeal, sealed, authorized, requester] using canSeal current owner sealed
  have sealed := Logkeeper.Contract.seal_admitted (limits := limits) (guard := guard policy) admitted
  rwa [requester] at sealed

/-- A published Seal installs its ballot at the inherited head. A higher
Seal can also close the preceding block of adopted mutations. -/
theorem projected_seal_ordinary (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (live : Logkeeper.Contract.Live) (ballot : Ballot) (policy : Guard)
    (projection : frame.before.state.stream = .live live)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true)
    (canSeal : ∀ current owner, live.sealed = some (current, owner) →
      current < ballot.epoch ∨ (current = ballot.epoch ∧ owner = holder ballot))
    (op : frame.work.call.op = .mut (.seal ballot.epoch (guard policy)))
    (returned : frame.work.call.result = .ok (.position live.head))
    (acknowledged : Logkeeper.Contract.ackLower x.calls frame.work.call ≤ live.head)
    (whole : frame.atom = .whole)
    (after : frame.after.state = frame.before.state.install
      (.live {live with sealed := some (ballot.epoch, holder ballot)}) frame.work.call)
    (closesAdoption : ∀ lower, frame.before.state.adoptingBefore = some lower → lower < ballot.epoch) :
    frame.Ordinary x := by
  have sealed := projected_seal_success x.limits frame.work.call.session live ballot policy
    requester authorized canSeal
  have base : Logkeeper.Contract.ordinary x.limits x.calls frame.before.state frame.work.call frame.atom =
      some frame.after.state := by
    simp [Logkeeper.Contract.ordinary, whole, op, returned, projection, sealed,
      Logkeeper.Contract.guarded, Logkeeper.Contract.mutationAck, Nat.ble_eq.mpr acknowledged, after]
  refine ⟨base, fun lower pending => ⟨?_, ?_⟩⟩
  · simp [Logkeeper.Contract.Call.sealEpoch, op, Nat.blt_eq.mpr (closesAdoption lower pending)]
  · simp [after, Logkeeper.Contract.State.install, Logkeeper.Contract.Call.sealEpoch,
      Logkeeper.Contract.Stream.sealed, op]

/-- A recovered Seal installs the same authority even when its original
call did not return a definite result. -/
theorem projected_uncertain_seal_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot) (policy : Guard)
    (projection : frame.before.state.stream = .live live)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true)
    (canSeal : ∀ current owner, live.sealed = some (current, owner) →
      current < ballot.epoch ∨ (current = ballot.epoch ∧ owner = holder ballot))
    (op : frame.work.call.op = .mut (.seal ballot.epoch (guard policy)))
    (uncertain : frame.work.call.result.unknown = true) (whole : frame.atom = .whole)
    (after : frame.after.state = frame.before.state.install
      (.live {live with sealed := some (ballot.epoch, holder ballot)}) frame.work.call)
    (closesAdoption : ∀ lower, frame.before.state.adoptingBefore = some lower → lower < ballot.epoch) :
    frame.Ordinary x := by
  have sealed := projected_seal_success x.limits frame.work.call.session live ballot policy
    requester authorized canSeal
  refine ⟨?_, fun lower pending => ⟨?_, ?_⟩⟩
  · cases result : frame.work.call.result with
    | ok value => simp [result, Logkeeper.Contract.Response.unknown] at uncertain
    | err reason =>
      rw [result] at uncertain
      simp [Logkeeper.Contract.ordinary, whole, op, result, uncertain, projection, sealed, after]
  · simp [Logkeeper.Contract.Call.sealEpoch, op, Nat.blt_eq.mpr (closesAdoption lower pending)]
  · simp [after, Logkeeper.Contract.State.install, Logkeeper.Contract.Call.sealEpoch,
      Logkeeper.Contract.Stream.sealed, op]

/-- A guarded Writer's proposed Activity is public only if the
in-call confirmation still permits this epoch to be installed. -/
def resolveConfirmedWriterActivity (epoch : Nat) (policy : Guard) (quietMs : Nat)
    (confirmation : Option Observe.View) : Logkeeper.Contract.Response :=
  match policy, confirmation with
  | .quiet requested, some view =>
    if quietMs == requested && view.epoch.all (fun current => current < epoch) then .err (.active quietMs)
    else .err .unavailable
  | _, _ => .err .unavailable

private theorem resolved_writer_activity_eligible {epoch quietMs : Nat} {policy : Guard} {view : Observe.View}
    (resolved : resolveConfirmedWriterActivity epoch policy quietMs (some view) = .err (.active quietMs)) :
    view.epoch.all (fun current => decide (current < epoch)) = true := by
  cases policy with
  | none => simp [resolveConfirmedWriterActivity] at resolved
  | quiet requested =>
    by_cases eligible : view.epoch.all (fun current => decide (current < epoch)) = true
    · exact eligible
    · simp [resolveConfirmedWriterActivity, eligible] at resolved

theorem projected_confirmed_writer_activity_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live)
    (epoch quietMs : Nat) (view : Observe.View)
    (projection : frame.before.state.stream = .live live)
    (authorized : frame.work.call.session.mayWrite = true) (positive : 0 < quietMs)
    (authority : view.epoch = live.sealed.map Prod.fst)
    (op : frame.work.call.op = .mut (.seal epoch (.quiet quietMs)))
    (resolved : resolveConfirmedWriterActivity epoch (.quiet quietMs) quietMs (some view) = .err (.active quietMs))
    (returned : frame.work.call.result = .err (.active quietMs))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have eligible := resolved_writer_activity_eligible resolved
  have later : live.sealed.all (fun current => decide (current.1 < epoch)) = true := by
    rw [authority, Option.all_map] at eligible
    exact eligible
  have guard : Logkeeper.Contract.Spec.permitsActive
      (.live live) frame.work.call.session (.seal epoch (.quiet quietMs)) quietMs = true := by
    simp [Logkeeper.Contract.Spec.permitsActive, authorized, positive, later]
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, whole, op, returned, Logkeeper.Contract.Response.unknown,
    Logkeeper.Contract.Mut.epoch, Logkeeper.Contract.fenceHint, Logkeeper.Contract.guarded, inert,
    projection, guard]

/-- The selected publication reply witnesses the confirmed activity's
eligible epoch within the same invocation and response window. -/
theorem confirmed_activity_authority_at_driver_cut [PayloadSize Logkeeper.Contract.Bytes] {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes)
    {invocation response : Nat} (bounded : response ≤ timeline.stop) {sampling reader : Observe.State}
    (samplingMatched : timeline.ReadMatches invocation response sampling)
    (matched : timeline.ReadMatches invocation response reader)
    {known : List (Entry Logkeeper.Contract.Bytes)} (knows : reader.known = links known)
    (knownCommitted : Committed g (abs (timeline.state invocation)) known)
    {caller : Option Ballot} {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (pinned : Observe.sampleTarget sampling = some target)
    (answered : Observe.confirmed reader caller target = some (keeper, view)) {epoch quietMs : Nat} {policy : Guard}
    (resolved : resolveConfirmedWriterActivity epoch policy quietMs (some view) = .err (.active quietMs)) :
    ∃ (position : Nat) (image : Sigma Logkeeper.Contract.Bytes),
      let state := abs (timeline.state position)
      let history := Keeper.committedLog image
      invocation ≤ position ∧ position < response ∧ state.images keeper = .live image ∧
      Committed g state history ∧ view.epoch = (projectLive state history image.floor).sealed.map Prod.fst ∧
      ((projectLive state history image.floor).sealed.all fun current => current.1 < epoch) = true := by
  obtain ⟨position, image, started, returned, live, committed, _, _, _, metadata, _⟩ :=
    timeline.confirmed_at bounded samplingMatched matched knows knownCommitted pinned answered
  have reached := impl_laws (timeline.reached (Nat.le_trans (Nat.le_of_lt returned) bounded))
  have sealEpochs := (projected_seal_metadata reached committed).1
  have authority : view.epoch =
      (projectLive (abs (timeline.state position)) (Keeper.committedLog image) image.floor).sealed.map Prod.fst :=
    metadata.1.trans sealEpochs.symm
  have eligible := resolved_writer_activity_eligible resolved
  rw [authority, Option.all_map] at eligible
  exact ⟨position, image, started, returned, live, committed, authority, eligible⟩

/-- The reported interval is taken from a real keeper vote. Confirmation
determines whether the guarded Writer may expose that refusal at this cut. -/
theorem projected_reported_writer_activity_ordinary [PayloadSize Logkeeper.Contract.Bytes]
    {g : Genesis} {s : System Logkeeper.Contract.Bytes} {machine : Seal.State Logkeeper.Contract.Bytes}
    (reached : Reachable g s) (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (live : Logkeeper.Contract.Live) (requested quietMs : Nat) (view : Observe.View)
    (writer : machine.ballot.tenure = .writer) (policy : machine.guard = .quiet requested)
    (reported : Seal.report machine = some (.active quietMs))
    (receipts : ∀ keeper, Seal.votes machine keeper = some (.active quietMs) →
      ∃ d ∈ s.delivered, d.message.context.keeper = keeper ∧
        d.message.request = .promise machine.ballot machine.guard ∧ d.answer = .active quietMs)
    (projection : frame.before.state.stream = .live live) (authorized : frame.work.call.session.mayWrite = true)
    (authority : view.epoch = live.sealed.map Prod.fst)
    (op : frame.work.call.op = .mut (.seal machine.ballot.epoch (.quiet requested)))
    (resolved : resolveConfirmedWriterActivity machine.ballot.epoch (.quiet requested) quietMs (some view) = .err (.active quietMs))
    (returned : frame.work.call.result = .err (.active quietMs))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  obtain ⟨_, _, keeper, _, voted⟩ := Seal.reported_activity_witness machine quietMs reported
  obtain ⟨delivery, recorded, _, sent, answer⟩ := receipts keeper voted
  rw [policy] at sent
  obtain ⟨same, idle, _, _⟩ := writer_active_delivery reached recorded writer sent answer
  subst quietMs
  exact projected_confirmed_writer_activity_ordinary x frame live machine.ballot.epoch requested view
    projection authorized (Nat.lt_of_le_of_lt (Nat.zero_le _) idle) authority op resolved returned whole inert
    outsideAdoption

/-- A majority's proposed refusal can be placed at the actual delivered
confirmation with the requested interval and the authority observed there. -/
theorem reported_writer_activity_at_driver_cut [PayloadSize Logkeeper.Contract.Bytes] {g : Genesis}
    (timeline : DriverTimeline g Logkeeper.Contract.Bytes) (x : Logkeeper.Contract.Observed)
    {invocation response : Nat} (bounded : response ≤ timeline.stop) {sampling reader : Observe.State}
    (samplingMatched : timeline.ReadMatches invocation response sampling)
    (matched : timeline.ReadMatches invocation response reader)
    {known : List (Entry Logkeeper.Contract.Bytes)} (knows : reader.known = links known)
    (knownCommitted : Committed g (abs (timeline.state invocation)) known)
    {caller : Option Ballot} {target : Observe.Target} {keeper : KeeperId} {view : Observe.View}
    (mode : reader.mode = .linearizable caller)
    (phase : (reader = sampling ∧ reader.phase = .sampling) ∨ reader.phase = .confirming target)
    (pinned : Observe.sampleTarget sampling = some target)
    (completed : (Observe.advance (Payload := Logkeeper.Contract.Bytes) reader .evaluate).2 =
      [.complete (.ok keeper view)])
    {machine : Seal.State Logkeeper.Contract.Bytes} {requested quietMs : Nat}
    (writer : machine.ballot.tenure = .writer) (policy : machine.guard = .quiet requested)
    (reported : Seal.report machine = some (.active quietMs))
    (receipts : ∀ source, Seal.votes machine source = some (.active quietMs) →
      ∃ d ∈ (abs (timeline.state response)).delivered, d.message.context.keeper = source ∧
        d.message.request = .promise machine.ballot machine.guard ∧ d.answer = .active quietMs)
    (resolved : resolveConfirmedWriterActivity machine.ballot.epoch (.quiet requested) quietMs (some view) = .err (.active quietMs)) :
    ∃ (position : Nat) (image : Sigma Logkeeper.Contract.Bytes),
      let state := abs (timeline.state position)
      let history := Keeper.committedLog image
      let live := projectLive state history image.floor
      invocation ≤ position ∧ position < response ∧ state.images keeper = .live image ∧
      Committed g state history ∧
      ∀ frame : Logkeeper.Contract.KernelFrame, frame.before.state.stream = .live live →
        frame.work.call.session.mayWrite = true →
        frame.work.call.op = .mut (.seal machine.ballot.epoch (.quiet requested)) →
        frame.work.call.result = .err (.active quietMs) → frame.atom = .whole →
        frame.after.state = frame.before.state → frame.before.state.adoptingBefore = none →
        frame.Ordinary x := by
  have answered := observe_completion_confirms mode phase pinned completed
  obtain ⟨position, image, started, returned, live, committed, authority, _⟩ :=
    confirmed_activity_authority_at_driver_cut timeline bounded samplingMatched matched knows knownCommitted
      pinned answered resolved
  refine ⟨position, image, started, returned, live, committed, ?_⟩
  intro frame projected authorized op responseResult whole inert outsideAdoption
  exact projected_reported_writer_activity_ordinary (impl_laws (timeline.reached bounded)) x frame
    (projectLive (abs (timeline.state position)) (Keeper.committedLog image) image.floor) requested quietMs view
    writer policy reported receipts projected authorized authority op resolved responseResult whole inert outsideAdoption

private theorem projected_trim_success (limits : Logkeeper.Contract.Limits) (session : Logkeeper.Contract.Session)
    (live : Logkeeper.Contract.Live) (ballot : Ballot) (through : Lsn)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : session.holder = holder ballot) (authorized : session.authorized = true)
    (within : through ≤ live.head) :
    (Logkeeper.Contract.Spec.decide limits (.live live) session (.trim ballot.epoch through)).success =
      some (.unit, .live {live with floor := max live.floor (through + 1)}) := by
  have canWrite : session.mayWrite = true := by
    simp [Logkeeper.Contract.Session.mayWrite, authorized, requester, holder, tenure, writer]
  have holds : Logkeeper.Contract.Spec.holds live.sealed session ballot.epoch = true := by
    simp [Logkeeper.Contract.Spec.holds, Logkeeper.Contract.Spec.Scalar.holds, active, requester, holder, tenure, writer]
  exact Logkeeper.Contract.trim_admitted (by simp [Logkeeper.Contract.Spec.decideTrim, canWrite, holds, within])

/-- A published prefix through the Holder's own Seal projects its exact
ballot, even while later issued entries are still awaiting publication. -/
theorem holder_cut_projection [PayloadSize Logkeeper.Contract.Bytes] {g : Genesis}
    {s : System Logkeeper.Contract.Bytes}
    {ballot : Ballot} {machine : Holder.State Logkeeper.Contract.Bytes}
    (reached : Reachable g s) (held : HolderAt g s ballot machine)
    (publishedOwnSeal : machine.sealCut ≤ Holder.published machine) :
    let history := machine.issued.take (Holder.published machine)
    Committed g s history ∧ (projectLive s history machine.floor).sealed = some (ballot.epoch, holder ballot) := by
  obtain ⟨fits, publication⟩ := held.published_cut
  obtain ⟨seed, installed, exactLength, _⟩ := held.seed
  obtain ⟨rest, log, _⟩ := issued_seed_tail reached installed
  have seeded : seed <+: machine.issued := by
    rw [← held.publication.issued, log]
    exact List.prefix_append _ rest
  let history := machine.issued.take (Holder.published machine)
  have takePrefix : history <+: machine.issued := List.take_prefix _ _
  have through : seed <+: history :=
    List.prefix_of_prefix_length_le seeded takePrefix (by
      rw [← exactLength]
      simpa [history, List.length_take, Nat.min_eq_left fits] using publishedOwnSeal)
  have belongs : history <+: s.issued machine.ballot := by
    rw [held.publication.issued]
    exact takePrefix
  obtain ⟨adopted, latest⟩ := latest_seal_of_seeded_prefix reached installed through belongs
  have binds : (ownSeal machine.ballot adopted).isSeal machine.ballot = true := by simp [ownSeal, Link.isSeal]
  refine ⟨publication, ?_⟩
  change projectSeal s history = some (ballot.epoch, holder ballot)
  rw [← held.ballot]
  exact projectSeal_exact reached machine.ballot.epoch (records adopted).length
    machine.ballot.proposal machine.ballot.tenure latest installed binds

/-- A published trim advances just the projected floor under the same
confirmed writer, even after the history has reached its terminal size. -/
theorem projected_trim_ordinary (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (live : Logkeeper.Contract.Live) (ballot : Ballot) (through : Lsn)
    (projection : frame.before.state.stream = .live live)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true) (within : through ≤ live.head)
    (op : frame.work.call.op = .mut (.trim ballot.epoch through))
    (returned : frame.work.call.result = .ok .unit) (whole : frame.atom = .whole)
    (after : frame.after.state = {frame.before.state with
      stream := .live {live with floor := max live.floor (through + 1)}})
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have success := projected_trim_success x.limits frame.work.call.session live ballot through
    active writer requester authorized within
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, whole, op, returned, projection, success,
    Logkeeper.Contract.guarded, Logkeeper.Contract.mutationAck, Logkeeper.Contract.State.install,
    Logkeeper.Contract.Call.sealEpoch, after]

/-- A trim's effect is independent of whether the caller received its acknowledgement. -/
theorem projected_uncertain_trim_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot) (through : Lsn)
    (projection : frame.before.state.stream = .live live)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true) (within : through ≤ live.head)
    (op : frame.work.call.op = .mut (.trim ballot.epoch through))
    (uncertain : frame.work.call.result.unknown = true) (whole : frame.atom = .whole)
    (after : frame.after.state = {frame.before.state with
      stream := .live {live with floor := max live.floor (through + 1)}})
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have success := projected_trim_success x.limits frame.work.call.session live ballot through
    active writer requester authorized within
  refine ⟨?_, by simp [outsideAdoption]⟩
  cases result : frame.work.call.result with
  | ok value => simp [result, Logkeeper.Contract.Response.unknown] at uncertain
  | err reason =>
    rw [result] at uncertain
    simp [Logkeeper.Contract.ordinary, whole, op, result, uncertain, projection, success,
      Logkeeper.Contract.State.install, Logkeeper.Contract.Call.sealEpoch, after]

/-- A floor-advancing Trim receipt set supplies the ordinary transition
for both an acknowledged and a reply-lost call at the Holder's published prefix. -/
theorem projected_applied_holder_trim_ordinary [PayloadSize Logkeeper.Contract.Bytes] {g : Genesis}
    {state : ImplState Logkeeper.Contract.Bytes}
    (reached : Reachable g (abs state)) {ballot : Ballot} {machine : Holder.State Logkeeper.Contract.Bytes}
    (held : HolderAt g (abs state) ballot machine) (publishedOwnSeal : machine.sealCut ≤ Holder.published machine)
    (through : Lsn) (replies : List (KeeperId × Lsn))
    (matched : (HolderLocalEvent.trimmed through replies).enabled state machine)
    (advanced : machine.floor < (Holder.applyTrim machine through replies).floor)
    (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (projection : frame.before.state.stream = .live
      (projectLive (abs state) (machine.issued.take (Holder.published machine)) machine.floor))
    (requester : frame.work.call.session.holder = holder ballot) (authorized : frame.work.call.session.authorized = true)
    (op : frame.work.call.op = .mut (.trim ballot.epoch through))
    (result : frame.work.call.result = .ok .unit ∨ frame.work.call.result.unknown = true)
    (whole : frame.atom = .whole)
    (after : frame.after.state = {frame.before.state with
      stream := .live (projectLive (abs state) (machine.issued.take (Holder.published machine))
        (Holder.applyTrim machine through replies).floor)})
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  let history := machine.issued.take (Holder.published machine)
  let live := projectLive (abs state) history machine.floor
  obtain ⟨_, active⟩ := holder_cut_projection reached held publishedOwnSeal
  have fields : machine.ballot.tenure = .writer ∧ through ≤ (cutOf machine.issued (Holder.published machine)).1 := by
    unfold Holder.applyTrim at advanced
    dsimp only at advanced
    split at advanced
    · rename_i admitted
      have beforeVotes := (Bool.and_eq_true_iff.mp admitted).1
      obtain ⟨canWrite, within⟩ := Bool.and_eq_true_iff.mp beforeVotes
      have writerFlag := (Bool.and_eq_true_iff.mp canWrite).2
      have writer : machine.ballot.tenure = .writer := by
        cases owner : machine.ballot.tenure with
        | writer => rfl
        | custody => simp [owner] at writerFlag
      exact ⟨writer, of_decide_eq_true within⟩
    · exact False.elim (Nat.lt_irrefl _ advanced)
  have writer : ballot.tenure = .writer := held.ballot ▸ fields.1
  have within : through ≤ live.head := by
    simpa [live, history, cutOf, projectLive, Logkeeper.Contract.Live.head, records_projection_length] using fields.2
  have exactFloor := (holder_trim_durable_quorum reached machine through replies matched advanced).1
  have projectedAfter : frame.after.state = {frame.before.state with
      stream := .live {live with floor := max live.floor (through + 1)}} := by
    rw [after, exactFloor]
    rfl
  rcases result with returned | uncertain
  · exact projected_trim_ordinary x frame live ballot through projection active writer requester authorized within
      op returned whole projectedAfter outsideAdoption
  · exact projected_uncertain_trim_ordinary x frame live ballot through projection active writer requester
      authorized within op uncertain whole projectedAfter outsideAdoption

/-- An inherited trim uses its issuing Writer and changes only the
floor while the adopting Seal is pending. -/
theorem projected_trim_adopted (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot) (through : Lsn)
    (projection : frame.before.state.stream = .live live) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true)
    (uncertain : frame.work.call.result.unknown = true)
    (recorded : (ballot.epoch, holder ballot) ∈ frame.before.state.installed)
    (withinEpoch : ∀ epoch, frame.before.state.returnedEpoch = some epoch → epoch ≤ ballot.epoch)
    (within : through ≤ live.head)
    (op : frame.work.call.op = .mut (.trim ballot.epoch through)) (whole : frame.atom = .whole)
    (after : frame.after.state = {frame.before.state with
      stream := .live {live with floor := max live.floor (through + 1)}
      adoptingBefore := some (max (frame.before.state.adoptingBefore.getD 0) ballot.epoch)}) :
    frame.Adopted x := by
  have canAdopt := can_adopt_issued_call frame.before.state frame.work.call ballot
    requester uncertain recorded withinEpoch
  let temporary := {live with sealed := some (ballot.epoch, holder ballot)}
  have success := projected_trim_success x.limits frame.work.call.session temporary ballot through
    rfl writer requester authorized within
  have override : frame.before.state.overrideHolder ballot.epoch frame.work.call.session.holder = .live temporary := by
    simp [Logkeeper.Contract.State.overrideHolder, projection, requester, temporary]
  simp [Logkeeper.Contract.KernelFrame.Adopted, Logkeeper.Contract.adopted, Logkeeper.Contract.Call.adoptionEpoch,
    op, canAdopt, Logkeeper.Contract.adoptionDecision, whole, override, success,
    Logkeeper.Contract.State.restoreHolder, projection, temporary, Logkeeper.Contract.Stream.sealed, after]

private theorem projected_end_success (limits : Logkeeper.Contract.Limits) (session : Logkeeper.Contract.Session)
    (live : Logkeeper.Contract.Live) (ballot : Ballot) (size : Lsn)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : session.holder = holder ballot) (authorized : session.authorized = true)
    (atHead : size = live.head) (ended : live.ended = none ∨ live.ended = some size) :
    (Logkeeper.Contract.Spec.decide limits (.live live) session (.endStream ballot.epoch size)).success =
      some (.unit, .live {live with ended := some size}) := by
  have canWrite : session.mayWrite = true := by
    simp [Logkeeper.Contract.Session.mayWrite, authorized, requester, holder, tenure, writer]
  have holds : Logkeeper.Contract.Spec.holds live.sealed session ballot.epoch = true := by
    simp [Logkeeper.Contract.Spec.holds, Logkeeper.Contract.Spec.Scalar.holds, active, requester, holder, tenure, writer]
  rcases ended with ended | ended <;>
    simp [Logkeeper.Contract.Spec.decide, Logkeeper.Contract.Spec.writerRefusals,
      canWrite, holds, Logkeeper.Contract.Spec.forbid, Logkeeper.Contract.Spec.rejectWhen,
      Logkeeper.Contract.Spec.Scalar.equalSize, ended, atHead, Logkeeper.Contract.Spec.decideWith]

/-- Committing End or acknowledging the same terminal size preserves the
writer's authority and the exact head. -/
theorem projected_end_ordinary (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (live : Logkeeper.Contract.Live) (ballot : Ballot) (size : Lsn)
    (projection : frame.before.state.stream = .live live)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true) (atHead : size = live.head)
    (ended : live.ended = none ∨ live.ended = some size)
    (op : frame.work.call.op = .mut (.endStream ballot.epoch size))
    (returned : frame.work.call.result = .ok .unit) (whole : frame.atom = .whole)
    (after : frame.after.state = {frame.before.state with stream := .live {live with ended := some size}})
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have success := projected_end_success x.limits frame.work.call.session live ballot size
    active writer requester authorized atHead ended
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [Logkeeper.Contract.ordinary, whole, op, returned, projection, success,
    Logkeeper.Contract.guarded, Logkeeper.Contract.mutationAck, Logkeeper.Contract.State.install,
    Logkeeper.Contract.Call.sealEpoch, after]

/-- An unanswered End can be placed at its committed cut under the issuing
Writer. A terminal acknowledgement is optional when its caller lost the reply. -/
theorem projected_uncertain_end_ordinary (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot) (size : Lsn)
    (projection : frame.before.state.stream = .live live)
    (active : live.sealed = some (ballot.epoch, holder ballot)) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true) (atHead : size = live.head)
    (ended : live.ended = none ∨ live.ended = some size)
    (op : frame.work.call.op = .mut (.endStream ballot.epoch size))
    (uncertain : frame.work.call.result.unknown = true) (whole : frame.atom = .whole)
    (after : frame.after.state = {frame.before.state with stream := .live {live with ended := some size}})
    (outsideAdoption : frame.before.state.adoptingBefore = none) : frame.Ordinary x := by
  have success := projected_end_success x.limits frame.work.call.session live ballot size
    active writer requester authorized atHead ended
  refine ⟨?_, by simp [outsideAdoption]⟩
  cases result : frame.work.call.result with
  | ok value => simp [result, Logkeeper.Contract.Response.unknown] at uncertain
  | err reason =>
    rw [result] at uncertain
    simp [Logkeeper.Contract.ordinary, whole, op, result, uncertain, projection, success,
      Logkeeper.Contract.State.install, Logkeeper.Contract.Call.sealEpoch, after]

/-- An adopted End preserves the visible Seal until the adopting call takes
effect. Its original Writer supplies the terminal decision at the same head. -/
theorem projected_end_adopted (x : Logkeeper.Contract.Observed)
    (frame : Logkeeper.Contract.KernelFrame) (live : Logkeeper.Contract.Live) (ballot : Ballot) (size : Lsn)
    (projection : frame.before.state.stream = .live live) (writer : ballot.tenure = .writer)
    (requester : frame.work.call.session.holder = holder ballot)
    (authorized : frame.work.call.session.authorized = true)
    (uncertain : frame.work.call.result.unknown = true)
    (recorded : (ballot.epoch, holder ballot) ∈ frame.before.state.installed)
    (withinEpoch : ∀ epoch, frame.before.state.returnedEpoch = some epoch → epoch ≤ ballot.epoch)
    (atHead : size = live.head) (ended : live.ended = none ∨ live.ended = some size)
    (op : frame.work.call.op = .mut (.endStream ballot.epoch size))
    (whole : frame.atom = .whole)
    (after : frame.after.state = {frame.before.state with
      stream := .live {live with ended := some size}
      adoptingBefore := some (max (frame.before.state.adoptingBefore.getD 0) ballot.epoch)}) :
    frame.Adopted x := by
  have canAdopt := can_adopt_issued_call frame.before.state frame.work.call ballot
    requester uncertain recorded withinEpoch
  let temporary := {live with sealed := some (ballot.epoch, holder ballot)}
  have success := projected_end_success x.limits frame.work.call.session temporary ballot size
    rfl writer requester authorized atHead ended
  have override : frame.before.state.overrideHolder ballot.epoch frame.work.call.session.holder = .live temporary := by
    simp [Logkeeper.Contract.State.overrideHolder, projection, requester, temporary]
  simp [Logkeeper.Contract.KernelFrame.Adopted, Logkeeper.Contract.adopted, Logkeeper.Contract.Call.adoptionEpoch,
    op, canAdopt, Logkeeper.Contract.adoptionDecision, whole, override, success,
    Logkeeper.Contract.State.restoreHolder, projection, temporary, Logkeeper.Contract.Stream.sealed, after]

/-- The public driver may report a definite Seal fence after a confirmed
publication supplies the excluding ballot. -/
structure PublishedSealFence {Payload : Type} (g : Genesis) (s : System Payload) (request : Ballot) where
  ballot : Ballot
  history : List (Entry Payload)
  seed : List (Entry Payload)
  installed : s.seed ballot = some seed
  committed : Committed g s history
  published : Quorum (members (gov g history history.length))
    (fun member => PublishedCopy s ballot member history)
  latest : (latestSeal history).any (Link.isSeal ballot) = true
  excludes : request.epoch < ballot.epoch ∨ (request.epoch = ballot.epoch ∧ request ≠ ballot)

/-- After a confirmed excluding Seal, an unresolved append starting past
the observed head has no record chosen under its old ballot, even later. -/
theorem published_head_excludes_unresolved_append {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {g : Genesis} {s t : System Payload} {request : Ballot}
    (reached : Reachable g s) (confirmation : PublishedSealFence g s request)
    {first : Lsn} (pastHead : (records confirmation.history).length < first)
    (later : Steps g s t) {history : List (Entry Payload)} (chosen : Chosen g t request history) :
    (records history).length < first := by
  have basis : confirmation.seed <+: confirmation.history := by
    have witnessed := confirmation.latest
    cases last : latestSeal confirmation.history with
    | none => simp [last] at witnessed
    | some link =>
      obtain ⟨epoch, size, proposal, ownerTenure, rfl⟩ := latest_seal_shape last
      have known : (Link.seal epoch size proposal ownerTenure).isSeal confirmation.ballot = true := by
        simpa [last] using witnessed
      have included := List.mem_reverse.mp (List.mem_of_find?_eq_some last)
      obtain ⟨owner, seed, installed, matchesMark, covered⟩ :=
        committed_seal_owner_prefix reached confirmation.committed epoch size proposal ownerTenure included
      have same := seal_link_has_one_owner reached installed confirmation.installed epoch size proposal ownerTenure
        matchesMark known
      subst owner
      have exactSeed := Option.some.inj (installed.symm.trans confirmation.installed)
      exact exactSeed ▸ covered
  have old := fenced_after_seal reached later confirmation.installed chosen confirmation.excludes
  exact Nat.lt_of_le_of_lt (records_prefix (old.trans basis)).length_le pastHead

private def sealFenceReport : Option Ballot → Logkeeper.Contract.Response
  | some ballot => .err (.fenced ballot.epoch (tenure ballot.tenure))
  | none => .err .unavailable

/-- A Promise-only fence stays uncertain until the driver obtains publication
evidence. The keeper protocol and installation still use their raw replies. -/
def resolveSealFence {Payload : Type} {g : Genesis} {s : System Payload} {request : Ballot}
    (evidence : Option (PublishedSealFence g s request)) : Logkeeper.Contract.Response :=
  sealFenceReport (evidence.map PublishedSealFence.ballot)

theorem resolved_fence_has_publication {Payload : Type} {g : Genesis} {s : System Payload}
    {request : Ballot} {evidence : Option (PublishedSealFence g s request)}
    {epoch : Nat} {owner : Logkeeper.Contract.Tenure}
    (answered : resolveSealFence evidence = .err (.fenced epoch owner)) :
    ∃ fence, evidence = some fence ∧ epoch = fence.ballot.epoch ∧ owner = tenure fence.ballot.tenure := by
  cases evidence with
  | none => simp [resolveSealFence, sealFenceReport] at answered
  | some fence =>
      have fields := Logkeeper.Contract.Error.fenced.inj (Logkeeper.Contract.Response.err.inj answered)
      exact ⟨fence, rfl, fields.1.symm, fields.2.symm⟩

private theorem witnessed_seal_fence_ordinary {request current hint : Ballot}
    (excludes : request.epoch < current.epoch ∨ (request.epoch = current.epoch ∧ request ≠ current))
    (hintOrder : request.epoch ≤ hint.epoch)
    (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (live : Logkeeper.Contract.Live) (policy : Logkeeper.Contract.Guard)
    (projection : frame.before.state.stream = .live live)
    (visible : live.sealed = some (current.epoch, holder current))
    (operation : frame.work.call.op = .mut (.seal request.epoch policy))
    (caller : frame.work.call.session.holder = holder request)
    (reported : frame.work.call.result = .err (.fenced hint.epoch (tenure hint.tenure))) (whole : frame.atom = .whole)
    (inert : frame.after.state = frame.before.state) (outsideAdoption : frame.before.state.adoptingBefore = none)
    (attempt : ∃ call ∈ x.calls, call.sealEpoch = some hint.epoch ∧
      call.session.holder = holder hint ∧ call.invocation < frame.work.call.response) :
    frame.Ordinary x := by
  have rejects : Logkeeper.Contract.Spec.Scalar.sealRefuses current.epoch request.epoch
      (decide (holder current = frame.work.call.session.holder)) = true := by
    rw [caller]
    apply decide_eq_true
    rcases excludes with newer | ⟨sameEpoch, other⟩
    · exact .inl newer
    · refine .inr ⟨sameEpoch, decide_eq_false ?_⟩
      intro same
      exact other (holder_eq_at_epoch sameEpoch same.symm)
  obtain ⟨called, member, sealed, owned, invoked⟩ := attempt
  have validHint : Logkeeper.Contract.fenceHint x.calls frame.work.call request.epoch = true := by
    simp only [Logkeeper.Contract.fenceHint, reported, Bool.and_eq_true, Nat.ble_eq]
    refine ⟨hintOrder, List.any_eq_true.mpr ⟨called, member, ?_⟩⟩
    simp [sealed, owned, holder, Nat.blt_eq, invoked]
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [-Logkeeper.Contract.sealRefuses_holder, Logkeeper.Contract.ordinary, whole, operation, reported, projection,
    Logkeeper.Contract.Spec.decide,
    Logkeeper.Contract.Response.unknown, Logkeeper.Contract.Spec.decideWith, Logkeeper.Contract.Spec.sealRefusals, visible, rejects,
    Logkeeper.Contract.Spec.forbid, Logkeeper.Contract.Refusal.matches, Logkeeper.Contract.Mut.epoch,
    validHint, Logkeeper.Contract.guarded, inert]

/-- A confirmed excluding Seal justifies the definite error at its projected
cut. The attributed Seal invocation also supplies the public fence hint. -/
theorem published_fence_ordinary {Payload : Type} {g : Genesis} {s : System Payload}
    {request : Ballot} (proof : PublishedSealFence g s request)
    (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (live : Logkeeper.Contract.Live) (policy : Logkeeper.Contract.Guard)
    (projection : frame.before.state.stream = .live live)
    (visible : live.sealed = some (proof.ballot.epoch, holder proof.ballot))
    (operation : frame.work.call.op = .mut (.seal request.epoch policy))
    (caller : frame.work.call.session.holder = holder request)
    (reported : frame.work.call.result = resolveSealFence (some proof)) (whole : frame.atom = .whole)
    (inert : frame.after.state = frame.before.state) (outsideAdoption : frame.before.state.adoptingBefore = none)
    (attempt : ∃ call ∈ x.calls, call.sealEpoch = some proof.ballot.epoch ∧
      call.session.holder = holder proof.ballot ∧ call.invocation < frame.work.call.response) :
    frame.Ordinary x :=
  witnessed_seal_fence_ordinary proof.excludes
    (proof.excludes.elim Nat.le_of_lt (fun equality => Nat.le_of_eq equality.1)) x frame live policy
    projection visible operation caller reported whole inert outsideAdoption attempt

/-- The public Seal fence uses an excluding certified link from the current
basis. A raw Promise reply only selects the refusal branch. -/
def resolveCertifiedSealFence (request : Ballot) (known : List Link) : Logkeeper.Contract.Response :=
  match known.reverse.find? (Seal.excludesBallot request) with
  | some (.seal epoch _ _ owner) => .err (.fenced epoch (tenure owner))
  | _ => .err .unavailable

private theorem known_excluding_link_owner {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {g : Genesis} {s : System Payload} {request : Ballot} {known : List Link} {reference : Link}
    (reached : Reachable g s) (verified : KnownChain g s known)
    (listed : reference ∈ known) (excludes : Seal.excludesBallot request reference = true) :
    ∃ history owner seed epoch size proposal ownerTenure,
      reference = .seal epoch size proposal ownerTenure ∧
      Committed g s history ∧ known = links history ∧ reference ∈ links history ∧
      s.seed owner = some seed ∧ reference.isSeal owner = true ∧
      (request.epoch < owner.epoch ∨ (request.epoch = owner.epoch ∧ request ≠ owner)) := by
  obtain ⟨history, chain, committed⟩ := verified
  rw [chain] at listed
  cases reference with
  | «seal» epoch size proposal ownerTenure =>
    obtain ⟨owner, seed, installed, binds⟩ := committed_seal_owner reached committed epoch size proposal ownerTenure listed
    have fields : epoch = owner.epoch ∧ proposal = owner.proposal ∧ ownerTenure = owner.tenure := of_decide_eq_true binds
    have excludes : request.epoch < epoch ∨ (request.epoch = epoch ∧
        (request.proposal ≠ proposal ∨ request.tenure ≠ ownerTenure)) := of_decide_eq_true excludes
    rw [fields.1, fields.2.1, fields.2.2] at excludes
    refine ⟨history, owner, seed, epoch, size, proposal, ownerTenure, rfl, committed, chain, listed, installed, binds, ?_⟩
    rcases excludes with newer | ⟨sameEpoch, other⟩
    · exact .inl newer
    · exact .inr ⟨sameEpoch, by intro same; simp [same] at other⟩
  | reconfigure | end_ => contradiction

/-- An older certified Seal still excludes the request at a later committed
cut. Restart can return the exact certified hint while recovery is outstanding. -/
theorem certified_fence_ordinary [PayloadSize Logkeeper.Contract.Bytes]
    {g : Genesis} {s : System Logkeeper.Contract.Bytes} {request : Ballot} {known : List Link}
    {history : List (Entry Logkeeper.Contract.Bytes)} {reference : Link} (reached : Reachable g s)
    (committed : Committed g s history) (verified : KnownChain g s known) (knownInCut : known <+: links history)
    (selected : known.reverse.find? (Seal.excludesBallot request) = some reference)
    (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame)
    (floor : Lsn) (policy : Logkeeper.Contract.Guard)
    (projection : frame.before.state.stream = .live (projectLive s history floor))
    (operation : frame.work.call.op = .mut (.seal request.epoch policy))
    (caller : frame.work.call.session.holder = holder request)
    (responded : frame.work.call.result = resolveCertifiedSealFence request known)
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none)
    (attempt : ∀ owner, reference.isSeal owner = true → ∃ call ∈ x.calls,
      call.sealEpoch = some owner.epoch ∧ call.session.holder = holder owner ∧ call.invocation < frame.work.call.response) :
    frame.Ordinary x := by
  have listed := List.mem_reverse.mp (List.mem_of_find?_eq_some selected)
  have excludes := List.find?_some selected
  obtain ⟨_, earlier, _, epoch, size, proposal, ownerTenure, rfl, _, _, _, installed, owns, excluded⟩ :=
    known_excluding_link_owner reached verified listed excludes
  obtain ⟨current, currentSeed, link, last, seeded, binds, refuses⟩ :=
    committed_seal_exclusion_monotone reached committed (List.prefix_rfl (l := history))
      (knownInCut.subset listed) installed owns excluded
  obtain ⟨topEpoch, topSize, topProposal, topTenure, rfl⟩ := latest_seal_shape last
  have epochOf := (of_decide_eq_true binds).1
  have visible : (projectLive s history floor).sealed = some (current.epoch, holder current) := by
    change projectSeal s history = _
    rw [projectSeal_exact reached topEpoch topSize topProposal topTenure last seeded binds, epochOf]
  have fields : epoch = earlier.epoch ∧ proposal = earlier.proposal ∧ ownerTenure = earlier.tenure :=
    of_decide_eq_true owns
  have result : frame.work.call.result = .err (.fenced earlier.epoch (tenure earlier.tenure)) := by
    simp [responded, resolveCertifiedSealFence, selected, fields.1, fields.2.2]
  exact witnessed_seal_fence_ordinary refuses
    (excluded.elim Nat.le_of_lt (fun equality => Nat.le_of_eq equality.1)) x frame _ policy
    projection visible operation caller result whole inert outsideAdoption (attempt earlier owns)

/-- A definite Seal report has a compact link from verified authority.
The committed seed index binds that link to the full excluding ballot. -/
theorem reported_fence_known_owner {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    {g : Genesis} {s : System Payload} {machine : Seal.State Payload} {promise : Ballot}
    (reached : Reachable g s) (verified : KnownChain g s machine.known)
    (reported : Seal.report machine = some (.fenced promise)) :
    ∃ history owner seed epoch size proposal tenure,
      Committed g s history ∧ machine.known = links history ∧ Link.seal epoch size proposal tenure ∈ links history ∧
      s.seed owner = some seed ∧ (Link.seal epoch size proposal tenure).isSeal owner = true ∧
      (machine.ballot.epoch < owner.epoch ∨
        (machine.ballot.epoch = owner.epoch ∧ machine.ballot ≠ owner)) := by
  obtain ⟨link, listed, excludes⟩ := Seal.reported_fence_requires_known_seal machine promise reported
  obtain ⟨history, owner, seed, epoch, size, proposal, ownerTenure, rfl, committed, chain, member,
    installed, binds, excluded⟩ := known_excluding_link_owner reached verified listed excludes
  exact ⟨history, owner, seed, epoch, size, proposal, ownerTenure, committed, chain, member, installed, binds, excluded⟩

/-- The W6 report uses the committed cut to justify refusal and the matched
Keeper wire vote to justify the hint in the public error. -/
theorem reported_fence_ordinary [PayloadSize Logkeeper.Contract.Bytes]
    {g : Genesis} {s : System Logkeeper.Contract.Bytes} {machine : Seal.State Logkeeper.Contract.Bytes}
    {hint : Ballot} {history : List (Entry Logkeeper.Contract.Bytes)} (reached : Reachable g s)
    (committed : Committed g s history) (verified : KnownChain g s machine.known)
    (knownInCut : machine.known <+: links history) (reported : Seal.report machine = some (.fenced hint))
    (receipts : ∀ keeper, Seal.votes machine keeper = some (.fenced hint) →
      ∃ d ∈ s.delivered, d.message.context.keeper = keeper ∧ d.answer = .fenced (some hint))
    (x : Logkeeper.Contract.Observed) (frame : Logkeeper.Contract.KernelFrame) (floor : Lsn)
    (projection : frame.before.state.stream = .live (projectLive s history floor))
    (operation : frame.work.call.op = .mut (.seal machine.ballot.epoch (guard machine.guard)))
    (caller : frame.work.call.session.holder = holder machine.ballot)
    (responded : frame.work.call.result = .err (.fenced hint.epoch (tenure hint.tenure)))
    (whole : frame.atom = .whole) (inert : frame.after.state = frame.before.state)
    (outsideAdoption : frame.before.state.adoptingBefore = none)
    (attempt : ∃ call ∈ x.calls, call.sealEpoch = some hint.epoch ∧
      call.session.holder = holder hint ∧ call.invocation < frame.work.call.response) :
    frame.Ordinary x := by
  obtain ⟨_, earlier, seed, epoch, size, proposal, owner, _, chain, listed, installed, owns, excludes⟩ :=
    reported_fence_known_owner reached verified reported
  have included := knownInCut.subset (chain.symm ▸ listed)
  obtain ⟨current, currentSeed, link, last, seeded, binds, refuses⟩ :=
    committed_seal_exclusion_monotone reached committed (List.prefix_rfl (l := history))
      included installed owns excludes
  obtain ⟨topEpoch, topSize, topProposal, topTenure, rfl⟩ := latest_seal_shape last
  have epochOf := (of_decide_eq_true binds).1
  have visible : (projectLive s history floor).sealed = some (current.epoch, holder current) := by
    change projectSeal s history = _
    rw [projectSeal_exact reached topEpoch topSize topProposal topTenure last seeded binds, epochOf]
  obtain ⟨_, _, _, _, _, _, ordered⟩ := fenced_current_witnessed reached machine.ballot hint
    (Seal.required machine) (Seal.votes machine) false (seal_report_fence_hint reported) receipts
  exact witnessed_seal_fence_ordinary refuses
    (ordered.elim Nat.le_of_lt (fun equal => Nat.le_of_eq equal.1)) x frame _ (guard machine.guard)
    projection visible operation caller responded whole inert outsideAdoption attempt

/-- A promised ballot can fence a call before its Seal commits. The
committed Seal alone therefore cannot justify every definite fence frame. -/
theorem committed_seal_insufficient_for_fence {observed : Logkeeper.Contract.Observed}
    {frame : Logkeeper.Contract.KernelFrame} (epoch current : Nat)
    (guard : Logkeeper.Contract.Guard) (tenure : Logkeeper.Contract.Tenure)
    {live : Logkeeper.Contract.Live}
    (call : frame.work.call.op = .mut (.seal epoch guard))
    (result : frame.work.call.result = .err (.fenced current tenure))
    (authorized : frame.work.call.session.authorized = true)
    (atom : frame.atom = .whole)
    (projection : frame.before.state.stream = .live live) (unsealed : live.sealed = none) :
    ¬ frame.Ordinary observed := by
  intro valid
  have taken := valid.1
  simp [Logkeeper.Contract.ordinary, atom, call, result, projection, Logkeeper.Contract.Spec.decide,
    Logkeeper.Contract.Spec.sealRefusals, Logkeeper.Contract.Spec.rejectWhen,
    Logkeeper.Contract.Spec.forbid, Logkeeper.Contract.Spec.decideWith,
    Logkeeper.Contract.guarded, authorized, unsealed, Logkeeper.Contract.Response.unknown] at taken

open Logkeeper.Contract

private theorem writer_mutation_refusal_contains_fence (limits : Limits) (live : Live) (call : Call)
    (op : Mut) (epoch : Nat) (invoked : call.op = .mut op) (mutation : call.adoptionEpoch = some epoch)
    (notOwner : Spec.holds live.sealed call.session epoch = false) :
    .fenced ∈ (Spec.decide limits (.live live) call.session op).refusals := by
  have refuses : Refusal.fenced ∈ Spec.writerRefusals live call.session epoch := by
    simp [Spec.writerRefusals, notOwner, Spec.forbid]
  cases op <;> simp only [Call.adoptionEpoch, invoked, Option.some.injEq] at mutation <;> try contradiction
  case trim era through =>
    subst era
    exact List.mem_append_left _ refuses
  case endStream era size =>
    subst era
    exact List.mem_append_left _ refuses
  case append era first batch =>
    subst era
    have refusal : Refusal.fenced ∈ Spec.appendRefusals limits (.live live) call.session epoch first batch :=
      List.mem_append_left _ (List.mem_append_left _ refuses)
    cases batch with
    | nil => simpa [Spec.decide, Spec.decideAppend, Spec.decideWith, Spec.scan] using List.mem_append_right (Spec.argRefusals limits first []) refusal
    | cons bytes rest =>
      let put := Spec.put limits (.live live) call.session epoch first bytes
      have blocked : Refusal.fenced ∈ put.refusals := List.mem_append_left _ (List.mem_append_left _ refuses)
      have nonempty : put.refusals.isEmpty = false := List.isEmpty_eq_false_iff_exists_mem.mpr ⟨_, blocked⟩
      have stops : put.success = none := by
        change (if put.refusals.isEmpty then some _ else none) = none
        simp [nonempty]
      simp only [Spec.decide, Spec.decideAppend, Spec.scan, show Spec.put limits (.live live) call.session epoch first bytes = put from rfl,
        stops, List.isEmpty_cons, nonempty, Bool.not_false, Bool.false_or, ite_true, Spec.decideWith]
      exact List.mem_append_right _ (List.mem_append_left _ refusal)

/-- A confirmed excluding Seal justifies an exact fence for an append,
trim or End inside that mutation's call window. -/
theorem published_writer_fence_ordinary {Payload : Type} {g : Genesis} {s : System Payload}
    {request : Ballot} (proof : PublishedSealFence g s request)
    (x : Observed) (frame : KernelFrame) (live : Live) (op : Mut)
    (projection : frame.before.state.stream = .live live)
    (visible : live.sealed = some (proof.ballot.epoch, holder proof.ballot))
    (operation : frame.work.call.op = .mut op)
    (mutation : frame.work.call.adoptionEpoch = some request.epoch)
    (caller : frame.work.call.session.holder = holder request)
    (reported : frame.work.call.result = resolveSealFence (some proof)) (whole : frame.atom = .whole)
    (inert : frame.after.state = frame.before.state) (outsideAdoption : frame.before.state.adoptingBefore = none)
    (attempt : ∃ call ∈ x.calls, call.sealEpoch = some proof.ballot.epoch ∧
      call.session.holder = holder proof.ballot ∧ call.invocation < frame.work.call.response) : frame.Ordinary x := by
  have notOwner : Spec.holds live.sealed frame.work.call.session request.epoch = false := by
    apply Bool.eq_false_iff.mpr
    intro owner
    have same := Option.some.inj (visible.symm.trans (holds_iff.mp owner).1)
    have epoch := congrArg Prod.fst same
    have matched := (congrArg Prod.snd same).trans caller
    rcases proof.excludes with newer | ⟨_, different⟩
    · exact (Nat.ne_of_lt newer) epoch.symm
    · exact different (holder_eq_at_epoch epoch.symm matched.symm)
  have eligible := writer_mutation_refusal_contains_fence x.limits live frame.work.call op request.epoch operation mutation notOwner
  have epoch : op.epoch = some request.epoch := by
    cases op <;> simp_all [Call.adoptionEpoch, Mut.epoch]
  have hintOrder := proof.excludes.elim Nat.le_of_lt (fun equality => Nat.le_of_eq equality.1)
  obtain ⟨called, member, sealed, owned, invoked⟩ := attempt
  have answer : frame.work.call.result = .err (.fenced proof.ballot.epoch (tenure proof.ballot.tenure)) := reported
  have validHint : fenceHint x.calls frame.work.call request.epoch = true := by
    simp only [fenceHint, answer, Bool.and_eq_true, Nat.ble_eq]
    exact ⟨hintOrder, List.any_eq_true.mpr ⟨called, member, by simp [sealed, owned, holder, Nat.blt_eq, invoked]⟩⟩
  have permits : ((Spec.decide x.limits (.live live) frame.work.call.session op).refusals.any
      (Refusal.matches (Stream.live live).head (.fenced proof.ballot.epoch (tenure proof.ballot.tenure)))) = true :=
    List.any_eq_true.mpr ⟨.fenced, eligible, rfl⟩
  refine ⟨?_, by simp [outsideAdoption]⟩
  simp [ordinary, whole, operation, answer, projection, Response.unknown, permits, epoch, validHint, guarded, inert]

private def author (proposal : Nat) : Logkeeper.Contract.Session :=
  ⟨holder ⟨proposal, 0, proposal, .writer⟩, true⟩
private def testLimits : Logkeeper.Contract.Limits := ⟨4, 8, 10_000⟩

private def retiredEnsembleHistory : Logkeeper.Contract.History :=
  [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
   ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
   ⟨author 3, 4, 5, .mut (.seal 3 .none), .err .unavailable⟩,
   ⟨author 2, 6, 7, .mut (.seal 2 .none), .err (.fenced 3 .writer)⟩,
   ⟨author 1, 8, 9, .mut (.append 1 1 [[17]]), .ok (.position 1)⟩]

private def sealResponse : List (TraceCheck.SealEffect Nat) → Option Logkeeper.Contract.Response
  | [.complete .unavailable] | [.complete .locate] => some (.err .unavailable)
  | [.complete (.sealed _ _ head _ _ _)] => some (.ok (.position head))
  | [.complete (.fenced ballot)] => some (.err (.fenced ballot.epoch (tenure ballot.tenure)))
  | [.complete (.active quietMs)] => some (.err (.active quietMs))
  | _ => none

private def appendResponse : List (Holder.Effect Nat) → Option Logkeeper.Contract.Response
  | [.resolve _ (.ok size)] => some (.ok (.position size))
  | _ => none

private def projectRetiredEnsemble : Option Logkeeper.Contract.History := do
  let (higher, intermediate, appended) := TraceCheck.Adoption.retiredEnsembleResults
  let higherReply ← sealResponse higher
  let fencedReply ← sealResponse intermediate
  let appendReply ← appendResponse appended
  some [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
    ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
    ⟨author 3, 4, 5, .mut (.seal 3 .none), higherReply⟩,
    ⟨author 2, 6, 7, .mut (.seal 2 .none), fencedReply⟩,
    ⟨author 1, 8, 9, .mut (.append 1 1 [[17]]), appendReply⟩]

private def enumerate (limits : Logkeeper.Contract.Limits) (history : Logkeeper.Contract.History) :
    Nat → Logkeeper.Contract.Node → Bool
  | 0, node => node.finished
  | fuel + 1, node =>
      node.finished || (successors limits history node).any (enumerate limits history fuel)

private theorem enumerate_complete {limits history node}
    (valid : Schedule limits history node) {fuel : Nat} (enough : node.pending ≤ fuel) :
    enumerate limits history fuel node = true := by
  induction valid generalizing fuel with
  | done complete => cases fuel <;> simp [enumerate, complete]
  | step step _ prior =>
      have consumes := successors_pending step
      cases fuel with
      | zero => omega
      | succ fuel =>
          simp only [enumerate, Bool.or_eq_true]
          exact .inr (List.any_eq_true.mpr ⟨_, step, prior (by omega)⟩)

private theorem enumerate_sound {limits history node fuel}
    (accepted : enumerate limits history fuel node = true) : Schedule limits history node := by
  induction fuel generalizing node with
  | zero => exact .done accepted
  | succ fuel ih =>
      simp only [enumerate, Bool.or_eq_true, List.any_eq_true] at accepted
      obtain finished | ⟨next, step, accepted⟩ := accepted
      · exact .done finished
      · exact .step step (ih accepted)

private theorem enumerate_rejects {limits history}
    (rejected : enumerate limits history (initial limits history).pending (initial limits history) = false) :
    ¬ Linearizable limits history := by
  intro legal
  have accepted := enumerate_complete legal.2 (Nat.le_refl (initial limits history).pending)
  rw [rejected] at accepted
  contradiction

private def partialTrimHistory (readReply : Response) (laterFloor : Lsn) : History :=
  [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
   ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
   ⟨author 1, 4, 5, .mut (.append 1 1 [[17]]), .ok (.position 1)⟩,
   ⟨author 1, 6, 7, .mut (.trim 1 1), .err .unavailable⟩,
   ⟨author 2, 8, 9, .obs (.read 1 1), readReply⟩,
   ⟨author 2, 10, 11, .obs (.head .linearizable),
     .ok (.view ⟨1, laterFloor, some 1, some .writer, false, false, some 1⟩)⟩]

private def singleTrimRead : Option History := do
  let (trimReply, localFloor, confirmed) := TraceCheck.Adoption.singleTrimShadow
  let (_, view) ← confirmed
  match trimReply with
  | .trimmed _ => some (partialTrimHistory (.err (.trimmed localFloor)) view.floor)
  | _ => none

/-- Publishing the floor of a single keeper exposes the effect of an
uncertain Trim which a later quorum can exclude from its linearizable Head. -/
theorem single_keeper_trimmed_page_is_not_linearizable :
    singleTrimRead = some (partialTrimHistory (.err (.trimmed 2)) 1) ∧
      ¬ Linearizable testLimits (partialTrimHistory (.err (.trimmed 2)) 1) := by
  refine ⟨?_, enumerate_rejects (by decide)⟩
  rw [singleTrimRead, TraceCheck.Adoption.single_trim_floor_is_local]
  rfl

theorem uncertain_single_keeper_trimmed_page_is_linearizable :
    Linearizable testLimits (partialTrimHistory (publishKeeperRead 1 (.error 2)) 1) := by
  let node := initial testLimits (partialTrimHistory (.err .unavailable) 1)
  exact ⟨by decide, enumerate_sound (fuel := node.pending) (by decide)⟩

private def staleActivityHistory (response : Logkeeper.Contract.Response) : Logkeeper.Contract.History :=
  [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
   ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
   ⟨author 3, 4, 5, .mut (.seal 3 .none), .ok (.position 0)⟩,
   ⟨author 2, 6, 7, .mut (.seal 2 (.quiet 40)), response⟩]

private def activityFromRetiredEnsemble : Option Logkeeper.Contract.History := do
  let (installed, guarded) := TraceCheck.Adoption.retiredEnsembleActivity
  let higher ← sealResponse installed
  let lower ← sealResponse guarded
  return [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
    ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
    ⟨author 3, 4, 5, .mut (.seal 3 .none), higher⟩,
    ⟨author 2, 6, 7, .mut (.seal 2 (.quiet 40)), lower⟩]

/-- A retired ensemble's recent-activity votes do not justify an Active
response once the incoming ensemble has published an excluding ballot. -/
theorem retired_ensemble_activity_is_not_linearizable :
    activityFromRetiredEnsemble = some (staleActivityHistory (.err (.active 40))) ∧
      ¬ Linearizable testLimits (staleActivityHistory (.err (.active 40))) := by
  refine ⟨?_, enumerate_rejects (by decide)⟩
  rw [activityFromRetiredEnsemble, TraceCheck.Adoption.retired_ensemble_activity_needs_confirmation] <;> rfl

theorem retired_ensemble_activity_has_no_kernel_laws :
    ¬ Nonempty (KernelLaws ⟨testLimits, staleActivityHistory (.err (.active 40))⟩) :=
  fun ⟨laws⟩ => retired_ensemble_activity_is_not_linearizable.2 (kernel_refines_contract laws)

theorem uncertain_retired_ensemble_activity_is_linearizable :
    Linearizable testLimits (staleActivityHistory (.err .unavailable)) := by
  let node := initial testLimits (staleActivityHistory (.err .unavailable))
  exact ⟨by decide, enumerate_sound (fuel := node.pending) (by decide)⟩

theorem confirmed_retired_ensemble_activity_is_linearizable :
    let successor : Observe.View := ⟨3, 0, 1, some 3, some .writer, false, false, 0⟩
    Linearizable testLimits (staleActivityHistory (resolveConfirmedWriterActivity 2 (.quiet 40) 40 (some successor))) :=
  uncertain_retired_ensemble_activity_is_linearizable

theorem guarded_writer_activity_rejects_mismatched_duration :
    let before : Observe.View := ⟨1, 0, 1, some 1, some .writer, false, false, 0⟩
    resolveConfirmedWriterActivity 2 (.quiet 40) 41 (some before) = .err .unavailable ∧
      resolveConfirmedWriterActivity 2 .none 40 (some before) = .err .unavailable ∧
      resolveConfirmedWriterActivity 2 (.quiet 40) 40 (some before) = .err (.active 40) :=
  ⟨rfl, rfl, rfl⟩

#eval check testLimits retiredEnsembleHistory

/-- The current contract cannot place the definite fence from the old
ensemble while leaving the still-publishing holder authorized. -/
theorem retired_ensemble_fence_is_not_linearizable :
    ¬ Linearizable testLimits retiredEnsembleHistory :=
  enumerate_rejects (by decide)

theorem retired_ensemble_has_no_kernel_laws :
    ¬ Nonempty (KernelLaws ⟨testLimits, retiredEnsembleHistory⟩) := by
  intro witness
  obtain ⟨laws⟩ := witness
  exact retired_ensemble_fence_is_not_linearizable (kernel_refines_contract laws)

private def retiredEnsembleAfterConfirmation : History :=
  retiredEnsembleHistory.modify 3 fun call => {call with result := sealFenceReport none}

theorem retired_ensemble_uncertain_fence_is_linearizable :
    Linearizable testLimits retiredEnsembleAfterConfirmation := by
  let node := initial testLimits retiredEnsembleAfterConfirmation
  exact ⟨by decide, enumerate_sound (fuel := node.pending) (by decide)⟩

/-- The actual machine requests verified authority. If locating a publication
fails, its uncertain public reply has a legal placement. -/
theorem retired_ensemble_outputs_refine :
    projectRetiredEnsemble = some retiredEnsembleAfterConfirmation ∧
      Linearizable testLimits retiredEnsembleAfterConfirmation :=
  ⟨rfl, retired_ensemble_uncertain_fence_is_linearizable⟩

private def staleHolderHistory : History :=
  [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
   ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
   ⟨author 2, 4, 5, .mut (.seal 2 .none), .ok (.position 0)⟩,
   ⟨author 2, 6, 7, .mut (.append 2 1 [[17]]), .ok (.position 1)⟩,
   ⟨author 1, 8, 9, .mut (.append 1 2 [[18]]), .err (.conflict 0)⟩]

private def projectStaleHolder : Option History := do
  let (installed, appended, stale) := TraceCheck.Adoption.staleHolderResults
  match installed, stale with
  | [.complete (.sealed ballot _ head _ _ _)], [.resolve _ (.refused (.conflict staleHead))] =>
      let written ← appendResponse appended
      some [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
        ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
        ⟨author ballot.epoch, 4, 5, .mut (.seal ballot.epoch .none), .ok (.position head)⟩,
        ⟨author ballot.epoch, 6, 7, .mut (.append ballot.epoch 1 [[17]]), written⟩,
        ⟨author 1, 8, 9, .mut (.append 1 2 [[18]]), .err (.conflict staleHead)⟩]
  | _, _ => none

/-- Publishing the old holder's local reason would violate the contract.
The caller entered after the replacement's append had already returned. -/
theorem stale_holder_conflict_is_not_linearizable :
    projectStaleHolder = some staleHolderHistory ∧ ¬ Linearizable testLimits staleHolderHistory :=
  ⟨rfl, enumerate_rejects (by decide)⟩

private def staleHolderAfterConfirmation : History :=
  staleHolderHistory.modify 4 fun call => {call with result := .err (.fenced 2 .writer)}

theorem stale_holder_confirmed_fence_is_linearizable :
    Linearizable testLimits staleHolderAfterConfirmation := by
  let node := initial testLimits staleHolderAfterConfirmation
  exact ⟨by decide, enumerate_sound (fuel := node.pending) (by decide)⟩

private def oldCallerView : View := ⟨0, 1, some 2, some .writer, false, false, some 0⟩

private def sameSessionHeadHistory : History :=
  [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
   ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
   ⟨author 1, 4, 9, .obs (.head .linearizable), .ok (.view oldCallerView)⟩,
   ⟨author 1, 5, 8, .mut (.seal 2 .none), .ok (.position 0)⟩]

private def projectSameSessionHead (project : Ballot → Session → Observe.View → View) : Option History := do
  let (installed, observed) := TraceCheck.Adoption.sameSessionSealingView
  let (_, view) ← observed
  match installed with
  | [.complete (.sealed ballot _ head _ _ _)] =>
      let session : Session := ⟨holder ballot, true⟩
      some [⟨session, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
        ⟨session, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
        ⟨session, 4, 9, .obs (.head .linearizable), .ok (.view (project ballot session view))⟩,
        ⟨session, 5, 8, .mut (.seal ballot.epoch .none), .ok (.position head)⟩]
  | _ => none

/-- A concurrent Seal on the same handle can be visible to a reader that
started with its previous ballot. U21 identifies both ballots as one session. -/
theorem same_session_head_needs_current_owner :
    projectSameSessionHead (fun _ _ => projectView) = some sameSessionHeadHistory ∧
      ¬ Linearizable testLimits sameSessionHeadHistory := by
  refine ⟨?_, enumerate_rejects (by decide)⟩
  rw [projectSameSessionHead, TraceCheck.Adoption.same_session_higher_seal_reads_old_ballot] <;> rfl

private def sameSessionHeadConfirmed : History :=
  sameSessionHeadHistory.modify 2 fun call => {call with result := .ok (.view {oldCallerView with mine := true})}

theorem same_session_confirmed_owner_is_linearizable :
    projectSameSessionHead (fun ballot => projectConfirmedView (some ballot)) = some sameSessionHeadConfirmed ∧
      Linearizable testLimits sameSessionHeadConfirmed := by
  let node := initial testLimits sameSessionHeadConfirmed
  refine ⟨?_, by decide, enumerate_sound (fuel := node.pending) (by decide)⟩
  rw [projectSameSessionHead, TraceCheck.Adoption.same_session_higher_seal_reads_old_ballot] <;>
    simp [sameSessionHeadConfirmed, sameSessionHeadHistory, oldCallerView, projectConfirmedView, projectView,
    List.modify, author, holder, sessionId, tenure]

private def headBeforeTrim : View := ⟨2, 1, some 1, some .writer, false, false, some 2⟩
private def shorterHeadAfterTrim : View := ⟨1, 2, some 1, some .writer, false, false, some 0⟩
private def headAfterTrim : View := ⟨2, 2, some 1, some .writer, false, false, some 1⟩

private def overlappingHeadHistory (earlier later : View) : History :=
  [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
   ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
   ⟨author 1, 4, 8, .mut (.append 1 1 [[17]]), .ok (.position 1)⟩,
   ⟨author 2, 5, 18, .obs (.head .linearizable), .ok (.view later)⟩,
   ⟨author 1, 9, 20, .mut (.append 1 2 [[18]]), .ok (.position 2)⟩,
   ⟨author 3, 10, 14, .obs (.head .linearizable), .ok (.view earlier)⟩,
   ⟨author 1, 11, 17, .mut (.trim 1 1), .ok .unit⟩]

private def projectOverlappingHeads : Option History := do
  let (earlier, later) := TraceCheck.Adoption.incomparableHeadViews
  let (_, firstView) ← earlier
  let (_, nextView) ← later
  return overlappingHeadHistory (projectView firstView) (projectView nextView)

/-- Independently published head and floor bounds can be incompatible even
when each individual read sees a committed cut and a publication majority. -/
theorem overlapping_head_views_are_not_linearizable :
    projectOverlappingHeads = none ∧
      ¬ Linearizable testLimits (overlappingHeadHistory headBeforeTrim shorterHeadAfterTrim) := by
  refine ⟨?_, enumerate_rejects (by decide)⟩
  rw [projectOverlappingHeads, TraceCheck.Adoption.overlapping_heads_wait_for_joint_frontier.2] <;> rfl

theorem overlapping_head_views_share_a_linearization_after_confirmation :
    Linearizable testLimits (overlappingHeadHistory headBeforeTrim headAfterTrim) := by
  let node := initial testLimits (overlappingHeadHistory headBeforeTrim headAfterTrim)
  exact ⟨by decide, enumerate_sound (fuel := node.pending) (by decide)⟩

private def oneRecordUntrimmed : View := ⟨1, 1, some 1, some .writer, false, false, some 1⟩

private def moveFloorHistory (prior later : View) : History :=
  [⟨author 1, 0, 1, .mut (.create 0), .ok (.stream 0)⟩,
   ⟨author 1, 2, 3, .mut (.seal 1 .none), .ok (.position 0)⟩,
   ⟨author 1, 4, 5, .mut (.append 1 1 [[17]]), .ok (.position 1)⟩,
   ⟨author 1, 6, 7, .mut (.trim 1 1), .err .unavailable⟩,
   ⟨author 2, 8, 9, .obs (.head .linearizable), .ok (.view prior)⟩,
   ⟨author 3, 12, 13, .obs (.head .linearizable), .ok (.view later)⟩]

private def projectMoveObserved : Option History :=
  match TraceCheck.Adoption.moveObservedFloors with
  | ([.moveDone (.ok 1)], some (_, prior), some (_, later)) =>
    some (moveFloorHistory (projectView prior) (projectView later))
  | _ => none

/-- Disjoint Head calls ordered around a move cannot return a decreasing
floor, including when the preceding Trim returned Unavailable. -/
theorem a_move_cannot_hide_a_confirmed_trim_in_the_contract :
    projectMoveObserved = some (moveFloorHistory shorterHeadAfterTrim shorterHeadAfterTrim) ∧
      ¬ Linearizable testLimits (moveFloorHistory shorterHeadAfterTrim oneRecordUntrimmed) := by
  refine ⟨?_, enumerate_rejects (by decide)⟩
  rw [projectMoveObserved, TraceCheck.Adoption.move_carries_dispatched_trim_without_receipts] <;> rfl

theorem carrying_the_trim_floor_refines_the_observed_move :
    Linearizable testLimits (moveFloorHistory shorterHeadAfterTrim shorterHeadAfterTrim) := by
  let node := initial testLimits (moveFloorHistory shorterHeadAfterTrim shorterHeadAfterTrim)
  exact ⟨by decide, enumerate_sound (fuel := node.pending) (by decide)⟩

end Logkeeper.Kernel.ContractBridge
