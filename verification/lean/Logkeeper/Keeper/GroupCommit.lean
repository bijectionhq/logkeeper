import Std

namespace Logkeeper.Keeper.GroupCommit

/-! `store/{commit,wal,witness}.rs` and `SegmentStore::witness`.
The single WAL worker detaches the queue in decision order and writes that
same slice in order. The queue guard stays held through the write and sync.
Publication uses one write lock acquisition per event after the sync, so a
read can see a prefix of a synced group before all its replies are released.
-/

inductive Phase where
  | queued | syncing | publishing (applied : Nat) | released | failed
  deriving DecidableEq

def decisionLog (previous batch waiting : List E) : List E := (previous ++ batch) ++ waiting

def walOrder (previous batch : List E) : List E := previous ++ batch

def syncSucceeded : Phase → Bool
  | .publishing _ | .released => true
  | _ => false

def visibleCount (previous batch : List E) : Phase → Nat
  | .publishing applied => previous.length + min applied batch.length
  | .released => previous.length + batch.length
  | _ => previous.length

def published (previous batch : List E) (phase : Phase) : List E :=
  (walOrder previous batch).take (visibleCount previous batch phase)

def syncedCount (previous batch : List E) (phase : Phase) : Nat :=
  if syncSucceeded phase then previous.length + batch.length else previous.length

def replyFrontier (previous batch : List E) : Phase → Nat
  | .released => previous.length + batch.length
  | _ => previous.length

theorem wal_is_the_next_decided_prefix (previous batch waiting : List E) :
    (decisionLog previous batch waiting).take (previous.length + batch.length) = walOrder previous batch := by
  simpa only [decisionLog, walOrder, List.length_append] using
    (List.take_append_length (l₁ := previous ++ batch) (l₂ := waiting))

theorem publication_and_replies_are_within_synced_prefix (previous batch : List E) (phase : Phase) :
    visibleCount previous batch phase ≤ syncedCount previous batch phase ∧
      replyFrontier previous batch phase ≤ visibleCount previous batch phase := by
  cases phase with
  | publishing applied =>
    exact ⟨Nat.add_le_add_left (Nat.min_le_right _ _) _, Nat.le_add_right _ _⟩
  | released => exact ⟨Nat.le_refl _, Nat.le_refl _⟩
  | queued | syncing | failed => exact ⟨Nat.le_refl _, Nat.le_refl _⟩

theorem reads_linearize_at_decision_prefix (previous batch waiting : List E) (phase : Phase) :
    published previous batch phase =
      (decisionLog previous batch waiting).take (visibleCount previous batch phase) := by
  have limit : visibleCount previous batch phase ≤ (walOrder previous batch).length := by
    have order := (publication_and_replies_are_within_synced_prefix previous batch phase).1
    have syncLimit : syncedCount previous batch phase ≤ (walOrder previous batch).length := by
      cases phase <;> simp [syncedCount, syncSucceeded, walOrder]
    exact Nat.le_trans order syncLimit
  exact (List.take_append_of_le_length (l₂ := waiting) limit).symm

theorem sync_covers_batch_ticket (previous batch : List E) (phase : Phase)
    (synced : syncSucceeded phase = true) : syncedCount previous batch phase = previous.length + batch.length := by
  simp [syncedCount, synced]

inductive Decision where
  | openQueue | waitForGuard | refuseFailure
  deriving DecidableEq

def mayDecide : Phase → Decision
  | .syncing => .waitForGuard
  | .failed => .refuseFailure
  | _ => .openQueue

/-- One `flush` critical section. Neither the write nor the data sync can
fail into an open queue. The worker may join a checkpoint after this latch. -/
def finishIo (writeOk syncOk : Bool) : Phase :=
  if writeOk && syncOk then .publishing 0 else .failed

theorem failed_io_latches_before_decision (previous batch : List E) (writeOk syncOk : Bool)
    (failed : writeOk = false ∨ syncOk = false) :
    mayDecide (finishIo writeOk syncOk) = .refuseFailure ∧
    published previous batch (finishIo writeOk syncOk) = previous := by
  have h : (writeOk && syncOk) = false := by rcases failed with h | h <;> simp [h]
  simp [finishIo, h, mayDecide, published, visibleCount, walOrder, List.take_append_length]

/-- The pending-ID map stores the latest ticket for each slot, with zero
standing for absence. A new ticket covers the same-slot dependencies the
decision could observe and cannot displace another slot's entry. -/
def pushTicket (pending : Nat → Nat) (id ticket : Nat) : Nat → Nat :=
  fun slot => if slot = id then ticket else pending slot

