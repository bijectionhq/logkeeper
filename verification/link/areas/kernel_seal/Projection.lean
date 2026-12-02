import Logkeeper.Kernel.Seal

namespace Logkeeper.Generated.kernel_seal

open Logkeeper.Kernel

set_option autoImplicit false

def seededWitness {Payload : Type} (recovery : Seal.Recovery Payload) : Seal.Effect Payload :=
  .seeded recovery

def reportWitness {Payload : Type} (reply : Option (Seal.Result Payload)) : Bool :=
  reply.isSome

end Logkeeper.Generated.kernel_seal
