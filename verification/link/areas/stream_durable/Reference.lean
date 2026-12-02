import Logkeeper.Kernel.Durable.Gate
import Logkeeper.Kernel.Durable.Plan

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.DurabilityLink

abbrev gateRelease (sequence ending publishedSequence publishedEnd : Nat) : Bool :=
  Kernel.Durable.Gate.coverPublished sequence ending publishedSequence publishedEnd

abbrev gateHalt (halted failed : Bool) : Bool :=
  Kernel.Durable.Gate.gateHalt halted failed

abbrev mayDiscard (through leavesDurable : Nat) : Bool :=
  Kernel.Durable.Plan.mayDiscard through leavesDurable

abbrev reserveAdmits (addsRecord : Bool) (free reserve walBytes : Nat) : Bool :=
  Kernel.Durable.Plan.reserveAdmits addsRecord free reserve walBytes

end Logkeeper.DurabilityLink
