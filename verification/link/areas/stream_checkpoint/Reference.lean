import Logkeeper.StreamWAL

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.CheckpointLink

/-- The runtime's Publishing phase represents an index after its rename. -/
abbrev beforeFinalSync (stage : UInt8) : StreamWAL.Publication :=
  { indexRenamed := decide (stage = 4) }

end Logkeeper.CheckpointLink
