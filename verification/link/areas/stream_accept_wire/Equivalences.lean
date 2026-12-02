import Logkeeper.Generated.Verus
import Logkeeper.StreamWAL

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.Generated.stream_accept_wire

theorem link_accept_layout : accept_layout = Logkeeper.StreamWAL.acceptLayout := by
  rfl

end Logkeeper.Generated.stream_accept_wire
