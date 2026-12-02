import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Quorum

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

private def firstVote (keeper : KeeperId) : Life Nat :=
  let promised := step keeper (joined keeper) (.promise (ballot 1) .none)
  let sealed := step keeper promised (.accept (ballot 1) 0 [sealEntry 1 0] 0 1)
  let published := step keeper sealed (.accept (ballot 1) 1 [] 1 1)
  step keeper published (.accept (ballot 1) 1 [.record 10] 1 1)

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

theorem writer_guard_uses_requested_duration :
    (Keeper.step (firstVote 0) (.promise (ballot 2) (.quiet 20_000))
      {ctx 0 with idleMs := 10_000}).2.1 = .busy := by decide

private def canWrite (n losses : Nat) : Bool :=
  decide (majority n (n - losses))

#eval canWrite 3 1
#eval canWrite 5 2
#eval partialSeedFork

end Examples
end Logkeeper.Kernel.TraceCheck
