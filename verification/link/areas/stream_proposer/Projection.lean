import Logkeeper.Kernel.Observe

namespace Logkeeper.Generated.stream_proposer

open Logkeeper.Kernel

set_option autoImplicit false

def publishedSample (state : Observe.State) (target : Observe.Target)
    (sample : Observe.Sample) : Bool :=
  Observe.confirmable state target sample && Observe.publicationMajority state target.ballot sample &&
    Observe.coversObservedFrontier state sample

def confirmingCopies (state : Observe.State) (target : Observe.Target) :
    List (KeeperId × Observe.Sample) :=
  state.contacted.filterMap fun keeper => do
    let sample ← Observe.samples state keeper
    if publishedSample state target sample then some (keeper, sample) else none

def ticketCount (measure : Nat × (Nat × Nat)) : Nat := measure.2.2

end Logkeeper.Generated.stream_proposer
