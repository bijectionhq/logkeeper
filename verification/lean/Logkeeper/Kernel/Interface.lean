import Logkeeper.Kernel.Entry

namespace Logkeeper.Kernel

set_option warningAsError true

/-- A stream's historical cuts as seen by the attestation layer. Logical time
indexes positions in the execution and is independent of keeper clocks. -/
structure Interface (Payload Digest : Type) where
  genesis : Genesis
  leaf : Payload → Digest
  history : Nat → List (Entry Payload)
  keeperCut : KeeperId → Nat → List (Entry Payload)
  leafAt : KeeperId → Nat → Lsn → Option Digest
  /-- The committed history grows throughout the execution. -/
  grows : ∀ {earlier later}, earlier ≤ later → history earlier <+: history later
  /-- I-G1. Every keeper's committed cut agrees with the stream. -/
  keeperCutPrefix : ∀ keeper time, keeperCut keeper time <+: history time
  /-- I-Leaves. Supplied by durability when instantiating the interface. -/
  leavesDurable : ∀ keeper time lsn payload, 0 < lsn →
    (records (keeperCut keeper time))[lsn - 1]? = some payload →
    leafAt keeper time lsn = some (leaf payload)

namespace Interface

variable {Payload Digest : Type} (model : Interface Payload Digest)

def Committed (time : Nat) (history : List (Entry Payload)) : Prop :=
  history <+: model.history time

theorem keeperCut_committed (keeper : KeeperId) (time : Nat) :
    model.Committed time (model.keeperCut keeper time) :=
  model.keeperCutPrefix keeper time

theorem committed_grows {earlier later : Nat} {history : List (Entry Payload)}
    (time : earlier ≤ later) (committed : model.Committed earlier history) :
    model.Committed later history :=
  committed.trans (model.grows time)

theorem one_history {time : Nat} {left right : List (Entry Payload)}
    (first : model.Committed time left) (second : model.Committed time right) :
    left <+: right ∨ right <+: left :=
  List.prefix_or_prefix_of_prefix first second

end Interface
end Logkeeper.Kernel
