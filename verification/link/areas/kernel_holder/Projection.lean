import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Holder

namespace Logkeeper.Generated.kernel_holder

open Logkeeper.Kernel

set_option autoImplicit false

def projectRefusal : Option Holder.Refusal → SubmitDecision
  | some (.tooLarge _) => .TooLarge
  | some (.conflict _) => .Conflict
  | some (.trimmed _) => .Trimmed
  | some (.full _) => .Full
  | _ => .Admit

end Logkeeper.Generated.kernel_holder