theorem pushTicket_covers_observed (pending : Nat → Nat) (id ticket slot : Nat)
    (ordered : pending id ≤ ticket) :
    pending slot ≤ pushTicket pending id ticket slot := by
  by_cases same : slot = id
  · subst slot
    simpa [pushTicket] using ordered
  · simp [pushTicket, same]

def afterRelease (pending : Nat → Nat) (ticket : Nat) : Nat → Nat :=
  fun id => if pending id ≤ ticket then 0 else pending id

theorem releasing_group_preserves_newer_tickets (pending : Nat → Nat) (ticket id : Nat)
    (later : ticket < pending id) : afterRelease pending ticket id = pending id := by
  simp [afterRelease, Nat.not_le_of_lt later]

theorem releasing_group_preserves_outstanding_dependency (pending : Nat → Nat)
    (ticket id observed : Nat) (covers : observed ≤ pending id) (unreleased : ticket < observed) :
    observed ≤ afterRelease pending ticket id := by
  rw [releasing_group_preserves_newer_tickets pending ticket id (Nat.lt_of_lt_of_le unreleased covers)]
  exact covers

inductive TicketResult where
  | reply | wait | refuseFailure
  deriving DecidableEq

def waitForTicket (frontier observed : Nat) (failed : Bool) : TicketResult :=
  if observed ≤ frontier then .reply else if failed then .refuseFailure else .wait

/-- The dependency lookup is independent of whether the request itself
produced an event. In particular a same-slot duplicate uses the pending ID. -/
theorem successful_reply_covers_observed_ticket (previous batch : List E) (phase : Phase)
    (pending : Nat → Nat) (id observedChange : Nat) (covers : observedChange ≤ pending id)
    (replied : waitForTicket (replyFrontier previous batch phase) (pending id) (phase == .failed) = .reply) :
    observedChange ≤ syncedCount previous batch phase ∧
    observedChange ≤ visibleCount previous batch phase := by
  have reached : pending id ≤ replyFrontier previous batch phase := by
    by_cases timely : pending id ≤ replyFrontier previous batch phase
    · exact timely
    · cases phase <;> simp [waitForTicket, timely] at replied
  have confirmed := Nat.le_trans covers reached
  have view := publication_and_replies_are_within_synced_prefix previous batch phase
  exact ⟨Nat.le_trans confirmed (Nat.le_trans view.2 view.1), Nat.le_trans confirmed view.2⟩

theorem duplicate_waits_for_same_slot (pending : Nat → Nat) (id frontier : Nat)
    (inFlight : frontier < pending id) : waitForTicket frontier (pending id) false = .wait := by
  simp [waitForTicket, Nat.not_le_of_lt inFlight]

theorem error_releases_waiters_with_failure (frontier observed : Nat) (inFlight : frontier < observed) :
    waitForTicket frontier observed true = .refuseFailure := by
  simp [waitForTicket, Nat.not_le_of_lt inFlight]

inductive Lock where
  | queue | published | witness
  deriving DecidableEq

def readLock : Lock := .published
def walIoLock : Lock := .queue
def witnessIoLock : Lock := .witness

theorem read_lock_is_independent_of_io : readLock ≠ walIoLock ∧ readLock ≠ witnessIoLock := by decide

/-- The witness lock serializes changes to `durable_at`. The new timestamp
is assigned there only after publishing and syncing the witness file. -/
def witnessReply (durable : Option Int) (signed : Int) (persisted : Bool) : Option Int × Option Int :=
  if durable = some signed then (durable, some signed)
  else if persisted then (some signed, some signed) else (durable, none)

theorem replied_witness_time_is_durable (durable : Option Int) (signed : Int) (persisted : Bool)
    (replied : (witnessReply durable signed persisted).2 = some signed) :
    (witnessReply durable signed persisted).1 = some signed ∧ (durable = some signed ∨ persisted = true) := by
  by_cases already : durable = some signed <;> cases persisted <;> simp_all [witnessReply]

/-- Publishing a nonempty group while `sync_data` is still running exposes
an event beyond the synced prefix. Releasing the guard before the failure
latch would instead let the old open-queue result allow another decision. -/
theorem early_publication_and_late_latch_controls :
    (1 : Nat) > syncedCount ([] : List Nat) [1] .syncing ∧
    mayDecide .queued = .openQueue ∧ mayDecide (finishIo true false) = .refuseFailure := by decide

end Logkeeper.Keeper.GroupCommit
