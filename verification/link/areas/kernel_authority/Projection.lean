import Init

namespace Logkeeper.Generated.kernel_authority

/-- Interpret the fixed-width ensemble size as a model count. -/
def ensembleSize (n : UInt8) : Nat := n.toNat

/-- Interpret the fixed-width zone limit as a model count. -/
def domainLimit (f : UInt8) : Nat := f.toNat

end Logkeeper.Generated.kernel_authority
