import Logkeeper.StreamWAL

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.WalLink

abbrev markerWord64 (word : StreamWAL.WordCodec) (value : Nat) : StreamWAL.Bytes :=
  StreamWAL.encode64 word value

abbrev checkedDataHeader (valid : Bool) : Bool := valid

end Logkeeper.WalLink
