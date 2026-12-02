import Logkeeper.Kernel.Durable.Engine

namespace Logkeeper.Kernel.Durable.Plan

set_option warningAsError true

/-- The WAL decoder must be a left inverse on the canonical logged request.
    The payload parameter allows a byte codec or a verified layout to supply it. -/
structure RequestCodec (Request Wire : Type) where
  encode : Request → Wire
  decode : Wire → Option Request
  decodeEncode : ∀ request, decode (encode request) = some request

def planLogged (codec : RequestCodec Request Wire) (apply : Image → Request → Image)
    (image : Image) (request : Request) : Option Image :=
  (codec.decode (codec.encode request)).map (apply image)

/-- DU8. Planning applies the same decoded request that replay applies. -/
theorem live_eq_replay (codec : RequestCodec Request Wire) (apply : Image → Request → Image)
    (image : Image) (request : Request) :
    planLogged codec apply image request = some (apply image request) := by
  simp [planLogged, codec.decodeEncode]

/-- The reserve is for progress of all record-free mutations. -/
def reserveAdmits (addsRecord : Bool) (free reserve walBytes : Nat) : Bool :=
  !addsRecord || decide (reserve + walBytes ≤ free)

theorem record_free_admitted (free reserve walBytes : Nat) :
    reserveAdmits false free reserve walBytes = true := by
  simp [reserveAdmits]

def mayDiscard (through leavesDurable : Nat) : Bool := through ≤ leavesDurable

def ledgerComplete (firstMissing floor : Nat) : Bool := floor ≤ firstMissing

def mayAcknowledge (floor leavesDurable : Nat) : Bool := ledgerComplete (leavesDurable + 1) floor

def leafAt (leaves : List Digest) (lsn : Nat) : Option Digest := leaves[lsn - 1]?

/-- A durable ledger has its own confirmed frontier. Stored entries form a
    contiguous prefix of the committed history's leaves. LSNs start at one. -/
structure Ledger (Payload Digest : Type) (leaf : Payload → Digest) where
  committed : List Payload
  durable : List Digest
  contiguous : durable <+: committed.map leaf

theorem Ledger.durable_at (ledger : Ledger Payload Digest leaf) {lsn : Nat}
    (positive : 0 < lsn) (confirmed : lsn ≤ ledger.durable.length) :
    ∃ payload, ledger.committed[lsn - 1]? = some payload ∧
      leafAt ledger.durable lsn = some (leaf payload) := by
  obtain ⟨suffix, history⟩ := ledger.contiguous
  have within : lsn - 1 < ledger.durable.length := by omega
  have combined : (ledger.committed.map leaf)[lsn - 1]? = ledger.durable[lsn - 1]? := by
    rw [← history, List.getElem?_append_left within]
  rw [List.getElem?_map] at combined
  cases record : ledger.committed[lsn - 1]? with
  | none =>
    rw [record] at combined
    simp [List.getElem?_eq_getElem within] at combined
  | some payload => exact ⟨payload, rfl, by simpa [leafAt, record] using combined.symm⟩

/-- A trim and a floor-raising Accept use the same guard. The result is a floor,
    so links and the ledger are unaffected by reclaiming the discarded record bytes. -/
def discardThrough (floor through : Nat) (ledger : Ledger Payload Digest leaf) : Option Nat :=
  if mayDiscard through ledger.durable.length then some (max floor (through + 1)) else none

/-- DU17. Every positive LSN newly crossed by a successful discard has its
    corresponding history leaf in the durable ledger. -/
theorem leaf_before_discard (ledger : Ledger Payload Digest leaf) {floor through newFloor : Nat}
    (allowed : discardThrough floor through ledger = some newFloor)
    {lsn : Nat} (positive : 0 < lsn) (prior : floor ≤ lsn) (crossed : lsn < newFloor) :
    ∃ payload, ledger.committed[lsn - 1]? = some payload ∧
      leafAt ledger.durable lsn = some (leaf payload) := by
  unfold discardThrough at allowed
  split at allowed
  · rename_i ready
    simp only [Option.some.injEq] at allowed
    have bound : through ≤ ledger.durable.length := by simpa [mayDiscard] using ready
    have printed : lsn ≤ ledger.durable.length := by omega
    exact ledger.durable_at positive printed
  · simp at allowed

