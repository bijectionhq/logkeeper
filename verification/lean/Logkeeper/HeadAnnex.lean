import Std

namespace Logkeeper.HeadAnnex

abbrev Bytes := List UInt8
def maxAnnex : Nat := 256
def lastVersion : Nat := 2^64 - 1

structure Record (Head : Type) where
  head : Head
  feedKey : Nat
  nonce : Nat
  writerEpoch : Option Nat
  version : Nat
  annex : Bytes

structure Observation (Head : Type) where
  record : Record Head
  tag : Nat

structure Proposal (Head : Type) where
  replacement : Record Head
  ifMatch : Nat
  keeperEvents : List Unit
  lifecycleEvents : List Unit

def annexCandidate (current : Record H) (requested : Bytes) : Record H :=
  { current with version := current.version + 1, annex := requested }

/-- `Log::set_annex` uses the full original tag. The reference performs the
same version check and update while holding the single world lock. -/
def setAnnex (isOpen : H → Bool) (observed : Observation H) (expected : Nat)
    (requested : Bytes) : Option (Proposal H) :=
  if isOpen observed.record.head && decide (observed.record.version = expected ∧
      expected < lastVersion ∧ requested.length ≤ maxAnnex) then
    some ⟨annexCandidate observed.record requested, observed.tag, [], []⟩
  else none

def comparePut (current : Observation H) (write : Proposal H) : Option (Record H) :=
  if write.ifMatch = current.tag then some write.replacement else none

theorem annex_updates_only_version_and_bytes {isOpen : H → Bool} {observed : Observation H}
    {expected : Nat} {requested : Bytes} {write : Proposal H}
    (admitted : setAnnex isOpen observed expected requested = some write) :
    requested.length ≤ maxAnnex ∧ write.ifMatch = observed.tag ∧
      write.replacement.version = observed.record.version + 1 ∧ write.replacement.annex = requested ∧
      write.replacement.head = observed.record.head ∧ write.replacement.feedKey = observed.record.feedKey ∧
      write.replacement.nonce = observed.record.nonce ∧ write.replacement.writerEpoch = observed.record.writerEpoch ∧
      write.keeperEvents = [] ∧ write.lifecycleEvents = [] := by
  unfold setAnnex at admitted
  split at admitted
  · rename_i check
    cases admitted
    have bounds := of_decide_eq_true (Bool.and_eq_true_iff.mp check).2
    exact ⟨bounds.2.2, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  · cases admitted

theorem changed_tag_refuses_original_proposal {current : Observation H} {write : Proposal H}
    (stale : write.ifMatch ≠ current.tag) : comparePut current write = none := by
  simp [comparePut, stale]

/-- `HeadRecord::decode` reads exactly the trailing declared number of bytes,
after checking the bound. There are no trailing fields after the annex. -/
def decodeAnnex (declared : Nat) (bytes : Bytes) : Option Bytes :=
  if declared ≤ maxAnnex ∧ declared = bytes.length then some bytes else none

theorem decoded_annex_is_bounded {declared : Nat} {bytes annex : Bytes}
    (ok : decodeAnnex declared bytes = some annex) : annex.length ≤ maxAnnex := by
  unfold decodeAnnex at ok
  split at ok
  · rename_i valid
    cases ok
    exact valid.2 ▸ valid.1
  · cases ok

/-- The candidate built at a seal attempt uses the observed annex and the
attempt's own version and nonce. A Hot installation uses its CAS version. -/
def sealCandidate (observed : Observation H) (next : H) (nonce : Nat) (hot : Bool) : Proposal H :=
  let version := observed.record.version + 1
  let replacement := { observed.record with
    head := next
    version := version
    nonce := nonce
    writerEpoch := if hot then some version else none }
  ⟨replacement, observed.tag, [], [()]⟩

theorem seal_carries_annex_of_matched_tag (observed live : Observation H) (next : H) (nonce : Nat)
    (hot : Bool) (binds : live.tag = observed.tag → live.record = observed.record)
    {successor : Record H} (won : comparePut live (sealCandidate observed next nonce hot) = some successor) :
    successor.annex = live.record.annex ∧ successor.version = live.record.version + 1 := by
  unfold comparePut at won
  split at won
  · rename_i matched
    have same := binds (show observed.tag = live.tag from matched).symm
    cases won
    simp [sealCandidate, same]
  · cases won

