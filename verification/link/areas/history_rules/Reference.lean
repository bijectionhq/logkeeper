import Logkeeper.Attest.Certificate
import Logkeeper.Attest.Chain
import Logkeeper.Attest.Cut
import Logkeeper.Attest.Salvage

namespace Logkeeper.Generated.Areas.history_rules.Reference

def quorum (count f : Nat) (members distinct signatures : Bool) : Bool :=
  Logkeeper.Attest.Certificate.quorum count f members distinct signatures

def stepRule (stream index previous next certified roster : Bool) : Bool :=
  Logkeeper.Attest.stepRule stream index previous next certified roster

def headFits (cut : Bool) (size : Nat) (empty ended : Bool) (end_ : Nat) : Bool :=
  Logkeeper.Attest.headFits cut size empty ended end_

def rosterStep (enrolling seen active : Bool) : Bool :=
  Logkeeper.Attest.rosterStepGuard enrolling seen active

def pickSurvivor (current candidate : Nat) : Bool :=
  Logkeeper.Attest.useSurvivor current candidate

def pagePositions (from_ count floor end_ : Nat) : Bool :=
  Logkeeper.Attest.pagePositionsOk from_ count floor end_

end Logkeeper.Generated.Areas.history_rules.Reference