def acknowledge (floor : Nat) (ledger : Ledger Payload Digest leaf) (accepted : Reply) : Option Reply :=
  if mayAcknowledge floor ledger.durable.length then some accepted else none

/-- DU18. An Accepted candidate is made available to the release gate only if
    every position below the resulting floor has its correct durable leaf. -/
theorem admission_ack_after_leaves (ledger : Ledger Payload Digest leaf) {floor : Nat}
    {candidate reply : Reply} (accepted : acknowledge floor ledger candidate = some reply)
    {lsn : Nat} (positive : 0 < lsn) (below : lsn < floor) :
    ∃ payload, ledger.committed[lsn - 1]? = some payload ∧
      leafAt ledger.durable lsn = some (leaf payload) := by
  unfold acknowledge at accepted
  split at accepted
  · rename_i ready
    have bound : floor ≤ ledger.durable.length + 1 := by simpa [mayAcknowledge, ledgerComplete] using ready
    exact ledger.durable_at positive (by omega)
  · simp at accepted

inductive Stored (Payload Digest : Type) where
  | bytes (payload : Payload)
  | leaf (digest : Digest)
  deriving Repr, DecidableEq

/-- The physical interpretation of one record in the durable image. A replay
    or checkpoint decoder must preserve this representation of the kernel log. -/
def recordAt (leaf : Payload → Digest) (floor : Nat) (records : List Payload) (lsn : Nat) :
    Option (Stored Payload Digest) :=
  records[lsn - 1]?.map fun payload => if lsn < floor then .leaf (leaf payload) else .bytes payload

/-- The attestation interface can read a retained leaf or compute it from a
    durable, untrimmed payload. This is the leaf view exported at I2. -/
def historyLeafAt (leaf : Payload → Digest) (floor : Nat) (ledger : Ledger Payload Digest leaf)
    (lsn : Nat) : Option Digest :=
  if lsn < floor then leafAt ledger.durable lsn else
    ledger.committed[lsn - 1]?.map leaf

theorem committed_leaves_available (ledger : Ledger Payload Digest leaf) (floor : Nat)
    (admitted : mayAcknowledge floor ledger.durable.length = true) {lsn : Nat} {payload : Payload}
    (positive : 0 < lsn) (record : ledger.committed[lsn - 1]? = some payload) :
    historyLeafAt leaf floor ledger lsn = some (leaf payload) := by
  unfold historyLeafAt
  split
  · rename_i below
    have bound : floor ≤ ledger.durable.length + 1 := by
      simpa [mayAcknowledge, ledgerComplete] using admitted
    obtain ⟨datum, stored, digest⟩ := ledger.durable_at positive (by omega : lsn ≤ ledger.durable.length)
    rw [record] at stored
    cases stored
    exact digest
  · simp [record]

/-- DU20. A published decision depending on a record at or above its floor
    depends on the durable payload bytes at that position. The decision's own
    input prefix is used so later plans cannot change which bytes it read. -/
theorem bytes_above_floor_durable {S Image Request Reply Payload Digest : Type} [DecidableEq S]
    (m : Disk.Interpreter Image Request Reply) (leaf : Payload → Digest)
    (floor : Image → Nat) (records : Image → List Payload)
    {s t : Engine.State S Image Request Reply} {event : Engine.Event S Request} {effects}
    (reachable : Engine.Reachable m s) (step : Engine.Next m s event t effects)
    {replies} (released : Gate.Effect.release replies ∈ effects) {held} (member : held ∈ replies)
    {lsn : Nat} {payload : Payload}
    (record : (records (Disk.image m t.disk held.reply.readAt held.reply.stream))[lsn - 1]? = some payload)
    (above : floor (Disk.image m t.disk held.reply.readAt held.reply.stream) ≤ lsn) :
    held.reply.readAt ≤ t.gate.published ∧
      let image := Disk.image m t.disk held.reply.readAt held.reply.stream
      recordAt leaf (floor image) (records image) lsn = some (.bytes payload) := by
  obtain ⟨⟨read, _, _, _⟩, cover⟩ := Engine.cover_is_dependency m reachable step released member
  exact ⟨Nat.le_trans (Nat.le_of_lt read) cover,
    by simp [recordAt, record, Nat.not_lt_of_ge above]⟩

