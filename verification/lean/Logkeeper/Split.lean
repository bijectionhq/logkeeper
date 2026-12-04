import Logkeeper.Ideal.Chain

namespace Logkeeper.Split

structure Cut (D : Type) where
  through : Nat
  chain : D

inductive Basis (Fence Parked : Type) where
  | sealed (certificate : Fence)
  | parked (basis : Parked)

structure Record (D R Fence Parked Successors : Type) where
  cut : Cut D
  root : Option R
  basis : Basis Fence Parked
  successors : Successors

/-- The two sources of an exact split transition's cut and basis, corresponding
to the Hot and Cold branches in `Log::seal_steps` and `MemoryLog::seal`. -/
inductive Source (D R Fence Parked : Type) where
  | hot (recovered : Cut D) (certificate : Fence)
  | cold (parked : Cut D) (root : R) (basis : Parked)

def settle (source : Source D R Fence Parked) (successors : Successors) : Record D R Fence Parked Successors :=
  match source with
  | .hot recovered cert => ⟨recovered, none, .sealed cert, successors⟩
  | .cold parked root basis => ⟨parked, some root, .parked basis, successors⟩

theorem settled_hot_split_keeps_fence (recovered : Cut D) (cert : Fence) (successors : Successors) :
    let record : Record D R Fence Parked Successors := settle (.hot recovered cert) successors
    record.cut = recovered ∧ record.root = none ∧ record.basis = .sealed cert :=
  ⟨rfl, rfl, rfl⟩

theorem settled_cold_split_keeps_parked_basis (parked : Cut D) (root : R) (basis : Parked)
    (successors : Successors) :
    let record : Record D R Fence Parked Successors := settle (.cold parked root basis) successors
    record.cut = parked ∧ record.root = some root ∧ record.basis = .parked basis :=
  ⟨rfl, rfl, rfl⟩

end Logkeeper.Split
