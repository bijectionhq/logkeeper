import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Outcome

namespace Logkeeper.Generated.kernel_outcome

open Logkeeper.Kernel

set_option autoImplicit false

def pendingGrant (ensemble : Ensemble) (votes : Outcome.Votes) : Bool :=
  !(Outcome.keepers ensemble).all (fun keeper => (votes keeper).isSome)

def reportsActivePending (ensemble : Ensemble) (votes : Outcome.Votes) : Bool :=
  pendingGrant ensemble votes

def fencePair (_requested : Ballot) (ballot : Ballot) : Nat × Bool :=
  (ballot.epoch, ballot.tenure == .custody)

def outcomeTag : Outcome.Result → Decision
  | .ok => .Ok
  | .fenced _ => .Fenced
  | .active _ => .Active
  | .unauthorized => .Unauthorized
  | .ended _ => .Ended
  | .unavailable => .Unavailable

end Logkeeper.Generated.kernel_outcome