/-- Kept shares can be reproduced from the durable decision at their cover. -/
def durableShare [DecidableEq S] (m : Disk.Interpreter Image Request Reply)
    (disk : Disk.Journal S Image Request) (statement : Image → Statement) (sign : Statement → Share)
    (stream : S) (cover published : Nat) : Option Share :=
  if cover ≤ published then some (sign (statement (Disk.image m disk cover stream))) else none

theorem kept_shares_are_cache [DecidableEq S] (m : Disk.Interpreter Image Request Reply)
    (disk : Disk.Journal S Image Request) (statement : Image → Statement) (sign : Statement → Share)
    (stream : S) {cover published : Nat} {share : Share}
    (released : durableShare m disk statement sign stream cover published = some share)
    {ending : Nat} (later : published ≤ ending) :
    durableShare m (disk.recover ending) statement sign stream cover ending = some share := by
  unfold durableShare at released ⊢
  split at released
  · rename_i covered
    rw [ite_eq_left (Nat.le_trans covered later)]
    simpa [Disk.image, Disk.Journal.recover, List.take_take,
      Nat.min_eq_left (Nat.le_trans covered later)] using released
  · simp at released

/-- The activity table, including kept shares, is outside the checkpoint image. -/
structure Volatile (S Share : Type) where
  touched : S → Nat
  keptShares : List Share

/-- DU9. Checkpoint equality observes only the durable copy. -/
theorem projection [DecidableEq S] (m : Disk.Interpreter Image Request Reply)
    (disk : Disk.Journal S Image Request) (ending : Nat) (stream : S)
    (_before _after : Volatile S Share) :
    Disk.load (Disk.snapshot (Disk.image m disk ending stream)) = Disk.image m disk ending stream := rfl

structure Work (S Request : Type) where
  stream : S
  now : Nat
  request : Request

structure Decision (S Reply : Type) where
  stream : S
  now : Nat
  idle : Nat
  reply : Reply
  activity : Bool

structure RoundState (S Image : Type) where
  images : S → Image
  touched : S → Nat

def noteActivity [DecidableEq S] (touched : S → Nat) (stream : S) (now : Nat) (activity : Bool) : S → Nat :=
  fun other => if activity && (stream == other) then max now (touched other) else touched other

def decideNext [DecidableEq S] (step : Image → Request → Nat → Image × Reply × Bool)
    (state : RoundState S Image) (work : Work S Request) : RoundState S Image × Decision S Reply :=
  let idle := work.now - state.touched work.stream
  let (next, answer, activity) := step (state.images work.stream) work.request idle
  (⟨fun other => if other = work.stream then next else state.images other,
      noteActivity state.touched work.stream work.now activity⟩,
    ⟨work.stream, work.now, idle, answer, activity⟩)

def planRound [DecidableEq S] (step : Image → Request → Nat → Image × Reply × Bool)
    (state : RoundState S Image) : List (Work S Request) → RoundState S Image × List (Decision S Reply)
  | [] => (state, [])
  | work :: tail =>
    let (state', decision) := decideNext step state work
    let (state'', decisions) := planRound step state' tail
    (state'', decision :: decisions)

def lastActivity [DecidableEq S] (touched : S → Nat) (decisions : List (Decision S Reply)) : S → Nat :=
  decisions.foldl (fun last decision => noteActivity last decision.stream decision.now decision.activity) touched

theorem planRound_touched [DecidableEq S] (step : Image → Request → Nat → Image × Reply × Bool)
    (state : RoundState S Image) (work : List (Work S Request)) :
    (planRound step state work).1.touched = lastActivity state.touched (planRound step state work).2 := by
  induction work generalizing state with
  | nil => rfl
  | cons first later ih => exact ih _

/-- DU21. The next guard uses the touched time obtained by folding all preceding
    decisions of its own stream, including earlier activity in the same round. -/
theorem guard_sees_prior_activity [DecidableEq S] (step : Image → Request → Nat → Image × Reply × Bool)
    (state : RoundState S Image) (earlier : List (Work S Request)) (next : Work S Request) :
    (decideNext step (planRound step state earlier).1 next).2.idle =
      next.now - lastActivity state.touched (planRound step state earlier).2 next.stream := by
  change next.now - (planRound step state earlier).1.touched next.stream = _
  rw [planRound_touched]

end Logkeeper.Kernel.Durable.Plan