def differsOnlyByAnnex [DecidableEq H] (isOpen : H → Bool) (a b : Record H) : Bool :=
  decide (a.version ≠ b.version) && isOpen a.head && decide (a.head = b.head)

theorem equal_annex_bytes_still_change_version [DecidableEq H] (isOpen : H → Bool) (current : Record H)
    (opened : isOpen current.head = true) :
    differsOnlyByAnnex isOpen current (annexCandidate current current.annex) = true := by
  simp [differsOnlyByAnnex, annexCandidate, opened]

/-- This retry happens after the CAS lost. `next.clone()` re-issues the same
request. The attempt uses the new observation and tag, and normal seal
preparation and fence recovery run against that observation. -/
def retry [DecidableEq H] (expected latest : Observation H) (request : N) : Option (Observation H × N) :=
  if expected.record.version < latest.record.version ∧ expected.record.nonce = latest.record.nonce ∧
      expected.record.head = latest.record.head then some (latest, request) else none

theorem retries_reissue_identical_request [DecidableEq H] {expected latest observed : Observation H}
    {request reissued : N} (retried : retry expected latest request = some (observed, reissued)) :
    observed = latest ∧ reissued = request ∧ expected.record.head = observed.record.head ∧
      expected.record.nonce = observed.record.nonce ∧ expected.record.version < observed.record.version := by
  unfold retry at retried
  split at retried
  · rename_i matching
    cases retried
    exact ⟨rfl, rfl, matching.2.2, matching.2.1, matching.1⟩
  · cases retried

theorem changed_lifecycle_refuses_retry [DecidableEq H] (expected latest : Observation H) (request : N)
    (changed : expected.record.head ≠ latest.record.head ∨ expected.record.nonce ≠ latest.record.nonce) :
    retry expected latest request = none := by
  rcases changed with head | nonce <;> simp [retry, *]

theorem identical_bytes_still_retry [DecidableEq H] (current : Observation H) (request : N) (newTag : Nat) :
    retry current ⟨annexCandidate current.record current.record.annex, newTag⟩ request =
      some (⟨annexCandidate current.record current.record.annex, newTag⟩, request) := by
  simp [retry, annexCandidate]

def settleSeal (sent reread : Record H) : Option (Record H) :=
  if reread.nonce = sent.nonce then some sent else none

inductive AnnexWrites : Record H → Record H → Prop
  | refl (s : Record H) : AnnexWrites s s
  | step {old current : Record H} (run : AnnexWrites old current) (bytes : Bytes) :
      AnnexWrites old (annexCandidate current bytes)

theorem annex_writes_preserve_installation {old latest : Record H} (run : AnnexWrites old latest) :
    latest.nonce = old.nonce ∧ latest.writerEpoch = old.writerEpoch := by
  induction run with
  | refl => exact ⟨rfl, rfl⟩
  | step _ _ ih => exact ih

theorem seal_settlement_survives_later_annex_writes {sent reread : Record H} (run : AnnexWrites sent reread) :
    settleSeal sent reread = some sent ∧ reread.writerEpoch = sent.writerEpoch := by
  have preserved := annex_writes_preserve_installation run
  exact ⟨by simp [settleSeal, preserved.1], preserved.2⟩

def settleAnnex (expected : Nat) (requested : Bytes) (reread : Record H) : Option (Record H) :=
  if reread.version ≥ expected + 1 ∧ reread.annex = requested then some reread else none

theorem settled_annex_observed_at_advanced_version {expected : Nat} {requested : Bytes}
    {reread settled : Record H} (settledBy : settleAnnex expected requested reread = some settled) :
    expected < settled.version ∧ settled.annex = requested := by
  unfold settleAnnex at settledBy
  split at settledBy
  · rename_i condition
    cases settledBy
    exact ⟨condition.1, condition.2⟩
  · cases settledBy

end Logkeeper.HeadAnnex
