import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.stream_durable.Reference

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated.stream_durable

open Logkeeper.DurabilityLink Logkeeper.Kernel.Durable

theorem link_gate_release (sequence ending publishedSequence publishedEnd : Nat) :
    cover_published sequence ending publishedSequence publishedEnd ↔
      gateRelease sequence ending publishedSequence publishedEnd = true := by
  simp [cover_published, gateRelease, Gate.coverPublished]

theorem link_gate_halt (halted failed : Bool) :
    gate_halt halted failed ↔ gateHalt halted failed = true := by
  cases halted <;> cases failed <;> simp [gate_halt, gateHalt, Gate.gateHalt]

theorem link_may_discard (through leavesDurable : Nat) :
    leaves_cover through leavesDurable ↔ mayDiscard through leavesDurable = true := by
  simp [leaves_cover, mayDiscard, Plan.mayDiscard]

theorem link_reserve_admits (addsRecord : Bool) (free reserve walBytes : Nat) :
    reserve_admits addsRecord free reserve walBytes ↔
      reserveAdmits addsRecord free reserve walBytes = true := by
  cases addsRecord <;> simp [reserve_admits, reserveAdmits, Plan.reserveAdmits] <;> omega

end Logkeeper.Generated.stream_durable
